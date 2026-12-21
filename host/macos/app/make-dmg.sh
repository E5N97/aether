#!/bin/sh
# Build "Aether Host <version>.dmg": the signed app and an Applications link to drag it onto.
# Needs `cargo build --release -p aether-host` first; run from Terminal (signing uses the keychain).
# Usage: ./make-dmg.sh [out-dir]
set -e
cd "$(dirname "$0")"
OUT="${1:-$HOME/Desktop}"
VER=$(grep -m1 '^version' ../../../Cargo.toml | cut -d'"' -f2)
STAGE="$(mktemp -d)/Aether Host"
mkdir -p "$STAGE"
sh ./build-app.sh "$STAGE"
ln -s /Applications "$STAGE/Applications"
DMG="$OUT/Aether Host $VER.dmg"
rm -f "$DMG"
hdiutil create -volname "Aether Host" -srcfolder "$STAGE" -fs HFS+ -format UDZO -ov "$DMG" >/dev/null
ID=$(security find-identity -v -p codesigning | awk -F'"' '/Apple Development/ {print $2; exit}')
codesign --force --sign "$ID" "$DMG"
rm -rf "$(dirname "$STAGE")"
echo "built $DMG"
