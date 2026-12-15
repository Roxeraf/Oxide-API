# Roadmap

## Phase 0 – Foundation ✅
Repository, stack review, GPUI spike and decision (ADR-001), workspace, build, tests, first window.

## Phase 1 – Working vertical slice ✅ (see CURRENT-STATE for verification status)
URL + method → send → response with formatted JSON, status, time, size; cancel; understandable errors.

## Phase 2 – Usable API client (in progress)
Done (see CURRENT-STATE for how each was verified):
- ✅ Request tabs, save/dirty state, keyboard shortcuts, quit prompt for unsaved tabs
- ✅ Query parameter editor (lines, `#` disables)
- ✅ Environments with editor and selector; collection variables layered under them; secrets in the OS credential store
- ✅ `oxide-storage`: collections as TOML files (one file per request, deterministic, no secrets), folders, rename/duplicate/move/delete
- ✅ History in SQLite with retention and size limits; secrets stripped
- ✅ Import: Postman Collection v2.0/v2.1 and environments with an import report (scripts never imported or run); cURL import; copy as cURL
- ✅ Sidebar (collections tree, history, filter, context menus); settings remembered (environment, layout, theme)
- ✅ Export collections and environments in Postman format (credentials left empty and reported); the native format is the collection folder itself
- ✅ Response search (editor and large-response viewer), JSON tree view, XML formatting (quick-xml)
- ✅ Path variables (`:id`)
- ✅ Postman parity for real collections: collection/folder auth with inheritance, OAuth 2.0 (password, client credentials),
  documentation, saved example responses, file and multipart file bodies, drag & drop import, folder export, "Export all"

Open:
1. OAuth 2.0 authorization code (PKCE, browser login)
2. Global search across collections and history; open a collection directory from a Git checkout
3. Verify on macOS (Apple Silicon) and Windows

## Phase 3 – Professional diagnostics
Separate TCP connect and TLS handshake timing, certificate inspection (chain, SANs,
expiry), DNS/port probes (clearly labelled as probes), proxy diagnostics, custom CAs,
client certificates / mTLS, response diff, JSONPath/JMESPath, lazy formatting for
very large responses (no full pretty copy in memory).

## Phase 4 – Automation (in progress)
- ✅ CLI `oxide` (`clap`) on `oxide-core`/`oxide-http`/`oxide-storage`
- ✅ MCP server with secret isolation, host pinning for credentials and refusal of writes against
  production (stdio for Claude Desktop / Claude Code; Streamable HTTP for ChatGPT and other remote connectors)

Open: collection runner, assertions, CI output (JUnit), interactive confirmation (MCP elicitation)
instead of refusal, the app reloading collections changed on disk.
