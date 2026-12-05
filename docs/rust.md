# Rust backend

The gateway is Rust-only (issue #505, cutover #513). Go lives only on
`legacy/go-gateway` / `v0.11.0`.

## Crates

| Crate | Responsibility |
|---|---|
| `gnvipi-stream` | SSE reader/writer |
| `gnvipi-protocol` | IR, `gwerr`, error encoding, streaming events |
| `gnvipi-security` | Argon2id passwords, tokens, CSRF, keyring, SSRF, redaction |
| `gnvipi-adapters` | Chat/Messages/Responses request + response + SSE adapters and writers |
| `gnvipi-dispatch` | Resolver, fallback chain, retry, limiter, virtual models, relay, frame translator |
| `gnvipi-store` | D1/SQLite port, schema, provider/key/model/identity/stats queries, snapshots |
| `gnvipi-admin` | Admin JSON API, sessions, CSRF, users/tokens/audit, providers/models/config, embedded console assets |
| `gnvipi-telemetry` | Token estimate and 200-event stats aggregation |
| `gnvipi-worker` | Cloudflare Worker entry, D1 glue, inbound routes, admin/playground/NVIDIA intercepts, fetch prober and mailer |

## Data model

D1 only. `migrations-d1/0001_schema.sql` is the translated schema (users,
sessions, tokens, providers, keys, models, settings, audit, NVIDIA catalog) with
root/last-superuser/scope guards as SQLite triggers. `0002_stats.sql` holds the
200-event stats ring. Apply with:

```sh
wrangler d1 migrations apply gnvipi --remote
```

## Configuration

| Name | Meaning |
|---|---|
| `GNVIPI_MASTER_KEY` | base64 32-byte keyring key (required for admin and sealed provider credentials) |
| `GNVIPI_MASTER_KEY_VERSION` | current key version (default 1) |
| `GNVIPI_MASTER_KEY_PREVIOUS` | JSON `[{"version":N,"key":"base64"}]` for rotation |
| `GNVIPI_ADMIN_TOKEN` | bootstrap-only admin token while `users` is empty |
| `GNVIPI_ADMIN_PEPPER` | optional HMAC pepper for password hashes |
| `GNVIPI_ADMIN_ORIGIN` | expected browser origin (`https://gw.example.com`) |
| `RESEND_API_KEY` / `GNVIPI_MAIL_FROM` | token-reveal mail transport; without the key, the `MAIL` Email Service binding from `wrangler.jsonc` is used instead. The binding needs the sender domain onboarded, and a Workers Free account only delivers to verified destination addresses (`E_RECIPIENT_PLAN_RESTRICTED`); arbitrary recipients need Workers Paid |
| `MAIL_RELAY` (binding) | service binding to `mail-worker/`, the send path in production; it has no public hostname |
| `GNVIPI_MAIL_WORKER_URL` / `GNVIPI_MAIL_WORKER_TOKEN` | plain-HTTP fallback for a relay deployed elsewhere, used only when the binding is absent |
| `GNVIPI_NVIDIA_CATALOG_URL` | catalog source (default `https://build.nvidia.com/models.md`, the challenge-free markdown alternate) |
| `GNVIPI_CAPTCHA_CHAMPION` | optional `cf_clearance`-style cookie sent when fetching the catalog; challenges still answer 503 |
| `CLOUDFLARE_ACCOUNT_ID` / `CLOUDFLARE_API_TOKEN` | optional Browser Rendering fallback for the catalog |
| `GNVIPI_API_KEYS` / `GNVIPI_PROVIDERS` | legacy dev-only fallback when D1 has no routes |

## Routes

- `POST /v1/chat/completions`, `POST /v1/messages`, `POST /v1/responses` — inbound
  protocols; streaming translated per SSE frame.
- `GET /v1/models` — D1 catalog for the calling account.
- `GET /healthz` — liveness.
- Cron `*/10 * * * *` — retention, mirroring the Go gateway: expired, idle (>12h)
  and revoked sessions; login attempts >30d; audit >30d (`GNVIPI_AUDIT_RETENTION_DAYS`,
  1–36500) with a rolling cap of `GNVIPI_AUDIT_MAX_ROWS` (default 5000) that never
  evicts rows younger than 7 days, 500 rows per pass; revoked tokens >30d.
- Asset responses: shell `no-cache` + ETag (304), bundles `immutable` with a
  `?v=<hash>` URL; a deploy changes the hash.
- `mail-worker/` — standalone Worker (`POST /send`) that relays reveal codes over SMTP; deploy with `wrangler deploy --config mail-worker/wrangler.jsonc`; the gateway reaches it over the `MAIL_RELAY` service binding, so it needs no route
- `/` + clean console paths — Admin Console (sessions/CSRF, users, tokens reveal,
  providers/keys/models, config, stats frames, audit, chromes, NVIDIA rescan,
  playground).

## CI/CD

`CI` runs on every push and pull request: fmt, clippy, the workspace tests, the
wasm check, the mail-worker syntax check, a real `worker-build` bundle, a
`wrangler deploy --dry-run` for both configs, and the frontend typecheck/tests/
build with a committed-artifact diff.

`Deploy` runs on `main`, `legacy/rust-gateway` and manual dispatch. It refuses
to start without `CLOUDFLARE_API_TOKEN` and `CLOUDFLARE_ACCOUNT_ID` (a skipped
deploy used to report success), applies D1 migrations, deploys the gateway and
the mail relay, then smoke-tests the live site: healthz, the console shell, the
`/admin` redirect and a 304 on the bundle ETag.

## Verification

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo check -p gnvipi-worker --target wasm32-unknown-unknown
```

D1 SQL is exercised natively through `SqliteDb::memory()` (same dialect as D1).
