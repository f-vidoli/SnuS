use anyhow::anyhow;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct HealthResponse {
    pub ok: bool,
    pub service: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct CommandInfo {
    pub name: String,
    pub description: String,
    pub usage: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ModuleInfo {
    pub name: String,
    pub kind: String,
    pub commands: Vec<CommandInfo>,
    pub has_notification_renderer: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct CommandReply {
    pub ok: bool,
    pub text: String,
    #[serde(default)]
    pub data: Option<Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Entry {
    pub key: String,
    pub value: Value,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct EntryPage {
    pub data: Vec<Entry>,
    pub offset: usize,
    pub limit: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ApiProblem {
    #[serde(default)]
    pub title: String,
    pub status: u16,
    #[serde(default)]
    pub detail: String,
}

impl fmt::Display for ApiProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HTTP {} ({}): {}", self.status, self.title, self.detail)
    }
}

impl std::error::Error for ApiProblem {}

#[derive(Debug, Clone)]
struct ClientConfig {
    base_url: String,
    token: Option<String>,
    account_hash: Option<String>,
}

impl ClientConfig {
    fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            token: None,
            account_hash: None,
        }
    }

    fn from_env() -> Self {
        let base_url = std::env::var("SNUS_API_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "http://127.0.0.1:8080".to_string());
        let token = normalize_opt(std::env::var("SNUS_API_TOKEN").ok());
        let account_hash = normalize_opt(std::env::var("SNUS_ACCOUNT_HASH").ok());
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            token,
            account_hash,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    fn headers(&self) -> anyhow::Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        if let Some(token) = &self.token {
            let value = HeaderValue::from_str(&format!("Bearer {}", token))
                .map_err(|e| anyhow!("invalid API token header: {}", e))?;
            headers.insert(AUTHORIZATION, value);
        }
        if let Some(account) = &self.account_hash {
            let value = HeaderValue::from_str(account)
                .map_err(|e| anyhow!("invalid account_hash header: {}", e))?;
            headers.insert("X-Account-Hash", value);
        }
        Ok(headers)
    }

    fn private_key(&self, base_key: &str) -> anyhow::Result<String> {
        let Some(account) = self.account_hash.as_deref() else {
            return Err(anyhow!("account_hash is required for private entries"));
        };
        Ok(format!("{}@{}", base_key, account))
    }
}

fn normalize_opt(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn parse_error(status: StatusCode, raw: &str) -> anyhow::Error {
    if let Ok(problem) = serde_json::from_str::<ApiProblem>(raw) {
        return anyhow::Error::new(problem);
    }
    let title = status.canonical_reason().unwrap_or("Request failed");
    anyhow!("HTTP {} ({}): {}", status.as_u16(), title, raw)
}

fn subscriptions_from_page(
    page: EntryPage,
    prefix: &str,
    account_hash: &str,
) -> BTreeMap<String, bool> {
    let suffix = format!("@{}", account_hash);
    let mut out = BTreeMap::new();
    for entry in page.data {
        if let Some(rest) = entry.key.strip_prefix(prefix) {
            if let Some(module) = rest.strip_suffix(&suffix) {
                if !module.is_empty() {
                    out.insert(module.to_string(), entry.value.as_bool().unwrap_or(false));
                }
            }
        }
    }
    out
}

/// Async Rust client for the SnuS HTTP API.
#[derive(Clone)]
pub struct SnusClient {
    http: reqwest::Client,
    cfg: ClientConfig,
}

impl SnusClient {
    pub fn new(base_url: impl Into<String>) -> anyhow::Result<Self> {
        Ok(Self {
            http: reqwest::Client::new(),
            cfg: ClientConfig::new(base_url),
        })
    }

    pub fn from_env() -> anyhow::Result<Self> {
        Ok(Self {
            http: reqwest::Client::new(),
            cfg: ClientConfig::from_env(),
        })
    }

    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.cfg.token = normalize_opt(Some(token.into()));
        self
    }

    pub fn with_account_hash(mut self, account_hash: impl Into<String>) -> Self {
        self.cfg.account_hash = normalize_opt(Some(account_hash.into()));
        self
    }

    pub async fn health(&self) -> anyhow::Result<HealthResponse> {
        let resp = self.http.get(self.cfg.url("/health")).send().await?;
        decode_json(resp).await
    }

    pub async fn list_modules(&self) -> anyhow::Result<Vec<ModuleInfo>> {
        let resp = self
            .http
            .get(self.cfg.url("/v1/modules"))
            .headers(self.cfg.headers()?)
            .send()
            .await?;
        decode_json(resp).await
    }

    pub async fn run_command(
        &self,
        module: &str,
        command: &str,
        args: Vec<String>,
    ) -> anyhow::Result<CommandReply> {
        let path = format!("/v1/modules/{}/commands/{}", module, command);
        let body = json!({
            "args": args,
            "account_hash": self.cfg.account_hash,
        });
        let resp = self
            .http
            .post(self.cfg.url(&path))
            .headers(self.cfg.headers()?)
            .json(&body)
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if status.is_success() || status == StatusCode::BAD_REQUEST {
            if let Ok(reply) = serde_json::from_str::<CommandReply>(&text) {
                return Ok(reply);
            }
        }
        Err(parse_error(status, &text))
    }

    pub async fn list_entries(
        &self,
        prefix: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> anyhow::Result<EntryPage> {
        let mut req = self
            .http
            .get(self.cfg.url("/v1/entries"))
            .headers(self.cfg.headers()?)
            .query(&[("offset", offset), ("limit", limit)]);
        if let Some(prefix) = prefix {
            req = req.query(&[("prefix", prefix)]);
        }
        let resp = req.send().await?;
        decode_json(resp).await
    }

    pub async fn get_entry(&self, key: &str) -> anyhow::Result<Value> {
        let path = format!("/v1/entries/{}", key);
        let resp = self
            .http
            .get(self.cfg.url(&path))
            .headers(self.cfg.headers()?)
            .send()
            .await?;
        decode_json(resp).await
    }

    pub async fn set_entry(
        &self,
        key: &str,
        value: Value,
        source: Option<&str>,
    ) -> anyhow::Result<CommandReply> {
        let path = format!("/v1/entries/{}", key);
        let mut body = json!({ "value": value });
        if let Some(src) = source {
            body["source"] = Value::String(src.to_string());
        }
        let resp = self
            .http
            .put(self.cfg.url(&path))
            .headers(self.cfg.headers()?)
            .json(&body)
            .send()
            .await?;
        decode_json(resp).await
    }

    pub async fn get_private_entry(&self, base_key: &str) -> anyhow::Result<Value> {
        let key = self.cfg.private_key(base_key)?;
        self.get_entry(&key).await
    }

    pub async fn set_private_entry(
        &self,
        base_key: &str,
        value: Value,
        source: Option<&str>,
    ) -> anyhow::Result<CommandReply> {
        let key = self.cfg.private_key(base_key)?;
        self.set_entry(&key, value, source).await
    }

    pub async fn subscriptions(&self) -> anyhow::Result<BTreeMap<String, bool>> {
        let Some(account) = self.cfg.account_hash.as_deref() else {
            return Err(anyhow!("account_hash is required to query subscriptions"));
        };
        let page = self.list_entries(Some("subscriptions."), 0, 500).await?;
        Ok(subscriptions_from_page(page, "subscriptions.", account))
    }
}

async fn decode_json<T: serde::de::DeserializeOwned>(resp: reqwest::Response) -> anyhow::Result<T> {
    let status = resp.status();
    let text = resp.text().await?;
    if status.is_success() {
        Ok(serde_json::from_str(&text)?)
    } else {
        Err(parse_error(status, &text))
    }
}

/// Blocking Rust client for scripts and non-async callers.
#[derive(Clone)]
pub struct BlockingSnusClient {
    http: reqwest::blocking::Client,
    cfg: ClientConfig,
}

impl BlockingSnusClient {
    pub fn new(base_url: impl Into<String>) -> anyhow::Result<Self> {
        Ok(Self {
            http: reqwest::blocking::Client::new(),
            cfg: ClientConfig::new(base_url),
        })
    }

    pub fn from_env() -> anyhow::Result<Self> {
        Ok(Self {
            http: reqwest::blocking::Client::new(),
            cfg: ClientConfig::from_env(),
        })
    }

    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.cfg.token = normalize_opt(Some(token.into()));
        self
    }

    pub fn with_account_hash(mut self, account_hash: impl Into<String>) -> Self {
        self.cfg.account_hash = normalize_opt(Some(account_hash.into()));
        self
    }

    pub fn health(&self) -> anyhow::Result<HealthResponse> {
        let resp = self.http.get(self.cfg.url("/health")).send()?;
        decode_blocking_json(resp)
    }

    pub fn list_modules(&self) -> anyhow::Result<Vec<ModuleInfo>> {
        let resp = self
            .http
            .get(self.cfg.url("/v1/modules"))
            .headers(self.cfg.headers()?)
            .send()?;
        decode_blocking_json(resp)
    }

    pub fn run_command(
        &self,
        module: &str,
        command: &str,
        args: Vec<String>,
    ) -> anyhow::Result<CommandReply> {
        let path = format!("/v1/modules/{}/commands/{}", module, command);
        let body = json!({
            "args": args,
            "account_hash": self.cfg.account_hash,
        });
        let resp = self
            .http
            .post(self.cfg.url(&path))
            .headers(self.cfg.headers()?)
            .json(&body)
            .send()?;
        let status = resp.status();
        let text = resp.text()?;
        if status.is_success() || status == StatusCode::BAD_REQUEST {
            if let Ok(reply) = serde_json::from_str::<CommandReply>(&text) {
                return Ok(reply);
            }
        }
        Err(parse_error(status, &text))
    }

    pub fn list_entries(
        &self,
        prefix: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> anyhow::Result<EntryPage> {
        let mut req = self
            .http
            .get(self.cfg.url("/v1/entries"))
            .headers(self.cfg.headers()?)
            .query(&[("offset", offset), ("limit", limit)]);
        if let Some(prefix) = prefix {
            req = req.query(&[("prefix", prefix)]);
        }
        let resp = req.send()?;
        decode_blocking_json(resp)
    }

    pub fn get_entry(&self, key: &str) -> anyhow::Result<Value> {
        let path = format!("/v1/entries/{}", key);
        let resp = self
            .http
            .get(self.cfg.url(&path))
            .headers(self.cfg.headers()?)
            .send()?;
        decode_blocking_json(resp)
    }

    pub fn set_entry(
        &self,
        key: &str,
        value: Value,
        source: Option<&str>,
    ) -> anyhow::Result<CommandReply> {
        let path = format!("/v1/entries/{}", key);
        let mut body = json!({ "value": value });
        if let Some(src) = source {
            body["source"] = Value::String(src.to_string());
        }
        let resp = self
            .http
            .put(self.cfg.url(&path))
            .headers(self.cfg.headers()?)
            .json(&body)
            .send()?;
        decode_blocking_json(resp)
    }

    pub fn get_private_entry(&self, base_key: &str) -> anyhow::Result<Value> {
        let key = self.cfg.private_key(base_key)?;
        self.get_entry(&key)
    }

    pub fn set_private_entry(
        &self,
        base_key: &str,
        value: Value,
        source: Option<&str>,
    ) -> anyhow::Result<CommandReply> {
        let key = self.cfg.private_key(base_key)?;
        self.set_entry(&key, value, source)
    }

    pub fn subscriptions(&self) -> anyhow::Result<BTreeMap<String, bool>> {
        let Some(account) = self.cfg.account_hash.as_deref() else {
            return Err(anyhow!("account_hash is required to query subscriptions"));
        };
        let page = self.list_entries(Some("subscriptions."), 0, 500)?;
        Ok(subscriptions_from_page(page, "subscriptions.", account))
    }
}

fn decode_blocking_json<T: serde::de::DeserializeOwned>(
    resp: reqwest::blocking::Response,
) -> anyhow::Result<T> {
    let status = resp.status();
    let text = resp.text()?;
    if status.is_success() {
        Ok(serde_json::from_str(&text)?)
    } else {
        Err(parse_error(status, &text))
    }
}
