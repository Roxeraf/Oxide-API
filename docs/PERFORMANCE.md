# Performance

Targets are development goals, not confirmed properties. All numbers below
were measured once in the environment described; they are a baseline, not a
promise for other machines.

## Targets

| Metric | Target | Status (2026-12-15) |
|---|---|---|
| Cold start | < 500 ms | ✅ ~160 ms to first frame (Linux, see below) |
| Idle RAM | < 60 MB | ❌/unverified: ~195 MB RSS here, ~75 MB of it the software Vulkan driver (see below); not measured on real GPUs |
| Install size | < 30 MB | ❌ 54 MB (release); Phase 1 was 49 MB release, 42 MB `dist`, 17 MB gzip |
| Large responses | 100 MB without blocking UI | ✅ 96 MB JSON shown; UI-thread work 26 ms |
| Request overhead | minimal | ✅ indistinguishable from plain reqwest (p50 65 µs vs 69 µs) |

## Environment

- OS: Ubuntu 24.04.5 LTS, kernel 6.18 (cloud VM, no GPU)
- CPU: Intel Xeon @ 2.30 GHz, 4 vCPUs; 15 GB RAM
- Display: Xvfb 1440×900, rendering via Mesa lavapipe (software Vulkan, LLVM)
- Rust 1.100.1, `--release` (thin LTO, codegen-units 4, stripped) unless noted

Software rendering inflates memory (libLLVM + Vulkan drivers ≈ 75 MB resident)
and likely frame times. **macOS and Windows have not been measured.**

## Results

### Startup (`scripts/bench-startup.sh 15`)

In-process time from `main` to the first presented frame, warm file cache; a
true cold start after reboot was not measured. Phase 1 and Phase 2 builds were
measured back to back on the same VM and display (Phase 2 with an empty data dir;
loading collections, environments, history and the credential store happens on a
background thread after the first frame):

| Build | First frame, 15 runs (median, range) | Wall time incl. exit | Binary |
|---|---|---|---|
| Phase 1 (`16f8c8c`) | 158 ms (136–182) | 202–251 ms | 49 MB |
| Phase 2 (`8fbf881`) | 160 ms (144–224) | 205–306 ms | 54 MB |

The same Phase 1 binary measured ~105 ms on an earlier day on this VM type, so
absolute numbers vary between VM runs by ~50%; compare builds only within one run.
With the sample library (2 collections, 1 environment, history) the Phase 2 median
was 169 ms. The +5 MB binary size comes from bundled SQLite and the
credential-store client (`keyring` via D-Bus).

### Idle memory (3 s after start, empty window)

Phase 1 measurement; in the back-to-back run above, Phase 1 had 190 MB RSS /
52 MB PSS anonymous and Phase 2 195 MB / 54 MB.

| Measure | Value |
|---|---|
| RSS | 168 MB |
| PSS anonymous (heap etc.) | 41 MB |
| PSS file-backed | 103 MB |
| of which `libLLVM.so` + `libvulkan_*` | ~75 MB (software renderer) |
| of which the binary itself | ~33 MB |

### Large response (`/json-large/900000`, 96.1 MB JSON → 25 M pretty lines)

| Measure | Value |
|---|---|
| Network (local server) | 195–209 ms |
| UI thread: apply result + next frame | 26 ms |
| RSS after display | 445 MB (before optimization: 597 MB) |
| Peak RSS | 611 MB (before: 718 MB) |

Memory is dominated by the received text (96 MB, shared with the raw view,
not copied) and the pretty-printed copy (~230 MB). Removing that copy needs
lazy formatting (Phase 3).

### UI thread time per response (apply + next frame, `OXIDE_LOG=oxide_api=info`)

| Response | Viewer | Time |
|---|---|---|
| 15 KB JSON (100 items) | editor | 11 ms |
| 420 KB JSON (2 800 items, 39k pretty lines) | editor | 4 ms |
| 96 MB JSON | virtualized viewer | 26 ms |

Syntax highlighting in the editor may continue in later frames; that was not measured.
Scrolling the 25 M-line view with the mouse wheel stayed fluid (visual check only).

### Response processing (`cargo run --release -p oxide-core --example bench_format`, best of 3–5)

Run on 2026-12-15 (the VM was slower that day than in the earlier runs: validate
at 1 MB took 1.6 ms against 0.9 ms before, so compare only within one table):

| Input | validate | pretty | index (pretty) | 10k random line lookups | pretty size | lines | tree build | tree nodes | tree index |
|---|---|---|---|---|---|---|---|---|---|
| 1 MB | 1.6 ms (607 MB/s) | 5.8 ms (173 MB/s) | 1.0 ms | 2.51 ms | 1.6 MB | 104 927 | 3.5 ms | 83 941 | 2.9 MB |
| 10 MB | 15.1 ms (664 MB/s) | 76.4 ms (131 MB/s) | 9.7 ms | 3.83 ms | 15.8 MB | 1 028 672 | 27.9 ms | 822 937 | 28.3 MB |
| 100 MB | 127.9 ms (782 MB/s) | 637.8 ms (157 MB/s) | 96.6 ms | 6.90 ms | 156.4 MB | 10 089 302 | 240.1 ms | 8 071 441 | 277.1 MB |

The JSON tree index costs 36 bytes per value (about 2.8× the JSON size for this
sample). That is why the tree view is offered only up to 16 MB of JSON. In the app
(dev build, workspace crates unoptimized) the 15.8 MB `/json-large/150000` response
gave 1.65 M nodes in 310 ms on a background thread, and RSS rose by about 60 MB
while the tree was shown; it is freed with the next response.

### Request overhead (`cargo run --release -p oxide-http --example bench_requests`)

2000 sequential keep-alive GETs to an in-process local server, interleaved:

| Client | p50 | p95 | p99 |
|---|---|---|---|
| reqwest (plain) | 69 µs | 84 µs | 104 µs |
| oxide-http engine | 65 µs | 89 µs | 108 µs |

The engine adds resolution, phase recording and manual redirect handling with
no measurable cost at this resolution.

### Search in a large response

Pretty-printed `/json-large/900000` (96 MB JSON → ~230 MB text, 25 M lines),
one full scan on a background thread. Measured in the dev build of the app
(`OXIDE_LOG=info`); the scanning itself is done by `regex`/`memchr`, which the
dev profile compiles with `opt-level = 2`, so release numbers should be similar
but were not measured:

| Query | Matches | Time |
|---|---|---|
| `"item-654321"`, ignore case | 1 | 236 ms |
| `NESTED`, ignore case | 100 000 (limit reached) | 30 ms |
| `NESTED`, match case | 0 | 34 ms |

The UI stays responsive while searching; typing is debounced by 150 ms.

## Not yet measured

Loading and filtering large collections (thousands of requests), history with
1000 entries,
true cold start, macOS/Windows, real GPUs, memory with many open tabs.

## Size levers (not yet applied)

`opt-level = "s"` for dependencies, `ring` instead of `aws-lc-rs`, dropping
unused gpui-kit features (D-Bus/portal via `zbus`/`ashpd`, image decoders),
fewer bundled assets. Measure each with `cargo bloat --release -p oxide-app --crates`.
