# gnvipi — Universal LLM API Gateway (Rust)

Rust rewrite of the gateway backend for Cloudflare Workers (branch
`legacy/rust-gateway`). The Go implementation is archived at
`legacy/go-gateway` and in release `v0.11.0`; this branch replaces it module by
module (tracking issue: #505).

The `web/admin` frontend is unchanged and shared with the released Go server.

## Layout

| Path | Contents |
|---|---|
| `crates/worker` | Worker entry: API-key auth, model routing, OpenAI-Chat pass-through |
| `crates/stream` | SSE reader/writer |
| `migrations/` | SQL schema (Postgres), unchanged |
| `web/admin/` | Admin console, unchanged |

Not ported yet: admin API/console serving, provider store, cross-protocol
translation, captcha. The branch stays separate from `main` until the cutover.

## Build and verify

Requires Rust with the `wasm32-unknown-unknown` target.

```sh
cargo test
cargo build --release --target wasm32-unknown-unknown
```

`worker-build --release` run in `crates/worker` produces the deployable bundle
(`crates/worker/build/`), which `wrangler.jsonc` points at. Deployment is handled by the operator; no
credentials live here.

## Configuration

Worker secrets/vars only (`GNVIPI_API_KEYS`, `GNVIPI_PROVIDERS`); see
`docs/rust.md`. `.dev.vars` and build output are gitignored.
