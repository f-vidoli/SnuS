use crate::contracts::ModuleRuntime;
use crate::kernel::{ChangeEvent, KernelHandle};
use crate::manifest::Manifest;
use crate::registry::Registry;

pub fn runtime() -> ModuleRuntime {
    ModuleRuntime::default()
}

pub async fn run(handle: KernelHandle, manifest: Manifest, _registry: Registry) -> anyhow::Result<()> {
    let keys = if manifest.on_change.is_empty() {
        manifest.entries.clone()
    } else {
        manifest.on_change.keys().cloned().collect::<Vec<_>>()
    };
    let mut rx = handle.subscribe(&keys).await;
    log::info!("{}: watching keys {:?}", manifest.name, keys);

    while let Some(event) = rx.recv().await {
        dispatch_change(&manifest, &event).await;
        let current = handle.get(&event.key).await.ok().flatten();
        log::info!(
            "{}: current value for {} = {:?}",
            manifest.name,
            event.key,
            current
        );
    }
    Ok(())
}

async fn dispatch_change(manifest: &Manifest, event: &ChangeEvent) {
    if let Some(handler) = manifest.on_change.get(&event.key) {
        match handler.name() {
            "on_any_change" => on_any_change(&manifest.name, event).await,
            other => log::warn!(
                "{}: unknown handler '{}' for key '{}'",
                manifest.name,
                other,
                event.key
            ),
        }
    } else {
        on_any_change(&manifest.name, event).await;
    }
}

async fn on_any_change(module_name: &str, event: &ChangeEvent) {
    println!(
        "[{}] {} changed by {}: {:?} -> {}",
        module_name, event.key, event.source, event.old, event.new
    );
}
