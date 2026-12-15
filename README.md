# Aether

Native, ultra-low-latency remote desktop for iPad Pro, with a Liquid Glass interface.
Windows and macOS hosts, direct over Tailscale. Full spec: [PROJECT.md](PROJECT.md).

## Status — M2 (first pixels)
- `client/iPadOS/` — SwiftUI + Liquid Glass app: host library (add/edit hosts by Tailscale
  address), session with Orb → Control Bar, live latency HUD. VideoToolbox HEVC/H.264 decode,
  **Metal 4** renderer (Metal 3 fallback only in the simulator). Streams from the PC over
  Tailscale in the simulator; first device run via sideload.
- `client/core/` — Rust client core (QUIC, reassembly, FEC, keyframe recovery) with a C API,
  built as `AetherCore.xcframework`. The Windows test receiver uses the same core.
- `host/` — Windows host: DXGI capture → GPU NV12 → **AMD AMF (VCN) HEVC** → FEC → QUIC
  datagrams. **5.1 ms p50 / 5.3 ms p95** screen-present → received at 1440p144 on loopback.
- `protocol/` — header, Reed–Solomon FEC (multi-block, burst floor), packetizer, newest-frame-wins
  reassembler, protobuf control framing.

## Run
Windows host:
```powershell
cargo build --release -p aether-host
.\target\release\aether-host.exe                       # double-click: serve display 0 from the tray
.\target\release\aether-host.exe serve -d 0            # same, in a console
.\target\release\aether-host.exe probe 100.85.176.71    # is a host online?
.\target\release\aether-host.exe recv 127.0.0.1:9777    # test receiver (--loss 2 --burst 3 to simulate Wi-Fi)
.\target\release\aether-host.exe bench -d 0             # local capture+encode latency
```
iPad: install the IPA (SideStore / LiveContainer), tap **Add Host**, enter the PC's Tailscale IP.

## Build
Windows: `cargo test`. Mac (iPad client), from the repo root:
```sh
brew install xcodegen rustup && rustup default stable
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
client/core/build-ios.sh                    # AetherCore.xcframework
cd client/iPadOS && xcodegen && open Aether.xcodeproj
client/iPadOS/make-ipa.sh <dir>             # unsigned Release IPA for sideloading
```
## Naming
The name lives in: `Cargo.toml` package names (`aether-*`), `client/iPadOS/project.yml`
(`name`, `bundleIdPrefix`), the ALPN `aether/1`, and `package aether.v1` in the proto.
