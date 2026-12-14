use crate::contracts::{CommandReply, ModuleRuntime};
use crate::kernel::{key_account, validate_key, KernelHandle};
use crate::manifest::{config_string, configured_env_or_string, Manifest};
use crate::registry::Registry;
use anyhow::Context;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::net::SocketAddr;

#[derive(Clone)]
pub struct ApiState {
    pub kernel: KernelHandle,
    pub registry: Registry,
    pub token: Option<String>,
    pub service_name: String,
    pub source: String,
}

#[derive(Debug, Serialize)]
struct ApiCommand {
    name: String,
    description: String,
    usage: String,
}

#[derive(Debug, Serialize)]
struct ApiModule {
    name: String,
    kind: String,
    commands: Vec<ApiCommand>,
    has_notification_renderer: bool,
}

#[derive(Debug, Serialize)]
struct ApiEntry {
    key: String,
    value: Value,
}

#[derive(Debug, Deserialize)]
struct RunCommandRequest {
    #[serde(default)]
    args: Vec<String>,
    account_hash: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SetEntryRequest {
    value: Value,
    source: Option<String>,
}

#[derive(Debug, Deserialize)]
struct EntryQuery {
    prefix: Option<String>,
    #[serde(default)]
    offset: usize,
    #[serde(default = "default_limit")]
    limit: usize,
    account_hash: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct AccountQuery {
    account_hash: Option<String>,
}

fn default_limit() -> usize {
    200
}

#[derive(Debug, Serialize)]
struct ApiPage<T> {
    data: Vec<T>,
    offset: usize,
    limit: usize,
    total: usize,
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn internal(error: impl std::fmt::Display) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: error.to_string(),
        }
    }

    fn bad_request(error: anyhow::Error) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: error.to_string(),
        }
    }

    fn unauthorized(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            message: message.into(),
        }
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: message.into(),
        }
    }

    fn forbidden(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            message: message.into(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let title = self
            .status
            .canonical_reason()
            .unwrap_or("Request failed")
            .to_string();
        let body = json!({
            "type": "about:blank",
            "title": title,
            "status": self.status.as_u16(),
            "detail": self.message,
        });
        let mut response = (self.status, Json(body)).into_response();
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        response
    }
}

pub fn runtime() -> ModuleRuntime {
    ModuleRuntime::default()
}

pub async fn run(
    handle: KernelHandle,
    manifest: Manifest,
    registry: Registry,
) -> anyhow::Result<()> {
    let addr = bind_addr(&manifest)?;
    let token_env = config_string(&manifest.config, "token_env")?;
    let token = std::env::var(&token_env)
        .ok()
        .filter(|value| !value.trim().is_empty());
    if token.is_none() {
        log::warn!(
            "api: {} is not set; API endpoints are unauthenticated",
            token_env
        );
    }

    let state = ApiState {
        kernel: handle,
        registry,
        token,
        service_name: config_string(&manifest.config, "service_name")?,
        source: config_string(&manifest.config, "source")?,
    };
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("failed to bind API to {}", addr))?;
    log::info!("api: listening on http://{}", addr);
    axum::serve(listener, router(state)).await?;
    Ok(())
}

fn bind_addr(manifest: &Manifest) -> anyhow::Result<SocketAddr> {
    let raw = configured_env_or_string(&manifest.config, "bind_env", "bind")?;
    raw.parse()
        .with_context(|| format!("invalid API bind address '{}'; expected HOST:PORT", raw))
}

pub fn router(state: ApiState) -> Router {
    let api = Router::new()
        .route("/modules", get(list_modules))
        .route("/modules/:module/commands/:command", post(run_command))
        .route("/entries", get(list_entries))
        .route("/entries/*key", get(get_entry).put(set_entry))
        .layer(middleware::from_fn_with_state(state.clone(), require_auth));
    let unversioned = api.clone();
    Router::new()
        .route("/health", get(health))
        .nest("/v1", api)
        .merge(unversioned)
        .with_state(state)
}

async fn health(State(state): State<ApiState>) -> Json<Value> {
    Json(json!({ "ok": true, "service": state.service_name }))
}

async fn require_auth(State(state): State<ApiState>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if path == "/health" || path == "/v1/health" {
        return next.run(request).await;
    }
    let Some(expected) = state.token.as_deref() else {
        return next.run(request).await;
    };
    let provided = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    if provided == Some(expected) {
        next.run(request).await
    } else {
        ApiError::unauthorized("Bearer token required").into_response()
    }
}

async fn list_modules(State(state): State<ApiState>) -> Json<Vec<ApiModule>> {
    let modules = state
        .registry
        .module_names()
        .into_iter()
        .filter_map(|name| {
            let manifest = state.registry.manifest(&name)?;
            Some(ApiModule {
                name: manifest.name,
                kind: manifest.kind,
                commands: state
                    .registry
                    .command_specs(&name)
                    .into_iter()
                    .map(|command| ApiCommand {
                        name: command.name,
                        description: command.description,
                        usage: command.usage,
                    })
                    .collect(),
                has_notification_renderer: state.registry.has_notification_renderer(&name),
            })
        })
        .collect();
    Json(modules)
}

async fn run_command(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path((module, command)): Path<(String, String)>,
    Json(request): Json<RunCommandRequest>,
) -> Response {
    let header_account = match header_account_hash(&headers) {
        Ok(value) => value,
        Err(err) => return err.into_response(),
    };
    let body_account = match normalize_account_hash(request.account_hash.as_deref()) {
        Ok(value) => value,
        Err(err) => return err.into_response(),
    };
    let account_hash = match merge_account_hashes(header_account, body_account) {
        Ok(value) => value,
        Err(err) => return err.into_response(),
    };
    let reply = state
        .registry
        .dispatch_command(
            state.kernel.clone(),
            &module,
            &command,
            request.args,
            account_hash,
        )
        .await;
    let status = if reply.ok { StatusCode::OK } else { StatusCode::BAD_REQUEST };
    (status, Json(reply)).into_response()
}

async fn list_entries(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(query): Query<EntryQuery>,
) -> Result<Json<ApiPage<ApiEntry>>, ApiError> {
    let caller_account = resolve_caller_account(&headers, query.account_hash.as_deref())?;
    let prefix = query.prefix.as_deref().unwrap_or("");
    let limit = query.limit.clamp(1, 1000);
    let rows = state
        .kernel
        .list_by_prefix(prefix)
        .await
        .map_err(ApiError::internal)?
        .into_iter()
        .filter(|(key, _)| is_entry_visible(key, caller_account.as_deref()))
        .collect::<Vec<_>>();
    let total = rows.len();
    let entries = rows
        .into_iter()
        .skip(query.offset)
        .take(limit)
        .map(|(key, value)| ApiEntry { key, value })
        .collect();
    Ok(Json(ApiPage {
        data: entries,
        offset: query.offset,
        limit,
        total,
    }))
}

async fn get_entry(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(key): Path<String>,
    Query(query): Query<AccountQuery>,
) -> Result<Json<Value>, ApiError> {
    validate_key(&key).map_err(ApiError::bad_request)?;
    let caller_account = resolve_caller_account(&headers, query.account_hash.as_deref())?;
    if !is_entry_visible(&key, caller_account.as_deref()) {
        return Err(ApiError::forbidden(
            "private entry requires a matching X-Account-Hash",
        ));
    }
    let value = state
        .kernel
        .get(&key)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found(format!("entry '{}' not found", key)))?;
    Ok(Json(value))
}

async fn set_entry(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(key): Path<String>,
    Query(query): Query<AccountQuery>,
    Json(request): Json<SetEntryRequest>,
) -> Result<Json<CommandReply>, ApiError> {
    validate_key(&key).map_err(ApiError::bad_request)?;
    let caller_account = resolve_caller_account(&headers, query.account_hash.as_deref())?;
    if !is_entry_visible(&key, caller_account.as_deref()) {
        return Err(ApiError::forbidden(
            "cannot modify a private entry belonging to another account",
        ));
    }
    let source = request.source.unwrap_or_else(|| state.source.clone());
    state
        .kernel
        .set(&key, request.value, source)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(CommandReply::ok(format!("set {}", key))))
}

fn is_entry_visible(key: &str, caller_account: Option<&str>) -> bool {
    match key_account(key) {
        None => true,
        Some(owner) => caller_account == Some(owner),
    }
}

fn header_account_hash(headers: &HeaderMap) -> Result<Option<String>, ApiError> {
    let Some(raw) = headers.get("x-account-hash") else {
        return Ok(None);
    };
    let text = raw
        .to_str()
        .map_err(|_| ApiError::bad_request(anyhow::anyhow!("invalid X-Account-Hash header")))?;
    normalize_account_hash(Some(text))
}

fn normalize_account_hash(raw: Option<&str>) -> Result<Option<String>, ApiError> {
    let Some(value) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if value.contains('@') || value.chars().any(char::is_whitespace) {
        return Err(ApiError::bad_request(anyhow::anyhow!(
            "invalid account_hash"
        )));
    }
    Ok(Some(value.to_string()))
}

fn merge_account_hashes(
    primary: Option<String>,
    secondary: Option<String>,
) -> Result<Option<String>, ApiError> {
    match (primary, secondary) {
        (Some(a), Some(b)) if a != b => Err(ApiError::forbidden(
            "conflicting account_hash provided in header and request",
        )),
        (Some(a), _) => Ok(Some(a)),
        (None, Some(b)) => Ok(Some(b)),
        (None, None) => Ok(None),
    }
}

fn resolve_caller_account(
    headers: &HeaderMap,
    query_account: Option<&str>,
) -> Result<Option<String>, ApiError> {
    let from_header = header_account_hash(headers)?;
    let from_query = normalize_account_hash(query_account)?;
    merge_account_hashes(from_header, from_query)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_db_path(name: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "snus_api_{}_{}_{}.sqlite",
            name,
            std::process::id(),
            nanos
        ))
    }

    #[test]
    fn bind_uses_manifest_config() {
        let manifest = Manifest {
            name: "api".to_string(),
            kind: "output".to_string(),
            config: json!({
                "bind": "0.0.0.0:9000",
                "bind_env": "SNUS_API_TEST_BIND"
            }),
            ..Default::default()
        };
        assert_eq!(
            bind_addr(&manifest).unwrap(),
            "0.0.0.0:9000".parse().unwrap()
        );
    }

    #[tokio::test]
    async fn api_scopes_entries_to_public_and_matching_account_hash() {
        let db_path = test_db_path("scope");
        let kernel = KernelHandle::new(&db_path).unwrap();
        kernel
            .set("ristocloud.menu", json!({"public": true}), "test")
            .await
            .unwrap();
        kernel
            .set("subscriptions.ristocloud@user_a", json!(true), "test")
            .await
            .unwrap();
        kernel
            .set("subscriptions.ristocloud@user_b", json!(true), "test")
            .await
            .unwrap();

        let state = ApiState {
            kernel,
            registry: Registry::default(),
            token: None,
            service_name: "snus-test".to_string(),
            source: "api".to_string(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, router(state)).await.unwrap();
        });

        let client = reqwest::Client::new();
        let base = format!("http://{}", addr);

        // Anonymous request only sees public keys.
        let anon_list: Value = client
            .get(format!("{}/v1/entries", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(anon_list["total"], 1);
        assert_eq!(anon_list["data"][0]["key"], "ristocloud.menu");

        // Anonymous request cannot read or write private entries.
        let anon_priv = client
            .get(format!("{}/v1/entries/subscriptions.ristocloud@user_a", base))
            .send()
            .await
            .unwrap();
        assert_eq!(anon_priv.status(), reqwest::StatusCode::FORBIDDEN);

        let anon_put = client
            .put(format!("{}/v1/entries/subscriptions.ristocloud@user_a", base))
            .json(&json!({"value": false}))
            .send()
            .await
            .unwrap();
        assert_eq!(anon_put.status(), reqwest::StatusCode::FORBIDDEN);

        // user_a sees public keys + user_a private keys, never user_b.
        let user_a_list: Value = client
            .get(format!("{}/v1/entries", base))
            .header("X-Account-Hash", "user_a")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(user_a_list["total"], 2);
        let keys = user_a_list["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["key"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        assert_eq!(
            keys,
            vec!["ristocloud.menu", "subscriptions.ristocloud@user_a"]
        );

        let user_a_own = client
            .get(format!("{}/v1/entries/subscriptions.ristocloud@user_a", base))
            .header("X-Account-Hash", "user_a")
            .send()
            .await
            .unwrap();
        assert_eq!(user_a_own.status(), reqwest::StatusCode::OK);

        let user_a_other = client
            .get(format!("{}/v1/entries/subscriptions.ristocloud@user_b", base))
            .header("X-Account-Hash", "user_a")
            .send()
            .await
            .unwrap();
        assert_eq!(user_a_other.status(), reqwest::StatusCode::FORBIDDEN);

        server.abort();
        let _ = std::fs::remove_file(db_path);
    }

    #[tokio::test]
    async fn rust_and_python_api_clients_work_with_token_and_account_scoping() {
        let db_path = test_db_path("clients");
        let kernel = KernelHandle::new(&db_path).unwrap();
        kernel
            .set("ristocloud.menu", json!({"dishes": []}), "test")
            .await
            .unwrap();
        kernel
            .set("subscriptions.ristocloud@user_a", json!(true), "test")
            .await
            .unwrap();
        kernel
            .set("subscriptions.ristocloud@user_b", json!(true), "test")
            .await
            .unwrap();

        let manifest = Manifest {
            name: "demo".to_string(),
            kind: "input".to_string(),
            commands: vec![crate::manifest::CommandSpec {
                name: "who".to_string(),
                description: "echo account".to_string(),
                usage: "/demo who".to_string(),
            }],
            ..Default::default()
        };
        let runtime = ModuleRuntime {
            name: "demo".to_string(),
            kind: "input".to_string(),
            commands: vec![crate::contracts::ModuleCommand::new("who", |ctx| {
                Box::pin(async move {
                    CommandReply::ok_data(
                        format!("acct={:?}", ctx.account_hash),
                        json!({"account_hash": ctx.account_hash, "args": ctx.args}),
                    )
                })
            })],
            ..Default::default()
        };
        let registry = Registry::new(vec![manifest], vec![runtime]);

        let state = ApiState {
            kernel,
            registry,
            token: Some("secret123".to_string()),
            service_name: "snus-test".to_string(),
            source: "api".to_string(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, router(state)).await.unwrap();
        });

        let base = format!("http://{}", addr);

        // 1. Test Rust SnusClient
        let rust_client = snus::api_client::SnusClient::new(&base)
            .unwrap()
            .with_token("secret123")
            .with_account_hash("user_a");
        assert!(rust_client.health().await.unwrap().ok);
        let modules = rust_client.list_modules().await.unwrap();
        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].name, "demo");

        let subs = rust_client.subscriptions().await.unwrap();
        assert_eq!(subs.get("ristocloud"), Some(&true));
        assert_eq!(subs.len(), 1);

        rust_client
            .set_private_entry("demo.note", json!({"msg": "hi"}), Some("rust-test"))
            .await
            .unwrap();
        assert_eq!(
            rust_client.get_private_entry("demo.note").await.unwrap(),
            json!({"msg": "hi"})
        );
        let err = rust_client
            .get_entry("subscriptions.ristocloud@user_b")
            .await
            .unwrap_err();
        let problem = err.downcast_ref::<snus::api_client::ApiProblem>().unwrap();
        assert_eq!(problem.status, 403);

        let reply = rust_client
            .run_command("demo", "who", vec!["arg1".to_string()])
            .await
            .unwrap();
        assert!(reply.ok);
        assert_eq!(
            reply.data,
            Some(json!({"account_hash": "user_a", "args": ["arg1"]}))
        );

        // 2. Test Python SnusClient against the same server
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let py_script = r#"
import os, sys
from snus_api import SnusClient, SnusApiError

client = SnusClient(os.environ["TEST_URL"], token="secret123", account_hash="user_a")
assert client.health()["ok"] is True
assert [m.name for m in client.list_modules()] == ["demo"]
page = client.list_entries()
keys = [e.key for e in page.data]
assert "ristocloud.menu" in keys
assert "subscriptions.ristocloud@user_a" in keys
assert "subscriptions.ristocloud@user_b" not in keys
assert client.subscriptions() == {"ristocloud": True}
assert client.get_private_entry("demo.note") == {"msg": "hi"}

try:
    client.get_entry("subscriptions.ristocloud@user_b")
    raise AssertionError("expected 403")
except SnusApiError as exc:
    assert exc.status == 403

reply = client.run_command("demo", "who", ["py"])
assert reply.ok is True
assert reply.data == {"account_hash": "user_a", "args": ["py"]}
"#;
        let output = tokio::process::Command::new("python3")
            .arg("-c")
            .arg(py_script)
            .env("PYTHONPATH", root.join("python"))
            .env("TEST_URL", &base)
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "python client test failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );

        server.abort();
        let _ = std::fs::remove_file(db_path);
    }
}
