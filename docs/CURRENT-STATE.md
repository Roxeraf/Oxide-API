# Current state

Last updated: 2026-12-15 · Phase 0 and 1 complete, Phase 2 largely done on Linux; Postman feature parity for real-world ERP collections; CLI and MCP server.

## Works (verified)

Verified = automated test against a real local server or real files, or exercised
in the running app under Xvfb with real keyboard/mouse events and checked on
screenshots (and, for storage, by inspecting the files written).

### Requests and responses

| Area | How verified |
|---|---|
| App builds and opens a native window (Linux/X11, Vulkan) | run + screenshot |
| Send GET/POST/PUT/PATCH/DELETE/HEAD/OPTIONS and custom methods | tests + UI |
| Query parameters, headers (`name=value` / `Name: Value` lines, `#` disables) | unit tests + UI |
| Path variables (`/orders/:id`): one input per `:name` in the Params tab, values may use `{{variables}}`, percent-encoded into the path; a missing value stops the request before any network activity; saved in the request file, imported from and exported to Postman (`url.variable`), filled in by copy as cURL | unit tests + UI (send, save, restart, clipboard) |
| JSON / XML / Text / Form URL-encoded body | tests + UI (JSON) |
| Bearer, Basic, API key (header or query) auth | unit tests + engine test + UI (Bearer) |
| Status, reason, time, size; response headers; timing tab | UI |
| Pretty JSON (token-preserving) with syntax highlighting, raw view | unit tests + UI |
| Pretty XML (tags, attributes, text and entities copied verbatim; DTDs never interpreted), highlighted | unit tests + UI |
| Search in responses up to 2 MB / 40k lines (Ctrl+F in the body: match count, next/previous, highlights) | UI |
| Search in large responses (virtualized viewer): find bar, case toggle, Enter / Shift+Enter, match highlight, jumps to the line; first 100 000 matches kept | unit test + UI (96 MB JSON, 25 M lines) |
| JSON tree view up to 16 MB (Pretty / Raw / Tree): built on a background thread, virtualized rows, expand/collapse, empty `{}`/`[]` shown inline; context menu copies the value or the JSONPath (`$.items[0].sku`), expand/collapse all for subtrees up to 20 000 values | unit tests + UI (clipboard read back; 15.8 MB / 1.65 M values; Tree disabled at 17.9 MB) |
| 96 MB JSON response displayed, UI responsive | UI + measurement |
| Cancel (Esc or button), prompt abort | test + UI |
| Total timeout with phase attribution; redirects (307 keeps body, 303 → GET, loop limit, credentials dropped cross-origin); body size limit | tests |
| Failure diagnosis: DNS failure, connection refused, TLS unknown issuer, https→plain port, plain→TLS port, unresolved variables, proxy refusal | tests + UI |
| TLS verification on by default; explicit off with warning | tests + UI |
| Light/dark theme, side-by-side/stacked layout, both remembered across restarts | UI + `settings.toml` |

### Workspace, collections, environments, history

| Area | How verified |
|---|---|
| Request tabs: new (Ctrl+T), close (Ctrl+W, asks when unsaved), dirty marker, reopen focuses the existing tab | UI |
| Quit (Ctrl+Q) asks when tabs have unsaved changes | UI |
| Command palette (Ctrl+K, or the search field in the toolbar): one search over open tabs, saved requests (name, URL, method, collection/folder), recent history, environments and commands; grouped, ranked (substring and word-initial matches, every word must match), match highlighting, shortcut hints from the keymap; `>` or Ctrl+Shift+P for commands only, Ctrl+E for environments only; Enter opens (or focuses the already open tab), Esc clears then closes | UI + unit tests |
| Shortcuts: Ctrl+Shift+S save as, Ctrl+O import, Ctrl+Alt+C copy as cURL | UI |
| Save (Ctrl+S): updates the saved request, or asks for name and collection (existing or new) | UI + files |
| Collections as TOML files (one file per request, folders, deterministic order) | tests (round trip, rename, move, delete cleanup) + files |
| Sidebar tree with filter, collapse, context menu: open, copy as cURL, rename, duplicate, move, delete, new request/folder, collection variables, reveal in file manager | UI + files (rename, duplicate, delete, variables); tests (move) |
| Environments: selector, editor (add/rename/delete environments and variables, secret flag, enable flag) | UI + files |
| Collection variables, layered under the active environment | unit test + UI (`{{base_url}}` from env, `{{page_size}}` from collection) |
| Secrets (auth values, sensitive headers/query params, secret variables) only in the OS credential store, never in files, history or logs | tests + UI with gnome-keyring; files and SQLite checked with grep/sqlite3 |
| URLs shown in history and redirect chains are redacted when they carry a secret: the query, and also the path when the secret is in the host or path | unit tests |
| Without a credential store: secrets are not saved and the user is told | test + UI |
| History in SQLite: every send with status/error, time, size, environment; secrets stripped; large bodies dropped; 1000 entries / 30 days; filter; open entry in a tab; delete; clear | tests + UI |
| Postman Collection v2.0/v2.1 import with a report of everything not imported (scripts are never imported or run) | tests + UI |
| Postman environment import (secret type → credential store) | tests + UI |
| cURL import (paste) and copy as cURL | tests + UI |
| Export collection (context menu) and environment (environment editor) in Postman format; credentials left empty and listed in an export report; asks before replacing a file | tests (incl. export → import round trip) + UI (exported, re-imported, files identical except ids) |
| Postman request settings `strictSSL`, `followRedirects`, `maxRedirects` imported and exported; disabled query parameters kept as disabled | tests |
| Three real Postman exports (156 / 104 / 83 requests, 571 saved responses, 4–10 MB each) import completely; export → re-import is identical apart from credentials; import 6–20 ms; loading all of them at startup ~66 ms | `postman_report` and `load_bench` examples + UI |
| Drag & drop import: drop one or more Postman files (or a folder of them) anywhere on the window; overlay while dragging; one report for all files, files that are not Postman exports are listed | UI (real XDND drops under Xvfb: import, rejected file, drag leaving without a drop) |
| Collection and folder auth, "Inherit" on folders and requests (Postman's default); the request's Auth tab says where its auth comes from | unit tests + storage tests + UI |
| Collection / folder settings dialog (right-click → Settings): auth and Markdown documentation | UI (collection) |
| OAuth 2.0, password and client-credentials grants: token fetched on the first send, cached in memory per settings, refreshed with the refresh token or fetched again when expired, one retry after a 401; client auth as Basic header or in the body; token in the header (custom prefix) or query; extra token parameters (`audience`, `resource`, …) kept; "Get new token" / "Clear token" with remaining lifetime; token errors explained (`invalid_grant`, …) | engine tests against a local token server + UI (token fetched, inherited by a request, 200 from a protected endpoint) |
| OAuth 2.0 credentials (client secret, password) only in the credential store, never in files or exports | unit + storage tests |
| Documentation (Markdown) on collections, folders and requests: imported, exported, Docs tab with preview and editor | tests + UI (preview) |
| Saved example responses: imported (credentials in them removed and reported), listed in the Examples tab, shown in the response panel without sending, "Save as example" from a live response, exported; stored next to the request (`*.examples.toml`) | tests + UI |
| File body (binary) and multipart file fields: read when sent (512 MB limit), file name and content type set, missing files explained before anything is sent; Postman's Windows paths (`/C:/…`) handled | engine tests; UI not exercised |
| Credential-like variables (`password`, `token`, …) with a value are marked secret on import; sensitive form fields (`password=` in urlencoded bodies) go to the credential store | tests + files checked |
| Export of a folder as a collection (inherited auth carried over), option to leave out saved examples, "Export all…" (every collection and environment into a folder, never replacing files) | tests + UI (folder export checked: 26 requests, OAuth 2.0 kept, password empty) |

### Command line and MCP server (`oxide`)

| Feature | Verified by |
|---|---|
| CLI: collections, requests, show, envs, run (with overrides), send, curl, history, import, export | run against the local test server with GNOME Keyring: OAuth 2.0 password grant with the password from the keyring, Authorization shown as ‹redacted›, `--fail` exit 22, production POST refused |
| MCP over stdio: tools list, send_request, get_request, list_environments, errors | integration tests + official MCP Inspector 2.19 (CLI mode) |
| MCP over Streamable HTTP: Bearer and path token, wrong token 401, notifications 202, foreign origin 403, GET 405 | integration tests + MCP Inspector |
| Secrets never returned to agents (request, environments, echoed response, errors); credentials only to known hosts; production writes refused; no file attachments | integration tests (synthetic secrets searched in every output) |
| save_request with `--allow-edits` | integration test |

Not verified with ChatGPT or Claude Desktop themselves (no account in the test environment);
the protocol was checked with the MCP Inspector.

Test suite: 117 tests (`cargo test --workspace`), clippy clean.

## Implemented but not fully tested

- Copy response / copy as cURL (clipboard content not read back; the JSON tree copy actions were)
- Save response and "Browse…" in the import/export dialogs (native file dialogs not exercised headlessly)
- "Reveal in file manager"
- Closing the window with the title-bar button asks like Ctrl+Q (no window manager in the headless session)
- Classification of expired / not-yet-valid / hostname-mismatch / revoked
  certificates and resets: code paths exist, no test server for them yet
- XML highlighting uses the HTML grammar (no XML grammar is bundled)
- File bodies and multipart file fields in the UI (choosing a file, sending it); covered by engine tests only
- Folder settings dialog and editing documentation (the collection dialog and the preview were exercised)
- "Export all…" (uses the native folder picker)
- Drag & drop on Wayland, macOS and Windows (GPUI supports it; only X11 was exercised)

## Missing (rest of Phase 2 and later)

Global search across collections, settings screen, opening a collection
directory from a Git checkout. OAuth 2.0 authorization-code and implicit grants
(browser login), pre-request and test scripts (never run, by design; see PRODUCT.md).

## Known limitations

- **Platforms:** only Linux (Ubuntu 24.04, Xvfb + lavapipe) was built and run.
  `cargo check --target x86_64-pc-windows-gnu` passes (with mingw); MSVC and macOS
  checks stop at the C build of `aws-lc-sys` (no cross toolchain here).
  macOS and Windows are **not verified** at runtime.
- **Size/memory targets not met yet:** 54 MB binary (target 30 MB); idle RSS
  ~195 MB under software rendering (target 60 MB). See PERFORMANCE.md.
- Large responses: the pretty view holds a full formatted copy (~2.4× the JSON size);
  bodies above 2 MB / 40k lines use a read-only viewer without syntax highlighting.
- TCP connect and TLS handshake are measured together ("connection setup").
- Response size is the decoded size, not bytes on the wire.
- HTTP/1 header name case is not preserved (lowercased by the HTTP stack).
- With a proxy (`HTTPS_PROXY` etc.), the measured DNS time is for the proxy host;
  on proxy failures the target's DNS is shown as "done by the proxy (not observed)".
- Responses are not kept: reopening a history entry restores the request, not the response.
- Secrets live in the credential store of the machine; a collection copied to
  another machine opens without them (the request file lists which ones are missing).

## Technical decisions

- UI: GPUI via `gpui-kit` 1.0 (ADR-001 in ARCHITECTURE.md); requires Rust 1.98+ (pinned 1.100).
- HTTP: reqwest 0.13 + rustls (aws-lc-rs) + `rustls-platform-verifier` (OS trust store).
- Storage: TOML files (`toml` 1.x), SQLite (`rusqlite`, bundled) for history, `keyring` 4 for secrets.
- Five crates: core, http, storage, app, cli. The MCP server is written directly on
  JSON-RPC (stdio, axum for Streamable HTTP), without an SDK.

## Run

```bash
cargo run --release -p oxide-app
```

Linux build dependencies: `libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libvulkan-dev`,
plus a Vulkan driver; secrets need a Secret Service (GNOME Keyring, KWallet).
Data directory override: `OXIDE_DATA_DIR=/path`.
Local test server: `cargo run --release -p oxide-http --example test_server` (port 8787).

## Next concrete step

Verify on macOS (Apple Silicon) and Windows. Then: try the MCP server with Claude
Desktop and ChatGPT, let the app reload collections changed on disk (after
`save_request`), OAuth 2.0 authorization code with PKCE, global search, collection
runner with assertions.
