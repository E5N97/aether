#!/bin/bash
# Unsigned Release IPA for sideloading (SideStore / LiveContainer re-sign it on the iPad).
# Run on the Mac:  client/iPadOS/make-ipa.sh [output-dir]
set -euo pipefail
cd "$(dirname "$0")"
OUT_DIR="${1:-$PWD/build}"
../core/build-ios.sh
/opt/homebrew/bin/xcodegen generate --quiet
BUILD=$(mktemp -d)
xcodebuild -project Aether.xcodeproj -scheme Aether -configuration Release \
  -destination "generic/platform=iOS" -derivedDataPath "$BUILD" \
  CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO CODE_SIGN_IDENTITY="" build > "$BUILD/build.log" 2>&1 \
  || { grep -E "error:" "$BUILD/build.log" | head -20; exit 1; }
APP="$BUILD/Build/Products/Release-iphoneos/Aether.app"
STAGE=$(mktemp -d)
mkdir -p "$STAGE/Payload" "$OUT_DIR"
cp -R "$APP" "$STAGE/Payload/"
VERSION=$(date +%Y%m%d-%H%M)
IPA="$OUT_DIR/Aether-$VERSION.ipa"
(cd "$STAGE" && zip -qry "$IPA" Payload)
# Keep only the newest Aether build in the output folder (other files are left alone).
find "$OUT_DIR" -maxdepth 1 -type f -name 'Aether-*.ipa' ! -name "Aether-$VERSION.ipa" -print -delete | sed 's/^/removed old build: /'
rm -rf "$STAGE" "$BUILD"
echo "IPA $IPA ($(du -h "$IPA" | cut -f1))"
