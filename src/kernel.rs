use crate::db::DbStore;
use crate::manifest::Manifest;
use anyhow::{anyhow, Context};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{mpsc, RwLock};

#[derive(Debug, Clone)]
pub struct ChangeEvent {
    pub key: String,
    pub old: Option<Value>,
    pub new: Value,
    pub source: String,
}

#[derive(Clone)]
pub struct KernelHandle {
    inner: Arc<KernelInner>,
}

struct KernelInner {
    db: RwLock<DbStore>,
    subscribers: RwLock<BTreeMap<String, Vec<mpsc::UnboundedSender<ChangeEvent>>>>,
}

impl KernelHandle {
    pub fn new(db_path: impl Into<PathBuf>) -> anyhow::Result<Self> {
        let store = DbStore::open(db_path)?;
        Ok(Self {
            inner: Arc::new(KernelInner {
                db: RwLock::new(store),
                subscribers: RwLock::new(BTreeMap::new()),
            }),
        })
    }

    pub async fn ensure_keys(&self, keys: &[String]) -> anyhow::Result<()> {
        let db = self.inner.db.read().await;
        db.ensure_keys(keys)
    }

    pub async fn get(&self, key: &str) -> anyhow::Result<Option<Value>> {
        let db = self.inner.db.read().await;
        db.get(key)
    }

    #[allow(dead_code)]
    pub async fn list_keys(&self, prefix: Option<&str>) -> anyhow::Result<Vec<String>> {
        let db = self.inner.db.read().await;
        db.list_keys(prefix)
    }

    pub async fn list_by_prefix(&self, prefix: &str) -> anyhow::Result<Vec<(String, Value)>> {
        let db = self.inner.db.read().await;
        db.list_by_prefix(prefix)
    }

    pub async fn set(
        &self,
        key: impl Into<String>,
        value: Value,
        source: impl Into<String>,
    ) -> anyhow::Result<Option<Value>> {
        let key = key.into();
        validate_key(&key)?;
        let source = source.into();
        let (old, changed, subscribers) = {
            let db = self.inner.db.read().await;
            let old = db.get(&key)?;
            let changed = old.as_ref() != Some(&value);
            if changed {
                db.set(&key, &value)?;
            }
            let subs = self.inner.subscribers.read().await;
            let mut targets = Vec::new();
            for (pattern, senders) in subs.iter() {
                if matches_pattern(pattern, &key) {
                    targets.extend(senders.iter().cloned());
                }
            }
            (old, changed, targets)
        };

        if !changed {
            return Ok(old);
        }
        let event = ChangeEvent {
            key,
            old: old.clone(),
            new: value,
            source,
        };
        for tx in subscribers {
            let _ = tx.send(event.clone());
        }
        Ok(old)
    }

    pub async fn subscribe(&self, keys: &[String]) -> mpsc::UnboundedReceiver<ChangeEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut subs = self.inner.subscribers.write().await;
        for key in keys {
            subs.entry(key.clone()).or_default().push(tx.clone());
        }
        rx
    }
}

pub fn discover_manifests(root: &Path) -> anyhow::Result<Vec<(PathBuf, Manifest)>> {
    let mut out = Vec::new();
    for kind in ["inputs", "outputs"] {
        let dir = root.join(kind);
        if !dir.exists() {
            continue;
        }
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let manifest_path = path.join("manifest.json");
            if manifest_path.exists() {
                let manifest = Manifest::load(&manifest_path)
                    .with_context(|| format!("invalid manifest {}", manifest_path.display()))?;
                out.push((manifest_path, manifest));
            }
        }
    }
    out.sort_by(|a, b| a.1.name.cmp(&b.1.name));
    Ok(out)
}

pub fn validate_manifest(manifest: &Manifest) -> anyhow::Result<()> {
    if manifest.name.trim().is_empty() {
        return Err(anyhow!("manifest name is empty"));
    }
    if let Some(runtime) = manifest.runtime.as_deref() {
        if runtime != "rust" && runtime != "python" {
            return Err(anyhow!(
                "manifest '{}' has unsupported runtime '{}'; expected 'rust' or 'python'",
                manifest.name,
                runtime
            ));
        }
    }
    for key in manifest.on_change.keys() {
        validate_key(key)?;
    }
    for key in &manifest.entries {
        validate_key(key)?;
    }
    Ok(())
}

pub fn validate_key(key: &str) -> anyhow::Result<()> {
    // module.name or module.name@account
    let (base, account) = key.split_once('@').unwrap_or((key, ""));
    if !base.contains('.') || base.starts_with('.') || base.ends_with('.') {
        return Err(anyhow!("key '{}' must be in module.name form", key));
    }
    if key.contains('@') && account.is_empty() {
        return Err(anyhow!("key '{}' has empty account", key));
    }
    Ok(())
}

pub fn scoped_key(base: &str, account: Option<&str>) -> String {
    match account {
        Some(a) if !a.is_empty() => format!("{}@{}", base, a),
        _ => base.to_string(),
    }
}

pub fn key_account(key: &str) -> Option<&str> {
    key.split_once('@').map(|(_, a)| a)
}

pub fn matches_pattern(pattern: &str, key: &str) -> bool {
    if pattern == key {
        return true;
    }
    if let Some(base) = pattern.strip_suffix("@*") {
        return key.starts_with(&format!("{}@", base));
    }
    false
}
