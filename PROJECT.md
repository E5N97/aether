# Aether — Native Ultra-Low-Latency Remote Desktop for iPad and iPhone

> **Aether**: the clear upper air of the ancient sky. It's weightless and invisible, and there's nothing between you and your computer.
>
> **Zephyr**: the light west wind. The app for iPad and iPhone.

**Names.** Aether is the project and the host on the computer; Zephyr is the iPad and iPhone app (called Aether up to 1.0.15). Only what people
see changed: the Xcode project, Swift module, bundle identifier, Keychain entries, ALPN and Bonjour type keep `aether`, so existing installs, pairings and older versions go on working.

## 0. North star

**A remote desktop that feels like the iPad *is* the computer, wrapped in native Liquid Glass.**
The remote desktop goes edge to edge. The UI is a few glass controls that float over it,
morph between states, and disappear when you don't need them. It uses the full
M4 iPad Pro 13": 120 Hz ProMotion, Tandem OLED XDR, hardware HEVC decode,
Wi-Fi 7, Magic Keyboard, trackpad, and Stage Manager.

Two things matter equally:
1. **Feel**: latency, frame pacing, and input fidelity.
2. **Beauty**: a native Liquid Glass interface, clear and calm, with nothing extra.

## 1. Goals

- Native iPadOS 26+ app built in SwiftUI with Liquid Glass. UIKit only where input or rendering needs it. No WebView.
- Hosts: Windows 10/11 (shipping) and macOS 14+ on Apple silicon (preview). Clients: iPad Pro (primary) and iPhone.
- 120 fps on ProMotion.
- Hardware encode and decode end to end. Zero CPU copies in the video hot path.
- Default renderer: **Air Protocol** (`AVSampleBufferDisplayLayer`, hardware overlay path). Metal (from `CVMetalTextureCache`) is the fallback.
- Magic Keyboard, trackpad, touch and Apple Pencil fidelity.
- Direct peer-to-peer: LAN when both devices share a network, Tailscale otherwise. Devices must be paired: the PC approves each new device once (§8.1), and each device pins the PC's key.
- A small, clean codebase with none of the game-streaming extras.

## 2. Non-goals

Browser client · VNC/RDP as primary protocol · game-streaming extras · cloud relay by default ·
copying GPL code (Sunshine/Moonlight are GPL: we may
*read* them for ideas, never paste).

## 3. Target hardware

- **Client**: iPad Pro 13" M4 (1 TB, 16 GB). Hardware HEVC/H.264 decode, 10-bit, HDR. Tandem OLED. Wi-Fi 7. Magic Keyboard. iPhone is also supported.
- **Hosts**: Windows 10/11 with AMD (AMF): supported and tested. NVIDIA (direct NVENC): supported, tested on an RTX 3070 laptop. Intel and others (Windows hardware encoder via Media Foundation): supported, untested. macOS 14+ on Apple silicon (VideoToolbox): preview, tested on an M3 MacBook Air.

### How Zephyr uses the M4

| Capability | How Zephyr uses it |
|---|---|
| 120 Hz ProMotion | Streams at the panel's refresh rate; the Metal renderer paces with `CAMetalDisplayLink` (`preferredFrameRateRange = 120...120`) |
| HW HEVC decode | HEVC is the current codec. AV1 is a future option once a host encoder supports it |
| 10-bit / XDR | HEVC Main10 + EDR for HDR desktops (later) |
| Native resolution | 2752×2064 native panel. Streamed at native size so text stays sharp at 1:1; a per-device virtual display (Zako VDD) matches it on the host |
| Stage Manager / multi-window | Each Zephyr window streams its own PC, side by side |
| Wi-Fi 6E/7 | LAN streams get double the auto-negotiated bitrate (cap 250 Mbit/s) |

## 4. Competitive bar

Aether aims to match or beat Sunshine + Moonlight / VoidLink and Jump Desktop (Fluid).

Where we win:
- **Native Liquid Glass UI.** Competitors use ported or custom chrome.
- **Real 120 Hz desktop streaming**, tuned for text and UI, not just games.
- **Magic Keyboard and trackpad fidelity** on iPad: true pointer capture, system shortcuts sent to the host.
- **No cloud account or relay; explicit device approval**: LAN first, Tailscale otherwise; add a computer found on the network or by address, approve it once there with a six-digit code.

### Honest latency definition

We define latency precisely so we can measure it:

- **Stream latency** = host capture → encode → network → decode (what streaming overlays usually count).
  Measured **≈ 12.5 ms** at 2752×2064@120 on Wi-Fi 7 LAN (§9). The HUD reports the same stages so numbers compare directly.
  Frame-time consistency (p95 − p50, dropped frames per minute) counts as much as the mean: "smoother", not just "faster".
- **Capture to display** adds the display stage. Measured **≈ 21 ms p50**. It excludes panel response; a photodiode test would replace the estimate.
- True **glass-to-glass** (photon on host monitor → photon on iPad) adds host scanout and panel response; it needs a photodiode or 240 fps+ camera. Neither number is passed off as the other.

## 5. Architecture

```
Host:   Capture (GPU) ─► HW Encoder ─► Packetize + FEC ─► QUIC DATAGRAM ─┐
                                                                          │  LAN or Tailscale
iPad:   Air Protocol (or Metal) ◄─ VideoToolbox ◄─ Reassemble ◄───────────┘

iPad:   Keyboard / Trackpad / Touch ─► Input encoder ─► reliable QUIC stream ─► Host injection
```

Principles:
- Video and audio go on unreliable QUIC datagrams. Input, clipboard, and control go on reliable streams. Files have a connection of their own (§8.5).
- **No jitter buffer for video.** A lost packet must never delay a newer frame. Newest frame wins. (Audio keeps a small reserve that follows the network.)
- FEC (Reed–Solomon per frame) instead of retransmission. Request a keyframe on unrecoverable loss.
- Drop frames rather than buffer them.
- LAN path preferred when on the same network, Tailscale otherwise. Sockets are marked real-time (`NET_SERVICE_TYPE_VI` on Apple, DSCP EF on Windows). BBR congestion control.

## 6. Liquid Glass design system (the main goal)

Built on iPadOS 26 SwiftUI glass APIs: `.glassEffect(_:in:)`, `GlassEffectContainer`,
`.glassEffectID(_:in:)` for morphing, `.buttonStyle(.glass / .glassProminent)`, and the system toolbars/sidebars.

### Principles
1. **Content first.** While streaming, the desktop fills the whole screen. Glass appears only on demand.
2. **Two cards at the edge.** One holds the computer's shortcuts, the other the controls, the same on iPad and iPhone. At rest only a sliver of each shows. Only the latency pill and peripheral bubbles float besides.
3. **Glass is for controls, never for content.** No glass on top of glass.
4. **Motion has meaning.** Morph, don't pop. Spring animations; respect Reduce Motion and Reduce Transparency.
5. **Every control is reachable by keyboard.** ⌥⌘C pulls out the controls without sending keys to the host (⌘⎋ belongs to iPadOS Game Mode).

### Screens
- **Library (home).** Computers on black, the last one used leading, each with its last screen (kept on the device only) and online state (the app probes each host; tap an asleep PC to wake it). Computers on the local network appear by themselves (Bonjour, `_aether._udp`); or add one by its LAN or Tailscale address. The app learns its other addresses.
- **Session.** Full-bleed video, with two slivers at the right edge (or the left, in Settings) that slide up and down.
  - **Shortcuts card:** Start, app switcher, Task Manager, lock, Ctrl+Alt+Del and more; a Mac gets its own.
  - **Controls card:** keyboard, touch, files, statistics, paste, pointer, disconnect.
  - **Latency HUD**: a glass pill with 5-second averages (an AIR badge when the Air Protocol renderer is active); the statistics panel adds per-stage detail and a rating.
- **Pairing.** The first connection from a device opens an Approve / Deny prompt on the PC. The iPad shows a six-digit code that the prompt also shows; matching codes mean nobody sits between them. The tray's Paired devices menu removes a device. If a paired PC later answers with another key, the session card says so and offers Pair Again; the library marks the host "Not trusted". (Discovery over a tailnet is still a goal.)
- **Settings.** A standard grouped `Form`: accent colour, Touch, Pointer Speed, Share Clipboard, Keyboard Opens for Text Fields, Hold to Right-Click (Pencil, on a Mac), Connect When Zephyr Opens, Renderer, Show Screen Previews.
- **Siri and Shortcuts.** App Intents to connect to a computer or wake one.

### Shortcuts while streaming
⌘ maps to Ctrl on the PC by default. ⌥⌘C controls card · ⌥⌘O shortcuts card · ⌥⌘F iPad menu bar · ⌥⌘I statistics panel · ⌥⌘H latency pill · ⌥⌘P capture/release pointer ·
⌥⌘W disconnect · ⌥⌘⌫ Ctrl+Alt+Del. Hold ⌘ alone for the list.

### Input feel
- **Trackpad / mouse**: pointer lock (`prefersPointerLocked`) streams raw relative deltas through Windows acceleration, with a Pointer Speed setting. Without lock, absolute positioning. No lock and the iPad's own pointer while connecting or after the PC drops. Two-finger scroll sends pixel-precise wheel deltas.
- **Keyboard**: `pressesBegan/Ended` with `UIKey.keyCode` (HID usage) is sent straight to scancodes. System shortcuts are captured where iPadOS allows.
- **Touch**: Direct mode (tap = click, long-press = right-click) or Trackpad mode. Two fingers scroll, tap for a right click or pinch to zoom; three switch desktops and show all windows.
- **On-screen keyboard**: text is sent as characters, so the computer's layout doesn't matter, with an extra row for esc, tab, modifiers, arrows and F1–F12. After a tap the host says whether a text field has the focus (UI Automation / Accessibility), and the keyboard opens or closes to match.
- **Pencil**: a real pen with pressure, tilt, hover and barrel roll: Windows Ink via `InjectSyntheticPointerInput`, tablet `CGEvent`s on macOS. The resting hand is ignored while the Pencil is in use. A squeeze is a right click; so is holding the tip still, by Windows itself or, on a Mac, by the app, which then waits with the touch until it moves or lifts. Hosts without `HostInfo.pen` get mouse input instead.
- **Controllers**: up to four, from GameController on the device to virtual Xbox 360 controllers on Windows (ViGEmBus), with vibration back. macOS allows a virtual controller only with an Apple entitlement, so not there.

## 7. Components

### 7.1 Host core (Rust) — `host/core`
Session lifecycle · capture/encode orchestration · Quinn QUIC server with datagram pacing ·
input dispatch · clipboard · session logs · telemetry. Rules: no blocking I/O on the async runtime
(capture and encode run on dedicated OS threads and hand off over lock-free channels), no CPU copies
in the video path, all protocol types versioned.

### 7.2 Windows host — `host/windows`, `host/cli`
- Capture: DXGI Desktop Duplication; the cursor is host-drawn, always (the client never draws its own), and only while Windows shows one. While a game has hidden the cursor, absolute moves are sent as relative and the top edge doesn't release the pointer. Otherwise a second push at the top edge, after a rest there, releases it.
- Encode: **AMD AMF direct** (dev PC: Red Devil RX 6800 XT, VCN 3.0) via a hand-written binding to
  `amfrt64.dll`. The BGRA desktop goes to NV12 (BT.709 limited) through the D3D11 video processor, and the NV12 texture is wrapped as an
  AMFSurface (zero-copy). ULTRA_LOW_LATENCY usage, SPEED preset, CBR, VBV of one frame, no B-frames, infinite GOP, IDR only on
  request. Direct NVENC (NVIDIA) and Media Foundation (any other hardware encoder) sit behind the same interface.
- Threads: one media thread (capture → convert → encode) and a collector, at MMCSS "Pro Audio" + TIME_CRITICAL. Pinned to one
  L3 on CPUs with several (CCD0 of the Ryzen 9 5900X; the V-cache CCD on X3D parts), to the first 12 logical CPUs on other
  CPUs with more than 12 (as 1.0 did everywhere; measured better on a 5900HX laptop), and not at all with 12 or fewer or with
  several processor groups. `AETHER_PIN=off|auto|<mask>` overrides it. D3D11 device GPU priority set to 7. The process runs
  its GPU work in the REALTIME GPU scheduling class (`D3DKMTSetProcessSchedulingPriorityClass`; HIGH if that is refused). The
  capture/encode threads register with MMCSS as "Pro Audio" at `THREAD_PRIORITY_TIME_CRITICAL`; audio capture has its own "Pro Audio" thread.
- Virtual display (optional): Zako VDD v0.18.2 (MIT, test-signed), a per-device display matching the iPad's resolution and
  refresh, bundled in the installer. Setup checks the zip's SHA-256 and the certificate's thumbprint before anything is
  extracted or trusted, records what it adds in `HKLM\SOFTWARE\Aether\VirtualDisplay` (admin-only), and the opt-in
  uninstall removes only that, keeping anything another app may still use.
- Audio: WASAPI loopback → 5 ms PCM frames.
- Input: `SendInput` for keys and mouse; Ctrl+Alt+Del via `SendSAS`. The service enables the Software SAS policy for services at install and restores it at uninstall.
- Clipboard: text and PNG, two-way, 32 MB cap.
- Service: runs as LocalSystem so UAC prompts and the lock screen are reachable remotely. Tray menu: status, addresses, disconnect, bitrate, virtual display, file transfer, silent speakers, lock on disconnect, paired devices, logs, service/startup, restart, About.
- Logs: per-session JSONL in `C:\ProgramData\Aether\sessions` (`aether-host sessions [--last N] [--detail FILE]`).
- Wake-on-LAN: the host reports its MAC; same network only.
- Installer: `host/installer` (`build.ps1`) builds `Aether-Setup-<version>.exe`: service, firewall rule (private networks, UDP 9777), Start menu entry, Apps & Features uninstaller. Unsigned so far, so SmartScreen warns; `.github/workflows/release.yml` can build it on GitHub, and has a signing step that stays off until there is a certificate. The Start menu entry (`Aether.exe --about`) restarts the service if Quit stopped it. Icons (`host/cli/assets/make-icons.ps1`) are cut from `host/assets/aether-1024.png`, zoomed in for tray sizes.

### 7.3 macOS host — `host/macos` (preview)
Swift (`native/`) behind a small C API, driven by the same Rust core and CLI as Windows. ScreenCaptureKit → VideoToolbox HEVC
(`kVTCompressionPropertyKey_RealTime`, low-latency rate control `kVTVideoEncoderSpecification_EnableLowLatencyRateControl`).
Picture ▸ Balanced scales frames to 75% of the pixels before encoding. Input via `CGEvent`, with trackpad scrolling as real gesture phases;
clipboard via `NSPasteboard`; a HiDPI `CGVirtualDisplay` at the device's size. A menu bar app
that needs Screen Recording and Accessibility. About 29 ms end to end over Tailscale on an M3 MacBook Air. Not notarized yet.
It signs in at the lock screen since 1.0.18, but can't reach the login window after a restart or logging out. Built with `host/macos/app/build-app.sh`, packaged with `make-dmg.sh`.

### 7.4 Zephyr, the iPad / iPhone app (Swift)
Its code is in a private repo of its own; this is how it uses the protocol.

- **Transport**: the Rust **client core** (`client/core`, Quinn) linked as `AetherCore.xcframework` through a small C API. It runs the same reassembly + Reed–Solomon code the protocol tests cover, with BBR and buffer tuning identical to the host. Network.framework QUIC was dropped because it hides congestion control and datagram tuning. The core's network thread (QoS user-interactive) decodes each access unit synchronously as it completes, with no queue between socket and decoder.
- **Decode**: `VTDecompressionSession` with hardware required, asynchronous decompression off, real-time hint.
- **Render (default): Air Protocol.** Decoded buffers are enqueued on an `AVSampleBufferDisplayLayer` (hardware overlay path, `VideoLayerRenderer`). The latency pill shows an AIR badge. Select the renderer in Settings ▸ Renderer.
- **Render (fallback): Metal.** `MTL4CommandQueue` on device (Metal 3 in the simulator): `CVPixelBuffer` → `CVMetalTextureCache` → one YUV→RGB pass (aspect-fit) → present immediately; a newer frame replaces a waiting one. `drawable.presentedTime` timestamps the on-glass moment for the HUD.
- **ProMotion**: `CADisableMinimumFrameDurationOnPhone` in Info.plist and a 120 Hz frame-rate range.
- **Audio**: playback of the 5 ms PCM frames from a buffer that follows the network: little on a steady one, up to 100 ms.
- **Input**: see §6. Peripheral bubbles show connected keyboard/pointer devices. Controllers via GameController.
- **Clipboard**: PC copies land on the iPad immediately and travel on via Universal Clipboard; iPad copies sync when you paste with ⌘V or a paste button (Settings ▸ Share Clipboard). Settings ▸ Zephyr ▸ Paste from Other Apps ▸ Allow avoids paste prompts for Ctrl+V.
- **Telemetry**: per-stage timings and 5-second averages shown in the HUD.
- **Distribution**: the App Store (not there yet). GitHub Releases carry the hosts only. `make-ipa.sh` builds an unsigned IPA for development devices. Allow Local Network on first launch.

## 8. Wire protocol

### 8.1 Transport
- QUIC (Quinn on both ends), TLS 1.3, ALPN `aether/1`, BBR congestion control. Default port UDP 9777, dual-stack IPv6/IPv4.
- **Identities.** The host keeps a P-256 key in `host-key.der` in its data directory and issues itself a self-signed certificate from it at every start. Each device makes its own key on first launch and keeps it in the Keychain (`AfterFirstUnlockThisDeviceOnly`), then presents it as a client certificate (mutual TLS). Both sides are identified by the **SHA-256 of their public key (SPKI)**, so a re-issued certificate keeps its fingerprint.
- **Who may connect.** The host offers client authentication but does not require it at the TLS level, so an unpaired or old device still completes the handshake. It then checks the device's fingerprint against `paired-devices.json`. Unknown devices get only a probe answer with the PC's name (no addresses, MACs, displays or OS). A session request from one starts pairing: `PairResponse{pending}` goes to the device, and the PC shows the prompt (one at a time; 2-minute timeout; a denied device waits 30 s before it may ask again). On approval the device is added and gets `PairResponse{accepted}`, then `VideoConfig`. An unknown device never takes over a running session. A device without a key, such as the 0.1.0 app, is refused with "update the app".
- **Pairing code.** Six digits from a SHA-256 over both SPKI hashes, as each side saw them in the handshake, and a fresh 32-byte number from each side. The host first sends a hash of its number and both keys, then gets the device's number, then sends its own (`host/core/src/pairing.rs`). So nobody can pick keys or numbers for certain digits: someone in the middle has one blind guess in a million. Up to 1.0.17 the code came from the two keys alone. Since 1.0.18 neither side pairs that way; devices paired earlier stay paired.
- **Host pinning.** After the first session the device saves the host's fingerprint per saved host. Every later connection and probe insists on it. A mismatch fails the handshake before anything is sent: `AETHER_EVENT_HOST_CHANGED` for a session, -2 from `aether_probe`. The first connection to a host is trust-on-first-use, confirmed by the code when the PC asks for approval.
- **Files.** For the service and elevated hosts, `%ProgramData%\Aether` gets a protected DACL: SYSTEM and Administrators have full control, Users can read. The key and device list are SYSTEM and Administrators only. The host reads them only from its own data directory, never from a fallback, so a standard user can't plant a device list. A host running as a standard user keeps its own key and list in `%LOCALAPPDATA%\Aether`, so devices see a different identity there. `AETHER_DATA_DIR` overrides the folder, for test hosts.
- **Not yet**: the tailnet `WhoIs` check.
- Streams: reliable streams for control (protobuf, length-prefixed), input and clipboard. Video and audio use QUIC **DATAGRAM** frames.
- Bitrate: **auto-negotiated** at connect from resolution × refresh (≈ 0.12 bits per pixel), doubled on LAN (cap 250 Mbit/s), or set from the tray. That is the session's **maximum**: the host's adaptive controller (`host/core/src/adapt.rs`) lowers it by 15–30% within a fraction of a second when the send queue, RTT or loss says the link can't keep up, and climbs back once it has been clear for 2 s (never below a fifth of the maximum). FEC adapts too: 10% on a clean link, raised at once on loss or unrecovered frames, lowered step by step afterwards. The encoder changes rate between frames with no restart or keyframe. `AETHER_ADAPTIVE=off` keeps both fixed.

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
Newer ones: `HostInfo`, `SecureAttention` (Ctrl+Alt+Del), `TextFocus`, and the file messages of §8.5.
Each message is wrapped in an `Envelope` that carries `protocol_version`. An older version ends the session on a message it doesn't
know, so a new feature is first announced by a field in `HostInfo` (`text_input`, `text_focus`, `files`, `pen`, `gamepads`).
(Check `aether.proto` for the current set. `PairResponse` and `HostInfo.paired` carry pairing, see §8.1; `PairRequest` is reserved.)

### 8.4 Input events
Key down/up (HID usage + modifiers + optional text) · pointer move (absolute/relative), buttons,
high-res scroll · touch begin/move/end. Pencil hover, pressure, tilt, azimuth, barrel roll · gamepad state (rumble comes back as `GamepadRumble`).

### 8.5 Files
A QUIC connection of its own, on the same port and with the same pairing, so a big file never sits in front of the picture. While something
is streaming it watches how long its packets wait and takes only what the picture leaves; otherwise it is plain BBR. Every file has its own
stream (up to four at once): `FilePut` or `FileGet`, the bytes, then `FileEnd` with the SHA-256 of the whole file. What has arrived is kept in a
`.aetherpart` file, so a transfer goes on where it stopped. The final name is given only to a complete, checked file, and never to one that
exists. A device can fetch only what was copied for it (`FilesOffer`). The Windows service does this work as the signed-in user. Folders are not sent yet.

## 9. Latency

### Measured on the real path
iPad Pro 13" M4, 2752×2064 @ 120 Hz, Wi-Fi 7 LAN, RX 6800 XT host (HEVC):

| Stage | Time |
|---|---|
| Capture → encoded | ≈ 7 ms |
| Network, one way (RTT ≈ 3 ms) | 2–3 ms |
| Decode | ≈ 3 ms |
| Display | ≈ 8.5 ms |
| **Capture to display** | **≈ 21 ms p50** |
| Stream latency (host + network + decode) | ≈ 12.5 ms |

In-game (Marvel Rivals, 140+ fps) the stream holds a steady 120 fps with encode ≈ 6.7 ms.

Rules: no queue between decode and draw (one "latest frame" slot that gets overwritten). Never block on
vsync before submitting. Instrument every stage. Report p50 and p95.

### How versions are tested

- **Every change, on GitHub** (`.github/workflows`): all tests on Windows and macOS, the installer built from that code, and the
  packages checked against the RustSec list of known holes (also every Monday). Two tests need a real GPU and are left out there:
  `live_bitrate` and `a_turned_display_comes_out_upright`.
- **Before a release, on a PC with a real GPU:** `python tools/testrig.py benchmark` shows the same moving picture five times and
  compares it with the marks (typical 12 ms, 95% under 18, 99% under 25, nothing lost, sound never more than 30 ms late) and with the
  last saved result of the same PC (`tools/benchmark-results.csv`). It stops at capture → received; decoding and showing add
  6–13 ms on the device, which makes under 25 ms in all.
- **Overnight:** `python tools/testrig.py endurance --hours 8` runs session after session, some with 2% or 5% loss, some ended
  by a device that vanishes. It fails if the host stops, keeps hold of a session, loses too much, or grows in memory, handles or windows.
- **Not covered by either:** a PC or Mac that sleeps and wakes, a device that changes networks, and the Mac host under load. Those are
  tried by hand.

### Old loopback micro-benchmark (M1, 2026-12-15, dev PC: RX 6800 XT + Ryzen 9 5900X, QUIC loopback, 10 s, 1,329 frames)

| 2560×1440 @ 144 Hz, H.264 CBR 60 Mbit/s, FEC 10% | p50 | p95 | p99 |
|---|---|---|---|
| DWM present → NV12 converted | 0.15 ms | 2.0 ms | 3.9 ms |
| converted → AMF encoded (VCN 3.0) | 4.7 ms | 4.8 ms | 4.9 ms |
| encoded → reassembled at receiver (packetize, FEC, QUIC, loopback) | 0.28 ms | 0.43 ms | 0.69 ms |
| **present → received** | **5.24 ms** | **5.90 ms** | 8.49 ms |

This is host-to-receiver on loopback only (no network, decode or display); it is not comparable to the table above.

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
minimum-parity floor matters. On bad links, the remaining drops come from the IDR-request cycle, not from missing parity. Adaptive FEC and runtime-adaptive bitrate have since shipped (1.0.8). Next:
recovering with LTR/reference invalidation instead of a full IDR.

Encode time scales with pixel count. Polling `QueryOutput` measured the same as the blocking mode, so blocking is the default.

### iPad latency HUD: what it measures
Host and iPad clocks differ, so the HUD adds pieces each measured on one clock: capture→encoded (host),
½ QUIC RTT (network), arrival→decoded and decoded→on-glass (iPad). It excludes the
panel's own scan-out and pixel response.

## 10. Milestones

| M | Scope | Status |
|---|---|---|
| **M0** | Repo, protocol crate (header, reassembly, FEC) with tests, `.proto`, client skeleton | ✅ |
| **M1** | Windows host: DXGI capture → AMF HEVC → QUIC datagrams, CLI loopback receiver | ✅ |
| **M2** | iPad: QUIC → VideoToolbox → Air Protocol / Metal, latency HUD | ✅ runs on device |
| **M3** | Input (keyboard, pointer lock, touch), clipboard, audio, Ctrl+Alt+Del, Wake-on-LAN, Windows service, installer | ✅ |
| **M4** | Liquid Glass polish (pull-out cards, HUD); library and pairing | ✅ (pairing with approval on the PC and key pinning; local discovery since 1.0.14, tailnet discovery later) |
| **M5** | NVENC / hardware-encoder fallback, runtime-adaptive bitrate and FEC, auto-reconnect when the host restarts, multi-monitor | ✅ NVENC, Media Foundation fallback, adaptive bitrate and FEC, auto-reconnect; multi-monitor planned |
| **M6** | macOS host | ✅ preview, with sign-in at the lock screen since 1.0.18; notarization and the login window later |
| **M7** | Files and photos both ways, on-screen keyboard and touch gestures, Siri and Shortcuts | ✅ |
| **M8** | Apple Pencil as a pen, game controllers on Windows | ✅ in 1.0.16 |
| Later | multi-monitor, AV1, HDR/EDR, code signing | |

**Work split**: everything in Rust (protocol, host core, Windows host, installer, test tools) is built and tested on the Windows PC.
Swift is *written* there, but building and running it needs Xcode on a Mac. The Swift header parser is
checked against the same golden test vector as the Rust one (`protocol/testdata/`).

## 11. Repository layout

```
aether/
├── PROJECT.md · README.md · CHANGELOG.md
├── protocol/        Rust crate `aether-protocol` + proto/aether.proto + testdata/
├── host/
│   ├── core/        session, QUIC server, pacing, files (Rust)
│   ├── windows/     DXGI + AMF + SendInput, clipboard, tray, audio
│   ├── cli/         aether-host binary + test receiver (on client/core)
│   ├── installer/   Aether-Setup-<version>.exe (build.ps1)
│   └── macos/       ScreenCaptureKit + VideoToolbox + CGEvent (Swift), menu bar app, DMG
└── client/core/     Rust client core + C API → AetherCore.xcframework (build-ios.sh)
```
