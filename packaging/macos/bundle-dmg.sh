#!/usr/bin/env bash
set -euo pipefail

# Packages a signed-optional (ad-hoc) macOS LeCam.app bundle and compressed .dmg.
# Usage: ./packaging/macos/bundle-dmg.sh <version> [arch_label] [target_dir]

VERSION="${1:-0.3.2}"
ARCH_LABEL="${2:-arm64}"
BIN_DIR="${3:-target/release}"

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
DIST_DIR="${ROOT_DIR}/dist"
STAGE_DIR="${DIST_DIR}/macos-stage-${ARCH_LABEL}"
APP_BUNDLE="${STAGE_DIR}/LeCam.app"
DMG_PATH="${DIST_DIR}/lecam-v${VERSION}-macos-${ARCH_LABEL}.dmg"

rm -rf "${STAGE_DIR}"
mkdir -p "${APP_BUNDLE}/Contents/MacOS" "${APP_BUNDLE}/Contents/Resources"

cp "${ROOT_DIR}/${BIN_DIR}/lecam" "${APP_BUNDLE}/Contents/MacOS/lecam"
cp "${ROOT_DIR}/${BIN_DIR}/lecam-cli" "${APP_BUNDLE}/Contents/MacOS/lecam-cli"
chmod +x "${APP_BUNDLE}/Contents/MacOS/lecam" "${APP_BUNDLE}/Contents/MacOS/lecam-cli"

sed "s/__VERSION__/${VERSION}/g" "${ROOT_DIR}/packaging/macos/Info.plist" \
  > "${APP_BUNDLE}/Contents/Info.plist"
cp "${ROOT_DIR}/LICENSE" "${APP_BUNDLE}/Contents/Resources/LICENSE"

# Generate crisp multi-resolution AppIcon.icns from assets/lecam-mark.png via Apple sips + iconutil
ICONSET_DIR="${STAGE_DIR}/AppIcon.iconset"
mkdir -p "${ICONSET_DIR}"
SRC_PNG="${ROOT_DIR}/assets/lecam-mark.png"
for sz in 16 32 128 256 512; do
  sips -z "${sz}" "${sz}" "${SRC_PNG}" --out "${ICONSET_DIR}/icon_${sz}x${sz}.png" >/dev/null
  sz2=$((sz * 2))
  sips -z "${sz2}" "${sz2}" "${SRC_PNG}" --out "${ICONSET_DIR}/icon_${sz}x${sz}@2x.png" >/dev/null
done
iconutil -c icns "${ICONSET_DIR}" -o "${APP_BUNDLE}/Contents/Resources/AppIcon.icns"
rm -rf "${ICONSET_DIR}"

# Ad-hoc code sign ($0 free tier — valid local Mach-O signature for Apple Silicon execution)
codesign --force --deep --sign - "${APP_BUNDLE}"

ln -s /Applications "${STAGE_DIR}/Applications"
rm -f "${DMG_PATH}"
hdiutil create \
  -volname "LeCam ${VERSION}" \
  -srcfolder "${STAGE_DIR}" \
  -ov \
  -format UDZO \
  "${DMG_PATH}"

echo "Built macOS DMG: ${DMG_PATH}"
