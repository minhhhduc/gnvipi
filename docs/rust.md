# Rust backend

The gateway is being rewritten in Rust (issue #505). This branch builds with
Cargo and contains no Go code.

## Modules

| Rust | Ported from | Tests |
|---|---|---|
| `src/sse.rs` | `internal/gateway/sse` | Go suite carried over (10) |
| `src/gwerr.rs` | `internal/gateway/gwerr` | kind/status mapping and scrubbing (5) |
| `src/gwerr_encode.rs` | `internal/gateway/gwerr/encode.go` | 3-protocol error bodies, status, SSE error events (4) |
| `src/adapters_openaichat.rs` | `internal/gateway/outbound/openaichat` (request) | messages, tool calls/results, image rescue, tools, sampling, response_format (6) |
| `src/redact.rs` | `internal/gateway/redact` | auth forms, encoded key variants, header values, JSON scrub (9) |
| `src/ir.rs` | `internal/gateway/ir` (request + reasoning) | protocol, blocks, images, tools, sampling, reasoning mapping (8) |
| `src/auth.rs` | `internal/auth` (password + tokens) | argon2id PHC with pepper, policy, API tokens, scopes, sessions (8) |
| `src/keyring.rs` | `internal/providerstore` crypto | AES-256-GCM seal, AAD binding, key rotation (6) |
| `src/csrf.rs` | `internal/auth/csrf.go` | double-submit tokens, origin/fetch-metadata checks (5) |
| `src/ssrf.rs` | `internal/gateway/provider` URL policy | scheme/host/port rules, metadata and private-IP bans (5) |
| `src/lib.rs` | new Worker entry (auth, routing, chat pass-through) | 6 |

## Build and run locally

```sh
rustup target add wasm32-unknown-unknown
cargo test
cargo build --release --target wasm32-unknown-unknown
worker-build --release          # deployable bundle under build/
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
- [ ] Chat/Messages/Responses adapters (9 combinations)
- [ ] provider/key/model store over `migrations/`
- [ ] admin API + static `web/admin`
- [ ] cutover: delete `legacy/go-gateway` dependency, switch CI/release
