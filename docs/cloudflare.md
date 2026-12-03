# Deploying the gateway on Cloudflare

This directory ships a **Workers + Containers** target: a Worker that owns one
Durable Object, which runs the existing gateway image (same `Dockerfile` as the
compose deployment) and forwards every request to it.

It exists so the gateway can run on Cloudflare's network without rewriting the
Go server. It is **not** a Workers-only rewrite: Chromium, Postgres and the
Go binary still run inside the container.

## What runs where

```
client ──► Worker (gnvipi-gateway)
             └── Durable Object "gateway" (SQLite storage)
                   └── Container: Dockerfile image, serve on :8080
                         ├── Postgres (external, reachable from Cloudflare)
                         └── upstream providers
```

- The Worker forwards the original path, body and headers; SSE streams pass
  through untouched.
- The Durable Object keeps exactly one container warm (10 minutes of inactivity
  before scale-to-zero), so in-memory stats stay coherent.
- The container entrypoint is
  `/usr/local/bin/serve -auto -addr :8080 -auto-migrate`. Migrations are
  idempotent and take a Postgres advisory lock, so a restart is safe.

## Prerequisites

| Requirement | Why |
|---|---|
| **Workers Paid** plan | Containers are not available on the Free plan. |
| Docker running where you deploy | `wrangler deploy` builds and pushes the image. The image must be `linux/amd64`. |
| Postgres reachable from Cloudflare | The LAN-only Postgres used by the compose deployment is not reachable. Use a managed Postgres (Neon, Supabase, RDS, …) and give the Worker its TLS URL. |
| Cloudflare API token | Scopes: *Workers Scripts: Edit*, *Workers Containers: Edit*, *Account Settings: Read*. Store it as a GitHub environment secret, never in the repo. |

The schema is Postgres-specific (`jsonb`, generated columns, triggers, advisory
locks). **D1 is not a drop-in replacement** — do not point `GNVIPI_DATABASE_URL`
at D1.

## Configuration

`wrangler.jsonc` defines one container using the `durable_object` scheduling
policy:

- image: the repository `Dockerfile` (`build_context: ../..`)
- instance: `standard-1` (0.5 vCPU, 4 GiB, 8 GB disk) — Chromium plus the Go
  server do not fit in the 1 GiB `basic` size
- storage: Durable Object SQLite (state, not application data)

Change the instance size in `src/index.js` (`INSTANCE_TYPE`) if the captcha
worker is disabled and `basic` is enough.

## Secrets

Nothing is hardcoded. Every value below is a **Worker secret**; the Worker
copies the non-empty ones into the container environment at start.

| Secret | Purpose |
|---|---|
| `GNVIPI_MASTER_KEY`, `GNVIPI_MASTER_KEY_VERSION` | provider-key encryption |
| `GNVIPI_ROOT_PASSWORD`, `GNVIPI_ROOT_EMAIL` | first root account seed |
| `GNVIPI_DATABASE_URL` | external Postgres URL (TLS required) |
| `GNVIPI_PUBLIC_URL` | public URL used in admin links |
| `GNVIPI_TRUSTED_PROXIES` | peers allowed to set `X-Forwarded-*` (see below) |
| `GNVIPI_DB_MAX_CONNS` | pgx pool size |
| `GNVIPI_PASSWORD_PEPPER` | password hashing pepper (optional) |
| `GNVIPI_SMTP_*` | outbound mail (optional) |

Set them interactively:

```sh
cd deploy/cloudflare
npm install
export CLOUDFLARE_API_TOKEN=...      # scoped token, never committed
export CLOUDFLARE_ACCOUNT_ID=...
npx wrangler secret put GNVIPI_MASTER_KEY
# ...repeat per secret
npx wrangler deploy
```

Or push them from GitHub environment `cloudflare` via the **Deploy Cloudflare**
workflow (`.github/workflows/deploy-cloudflare.yml`). The workflow only writes
secrets that are non-empty, so an unset secret never clears an existing value.

## Admin console behind the Worker

The Worker rewrites the request URL to the container, so the container sees
`Host: container`. It also sends:

- `X-Forwarded-Proto: https`
- `X-Forwarded-Host: <public host>`
- `X-Forwarded-For: <client IP>`

The admin origin/CSRF check honours `X-Forwarded-Host` **only from a trusted
peer**, mirroring the existing `X-Forwarded-Proto` rule. Because the container
port is not routable from the internet (only the Durable Object can reach it),
set:

```
GNVIPI_TRUSTED_PROXIES=0.0.0.0/0
```

Without this, admin sign-in behind the Worker fails the same-origin check
(`Host: container` vs `Origin: https://<public host>`).

Additionally put **Cloudflare Access** in front of `/admin` and keep WAF rate
limits on `/v1/*`; the Worker does not add authentication of its own.

## Operations

| Task | Command |
|---|---|
| Logs | `npx wrangler tail --config wrangler.jsonc` (Worker) and Containers logs in the dashboard |
| List containers | `npx wrangler containers list` |
| Roll back the Worker | `npx wrangler rollback --config wrangler.jsonc` |
| Run migrations manually | `serve migrate` from any host that can reach `GNVIPI_DATABASE_URL` |

Cold start is the container boot plus the server readiness probe (a few
seconds); Chromium starts lazily, so the first captcha login after idle is
slower.

## Cost

Containers are billed per 10 ms while running, on top of the $5/month Workers
Paid plan: 25 GiB-hours of memory, 375 vCPU-minutes and 200 GB-hours of disk are
included per month. `standard-1` provisions 4 GiB, so the included memory is
roughly 6 hours of runtime; idle scale-to-zero keeps personal use close to the
base plan. Egress is billed per GB outside the included allotment (1 TB in
North America/Europe, 500 GB elsewhere).

## Caveats

- No persistent container disk. All state must live in Postgres (it already
  does); logs written inside the container disappear when it stops.
- One container instance. This is deliberate (single gateway, coherent stats)
  and matches the compose deployment's `max-inflight` model.
- The image is large (Debian + Chromium). The build is cached by Docker layers,
  but the first deploy takes minutes.
- `-auto-migrate` is meant for development; with a single container and the
  advisory lock it is safe here. For stricter control, remove it from the
  entrypoint and run `serve migrate` as a release step.