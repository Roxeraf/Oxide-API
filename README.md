# Oxide API

A fast, local-first, native API client written in Rust. No account, no cloud,
no telemetry. Oxide API focuses on the core job (send requests, understand
responses, understand *why* a request failed) and aims to do it exceptionally well.

> Status: early development (Phase 2, a usable client on Linux). See
> [docs/CURRENT-STATE.md](docs/CURRENT-STATE.md) for exactly what works and what
> does not.

![Workspace with collections, environment variables and a JSON response](docs/screenshots/workspace-light.png)

## What works today

- Native desktop window (GPUI), light and dark theme, side-by-side or stacked layout
- GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS and custom methods
- [Query and path parameters, headers, and request attachments](docs/REQUESTS.md), timeout, redirects, TLS verification toggle
- Auth: Bearer, Basic, API key and OAuth 2.0 (password and client credentials, token cached and refreshed),
  set on the collection or a folder and inherited by requests, like in Postman
- Real HTTP via reqwest + rustls with the OS trust store
- Response status, time, size, headers, measured phase timings, redirect chain
- Pretty JSON and XML with syntax highlighting, JSON tree view (copy value or JSONPath), search in the body;
  100 MB responses without blocking the UI
- Cancel running requests (Esc); copy and save responses
- Failure diagnosis: which phase failed (DNS, TCP, TLS, …), why, and what to check
- Request tabs; collections and folders saved as plain TOML files (one file per request, Git-friendly)
- Environments and collection variables (`{{base_url}}`); secrets only in the OS credential store, never in files
- Workspace search (Ctrl+K), pinned saved tabs, session restoration, collection inspector and parallel request panes
- History (SQLite) with retention limits and session-local response comparisons
- OpenAPI 3 JSON/YAML import with response shape checks, OAuth 2.0 browser login with PKCE, and [request workflows](docs/WORKFLOWS.md) in the app and CLI
- Import Postman collections (v2.0/v2.1) and environments by drag & drop or dialog, with a report of what was not
  imported (scripts are never imported or run); documentation and saved example responses come along
- Export collections, folders or everything to Postman format without credentials; cURL import and copy as cURL
- Command line (`oxide run "Shop" "List orders"`) and an MCP server, so Claude, ChatGPT and other
  AI agents can use your collections without ever seeing the credentials ([docs/MCP.md](docs/MCP.md))

## Run

Requirements: Rust 1.100+ (pinned in `rust-toolchain.toml`).
Linux additionally needs `libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libvulkan-dev`
and a Vulkan driver.

```bash
cargo run --release -p oxide-app
```

A local server for trying things out (JSON, slow, large, redirect and status endpoints, and an
OAuth 2.0 token endpoint: `POST /oauth/token` with `demo` / `demo-pass`, protected `GET /protected`):

```bash
cargo run --release -p oxide-http --example test_server
```

Then send `localhost:8787/json`, `localhost:8787/slow/3000` or `localhost:8787/json-large/900000`.

Keyboard (`⌘` on macOS): `Ctrl+Enter` send · `Esc` cancel · `Ctrl+L` focus URL ·
`Ctrl+S` save · `Ctrl+T` new tab · `Ctrl+W` close tab · `Ctrl+Q` quit.

Data lives in the OS data directory (`~/.local/share/oxide-api`,
`~/Library/Application Support/Oxide API`, `%APPDATA%\Oxide API`); override with
`OXIDE_DATA_DIR`. Collections are under `collections/` and can be committed to Git.
On Linux, secrets need a Secret Service (GNOME Keyring or KWallet).

## Command line and AI agents

```bash
cargo install --path crates/oxide-cli
oxide collections
oxide run "Shop" "List orders" -e Dev -i
```

Claude Code: `claude mcp add oxide -- oxide mcp`. Claude Desktop, ChatGPT and the
security model are described in [docs/MCP.md](docs/MCP.md).

## Test and benchmark

```bash
cargo test --workspace
```

```bash
cargo run --release -p oxide-core --example bench_format
```

```bash
cargo run --release -p oxide-http --example bench_requests
```

```bash
scripts/bench-startup.sh 10
```

## Repository layout

```
crates/oxide-core     request/collection model, {{variable}} resolution, formatting, cURL/Postman import (no I/O)
crates/oxide-http     HTTP engine: cancellation, timeouts, redirects, phase timing, error classification
crates/oxide-storage  TOML collection/environment files, OS credential store, SQLite history, settings
crates/oxide-app      desktop UI (GPUI via gpui-kit)
crates/oxide-cli      `oxide` command line and MCP server (stdio, Streamable HTTP)
docs/               product, architecture, roadmap, performance, current state
```

## Documentation

- [Product](docs/PRODUCT.md) · [Architecture](docs/ARCHITECTURE.md) · [Roadmap](docs/ROADMAP.md)
- [Performance](docs/PERFORMANCE.md) · [Current state](docs/CURRENT-STATE.md)
- [CLI and MCP server](docs/MCP.md)

## License

Apache-2.0
