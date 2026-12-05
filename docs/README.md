# Documentation

| Document | What it covers |
|---|---|
| [rust.md](rust.md) | Rust worker: crates, D1 schema, configuration, routes, verification. |
| [providers.md](providers.md) | Provider v2 schema, wildcard routing, fallbacks, timeouts. |
| [auth.md](auth.md) | Ownership model, roles, sessions, bootstrap, key reveal. |
| [clients.md](clients.md) | Client setup and cross-protocol compatibility. |
| [architecture/admin-console.md](architecture/admin-console.md) | Admin Console JSON API and SPA contract. |
| [development/conventions.md](development/conventions.md) | Commit/branch conventions. |
| [superpowers/plans/2026-12-05-rust-gateway-cutover.md](superpowers/plans/2026-12-05-rust-gateway-cutover.md) | The cutover plan. |

Operator deployment is `wrangler deploy` after `wrangler d1 migrations apply`;
there are no Go build/run steps on this branch.
