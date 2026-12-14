use crate::contracts::{CommandReply, ModuleRuntime};
use crate::kernel::{scoped_key, ChangeEvent, KernelHandle};
use crate::manifest::{config_string, configured_env_or_string, Manifest};
use crate::registry::Registry;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use teloxide::prelude::*;
use teloxide::types::{BotCommand, BotCommandScope, Recipient};
use tokio::sync::Mutex;

#[derive(Clone)]
struct TelegramSettings {
    module_name: String,
    salt: String,
    subscription_prefix: String,
}

pub fn runtime() -> ModuleRuntime {
    ModuleRuntime::default()
}

fn settings(manifest: &Manifest) -> anyhow::Result<TelegramSettings> {
    Ok(TelegramSettings {
        module_name: manifest.name.clone(),
        salt: configured_env_or_string(&manifest.config, "salt_env", "salt")?,
        subscription_prefix: config_string(&manifest.config, "subscription_prefix")?,
    })
}

fn account_hash(salt: &str, user: Option<&teloxide::types::User>, chat_id: i64) -> String {
    let identity = user
        .and_then(|u| u.username.as_deref())
        .map(|u| format!("tg:{}", u.to_lowercase()))
        .unwrap_or_else(|| format!("tgid:{}", chat_id));
    let mut hasher = Sha256::new();
    hasher.update(salt.as_bytes());
    hasher.update(b":");
    hasher.update(identity.as_bytes());
    let digest = hasher.finalize();
    format!("{:x}", digest)[..16].to_string()
}

fn load_token(config: &Value) -> anyhow::Result<Option<String>> {
    let env_key = config_string(config, "token_env")?;
    if let Ok(token) = std::env::var(&env_key) {
        if !token.trim().is_empty() {
            return Ok(Some(token));
        }
    }
    let path = config_string(config, "token_file")?;
    let key = config_string(config, "token_key")?;
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let value: Value = serde_json::from_str(&text)?;
    Ok(value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|token| !token.trim().is_empty()))
}

pub async fn run(
    handle: KernelHandle,
    manifest: Manifest,
    registry: Registry,
) -> anyhow::Result<()> {
    let settings = settings(&manifest)?;
    let token = match load_token(&manifest.config)? {
        Some(token) => token,
        None => {
            log::warn!(
                "{}: no token in {} or {}; module idle",
                settings.module_name,
                config_string(&manifest.config, "token_env")?,
                config_string(&manifest.config, "token_file")?
            );
            let mut rx = handle.subscribe(&manifest_watch_keys(&manifest)).await;
            while let Some(event) = rx.recv().await {
                dispatch_change(
                    &handle,
                    &manifest,
                    &registry,
                    &event,
                    None,
                    &settings,
                )
                .await;
            }
            return Ok(());
        }
    };

    let bot = Bot::new(token);
    let chats: Arc<Mutex<HashMap<String, ChatId>>> = Arc::new(Mutex::new(HashMap::new()));
    let synced_commands: Arc<Mutex<HashMap<ChatId, Vec<String>>>> =
        Arc::new(Mutex::new(HashMap::new()));

    let mut rx = handle.subscribe(&manifest_watch_keys(&manifest)).await;
    let dispatch_handle = handle.clone();
    let dispatch_manifest = manifest.clone();
    let dispatch_registry = registry.clone();
    let dispatch_settings = settings.clone();
    let dispatch_bot = bot.clone();
    let dispatch_chats = chats.clone();
    tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            let chats = dispatch_chats.lock().await.clone();
            dispatch_change(
                &dispatch_handle,
                &dispatch_manifest,
                &dispatch_registry,
                &event,
                Some((dispatch_bot.clone(), chats)),
                &dispatch_settings,
            )
            .await;
        }
    });

    let handler_handle = handle.clone();
    let handler_chats = chats.clone();
    let handler_synced = synced_commands.clone();
    let handler_registry = registry.clone();
    let handler_settings = settings.clone();
    let handler = Update::filter_message().endpoint(
        move |bot: Bot,
              msg: Message,
              handle: KernelHandle,
              chats: Arc<Mutex<HashMap<String, ChatId>>>,
              synced_commands: Arc<Mutex<HashMap<ChatId, Vec<String>>>>,
              registry: Registry,
              settings: TelegramSettings| async move {
            let hash = account_hash(&settings.salt, msg.from(), msg.chat.id.0);
            chats.lock().await.insert(hash.clone(), msg.chat.id);
            let text = msg.text().unwrap_or("").trim().to_string();
            log::info!(
                "{}: received chat={} user={:?} text={:?}",
                settings.module_name,
                msg.chat.id.0,
                msg.from().and_then(|u| u.username.clone()),
                text
            );

            let reply = handle_message(&handle, &registry, &settings, &hash, &text).await;
            sync_chat_commands(
                &bot,
                &handle,
                &registry,
                &settings,
                msg.chat.id,
                &hash,
                &synced_commands,
            )
            .await;
            if let Err(e) = send_reply(&bot, msg.chat.id, &reply).await {
                log::error!(
                    "{}: send failed chat={}: {}",
                    settings.module_name,
                    msg.chat.id.0,
                    e
                );
            }
            respond(())
        },
    );

    register_bot_commands(&bot, &settings.module_name).await;

    log::info!("{}: starting polling", settings.module_name);
    Dispatcher::builder(bot, handler)
        .dependencies(dptree::deps![
            handler_handle,
            handler_chats,
            handler_synced,
            handler_registry,
            handler_settings
        ])
        .build()
        .dispatch()
        .await;
    Ok(())
}

async fn handle_message(
    handle: &KernelHandle,
    registry: &Registry,
    settings: &TelegramSettings,
    account_hash: &str,
    text: &str,
) -> CommandReply {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return CommandReply::ok(start_text(registry));
    }

    let parts = trimmed.split_whitespace().collect::<Vec<_>>();
    let cmd = parts[0].split_once('@').map(|(c, _)| c).unwrap_or(parts[0]);

    match cmd {
        "/start" => CommandReply::ok(start_text(registry)),
        "/help" => {
            if parts.len() >= 2 {
                module_help(registry, parts[1].trim_start_matches('/'))
            } else {
                CommandReply::ok(help_text(registry, &settings.module_name))
            }
        }
        "/whoami" => CommandReply::ok(format!(
            "🪪 Your private account ID:\n{}\n\n🔒 This is a salted hash — your username is never saved in the database.",
            account_hash
        )),
        "/subscribe" | "/unsubscribe" => {
            if parts.len() < 2 {
                return CommandReply::err(format!(
                    "Please tell me which module you mean! Example: {} ristocloud",
                    cmd
                ));
            }
            let module = parts[1].trim_start_matches('/');
            if !registry.has_module(module) {
                return CommandReply::err(format!(
                    "I couldn't find a module named '{}'. Send /help to see what's available.",
                    module
                ));
            }
            let namespace = format!("{}.{}", settings.subscription_prefix, module);
            let key = scoped_key(&namespace, Some(account_hash));
            let value = cmd == "/subscribe";
            match handle.set(&key, json!(value), &settings.module_name).await {
                Ok(_) => {
                    if value {
                        CommandReply::ok(registry.subscription_start(module).unwrap_or_else(|| {
                            format!(
                                "🎉 Subscribed to '{}'! I'll message you here whenever it updates.",
                                module
                            )
                        }))
                    } else {
                        CommandReply::ok(format!(
                            "🔕 Unsubscribed from '{}'. You won't receive its updates anymore.",
                            module
                        ))
                    }
                }
                Err(e) => CommandReply::err(format!("Couldn't update subscription: {}", e)),
            }
        }
        "/subscriptions" => list_subscriptions(handle, registry, settings, account_hash).await,
        _ if cmd.starts_with('/') => {
            let target = cmd.trim_start_matches('/');
            if target.is_empty() {
                return CommandReply::ok(help_text(registry, &settings.module_name));
            }
            if registry.has_module(target) {
                if parts.len() == 1 {
                    return module_help(registry, target);
                }
                let command = parts[1].to_string();
                let args = parts[2..].iter().map(|s| s.to_string()).collect::<Vec<_>>();
                return registry
                    .dispatch_command(
                        handle.clone(),
                        target,
                        &command,
                        args,
                        Some(account_hash.to_string()),
                    )
                    .await;
            }
            if let Some((module, command)) = resolve_shortcut_command(registry, target) {
                let args = parts[1..].iter().map(|s| s.to_string()).collect::<Vec<_>>();
                return registry
                    .dispatch_command(
                        handle.clone(),
                        &module,
                        &command,
                        args,
                        Some(account_hash.to_string()),
                    )
                    .await;
            }
            module_help(registry, target)
        }
        _ => CommandReply::err(
            "🤔 I didn't quite catch that — I only respond to slash commands (and never store plain messages).\n\nType /help or tap / to browse what I can do!"
        ),
    }
}

fn module_help(registry: &Registry, module: &str) -> CommandReply {
    let Some(text) = registry.help(module) else {
        return CommandReply::err(format!(
            "I couldn't find a module named '{}'. Send /help to see all modules.",
            module
        ));
    };
    CommandReply::ok(text)
}

fn start_text(registry: &Registry) -> String {
    let mut lines = vec![
        "👋 Hey there! Welcome to SnuS!".to_string(),
        String::new(),
        "I'm here to help you check your modules, run quick commands, and get live updates whenever something new comes in.".to_string(),
        String::new(),
        "✨ Quick ways to get started:".to_string(),
        "• /subscriptions — see what you're subscribed to".to_string(),
        "• /subscribe <module> — turn on live alerts".to_string(),
        "• /help — browse all commands & modules".to_string(),
    ];

    let interactive = registry
        .module_names()
        .into_iter()
        .filter(|name| !registry.command_specs(name).is_empty())
        .collect::<Vec<_>>();
    if !interactive.is_empty() {
        lines.push(String::new());
        lines.push("🧩 Ready-to-use modules:".to_string());
        for module in interactive {
            lines.push(format!("• /{} — see {} commands", module, module));
        }
    }

    lines.push(String::new());
    lines.push("💡 Tip: Type / to pick a command straight from the suggestion menu!".to_string());
    lines.join("\n")
}

fn help_text(registry: &Registry, module_name: &str) -> String {
    let mut lines = vec![registry
        .help(module_name)
        .unwrap_or_else(|| "📖 Send /help <module> to inspect a module's commands.".to_string())];
    lines.push(String::new());
    lines.push("🧩 Modules:".to_string());
    for module in registry.module_names() {
        let icon = match registry.manifest(&module).map(|m| m.kind).as_deref() {
            Some("input") => "📥",
            Some("output") => "📤",
            _ => "🔹",
        };
        lines.push(format!("• {} {} — /help {}", icon, module, module));
    }
    lines.push(String::new());
    lines.push("💡 Tip: Run /<module> <command> [args] or pick a shortcut from the / menu.".to_string());
    lines.join("\n")
}

fn sanitize_bot_command(raw: &str) -> String {
    raw.to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
        .take(32)
        .collect()
}

fn sanitize_description(raw: &str, fallback: &str) -> String {
    let trimmed = raw.trim();
    let text = if trimmed.is_empty() { fallback } else { trimmed };
    text.chars().take(256).collect()
}

fn core_bot_commands() -> Vec<BotCommand> {
    vec![
        BotCommand::new("start", "👋 Welcome & quick start guide"),
        BotCommand::new("help", "📖 Browse all commands and modules"),
        BotCommand::new("subscriptions", "🔔 View your active subscriptions"),
        BotCommand::new("subscribe", "➕ Subscribe to a module's updates"),
        BotCommand::new("unsubscribe", "🔕 Unsubscribe from a module"),
        BotCommand::new("whoami", "🪪 Show your private account ID"),
    ]
}

fn build_bot_commands(registry: &Registry, subscribed_modules: &[String]) -> Vec<BotCommand> {
    let mut commands = core_bot_commands();
    let mut seen = commands
        .iter()
        .map(|c| c.command.clone())
        .collect::<BTreeSet<_>>();

    for module in subscribed_modules {
        let specs = registry.command_specs(module);
        if specs.is_empty() {
            continue;
        }
        let mod_cmd = sanitize_bot_command(module);
        if !mod_cmd.is_empty() && seen.insert(mod_cmd.clone()) {
            commands.push(BotCommand::new(
                mod_cmd,
                sanitize_description(&format!("Show {} commands", module), "Show module commands"),
            ));
        }
        for spec in specs {
            let shortcut = sanitize_bot_command(&format!("{}_{}", module, spec.name));
            if !shortcut.is_empty() && seen.insert(shortcut.clone()) {
                commands.push(BotCommand::new(
                    shortcut,
                    sanitize_description(
                        &spec.description,
                        &format!("Run {} {}", module, spec.name),
                    ),
                ));
            }
            if commands.len() >= 100 {
                return commands;
            }
        }
    }
    commands
}

fn resolve_shortcut_command(registry: &Registry, token: &str) -> Option<(String, String)> {
    let normalized = sanitize_bot_command(token);
    for module in registry.module_names() {
        for spec in registry.command_specs(&module) {
            if sanitize_bot_command(&format!("{}_{}", module, spec.name)) == normalized {
                return Some((module, spec.name));
            }
        }
    }
    None
}

async fn register_bot_commands(bot: &Bot, module_name: &str) {
    let commands = core_bot_commands();
    let count = commands.len();
    match bot.set_my_commands(commands).await {
        Ok(_) => log::info!(
            "{}: registered {} default bot command suggestions",
            module_name,
            count
        ),
        Err(e) => log::warn!("{}: failed to register bot commands: {}", module_name, e),
    }
}

async fn sync_chat_commands(
    bot: &Bot,
    handle: &KernelHandle,
    registry: &Registry,
    settings: &TelegramSettings,
    chat_id: ChatId,
    account_hash: &str,
    cache: &Mutex<HashMap<ChatId, Vec<String>>>,
) {
    let Ok(modules) = active_subscribed_modules(
        handle,
        registry,
        &settings.subscription_prefix,
        account_hash,
    )
    .await
    else {
        return;
    };
    {
        let guard = cache.lock().await;
        if guard.get(&chat_id) == Some(&modules) {
            return;
        }
    }
    let commands = build_bot_commands(registry, &modules);
    let count = commands.len();
    match bot
        .set_my_commands(commands)
        .scope(BotCommandScope::Chat {
            chat_id: Recipient::Id(chat_id),
        })
        .await
    {
        Ok(_) => {
            cache.lock().await.insert(chat_id, modules);
            log::debug!(
                "{}: synced {} command suggestions for chat={}",
                settings.module_name,
                count,
                chat_id.0
            );
        }
        Err(e) => log::warn!(
            "{}: failed to sync chat={} commands: {}",
            settings.module_name,
            chat_id.0,
            e
        ),
    }
}

fn manifest_watch_keys(manifest: &Manifest) -> Vec<String> {
    if manifest.on_change.is_empty() {
        manifest.entries.clone()
    } else {
        manifest.on_change.keys().cloned().collect()
    }
}

async fn dispatch_change(
    handle: &KernelHandle,
    manifest: &Manifest,
    registry: &Registry,
    event: &ChangeEvent,
    bot_ctx: Option<(Bot, HashMap<String, ChatId>)>,
    settings: &TelegramSettings,
) {
    if let Some(handler) = manifest.on_change.get(&event.key) {
        call_handler(
            handle,
            registry,
            handler.name(),
            handler.personalized(),
            event,
            bot_ctx.clone(),
            settings,
        )
        .await;
        return;
    }
    for (pattern, handler) in &manifest.on_change {
        if crate::kernel::matches_pattern(pattern, &event.key) {
            call_handler(
                handle,
                registry,
                handler.name(),
                handler.personalized(),
                event,
                bot_ctx.clone(),
                settings,
            )
            .await;
        }
    }
}

async fn call_handler(
    handle: &KernelHandle,
    registry: &Registry,
    func: &str,
    personalized: bool,
    event: &ChangeEvent,
    bot_ctx: Option<(Bot, HashMap<String, ChatId>)>,
    settings: &TelegramSettings,
) {
    match func {
        "on_module_update" => {
            on_module_update(handle, registry, event, personalized, bot_ctx, settings).await
        }
        other => log::warn!(
            "{}: unknown handler '{}' for key '{}'",
            settings.module_name,
            other,
            event.key
        ),
    }
}

async fn on_module_update(
    handle: &KernelHandle,
    registry: &Registry,
    event: &ChangeEvent,
    personalized: bool,
    bot_ctx: Option<(Bot, HashMap<String, ChatId>)>,
    settings: &TelegramSettings,
) {
    let Some((bot, chats)) = bot_ctx else {
        return;
    };
    let module = event.key.split('.').next().unwrap_or("").to_string();
    if module.is_empty() {
        return;
    }
    if !registry.has_module(&module) {
        return;
    }

    let namespace = format!("{}.{}", settings.subscription_prefix, module);
    let subscribers = subscribed_accounts(handle, &namespace).await;
    if subscribers.is_empty() {
        log::info!("{}: {} updated but no subscribers", settings.module_name, module);
        return;
    }

    if personalized {
        for account in &subscribers {
            let Some(chat_id) = chats.get(account) else {
                continue;
            };
            let text = registry
                .render_notification(&module, event, Some(account))
                .await
                .unwrap_or_else(|| format!("{} updated.", module));
            if let Err(e) = bot.send_message(*chat_id, text).await {
                log::error!(
                    "{}: notify failed chat={}: {}",
                    settings.module_name,
                    chat_id.0,
                    e
                );
            }
        }
    } else {
        let text = registry
            .render_notification(&module, event, None)
            .await
            .unwrap_or_else(|| format!("{} updated.", module));
        for account in &subscribers {
            let Some(chat_id) = chats.get(account) else {
                log::debug!(
                    "{}: subscriber {} has no active chat (send /start after restart)",
                    settings.module_name,
                    account
                );
                continue;
            };
            if let Err(e) = bot.send_message(*chat_id, text.clone()).await {
                log::error!(
                    "{}: notify failed chat={}: {}",
                    settings.module_name,
                    chat_id.0,
                    e
                );
            }
        }
    }
}

async fn active_subscribed_modules(
    handle: &KernelHandle,
    registry: &Registry,
    subscription_prefix: &str,
    account_hash: &str,
) -> anyhow::Result<Vec<String>> {
    let prefix = format!("{}.", subscription_prefix);
    let rows = handle.list_by_prefix(&prefix).await?;
    let mut modules = BTreeSet::new();
    for (key, value) in rows {
        if value.as_bool() != Some(true) {
            continue;
        }
        let Some((namespace, account)) = key.rsplit_once('@') else {
            continue;
        };
        if account != account_hash {
            continue;
        }
        if let Some(module) = namespace.strip_prefix(&prefix) {
            if !module.is_empty() && registry.has_module(module) {
                modules.insert(module.to_string());
            }
        }
    }
    Ok(modules.into_iter().collect())
}

async fn list_subscriptions(
    handle: &KernelHandle,
    registry: &Registry,
    settings: &TelegramSettings,
    account_hash: &str,
) -> CommandReply {
    let list = match active_subscribed_modules(
        handle,
        registry,
        &settings.subscription_prefix,
        account_hash,
    )
    .await
    {
        Ok(list) => list,
        Err(e) => return CommandReply::err(format!("Failed to list subscriptions: {}", e)),
    };
    if list.is_empty() {
        return CommandReply::ok_data(
            "📭 You don't have any active subscriptions yet.\nSend /subscribe <module> (for example /subscribe ristocloud) to get started!",
            json!({ "subscriptions": [] }),
        );
    }
    let mut lines = vec!["🔔 Your active subscriptions:".to_string()];
    for module in &list {
        lines.push(format!("• {}", module));
    }
    CommandReply::ok_data(lines.join("\n"), json!({ "subscriptions": list }))
}

async fn subscribed_accounts(handle: &KernelHandle, namespace: &str) -> Vec<String> {
    let prefix = format!("{}@", namespace);
    let rows = handle.list_by_prefix(&prefix).await.unwrap_or_default();
    let mut out = Vec::new();
    for (key, value) in rows {
        let enabled = value.as_bool().unwrap_or(false);
        if enabled {
            if let Some((_, account)) = key.rsplit_once('@') {
                out.push(account.to_string());
            }
        }
    }
    out
}

async fn send_reply(bot: &Bot, chat_id: ChatId, reply: &CommandReply) -> ResponseResult<()> {
    let text = if reply.ok {
        reply.text.clone()
    } else {
        format!("Error: {}", reply.text)
    };
    for chunk in chunk_text(&text, 4000) {
        bot.send_message(chat_id, chunk).await?;
    }
    Ok(())
}

fn chunk_text(text: &str, max: usize) -> Vec<String> {
    if text.len() <= max {
        return vec![text.to_string()];
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    for line in text.lines() {
        if cur.len() + line.len() + 1 > max {
            if !cur.is_empty() {
                out.push(cur.clone());
                cur.clear();
            }
            if line.len() > max {
                let mut s = line.to_string();
                while s.len() > max {
                    out.push(s[..max].to_string());
                    s = s[max..].to_string();
                }
                cur = s;
                continue;
            }
        }
        if !cur.is_empty() {
            cur.push('\n');
        }
        cur.push_str(line);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::Manifest;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_db_path(name: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "snus_tg_{}_{}_{}.sqlite",
            name,
            std::process::id(),
            nanos
        ))
    }

    fn test_manifest(name: &str, kind: &str) -> Manifest {
        Manifest {
            name: name.to_string(),
            kind: kind.to_string(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn subscriptions_command_lists_and_filters_active_subscriptions() {
        let db_path = test_db_path("subscriptions");
        let handle = KernelHandle::new(&db_path).unwrap();
        let registry = Registry::new(
            vec![
                test_manifest("telegram", "output"),
                test_manifest("ristocloud", "input"),
                test_manifest("weather", "input"),
            ],
            Vec::new(),
        );
        let settings = TelegramSettings {
            module_name: "telegram".to_string(),
            salt: "salt".to_string(),
            subscription_prefix: "subscriptions".to_string(),
        };

        let empty = handle_message(&handle, &registry, &settings, "user_a", "/subscriptions").await;
        assert!(empty.ok);
        assert!(empty.text.contains("don't have any active subscriptions"));
        assert_eq!(empty.data, Some(json!({ "subscriptions": [] })));

        let sub1 = handle_message(&handle, &registry, &settings, "user_a", "/subscribe weather").await;
        assert!(sub1.ok);
        let sub2 = handle_message(&handle, &registry, &settings, "user_a", "/subscribe ristocloud").await;
        assert!(sub2.ok);
        let other = handle_message(&handle, &registry, &settings, "user_b", "/subscribe ristocloud").await;
        assert!(other.ok);

        let listed = handle_message(&handle, &registry, &settings, "user_a", "/subscriptions").await;
        assert!(listed.ok);
        assert_eq!(
            listed.text,
            "🔔 Your active subscriptions:\n• ristocloud\n• weather"
        );
        assert_eq!(
            listed.data,
            Some(json!({ "subscriptions": ["ristocloud", "weather"] }))
        );

        let unsub = handle_message(&handle, &registry, &settings, "user_a", "/unsubscribe weather").await;
        assert!(unsub.ok);

        let after = handle_message(&handle, &registry, &settings, "user_a", "/subscriptions").await;
        assert!(after.ok);
        assert_eq!(after.text, "🔔 Your active subscriptions:\n• ristocloud");
        assert_eq!(after.data, Some(json!({ "subscriptions": ["ristocloud"] })));

        let _ = std::fs::remove_file(db_path);
    }

    #[test]
    fn bot_commands_include_core_and_module_shortcuts() {
        let mut risto = test_manifest("ristocloud", "input");
        risto.commands = vec![crate::manifest::CommandSpec {
            name: "menu".to_string(),
            description: "Show current menu".to_string(),
            usage: "/ristocloud menu".to_string(),
        }];
        let mut py = test_manifest("py_test", "input");
        py.commands = vec![crate::manifest::CommandSpec {
            name: "ping".to_string(),
            description: "Ping Python".to_string(),
            usage: "/py_test ping".to_string(),
        }];
        let console = test_manifest("console", "output");

        let registry = Registry::new(vec![risto, py, console], Vec::new());

        // Without subscriptions, only core commands are suggested.
        let unsub_cmds = build_bot_commands(&registry, &[]);
        let unsub_names = unsub_cmds
            .iter()
            .map(|c| c.command.as_str())
            .collect::<Vec<_>>();
        assert!(unsub_names.contains(&"start"));
        assert!(unsub_names.contains(&"subscriptions"));
        assert!(!unsub_names.contains(&"ristocloud"));
        assert!(!unsub_names.contains(&"ristocloud_menu"));
        assert!(!unsub_names.contains(&"py_test_ping"));

        // With subscription to py_test only, py_test commands appear while ristocloud stays hidden.
        let sub_cmds = build_bot_commands(&registry, &["py_test".to_string()]);
        let sub_names = sub_cmds
            .iter()
            .map(|c| c.command.as_str())
            .collect::<Vec<_>>();
        assert!(sub_names.contains(&"py_test"));
        assert!(sub_names.contains(&"py_test_ping"));
        assert!(!sub_names.contains(&"ristocloud"));
        assert!(!sub_names.contains(&"ristocloud_menu"));
        assert!(!sub_names.contains(&"console"));
        assert_eq!(
            resolve_shortcut_command(&registry, "py_test_ping"),
            Some(("py_test".to_string(), "ping".to_string()))
        );
    }
}
