use crate::contracts::{CommandContext, CommandReply, ModuleCommand, ModuleRuntime};
use crate::kernel::{validate_key, ChangeEvent, KernelHandle};
use crate::manifest::Manifest;
use crate::registry::Registry;
use anyhow::{anyhow, Context};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, Mutex, Notify};

const READY_TIMEOUT: Duration = Duration::from_secs(10);
const RPC_TIMEOUT: Duration = Duration::from_secs(60);

type PendingReply = oneshot::Sender<Result<Value, String>>;
type PendingMap = Arc<Mutex<HashMap<u64, PendingReply>>>;

#[derive(Clone)]
pub struct PythonBridge {
    module_name: String,
    ready: Arc<AtomicBool>,
    ready_notify: Arc<Notify>,
    has_render_notification: Arc<AtomicBool>,
    outbound: Arc<Mutex<Option<mpsc::UnboundedSender<String>>>>,
    pending: PendingMap,
    next_id: Arc<AtomicU64>,
}

impl PythonBridge {
    pub fn new(manifest: &Manifest) -> Self {
        Self {
            module_name: manifest.name.clone(),
            ready: Arc::new(AtomicBool::new(false)),
            ready_notify: Arc::new(Notify::new()),
            has_render_notification: Arc::new(AtomicBool::new(false)),
            outbound: Arc::new(Mutex::new(None)),
            pending: Arc::new(Mutex::new(HashMap::new())),
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }

    pub fn runtime(&self, manifest: &Manifest) -> ModuleRuntime {
        let mut commands = Vec::with_capacity(manifest.commands.len());
        for spec in &manifest.commands {
            let bridge = self.clone();
            commands.push(ModuleCommand::new(spec.name.clone(), move |ctx| {
                let bridge = bridge.clone();
                Box::pin(async move { bridge.invoke_command(ctx).await })
            }));
        }

        let render_bridge = self.clone();
        let avail_bridge = self.clone();
        ModuleRuntime {
            name: manifest.name.clone(),
            kind: manifest.kind.clone(),
            commands,
            render_notification: Some(Arc::new(move |event, account| {
                let bridge = render_bridge.clone();
                Box::pin(async move { bridge.render_notification(&event, account.as_deref()).await })
            })),
            has_notification_renderer: Some(Arc::new(move || {
                avail_bridge.has_render_notification.load(Ordering::Acquire)
            })),
        }
    }

    async fn wait_ready(&self) -> Result<(), String> {
        if self.ready.load(Ordering::Acquire) {
            return Ok(());
        }
        let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
        loop {
            let notified = self.ready_notify.notified();
            if self.ready.load(Ordering::Acquire) {
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(format!(
                    "python module '{}' did not become ready within {:?}",
                    self.module_name, READY_TIMEOUT
                ));
            }
            if tokio::time::timeout(remaining, notified).await.is_err() {
                if self.ready.load(Ordering::Acquire) {
                    return Ok(());
                }
                return Err(format!(
                    "python module '{}' did not become ready within {:?}",
                    self.module_name, READY_TIMEOUT
                ));
            }
        }
    }

    async fn send_line(&self, payload: &Value) -> Result<(), String> {
        let line = serde_json::to_string(payload).map_err(|e| e.to_string())?;
        let tx = {
            let guard = self.outbound.lock().await;
            guard.clone()
        };
        let Some(tx) = tx else {
            return Err(format!("python module '{}' is not running", self.module_name));
        };
        tx.send(line)
            .map_err(|_| format!("python module '{}' stdin closed", self.module_name))
    }

    async fn send_request(&self, method: &str, params: Value) -> Result<Value, String> {
        self.wait_ready().await?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock().await;
            pending.insert(id, tx);
        }
        let payload = json!({
            "type": "req",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(err) = self.send_line(&payload).await {
            self.pending.lock().await.remove(&id);
            return Err(err);
        }
        match tokio::time::timeout(RPC_TIMEOUT, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(format!(
                "python module '{}' closed before replying",
                self.module_name
            )),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(format!(
                    "python module '{}' timed out handling '{}'",
                    self.module_name, method
                ))
            }
        }
    }

    pub async fn invoke_command(&self, ctx: CommandContext) -> CommandReply {
        let params = json!({
            "command": ctx.command,
            "args": ctx.args,
            "account_hash": ctx.account_hash,
            "config": ctx.config,
        });
        match self.send_request("command", params).await {
            Ok(value) => serde_json::from_value(value).unwrap_or_else(|e| {
                CommandReply::err(format!("invalid reply from python module: {}", e))
            }),
            Err(e) => CommandReply::err(e),
        }
    }

    pub async fn render_notification(
        &self,
        event: &ChangeEvent,
        account_hash: Option<&str>,
    ) -> Option<String> {
        if !self.has_render_notification.load(Ordering::Acquire) {
            return None;
        }
        let params = json!({
            "event": {
                "key": event.key,
                "old": event.old,
                "new": event.new,
                "source": event.source,
            },
            "account_hash": account_hash,
        });
        match self.send_request("render_notification", params).await {
            Ok(value) => value
                .get("text")
                .and_then(Value::as_str)
                .map(str::to_owned),
            Err(e) => {
                log::warn!(
                    "{}: python render_notification failed: {}",
                    self.module_name,
                    e
                );
                None
            }
        }
    }

    pub async fn send_event(&self, event: &ChangeEvent) {
        if let Err(e) = self.wait_ready().await {
            log::warn!(
                "{}: dropping event '{}': {}",
                self.module_name,
                event.key,
                e
            );
            return;
        }
        let payload = json!({
            "type": "event",
            "event": {
                "key": event.key,
                "old": event.old,
                "new": event.new,
                "source": event.source,
            }
        });
        if let Err(e) = self.send_line(&payload).await {
            log::warn!("{}: failed to forward event: {}", self.module_name, e);
        }
    }

    async fn clear_connection(&self, reason: &str) {
        self.ready.store(false, Ordering::Release);
        *self.outbound.lock().await = None;
        let mut pending = self.pending.lock().await;
        for (_, tx) in pending.drain() {
            let _ = tx.send(Err(reason.to_string()));
        }
    }

    pub async fn run(
        &self,
        root: PathBuf,
        module_dir: PathBuf,
        entrypoint: PathBuf,
        handle: KernelHandle,
        manifest: Manifest,
        registry: Registry,
    ) -> anyhow::Result<()> {
        let python_bin = resolve_python_bin(&root, &module_dir, &manifest);
        let python_path = build_python_path(&root, &module_dir);

        let mut cmd = Command::new(&python_bin);
        cmd.arg("-u")
            .arg(&entrypoint)
            .current_dir(&root)
            .env("PYTHONPATH", python_path)
            .env("PYTHONUNBUFFERED", "1")
            .env("SNUS_ROOT", &root)
            .env("SNUS_MODULE_DIR", &module_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().with_context(|| {
            format!(
                "failed to spawn python module '{}' with '{} {}'",
                manifest.name,
                python_bin,
                entrypoint.display()
            )
        })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("python child missing stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("python child missing stdout"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| anyhow!("python child missing stderr"))?;

        let (tx, mut rx_out) = mpsc::unbounded_channel::<String>();
        *self.outbound.lock().await = Some(tx.clone());

        let writer_name = manifest.name.clone();
        let writer_task = tokio::spawn(async move {
            let mut stdin = stdin;
            while let Some(line) = rx_out.recv().await {
                if let Err(e) = stdin.write_all(line.as_bytes()).await {
                    log::debug!("{}: stdin write failed: {}", writer_name, e);
                    break;
                }
                if let Err(e) = stdin.write_all(b"\n").await {
                    log::debug!("{}: stdin newline failed: {}", writer_name, e);
                    break;
                }
                if let Err(e) = stdin.flush().await {
                    log::debug!("{}: stdin flush failed: {}", writer_name, e);
                    break;
                }
            }
        });

        let stderr_name = manifest.name.clone();
        let stderr_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                log::info!("[py:{}] {}", stderr_name, line);
            }
        });

        let reader_bridge = self.clone();
        let reader_handle = handle.clone();
        let reader_manifest = manifest.clone();
        let reader_registry = registry.clone();
        let reader_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let msg: Value = match serde_json::from_str(trimmed) {
                    Ok(v) => v,
                    Err(e) => {
                        log::warn!(
                            "{}: ignoring non-JSON stdout from python ({}): {}",
                            reader_manifest.name,
                            e,
                            trimmed
                        );
                        continue;
                    }
                };
                match msg.get("type").and_then(Value::as_str) {
                    Some("ready") => {
                        let has_renderer = msg
                            .get("has_render_notification")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        reader_bridge
                            .has_render_notification
                            .store(has_renderer, Ordering::Release);
                        reader_bridge.ready.store(true, Ordering::Release);
                        reader_bridge.ready_notify.notify_waiters();
                    }
                    Some("res") => {
                        let Some(id) = msg.get("id").and_then(Value::as_u64) else {
                            continue;
                        };
                        let outcome = if msg.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                            Ok(msg.get("result").cloned().unwrap_or(Value::Null))
                        } else {
                            Err(msg
                                .get("error")
                                .and_then(Value::as_str)
                                .unwrap_or("python request failed")
                                .to_string())
                        };
                        if let Some(tx) = reader_bridge.pending.lock().await.remove(&id) {
                            let _ = tx.send(outcome);
                        }
                    }
                    Some("req") => {
                        let req_bridge = reader_bridge.clone();
                        let req_handle = reader_handle.clone();
                        let req_manifest = reader_manifest.clone();
                        let req_registry = reader_registry.clone();
                        tokio::spawn(async move {
                            handle_python_request(
                                &req_bridge,
                                &req_handle,
                                &req_manifest,
                                &req_registry,
                                msg,
                            )
                            .await;
                        });
                    }
                    Some("log") => {
                        let level = msg.get("level").and_then(Value::as_str).unwrap_or("info");
                        let text = msg.get("message").and_then(Value::as_str).unwrap_or("");
                        match level {
                            "error" => log::error!("[py:{}] {}", reader_manifest.name, text),
                            "warn" | "warning" => {
                                log::warn!("[py:{}] {}", reader_manifest.name, text)
                            }
                            "debug" => log::debug!("[py:{}] {}", reader_manifest.name, text),
                            _ => log::info!("[py:{}] {}", reader_manifest.name, text),
                        }
                    }
                    other => {
                        log::warn!(
                            "{}: unknown python message type {:?}",
                            reader_manifest.name,
                            other
                        );
                    }
                }
            }
            reader_bridge
                .clear_connection("python stdout closed")
                .await;
        });

        self.send_line(&json!({
            "type": "init",
            "manifest": manifest,
        }))
        .await
        .map_err(|e| anyhow!(e))?;

        let watch_keys = manifest_watch_keys(&manifest);
        let mut rx_events = handle.subscribe(&watch_keys).await;

        let status = loop {
            tokio::select! {
                maybe_event = rx_events.recv() => {
                    match maybe_event {
                        Some(event) => self.send_event(&event).await,
                        None => break child.wait().await?,
                    }
                }
                wait_res = child.wait() => {
                    break wait_res?;
                }
            }
        };

        self.clear_connection("python process exited").await;
        drop(tx);
        let _ = reader_task.await;
        let _ = stderr_task.await;
        let _ = writer_task.await;

        if !status.success() {
            return Err(anyhow!(
                "python module '{}' exited with status {}",
                manifest.name,
                status
            ));
        }
        Ok(())
    }
}

async fn handle_python_request(
    bridge: &PythonBridge,
    handle: &KernelHandle,
    manifest: &Manifest,
    registry: &Registry,
    msg: Value,
) {
    let req_id = msg.get("id").and_then(Value::as_u64);
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

    let result = dispatch_host_rpc(handle, manifest, registry, method, params).await;
    let Some(id) = req_id else {
        return;
    };
    let response = match result {
        Ok(value) => json!({ "type": "res", "id": id, "ok": true, "result": value }),
        Err(err) => json!({ "type": "res", "id": id, "ok": false, "error": err.to_string() }),
    };
    if let Err(e) = bridge.send_line(&response).await {
        log::debug!("{}: failed sending RPC response: {}", manifest.name, e);
    }
}

async fn dispatch_host_rpc(
    handle: &KernelHandle,
    manifest: &Manifest,
    registry: &Registry,
    method: &str,
    params: Value,
) -> anyhow::Result<Value> {
    match method {
        "kernel.get" => {
            let key = params
                .get("key")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("missing 'key'"))?;
            validate_key(key)?;
            let value = handle.get(key).await?;
            Ok(json!({ "value": value }))
        }
        "kernel.set" => {
            let key = params
                .get("key")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("missing 'key'"))?;
            let value = params
                .get("value")
                .cloned()
                .ok_or_else(|| anyhow!("missing 'value'"))?;
            let source = params
                .get("source")
                .and_then(Value::as_str)
                .unwrap_or(&manifest.name);
            let old = handle.set(key, value, source).await?;
            Ok(json!({ "old": old }))
        }
        "kernel.list_by_prefix" => {
            let prefix = params.get("prefix").and_then(Value::as_str).unwrap_or("");
            let rows = handle.list_by_prefix(prefix).await?;
            Ok(json!({ "entries": rows }))
        }
        "kernel.list_keys" => {
            let prefix = params.get("prefix").and_then(Value::as_str);
            let keys = handle.list_keys(prefix).await?;
            Ok(json!({ "keys": keys }))
        }
        "registry.list_modules" => {
            let modules = registry
                .module_names()
                .into_iter()
                .filter_map(|name| {
                    let m = registry.manifest(&name)?;
                    Some(json!({
                        "name": m.name,
                        "kind": m.kind,
                        "commands": m.commands,
                        "has_notification_renderer": registry.has_notification_renderer(&name),
                    }))
                })
                .collect::<Vec<_>>();
            Ok(json!({ "modules": modules }))
        }
        "registry.dispatch_command" => {
            let module = params
                .get("module")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("missing 'module'"))?;
            let command = params
                .get("command")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("missing 'command'"))?;
            let args = params
                .get("args")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let account_hash = params
                .get("account_hash")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let reply = registry
                .dispatch_command(handle.clone(), module, command, args, account_hash)
                .await;
            Ok(serde_json::to_value(reply)?)
        }
        "registry.render_notification" => {
            let module = params
                .get("module")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("missing 'module'"))?;
            let raw_event = params
                .get("event")
                .ok_or_else(|| anyhow!("missing 'event'"))?;
            let event = ChangeEvent {
                key: raw_event
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                old: raw_event.get("old").cloned().filter(|v| !v.is_null()),
                new: raw_event.get("new").cloned().unwrap_or(Value::Null),
                source: raw_event
                    .get("source")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            };
            let account_hash = params.get("account_hash").and_then(Value::as_str);
            let text = registry
                .render_notification(module, &event, account_hash)
                .await;
            Ok(json!({ "text": text }))
        }
        "registry.help" => {
            let module = params
                .get("module")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("missing 'module'"))?;
            Ok(json!({ "help": registry.help(module) }))
        }
        "registry.subscription_start" => {
            let module = params
                .get("module")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("missing 'module'"))?;
            Ok(json!({ "text": registry.subscription_start(module) }))
        }
        other => Err(anyhow!("unknown host RPC method '{}'", other)),
    }
}

fn manifest_watch_keys(manifest: &Manifest) -> Vec<String> {
    if manifest.on_change.is_empty() {
        manifest.entries.clone()
    } else {
        manifest.on_change.keys().cloned().collect()
    }
}

pub fn resolve_entrypoint(
    module_dir: &Path,
    manifest: &Manifest,
) -> anyhow::Result<Option<PathBuf>> {
    if manifest.runtime.as_deref() == Some("rust") {
        return Ok(None);
    }
    if let Some(entrypoint) = manifest
        .entrypoint
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        let path = module_dir.join(entrypoint);
        if path.is_file() {
            return Ok(Some(path));
        }
        return Err(anyhow!(
            "python module '{}' entrypoint '{}' not found in {}",
            manifest.name,
            entrypoint,
            module_dir.display()
        ));
    }

    let candidates = [
        format!("{}.py", manifest.name),
        "module.py".to_string(),
        "main.py".to_string(),
    ];
    if let Some(found) = candidates
        .into_iter()
        .map(|file| module_dir.join(file))
        .find(|path| path.is_file())
    {
        return Ok(Some(found));
    }

    if manifest.runtime.as_deref() == Some("python") {
        return Err(anyhow!(
            "python module '{}' needs {}.py, module.py, or main.py in {}",
            manifest.name,
            manifest.name,
            module_dir.display()
        ));
    }
    Ok(None)
}

pub fn resolve_python_bin(root: &Path, module_dir: &Path, manifest: &Manifest) -> String {
    if let Some(env_key) = manifest
        .config
        .get("python_env")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        if let Ok(val) = std::env::var(env_key) {
            if !val.trim().is_empty() {
                return val;
            }
        }
    }
    if let Some(bin) = manifest
        .config
        .get("python")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return bin.to_string();
    }
    if let Ok(val) = std::env::var("SNUS_PYTHON") {
        if !val.trim().is_empty() {
            return val;
        }
    }
    for base in [module_dir, root] {
        for rel in [".venv/bin/python3", ".venv/bin/python"] {
            let candidate = base.join(rel);
            if candidate.is_file() {
                return candidate.to_string_lossy().into_owned();
            }
        }
    }
    "python3".to_string()
}

fn build_python_path(root: &Path, module_dir: &Path) -> OsString {
    let mut paths = vec![root.join("python"), module_dir.to_path_buf()];
    if let Some(existing) = std::env::var_os("PYTHONPATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(paths).unwrap_or_else(|_| root.join("python").into_os_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::CommandSpec;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "snus_py_{}_{}_{}",
            name,
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn python_module_handles_commands_events_notifications_and_kernel_rpc() {
        let dir = test_temp_dir("integration");
        let db_path = dir.join("test.sqlite");
        let module_dir = dir.join("inputs/pydemo");
        std::fs::create_dir_all(&module_dir).unwrap();

        let script = r#"
import snus

mod = snus.Module()

@mod.command("greet")
def cmd_greet(ctx):
    who = ctx.args[0] if ctx.args else "world"
    ctx.set("pydemo.greeting", {"who": who, "by": ctx.account_hash})
    stored = ctx.get("pydemo.greeting")
    return snus.ok(f"hi {who}", data=stored)

@mod.on_change("pydemo.trigger")
def on_trigger(event):
    mod.set("pydemo.seen", {"new": event.new, "source": event.source})

@mod.render_notification
def render(event, account_hash):
    return f"pydemo[{account_hash or 'anon'}]: {event.key}={event.new}"

mod.run()
"#;
        let entrypoint = module_dir.join("pydemo.py");
        std::fs::write(&entrypoint, script).unwrap();

        let manifest = Manifest {
            name: "pydemo".to_string(),
            kind: "input".to_string(),
            runtime: Some("python".to_string()),
            entries: vec![
                "pydemo.greeting".to_string(),
                "pydemo.trigger".to_string(),
                "pydemo.seen".to_string(),
            ],
            on_change: [("pydemo.trigger".to_string(), crate::manifest::ChangeHandler::Name("on_trigger".to_string()))]
                .into_iter()
                .collect(),
            commands: vec![CommandSpec {
                name: "greet".to_string(),
                description: "Greet someone".to_string(),
                usage: "/pydemo greet <name>".to_string(),
            }],
            ..Default::default()
        };

        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let handle = KernelHandle::new(&db_path).unwrap();
        handle.ensure_keys(&manifest.entries).await.unwrap();

        let bridge = PythonBridge::new(&manifest);
        let runtime = bridge.runtime(&manifest);
        let registry = Registry::new(vec![manifest.clone()], vec![runtime]);

        let run_bridge = bridge.clone();
        let run_handle = handle.clone();
        let run_manifest = manifest.clone();
        let run_registry = registry.clone();
        let task = tokio::spawn(async move {
            run_bridge
                .run(
                    root,
                    module_dir,
                    entrypoint,
                    run_handle,
                    run_manifest,
                    run_registry,
                )
                .await
        });

        // 1. Command dispatch with nested kernel.set & kernel.get
        let reply = registry
            .dispatch_command(
                handle.clone(),
                "pydemo",
                "greet",
                vec!["alice".to_string()],
                Some("acct1".to_string()),
            )
            .await;
        assert!(reply.ok, "unexpected error: {}", reply.text);
        assert_eq!(reply.text, "hi alice");
        assert_eq!(reply.data, Some(json!({"who": "alice", "by": "acct1"})));
        assert!(registry.has_notification_renderer("pydemo"));

        // 2. Notification rendering
        let rendered = registry
            .render_notification(
                "pydemo",
                &ChangeEvent {
                    key: "pydemo.greeting".to_string(),
                    old: None,
                    new: json!("hello"),
                    source: "test".to_string(),
                },
                Some("acct1"),
            )
            .await;
        assert_eq!(
            rendered.as_deref(),
            Some("pydemo[acct1]: pydemo.greeting=hello")
        );

        // 3. on_change event delivery -> Python writes pydemo.seen
        handle
            .set("pydemo.trigger", json!({"count": 42}), "test-src")
            .await
            .unwrap();

        let mut seen = None;
        for _ in 0..40 {
            if let Some(val) = handle.get("pydemo.seen").await.unwrap() {
                if !val.is_null() {
                    seen = Some(val);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(
            seen,
            Some(json!({"new": {"count": 42}, "source": "test-src"}))
        );

        task.abort();
        let _ = task.await;
        let _ = std::fs::remove_dir_all(dir);
    }
}
