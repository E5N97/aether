#!/bin/sh
# Build "Aether Host.app": the aether-host binary (built with `cargo build --release -p aether-host`)
# in a bundle signed with the Mac's Apple Development certificate, so macOS keeps its Screen
# Recording and Accessibility permissions across rebuilds. Run from Terminal (the keychain is locked
# over SSH). Usage: ./build-app.sh [out-dir]
set -e
cd "$(dirname "$0")"
OUT="${1:-/Applications}"
APP="$OUT/Aether Host.app"
BIN="../../../target/release/aether-host"
[ -x "$BIN" ] || { echo "build aether-host first: cargo build --release -p aether-host"; exit 1; }
# SIGN_ID=- signs without an identity (make-dmg.sh): an Apple Development certificate puts its
# owner's email address into everything it signs.
ID="${SIGN_ID:-$(security find-identity -v -p codesigning | awk -F'"' '/Apple Development/ {print $2; exit}')}"
[ -n "$ID" ] || { echo "no Apple Development certificate"; exit 1; }
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS"
cp Info.plist "$APP/Contents/Info.plist"
cp "$BIN" "$APP/Contents/MacOS/AetherHost"
strip -S "$APP/Contents/MacOS/AetherHost"   # debug entries: paths in the builder's home folder
# Icons: the app's (Finder, Settings) from the app art; the menu bar's from the Windows tray icons.
RES="$APP/Contents/Resources"
mkdir -p "$RES"
ICONSET="$(mktemp -d)/AppIcon.iconset"
mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
  sips -s format png -z $s $s ../../../client/iPadOS/tools/icon/AppIcon-1024.png --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  sips -s format png -z $((s*2)) $((s*2)) ../../../client/iPadOS/tools/icon/AppIcon-1024.png --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$RES/AppIcon.icns"
for n in aether aether-live; do
  sips -s format png -z 18 18 "../../cli/assets/$n.ico" --out "$RES/$n-menu.png" >/dev/null
  sips -s format png -z 36 36 "../../cli/assets/$n.ico" --out "$RES/$n-menu@2x.png" >/dev/null
done
swiftc -O -o "$APP/Contents/MacOS/aether-permissions" Permissions.swift
codesign --force --sign "$ID" --identifier dev.aether.host "$APP/Contents/MacOS/aether-permissions"
codesign --force --sign "$ID" --identifier dev.aether.host "$APP"
codesign -dv "$APP" 2>&1 | grep -E "Identifier|TeamIdentifier|Authority=Apple Development"
echo "built $APP"
