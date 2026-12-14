mod contracts;
mod db;
mod kernel;
mod manifest;
mod python;
mod registry;

include!(concat!(env!("OUT_DIR"), "/modules.rs"));

use kernel::KernelHandle;
use python::PythonBridge;
use registry::Registry;
use std::collections::{HashMap, HashSet};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let root = std::env::current_dir()?;
    let db_path = root.join("db.sqlite");
    let kernel = KernelHandle::new(&db_path)?;

    let manifests = kernel::discover_manifests(&root)?;
    if manifests.is_empty() {
        log::warn!("no module manifests found under inputs/ or outputs/");
    }

    for (_, manifest) in &manifests {
        kernel::validate_manifest(manifest)?;
        let mut keys = manifest.entries.clone();
        for key in manifest.on_change.keys() {
            let key = key.strip_suffix("@*").unwrap_or(key).to_string();
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        kernel.ensure_keys(&keys).await?;
    }

    let mut runtimes = discovered_runtimes();
    let rust_keys = runtimes
        .iter()
        .map(|rt| (rt.kind.clone(), rt.name.clone()))
        .collect::<HashSet<_>>();

    let mut python_modules = HashMap::new();
    for (manifest_path, manifest) in &manifests {
        let key = (manifest.kind.clone(), manifest.name.clone());
        let wants_python = manifest.runtime.as_deref() == Some("python") || !rust_keys.contains(&key);
        if !wants_python {
            continue;
        }
        let module_dir = manifest_path
            .parent()
            .unwrap_or(root.as_path())
            .to_path_buf();
        if let Some(entrypoint) = python::resolve_entrypoint(&module_dir, manifest)? {
            let bridge = PythonBridge::new(manifest);
            runtimes.push(bridge.runtime(manifest));
            python_modules.insert(key, (bridge, module_dir, entrypoint));
        }
    }

    let registry = Registry::new(
        manifests
            .iter()
            .map(|(_, manifest)| manifest.clone())
            .collect(),
        runtimes,
    );

    let mut tasks = Vec::new();
    for (_path, manifest) in manifests {
        let handle = kernel.clone();
        let module = manifest.name.clone();
        let kind = manifest.kind.clone();
        let reg = registry.clone();
        let py = python_modules.remove(&(kind.clone(), module.clone()));
        let app_root = root.clone();
        log::info!(
            "starting module {} ({}{})",
            module,
            kind,
            if py.is_some() { ", python" } else { "" }
        );
        let task = tokio::spawn(async move {
            let result = match py {
                Some((bridge, module_dir, entrypoint)) => {
                    bridge
                        .run(app_root, module_dir, entrypoint, handle, manifest, reg)
                        .await
                }
                None => discovered_run(handle, manifest, reg).await,
            };
            if let Err(error) = &result {
                log::error!("module {} exited with error: {:#}", module, error);
            } else {
                log::info!("module {} exited", module);
            }
        });
        tasks.push(task);
    }

    log::info!("kernel running. db={}", db_path.display());
    tokio::signal::ctrl_c().await?;
    log::info!("shutdown requested");
    for task in tasks {
        task.abort();
    }
    Ok(())
}
