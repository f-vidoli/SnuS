# SnuS

Server modulare per la gestione di bot degli studenti dagli studenti della SnS. Questa repo contiene il codice del server ed espone per adesso un bot telegram @SnuS_testbot e un api disponibile sulla rete WiFi (sarà esposta quando ci sarà un server). Moduli API per python e rust si possono trovare qua dentro ma saranno riorganizzati nella loro repo tra un po.

## Layout

```text
src/                 core kernel, DB, manifest loader, registry, generated module wiring
inputs/<module>/     input module manifest and Rust entrypoint
outputs/<module>/    output module manifest and Rust entrypoint
docs/                developer documentation
db.sqlite            SQLite database
```

Modules are resolved from `inputs/` and `outputs/`. `build.rs` scans those folders and generates declarations for Rust modules, while Python modules (`<name>.py`, `module.py`, or `main.py`) are loaded dynamically at runtime using `python/snus.py`.

Current modules:

- `inputs/ristocloud`: fetches canteen menu data.
- `outputs/telegram`: Telegram command router and notification delivery.
- `outputs/console`: logs watched entries.
- `outputs/api`: HTTP API bound to the LAN/WiFi network.

## Run

```bash
RUST_LOG=info cargo run
```

Telegram token, salt, and subscription prefix are configured in `outputs/telegram/manifest.json`; environment variable names are configurable there too.

The API binds to `0.0.0.0:8080` by default. Set a token before exposing it on WiFi:

```bash
SNUS_API_TOKEN=choose-a-secret RUST_LOG=info cargo run
curl http://<host-ip>:8080/v1/health
curl -H 'Authorization: Bearer choose-a-secret' http://<host-ip>:8080/v1/modules
```

Use `outputs/api/manifest.json` `config.bind` or the `config.bind_env` variable to change the address.

## Telegram commands

- `/start`, `/help`: show help
- `/help <module>`: show a module's help from its manifest
- `/whoami`: show your hashed account ID
- `/subscribe <module>`: subscribe to module notifications
- `/unsubscribe <module>`: unsubscribe from module notifications
- `/subscriptions`: list your active subscriptions
- `/<module> <command> [args...]`: run a module command, for example `/ristocloud menu`

## Privacy, keys, and API clients

Keys use `module.name` (public) or `module.name@account` (private). Telegram account IDs are salted SHA-256 hashes of usernames, with chat ID as fallback. The DB does not store usernames. Module help, startup messages, command metadata, and config keys live in each module's `manifest.json`.

The HTTP API shares only public entries unless the caller supplies their `/whoami` hash via `X-Account-Hash` (or `?account_hash=`), which unlocks only their own `@account` entries.

API client modules are included for development:

- Python: `python/snus_api.py` (`from snus_api import SnusClient`)
- Rust: `src/api_client.rs` (`snus::api_client::{SnusClient, BlockingSnusClient}`)

## Documentation

- `docs/ARCHITECTURE.md`
- `docs/MODULES.md`
- `docs/DEVELOPMENT.md`
- `docs/openapi.yaml`
