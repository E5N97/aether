#!/bin/sh
# Build "Aether Host.app" (permissions step for now) signed with the Mac's Apple Development
# certificate, so macOS keeps its permissions across rebuilds. Usage: ./build-app.sh [out-dir]
set -e
cd "$(dirname "$0")"
OUT="${1:-$HOME/Applications}"
APP="$OUT/Aether Host.app"
ID=$(security find-identity -v -p codesigning | awk -F'"' '/Apple Development/ {print $2; exit}')
[ -n "$ID" ] || { echo "no Apple Development certificate"; exit 1; }
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS"
cp Info.plist "$APP/Contents/Info.plist"
swiftc -O -o "$APP/Contents/MacOS/AetherHost" Permissions.swift
codesign --force --sign "$ID" --identifier dev.aether.host "$APP"
codesign -dv "$APP" 2>&1 | grep -E "Identifier|TeamIdentifier|Authority=Apple Development"
echo "built $APP"
