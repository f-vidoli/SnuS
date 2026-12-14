# Module guide

## Add a module

Create either `inputs/<name>/` or `outputs/<name>/` with:

1. `manifest.json`
2. A Rust entrypoint (`<name>.rs`, `module.rs`, `lib.rs`, or `main.rs`) **or** a Python entrypoint (`<name>.py`, `module.py`, or `main.py`)

The `kind` field must be `input` for `inputs/` and `output` for `outputs/`. The module name in the manifest is used by command routing and subscriptions.

Example `outputs/hello/manifest.json`:

```json
{
  "name": "hello",
  "kind": "output",
  "entries": ["hello.greeting"],
  "on_change": { "hello.greeting": "on_greeting" },
  "commands": [],
  "config": {},
  "help": "Hello commands:\n/hello greet - say hello",
  "subscription_start": "Hello subscription active."
}
```

Example entrypoint `outputs/hello/hello.rs`:

```rust
use crate::contracts::ModuleRuntime;
use crate::kernel::{ChangeEvent, KernelHandle};
use crate::manifest::Manifest;
use crate::registry::Registry;

pub fn runtime() -> ModuleRuntime {
    ModuleRuntime::default()
}

pub async fn run(
    handle: KernelHandle,
    manifest: Manifest,
    _registry: Registry,
) -> anyhow::Result<()> {
    let keys = manifest.on_change.keys().cloned().collect::<Vec<_>>();
    let mut rx = handle.subscribe(&keys).await;
    while let Some(event) = rx.recv().await {
        let _: &ChangeEvent = &event;
    }
    Ok(())
}
```

Build wiring is generated from the folder tree by `build.rs`; do not add module declarations to `src/main.rs`. Python modules are discovered and launched dynamically at runtime without recompiling the Rust binary.

## Writing a Python module

Python modules import the bundled SDK from `python/snus.py`:

```python
import snus

mod = snus.Module()

@mod.command("greet")
def cmd_greet(ctx):
    who = ctx.args[0] if ctx.args else "world"
    ctx.set("hello.greeting", {"who": who})
    return snus.ok(f"Hello, {who}!", data=ctx.get("hello.greeting"))

@mod.on_change("hello.greeting")
def on_greeting(event):
    mod.log(f"greeting updated by {event.source}: {event.new}")

@mod.render_notification
def render(event, account_hash):
    return f"Greeting updated: {event.new}"

@mod.task
def periodic():
    while not mod.sleep(60):
        pass

mod.run()
```

Optional manifest fields for Python modules:

- `runtime`: `"python"` (optional; auto-detected when no Rust entrypoint is present)
- `entrypoint`: relative path to the `.py` file (optional; defaults to `<name>.py`, `module.py`, or `main.py`)
- `config.python` / `config.python_env` / `SNUS_PYTHON`: custom Python interpreter path (otherwise uses `<module>/.venv/bin/python3`, `.venv/bin/python3`, or `python3`)

## Manifest fields

- `name`: stable module identifier.
- `kind`: `input` or `output`.
- `entries`: DB keys owned or used by the module. `*` is allowed only in subscription patterns such as `subscriptions.*@*`.
- `on_change`: map from key or `key@*` pattern to handler name. Handler config may include `"personalized": true`.
- `commands`: command metadata for `/help <module>`, Telegram routing, and API discovery. Each entry has `name`, `description`, and `usage`.
- `config`: module-specific JSON config. Environment variable names belong here too, for example `bind_env` and `token_env` for the API.
- `help`: text shown by `/help <module>`.
- `subscription_start`: message sent right after `/subscribe <module>`.

`help` and `subscription_start` are optional. If `help` is missing, it is generated from `commands`.

## Module runtimes

`build.rs` sets `ModuleRuntime.name` and `kind` from the manifest, so entrypoints return `ModuleRuntime::default()`. `ModuleRuntime` supplies:

- `commands`: executable command handlers keyed by name. User-facing descriptions and usage strings live in the manifest.
- `render_notification`: optional renderer for change events.

Commands are namespaced: `/ristocloud menu` dispatches to module `ristocloud`, command `menu`.

## Telegram notifications

To receive module updates:

- Send `/subscribe <module>`.
- The bot stores `<subscription_prefix>.<module>@<hashed-user>`, where `subscription_prefix` comes from the Telegram module config (default key in manifest: `subscriptions`).
- When a watched key changes, the module updates are rendered and sent to subscribed chats.

Use `on_change` with `"handler": "on_module_update", "personalized": false` for one shared message. Use `personalized: true` for per-account rendering.
