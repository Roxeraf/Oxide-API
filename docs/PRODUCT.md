# Product

Oxide API is a native, local-first alternative to Postman for developers,
consultants, integration engineers and testers. It is deliberately not a
Postman clone: it does fewer things and does them very well.

## Principles

1. **Performance first.** Start fast, stay responsive with 100 MB responses, add no measurable overhead to requests.
2. **Local and offline first.** No account, no cloud, no telemetry, no background services. The only network traffic is the requests the user sends.
3. **Privacy by design.** Secrets are never logged, never stored in shareable files, and never sent anywhere except the target API.
4. **Simplicity over features.** One window, no nested menus, few concepts.
5. **Professional tool aesthetics.** Compact, calm, precise, keyboard-friendly; no dashboard look.
6. **Explain failures.** When a request fails, say where (DNS, TCP, TLS, HTTP) and why, deterministically and without AI.
7. **AI-ready, not AI-dependent.** The core engine is UI-independent so a CLI and an MCP server can drive it later, with controlled access to secrets and to destructive requests.
8. **Cross-platform.** macOS (Apple Silicon), Windows, Linux.

## Differentiator: API diagnostics

A failed request shows the pipeline (URL validation → DNS → TCP → TLS →
response → body), marks the failing phase, explains the cause in plain
language and lists concrete checks. Measured values are shown only when they
were actually measured; phases that did not happen are labelled as such.

## Non-goals (for now)

Team workspaces, cloud sync, mock servers, API design/documentation tooling,
pre-request scripting runtimes, monitoring.

## UI layout

- Top: request bar (method, URL, Send/Cancel), toolbar (environment, layout, theme)
- Left: request editor (Headers, Body, Auth, Settings)
- Right (or bottom): response (status line, Body pretty/raw, Headers, Timing, or the failure diagnosis)
- Planned: left sidebar with collections, history, environments and search
