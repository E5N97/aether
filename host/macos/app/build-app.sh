#!/bin/sh
# Build "Aether Host.app": the aether-host binary (built with `cargo build --release -p aether-host`)
# in a bundle signed with the Mac's Apple Development certificate, so macOS keeps its Screen
# Recording and Accessibility permissions across rebuilds. Run from Terminal (the keychain is locked
# over SSH). Usage: ./build-app.sh [out-dir]
set -e
cd "$(dirname "$0")"
OUT="${1:-$HOME/Applications}"
APP="$OUT/Aether Host.app"
BIN="../../../target/release/aether-host"
[ -x "$BIN" ] || { echo "build aether-host first: cargo build --release -p aether-host"; exit 1; }
ID=$(security find-identity -v -p codesigning | awk -F'"' '/Apple Development/ {print $2; exit}')
[ -n "$ID" ] || { echo "no Apple Development certificate"; exit 1; }
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS"
cp Info.plist "$APP/Contents/Info.plist"
cp "$BIN" "$APP/Contents/MacOS/AetherHost"
swiftc -O -o "$APP/Contents/MacOS/aether-permissions" Permissions.swift
codesign --force --sign "$ID" --identifier dev.aether.host "$APP/Contents/MacOS/aether-permissions"
codesign --force --sign "$ID" --identifier dev.aether.host "$APP"
codesign -dv "$APP" 2>&1 | grep -E "Identifier|TeamIdentifier|Authority=Apple Development"
echo "built $APP"
