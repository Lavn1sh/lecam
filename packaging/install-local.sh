#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PREFIX="${PREFIX:-$HOME/.local}"

echo "Building LeCam (release)..."
cargo build --release --manifest-path "$ROOT_DIR/Cargo.toml" --bin lecam --bin lecam-cli

echo "Installing to $PREFIX..."
install -Dm755 "$ROOT_DIR/target/release/lecam" "$PREFIX/bin/lecam"
install -Dm755 "$ROOT_DIR/target/release/lecam-cli" "$PREFIX/bin/lecam-cli"
install -Dm644 "$ROOT_DIR/assets/org.lecam.LeCam.desktop" "$PREFIX/share/applications/org.lecam.LeCam.desktop"
install -Dm644 "$ROOT_DIR/assets/org.lecam.LeCam.metainfo.xml" "$PREFIX/share/metainfo/org.lecam.LeCam.metainfo.xml"
install -Dm644 "$ROOT_DIR/assets/lecam-mark.png" "$PREFIX/share/icons/hicolor/256x256/apps/org.lecam.LeCam.png"
install -Dm644 "$ROOT_DIR/assets/lecam-logo.png" "$PREFIX/share/icons/hicolor/512x512/apps/org.lecam.LeCam.png"
install -Dm644 "$ROOT_DIR/assets/org.lecam.LeCam.svg" "$PREFIX/share/icons/hicolor/scalable/apps/org.lecam.LeCam.svg"

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$PREFIX/share/applications" 2>/dev/null || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -f -t "$PREFIX/share/icons/hicolor" 2>/dev/null || true
fi

echo "Done! Launch LeCam from your desktop menu or run: $PREFIX/bin/lecam"
