# Architecture

## Crates

```
oxide-core ──► oxide-http ────┐
     │                        ├──► oxide-app (desktop)
     └──────► oxide-storage ──┘
future CLI / MCP server reuse core, http and storage
```

| Crate | Responsibility | Depends on UI? |
|---|---|---|
| `oxide-core` | Request model (`RequestSpec`), `{{variable}}` substitution with secret tracking, request resolution/validation, response formatting (JSON and XML pretty printers, content detection), sparse line index with search, compact JSON tree index (`json_tree`: one 36-byte node per value, offsets into the response text, JSONPath for a node), collection/environment model, variable layering, secret slots, cURL import/export, Postman v2.0/v2.1 import and export with a report of what was not converted | no, and no I/O |
| `oxide-http` | `HttpEngine`: executes resolved requests on tokio with cancellation, total timeout, manual redirect handling, body size limit, phase measurement and failure classification | no |
| `oxide-storage` | TOML collection and environment files, OS credential store (`keyring`), SQLite history, `settings.toml` | no |
| `oxide-app` | GPUI desktop app: workspace with request tabs, sidebar (collections tree, history), dialogs (save, move, environments, import, export), request editor, response viewer, virtualized large-text viewer with search, virtualized JSON tree | yes |

No crate exists for hypothetical needs.

## Storage

Data directory: `OXIDE_DATA_DIR`, else the OS data dir (`~/.local/share/oxide-api`,
`~/Library/Application Support/Oxide API`, `%APPDATA%\Oxide API`).

```
collections/<slug>/collection.toml        format, id, name, order, collection variables
collections/<slug>/<folder>/folder.toml   name, order
collections/<slug>/<name>.request.toml    one request per file
environments/<slug>.env.toml
history.sqlite3
settings.toml                             active environment, layout
```

- **Git-friendly:** one file per request, fixed key order, default values omitted,
  files are only rewritten when their content changes (temp file + rename).
- **No credentials in files.** Literal secrets (auth password/token/API-key value,
  sensitive headers and query parameters, secret variables) are moved to the OS
  credential store under service `dev.oxide.api` with keys
  `request/<id>/<slot>`, `env/<id>/<var>`, `collection/<id>/<var>`. The file only
  lists the slot names (`secrets = ["auth.token"]`) and a comment line. Values that
  are pure `{{variable}}` references stay in the file. If no credential store is
  available (e.g. Linux without Secret Service), secrets are *not* saved and the
  user is told; they are never written to disk as a fallback.
- **Safe with foreign files:** files are read with a size limit, unknown future
  `format` versions are refused, duplicate ids are replaced, unreadable files are
  reported and left untouched. Cleanup only deletes files this process has read or written.
- **Variables:** collection variables are layered under the active environment
  (environment wins). Substitution stays single-pass.
- **History:** every send is recorded with environment, status/error, time and size.
  Before storing, secrets are stripped with the same slot logic (`take_secrets`), and
  bodies above 256 KiB are dropped (`redacted` column says what was removed).
  Retention: 1000 entries, 30 days; pruning runs on every insert.
- **Exports** (Postman collection v2.1, Postman environment) strip literal secrets
  with the same slot logic and list every value left empty; `{{variable}}`
  references are kept. Existing files are only replaced after a second confirmation.
- **Imports:** Postman scripts are never imported or executed; every dropped or
  converted feature produces an `ImportNote` shown in an import report. Import
  files are limited to 64 MB.

## Request lifecycle

1. The UI collects a `RequestSpec` (strings may contain `{{variables}}`).
2. `oxide_core::resolve` substitutes variables (single pass, never recursive),
   validates the URL (http/https only, host required) and headers (token names,
   no CR/LF/NUL in values), applies auth and the body's default content type,
   and marks sensitive headers and URLs. Failure here is reported as
   *URL validation* and no network activity happens.
3. `HttpEngine::execute` runs on the dedicated tokio runtime (2 worker threads):
   - one reqwest client per TLS-verification mode, created lazily, keep-alive pool
   - redirects are followed by the engine, not by reqwest, so the chain is
     recorded, 303 (and 301/302 for POST) switch to GET without body, and
     credentials are dropped when the origin changes
   - a total deadline covers all hops and the body; `CancellationToken` aborts
     at any point (dropping the future closes the connection)
   - the body is streamed into memory up to `max_body_bytes` (default 256 MB),
     beyond that it is truncated and flagged
4. Back on a blocking thread, `PreparedBody` detects the content kind, validates
   and pretty-prints JSON, and builds line indexes for large text.
5. The UI thread only applies the finished result: it sets editor text (bodies up to
   2 MB / 40k lines) or hands the prepared index to the virtualized viewer.
   Measured apply + next frame: 4–26 ms (see PERFORMANCE.md).

## Phase measurement (no invented numbers)

reqwest does not expose phase timings. The engine observes them from inside:

- a DNS resolver wrapper (system resolver via `tokio::net::lookup_host`) times lookups
  and returns a typed `DnsError`
- a tower layer around reqwest's connector times connection setup (DNS + TCP + TLS combined)

Both write into a per-request recorder installed as a tokio task-local. If
neither hook ran, the connection was reused. TCP connect and TLS handshake are
not separated yet; the UI says "includes DNS and TLS handshake" rather than
pretending otherwise. Separate probes (certificate inspection, port checks)
are Phase 3 and will be labelled as probes, distinct from measured phases.

## Failure classification

`oxide_http::error::classify` walks the typed error chain (descending into
`io::Error` payloads, which `source()` skips) and matches, in order:
our `DnsError` → `rustls::Error` (expired, not yet valid, hostname mismatch with
presented names, unknown issuer, revoked, not-TLS server, alerts) → proxy tunnel
failures → `io::ErrorKind` (refused, unreachable, reset, timeout) → `hyper::Error`
(closed/incomplete, parse) → body/decode errors. Message text is only used for
proxy tunnel errors, which have no typed representation. Each result carries
phase, title, explanation, hints and the raw chain.

## UI framework decision (ADR-001)

**Decision:** GPUI via `gpui-kit` 1.0 (bundles `gpui` 0.3, `gpui-component` 1.0, assets). Apache-2.0.

**Spike (time-boxed, ~30 min):** a window with single-line input, multi-line
code editor, resizable split, button and a tokio→GPUI async bridge, run under
Xvfb (Vulkan/lavapipe) and driven with real keyboard and mouse events.
Everything worked; typed text, clicks and async results rendered correctly.

| Criterion | GPUI + gpui-component | Iced 0.14 |
|---|---|---|
| Text input / multi-line editor | `Input`, `Editor` with tree-sitter highlighting, search, folding (~50k line design limit) | `text_input`, `text_editor` (basic highlighting via syntect) |
| Virtualized lists / tables | `uniform_list`, `DataTable`, `Tree` | manual |
| Split panels, tabs, select, dock | built in | `pane_grid`; rest manual |
| Async integration | executors + `cx.spawn`; tokio via channels | `Task`/subscriptions |
| Accessibility | AccessKit integration | AccessKit in progress |
| Maturity / risk | Pre-1.0 core API (0.3), fast-moving; used in production by Zed | More stable releases, smaller component set |

**Consequences:** fast-moving API (pin versions, upgrade deliberately); Rust
1.98+ required; Linux needs Vulkan. Windows and macOS were not built or run in
this environment (see CURRENT-STATE). Fallback if GPUI blocks us: Iced; Tauri only as last resort.

**Text editor limit:** the editor component is designed for ~50k lines.
Larger response bodies go to `LargeTextView`, a read-only `uniform_list` over a
sparse line index (every 32nd line start; 10 M lines ≈ 1.3 MB of index).

## Security notes

- TLS verification is on by default; turning it off is per request, behind a
  checkbox with a visible warning, and marks the Settings tab with ⚠.
- Logs (`OXIDE_LOG`, default `warn`) never contain headers, bodies or URLs with secrets.
- Credentials are persisted only in the OS credential store (see Storage);
  collection files, environment files, history and logs never contain them.
- Secret-bearing headers (`Authorization`, `Cookie`, API keys, values that used
  secret variables) and URLs are marked `sensitive` in `ResolvedRequest`.
- When a request fails at a proxy, the diagnosis does not claim anything about
  DNS for the target host (the proxy resolves it).
- Header injection via variables is rejected (CR/LF/NUL).
- Variables are substituted in a single pass, so values cannot trigger further lookups.
- Response size is bounded (`max_body_bytes`), requests are always cancellable and time-bounded.

## UI notes

- `Workspace` owns tabs, the loaded library (`FileStore`, `History`, collections,
  environments) and settings; storage I/O runs on background threads, the UI only
  applies results.
- `RequestTab` = request editor + response panel + in-flight state; it emits
  `TabEvent`s (submit, changed, finished) and knows its origin (collection/request id).
- Sidebar rows are a flat list built from the tree (`uniform_list`), so large
  collections and history stay cheap to render. The JSON tree view works the same
  way: only expanded nodes become rows, and each value is read from the response
  text on demand.
- gpui-component gotcha: a multi-line editor inside a dialog does not repaint the
  dialog on its own; the form view observes the editor and calls `cx.notify()`.

## Conventions

- No global state beyond the `Services` struct handed to views.
- Heavy work never on the UI thread.
- Tests hit real local servers (axum, rustls); no mocked responses.
