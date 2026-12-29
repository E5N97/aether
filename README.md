<div align="center">

<img src="docs/assets/hero.svg" width="900" alt="Aether: a blue phoenix in the wind. Your PC or Mac, on iPad and iPhone. The host for Zephyr: no cloud, no account, no relay.">

### The fastest way to put your PC on an iPad Pro.

<img src="docs/assets/icon.png" width="26" align="top" alt=""> **Aether** runs on your computer. &nbsp;<img src="docs/assets/zephyr.png" width="26" align="top" alt=""> **Zephyr** is its app for iPad and iPhone.

**≈21 ms capture to display · 120 Hz ProMotion · pixel-for-pixel on the M4's Tandem OLED · tuned to the metal on AMD Radeon**

Built for iPadOS from the first line: SwiftUI and Liquid Glass, Stage Manager windows, the iPad menu bar,
Magic Keyboard and trackpad. Not a port, not a web view, not a cross-platform shell.

[![Version 1.0.18](https://img.shields.io/badge/version-1.0.18-ec4899)](https://github.com/E5N97/aether/releases/latest)
[![Host: Windows 10/11 · macOS](https://img.shields.io/badge/host-Windows%2010%20%7C%2011%20%C2%B7%20macOS-3b82f6)](#install)
[![Client: iPadOS & iOS](https://img.shields.io/badge/client-iPadOS%20%26%20iOS-8b5cf6)](#install)
[![GPUs: AMD · NVIDIA · Intel · Apple silicon](https://img.shields.io/badge/GPUs-AMD%20%C2%B7%20NVIDIA%20%C2%B7%20Intel%20%C2%B7%20Apple%20silicon-f97316)](#gpu-support)
[![Rust + Swift](https://img.shields.io/badge/built%20with-Rust%20%2B%20Swift-6b6b6b)](#build-from-source)

**[⬇︎ Download Aether-Setup-1.0.18.exe](https://github.com/E5N97/aether/releases/latest)** · **[⬇︎ Mac host DMG](https://github.com/E5N97/aether/releases/latest)** ·
[What it does](#what-it-does) · [What's new](#whats-new) · [Install](#install) · [Shortcuts](#shortcuts-while-streaming) · [Under the hood](#under-the-hood) · [Changelog](CHANGELOG.md)

<br>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/arch-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/arch-light.svg">
  <img src="docs/assets/arch-dark.svg" width="900" alt="Aether architecture: aether-host on a Windows PC captures, encodes and streams HEVC video and audio as QUIC datagrams with forward error correction to Zephyr on iPad or iPhone; input, Face ID sign-in and clipboard return on reliable streams, over LAN or Tailscale">
</picture>

</div>

<br>

Aether is a remote desktop with one obsession: **latency**. On an iPad Pro M4 over Wi-Fi 7 it gets a
Windows PC's frame from the GPU onto the iPad's display in about **21 ms**, at the iPad's native
**2752×2064 and 120 Hz**. That is quicker than many monitors add on their own.

- **Native to iPad Pro and iPadOS.** Zephyr is a SwiftUI app in Liquid Glass. Frames decode in VideoToolbox and go
  straight to the display's hardware overlay plane through its **Air Protocol** renderer, with no
  extra copy and no compositor detour. ProMotion runs at a locked 120 Hz. Every Zephyr window can stream a
  different PC in Stage Manager, and the iPad menu bar, ⌥⌘ shortcuts, Magic Keyboard and raw trackpad
  input all work as an iPad user expects.
- **AMD optimised.** On Radeon, Aether drives **AMF** directly. It uses the ultra-low-latency usage and speed
  preset, a one-frame VBV, no B-frames and an infinite GOP, with capture, NV12 conversion and encode kept
  on the GPU, the host's GPU work in Windows' REALTIME GPU scheduling class, and its capture and encode
  threads at time-critical priority under MMCSS "Pro Audio". Encode runs in about 7 ms with capture,
  and about 6.7 ms mid-game at 140+ fps. NVIDIA gets the same treatment through direct NVENC.
- **Built for speed end to end.** It runs on QUIC with unreliable datagrams, so a late packet never stalls a
  frame. Reed-Solomon FEC repairs losses without waiting for a resend, and both FEC and bitrate adapt to
  the connection within a fraction of a second. A newest-frame-wins reassembler, BBR
  pacing and real-time socket marking keep the stream ahead. A virtual display matches the iPad
  exactly, so nothing is scaled.

No cloud, no account, no relay: your devices talk directly, on your LAN or over Tailscale.

> [!NOTE]
> **Aether is made by one developer.** The Windows and Mac hosts are free to download here. Zephyr, the
> iPad and iPhone app, will ship through the App Store. Please [report anything that goes wrong](https://github.com/E5N97/aether/issues).

## What it does

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/host-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/host-light.svg">
  <img src="docs/assets/host-dark.svg" width="900" alt="Animated cards: tuned for your GPU, a display that fits your device, past the lock screen, you approve every device, found and woken on your network, updates in a click">
</picture>
</div>

The whole list is under [Features](#features).

## What's new

### New in 1.0.17 and 1.0.18

Out now for Windows and Mac. 1.0.18 brings all of it to the Mac, and makes pairing a new device safer: the six digits are new
each time. Both Zephyr and the computer need it to pair; devices you have paired stay paired.

#### Sign in with Face ID, on Windows and Mac

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/faceid-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/faceid-light.svg">
  <img src="docs/assets/faceid-dark.svg" width="900" alt="Animation: an iPad recognises your face, the saved PIN travels encrypted to the computer, its lock screen fills in and lifts to show the desktop">
</picture>
</div>

Your computer is locked and you're on the sofa. Tap **Sign In with Face ID** in Zephyr, look at your iPad or iPhone, and the
desktop is there. Touch ID works too.

- **It stays with you.** The PIN or password is kept in that device's Keychain, where only your face opens it. It is in no backup,
  and iOS throws it away if the faces on the device change.
- **The computer keeps nothing.** Aether types it at the lock screen and nowhere else: never on the desktop, never into a UAC
  prompt. It isn't stored or logged.
- **One try per tap.** A wrong PIN is never repeated by itself, so it can't lock you out.

<table>
  <tr>
    <td width="33%" valign="top">
      <h4>👆 A real touch screen</h4>
      Windows can take your fingers as they are, up to ten: pinch, turn, long press and swipes from the edge, as on
      a Surface. No extra driver.
    </td>
    <td width="33%" valign="top">
      <h4>📱 The right size on each device</h4>
      On an iPhone the taskbar and buttons are big enough for a finger, and an iPad starts at 200%. Or choose a size
      in the app. Your monitors stay as they are.
    </td>
    <td width="33%" valign="top">
      <h4>🔓 A lock screen that shows</h4>
      Connecting to a PC that was asleep or locked turns its screen on first and goes straight to the box for the
      PIN or password. Win+L from the app now locks it.
    </td>
  </tr>
  <tr>
    <td valign="top">
      <h4>🎨 New menus</h4>
      The taskbar menu and About look like Windows 11, in your theme and accent colour. The Mac's menu bar got a menu
      to match, with the maximum bitrate and the logs.
    </td>
    <td valign="top">
      <h4>🔍 Sharper text from a Mac</h4>
      Full colour detail (HEVC 4:4:4) makes small coloured text and thin lines as crisp as on the Mac's own screen,
      for about 3 ms more.
    </td>
    <td valign="top">
      <h4>⌨️ Knows where you type</h4>
      The host tells the app where the text cursor is. Small text comes closer while you type, and what you type
      during a short dropout still arrives.
    </td>
  </tr>
</table>

### In 1.0.16 and before

<table>
  <tr>
    <td width="33%" valign="top">
      <h4>✏️ Apple Pencil</h4>
      New in 1.0.16, on Windows and Mac: a real pen, with pressure, tilt and hover in drawing apps. Squeeze a
      Pencil Pro, or hold the tip still, for a right-click.
    </td>
    <td width="33%" valign="top">
      <h4>🎮 Game controllers</h4>
      New in 1.0.16: controllers connected to the iPad or iPhone work in Windows games, up to four, with
      vibration.
    </td>
    <td width="33%" valign="top">
      <h4>✨ Updates in a click</h4>
      From 1.0.16 on, the Windows host tells you about a new version. One click downloads the installer, checks it
      and opens it.
    </td>
  </tr>
  <tr>
    <td valign="top">
      <h4>⌨️ A full on-screen keyboard</h4>
      With esc, tab, arrows, F1–F12 and Ctrl/Alt/Win. It opens when you tap a text field on the
      computer, and accents and emoji arrive as typed. Or write or dictate a whole text, then send it.
    </td>
    <td valign="top">
      <h4>📁 Files and photos</h4>
      Drop files on the desktop, or pick photos and files in the app, and they land in the
      computer's Downloads. Copy a file on the computer and save it to the iPad with one tap.
    </td>
    <td valign="top">
      <h4>🔎 Finds your computers</h4>
      Computers on your network that run Aether show up in the app by themselves: tap Add instead of typing an
      address. A new device still needs approval on the computer.
    </td>
  </tr>
  <tr>
    <td valign="top">
      <h4>🗣️ Siri and Shortcuts</h4>
      “Connect to Studio PC in Zephyr”, or wake a computer without opening the app. Zephyr can also
      connect to the last computer as soon as it opens.
    </td>
    <td valign="top">
      <h4>🪟 Several PCs at once</h4>
      Open a new Zephyr window on iPad and connect it to another PC. Each window streams on its own, side by
      side in Stage Manager. <b>Session ▸ Connect To</b> opens the new window for you.
    </td>
    <td valign="top">
      <h4>🍎 A Mac host</h4>
      Stream an Apple silicon Mac to the same app, at full Retina resolution. In preview: see
      <a href="#macos-host-preview">macOS host</a>.
    </td>
  </tr>
</table>

Everything, version by version: [CHANGELOG.md](CHANGELOG.md).

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/latency-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/latency-light.svg">
  <img src="docs/assets/latency-dark.svg" width="900" alt="Latency breakdown: about 21 ms from capture to display on a LAN, 7 ms capture and encode, 2.5 ms network, 3 ms decode, 8.5 ms display">
</picture>
</div>

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/adaptive-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/adaptive-light.svg">
  <img src="docs/assets/adaptive-dark.svg" width="900" alt="Animated chart: video bitrate dips about 25% under congestion and climbs back in steps while FEC parity rises from 10% to 30% and steps back down">
</picture>
</div>

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/fec-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/fec-light.svg">
  <img src="docs/assets/fec-dark.svg" width="900" alt="Animated diagram: a video frame sent as 8 data shards plus 2 parity shards; one shard is lost in transit and rebuilt from parity with no resend">
</picture>
</div>

## Features

- **Low latency first.** QUIC datagrams with Reed-Solomon FEC and a newest-frame-wins reassembler,
  bitrate and FEC that adapt to the connection as it changes, BBR congestion control, real-time socket marking, and a host that runs its GPU work in the REALTIME
  GPU scheduling class (HIGH without the privilege) and its pipeline threads at time-critical priority
  under MMCSS "Pro Audio".
- **Native picture.** HEVC at the iPad's own resolution and up to 120 Hz, decoded by VideoToolbox and shown
  through the Air Protocol renderer (the hardware overlay path; Metal as a fallback).
- **Virtual display.** A per-device Zako virtual display matches the iPad's resolution and refresh rate;
  optionally turn the PC's own monitors off while you stream.
- **Works at the lock screen.** The host is a Windows service, so UAC prompts, the sign-in screen and
  Ctrl+Alt+Del (⌥⌘⌫) all work remotely, also right after a restart.
- **Sign in with Face ID.** Zephyr keeps the PIN or password behind Face ID and has it typed at the lock screen
  (⌥⌘L).
- **Real input.** Pointer lock with raw relative trackpad and mouse, ⌘ mapped to Ctrl, and a Pointer Speed
  setting. The PC draws the one cursor into the picture, and games that hide
  it for mouse-look (Warframe, Marvel Rivals) get relative movement only.
- **Apple Pencil as a real pen.** Pressure, tilt, hover and barrel roll reach drawing apps through Windows Ink
  and as a graphics tablet on the Mac, with no extra driver. The hand resting on the screen is ignored.
  Squeeze a Pencil Pro, or hold the tip still, for a right-click.
- **Game controllers.** Up to four controllers connected to the iPad or iPhone appear in Windows as Xbox 360
  controllers, with vibration. The PC needs the [ViGEmBus driver](https://github.com/nefarius/ViGEmBus/releases/latest),
  which Sunshine also uses. macOS doesn't allow it.
- **Touch and on-screen keyboard.** Tap to click, hold for a right click, two fingers to scroll or zoom, three
  for desktops and windows; or trackpad mode. The keyboard opens for text fields and has a row for the
  keys it lacks. Shortcuts and controls pull out as two cards from the edge. Windows can also take the fingers as they
  are, as a real touch screen.
- **Sound.** WASAPI loopback in 5 ms frames. The buffer follows the network, up to 100 ms on an unsteady one.
- **Files and photos both ways.** Drop them on the desktop or pick them in the app: they land in Downloads.
  Copy a file on the computer and save it to the iPad with one tap. Large files go on after a lost connection,
  every file is checked with SHA-256, nothing is ever overwritten, and the picture always goes first.
- **Clipboard both ways.** Text and PNG, 32 MB cap. PC copies land on the iPad at once and travel on via
  Universal Clipboard; iPad copies go over when you paste.
- **Secure pairing.** A new device must be approved on the PC with a six-digit code both screens show.
  Mutual TLS, keys in the Keychain, and the PC's key pinned: if it changes, the app refuses to connect.
- **Finds computers by itself.** Hosts announce themselves on the local network (Bonjour), so adding one takes
  a tap. It tries every known address when connecting.
- **Wake-on-LAN.** Tap an asleep PC to wake it (same network), or ask Siri.
- **Know your numbers.** A latency pill, a statistics panel with a rating, and per-session JSONL logs on
  the PC (`aether-host sessions --last 5`).
- **Stays connected.** The session reconnects by itself after a drop. Switch apps or minimise and the session and its sound keep going; the picture
  comes back on return. Another device can see a PC is in use and **End Session** to bring its
  monitors back.
- **Tray menu.** In the look of Windows 11: status, addresses, maximum bitrate (with the rate
  being sent live), virtual display, file transfer, silent speakers or a locked PC around sessions, paired
  devices, logs, restart and About.

### macOS host (preview)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/arch-mac-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/arch-mac-light.svg">
  <img src="docs/assets/arch-mac-dark.svg" width="900" alt="Aether with the Mac host: ScreenCaptureKit captures at full Retina resolution, VideoToolbox encodes HEVC, and the stream goes over QUIC to Zephyr on iPad or iPhone; input, Face ID sign-in and clipboard come back on reliable streams">
</picture>

Stream a Mac (Apple silicon, macOS 14+) to the same app: about 29 ms end to end over Tailscale on an
M3 MacBook Air.

- **Picture.** ScreenCaptureKit at full Retina resolution into VideoToolbox HEVC (low-latency rate
  control). A HiDPI virtual display matches the iPad, optionally as the only display. The menu bar's
  Picture ▸ Balanced sends 75% of the pixels for lower latency, with the Mac's layout unchanged.
- **Input.** ⌘ shortcuts reach the Mac instead of iPadOS; Globe+Tab is ⌘Tab and Globe+Space is
  Spotlight. Trackpad scrolling arrives as a real trackpad gesture with momentum. The captured pointer
  gets macOS-style acceleration.
- **Apple Pencil.** Drawing apps see a graphics tablet, with pressure, tilt, rotation and hover. Holding the tip still
  is a right-click that clicks nothing under it, and so is squeezing a Pencil Pro.
- **Sound, clipboard and files.** System audio, text and images both ways (⌘V sends the iPad's copy), and files
  and photos both ways.
- **Menu bar.** Status, addresses, Picture, paired devices, silent speakers, file transfer, Start at Login,
  Disconnect. New devices are approved in a
  box on the Mac with the same six-digit code.
- **Lock screen.** From 1.0.18, Face ID signs you in to a locked Mac. Lock it with ⌃⌘Q. Don't log out or restart it while
  you're away: the Mac closes Aether and Tailscale, so it can't be reached again until somebody is at it. Zephyr asks first
  when you press ⇧⌘Q.
- Needs Screen Recording and Accessibility permission (asked on first run). The Mac's own screen stays on while you stream.

## GPU support

| GPU | Encoder | Status |
|---|---|---|
| AMD Radeon | AMF HEVC (ultra-low-latency usage, speed preset, one-frame VBV) | ✅ Tested (RX 6800 XT) |
| NVIDIA GeForce / RTX | NVENC, direct (P1, ultra-low-latency tuning) | ✅ Tested (RTX 3070 laptop) |
| Intel | Quick Sync through Media Foundation | 🟡 Supported, untested |
| Apple silicon (M-series Macs) | VideoToolbox HEVC on the media engine (low-latency rate control) | ✅ Tested (M3 MacBook Air), Mac host in preview |

On Windows, the encoder follows the GPU that drives the streamed display, with the GPU's Media Foundation encoder as
the fallback. `AETHER_ENCODER=amf`, `nvenc` or `mf` forces one. On a laptop with two GPUs, set it to its
discrete-GPU (MUX) mode to encode on the NVIDIA GPU.

## Install

**Windows host.** Download **Aether-Setup-1.0.18.exe** from
[Releases](https://github.com/E5N97/aether/releases/latest) and run it. The animated installer sets up:

- the Aether service and tray app;
- a firewall rule (private networks, UDP 9777);
- the virtual display driver (optional, on by default; skipped if one is already installed);
- a Start menu entry and an Apps & Features uninstaller, which can also remove the virtual display
  driver Setup installed (off by default, and never what another app still uses).

From 1.0.16 on, the host tells you about new versions and installs them from its taskbar icon. It asks GitHub once a
day, which you can turn off in the menu. Running a newer installer over an older one works too; paired devices and
settings stay.

If devices only connect over Tailscale, Windows has probably set your network to **Public**: in **Settings ▸ Network &
internet**, open the network and choose **Private network**.

At the end it shows the PC's addresses to type into the app.

> [!IMPORTANT]
> The installer isn't code-signed yet ([code signing policy](#code-signing-policy)), so SmartScreen shows
> **"Windows protected your PC"**: choose **More info ▸ Run anyway**. Some antivirus engines flag new unsigned remote-desktop tools by mistake;
> it has been reported to Microsoft as a false positive.

**iPad / iPhone.** Zephyr will ship through the App Store. (Up to 1.0.15 the app was also called Aether.)

1. On first launch, allow Local Network.
2. Tap Add next to a computer found on your network, or type its LAN or Tailscale address. The app learns the
   other address by itself.
3. The first connection asks for approval on the computer. Check that the codes match, then choose Approve.

For Ctrl+V without prompts when ⌘ isn't swapped: Settings ▸ Zephyr ▸ Paste from Other Apps ▸ Allow.

**Mac host (preview).** Download **Aether-Host-1.0.18.dmg** from
[Releases](https://github.com/E5N97/aether/releases/latest), drag **Aether Host** into Applications,
open it, and allow Screen Recording and Accessibility. It isn't notarized yet: if macOS says it can't
check the app, open System Settings ▸ Privacy & Security and choose **Open Anyway**. Pair as above,
approving on the Mac. After an update, macOS asks for Screen Recording and Accessibility again.
The Mac host doesn't look for new versions yet: [Releases](https://github.com/E5N97/aether/releases/latest) has the newest one.

**What you need.** Windows 10 or 11 with an AMD, NVIDIA or Intel GPU, or a Mac with Apple silicon. iPadOS or iOS 26+ (an M-series
iPad Pro is best: 120 Hz). Both devices on the same network, or both on Tailscale.

## Shortcuts while streaming
| Keys | Action |
|---|---|
| ⌥⌘C | Controls |
| ⌥⌘O | Show the ⋯ button (it hides after 5 s; drag it anywhere, it stays put) |
| ⌥⌘I | Statistics panel |
| ⌥⌘H | Latency pill |
| ⌥⌘P | Capture / release pointer |
| ⌥⌘F | Show / hide the iPad menu bar (sessions start in Full Screen) |
| ⌥⌘L | Sign in at the lock screen with Face ID (on a Mac from 1.0.18) |
| ⌥⌘W | Disconnect |
| ⌥⌘⌫ | Ctrl+Alt+Del |

Hold ⌘ alone for the list. (⌘⎋ belongs to iPadOS Game Mode.)

## Under the hood

| Stage | How | Time (LAN) |
|---|---|---|
| Capture | DXGI Desktop Duplication, GPU NV12 conversion, host-drawn cursor | |
| Encode | AMF / NVENC / Media Foundation HEVC (VideoToolbox on a Mac), CBR, infinite GOP, IDR on request | 7 ms with capture |
| Network | QUIC (Quinn) datagrams + FEC; LAN preferred, Tailscale otherwise | 2-3 ms |
| Decode | VideoToolbox | about 3 ms |
| Display | Air Protocol (`AVSampleBufferDisplayLayer` overlay) or Metal | about 8.5 ms |
| **Total** | | **about 21 ms p50** |

Measured on an iPad Pro 13" M4 at 2752×2064 and 120 Hz over Wi-Fi 7, with a Radeon RX 6800 XT.
"Display" runs until the frame is presented to the panel; the panel's own pixel response comes on
top and isn't measured. Network is half the round trip, which assumes a symmetric path. In-game
(Marvel Rivals, 140+ fps) the stream holds 120 fps with encode around 6.7 ms. Design notes:
[PROJECT.md](PROJECT.md).

Running over Tailscale encrypts twice (QUIC's TLS inside WireGuard). The cost is a few microseconds a packet,
so Aether keeps its own encryption and pinning either way.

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
host\installer\build.ps1                               # Aether-Setup-1.0.18.exe
cargo test
```
Mac host (Mac, from the repo root; needs an Apple Development signing identity):
```sh
cargo build --release -p aether-host
host/macos/app/build-app.sh                 # signed Aether Host.app in /Applications
host/macos/app/make-dmg.sh <dir>            # drag-to-install DMG
```
Zephyr, the iPad and iPhone app, is developed separately and its code isn't in this repo. The connection
code it shares with the host's test receiver is: `client/core`.

## Repository
`protocol/` (header, Reed-Solomon FEC, packetizer, reassembler, protobuf) · `host/core`,
`host/windows`, `host/macos` (Swift capture, encode, input and menu bar behind a C API), `host/cli`,
`host/installer` · `client/core` (Rust client core with a C API).
The name lives in `Cargo.toml` package names (`aether-*`), the ALPN `aether/1`, and `package aether.v1`
in the proto.

## Roadmap

Notarized Mac host · the Mac's login window (after a restart or logging out) · several monitors from one PC · HDR / 10-bit · AV1 · code signing.

Already done: NVIDIA (NVENC), several PCs at once, adaptive bitrate and FEC, automatic reconnect,
discovery on the local network, and files both ways.

## Code signing policy

The Windows downloads aren't signed yet. Aether is applying to the SignPath Foundation, which signs open source
projects at no cost. From the first signed version on:

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by
[SignPath Foundation](https://signpath.org).

- **What is signed:** the installer, `Aether-Setup-<version>.exe`, and the `aether-host.exe` inside it. GitHub builds
  both from the source code in this repository. The virtual display driver that comes with it is
  [another project's](https://github.com/qiin2333/zako-vdd) and is passed on unchanged.
- **Who:** [E5N97](https://github.com/E5N97) is author, reviewer and approver. Every version is approved by hand
  before it is signed.
- **Privacy:** Apart from a daily check for new versions, which you can turn off, this program will not transfer any
  information to other networked systems unless specifically requested by the user or the person installing or
  operating it. The details are in the [privacy policy](PRIVACY.md).

## License
Aether, the Windows and Mac host and everything else in this repo, is open source under either the
[MIT license](LICENSE-MIT) or the [Apache License 2.0](LICENSE-APACHE), whichever you prefer. Third-party
parts keep their own licenses: the bundled virtual display driver
([license](host/installer/assets/zakovdd-LICENSE.txt)) and NVIDIA's encoder header.

Zephyr, the iPad and iPhone app, is a separate product. Its code isn't in this repo, and these licenses don't
cover it or its icon.
