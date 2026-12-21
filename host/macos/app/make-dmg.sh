#!/bin/sh
# Build "Aether Host <version>.dmg": the signed app beside an Applications link, on the Aether
# background, with the Aether volume icon. Needs `cargo build --release -p aether-host` first,
# and dmgbuild (python3 -m venv ~/Developer/aether-dmg-venv && …/bin/pip install dmgbuild).
# Run from Terminal (signing uses the keychain). Usage: ./make-dmg.sh [out-dir]
set -e
cd "$(dirname "$0")"
OUT="${1:-$HOME/Desktop}"
VER=$(grep -m1 '^version' ../../../Cargo.toml | cut -d'"' -f2)
DMGBUILD="${DMGBUILD:-$HOME/Developer/aether-dmg-venv/bin/dmgbuild}"
WORK="$(mktemp -d)"
sh ./build-app.sh "$WORK"
APP="$WORK/Aether Host.app"
swift dmg-background.swift ../../../client/iPadOS/tools/icon/AppIcon-1024.png "$WORK"
tiffutil -cathidpicheck "$WORK/background.png" "$WORK/background@2x.png" -out "$WORK/background.tiff" >/dev/null
DMG="$OUT/Aether Host $VER.dmg"
rm -f "$DMG"
"$DMGBUILD" -s dmg-settings.py -D app="$APP" -D background="$WORK/background.tiff" \
  -D icon="$APP/Contents/Resources/AppIcon.icns" "Aether Host" "$DMG" >/dev/null
ID=$(security find-identity -v -p codesigning | awk -F'"' '/Apple Development/ {print $2; exit}')
codesign --force --sign "$ID" "$DMG"
rm -rf "$WORK"
echo "built $DMG"
