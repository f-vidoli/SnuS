use crate::kernel::{ChangeEvent, KernelHandle};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandReply {
    pub ok: bool,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl CommandReply {
    pub fn ok(text: impl Into<String>) -> Self {
        Self {
            ok: true,
            text: text.into(),
            data: None,
        }
    }
    pub fn ok_data(text: impl Into<String>, data: Value) -> Self {
        Self {
            ok: true,
            text: text.into(),
            data: Some(data),
        }
    }
    pub fn err(text: impl Into<String>) -> Self {
        Self {
            ok: false,
            text: text.into(),
            data: None,
        }
    }
}

#[derive(Clone)]
pub struct CommandContext {
    pub kernel: KernelHandle,
    pub module_name: String,
    pub command: String,
    pub args: Vec<String>,
    pub account_hash: Option<String>,
    pub config: Value,
}

pub type CommandHandler = Arc<dyn Fn(CommandContext) -> BoxFuture<CommandReply> + Send + Sync>;

pub type NotificationRenderer =
    Arc<dyn Fn(ChangeEvent, Option<String>) -> BoxFuture<Option<String>> + Send + Sync>;

pub type AvailabilityCheck = Arc<dyn Fn() -> bool + Send + Sync>;

#[derive(Clone)]
pub struct ModuleCommand {
    pub name: String,
    pub handler: CommandHandler,
}

impl ModuleCommand {
    pub fn new<F>(name: impl Into<String>, handler: F) -> Self
    where
        F: Fn(CommandContext) -> BoxFuture<CommandReply> + Send + Sync + 'static,
    {
        Self {
            name: name.into(),
            handler: Arc::new(handler),
        }
    }
}

pub fn sync_renderer(
    renderer: fn(&ChangeEvent, Option<&str>) -> String,
) -> Option<NotificationRenderer> {
    Some(Arc::new(move |event, account| {
        let text = renderer(&event, account.as_deref());
        Box::pin(async move { Some(text) })
    }))
}

#[derive(Clone, Default)]
pub struct ModuleRuntime {
    pub name: String,
    pub kind: String,
    pub commands: Vec<ModuleCommand>,
    pub render_notification: Option<NotificationRenderer>,
    pub has_notification_renderer: Option<AvailabilityCheck>,
}
