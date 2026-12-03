#!/usr/bin/env bash
# Build the Rust core for the browser into web/src/pkg. Needs the
# wasm32-unknown-unknown target and wasm-bindgen-cli (same version as the crate).
set -euo pipefail
cd "$(dirname "$0")/.."
# Prefer rustup's toolchain when another Rust (e.g. Homebrew's, which has no
# wasm32 standard library) comes first on PATH.
if command -v rustup >/dev/null; then
  export RUSTC="$(rustup which rustc)"
  CARGO="$(rustup which cargo)"
else
  CARGO=cargo
fi
"$CARGO" build --release --locked --target wasm32-unknown-unknown -p video-slicer-wasm
BINDGEN="$(command -v wasm-bindgen || echo "$HOME/.cargo/bin/wasm-bindgen")"
"$BINDGEN" --target web --out-dir web/src/pkg target/wasm32-unknown-unknown/release/video_slicer_wasm.wasm
