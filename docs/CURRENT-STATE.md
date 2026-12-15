# Current state

Last updated: 2026-12-15 · Phase 0 and Phase 1 complete on Linux.

## Works (verified)

Verified = automated test against a real local server, or exercised in the
running app under Xvfb with real keyboard/mouse events and checked on screenshots.

| Area | How verified |
|---|---|
| App builds and opens a native window (Linux/X11, Vulkan) | run + screenshot |
| Send GET/POST/PUT/PATCH/DELETE/HEAD/OPTIONS and custom methods | tests (`custom_method_and_head`, …) + UI |
| Headers editor (`Name: Value` lines, `#` disables a line) | unit tests + UI |
| JSON / XML / Text / Form URL-encoded body | tests + UI (JSON) |
| Bearer, Basic, API key (header or query) auth | unit tests + engine test + UI (Bearer) |
| Status, reason, time, size; response headers; timing tab | UI |
| Pretty JSON (token-preserving) with syntax highlighting, raw view | unit tests + UI |
| 96 MB JSON response displayed, UI responsive | UI + measurement |
| Cancel (Esc or button), prompt abort | test `cancellation_is_prompt` + UI |
| Total timeout with phase attribution | test |
| Redirects followed and recorded (307 keeps body, 303 → GET, loop limit, off switch, credentials dropped cross-origin) | tests |
| Body size limit with truncation flag | test |
| Failure diagnosis: DNS failure, connection refused, TLS unknown issuer, https→plain port, plain→TLS port, unresolved variables | tests + UI (refused, not-TLS) |
| TLS verification on by default; explicit off with warning | tests + UI |
| Measured DNS and connection-setup times; connection reuse detected | tests |
| Light/dark theme toggle, side-by-side/stacked layout | UI |

Test suite: 45 tests (`cargo test --workspace`), clippy clean.

## Implemented but not fully tested

- Copy response (clipboard write was not checked in the headless session)
- Save response (file dialog not exercised headlessly)
- Classification of expired / not-yet-valid / hostname-mismatch / revoked
  certificates, proxy errors, resets: code paths exist, no test server for them yet
- XML body sent with `application/xml`; XML responses are highlighted with the HTML grammar and not reformatted
- Multipart body exists in the core model/engine but has no UI
- `{{variables}}` resolve in the core (tested), but the UI has no environments yet, so any `{{x}}` is reported as unresolved

## Missing (Phase 2+)

Environments and secret storage, collections, history, request tabs, query
parameter table, sidebar, Postman/cURL import/export, response search UI for
large bodies, JSON tree view, XML formatting, settings screen, OAuth 2.0.

## Known limitations

- **Platforms:** only Linux (Ubuntu 24.04, Xvfb + lavapipe) was built and run.
  macOS (Apple Silicon) and Windows are **not verified**; GPUI supports them, but nothing here was compiled for them.
- **Size/memory targets not met yet:** 49 MB binary (target 30 MB); idle RSS
  168 MB under software rendering (target 60 MB). See PERFORMANCE.md.
- Large responses: the pretty view holds a full formatted copy (~2.4× the JSON size);
  bodies above 2 MB / 40k lines use a read-only viewer without highlighting or search; lines longer than 2000 chars are cut in that viewer.
- TCP connect and TLS handshake are measured together ("connection setup").
- Response size is the decoded size (after gzip/br/zstd), not bytes on the wire.
- HTTP/1 header name case is not preserved (lowercased by the HTTP stack).
- The system proxy (`HTTPS_PROXY` etc.) is honored; when a proxy is used, the
  measured DNS time is for the proxy host.
- Nothing is persisted: closing the app discards the request.

## Technical decisions

- UI: GPUI via `gpui-kit` 1.0 (ADR-001 in ARCHITECTURE.md); requires Rust 1.98+ (pinned 1.100).
- HTTP: reqwest 0.13 + rustls (aws-lc-rs) + `rustls-platform-verifier` (OS trust store).
- Redirects handled by the engine (chain visibility, credential safety).
- Phase timings via DNS-resolver wrapper + connector tower layer + task-local recorder.
- JSON pretty printing on raw bytes (exact tokens, O(n), two-pass exact allocation).
- Tokio runtime with 2 workers for networking; heavy processing via `spawn_blocking`.
- Three crates only: core, http, app.

## Run

```bash
cargo run --release -p oxide-app
```

Linux build dependencies: `libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libvulkan-dev`, plus a Vulkan driver.
Local test server: `cargo run --release -p oxide-http --example test_server` (port 8787).

## Next concrete step

Build and run on macOS (Apple Silicon) and Windows to verify the platforms,
then start Phase 2 with environments + secret variables (OS keychain via
`keyring`), because they unlock `{{variables}}` already supported by the core.
