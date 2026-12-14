use crate::contracts::{CommandContext, CommandReply, ModuleRuntime};
use crate::kernel::{ChangeEvent, KernelHandle};
use crate::manifest::{CommandSpec, Manifest};
use std::collections::BTreeMap;
use std::sync::Arc;

pub use crate::contracts::BoxFuture;

#[derive(Clone, Default)]
pub struct Registry {
    inner: Arc<RegistryInner>,
}

#[derive(Default)]
struct RegistryInner {
    modules: BTreeMap<String, ModuleRuntime>,
    manifests: BTreeMap<String, Manifest>,
}

impl Registry {
    pub fn new(manifests: Vec<Manifest>, modules: Vec<ModuleRuntime>) -> Self {
        let manifests = manifests
            .into_iter()
            .map(|m| (m.name.clone(), m))
            .collect::<BTreeMap<_, _>>();
        let modules = modules
            .into_iter()
            .map(|m| (m.name.clone(), m))
            .collect::<BTreeMap<_, _>>();
        Self {
            inner: Arc::new(RegistryInner { modules, manifests }),
        }
    }

    pub fn get(&self, name: &str) -> Option<ModuleRuntime> {
        self.inner.modules.get(name).cloned()
    }

    pub fn manifest(&self, name: &str) -> Option<Manifest> {
        self.inner.manifests.get(name).cloned()
    }

    pub fn has_module(&self, name: &str) -> bool {
        self.inner.manifests.contains_key(name)
    }

    pub fn module_names(&self) -> Vec<String> {
        self.inner.manifests.keys().cloned().collect()
    }

    pub fn command_specs(&self, name: &str) -> Vec<CommandSpec> {
        self.manifest(name).map(|m| m.commands).unwrap_or_default()
    }

    pub fn help(&self, name: &str) -> Option<String> {
        let manifest = self.manifest(name)?;
        if !manifest.help.trim().is_empty() {
            return Some(manifest.help.clone());
        }
        if manifest.commands.is_empty() {
            return Some(format!("Module '{}' has no commands.", name));
        }
        let mut lines = vec![format!("{} commands:", name)];
        for command in manifest.commands {
            let usage = if command.usage.trim().is_empty() {
                format!("/{} {}", name, command.name)
            } else {
                command.usage
            };
            if command.description.trim().is_empty() {
                lines.push(usage);
            } else {
                lines.push(format!("{} - {}", usage, command.description));
            }
        }
        Some(lines.join("\n"))
    }

    pub fn subscription_start(&self, name: &str) -> Option<String> {
        let text = self.manifest(name)?.subscription_start;
        if text.trim().is_empty() {
            None
        } else {
            Some(text)
        }
    }

    pub fn has_notification_renderer(&self, name: &str) -> bool {
        let Some(runtime) = self.get(name) else {
            return false;
        };
        if let Some(check) = runtime.has_notification_renderer {
            return check();
        }
        runtime.render_notification.is_some()
    }

    pub async fn dispatch_command(
        &self,
        kernel: KernelHandle,
        module: &str,
        command: &str,
        args: Vec<String>,
        account_hash: Option<String>,
    ) -> CommandReply {
        let Some(manifest) = self.manifest(module) else {
            return CommandReply::err(format!("unknown module '{}'. Try /help", module));
        };
        let Some(spec) = manifest.commands.iter().find(|c| c.name == command) else {
            let available = manifest
                .commands
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return CommandReply::err(format!(
                "unknown command '{} {}'. Available: {}",
                module, command, available
            ));
        };
        let Some(m) = self.get(module) else {
            return CommandReply::err(format!(
                "module '{}' has no runtime for command '{}'",
                module, spec.name
            ));
        };
        let Some(cmd) = m.commands.iter().find(|c| c.name == command).cloned() else {
            return CommandReply::err(format!(
                "command '{} {}' is declared but has no handler",
                module, command
            ));
        };
        let ctx = CommandContext {
            kernel,
            module_name: module.to_string(),
            command: command.to_string(),
            args,
            account_hash,
            config: manifest.config.clone(),
        };
        log::debug!("dispatching {}.{}", ctx.module_name, ctx.command);
        (cmd.handler)(ctx).await
    }

    pub async fn render_notification(
        &self,
        module: &str,
        event: &ChangeEvent,
        account_hash: Option<&str>,
    ) -> Option<String> {
        let m = self.get(module)?;
        let f = m.render_notification?;
        f(event.clone(), account_hash.map(str::to_owned)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::CommandSpec;
    use serde_json::json;

    fn manifest(name: &str, help: &str, start: &str) -> Manifest {
        Manifest {
            name: name.to_string(),
            kind: "input".to_string(),
            help: help.to_string(),
            subscription_start: start.to_string(),
            commands: vec![CommandSpec {
                name: "menu".to_string(),
                description: "Show menu".to_string(),
                usage: String::new(),
            }],
            config: json!({}),
            ..Default::default()
        }
    }

    #[test]
    fn help_is_read_from_manifest() {
        let registry = Registry::new(vec![manifest("demo", "demo help", "")], Vec::new());
        assert_eq!(registry.help("demo").as_deref(), Some("demo help"));
    }

    #[test]
    fn help_falls_back_to_manifest_commands() {
        let registry = Registry::new(vec![manifest("demo", "", "")], Vec::new());
        assert_eq!(
            registry.help("demo").as_deref(),
            Some("demo commands:\n/demo menu - Show menu")
        );
    }

    #[test]
    fn subscription_start_is_read_from_manifest() {
        let registry = Registry::new(vec![manifest("demo", "", "welcome to demo")], Vec::new());
        assert_eq!(
            registry.subscription_start("demo").as_deref(),
            Some("welcome to demo")
        );
    }
}
