# Oxide API

A fast, local-first, native API client written in Rust. No account, no cloud,
no telemetry. Oxide API focuses on the core job (send requests, understand
responses, understand *why* a request failed) and aims to do it exceptionally well.

> Status: early development (Phase 1, a working vertical slice). See
> [docs/CURRENT-STATE.md](docs/CURRENT-STATE.md) for exactly what works and what
> does not.

![GET request with formatted JSON](docs/screenshots/get-json-light.png)

## What works today

- Native desktop window (GPUI), light and dark theme, side-by-side or stacked layout
- GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS and custom methods
- Headers, JSON/XML/Text/Form body, Bearer/Basic/API key auth, timeout, redirects, TLS verification toggle
- Real HTTP via reqwest + rustls with the OS trust store
- Response status, time, size, headers, measured phase timings, redirect chain
- Pretty JSON with syntax highlighting; 100 MB responses without blocking the UI
- Cancel running requests (Esc); copy and save responses
- Failure diagnosis: which phase failed (DNS, TCP, TLS, …), why, and what to check

## Run

Requirements: Rust 1.100+ (pinned in `rust-toolchain.toml`).
Linux additionally needs `libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libvulkan-dev`
and a Vulkan driver.

```bash
cargo run --release -p oxide-app
```

A local server for trying things out (JSON, slow, large, redirect and status endpoints):

```bash
cargo run --release -p oxide-http --example test_server
```

Then send `localhost:8787/json`, `localhost:8787/slow/3000` or `localhost:8787/json-large/900000`.

Keyboard: `Ctrl+Enter` / `⌘↩` send · `Esc` cancel · `Ctrl+L` / `⌘L` focus URL.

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
crates/oxide-core   request model, {{variable}} resolution, formatting, line index (no I/O)
crates/oxide-http   HTTP engine: cancellation, timeouts, redirects, phase timing, error classification
crates/oxide-app    desktop UI (GPUI via gpui-kit)
docs/               product, architecture, roadmap, performance, current state
```

## Documentation

- [Product](docs/PRODUCT.md) · [Architecture](docs/ARCHITECTURE.md) · [Roadmap](docs/ROADMAP.md)
- [Performance](docs/PERFORMANCE.md) · [Current state](docs/CURRENT-STATE.md)

## License

Apache-2.0
