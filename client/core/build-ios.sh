#!/bin/bash
# Build the client core as AetherCore.xcframework (device + Apple-silicon simulator).
# Run on the Mac from anywhere:  client/core/build-ios.sh
set -euo pipefail
cd "$(dirname "$0")/../.."
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"
export IPHONEOS_DEPLOYMENT_TARGET=26.0
# No paths from the builder's home folder in the app.
export RUSTFLAGS="--remap-path-prefix=$HOME/.cargo=cargo"
for t in aarch64-apple-ios aarch64-apple-ios-sim; do
  cargo build -q -p aether-client --release --target "$t"
done
OUT=client/iPadOS/Frameworks/AetherCore.xcframework
rm -rf "$OUT"
xcodebuild -create-xcframework \
  -library target/aarch64-apple-ios/release/libaether_client.a -headers client/core/include \
  -library target/aarch64-apple-ios-sim/release/libaether_client.a -headers client/core/include \
  -output "$OUT" >/dev/null
echo "built $OUT ($(du -sh "$OUT" | cut -f1))"
