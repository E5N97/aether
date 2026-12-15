# Aether

Native, ultra-low-latency remote desktop for iPad Pro, with a Liquid Glass interface.
Windows and macOS hosts, direct over Tailscale. Full spec: [PROJECT.md](PROJECT.md).

## Status — M1 (Windows host streams)
- `host/` — Windows host: DXGI capture → GPU NV12 → **AMD AMF (VCN) H.264** → FEC → QUIC
  datagrams. Measured **5.2 ms p50 / 5.9 ms p95** from screen-present to received at 1440p144
  (see PROJECT.md §9).
- `protocol/` — header, Reed–Solomon FEC (multi-block), packetizer, newest-frame-wins
  reassembler, protobuf control framing. 19 tests.

```powershell
cargo build --release -p aether-host
.\target\release\aether-host.exe displays
.\target\release\aether-host.exe bench -d 0            # local capture+encode latency
.\target\release\aether-host.exe serve -d 0            # listen on :9777
.\target\release\aether-host.exe recv 127.0.0.1:9777 -o out.h264   # test receiver
```

## Earlier — M0
- `protocol/proto/aether.proto` — control/input messages.
- `client/iPadOS/` — SwiftUI + Liquid Glass shell (Library, Session with Orb → Control Bar morph,
  Latency HUD), Metal NV12 renderer, VideoToolbox H.264 decoder, header parser + golden-vector test.
  **Written on Windows, not yet compiled** — first build happens on the Mac.

## Build
Windows (host + protocol):
```powershell
cargo test
```
Mac (iPad client):
```sh
brew install xcodegen
cd client/iPadOS && xcodegen && open Aether.xcodeproj
```

## Naming
The name lives in: `Cargo.toml` package names (`aether-*`), `client/iPadOS/project.yml`
(`name`, `bundleIdPrefix`), the ALPN `aether/1`, and `package aether.v1` in the proto.
