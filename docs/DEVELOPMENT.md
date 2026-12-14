# Development

## Commands

```bash
cargo fmt
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
cargo build
RUST_LOG=info cargo run
```

## Environment

Environment variable names are module config, not global constants:

- Telegram: `config.token_env`, `config.token_file`, `config.token_key`, `config.salt_env`, and `config.salt` in `outputs/telegram/manifest.json`.
- RistoCloud: `config.link_env` and `config.poll_secs_env` in `inputs/ristocloud/manifest.json`.
- API: `config.bind_env` and `config.token_env` in `outputs/api/manifest.json`.
- `RUST_LOG`: log filter for the whole process.

## API on the LAN/WiFi network

The API is an output module discovered from `outputs/api/manifest.json`. It binds to `0.0.0.0:8080` by default, so it is reachable from other devices on the same WiFi network:

```bash
SNUS_API_TOKEN=choose-a-secret RUST_LOG=info cargo run
curl http://<host-ip>:8080/v1/health
curl -H 'Authorization: Bearer choose-a-secret' http://<host-ip>:8080/v1/modules
```

Restrict port 8080 with your OS firewall to the LAN subnet when possible. If the configured token environment variable is unset, all API endpoints except `/health` are unauthenticated.

Private entries (`module.name@account`) are scoped to the caller's `/whoami` hash passed in `X-Account-Hash` (or `?account_hash=`). Without a matching hash, `/v1/entries` returns only public entries (keys without `@`) and direct access to `module.name@account` returns `403 Forbidden`.

## Client SDKs

- **Python (`python/snus_api.py`)**: `from snus_api import SnusClient` (`SnusClient.from_env()` reads `SNUS_API_URL`, `SNUS_API_TOKEN`, `SNUS_ACCOUNT_HASH`).
- **Rust (`src/api_client.rs` / `snus::api_client`)**: `snus::api_client::SnusClient` (async) and `snus::api_client::BlockingSnusClient` (sync).

See `docs/openapi.yaml` for the HTTP contract.

## Layout

```text
src/                 core kernel, DB, manifests, registry, generated module wiring
inputs/<module>/     input module manifest and Rust entrypoint
outputs/<module>/    output module manifest and Rust entrypoint
docs/                developer documentation
db.sqlite            SQLite database
```

`build.rs` scans `inputs/` and `outputs/` and generates module declarations. No central `mod.rs` is used for modules.

## Privacy

Telegram stores hashed account identifiers, not usernames. `/whoami` shows the hash used in DB keys. Use a stable configured salt in production so existing account keys remain stable.
