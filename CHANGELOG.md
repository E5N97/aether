# Changelog

## Unreleased

### Picture (Windows)
- Text sharpens once a page stops moving. A fast scroll is squeezed into very little data per frame, and Windows sends nothing more once the screen is still, so the last rough picture stayed until something moved. The host now sends that picture again a few times (about a third of a second), then goes quiet. Typing, clicks, the pointer and video don't trigger it. `AETHER_SETTLE=off` turns it off.

### Mac
- Two-finger scrolling from an iPad's trackpad goes where the fingers go. With the pointer captured, every swipe reached the Mac twice, the second time with up and down as sideways, so pages stuck or moved across. Slow scrolling stays one gesture until the fingers lift, where each short pause used to start a new one.
- Pinch to zoom on the trackpad, in apps that zoom with a Mac's own.
- When another account has the Mac's screen (fast user switching), Aether says so at once. It used to try for 12 seconds, and Zephyr reported that no picture came. If another account takes the screen during a session, the session ends with the same message, so nothing typed on the device can reach that account.

## 1.0.18 (2026-12-29)

For Windows and Mac. The Mac host goes from 1.0.16 straight to this version, so it also gets everything marked Mac under 1.0.17.

### Pairing
- The six digits now also come from fresh random numbers that both sides exchange, so they are new each time and nobody on the same network can prepare keys that lead to matching digits. Devices you have paired stay paired. To pair a new one, both Zephyr and the host need this version; the older way is refused with a message that says what to update.

## 1.0.17 (2026-12-28)

For Windows. What is marked Mac below reached the Mac host with 1.0.18.

### Lock screen (Windows)
- Connecting to a PC that was asleep or locked no longer shows an empty lock screen. The host turns the screen on first, and goes straight to the box for the PIN or password.

### Sign in with Face ID (Windows and Mac)
- Zephyr can keep a computer's PIN or password behind Face ID and type it at the lock screen. The host types it only while the computer is waiting for one, never on the desktop or into a UAC prompt, forgets it at once and never logs it. Windows needs the host to run as a service, as the installer sets it up.

### Locking (Windows)
- Win+L from the app locks the PC: Windows ignores it as a key press from a program, so the host asks Windows to lock instead. Locking when a device disconnects now makes sure that it happened.

### Touch screen (Windows)
- The PC can take the iPad's fingers as a real touch screen, up to ten of them: pinch, two-finger turn, long press and swipes from the edge, as on a Surface. No extra driver.

### Sizes on iPhone and iPad (Windows)
- Windows shows things larger on an iPhone's own display, so the taskbar and buttons are big enough for a finger. An iPad's starts at 200%, where Windows chose 300% for an iPad Pro. Only that display changes, not your monitors. In Zephyr you can choose another size, also during a session, or leave it as set in Windows.

### Menu (Windows)
- The Aether icon's menu has the look of Windows 11: your dark or light theme and accent colour, icons, and who is connected at the top. Settings are switches, and the menu stays open while you flip them. Things you rarely need moved to "More".
- "About Aether" looks like the menu, with your addresses and both logs.
- No light outline around the menu when Windows is dark.

### Menu (Mac)
- The Aether icon's menu matches the one on Windows, in the Mac's own style: who is connected at the top, icons, addresses that copy with a click, and when each paired device was last used.
- New in it: the maximum bitrate, whether the Mac makes a display in the device's own size, and the session and host logs.

### Sharper text (Mac)
- The Mac can send the picture with full colour detail (HEVC 4:4:4), so small coloured text and thin lines are as crisp as on its own screen. It takes about 3 ms more for each picture, and is only used with a device that can decode it.

### Typing
- The host can tell the app where the text cursor is and whether it stands in a password field, on Windows and Mac. Zephyr uses it to bring small text closer while you type, and to keep what you type during a short dropout. Password fields are left out.

### Apple Pencil
- Squeeze a Pencil Pro for a right-click where it points, on Windows and Mac. It follows the iPad's own setting: with Squeeze off or set to a shortcut, Zephyr leaves it alone.
- Hold the tip still for a right-click on a Mac too, without clicking what is under it. A stroke still starts exactly where the tip came down. Settings > Apple Pencil turns it off. Windows has its own press and hold.

### Trackpad and mouse
- The computer's pointer no longer jumps to an old spot when the iPad takes its pointer back: at the top edge, or for the controls and the stats. It stays put, and the iPad's own pointer shows until you click the stream.
- Went past the top edge by accident? Move back down and the computer has the pointer again, without a click.

## 1.0.16 (2026-12-23)

For Windows and Mac. The Mac host followed on 2026-12-24; what is new there is the Pencil.

### The app is now called Zephyr
- The iPad and iPhone app has its own name and icon: Zephyr, with Aether's phoenix in red. Aether is the host on your PC or Mac, and keeps the blue one.
- It updates the app you have: your computers, pairing and settings stay. For Siri, say "in Zephyr". Saved files are in the Files app under Zephyr.

### Apple Pencil
- The Pencil is a real pen on the computer: drawing apps get how hard you press, how you tilt it, and where it hovers (on an iPad and Pencil that support hover). Turning a Pencil Pro turns the brush in apps that support it.
- Works with Windows Ink, and as a graphics tablet on the Mac. No extra driver.
- The hand resting on the screen no longer clicks or drags while you use the Pencil.

### Game controllers
- Controllers connected to the iPad or iPhone work in games on Windows, up to four, as Xbox 360 controllers with vibration.
- The PC needs the ViGEmBus driver, which Sunshine also uses; the app says so when it is missing. macOS doesn't let other apps add controllers.
- Buttons are let go by themselves if the connection is lost.

### Windows host
- Flicking the pointer to the top of the screen no longer makes it bounce back. To reach the iPad's menu bar, let it rest at the top, then push up again.
- Pressing next to a window's edge to resize it moves the pointer far less: by the smallest step that works, and not at all when it is on the edge already.
- Connecting while a UAC prompt or the sign-in screen is up no longer shows an empty second screen: you see the prompt, and get the device's own display as soon as it is gone.
- New versions: the host looks on GitHub once a day and tells you. Click the notification, or "Update to Aether" in the menu, and it downloads the installer, checks it and opens it. You can also check yourself, or turn the daily check off.
- The menu warns when Windows has set the network to Public, where its firewall blocks local devices, and says how to fix it.
- The menu says that the service already starts with Windows, instead of a greyed-out option.
- If Windows refuses to turn the other monitors off, the host keeps trying instead of giving up.

The Pencil and controllers need this version of both the app and the host. The Windows host changes work with older versions of the app.

## 1.0.15 (2026-12-22)

### Files and photos
- Send files, photos and videos to the computer: the Files button in the session, drag and drop onto the desktop, or Send in a computer's menu without starting a stream. They land in its Downloads folder.
- Copy a file on the computer and save it to the iPad or iPhone with one tap. It lands in the Files app, under Aether; photos and videos can go to Photos.
- As fast as the network allows. While something is being streamed, transfers take only what the picture leaves over.
- A transfer goes on by itself after a lost connection, and every file is checked when it arrives.
- Nothing is ever overwritten, only paired devices can send or fetch, and a device can only fetch what was copied for it.
- File transfer can be turned off in the host's menu. On Windows it works as the signed-in user, never with the service's rights.
- Folders are not sent yet. Both the app and the host need this version.

## 1.0.14 (2026-12-22)

### Connection
- A picture damaged by a bad network repairs itself in every case: a lost repair request, or the last frame before a still screen, could leave it broken until something moved.
- When the network goes quiet the device knows within a second, and the stream is back about a second after the network is.
- Every known address of a computer is tried when connecting, and cancelling is immediate.

### iPad / iPhone app
- Computers on your network that run Aether show up by themselves: tap Add instead of typing an address.
- Siri and Shortcuts: "Connect to Studio PC in Aether", and wake a computer without opening the app.
- Settings ▸ Connect When Aether Opens goes straight to the computer used last.
- When something goes wrong the app says what happened and what to do. A dropped session reconnects after 1 second, then less often, and at once when you come back to the app.
- No more crackle in the sound on Wi-Fi: the app keeps as much sound in reserve as the network needs, up to 100 ms, and little on a steady one.
- A short notice while the connection is interrupted. The screen stays on during a session.
- Held keys on a hardware keyboard repeat, and nothing stays pressed when another window takes over.
- Waking a computer can be cancelled, and says so if it did not work. Text written for sending is kept until it is sent.
- Touch, Pointer Speed, Share Clipboard and Renderer are in Settings, so also on iPhone.
- The shortcut wheel is easier to pull out, and cards are easier to read and fit an iPhone held sideways.

### Both hosts
- Announce this computer on the local network (its name, system and local addresses), so the app can offer it. A new device still needs approval.

### macOS host
- Asks for Screen Recording and Accessibility when they are missing; the menu shows what is still needed.
- Menu: paired devices (choose one to remove it), and silence the speakers while a device is connected.
- When macOS stops the screen capture the session reconnects instead of showing a still picture.
- Looking for the Mac from the app no longer wakes its screen. The pairing box closes when the device gives up.
- Caps Lock and middle-button drags work, held keys repeat, and double taps are easier.
- Copying cells or files no longer sends a picture of them.

### Windows host
- Keeps streaming through a change of resolution, a new sound output (headphones), sleep and a display driver restart.
- Displays turned to portrait are streamed upright.
- The PC stays awake while a device is connected.
- New in the menu: silence this PC's speakers while a device is connected, and (service only) lock the PC when it disconnects.
- Caps Lock on the PC no longer changes what is typed from the on-screen keyboard. Brazilian and Japanese keys work.
- A full disk no longer stops the host, and its log stays under 16 MB.
- If your monitors can't be put back exactly as they were, only what Windows shows is used; monitors you keep off stay off.
- The menu's addresses follow network changes, and updating the service keeps its options.


## 1.0.13 (2026-12-22)

### iPad / iPhone app
- On-screen keyboard, with a row of the keys it lacks: esc, tab, Ctrl/Alt/Win/Shift (⌃⌥⌘⇧ on a Mac) that wait for the next key, arrows, F1–F12. Or write or dictate a whole text first, then send it.
- Touch: two fingers scroll, tap for a right click, or pinch to zoom; three fingers switch desktops and show all windows. Hold for a right click now works on the iPad too. A trackpad mode moves the pointer from where it is.
- The picture lifts above the keyboard, and a zoomed picture follows the pointer.
- New session controls: a slim edge handle and rail on iPhone, a darker bar on iPad. They close when you go back to the desktop. The iPhone wheel has Mac shortcuts for a Mac.
- New home screen: your computers on black, the one you used last leading, each showing its screen as you left it. The pictures stay on the device (Settings ▸ Show Screen Previews turns them off and deletes them).
- The keyboard opens by itself when you tap a text field on the computer, and closes when you tap elsewhere (Settings ▸ Keyboard Opens for Text Fields; on by default on iPhone, not used while a real keyboard is connected). Needs an updated host.
- iPhone: Screen Edges, per computer: Full Width (the default) or Clear of Corners, where the desktop ends before the rounded corners and the Dynamic Island, still pixel for pixel. The shortcut wheel opens larger, so its labels no longer cover the next button.
- A paste button in the row above the on-screen keyboard sends this device's clipboard. Pasting on a Mac from a button or the menu presses ⌘V (it pressed Ctrl+V).
- Settings, with a choice of accent colour: violet, pink, orange, teal or silver.
- The statistics panel says when Low Power Mode is on (it limits the display to 60 Hz, which adds latency), and the latency pill shows a yellow battery.

### Hosts (Windows and macOS)
- Text typed on the device's on-screen keyboard arrives as those characters, whatever the computer's keyboard layout, including accents and emoji. Older hosts get US key presses instead.
- After a tap the host tells the device whether a text field has the focus (UI Automation on Windows, Accessibility on macOS).
- macOS: arrow keys carry the flags real ones do, for ⌃← / ⌃→ / ⌃↑.

## 1.0.11 (2026-12-21)

### macOS host (preview)
- Remote into a Mac from the iPad or iPhone: ScreenCaptureKit capture, VideoToolbox HEVC in low-latency mode, system audio, mouse and keyboard through CGEvent, the same QUIC/FEC/adaptive-bitrate session as the Windows host.
- The screen wakes when a device connects and stays on while streaming.
- Virtual display sized for the device (CGVirtualDisplay): the iPad gets its native 2752×2064 as a real Retina screen, nothing scaled; with "only this display" the Mac's screens mirror it. It goes away with the session (or the host), and the Mac's own resolution is put back exactly.
- The virtual display runs at the Mac's fastest real refresh rate (60 Hz on a MacBook Air, 120 Hz with ProMotion): above it macOS delivers frames about 40 ms late.
- Faster encoding: the media engine is kept clocked up while streaming (host ~38 → ~12-15 ms at 2752×2064).
- Menu-bar icon (the Aether tile, green dot while connected): status, live figures, addresses, Disconnect and Quit. The app has the Aether icon.
- System audio now reaches the device (stereo arrived as two buffers and every packet was refused).
- `make-dmg.sh` builds a signed DMG: the app beside Applications on an Aether background, with the Aether volume icon.
- Sharper text: the encoder favours quality over speed (encode time unchanged, ~10-13 ms at 2752×2064).
- Full Retina capture (ScreenCaptureKit could capture at the size in points and scale up).
- Menu bar ▸ Picture: Sharp (full Retina) or Balanced (75% of the pixels, lower latency); the Mac's layout stays the same, frames are scaled before encoding.
- Opening the app while it runs says so; the app installs to /Applications.
- Two-finger scrolling as a Mac trackpad sends it: exact point deltas, finger phases, then the iPad's coasting as momentum phases (Safari and Electron apps scroll properly).
- Shared clipboard on the Mac: text and images both ways (NSPasteboard, watched by its change count; own writes not echoed).
- Menu bar ▸ Start at Login (macOS login items).
- Captured trackpad: right Retina scale, and pointer acceleration for the cursor (raw deltas for games unchanged).

### iPad / iPhone app
- Mac hosts: ⌘ stays ⌘ (new Mac hosts default to it), and ⌘ chords iPadOS would take (⌘H, ⌘Space, ⌘⇧3…) go to the Mac.
- Mac hosts: Globe+Tab is ⌘Tab (hold Globe, tap Tab to step through apps) and Globe+Space is Spotlight, since iPadOS keeps ⌘Tab and ⌘Space; ⌥Tab also works.
- Mac hosts: the shortcuts card (hold ⌘) lists Globe+Tab and Globe+Space instead of Ctrl+Alt+Del, and says other ⌘ shortcuts go straight to the Mac.
- Mac hosts: ⌘V sends the iPad's clipboard to the Mac before pasting (it only did for Ctrl+V, the PC chord).
- Pairing as on Windows: a new device gets an Approve / Deny box on the Mac with the code both screens show (a device streaming the Mac can click it). `pair-open-until` still lets devices in without it for a set time.

### iPhone app
- **Right-click by holding.** Hold a finger still and a ring fills around it; when it closes (0.7 s) the
  PC gets a right click, with a tap of haptic feedback. A tap is still a left click and a drag a drag.
- **Shortcut wheel.** A glass button tucked against the side of the screen, only a sliver showing. Tap
  it to slide it out, tap again and Start, Alt+Tab, Task Manager, Close Window, Show Desktop,
  Screenshot, Lock and Ctrl+Alt+Del fan out around it. It tucks away after a few seconds; drag it
  anywhere along either side.

## 1.0.10 (2026-12-21)

### Fixed
- **Ctrl+Alt+Del (⌥⌘⌫) did nothing.** Windows only accepts it from a service, and the request came
  from the host the service runs in your session, so Windows quietly dropped it. The host now hands it
  to the Aether service (through a signal only SYSTEM can use), which sends it.
- **A failed update could leave the PC offline.** An upgrade stops the service first; if a later step
  failed, nothing started it again, so a remote update ended with no host. Setup now starts the service
  again after any failure.

### Changed
- Only the 10 most recent session logs are kept (was 200, which could reach about 70 MB).

### New
- Setup keeps a log (`C:\ProgramData\Aether\setup.log`) of every install and uninstall step and error,
  so a failure is explained even when nobody saw the window.

## 1.0.9 (2026-12-21)

### Changed
- The tray's **Bitrate** menu is now **Maximum bitrate** (Automatic or a fixed rate), with a note that
  the host lowers it when the connection struggles. While streaming it shows the rate being sent and
  whether adaptive bitrate has lowered it ("Streaming at 13 Mbit/s · lowered to 16 of 20 for the
  connection").

## 1.0.8 (2026-12-20)

### New
- **Adaptive bitrate.** The host now watches the connection itself: video waiting to be sent, the
  round trip rising above its usual value, and lost packets. When the link can't keep up it lowers
  the bitrate within a fraction of a second (by 15–30%), then climbs back slowly to the negotiated
  rate once the link has been clear for 2 seconds. It never goes above what the session started at
  (automatic or the tray setting), nor below a fifth of it. The encoder changes rate between frames,
  with no restart and no keyframe (AMF, NVENC and Media Foundation).
- **Adaptive FEC.** Error correction now matches the loss actually seen instead of a fixed 30%: 10%
  on a clean link, raised at once when packets are lost or the device reports frames FEC couldn't
  repair, then lowered a step at a time once the loss has gone. On a clean link this saves a fifth
  of the data sent. Works with the current iPad and iPhone apps, which read the FEC level from each
  packet. `AETHER_ADAPTIVE=off` keeps bitrate and FEC fixed.
- **No more lag building up on a slow link.** If about 100 ms of video is still waiting to be sent,
  the host skips frames until the next keyframe instead of queueing them, so a weak connection shows
  a brief pause rather than a growing delay. The keyframe that resumes the stream waits until the
  queue has drained, so it doesn't deepen it.

### Fixed
- **A broken picture that didn't recover.** If the device lost a frame and never asked for a keyframe
  (for instance the last frame before the screen went still), the picture stayed corrupt until
  something else went wrong. The host now sends a keyframe when the device reports lost frames and
  none has gone out since. Requests for a loss that a keyframe already on its way repairs no longer
  cost another one.
- **Encoders stuck a frame behind.** After a failed read (NVENC), a slow frame (AMF) or a format
  change (Media Foundation), every later frame came out one frame late, and on NVENC the stream
  could fall into a run of keyframes. The encoder now drops the one frame and stays in step.
- **A network change could end the session.** If the largest packet the path allows shrank
  mid-frame, the session closed; the frame is now dropped and a keyframe sent.
- A dropped frame no longer lets the following frames through to the device (they couldn't decode);
  frames are skipped until the keyframe arrives.
- Relative mouse movement no longer stops for the rest of the session after one invalid value.
- **Two cursors in games that draw their own** (Warframe). With the trackpad locked, the PC drew
  Windows' last cursor into the video even after the game had hidden it. The host now draws a cursor
  only when Windows itself shows one.
- **Camera spinning in games that hide the cursor without locking it** (Warframe). Looking up moved
  the hidden cursor to the top of the screen, which released the pointer lock, and the iPad's
  absolute positions then read as huge jumps. While a game has hidden the cursor, the top edge no
  longer releases the pointer and any absolute moves are sent as relative ones.
- **Monitors turning back on after a game.** With "only this display", closing a fullscreen game
  could bring the PC's other monitors back on. The host now turns them off again for the rest of the
  session.

- **End a session from another device.** A paired device's library can now see that a session is
  running (and on which device) and end it, so the PC's own displays come back: for when you sit
  down at the PC and find its monitors still off. Needs the matching iPad/iPhone app update.

### iPad and iPhone app
- **One cursor, always.** The PC now always draws the cursor into the video (as Moonlight does),
  locked pointer or not. The two cursors and the cursor changing size came from switching between
  the iPad's own arrow and the PC's whenever iPadOS granted or withdrew the pointer lock.
- **Stays connected in the background.** A minimised app (or one with another app in front) keeps
  its session and the PC's sound; video pauses and comes back with a fresh keyframe. Pulling down
  Control Center no longer restarts the video.
- **End Session on a PC's card.** When another device is streaming from a PC, its card says
  "In use by …" and offers End Session, which brings the PC's monitors back.
- Input is sent before video: mouse and keys never wait behind a burst of video packets.
- Decoding runs off the network thread, with one copy of each frame instead of five.
- After a lost frame the picture holds until the next keyframe (asked for again if it doesn't
  come) instead of smearing.
- The device's network p95 sent to the PC was its mean.

### Faster
- One less full-frame copy per frame when the device draws its own cursor (about 45 MB per frame at
  iPad resolution), which matters most on laptop GPUs.
- Windows' 1 ms timer while streaming (some waits rounded up to 15.6 ms before), and the host opts out
  of Windows power throttling on laptops.
- One less copy of every encoded frame, and session logs are written on their own thread instead of
  the one that sends video.

### Security
- Before a device is paired, the host accepts only small messages from it (it could make the host
  reserve about 32 MB per connection).
- Pairing prompts are rate-limited by address as well as by device, and after three denied or
  unanswered prompts in 10 minutes new requests are refused for 10 minutes.
- System tools and `sas.dll` are loaded by their full System32 path.

### Other
- Tray actions that wait on a UAC prompt no longer stop new connections meanwhile.
- A device that gives up while the host is still setting up no longer switches displays.
- The host log notes when the device locks or releases its pointer, and session logs record the
  adaptive bitrate and FEC, frames skipped, round trip and packet loss each second.

## 1.0.7 (2026-12-18)

### New
- **Easier window resizing from the iPad.** Windows only resizes from a thin band around a window
  (about 1.5 mm on an iPad). A press with a finger or the trackpad just outside a resizable window,
  or on its very edge, now lands on its resize zone. Only when Windows confirms that spot is the
  matching edge or corner; presses in a window's content, on the taskbar, or by a maximized or
  fixed-size window are unchanged. `AETHER_RESIZE_SNAP=off` turns it off.

## 1.0.6 (2026-12-18)

### Fixed
- **NVENC frame counter.** The encoder output thread read the submitted-frame counter without the
  lock while the capture thread could be adding the next frame: a data race in C terms, though either
  value it could see gave the same answer. The counter is now incremented and read atomically, with
  no lock and no waiting.
- The About window shows the Aether icon at full size (it was half size on high-DPI screens).

## 1.0.5 (2026-12-18)

### Changed
- **Pinning as in 1.0 on single-L3 CPUs.** CPUs with one L3 cache and more than 12 logical processors
  (Ryzen laptops such as the 5900HX, single-CCD desktops, Intel) pin the media threads to the first 12
  again, as 1.0 did. On a 5900HX laptop with an RTX 3070 the pinned runs had the better p95 (45 ms against
  52 ms). Multi-CCD Ryzen keeps the L3 choice (the same cores on a 5900X); CPUs with 12 or fewer threads
  and machines with several processor groups aren't pinned. `AETHER_PIN` still overrides it.

### Docs
- README and PROJECT.md describe the bundled, verified virtual display driver, the opt-in removal on
  uninstall, updating in place, and the pinning rules.

## 1.0.4 (2026-12-18)

### Fixed
- **Virtual display settings folder, on updates too.** With the driver already installed Setup hides
  the virtual display switch, so 1.0.3's repair never ran. Every install and update now puts back the
  driver's settings folder when the driver points at Aether's folder and it is missing.

## 1.0.3 (2026-12-18)

### Fixed
- **NVIDIA encode latency.** The encoder output thread no longer takes the encoder lock before each
  frame (added in 1.0.1), which could make it wait out the next frame's submit. Back to 1.0's
  behaviour. (Correction: encode time on a laptop RTX 3070 stayed around 16 ms after this change, so
  the lock was not what raised it from about 9 ms.)
- **Virtual display settings folder.** Aether 1.0's uninstall with "remove data" deleted the driver's
  settings folder but left the driver pointing at it, so the driver ran on defaults and the monitor
  wasn't named after the device. Setup now puts the folder back, also when the driver is already
  installed.

### New
- `AETHER_PIN=off|auto|<CPU mask>` overrides media-thread pinning, for comparing pinned and unpinned.

## 1.0.2 (2026-12-18)

### Fixed
- Uninstall no longer reads the virtual display settings path that Aether 1.0 left (Aether's own
  folder) as another app using the driver. It removes what 1.0.1 or later recorded and leaves 1.0's
  unrecorded certificate and settings path in place.

## 1.0.1 (2026-12-18)

### Security
- **Virtual display integrity.** The bundled Zako VDD zip is checked against its pinned SHA-256 (the digest
  GitHub publishes for the upstream release) before anything is extracted, and ZakoVDD.cer must have the
  pinned thumbprint `0BDDFE6D71BD7BCADBBC519D11FD883D83C0941B` before it is trusted. A mismatch stops the
  install with nothing changed. Windows' driver-signature checks are unchanged.
- **No tools run by bare name while elevated.** `tar.exe`, `certutil.exe`, `reg.exe`, `pnputil.exe` and
  `netsh.exe` now run from System32 by full path, so a file planted next to the installer (in Downloads)
  can't run as administrator.

### New
- **Uninstall can remove the virtual display Aether installed.** Setup now records exactly what it added
  (each certificate store, the adapter with its first-install time, its driver package, the settings
  path) in `HKLM\SOFTWARE\Aether\VirtualDisplay`, which only administrators can change and which is
  replaced in one write. Uninstall offers to remove those, off by default. It validates the record, keeps
  everything if another app has configured the driver, keeps the certificate while any Zako adapter
  remains, never forces a driver package out, and can be run again after an interruption.

### Fixed
- Reconnecting waits for the old connection to close completely, and ignores its late events, so a
  reconnect can't be marked failed by the previous session.
- The latency rating's p95 is now the real per-frame p95 rather than the sum of each stage's p95
  (which overstated it).
- Media threads are pinned to one L3 cache only on CPUs that have several (multi-CCD Ryzen, Strix
  Point), on a single processor group, choosing the largest L3 (the V-cache CCD on X3D). Other CPUs
  (single-CCD Ryzen, Ryzen laptops, all Intel) are no longer restricted to their first 12 threads.
- NVENC: the frame counters are read under their lock, and each thread keeps its own error text.
- README: "capture to display", with a note that panel response isn't included.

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
