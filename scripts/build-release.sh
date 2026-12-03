#!/usr/bin/env bash
# Build a release for the current OS: the engine, the desktop app with the engine
# bundled inside, and a standalone CLI archive. Output goes to dist/.
#
#   scripts/build-release.sh                              # native target
#   TARGET=x86_64-apple-darwin scripts/build-release.sh   # Intel Mac from Apple Silicon
#
# Needs Rust, cmake and the Tauri CLI (cargo install tauri-cli --version "^2").
set -euo pipefail
cd "$(dirname "$0")/.."

TARGET="${TARGET:-$(rustc -vV | sed -n 's/^host: //p')}"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
case "$TARGET" in
  aarch64-apple-darwin) OS=macos ARCH=arm64 BUNDLES=app,dmg ;;
  x86_64-apple-darwin) OS=macos ARCH=x86_64 BUNDLES=app,dmg ;;
  x86_64-unknown-linux-gnu) OS=linux ARCH=x86_64 BUNDLES=deb,appimage ;;
  aarch64-unknown-linux-gnu) OS=linux ARCH=arm64 BUNDLES=deb,appimage ;;
  x86_64-pc-windows-msvc) OS=windows ARCH=x86_64 BUNDLES=nsis,msi ;;
  *) echo "unsupported target $TARGET" >&2; exit 1 ;;
esac
EXE=""; [ "$OS" = windows ] && EXE=".exe"
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-13.0}"
# whisper.cpp tunes for the build machine's CPU by default, which can crash on
# older ones. Release builds target a fixed baseline instead (x86: AVX2/FMA, 2013+).
export GGML_NATIVE=OFF
if [ "$ARCH" = x86_64 ]; then
  export GGML_AVX=ON GGML_AVX2=ON GGML_FMA=ON GGML_F16C=ON
fi

echo "==> engine ($TARGET)"
cargo build --release --locked --target "$TARGET" -p video-slicer
ENGINE="target/$TARGET/release/video-slicer$EXE"

echo "==> app"
mkdir -p app/binaries
cp "$ENGINE" "app/binaries/video-slicer-$TARGET$EXE"
# externalBin is set here rather than in tauri.conf.json so that a plain
# `cargo build` of the app (running from source) doesn't need the copied engine.
# VIDEO_SLICER_BUNDLED tells the app to use that engine and a Documents folder.
(cd app && VIDEO_SLICER_BUNDLED=1 cargo tauri build --target "$TARGET" --bundles "$BUNDLES" \
  --config '{"bundle":{"externalBin":["binaries/video-slicer"]}}')

echo "==> dist"
rm -rf dist && mkdir -p dist
BUNDLE="app/target/$TARGET/release/bundle"
NAME="Video-Slicer-$VERSION-$OS-$ARCH"
case "$OS" in
  macos)
    cp "$BUNDLE"/dmg/*.dmg "dist/$NAME.dmg"
    ditto -c -k --keepParent "$BUNDLE/macos/Video Slicer.app" "dist/$NAME.app.zip" ;;
  linux)
    cp "$BUNDLE"/deb/*.deb "dist/$NAME.deb"
    cp "$BUNDLE"/appimage/*.AppImage "dist/$NAME.AppImage" ;;
  windows)
    cp "$BUNDLE"/nsis/*.exe "dist/$NAME-setup.exe"
    cp "$BUNDLE"/msi/*.msi "dist/$NAME.msi" ;;
esac

CLI="video-slicer-$VERSION-$OS-$ARCH"
mkdir -p "dist/$CLI"
cp "$ENGINE" README.md LICENSE "dist/$CLI/"
if [ "$OS" = windows ]; then
  (cd dist && 7z a -bd "$CLI.zip" "$CLI" >/dev/null)
else
  tar -C dist -czf "dist/$CLI.tar.gz" "$CLI"
fi
rm -rf "dist/$CLI"
ls -l dist
