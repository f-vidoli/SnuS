use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ChangeHandler {
    Name(String),
    Config {
        handler: String,
        #[serde(default)]
        personalized: bool,
    },
}

impl ChangeHandler {
    pub fn name(&self) -> &str {
        match self {
            ChangeHandler::Name(s) => s,
            ChangeHandler::Config { handler, .. } => handler,
        }
    }

    pub fn personalized(&self) -> bool {
        match self {
            ChangeHandler::Name(_) => false,
            ChangeHandler::Config { personalized, .. } => *personalized,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CommandSpec {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub usage: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Manifest {
    pub name: String,
    pub kind: String,
    #[serde(default)]
    pub runtime: Option<String>,
    #[serde(default)]
    pub entrypoint: Option<String>,
    #[serde(default)]
    pub entries: Vec<String>,
    #[serde(default)]
    pub on_change: BTreeMap<String, ChangeHandler>,
    #[serde(default)]
    pub commands: Vec<CommandSpec>,
    #[serde(default)]
    pub config: serde_json::Value,
    #[serde(default)]
    pub help: String,
    #[serde(default)]
    pub subscription_start: String,
}

impl Manifest {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        Ok(serde_json::from_str(&text)?)
    }
}

pub fn config_string(config: &Value, key: &str) -> anyhow::Result<String> {
    config
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("missing string config '{}'", key))
}

pub fn config_u64(config: &Value, key: &str) -> anyhow::Result<u64> {
    config
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow::anyhow!("missing numeric config '{}'", key))
}

pub fn env_or_config(config: &Value, env_key: &str, config_key: &str) -> anyhow::Result<String> {
    if let Ok(value) = std::env::var(env_key) {
        if !value.trim().is_empty() {
            return Ok(value);
        }
    }
    config_string(config, config_key)
}

pub fn configured_env_or_string(
    config: &Value,
    env_key_key: &str,
    config_key: &str,
) -> anyhow::Result<String> {
    let env_key = config_string(config, env_key_key)?;
    env_or_config(config, &env_key, config_key)
}
