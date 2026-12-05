# Rust Gateway Parity Completion Plan

Goal: close the #513 residuals (#514) plus the gaps found by the route inventory, then re-scan with GitNexus and report only when clean.

| Task | Owner | Files | Acceptance |
|---|---|---|---|
| ✅ T1 Pre-commit fallback chain | runtime agent | `crates/worker/src/gateway_d1.rs`, `crates/worker/src/inbound.rs`, `crates/dispatch/src/lib.rs` | `resolve_candidates` returns the dispatch chain; `/v1/*` retries the next candidate on transport error or a status in `fallback_statuses` (default 408/429/5xx) while no bytes were committed; test covers retry then success. |
| ✅ T2 Stream stats + usage | runtime agent | `crates/dispatch/src/relay_stream.rs`, `crates/worker/src/inbound.rs` | `FrameTranslator` exposes last usage/stop reason; streamed events recorded to D1 on completion; usage carried into the terminal event when the upstream sends it separately. |
| ✅ T3 Admin deep links | admin agent | `crates/worker/src/admin_glue.rs` | `GET /admin/login` (and any `/admin/*` non-API path without an asset) serves the SPA index under the same auth guard. |
| ✅ T4 Playground target account | admin agent | `crates/worker/src/admin_glue.rs`, `crates/worker/src/inbound.rs` | `/admin/api/playground/*?user_id=` resolves for that account only when the session is superuser, else 403. |
| ✅ T5 Captcha champion hook | self | `crates/worker/src/nvidia.rs`, docs | `GNVIPI_CAPTCHA_CHAMPION` is sent as a cookie on catalog fetch; challenge stays an explicit 503. |

Status: all tasks complete in `871e926`; #514 closed. Captcha solving remains platform-limited (operator cookie + explicit 503).

After T1–T5: `cargo fmt/clippy/test/wasm`, wrangler local smoke (health, admin login page, translated chat, stream), `gitnexus analyze` + route/cypher scan, then close #514 and report.
