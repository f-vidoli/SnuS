# Architecture

SnuS is a small modular runtime built around a SQLite-backed key/value kernel. Modules live in `inputs/` and `outputs/` and are discovered at build time and runtime; there is no central `mod.rs` listing modules.

## Runtime model

- `src/kernel.rs`: owns the DB, validates keys, writes entries, and broadcasts change events. Unchanged writes do not emit events.
- `src/db.rs`: SQLite storage. Entries are JSON values keyed as `module.name` or `module.name@account`.
- `src/manifest.rs`: manifest schema, loader, and shared config/env helpers.
- `src/registry.rs`: manifest-aware command and notification runtime table.
- `src/main.rs`: creates the kernel, loads manifests, starts discovered modules, and waits for Ctrl+C.

## Module model

A module is a directory under `inputs/` or `outputs/` containing:

- `manifest.json`
- a Rust entrypoint (`<name>.rs`, `module.rs`, `lib.rs`, or `main.rs`) or a Python entrypoint (`<name>.py`, `module.py`, or `main.py`)

`build.rs` scans those directories, reads each manifest, and generates `OUT_DIR/modules.rs` for Rust modules. Python modules are discovered at runtime by `src/main.rs` and hosted via `src/python.rs` and `python/snus.py` over a JSON-lines stdio RPC bridge. The generated file declares each Rust module and exposes `discovered_runtimes()` and `discovered_run()`. `src/main.rs` includes the generated file.

`build.rs` copies each manifest's `name` and `kind` into the generated runtime. Module entrypoints return `ModuleRuntime::default()` and export:

```rust
pub fn runtime() -> ModuleRuntime;
pub async fn run(
    handle: KernelHandle,
    manifest: Manifest,
    registry: Registry,
) -> anyhow::Result<()>;
```

The manifest `kind` must match its parent directory: `inputs/` requires `"input"` and `outputs/` requires `"output"`.

## Inputs and outputs

- `inputs/ristocloud`: fetches menu data and writes `ristocloud.menu` and `ristocloud.status`.
- `outputs/telegram`: Telegram transport, command router, and notification fan-out.
- `outputs/console`: logs watched entries.
- `outputs/api`: HTTP API over LAN/WiFi.

Telegram is an output module even though it handles inbound messages; its role is delivering bot responses and module notifications.

## Commands

Input modules declare command metadata, `help`, and `subscription_start` in manifests and implement handlers in `runtime()`. Telegram parses `/<module> <command> [args...]` and calls `Registry::dispatch_command`; `/help <module>` reads help from the target module's manifest. The HTTP API exposes module metadata through `/v1/modules` and the same command registry through `/v1/modules/:module/commands/:command`.

## Events and subscriptions

Outputs subscribe to keys declared in `on_change`. Values are rendered once by the module runtime for non-personalized notifications and sent to accounts with `subscriptions.<module>@<hash>` set to `true`.

Telegram account IDs are salted SHA-256 hashes of usernames, with chat ID as fallback, so the DB does not store usernames.
