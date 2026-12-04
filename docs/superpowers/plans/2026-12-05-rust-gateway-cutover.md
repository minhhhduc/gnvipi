# Rust Gateway Cutover (#513) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Finish the Rust-only gateway on `legacy/rust-gateway`: all three inbound protocols served with streaming translation, D1-backed stats, working prober/mailer, NVIDIA catalog rescan, playground endpoints, and the release/docs cutover, then close #505/#513.

**Architecture:** Keep adapters pure (wire JSON/SSE ⇄ IR) and put orchestration in `crates/dispatch` (relay) and `crates/worker` (D1 + fetch). Streaming is normalized through a new IR event enum so any inbound protocol can consume any upstream protocol. Stats rows live in D1 because Workers isolates do not share memory.

**Tech Stack:** Rust 2021, Cloudflare Workers (`worker` 0.9, D1, Fetch, Browser Rendering), SQLite dialect, `serde_json`, `worker-build`, GH Actions.

**Spec:** issue #513 (plus #505 and the contracts in `docs/architecture/admin-console.md`, `docs/architecture/overview.md`, `docs/providers.md`).

## Global Constraints

- No Go source may be read from `main`/`legacy/go-gateway`; SPA (`web/admin/src`) and docs are the contract.
- D1 is the only database: SQLite dialect, migrations under `migrations-d1/`, no Postgres.
- Every task ends green: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo check -p gnvipi-worker --target wasm32-unknown-unknown`.
- No secrets in the repo; configuration comes from Worker env/secrets only.
- No third-party origin loaded by the console; assets stay embedded.
- Conventional commits; one commit per task; never push to `main`.
- Tests for D1 code run on `SqliteDb::memory()` natively (same dialect as D1).

## Review Focus

- **Post-TTFB upstream failure**: once SSE bytes reach the client, translation must forward an error event, never attempt a fallback (framing is already committed).
- **Malformed partial JSON in tool arguments**: `input_json_delta` fragments may split any byte boundary; the writer must pass fragments through without re-parsing.
- **Missing upstream usage**: token accounting must fall back to estimation and never emit negative/zero totals when usage is absent.
- **Concurrent D1 writes for stats**: request completion may race; trimming must not delete rows another insert still needs to serve under the 200-row cap.
- **Client disconnect mid-stream**: the worker must stop pulling the upstream body; no zombie fetch or double error emission.

---

### Task 1: IR stream events + inbound parsers

**Files:**
- Create: `crates/protocol/src/stream.rs`
- Modify: `crates/protocol/src/lib.rs`
- Modify: `crates/adapters/src/openaichat/stream.rs`
- Modify: `crates/adapters/src/anthropic/stream.rs`
- Modify: `crates/adapters/src/responses/stream.rs`
- Test: inline `#[cfg(test)]` in each file

**Interfaces:**
- Consumes: existing `ChatStreamEvent`, `AnthropicStreamEvent`, `ResponsesStreamEvent`.
- Produces:
  ```rust
  pub enum StreamEvent {
      Start { id: String, model: String, usage: Option<Usage> },
      BlockStart { index: i32, block: Block },
      TextDelta { index: i32, text: String },
      JsonDelta { index: i32, partial: String },
      ThinkingDelta { index: i32, text: String },
      SignatureDelta { index: i32, signature: String },
      BlockStop { index: i32 },
      Finish { stop_reason: String, usage: Option<Usage> },
      Error { message: String },
  }
  ```
  and on each adapter module: `pub fn stream_event(event: &XStreamEvent) -> Option<StreamEvent>`.

- [ ] **Step 1: Write the failing test** in `crates/protocol/src/stream.rs`:

```rust
#[test]
fn stream_event_variants_carry_their_payload() {
    let event = StreamEvent::TextDelta { index: 2, text: "hi".into() };
    assert!(matches!(event, StreamEvent::TextDelta { index: 2, .. }));
    let finish = StreamEvent::Finish { stop_reason: "end_turn".into(), usage: None };
    assert!(matches!(finish, StreamEvent::Finish { .. }));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p gnvipi-protocol stream_event -- --nocapture`
Expected: FAIL (`StreamEvent` not found).

- [ ] **Step 3: Implement `StreamEvent` in `crates/protocol/src/stream.rs` and re-export it from `crates/protocol/src/lib.rs`.**

Derive `Debug, Clone, PartialEq`; map each adapter parser event in a new `stream_event` function: chat `role`/`delta.content` → `TextDelta`/`ThinkingDelta` (reasoning), `tool_calls` partial arguments → `JsonDelta`, `finish_reason` → `Finish`; Anthropic `message_start` → `Start`, `content_block_start` → `BlockStart`, deltas → matching variants, `message_delta` → `Finish`; Responses `response.created` → `Start`, `output_item.added` → `BlockStart`, `output_text.delta`/`function_call_arguments.delta`/reasoning deltas → matching variants, `completed/incomplete` → `Finish`.

- [ ] **Step 4: Write failing tests per adapter** that feed one representative raw SSE frame through the existing parser and assert the resulting `StreamEvent`:

```rust
#[test]
fn maps_text_delta_to_stream_event() {
    let events = parse("event: content_block_delta\ndata: {\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n");
    assert_eq!(super::stream_event(&events[0]), Some(StreamEvent::TextDelta { index: 0, text: "hi".into() }));
}
```

- [ ] **Step 5: Run the adapter tests; expect FAIL, implement `stream_event`, rerun to PASS; commit.**

```bash
git add crates/protocol/src crates/adapters/src
git commit -m "feat(rust): normalise adapter streams into IR events (#513)"
```

---

### Task 2: Outbound stream writers for all three protocols

**Files:**
- Create: `crates/adapters/src/openaichat/stream_encode.rs`
- Create: `crates/adapters/src/anthropic/stream_encode.rs`
- Create: `crates/adapters/src/responses/stream_encode.rs`
- Modify: each adapter `mod.rs` (`pub use stream_encode::encode_stream_event;`)

**Interfaces:**
- Consumes: `StreamEvent` from Task 1; `gnvipi_stream::{Event, format_event}`.
- Produces: `pub fn encode_stream_event(event: &StreamEvent) -> Vec<u8>` returning zero or more complete SSE frames. Chat starts with one `Start` carrying the assistant role delta; Anthropic emits `message_start`/`content_block_*`/`message_delta`/`message_stop`; Responses emits `response.created`/`response.output_item.added`/`response.output_text.delta`/…/`response.completed`.

- [ ] **Step 1: Write the failing test** (Anthropic):

```rust
#[test]
fn writes_text_delta_as_content_block_delta() {
    let bytes = encode_stream_event(&StreamEvent::TextDelta { index: 0, text: "hi".into() });
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.contains("event: content_block_delta"));
    assert!(text.contains("\"text\":\"hi\""));
}
```

- [ ] **Step 2: Run it; expect FAIL (`encode_stream_event` missing).**

- [ ] **Step 3: Implement `encode_stream_event` in each adapter.** Use `serde_json::json!` for the data object and `gnvipi_stream::format_event(&Event { event_type, data })`; `Start` emits the protocol preamble and `Finish` emits the terminal events (Chat `data: [DONE]`, Anthropic `message_stop`, Responses `response.completed` with usage).

- [ ] **Step 4: Add round-trip tests**: encode `TextDelta`/`JsonDelta`/`Finish`, re-parse with the same adapter's `StreamParser`, assert the original `StreamEvent` values come back (ignoring usage when absent). Run to PASS.

- [ ] **Step 5: Commit.**

```bash
git add crates/adapters/src
git commit -m "feat(rust): emit SSE frames for chat, messages and responses (#513)"
```

---

### Task 3: Relay session with pre-commit failover

**Files:**
- Create: `crates/dispatch/src/relay_stream.rs`
- Modify: `crates/dispatch/src/lib.rs`
- Test: `crates/dispatch/tests/relay_stream.rs`

**Interfaces:**
- Consumes: `StreamEvent`, per-protocol `encode_stream_event`, `gnvipi_stream::EventReader`.
- Produces:
  ```rust
  pub struct StreamTranslator<R: BufRead> { /* parser for source protocol */ }
  impl<R: BufRead> StreamTranslator<R> {
      pub fn new(source: Protocol, target: Protocol, reader: R) -> Self;
      /// Returns bytes to send to the client; `None` at upstream EOF.
      pub fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, StreamError>;
      /// True after the first chunk was produced (no more failover).
      pub fn committed(&self) -> bool;
  }
  pub enum StreamError { Parse(String), Upstream(String) }
  ```

- [ ] **Step 1: Write the failing test** in `crates/dispatch/tests/relay_stream.rs`:

```rust
#[test]
fn translates_anthropic_text_stream_to_chat_chunks() {
    let input = concat!(
        "event: message_start\ndata: {\"message\":{\"id\":\"m\",\"model\":\"x\",\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n",
        "event: content_block_start\ndata: {\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n",
        "event: message_delta\ndata: {\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
        "event: message_stop\ndata: {}\n\n"
    );
    let mut translator = StreamTranslator::new(Protocol::AnthropicMessages, Protocol::OpenAIChat, Cursor::new(input));
    let mut out = String::new();
    while let Some(chunk) = translator.next_chunk().unwrap() {
        out.push_str(&String::from_utf8(chunk).unwrap());
    }
    assert!(out.contains("\"content\":\"hi\""));
    assert!(out.contains("data: [DONE]"));
    assert!(translator.committed());
}
```

- [ ] **Step 2: Run it; expect FAIL.**
- [ ] **Step 3: Implement `StreamTranslator`** by routing each raw SSE frame through the source parser, mapping to `StreamEvent`, and passing it to the target writer. Same-source and same-target protocols may short-circuit to byte passthrough.
- [ ] **Step 4: Add a pre-commit test**: an upstream `error` frame before any data yields `Err` with `committed() == false`; after a `TextDelta` the same error yields `Err` with `committed() == true`. Run to PASS.
- [ ] **Step 5: Commit.**

```bash
git add crates/dispatch
git commit -m "feat(rust): add cross-protocol SSE relay (#513)"
```

---

### Task 4: Worker serves `/v1/messages` and `/v1/responses` with translation

**Files:**
- Modify: `crates/worker/src/lib.rs`
- Modify: `crates/worker/src/gateway_d1.rs`
- Test: unit tests in `crates/worker/src/lib.rs` for route classification; integration via `crates/dispatch/tests/relay_stream.rs`

**Interfaces:**
- Consumes: `dispatch::translate_request/translate_response`, `StreamTranslator`, `gateway_d1::resolve`.
- Produces: `fn inbound_protocol(path: &str) -> Option<Protocol>`; `async fn proxy(request, env, db, owner, protocol) -> Result<Response>`.

- [ ] **Step 1: Write the failing test**:

```rust
#[test]
fn maps_inbound_paths_to_protocols() {
    assert_eq!(inbound_protocol("/v1/chat/completions"), Some(Protocol::OpenAIChat));
    assert_eq!(inbound_protocol("/v1/messages"), Some(Protocol::AnthropicMessages));
    assert_eq!(inbound_protocol("/v1/responses"), Some(Protocol::OpenAIResponses));
    assert_eq!(inbound_protocol("/healthz"), None);
}
```

- [ ] **Step 2: Run to FAIL; implement routing.** For each inbound route: read body, decode with the inbound decoder (to validate and obtain IR), resolve via D1 (model or `previous_response_id` pinning with `dispatch::pin_prior_response`), encode the request with the upstream protocol encoder, add auth/extra headers, then either translate the completed response or stream through `StreamTranslator`.
- [ ] **Step 3: Handle TTFB failover**: classify upstream failures before the first chunk with `dispatch::may_failover`; try `dispatch::chain` candidates in order; after `translator.committed()`, forward errors as protocol-shaped SSE error events.
- [ ] **Step 4: Cancellation.** When the client stream is dropped the worker stops polling the upstream body; add a `StreamTranslator` test that EOF mid-stream yields `Ok(None)` exactly once and never emits a synthetic Finish. Run workspace tests + wasm check; expect PASS. Commit.**

```bash
git add crates/worker
git commit -m "feat(rust): serve all three inbound protocols with translation (#513)"
```

---

### Task 5: D1-backed stats (table, write path, admin endpoint)

**Files:**
- Create: `migrations-d1/0002_stats.sql`
- Modify: `crates/store/src/ops.rs` + `lib.rs`
- Modify: `crates/admin/src/stats.rs`
- Modify: `crates/worker/src/lib.rs` (record after completion)
- Test: `crates/store/tests/store_sqlite.rs`, `crates/admin/tests/api.rs`

**Interfaces:**
- Produces:
  ```rust
  // store
  pub async fn record_event(db: &dyn Database, event: &StatsEvent) -> Result<(), DbError>;
  pub async fn recent_events(db: &dyn Database, limit: i64) -> Result<Vec<StatsEvent>, DbError>;
  pub struct StatsEvent { pub ts_ms: i64, pub ts: String, pub model: String, pub input_tokens: i64,
      pub output_tokens: i64, pub ms: i64, pub ttfb_ms: i64, pub streamed: bool, pub error: Option<String> }
  ```
  Admin `stats::stats` builds `gnvipi_telemetry::Stats` from `recent_events(200)` and serves frames by slicing.

- [ ] **Step 1: Write the failing migration test**: apply `SCHEMA` + `0002_stats.sql`, insert 205 events, assert `recent_events(200)` returns 200 oldest-first by id and the ring keeps the newest 200 after trimming.
- [ ] **Step 2: Run to FAIL. Add `migrations-d1/0002_stats.sql`**:

```sql
CREATE TABLE stats_events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  ts_ms INTEGER NOT NULL,
  ts TEXT NOT NULL,
  model TEXT NOT NULL,
  input_tokens INTEGER NOT NULL DEFAULT 0,
  output_tokens INTEGER NOT NULL DEFAULT 0,
  ms INTEGER NOT NULL DEFAULT 0,
  ttfb_ms INTEGER NOT NULL DEFAULT 0,
  streamed INTEGER NOT NULL DEFAULT 0,
  error TEXT
);
CREATE INDEX stats_events_id_idx ON stats_events(id DESC);
```

and make `SqliteDb::memory()` apply every `migrations-d1/*.sql` in order (embed via `include_str!` list in `store::sql::SCHEMA`).

- [ ] **Step 3: Implement `record_event`** as one transaction: `INSERT`, then `DELETE FROM stats_events WHERE id <= (SELECT max(id) - 200 FROM stats_events)`. Test concurrent-safe trimming by inserting 250 sequentially and asserting exactly 200 remain.
- [ ] **Step 4: Wire the worker.** After a completed non-stream response parse usage (or `telemetry::estimate_tokens` on the text) and call `record_event`; for streams, accumulate the terminal usage events and the elapsed/ttfb times. In `admin::stats`, map each `StatsEvent` row into `gnvipi_telemetry::RequestEvent { time_ms: ts_ms, .. }` and feed `Stats::record`. Add a test for the admin endpoint building frames from three seeded rows (`GET /admin/api/stats?frames=0` → 200 with 3 events; `frames=1` → 429).
- [ ] **Step 5: Commit.**

```bash
git add migrations-d1 crates/store crates/admin crates/worker
git commit -m "feat(rust): persist request stats in D1 (#513)"
```

---

### Task 6: Worker prober and mailer

**Files:**
- Create: `crates/worker/src/prober.rs`
- Create: `crates/worker/src/mailer.rs`
- Modify: `crates/worker/src/admin_glue.rs`
- Test: parser/selection unit tests inline.

**Interfaces:**
- Produces: `pub struct FetchProber; impl Prober for FetchProber` (GET base URL, 8s timeout via `RequestInit::with_timeout`? — use `worker::Request::new_with_init` and `Fetch`, map 2xx→success, 401/403→auth_failure, other→error, transport→connect_failure, measure `Date::now()` ms).
  `pub struct ResendMailer { env: Env }` implementing `Mailer`: `POST https://api.resend.com/emails` with `RESEND_API_KEY`, body `{from: GNKVIPI_MAIL_FROM, to, subject, text}`; missing config returns `Err("mail transport is not configured")`.

- [ ] **Step 1: Write failing tests** for status mapping and the request body builder:

```rust
#[test]
fn classifies_status_codes() {
    assert_eq!(classify(200), "success");
    assert_eq!(classify(401), "auth_failure");
    assert_eq!(classify(500), "error");
}
```

- [ ] **Step 2: Run to FAIL; implement `classify`, `FetchProber`, `ResendMailer`; wire `AdminState { prober: &FetchProber, mailer: &ResendMailer }` in `admin_glue`, falling back to `NoProber`/`NoMailer` when secrets are absent.**
- [ ] **Step 3: Run tests + wasm check; commit.**

```bash
git add crates/worker
git commit -m "feat(rust): wire fetch prober and mail transport (#513)"
```

---

### Task 7: NVIDIA catalog rescan + Browser Rendering fallback

**Files:**
- Create: `crates/worker/src/nvidia.rs`
- Modify: `crates/worker/src/admin_glue.rs` (intercept `POST /admin/api/nvidia/models/rescan` and `GET /admin/api/playground/models`)
- Test: parser tests with HTML fixture inline.

**Interfaces:**
- Produces:
  ```rust
  pub struct CatalogEntry { pub model: String, pub slug: String, pub namespace: String, pub function_id: String }
  pub fn parse_catalog_html(html: &str) -> Vec<CatalogEntry>;
  pub async fn fetch_catalog(env: &Env) -> Result<String, String>; // direct fetch, Browser Rendering on 403/429
  pub async fn rescan(db: &D1Db, entries: &[CatalogEntry]) -> Result<RescanResult, String>;
  ``` 
  `RescanResult { added, updated, removed, scanned_at }`.

- [ ] **Step 1: Write failing parser test** with a 10-line fixture containing two model cards (model/slug/namespace/function id), assert two entries and reject entries missing `function_id`.
- [ ] **Step 2: Run to FAIL; implement parser + `rescan`** (`INSERT … ON CONFLICT DO UPDATE`, delete rows not in the new set, one transaction).
- [ ] **Step 3: Implement `fetch_catalog`**: fetch `GNVIPI_NVIDIA_CATALOG_URL` (default `https://build.nvidia.com/models`) with a browser user agent; on 403/429 or when `GNVIPI_BROWSER_RENDERING=1`, `POST https://api.cloudflare.com/client/v4/accounts/{CLOUDFLARE_ACCOUNT_ID}/browser-rendering/content` with `{"url": url}` and `Authorization: Bearer CLOUDFLARE_API_TOKEN`, read `result`.
- [ ] **Step 4: Wire the admin intercepts**, returning 503 with the transport error when neither path is configured; update the audit log with `nvidia.rescan`.
- [ ] **Step 5: Captcha challenge handling.** Add `pub fn detect_challenge(html: &str) -> bool` (markers: `hcaptcha`, `cf-challenge`, `captcha`) and `pub struct CaptchaState { pub champion: Option<String>, pub last_ok: Option<String> }` persisted in `system_state` under `captcha_champion`. When `detect_challenge` is true, record the challenge, emit audit `nvidia.captcha`, and return 503 `{"error":"captcha required"}` — Browser Rendering REST cannot solve interactive captchas, so the operator must supply a session via `GNVIPI_CAPTCHA_CHAMPION`. Test: fixture HTML with `hcaptcha` detects true; clean HTML false.
- [ ] **Step 6: Commit.**

```bash
git add crates/worker
git commit -m "feat(rust): add the NVIDIA catalog rescan (#513)"
```

---

### Task 8: Playground endpoints

**Files:**
- Modify: `crates/worker/src/admin_glue.rs` (intercept `GET /admin/api/playground/models` and `POST /admin/api/playground/chat`)
- Modify: `crates/worker/src/gateway_d1.rs` (reuse `resolve` with the session account)
- Test: `crates/admin/tests/api.rs` for the authenticated shape (models list is `{models:[…]}`), worker mapping unit test.

**Interfaces:**
- Consumes: admin session identity from `gnvipi_admin::authorize_assets`-style access (add `pub async fn session_user(state, request) -> Option<UserRecord>` to admin).
- Produces: playground chat proxies a Chat request through the same `gateway_d1::resolve` path with the session user id, returning the upstream body (SSE passthrough).

- [ ] **Step 1: Write the failing test** `playground_models_require_a_session` → 401 without a cookie and `{models:[…]}` with one.
- [ ] **Step 2: Run to FAIL; implement** `admin::session_user` (authorize + return user) and the two worker intercepts; a body carrying `model` is validated against the account's catalog before proxying.
- [ ] **Step 3: Run tests + wasm check; commit.**

```bash
git add crates/admin crates/worker
git commit -m "feat(rust): add playground model and chat endpoints (#513)"
```

---

### Task 9: Cutover, release and docs

**Files:**
- Modify: `.github/workflows/ci.yml` (D1 local migration smoke)
- Delete: `.github/workflows/release.yml` if still present; create `deploy.yml` gated on `CLOUDFLARE_API_TOKEN`
- Modify: `README.md`, `docs/README.md`, `docs/operations.md`, `docs/providers.md`, `docs/auth.md`, `docs/rust.md`
- Test: `git ls-files '*.go'` empty; docs links check.

- [ ] **Step 1: Add a CI step** applying the D1 schema locally: `cargo run -p gnvipi-store --bin apply-schema` (new tiny bin) or `sqlite3` via rusqlite test already covered; run `wrangler d1 migrations apply gnvipi --local` when `npx wrangler` is available (non-blocking, `continue-on-error: false` only if it exits 0).
- [ ] **Step 2: Write `deploy.yml`** using `cloudflare/wrangler-action@v3` with `apiToken: ${{ secrets.CLOUDFLARE_API_TOKEN }}`, `accountId: ${{ secrets.CLOUDFLARE_ACCOUNT_ID }}`, `command: deploy`, guarded by `if: ${{ secrets.CLOUDFLARE_API_TOKEN != '' }}`.
- [ ] **Step 3: Rewrite the docs** to describe only the Rust worker: env/secrets (`GNVIPI_MASTER_KEY`, `_VERSION`, `_PREVIOUS`, `GNVIPI_ADMIN_TOKEN`, `GNVIPI_ADMIN_PEPPER`, `GNVIPI_ADMIN_ORIGIN`, `GNVIPI_API_KEYS`, `GNVIPI_PROVIDERS`, `RESEND_API_KEY`, `GNVIPI_MAIL_FROM`, `CLOUDFLARE_*`, `GNVIPI_NVIDIA_CATALOG_URL`), D1 migration/deploy commands, and remove Go paths/flags/build instructions. Update `docs/rust.md` module table and check every checklist item that is now true.
- [ ] **Step 4: Verify the branch**: `git ls-files '*.go'` → empty; grep docs for `cmd/serve`, `go build`, `GO-202` and remove; `cargo test --workspace`; wasm check.
- [ ] **Step 5: Comment the final verification on #513, close #513 and #505, and note the operational deploy command.** Commit.**

```bash
git add -A
git commit -m "docs(rust): cut over release and docs to the Rust worker (#513)"
```