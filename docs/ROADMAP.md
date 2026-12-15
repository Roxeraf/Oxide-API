# Roadmap

## Phase 0 – Foundation ✅
Repository, stack review, GPUI spike and decision (ADR-001), workspace, build, tests, first window.

## Phase 1 – Working vertical slice ✅ (see CURRENT-STATE for verification status)
URL + method → send → response with formatted JSON, status, time, size; cancel; understandable errors.

## Phase 2 – Usable API client (next)
1. Request tabs (multiple open requests)
2. Query parameter table synced with the URL
3. Environments (Development/Testing/Staging/Production), `{{variable}}` editor, secret variables in the OS credential store (`keyring`)
4. `oxide-storage`: collections as TOML files (one file per request, deterministic key order, no secrets), folders, duplicate/move/delete
5. History in SQLite with retention and size limits; sensitive values redacted
6. Import: Postman Collection v2.1 and environments (with an explicit report of unsupported features; scripts never executed), cURL import/export, native export
7. Response search, JSON tree view, XML formatting (quick-xml), multipart file parts
8. Left sidebar (collections, history, environments, search), global search, settings

## Phase 3 – Professional diagnostics
Separate TCP connect and TLS handshake timing, certificate inspection (chain, SANs,
expiry), DNS/port probes (clearly labelled as probes), proxy diagnostics, custom CAs,
client certificates / mTLS, response diff, JSONPath/JMESPath, lazy formatting for
very large responses (no full pretty copy in memory).

## Phase 4 – Automation
CLI (`clap`) on `oxide-core`/`oxide-http`, collection runner, assertions, CI output,
MCP server with secret isolation and confirmation for writes against production environments.
