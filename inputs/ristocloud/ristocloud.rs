pub mod client;

use crate::contracts::{sync_renderer, CommandContext, CommandReply, ModuleCommand, ModuleRuntime};
use crate::kernel::{matches_pattern, ChangeEvent, KernelHandle};
use crate::manifest::{config_string, config_u64, configured_env_or_string, Manifest};
use crate::registry::{BoxFuture, Registry};
use serde_json::{json, Value};
use std::time::Duration;

pub fn runtime() -> ModuleRuntime {
    ModuleRuntime {
        commands: vec![
            ModuleCommand::new("menu", handle_menu),
            ModuleCommand::new("status", handle_status),
            ModuleCommand::new("refresh", handle_refresh),
        ],
        render_notification: sync_renderer(render_notification),
        ..Default::default()
    }
}

fn poll_secs(config: &Value) -> anyhow::Result<u64> {
    let env_key = config_string(config, "poll_secs_env")?;
    if let Ok(value) = std::env::var(env_key) {
        if let Ok(value) = value.parse::<u64>() {
            return Ok(value);
        }
    }
    config_u64(config, "poll_secs")
}

fn menu_entry(config: &Value) -> anyhow::Result<String> {
    config_string(config, "menu_entry")
}

fn status_entry(config: &Value) -> anyhow::Result<String> {
    config_string(config, "status_entry")
}

pub async fn run(handle: KernelHandle, manifest: Manifest, _registry: Registry) -> anyhow::Result<()> {
    let mut rx = handle.subscribe(&manifest_watch_keys(&manifest)).await;
    let config = manifest.config.clone();
    let poll_secs = poll_secs(&config)?;

    let handle_poll = handle.clone();
    let poll_config = config.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(poll_secs)).await;
            if let Err(e) = refresh(&handle_poll, "poll", &poll_config).await {
                log::warn!("ristocloud: poll refresh failed: {}", e);
            }
        }
    });

    if let Err(e) = refresh(&handle, "startup", &config).await {
        log::warn!("ristocloud: startup refresh failed: {}", e);
    }

    while let Some(event) = rx.recv().await {
        dispatch_change(&manifest, &event).await;
    }
    Ok(())
}

fn manifest_watch_keys(manifest: &Manifest) -> Vec<String> {
    if manifest.on_change.is_empty() {
        manifest.entries.clone()
    } else {
        manifest.on_change.keys().cloned().collect()
    }
}

async fn dispatch_change(manifest: &Manifest, event: &ChangeEvent) {
    if let Some(handler) = manifest.on_change.get(&event.key) {
        call_handler(handler.name(), event).await;
    } else {
        for (pattern, handler) in &manifest.on_change {
            if matches_pattern(pattern, &event.key) {
                call_handler(handler.name(), event).await;
            }
        }
    }
}

async fn call_handler(func: &str, event: &ChangeEvent) {
    match func {
        "on_menu_changed" => on_menu_changed(event).await,
        other => log::warn!(
            "ristocloud: unknown handler '{}' for key '{}'",
            other,
            event.key
        ),
    }
}

async fn on_menu_changed(event: &ChangeEvent) {
    log::info!("ristocloud: {} updated by {}", event.key, event.source);
}

pub async fn refresh(
    handle: &KernelHandle,
    source: &str,
    config: &Value,
) -> anyhow::Result<()> {
    let link = configured_env_or_string(config, "link_env", "link")?;
    let menu_entry = menu_entry(config)?;
    let status_entry = status_entry(config)?;
    let link_for_task = link.clone();
    let result = tokio::task::spawn_blocking(move || client::get_menu(&link_for_task)).await?;
    match result {
        Ok(menu) => {
            handle.set(&menu_entry, menu.clone(), source).await?;
            handle
                .set(
                    &status_entry,
                    json!({"ok": true, "link": link, "source": source, "updated": true}),
                    source,
                )
                .await?;
            Ok(())
        }
        Err(e) => {
            handle
                .set(
                    &status_entry,
                    json!({"ok": false, "link": link, "error": e.to_string(), "source": source}),
                    source,
                )
                .await?;
            Err(anyhow::anyhow!(e.to_string()))
        }
    }
}

fn render_notification(event: &ChangeEvent, account_hash: Option<&str>) -> String {
    render_menu(&event.new, account_hash)
}

pub fn render_menu(v: &Value, account_hash: Option<&str>) -> String {
    let link = v.get("link").and_then(|x| x.as_str()).unwrap_or("");
    let mut lines = vec![format!(
        "RistoCloud menu{}",
        if link.is_empty() {
            String::new()
        } else {
            format!(" ({})", link)
        }
    )];
    if let Some(dishes) = v.get("dishes").and_then(|d| d.as_array()) {
        let mut current = String::new();
        for d in dishes.iter().take(20) {
            let course = d.get("course").and_then(|x| x.as_str()).unwrap_or("");
            let name = d.get("name").and_then(|x| x.as_str()).unwrap_or("?");
            let kcal = d.get("kcal").and_then(|x| x.as_f64()).unwrap_or(0.0);
            if course != current {
                current = course.to_string();
                if !current.is_empty() {
                    lines.push(format!("\n[{}]", current));
                }
            }
            lines.push(format!("- {} ({:.0} kcal)", name, kcal));
        }
        if dishes.len() > 20 {
            lines.push(format!("... and {} more", dishes.len() - 20));
        }
        if let Some(total) = v.get("total") {
            let kcal = total.get("kcal").and_then(|x| x.as_f64()).unwrap_or(0.0);
            lines.push(format!("\nTotal: {:.0} kcal", kcal));
        }
    } else if let Some(err) = v.get("error").and_then(|x| x.as_str()) {
        lines.push(format!("Error: {}", err));
    } else {
        lines.push("No menu data available.".to_string());
    }
    if let Some(_account_hash) = account_hash {
        let _ = _account_hash;
    }
    lines.join("\n")
}

fn handle_menu(ctx: CommandContext) -> BoxFuture<CommandReply> {
    Box::pin(async move {
        let key = match menu_entry(&ctx.config) {
            Ok(key) => key,
            Err(e) => return CommandReply::err(e.to_string()),
        };
        match ctx.kernel.get(&key).await {
            Ok(Some(menu)) => {
                CommandReply::ok_data(render_menu(&menu, ctx.account_hash.as_deref()), menu)
            }
            Ok(None) => {
                let _ = refresh(&ctx.kernel, "command", &ctx.config).await;
                match ctx.kernel.get(&key).await {
                    Ok(Some(menu)) => {
                        CommandReply::ok_data(render_menu(&menu, ctx.account_hash.as_deref()), menu)
                    }
                    _ => CommandReply::err(
                        "No menu available yet. Try the module command 'refresh'.",
                    ),
                }
            }
            Err(e) => CommandReply::err(format!("Failed to read menu: {}", e)),
        }
    })
}

fn handle_status(ctx: CommandContext) -> BoxFuture<CommandReply> {
    Box::pin(async move {
        let key = match status_entry(&ctx.config) {
            Ok(key) => key,
            Err(e) => return CommandReply::err(e.to_string()),
        };
        match ctx.kernel.get(&key).await {
            Ok(Some(v)) => CommandReply::ok_data(format!("ristocloud status: {}", v), v),
            Ok(None) => CommandReply::ok("No status yet."),
            Err(e) => CommandReply::err(format!("Failed to read status: {}", e)),
        }
    })
}

fn handle_refresh(ctx: CommandContext) -> BoxFuture<CommandReply> {
    Box::pin(async move {
        let key = match menu_entry(&ctx.config) {
            Ok(key) => key,
            Err(e) => return CommandReply::err(e.to_string()),
        };
        match refresh(&ctx.kernel, "command", &ctx.config).await {
            Ok(_) => match ctx.kernel.get(&key).await {
                Ok(Some(menu)) => {
                    CommandReply::ok_data(render_menu(&menu, ctx.account_hash.as_deref()), menu)
                }
                _ => CommandReply::ok("Menu refreshed."),
            },
            Err(e) => CommandReply::err(format!("Refresh failed: {}", e)),
        }
    })
}
