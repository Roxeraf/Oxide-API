# Workspace visual QA

Baseline `e547ded` and the workspace revision were run on the same Linux/X11 display with software Vulkan via Mesa lavapipe. The baseline captures are in the shared download folder `oxide-design-audit-e547ded`. The updated captures are in `oxide-design-workspace`.

| Scenario | Check |
|---|---|
| Light and dark at 1280 × 800 | Sent a real GET to a local JSON server. Inspected selected collection row, long tab name, syntax and response summary in both themes. |
| Dark at 720 × 480 | Verified automatic stacking, opened Docs and the response menu, and toggled the sidebar. |
| Keyboard | Opened a second request and returned to the first with Ctrl+Shift+Tab. Sent with Ctrl+Enter and cancelled a slow request with Escape. SQLite recorded HTTP 200 and the cancellation. |
| Diagnostics | An HTTP request to an IP address shows neutral indicators for skipped DNS resolution and TLS. |
| Token contrast | Secondary editor text is 6.98:1 in dark and 6.52:1 in light. Ink on the Send button is 7.13:1. Input edges are 3.12:1 in dark and 3.63:1 in light against the editor. |
| Authentication | Opened the collection settings directly from an inheriting request. At 720 × 480 the separate Authentication and Documentation tabs and the Save footer were visible. A local OAuth provider rejected an incorrect client secret, issued a token after correction, and the protected request returned HTTP 200. |

All 117 workspace tests passed. Windows and macOS rendering, DPI variations and a screen reader pass remain open.

## Performance check

Both Linux binaries were built with the workspace development profile and `CARGO_PROFILE_DEV_DEBUG=0`. Measurements share one Xvfb session and an empty data directory. Each build had one warm-up launch. First frame numbers come from the startup probe with seven interleaved launches per build. Idle RSS is the median of three process readings taken three seconds after launch.

| Metric | Baseline | Updated |
|---|---:|---:|
| First frame, median | 180 ms | 174 ms |
| First frame, range | 165–205 ms | 160–262 ms |
| Idle RSS, median | 153.6 MiB | 153.0 MiB |
| Development executable | 98.8 MiB | 99.8 MiB |

The startup ranges overlap. These measurements describe this software-rendered test session. They do not measure packaged size or responsiveness under a sustained rendering load.
