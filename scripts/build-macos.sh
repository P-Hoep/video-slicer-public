#!/usr/bin/env bash
# Build the macOS release: the engine, the desktop app (.app + .dmg) with the
# engine bundled inside, and a standalone CLI archive. Output goes to dist/.
#
#   scripts/build-macos.sh            # native architecture
#   TARGET=x86_64-apple-darwin scripts/build-macos.sh
set -euo pipefail
cd "$(dirname "$0")/.."

TARGET="${TARGET:-$(rustc -vV | sed -n 's/^host: //p')}"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
case "$TARGET" in
  aarch64-*) ARCH=arm64 ;;
  x86_64-*) ARCH=x86_64 ;;
  *) echo "unsupported target $TARGET" >&2; exit 1 ;;
esac
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-13.0}"

echo "==> engine ($TARGET)"
cargo build --release --locked --target "$TARGET"
ENGINE="target/$TARGET/release/video-slicer"

echo "==> app"
mkdir -p app/binaries
cp "$ENGINE" "app/binaries/video-slicer-$TARGET"
# externalBin is set here rather than in tauri.conf.json so that a plain
# `cargo build` of the app (running from source) doesn't need the copied engine.
(cd app && cargo tauri build --target "$TARGET" --bundles app,dmg \
  --config '{"bundle":{"externalBin":["binaries/video-slicer"]}}')

echo "==> dist"
rm -rf dist && mkdir -p dist
BUNDLE="app/target/$TARGET/release/bundle"
cp "$BUNDLE"/dmg/*.dmg "dist/Video-Slicer-$VERSION-macos-$ARCH.dmg"
ditto -c -k --keepParent "$BUNDLE/macos/Video Slicer.app" "dist/Video-Slicer-$VERSION-macos-$ARCH.app.zip"
CLI_DIR="video-slicer-$VERSION-macos-$ARCH"
mkdir -p "dist/$CLI_DIR"
cp "$ENGINE" README.md LICENSE "dist/$CLI_DIR/"
tar -C dist -czf "dist/$CLI_DIR.tar.gz" "$CLI_DIR"
rm -rf "dist/$CLI_DIR"
ls -lh dist
