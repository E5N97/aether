# Aether

Native, ultra-low-latency remote desktop. A Windows PC streams to an iPad Pro or iPhone with a
Liquid Glass SwiftUI interface (macOS host planned). Full design notes: [PROJECT.md](PROJECT.md).

## How it works
- **Transport**: QUIC (Quinn). Video and audio travel as unreliable DATAGRAMs with Reed-Solomon FEC
  and a newest-frame-wins reassembler; control, input and clipboard use reliable streams. BBR
  congestion control. The LAN path is preferred when both devices share a network, Tailscale
  otherwise. Sockets are marked real-time (`NET_SERVICE_TYPE_VI` on Apple, DSCP EF on Windows).
- **Host**: DXGI Desktop Duplication, GPU NV12 conversion, **AMD AMF HEVC** (ultra-low-latency usage,
  speed preset, CBR, one-frame VBV, infinite GOP with IDR only on request). Host-drawn cursor. The
  host process runs its GPU work in the REALTIME scheduling class. An optional per-device virtual
  display (Zako VDD) matches the iPad's resolution and refresh rate.
- **Client**: VideoToolbox decode, then the **Air Protocol** renderer (`AVSampleBufferDisplayLayer`,
  hardware overlay path, shown as an AIR badge in the latency pill). A Metal renderer is the
  fallback (Display > Renderer). Audio: WASAPI loopback, 5 ms PCM frames, jitter buffer.

## Encoder support
| Encoder | Status |
|---|---|
| AMD AMF (HEVC) | Supported, tested |
| NVIDIA NVENC (direct, NVIDIA's NVENC API) | Supported; Media Foundation tested on an RTX 3070 laptop, direct NVENC awaiting its first run |
| Intel Quick Sync (through Media Foundation) | Supported, untested |

The encoder is picked by the GPU that drives the streamed display: AMF on AMD, NVENC directly on
NVIDIA (P1 preset, ultra-low-latency tuning, no frame hold-back), the GPU's Media Foundation
hardware encoder otherwise and as the fallback. `AETHER_ENCODER=amf`, `=nvenc` or `=mf` forces one. On a laptop with two GPUs, the display's GPU encodes: for
the NVIDIA GPU, set the laptop to its discrete-GPU (MUX) mode.

## Measured
iPad Pro 13" M4, 2752x2064 @ 120 Hz, Wi-Fi 7 LAN, Radeon RX 6800 XT host:

| Stage | Time |
|---|---|
| Capture to encoded | about 7 ms |
| Network (one way; RTT about 3 ms) | 2-3 ms |
| Decode | about 3 ms |
| Display | about 8.5 ms |
| **Capture to glass** | **about 21 ms p50** |
| Stream latency (host + network + decode, as streaming overlays count it) | about 12.5 ms |

In-game (Marvel Rivals, 140+ fps) the stream holds a steady 120 fps with encode around 6.7 ms.
Audio buffer is about 41 ms. (An older loopback-only micro-benchmark, 5.1 ms present to received
at 1440p144, is kept in PROJECT.md.)

## Features
- **Several PCs at once**: on iPad, open a new Aether window (the menu bar's File > New Window, or
  the app's icon in the Dock) and connect each window to a different PC. Each window streams on its
  own, side by side in Stage Manager or Windowed Apps, with its own pointer, controls and menu
  state; the menu bar and keyboard follow the window in front. While streaming, Session > Connect To
  opens a new window already connecting to the PC you pick.
- **Bitrate**: auto-negotiated at connect from resolution x refresh (about 0.12 bits per pixel),
  doubled on LAN (cap 250 Mbit/s), or fixed from the tray. FEC is fixed at 30%. Runtime-adaptive
  bitrate and FEC are on the roadmap.
- **Pairing**: a new iPad or iPhone has to be approved on the PC (Approve / Deny prompt, with a
  six-digit code that both screens show). Devices use mutual TLS with a key kept in the Keychain, and
  they pin the PC's key: if it changes, the app refuses to connect and offers to pair again. The tray's
  Paired devices menu removes a device. Unpaired devices only see that the PC is online.
- **Windows service** (LocalSystem): UAC prompts and the lock screen work remotely.
- **Tray menu**: status, addresses, disconnect, bitrate, virtual display, paired devices, logs, service/startup,
  restart, About.
- **Session logs**: per-session JSONL performance logs in `C:\ProgramData\Aether\sessions`;
  `aether-host sessions [--last N] [--detail FILE]` summarises them.
- **Wake-on-LAN**: the host reports its MAC; tap an asleep PC or long-press > Wake PC (same network only).
- **Clipboard** (text and PNG, 32 MB cap): PC copies land on the iPad immediately and travel on via
  Universal Clipboard; iPad copies sync when you paste with ⌘V or the Paste to PC button
  (Input > Share Clipboard with PC).
- **Ctrl+Alt+Del** via SendSAS. The service enables the Software Secure Attention Sequence policy
  for services at install and restores it at uninstall.
- **Input**: pointer lock with raw relative trackpad/mouse and a Pointer Speed setting, touch,
  peripheral bubbles, ⌘ mapped to Ctrl on the PC by default.
- **Latency HUD**: a pill with 5-second averages, plus a detail panel with a rating.

### Shortcuts while streaming
| Keys | Action |
|---|---|
| ⌥⌘C | Controls |
| ⌥⌘O | Show the ⋯ button (it hides 5 s after use and only this brings it back; drag it anywhere, it stays put) |
| ⌥⌘I | Statistics panel |
| ⌥⌘H | Latency pill |
| ⌥⌘P | Capture / release pointer |
| ⌥⌘F | Show / hide the iPad menu bar (sessions start in Full Screen) |
| ⌥⌘W | Disconnect |
| ⌥⌘⌫ | Ctrl+Alt+Del |

Hold ⌘ alone for the list. (⌘⎋ belongs to iPadOS Game Mode.)

## Install
**Windows host.** Download `Aether-Setup-0.1.0.exe` from the
[Releases](https://github.com/E5N97/aether/releases) page. The animated installer sets up the
service, a firewall rule (private networks, UDP 9777), a Start menu entry and an Apps & Features
uninstaller, and shows the PC's addresses at the end. It is unsigned for now, so SmartScreen warns.
Quit in the tray stops the service until the next restart; opening Aether from the Start menu
starts it again (one UAC prompt).
For a virtual display, install the Zako VDD separately (the installer links to it; it is not
bundled because its releases are test-signed only).

**iPad / iPhone.** The app is not published on Releases (it will ship through the App Store). On first launch allow Local Network,
then add the PC by its LAN or Tailscale address (the app learns the others). The first connection
asks for approval on the PC: check that the codes match, then Approve. To avoid paste prompts
for Ctrl+V when ⌘ isn't swapped: Settings > Aether > Paste from Other Apps > Allow.

## Build from source
Windows host:
```powershell
cargo build --release
.\target\release\aether-host.exe                       # serve display 0 from the tray
.\target\release\aether-host.exe serve -d 0            # same, in a console
.\target\release\aether-host.exe probe <address>       # is a host online?
.\target\release\aether-host.exe recv 127.0.0.1:9777   # test receiver (--loss 2 --burst 3 simulates Wi-Fi)
.\target\release\aether-host.exe bench -d 0            # local capture+encode latency
.\target\release\aether-host.exe sessions --last 5     # recent session performance
host\installer\build.ps1                               # Aether-Setup-0.1.0.exe
cargo test
```
iPad client (Mac, from the repo root):
```sh
brew install xcodegen rustup && rustup default stable
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
client/core/build-ios.sh                    # AetherCore.xcframework
cd client/iPadOS && xcodegen && open Aether.xcodeproj
client/iPadOS/make-ipa.sh <dir>             # unsigned Release IPA for sideloading
```

## Repository
`protocol/` (header, Reed-Solomon FEC, packetizer, reassembler, protobuf) · `host/core`,
`host/windows`, `host/cli`, `host/installer` · `client/core` (Rust client core with a C API) ·
`client/iPadOS` (SwiftUI app).
The name lives in `Cargo.toml` package names (`aether-*`), `client/iPadOS/project.yml`, the ALPN
`aether/1`, and `package aether.v1` in the proto.

## Roadmap
Runtime-adaptive bitrate and FEC · auto-reconnect when
the host restarts · macOS host (NSPasteboard clipboard etc.) · code signing.
