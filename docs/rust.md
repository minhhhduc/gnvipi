# Rust backend

The gateway is being rewritten in Rust (issue #505). This branch builds with
Cargo and contains no Go code.

## Modules

| Crate | Module | Ported from | Tests |
|---|---|---|---|
| `crates/stream` | `lib.rs` | `internal/gateway/sse` | 10 |
| `crates/protocol` | `ir.rs` | `internal/gateway/ir` (request + reasoning) | 8 |
| `crates/protocol` | `gwerr.rs` | `internal/gateway/gwerr` | 5 |
| `crates/protocol` | `gwerr_encode.rs` | `internal/gateway/gwerr/encode.go` | 4 |
| `crates/security` | `auth.rs` | `internal/auth` (password + tokens) | 8 |
| `crates/security` | `redact.rs` | `internal/gateway/redact` | 9 |
| `crates/security` | `keyring.rs` | `internal/providerstore` crypto | 6 |
| `crates/security` | `csrf.rs` | `internal/auth/csrf.go` | 5 |
| `crates/security` | `ssrf.rs` | `internal/gateway/provider` URL policy | 5 |
| `crates/adapters` | `openaichat/encode.rs` | `internal/gateway/outbound/openaichat` (request) | 6 |
| `crates/adapters` | `openaichat/inbound.rs` | `internal/gateway/inbound/openaichat` | 9 |
| `crates/adapters` | `openaichat/stream.rs` | Chat SSE stream parsing | 5 |
| `crates/adapters` | `anthropic/decode.rs` | `internal/gateway/inbound/anthropic` | 6 |
| `crates/adapters` | `anthropic/encode.rs` | `internal/gateway/outbound/anthropic` | 6 |
| `crates/adapters` | `anthropic/response.rs` | Anthropic response parsing | 2 |
| `crates/adapters` | `anthropic/stream.rs` | Anthropic SSE stream parsing | 5 |
| `crates/adapters` | `responses/decode.rs` | `internal/gateway/inbound/openairesponses` | 5 |
| `crates/adapters` | `responses/encode.rs` | `internal/gateway/outbound/openairesponses` | 5 |
| `crates/adapters` | `responses/response.rs` | Responses body parsing | 3 |
| `crates/adapters` | `responses/stream.rs` | Responses SSE stream parsing | 5 |
| `crates/adapters` | `tests/matrix.rs` | 9-protocol decode/encode matrix | 3 |
| `crates/dispatch` | `registry.rs` | `internal/gateway/routing` | 8 |
| `crates/dispatch` | `fallback.rs` | `internal/gateway/reliability` (failover) | 5 |
| `crates/dispatch` | `retry.rs` | `internal/gateway/reliability` (retry) | 4 |
| `crates/dispatch` | `limiter.rs` | per-provider concurrency | 4 |
| `crates/dispatch` | `virtual_models.rs` | automode/cycle/prior-response | 6 |
| `crates/dispatch` | `relay.rs` | passthrough + cross-protocol translation | 5 |
| `crates/store` | `sql.rs` | D1/SQLite `Database` port | 0 |
| `crates/store` | `ops.rs` | provider/key/model store | 4 |
| `crates/store` | `sqlite.rs` | native SQLite backend (D1 dialect) | 6 |
| `crates/store` | `snapshot.rs` | routing snapshot | 4 |
| `crates/worker` | `d1.rs` | Cloudflare D1 adapter | 0 |
| `crates/worker` | `lib.rs` | new Worker entry (auth, routing, chat pass-through) | 6 |
| `crates/admin` | `auth.rs` | admin access, sessions, login/lockout | 9 |
| `crates/admin` | `users.rs` | users API + bootstrap | 3 |
| `crates/admin` | `tokens.rs` | tokens + OTP reveal | 4 |
| `crates/admin` | `audit.rs` | audit pagination | 2 |
| `crates/admin` | `assets.rs` | embedded console assets | 2 |
| `crates/admin` | `providers.rs` | provider metadata API + probe port | 0 |
| `crates/admin` | `keys.rs` | provider-key API (redaction, sharing) | 0 |
| `crates/admin` | `models.rs` | provider models, catalog, masks | 0 |
| `crates/admin` | `config.rs` | automode/cycle/search | 0 |
| `crates/admin` | `stats.rs`, `chromes.rs` | documented headless shapes | 0 |
| `crates/worker` | `admin_glue.rs` | `/admin` assets + JSON API over D1 | 0 |
| `crates/telemetry` | `lib.rs` | token estimate + 200-event stats ring | 5 |
| `crates/worker` | `gateway_d1.rs` | D1 token auth, catalog, upstream selection | 0 |

## Build and run locally

```sh
rustup target add wasm32-unknown-unknown
cargo test --workspace
cargo check -p gnvipi-worker --target wasm32-unknown-unknown
(cd crates/worker && worker-build --release)   # bundle: crates/worker/build/
```

Apply the D1 schema once per database:

```sh
wrangler d1 migrations apply gnvipi --remote
```

`wrangler dev` (outside this repo's scope) runs the bundle locally; deployment is
handled by the operator.

## Configuration

| Name | Meaning |
|---|---|
| `GNVIPI_API_KEYS` | comma-separated gateway keys |
| `GNVIPI_PROVIDERS` | JSON array: `name`, `base_url`, `api_key`, `models`, `wildcard` |

Set them as Worker secrets. `.dev.vars` is gitignored; nothing is committed.

## Parity checklist

- [x] SSE reader/writer
- [x] gwerr (kinds, status mapping, scrubbing)
- [x] redact (auth forms, configured-key variants, JSON)
- [x] IR request model + reasoning mapping
- [x] auth: argon2id password hashing, tokens, scopes, sessions
- [x] keyring: provider-key AES-256-GCM encryption and rotation
- [x] csrf: double-submit tokens and origin checks
- [x] ssrf: provider URL policy
- [x] gwerr wire encoding (3 protocols + SSE)
- [x] OpenAI Chat adapter (request encode, decode, response, SSE)
- [x] Anthropic Messages adapter
- [x] OpenAI Responses adapter + 9-combination matrix
- [x] dispatch: resolution, fallback, retry, limiter, virtual models, relay
- [x] provider/key/model store over `migrations-d1/` (D1/SQLite dialect, tested natively)
- [x] admin API + static `web/admin`
- [ ] cutover: delete `legacy/go-gateway` dependency, switch CI/release
