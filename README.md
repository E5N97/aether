# Aether

Native, ultra-low-latency remote desktop for iPad Pro, with a Liquid Glass interface.
Windows and macOS hosts, direct over Tailscale. Full spec: [PROJECT.md](PROJECT.md).

## Status — M0
- `protocol/` — Rust reference implementation of the video datagram header, packetizer and
  newest-frame-wins reassembler. Fully tested.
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
