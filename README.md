# gnvipi — Universal LLM API Gateway

Rust gateway for Cloudflare Workers, with the unchanged vanilla-JS Admin
Console in `web/admin`. The Go implementation is archived at
`legacy/go-gateway` (release `v0.11.0`); this branch is the replacement
(tracking issue #505, cutover #513).

## What it does

- Speaks OpenAI Chat Completions (`/v1/chat/completions`), Anthropic
  Messages (`/v1/messages`) and OpenAI Responses (`/v1/responses`), streaming
  included, and translates between any inbound and upstream protocol.
- Resolves models through D1: exact aliases, `prefix/*` wildcards, fallbacks
  and the virtual models `automode` / `cycle`.
- Authenticates gateway calls with D1 `gw_` tokens (or legacy env keys) and the
  Admin Console with sessions, `adm_` tokens, CSRF and lockout.
- Stores providers, keys (AES-256-GCM sealed), models, settings, users, tokens,
  audit and stats in Cloudflare D1 (`migrations-d1/`).

## Layout

| Path | Contents |
|---|---|
| `crates/worker` | Worker entry, D1 glue, inbound/outbound proxying, admin routing |
| `crates/adapters` | Wire ⇄ IR request/response/SSE adapters for the three protocols |
| `crates/protocol` | IR types, error model, wire error encoding |
| `crates/dispatch` | Model resolution, fallbacks, retry, limiter, relay/stream translation |
| `crates/store` | D1/SQLite store, migrations, snapshots, identity, stats |
| `crates/security` | Argon2id, tokens, CSRF, keyring, SSRF, redaction |
| `crates/admin` | Admin JSON API, sessions, users/tokens/audit, embedded assets |
| `crates/telemetry` | Token estimate and rolling stats aggregation |
| `crates/stream` | SSE reader/writer |
| `migrations-d1/` | D1 migrations |
| `web/admin/` | Admin Console (unchanged) |
| `mail-worker/` | Cloudflare-hosted SMTP relay that sends the reveal codes |

## Build and verify

```sh
rustup target add wasm32-unknown-unknown
cargo test --workspace
cargo check -p gnvipi-worker --target wasm32-unknown-unknown
(cd crates/worker && worker-build --release)   # bundle in crates/worker/build/
```

## Deploy (operator)

```sh
wrangler d1 migrations apply gnvipi --remote
wrangler deploy
```

Secrets/vars: `GNVIPI_MASTER_KEY`, optional `GNVIPI_MASTER_KEY_VERSION` /
`GNVIPI_MASTER_KEY_PREVIOUS`, `GNVIPI_ADMIN_TOKEN` (bootstrap only),
`GNVIPI_ADMIN_PEPPER`, `GNVIPI_ADMIN_ORIGIN`, `RESEND_API_KEY`,
`GNVIPI_MAIL_FROM`, optional `GNVIPI_NVIDIA_CATALOG_URL`, and the legacy
`GNVIPI_API_KEYS` / `GNVIPI_PROVIDERS` for dev fallback. Details in
`docs/rust.md`.

The Admin Console is served at `/` (clean paths such as `/models`, `/tokens`);
`/admin` redirects there. The JSON API lives under
`/admin/api/*`.
