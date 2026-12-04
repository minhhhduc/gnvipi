# Rust backend

The gateway is being rewritten in Rust (issue #505). This branch builds with
Cargo and contains no Go code.

## Modules

| Rust | Ported from | Tests |
|---|---|---|
| `src/sse.rs` | `internal/gateway/sse` | Go suite carried over (10) |
| `src/gwerr.rs` | `internal/gateway/gwerr` | kind/status mapping and scrubbing (5) |
| `src/redact.rs` | `internal/gateway/redact` | auth forms, encoded key variants, header values, JSON scrub (9) |
| `src/ir.rs` | `internal/gateway/ir` (request + reasoning) | protocol, blocks, images, tools, sampling, reasoning mapping (8) |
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
- [ ] Chat/Messages/Responses adapters (9 combinations)
- [ ] provider/key/model store over `migrations/`
- [ ] admin API + static `web/admin`
- [ ] cutover: delete `legacy/go-gateway` dependency, switch CI/release
