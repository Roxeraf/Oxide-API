#!/usr/bin/env bash
# Startup and idle-memory measurement for the release build.
# Usage: scripts/bench-startup.sh [runs]   (needs a display; on headless Linux run under xvfb-run)
set -euo pipefail
RUNS=${1:-10}
BIN=${BIN:-target/release/oxide-api}
[ -x "$BIN" ] || cargo build --release -p oxide-app

echo "Binary size: $(du -h "$BIN" | cut -f1) ($(stat -c %s "$BIN" 2>/dev/null || stat -f %z "$BIN") bytes)"

frames=()
walls=()
for _ in $(seq "$RUNS"); do
  start=$(date +%s%N)
  out=$(OXIDE_STARTUP_PROBE=1 OXIDE_STARTUP_EXIT=1 "$BIN" 2>&1 | grep oxide-startup || true)
  end=$(date +%s%N)
  frames+=("$(sed -E 's/.*first_frame_ms=([0-9]+).*/\1/' <<<"$out")")
  walls+=("$(( (end - start) / 1000000 ))")
done
sorted() { printf '%s\n' "$@" | sort -n | tr '\n' ' '; }
echo "First frame (ms, in-process, sorted): $(sorted "${frames[@]}")"
echo "Process wall time incl. exit (ms, sorted): $(sorted "${walls[@]}")"

# Idle memory: start, wait, read RSS/PSS (Linux only).
if [ -d /proc ]; then
  "$BIN" >/dev/null 2>&1 &
  pid=$!
  sleep 3
  echo "Idle RSS: $(awk '/VmRSS/{print $2" "$3}' /proc/$pid/status)"
  awk '/^(Pss|Pss_Anon|Pss_File):/{printf "Idle %s %s kB\n", $1, $2}' /proc/$pid/smaps_rollup
  kill $pid
fi
