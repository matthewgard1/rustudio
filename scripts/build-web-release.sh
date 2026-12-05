#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.local/bin:$PATH"

rust_flags=()
brotli_quality=6
if [[ "${RUSTUDIO_WEB_PLAYER_ONLY:-0}" == 1 ]]; then
  rust_flags+=(--no-default-features)
  export CARGO_PROFILE_RELEASE_WEB_OPT_LEVEL="${CARGO_PROFILE_RELEASE_WEB_OPT_LEVEL:-s}"
  brotli_quality=9
fi
trunk build --release "${rust_flags[@]}"

# Pre-compress WASM, JS, and HTML in parallel for instant Brotli / Gzip delivery
pids=()
for f in dist/*.wasm dist/*.js dist/*.html; do
  [[ -f "$f" ]] || continue
  brotli -f -q "$brotli_quality" -o "$f.br" "$f" &
  pids+=($!)
  gzip -f -9 -c "$f" > "$f.gz" &
  pids+=($!)
done
for pid in "${pids[@]}"; do
  wait "$pid"
done

ls -lh dist/*.wasm dist/*.wasm.br dist/*.wasm.gz
