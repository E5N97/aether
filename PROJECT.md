# Aether — Native Ultra-Low-Latency Remote Desktop for iPadOS

> **Aether**: the clear upper air of the ancient sky. It's weightless and invisible, and there's nothing between you and your computer.

## 0. North star

**A remote desktop that feels like the iPad *is* the computer, wrapped in native Liquid Glass.**
The remote desktop goes edge to edge. The UI is a few glass controls that float over it,
morph between states, and disappear when you don't need them. It uses the full
M4 iPad Pro 13": 120 Hz ProMotion, Tandem OLED XDR, hardware AV1/HEVC decode,
Wi-Fi 6E, Magic Keyboard, trackpad, Pencil Pro, and Stage Manager.

Two things matter equally:
1. **Feel**: latency, frame pacing, and input fidelity.
2. **Beauty**: a native Liquid Glass interface, clear and calm, with nothing extra.

## 1. Goals

- Native iPadOS 26+ app built in SwiftUI with Liquid Glass. UIKit only where input or Metal needs it. No WebView.
- Hosts: Windows 10/11 (first) and macOS 14+ (second).
- 120 fps on ProMotion, using `CAMetalDisplayLink` for frame pacing.
- Hardware encode and decode end to end. Zero CPU copies in the video hot path.
- Metal rendering from `CVMetalTextureCache`.
- Magic Keyboard, trackpad, touch, and Apple Pencil (pressure, tilt, hover, barrel roll).
- Tailscale-native: direct peer-to-peer. Identity comes from the tailnet (LocalAPI `WhoIs`) plus TLS key pinning.
- A small, clean codebase with none of the game-streaming extras.

## 2. Non-goals

Browser client · VNC/RDP as primary protocol · game-streaming extras · cloud relay by default ·
App Store first (TestFlight/sideload first) · copying GPL code (Sunshine/Moonlight are GPL: we may
*read* them for ideas, never paste).

## 3. Target hardware

- **Client**: iPad Pro 13" M4 (1 TB, 16 GB). Decodes AV1, HEVC, and H.264 in hardware, 10-bit, HDR. Tandem OLED with 1600 nits peak HDR. Wi-Fi 6E. Magic Keyboard. Pencil Pro.
- **Hosts**: Windows 10/11 with NVIDIA (NVENC), Intel (QSV), or AMD (AMF). macOS 14+ on Apple silicon or Intel.

### How Aether uses the M4

| Capability | How Aether uses it |
|---|---|
| 120 Hz ProMotion | `CAMetalDisplayLink` with `preferredFrameRateRange = 120...120` while streaming, and adaptive rate when idle (saves battery) |
| HW AV1 decode | AV1 is preferred when the host can encode it (RTX 40+, Arc, RDNA3+). It gives the best quality per bit at the same latency |
| 10-bit / XDR | HEVC Main10 + EDR `CAMetalLayer` (`wantsExtendedDynamicRangeContent`) for HDR desktops (later) |
| Native resolution | 2752×2064 native panel. Stream at native size when bandwidth allows, so text stays sharp at 1:1 |
| Stage Manager / multi-window | Each window is one session. Aether follows window resizes and the host resizes its virtual display to match |
| External display | Stream to an external monitor while the iPad is the trackpad, keyboard, and Pencil surface (later) |
| Pencil Pro | Hover preview, pressure/tilt/azimuth, barrel roll, squeeze → tool palette |
| Wi-Fi 6E | Detect the 6 GHz link and raise the bitrate ceiling |

## 4. Competitive bar

Aether must match or beat Sunshine Foundation + Moonlight / VoidLink, and Jump Desktop (Fluid).

Where we win:
- **Native Liquid Glass UI.** Competitors use ported or custom chrome.
- **Real 120 Hz desktop streaming**, tuned for text and UI, not just games.
- **The best Magic Keyboard and trackpad fidelity** on iPad: true pointer capture, every system shortcut sent to the host.
- **First-class Pencil input** to Windows Ink and macOS tablet events.
- **Tailscale-native pairing**: no relay, no port forwarding, no PIN dance.

### Honest latency definition

The spec asks for "sub-10 ms stream latency". We define it precisely so we can measure it:

- **Stream latency** = host capture timestamp → frame *submitted for present* on iPad.
  **Target: p50 < 5 ms, p95 < 8 ms at 1080p120 on a direct LAN/Tailscale path.**
  Bar to beat: the user sees **6–9 ms** today with Sunshine Foundation + VoidLink (Moonlight-style
  stats: host processing + network + decode). The HUD must report the same stages so the numbers can
  be compared directly. Frame-time consistency (p95 − p50, and dropped frames per minute) counts as much as the mean: "smoother", not just "faster".
- **Glass-to-glass** = photon on host monitor → photon on iPad. This includes scanout (≤ 8.3 ms at 120 Hz) and host display pipeline.
  **Target: p50 < 20 ms**, measured with a photodiode or 240 fps+ camera.

The budget in §9 adds up to ~13–19 ms glass-to-glass. Both numbers are reported, and neither is passed off as the other.

## 5. Architecture

```
Host:   Capture (GPU) ─► HW Encoder (slices) ─► Packetize + FEC ─► QUIC DATAGRAM ─┐
                                                                               │  Tailscale (WireGuard, direct)
iPad:   ProMotion ◄─ Metal draw ◄─ CVMetalTextureCache ◄─ VideoToolbox ◄─ Reassemble ◄┘

iPad:   Keyboard / Trackpad / Touch / Pencil ─► Input encoder ─► reliable QUIC stream ─► Host injection
```

Principles:
- Video goes on unreliable QUIC datagrams. Input, clipboard, and control go on reliable streams.
- **No jitter buffer.** A lost packet must never delay a newer frame. Newest frame wins.
- FEC (Reed–Solomon per frame) instead of retransmission. Request a keyframe or a reference-frame invalidation on unrecoverable loss.
- Drop frames rather than buffer them. Lower the resolution or bitrate before adding latency.
- Direct Tailscale paths only by default. If the path is DERP-relayed, show it clearly in the HUD and lower quality.

## 6. Liquid Glass design system (the main goal)

Built on iPadOS 26 SwiftUI glass APIs: `.glassEffect(_:in:)`, `GlassEffectContainer`,
`.glassEffectID(_:in:)` for morphing, `.buttonStyle(.glass / .glassProminent)`,
`.backgroundExtensionEffect()`, and the system toolbars/sidebars, which become glass automatically.

### Principles
1. **Content first.** While streaming, the desktop fills the whole screen. Glass appears only on demand and never sits on top of the content permanently.
2. **One control surface.** A single small glass **Orb** floats at the edge. You can drag it to any corner and it snaps there. Tap it and it *morphs* (shared `glassEffectID`) into the **Control Bar**. Nothing else floats.
3. **Glass is for controls, never for content.** No glass on top of glass. Use the system tint sparingly and only for the primary action.
4. **Motion has meaning.** Morph, don't pop. Use spring animations, and respect Reduce Motion and Reduce Transparency (glass falls back to solid materials).
5. **Every control is reachable by keyboard.** A configurable "escape chord" (default ⌘⎋) summons the Control Bar without sending keys to the host.

### Screens
- **Library (home).** `NavigationSplitView`: a glass sidebar lists tailnet devices (online state, OS icon, direct/DERP badge). Detail is a grid of **host cards**: a live blurred thumbnail of the host's last frame behind a glass label. One tap connects. A card zooms into the session (matched geometry → full screen).
- **Session.** Full-bleed Metal view. The Orb sits in one corner.
  - **Control Bar** (morphs from the Orb): Display picker · Input mode (Trackpad / Touch / Pencil) · Keyboard · Clipboard · Quality · HUD toggle · Disconnect.
  - **Latency HUD**: a tiny glass capsule showing `8.7 ms · 120 fps · AV1 · direct`. Tap to expand into per-stage p50/p95 sparklines.
- **Pairing.** A sheet: "Install Aether Host on your PC" → the host appears automatically over Tailscale → confirm the matching 4-emoji fingerprint on both screens. No codes to type.
- **Settings.** A standard grouped `Form`. It's boring on purpose.

### Input feel
- **Trackpad**: pointer lock (`prefersPointerLocked`) streams raw deltas with host-side acceleration. Without lock, absolute positioning. Two-finger scroll sends high-resolution, pixel-precise wheel deltas with momentum.
- **Keyboard**: `pressesBegan/Ended` with `UIKey.keyCode` (HID usage) is sent straight to scancodes. Capture ⌘-Tab, ⌘-Space, and Globe shortcuts where iPadOS allows. Hardware Esc on the Magic Keyboard.
- **Touch**: Direct mode (tap = click, long-press = right-click, two-finger pan = scroll) or Trackpad mode (the whole screen is a relative touchpad).
- **Pencil**: Windows Ink (`InjectSyntheticPointerInput` PT_PEN) and macOS tablet `CGEvent`s. Hover shows a ghost cursor.

## 7. Components

### 7.1 Host core (Rust) — `host/core`
Session lifecycle · capture/encode orchestration · Quinn QUIC server with datagram pacing ·
input dispatch · clipboard · telemetry. Rules: no blocking I/O on the async runtime
(capture and encode run on dedicated OS threads and hand off over lock-free channels), no CPU copies
in the video path, all protocol types versioned.

### 7.2 Windows host — `host/windows`
- Capture: DXGI Desktop Duplication (dirty rects, cursor sent as a separate overlay), with Windows Graphics Capture as fallback.
- Encode: **AMD AMF direct** (dev PC: Red Devil RX 6800 XT, VCN 3.0) via a hand-written binding to
  `amfrt64.dll`. The BGRA desktop goes to NV12 (BT.709 limited) through the D3D11 video processor, and the NV12 texture is wrapped as an
  AMFSurface. That's zero-copy, ULTRA_LOW_LATENCY usage, SPEED preset, CBR, VBV of one frame, no B-frames, infinite GOP, IDR only on
  request. NVENC and QuickSync backends come later behind the same interface.
- Threads: one media thread (capture → convert → encode) at MMCSS "Pro Audio" + TIME_CRITICAL,
  pinned to CCD0 of the Ryzen 9 5900X (cores share L3). D3D11 device GPU priority set to 7.
- Virtual display: an IddCx driver so we can create a display that exactly matches the iPad resolution at 120 Hz (later; can use an existing MIT/Apache IDD at first).
- Input: `SendInput` for keys and mouse, synthetic pointer injection for pen and touch.

### 7.3 macOS host — `host/macos`
ScreenCaptureKit → VideoToolbox (`kVTCompressionPropertyKey_RealTime`, low-latency rate control
`kVTVideoEncoderSpecification_EnableLowLatencyRateControl`) with IOSurface throughout.
Input via `CGEvent`. `CGVirtualDisplay` for virtual displays. Expect higher capture overhead than Windows.

### 7.4 iPadOS client (Swift) — `client/iPadOS`
- **Transport** (decided in M2): the Rust **client core** (`client/core`, Quinn) linked as `AetherCore.xcframework` through a small C API. It runs the same reassembly + Reed–Solomon code the protocol tests cover, with BBR and buffer tuning identical to the host, so the iPad never runs an untested reimplementation. Network.framework QUIC was the original plan; it hides congestion control and datagram tuning, so it was dropped. The core's network thread (QoS user-interactive) decodes each access unit synchronously as it completes, with no queue between socket and decoder.
- **Decode**: `VTDecompressionSession` with hardware required, `kVTDecodeFrame_EnableAsynchronousDecompression` off (we want lowest latency, not throughput), and real-time hint.
- **Render**: **Metal 4** on device (`MTL4CommandQueue`, one reusable command buffer + allocator, argument table, residency set, `MTL4Compiler` pipeline, commit feedback). The iOS Simulator has no Metal 4, so a minimal Metal 3 backend exists only for simulator testing. The decoded `CVPixelBuffer` goes to `CVMetalTextureCache` → one YUV→RGB render pass (aspect-fit) → present immediately; a newer frame replaces a waiting one. `drawable.presentedTime` timestamps the real on-glass moment for the HUD. *Not* `AVSampleBufferDisplayLayer` for the primary path, because it has its own timing queue that we can't fully control. Keep it only as a fallback.
- **ProMotion**: `CADisableMinimumFrameDurationOnPhone` in Info.plist (harmless on iPad) and a 120 Hz frame-rate range on the display link.
- **Input**: see §6. Controllers via GameController (later).
- **Telemetry**: per-stage timings, p50/p95, shown in the HUD.

## 8. Wire protocol

### 8.1 Transport
- QUIC (Quinn on both ends), TLS 1.3, ALPN `aether/1`.
- Self-signed certs. Each side pins the other's SPKI hash after pairing. The tailnet identity (`WhoIs` on the host) is checked on every connect.
- Streams: one bidirectional **control** stream (protobuf, length-prefixed), one **input** stream, and audio (later). Video uses QUIC **DATAGRAM** frames.

### 8.2 Video datagram header (v1, 32 bytes, big-endian)

| Off | Type | Field | Notes |
|---|---|---|---|
| 0 | u8 | version | `1` |
| 1 | u8 | flags | bit0 keyframe · bit1 FEC present · bits2-3 codec (0 H.264, 1 HEVC, 2 AV1) · bit4 HDR · bits5-7 reserved |
| 2 | u16 | stream_id | display / session stream |
| 4 | u32 | frame_id | monotonic, wraps |
| 8 | u16 | shard_index | `< data_shards` = data, otherwise parity |
| 10 | u16 | data_shards | number of data shards in the frame |
| 12 | u16 | parity_shards | 0 if no FEC |
| 14 | u16 | payload_len | real bytes in this shard (parity/last shard is padded) |
| 16 | u64 | capture_ts_us | host monotonic clock |
| 24 | u64 | encode_ts_us | host monotonic clock |
| 32 | u8[] | payload | |

**Changes from the original spec draft, and why:**
- `packet_count` became `data_shards` + `parity_shards`. FEC can't work unless the receiver knows the block shape.
- `payload_len` shrank from u32 to u16. A datagram can never exceed 64 KB, and the 2 bytes saved pay for `parity_shards`.

**Shard size**: Tailscale's tunnel MTU is 1280. After inner IP/UDP, QUIC short header, AEAD tag, and DATAGRAM framing, about 1200 B is left. Subtract the 32 B header and roughly **1150–1180 B of payload per shard** remains. The real value is computed at runtime from `Connection::max_datagram_size()` and never hard-coded.

**Rules**: every datagram is self-contained. The receiver tolerates reordering and loss. When a newer frame completes, every older incomplete frame is dropped. VideoToolbox decodes whole access units, so "never wait for a complete frame" means **never wait for an *older* frame, and decode the moment a frame becomes recoverable** (data shards, or data plus parity, are enough). It does not mean partial-frame decoding.

### 8.3 Control messages (protobuf) — `protocol/proto/aether.proto`
`Hello`, `PairRequest`, `PairResponse`, `SessionStart`, `VideoConfig`, `KeyframeRequest`,
`InputEvent`, `ClipboardUpdate`, `AudioConfig`, `StatsReport`, `Disconnect`.
Each message is wrapped in an `Envelope` that carries `protocol_version`.

### 8.4 Input events
Key down/up (HID usage + modifiers + optional text) · pointer move (absolute/relative), buttons,
high-res scroll · touch begin/move/end with pressure, tilt, and radius · pencil hover, pressure, tilt,
azimuth, barrel roll · gamepad state.

## 9. Latency budget (1080p120)

| Stage | Budget |
|---|---|
| Capture | 1–2 ms |
| Encode | 2–4 ms |
| Network | 0.5–2 ms |
| Decode | 1–2 ms |
| Metal draw | 0.5–1 ms |
| Display scanout | ≤ 8.3 ms |

Rules: no queue between decode and draw (one "latest frame" slot that gets overwritten). Never block on
vsync before submitting. Instrument every stage. Report p50 and p95. Validate with a photodiode or high-speed camera.

### Measured (M1, 2026-12-15, dev PC: RX 6800 XT + Ryzen 9 5900X, QUIC loopback, 10 s, 1,329 frames)

| 2560×1440 @ 144 Hz, H.264 CBR 60 Mbit/s, FEC 10% | p50 | p95 | p99 |
|---|---|---|---|
| DWM present → NV12 converted | 0.15 ms | 2.0 ms | 3.9 ms |
| converted → AMF encoded (VCN 3.0) | 4.7 ms | 4.8 ms | 4.9 ms |
| encoded → reassembled at receiver (packetize, FEC, QUIC, loopback) | 0.28 ms | 0.43 ms | 0.69 ms |
| **present → received** | **5.24 ms** | **5.90 ms** | 8.49 ms |

**HEVC vs H.264 on VCN 3.0** (same content, 60 Mbit/s): HEVC converted→encoded p50 4.56 ms vs 4.76 ms,
present→received 5.08 / 6.21 ms (p50/p95). HEVC is the default. It's faster and better quality per bit. The stream
is 1 IDR followed by P-frames only (infinite GOP verified with ffprobe).

**FEC vs simulated Wi-Fi loss** (Gilbert–Elliott bursty loss at the receiver, 6 s runs; "dropped" = frames that could not be recovered):

| FEC | random 1% | Wi-Fi 2%, bursts of 3 | bad 5%, bursts of 6 |
|---|---|---|---|
| none | 187 dropped | 151 | 200 |
| 10% | 1 | 49 | 112 |
| 20% | 0 | 18–30 | 70–90 |
| 20% + min 8 parity | – | 10 | 59 |
| **30% + min 4 parity (default)** | 0 | **5** | 44 |

FEC costs about 0.1–0.2 ms p50. Proportional FEC alone fails on bursts because small P-frames get one parity shard, so the
minimum-parity floor matters. On bad links, the remaining drops come from the IDR-request cycle, not from missing parity. Next:
(1) adaptive FEC driven by client `StatsReport` loss and burst figures, (2) recovering with LTR/reference invalidation instead of a full IDR,
(3) adaptive bitrate.

Encode time scales with pixel count, so expect about 3.3 ms at 1920×1440 (iPad 4:3) and about 2.6 ms at 1080p. Polling
`QueryOutput` measured the same as the blocking mode, so blocking is the default. No frames were lost. Every frame
completed from data shards alone, and parity was never needed on loopback.

### iPad latency HUD: what it measures
Host and iPad clocks differ, so the HUD adds pieces each measured on one clock: capture→encoded (host),
½ QUIC RTT (network), arrival→decoded and decoded→on-glass (`presentedTime`, iPad). It excludes the
panel's own scan-out and pixel response; a photodiode test replaces the estimate later.

## 10. Milestones

| M | Scope | Where |
|---|---|---|
| **M0** | Repo, protocol crate (header, reassembly, FEC) with tests, `.proto`, client skeleton | Windows ✅ |
| **M1** | Windows host: DXGI capture → NVENC H.264 → QUIC datagrams. CLI loopback receiver that decodes and saves frames | Windows |
| **M2** | iPad: QUIC connect → VideoToolbox → Metal 4 at 120 Hz. Latency HUD. **First pixels on the iPad** | Mac ✅ simulator streams from the PC over Tailscale; device run pending |
| **M3** | Input: keyboard, trackpad pointer lock, touch modes. Clipboard | Windows (host) + Mac (client) |
| **M4** | Liquid Glass polish: Library, Orb → Control Bar morph, pairing over Tailscale | Mac |
| **M5** | HEVC/AV1, 1440p/native-res, multi-monitor, reconnect without dropping the session | both |
| Later | Pencil Pro, audio, file drag-drop, virtual displays (IDD), HDR/EDR, controllers, macOS host, multi-window | |

**Work split**: everything in Rust (protocol, host core, Windows host, test tools) is built and tested on this Windows PC.
Swift is *written* here, but building and running it needs Xcode on the MacBook Air. Every Swift
change is batched so one Mac session can build, fix, and install it. The Swift header parser is
checked against the same golden test vector as the Rust one (`protocol/testdata/`).

## 11. Repository layout

```
aether/
├── PROJECT.md · README.md
├── docs/            architecture.md · protocol.md · latency-budget.md
├── protocol/        Rust crate `aether-protocol` + proto/aether.proto + testdata/
├── host/
│   ├── core/        session, QUIC server, pacing (Rust)
│   ├── windows/     DXGI + NVENC/QSV/AMF + SendInput
│   ├── macos/       ScreenCaptureKit + VideoToolbox + CGEvent
│   └── cli/         aether-host binary + test receiver (on client/core)
├── client/core/     Rust client core + C API → AetherCore.xcframework (build-ios.sh)
└── client/iPadOS/   project.yml (XcodeGen) + App/ Transport/ Decode/ Render/ Input/ Telemetry/ UI/ + make-ipa.sh
```
(`vendor/glass` from the original draft was removed. Nothing there was licensed for inclusion.)
