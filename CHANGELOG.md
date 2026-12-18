# Changelog

## 1.0.0 (18 December 2026)

The first full release.

### New
- **Several PCs at once.** On iPad, each Aether window streams its own PC, side by side in Stage Manager,
  with its own pointer, controls and menu state. While streaming, **Session ▸ Connect To** opens a new
  window that connects to the PC you pick.
- **NVIDIA support, direct.** NVENC through NVIDIA's own API: P1 preset, ultra-low-latency tuning, CBR,
  one-frame VBV, no B-frames. 27.6 ms median end to end over Tailscale on an RTX 3070 laptop, 0 dropped
  frames.
- **Media Foundation fallback** that picks the encoder on the GPU driving the streamed display (Intel Quick
  Sync and others), trying each candidate in turn.
- **Virtual display in the installer.** The Zako VDD (MIT) is bundled: the installer trusts its
  certificate, creates the device and installs the driver. One switch, on by default.
- **The ⋯ button** now rests above the taskbar clock, fades after 5 seconds, comes back with ⌥⌘O, and can
  be dragged anywhere (it remembers where).
- **Reconnect countdown.** If a session drops, Aether shows a 15-second countdown to reconnect, with Cancel.
- **Version details** on the installer and `aether-host.exe` (Properties ▸ Details).

### Changed
- **Latency rating.** Based on the stream's average and frame loss; a p95 above that rating's limit lowers it
  one level. Good Tailscale sessions no longer read as Poor.
- **Sessions start in Full Screen.** ⌥⌘F or Display ▸ Full Screen shows the iPad menu bar. The Show Menu Bar
  setting is gone.
- Keyboard shortcut titles in the ⌘ overlay are fixed text (for example "Show / Hide Controls").

### Fixed
- Menu bar menus opening empty, and the Edit menu flickering with a spinner, during a session.
- Session ▸ Connect To greyed out while streaming, sometimes opening a window that didn't connect, and
  leaving every connect button unresponsive when used before any session.
- With two sessions open, ⌥⌘W closing only one of them.
- Media Foundation activating another GPU's encoder on hybrid laptops (0x8007000E).
- "Get driver" still showing in the installer after the virtual display was installed by hand.

## 0.1.0

First public build: AMD AMF HEVC host, QUIC with FEC, Windows service with lock screen and UAC support,
pairing with pinned keys, clipboard, Wake-on-LAN, latency HUD and session logs.
