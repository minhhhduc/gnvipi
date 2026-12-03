# gnvipi-edge — Rust backend for Cloudflare Workers

Backend-first Rust port of the gateway. Application code is **Rust only**
(`workers-rs`); the existing `web/admin` frontend is untouched and the Go server
keeps serving everything this crate does not cover yet.

## Milestone 1 (this crate)

- `GET /healthz`
- API-key authentication (`GNVIPI_API_KEYS`, constant-time compare)
- `GET /v1/models` from configured providers
- `POST /v1/chat/completions` streaming pass-through to a provider selected by
  model id, with the client credential swapped for the provider credential

Not ported yet: admin console/API, provider store (Postgres), virtual models,
cross-protocol translation (`/v1/messages`, `/v1/responses`), captcha,
stats/usage log. Those stay on the Go backend until each is ported.

## Configuration

Secrets/vars (set locally in `.dev.vars`, in CI via GitHub environment secrets,
on Cloudflare with `wrangler secret put`; never committed):

| Name | Value |
|---|---|
| `GNVIPI_API_KEYS` | comma-separated gateway keys |
| `GNVIPI_PROVIDERS` | JSON array of providers |

```json
[
  {
    "name": "interface",
    "base_url": "https://inference.example.com/openai",
    "api_key": "…",
    "models": ["deepseek-ai/DeepSeek-V4.1-Flash-1017"]
  },
  {
    "name": "catch-all",
    "base_url": "https://other.example/v1",
    "api_key": "…",
    "wildcard": true
  }
]
```

`base_url` is the API root; the Worker appends `/chat/completions`. Exact model
matches win over `wildcard` entries.

## Local development (no Cloudflare account needed)

Requires Rust with the `wasm32-unknown-unknown` target and `worker-build`
(`cargo install worker-build --locked`).

```sh
# 1. Build the wasm worker
cd cf-rust
worker-build --release

# 2. Mock upstream (test tooling only, not deployed)
node tools/mock-upstream.mjs &

# 3. Local variables for the worker (gitignored)
cat > .dev.vars <<'EOF'
GNVIPI_API_KEYS=test-key
GNVIPI_PROVIDERS=[{"name":"mock","base_url":"http://127.0.0.1:9099/v1","api_key":"upstream-key","models":["mock-model"]}]
EOF

# 4. Run the worker in workerd
npx wrangler dev --config wrangler.jsonc --port 8787

# 5. Exercise it
curl -s localhost:8787/healthz
curl -s -H 'Authorization: Bearer test-key' localhost:8787/v1/models
curl -s -H 'Authorization: Bearer test-key' -H 'content-type: application/json' \
  -d '{"model":"mock-model","messages":[{"role":"user","content":"hi"}]}' \
  localhost:8787/v1/chat/completions
curl -sN -H 'Authorization: Bearer test-key' -H 'content-type: application/json' \
  -d '{"model":"mock-model","stream":true,"messages":[{"role":"user","content":"hi"}]}' \
  localhost:8787/v1/chat/completions
```

## Tests and checks

```sh
cargo test                                   # pure logic (auth, routing, config)
cargo check --target wasm32-unknown-unknown  # worker target compiles
```

## Deploy (later)

`wrangler deploy` after `worker-build --release`; add the Worker secrets listed
above. No `build.command` is configured so the same build works with
`wrangler dev` on machines without `worker-build` in `PATH`.