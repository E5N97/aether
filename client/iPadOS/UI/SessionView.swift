import SwiftUI
import UniformTypeIdentifiers

/// Full-bleed remote desktop. Chrome: the latency pill at the top and the glass orb in the
/// corner, which morphs into the control bar.
struct SessionView: View {
    @State private var session: StreamSession
    /// Close the session (the library dismisses the full-screen controller).
    private func dismiss() { center.disconnectRequest += 1 }
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Namespace private var glass
    @State private var expanded = false
    @State private var orbFade: Task<Void, Never>?
    /// Where the closed orb was dragged to, from its resting place above the taskbar clock.
    @AppStorage("orbOffsetX") private var orbX: Double = 0
    @AppStorage("orbOffsetY") private var orbY: Double = 0
    @State private var orbDrag: CGSize = .zero
    @State private var overlayArea: CGSize = .zero
    @State private var center: SessionCenter

    init(host: Host, address: String? = nil, demo: StreamSession.Phase? = nil, center: SessionCenter = .shared) {
        _session = State(initialValue: StreamSession(host: host, address: address, demo: demo))
        _center = State(initialValue: center)
    }

    private var streaming: Bool { session.phase == .streaming }
    private var failed: Bool { if case .failed = session.phase { true } else { false } }

    var body: some View {
        ZStack {
            StreamView(pipeline: session.pipeline, center: center, swapCommandControl: session.host.swapCommandControl,
                       capturePointer: center.pointerLocked && streaming, streamActive: streaming,
                       onRenderer: { session.pipeline.attach($0) }, onPresented: session.onPresented)
                .ignoresSafeArea(edges: center.fullScreen ? .all : [.horizontal, .bottom])

            // The host's colours until the first frame arrives, then the desktop fades in.
            if !streaming {
                HostMesh(palette: HostPalette(seed: session.host.id), animated: true)
                    .overlay(.black.opacity(0.35))
                    .ignoresSafeArea()
                    .transition(.opacity)
                    .allowsHitTesting(false)
            }

            statusCard
                .padding(24)
                .frame(maxWidth: .infinity, maxHeight: .infinity)

            GlassEffectContainer(spacing: 16) {
                ZStack(alignment: .top) {
                    if center.showHUD, streaming {
                        LatencyHUD(stats: session.stats, glance: session.glance, expanded: $center.hudExpanded, namespace: glass)
                            .frame(maxWidth: .infinity, alignment: .top)
                            .transition(.blurReplace)
                    }
                    // Closed, the orb sits bottom-right just above the Windows taskbar's clock, clear
                    // of windows' close buttons and the menu bar (a 200%-scaled taskbar is about
                    // 48 pt on the iPad); open, the bar flies out to the top-right corner.
                    controls
                        .padding(.bottom, expanded ? 0 : 58)
                        .offset(expanded ? .zero : CGSize(width: orbX + orbDrag.width, height: orbY + orbDrag.height))
                        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: expanded ? .topTrailing : .bottomTrailing)
                        .onGeometryChange(for: CGSize.self) { $0.size } action: { overlayArea = $0 }
                }
            }
            .padding(.horizontal, 16)
            .padding(.top, 10)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)

            if let t = session.clipboard.toast {
                ClipboardToast(toast: t)
                    .id(t.id)
                    .padding(.bottom, 20)
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottom)
                    .transition(.move(edge: .bottom).combined(with: .opacity).combined(with: .scale(0.9)))
                    .allowsHitTesting(false)
            }

            if center.shortcutHints {
                ShortcutHints()
                    .transition(.scale(0.92).combined(with: .opacity))
                    .allowsHitTesting(false)
            }
        }
        .animation(.smooth(duration: 0.3), value: center.fullScreen)
        .animation(reduceMotion ? .easeInOut(duration: 0.2) : .smooth(duration: 0.6), value: session.phase)
        .animation(.smooth(duration: 0.35), value: center.showHUD)
        // Not Full Screen: the status bar stays, and with it the iPad's menu bar (iPadOS 26 puts it
        // there), with the stream below it.
        .persistentSystemOverlays(center.fullScreen ? .hidden : .automatic)
        .statusBarHidden(center.fullScreen)
        .background(.black)
        .preferredColorScheme(.dark)
        .peripheralBubbles()
        .sensoryFeedback(.success, trigger: streaming) { _, now in now }
        .sensoryFeedback(.error, trigger: failed) { _, now in now }
        .onAppear {
            center.session = session
            session.center = center
            session.start()
            #if DEBUG
            if session.demo != nil, UserDefaults.standard.string(forKey: "AetherDemo") == "controls" { expanded = true }
            #endif
        }
        .onChange(of: streaming) { _, now in center.streamActive = now; if now { scheduleOrbFade() } }
        .onDisappear { center.streamActive = false; center.edgeReleased = false }
        .onAppear { center.fullScreen = true }
        .onChange(of: center.controlsRequest) { setExpanded(!expanded) }
        .onChange(of: center.orbRequest) { revealOrb() }
        .onDisappear {
            center.controlsOpen = false
            center.hudExpanded = false
            center.orbVisible = true
            orbFade?.cancel()
            if center.session === session { center.session = nil }
            session.stop()
        }
        .onChange(of: scenePhase) { old, new in
            if new == .active, old != .active { session.pipeline.resumeAfterBackground() }
        }
    }

    // MARK: connecting / failed

    @ViewBuilder private var statusCard: some View {
        switch session.phase {
        case .connecting:
            ConnectingCard(session: session, cancel: dismiss)
                .transition(.blurReplace.combined(with: .scale(0.92)))
        case .failed(let reason):
            failure(reason)
                .transition(.blurReplace.combined(with: .scale(0.92)))
        case .pairing(let code):
            pairingCard(code)
                .transition(.blurReplace.combined(with: .scale(0.92)))
        case .hostChanged(let seen):
            hostChangedCard(seen)
                .transition(.blurReplace.combined(with: .scale(0.92)))
        case .streaming, .ended:
            EmptyView()
        }
    }

    /// The PC is asking someone to approve this device; the same code is on its screen.
    private func pairingCard(_ code: String) -> some View {
        VStack(spacing: 14) {
            Image(systemName: "lock.shield")
                .font(.system(size: 40, weight: .medium))
                .foregroundStyle(.tint)
                .symbolEffect(.pulse, options: reduceMotion ? .nonRepeating : .repeating)
            Text("Approve on \(session.host.name)")
                .font(.title3.weight(.semibold))
                .multilineTextAlignment(.center)
            Text("The PC is asking whether this \(Device.noun) may connect. Approve it there if it shows the same code.")
                .font(.callout)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
            if !code.isEmpty {
                Text(code)
                    .font(.system(size: 44, weight: .semibold, design: .rounded).monospacedDigit())
                    .tracking(4)
                    .padding(.horizontal, 24).padding(.vertical, 10)
                    .glassEffect(.regular, in: .capsule)
                    .accessibilityLabel("Pairing code \(code.map { String($0) }.joined(separator: " "))")
                    .textSelection(.disabled)
            }
            Button("Cancel") { dismiss() }
                .buttonStyle(.glass)
                .controlSize(.large)
                .padding(.top, 6)
        }
        .padding(28)
        .frame(maxWidth: 420)
        .glassEffect(.regular, in: .rect(cornerRadius: 32))
    }

    /// The host answered with another key than the one it had when paired.
    private func hostChangedCard(_ seen: String) -> some View {
        VStack(spacing: 14) {
            Image(systemName: "exclamationmark.shield.fill")
                .font(.system(size: 40, weight: .medium))
                .foregroundStyle(.red)
                .symbolEffect(.bounce, options: .nonRepeating, value: seen)
            Text("\(session.host.name) is not the PC you paired with")
                .font(.title3.weight(.semibold))
                .multilineTextAlignment(.center)
            Text("It answered with a different identity, so Aether did not connect. If you reinstalled Aether or reset that PC, pair again. If not, someone else may be answering at this address.")
                .font(.callout)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
            Text("New key \(seen.prefix(16))…")
                .font(.caption.monospaced())
                .foregroundStyle(.secondary)
                .textSelection(.enabled)
            HStack(spacing: 12) {
                Button("Close") { dismiss() }
                    .buttonStyle(.glassProminent)
                    .keyboardShortcut(.defaultAction)
                Button("Pair Again", role: .destructive) { session.repair() }
                    .buttonStyle(.glass)
            }
            .controlSize(.large)
            .padding(.top, 6)
        }
        .padding(28)
        .frame(maxWidth: 440)
        .glassEffect(.regular, in: .rect(cornerRadius: 32))
    }

    private func failure(_ reason: String) -> some View {
        VStack(spacing: 14) {
            Image(systemName: "wifi.exclamationmark")
                .font(.system(size: 40, weight: .medium))
                .foregroundStyle(.orange)
                .symbolEffect(.bounce, options: .nonRepeating, value: failed)
            Text(session.everStreamed ? "Lost connection to \(session.host.name)" : "Couldn't reach \(session.host.name)")
                .font(.title3.weight(.semibold))
                .multilineTextAlignment(.center)
            Text(reason)
                .font(.callout)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .lineLimit(5)
            if session.everStreamed {
                // Dropped mid-session: reconnect by itself after a visible 15 s countdown.
                ReconnectCountdown(seconds: 15) { session.retry() }
                    .id(reason + "\(session.attempt)")
            }
            HStack(spacing: 12) {
                Button("Close") { dismiss() }
                    .buttonStyle(.glass)
                Button("Try Again") { session.retry() }
                    .buttonStyle(.glassProminent)
                    .keyboardShortcut(.defaultAction)
            }
            .controlSize(.large)
            .padding(.top, 6)
        }
        .padding(28)
        .frame(maxWidth: 420)
        .glassEffect(.regular, in: .rect(cornerRadius: 32))
    }

    // MARK: orb ⇄ control bar

    @ViewBuilder private var controls: some View {
        if expanded {
            controlBar
        } else if center.orbVisible || !streaming {
            orb
        } else {
            // Hidden: nothing on screen and nothing to tap; ⌥⌘O (or ⌥⌘C) brings it back. VoiceOver
            // can still reach the controls.
            Color.clear
                .frame(width: 1, height: 1)
                .allowsHitTesting(false)
                .accessibilityElement()
                .accessibilityLabel("Show session controls")
                .accessibilityAddTraits(.isButton)
                .accessibilityAction { setExpanded(true) }
        }
    }

    private func setExpanded(_ on: Bool) {
        withAnimation(reduceMotion ? .easeInOut(duration: 0.2) : .bouncy(duration: 0.45, extraBounce: 0.08)) {
            expanded = on
            center.controlsOpen = on
            center.orbVisible = true
        }
        if !on { scheduleOrbFade() }
    }

    /// Fade the orb out a few seconds after the controls close (and after the stream starts), so
    /// nothing sits over the video. Tap the top-right corner or press ⌥⌘C to bring it back.
    private func scheduleOrbFade() {
        orbFade?.cancel()
        orbFade = Task { @MainActor in
            try? await Task.sleep(for: .seconds(5))
            guard !Task.isCancelled, !expanded else { return }
            withAnimation(.smooth(duration: 0.6)) { center.orbVisible = false }
        }
    }

    private func revealOrb() {
        withAnimation(.bouncy(duration: 0.4)) { center.orbVisible = true }
        scheduleOrbFade()
    }

    private var orb: some View {
        Button { setExpanded(true) } label: {
            Image(systemName: "ellipsis")
                .font(.title3.weight(.semibold))
                .frame(width: 44, height: 44)
                .contentShape(.circle)
        }
        .buttonStyle(.plain)
        .glassEffect(.regular.interactive(), in: .circle)
        .glassEffectID("controls", in: glass)
        .highPriorityGesture(orbDragGesture)
        .accessibilityLabel("Session controls")
    }

    /// Drag the closed orb anywhere on screen (it stays where it is dropped, across sessions).
    private var orbDragGesture: some Gesture {
        DragGesture(minimumDistance: 6)
            .onChanged { v in
                orbFade?.cancel()
                center.orbVisible = true
                orbDrag = v.translation
            }
            .onEnded { v in
                let size: CGFloat = 44, bottom: CGFloat = 58
                let w = max(overlayArea.width - size, 0), h = max(overlayArea.height - size - bottom, 0)
                orbX = min(0, max(-w, orbX + v.translation.width))
                orbY = min(bottom, max(-h, orbY + v.translation.height))
                orbDrag = .zero
                scheduleOrbFade()
            }
    }

    private var controlBar: some View {
        HStack(spacing: 4) {
            Menu {
                Section(session.host.name) {
                    Label(session.videoLabel.isEmpty ? "Waiting for video" : session.videoLabel, systemImage: "display")
                    Label("\(session.path) · \(session.address)", systemImage: "network")
                    if !session.fingerprint.isEmpty {
                        Label("Host key \(session.fingerprint.prefix(16))…", systemImage: "lock.shield")
                    }
                }
            } label: {
                HStack(spacing: 10) {
                    Circle()
                        .fill(statusColor)
                        .frame(width: 8, height: 8)
                        .shadow(color: statusColor.opacity(0.8), radius: 4)
                    VStack(alignment: .leading, spacing: 1) {
                        Text(session.host.name)
                            .font(.subheadline.weight(.semibold))
                            .lineLimit(1)
                        if !Device.isPhone {
                            Text(barSubtitle)
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                                .contentTransition(.opacity)
                        }
                    }
                }
                .padding(.leading, 10).padding(.trailing, 8)
                .frame(height: 46)
                .contentShape(.capsule)
            }
            .hoverEffect(.highlight)
            .help("Session info")

            Divider().frame(height: 26).padding(.horizontal, 4)

            Menu {
                ForEach(PCShortcut.all) { k in
                    Button { k.send(to: session.pipeline) } label: {
                        Label(k.title, systemImage: k.symbol)
                        Text(k.keys)
                    }
                }
            } label: {
                barIcon("Send Keys", "command")
            }
            .hoverEffect(.highlight)
            .help("Send keys to the PC (Windows key, Alt+Tab, Ctrl+Alt+Del…)")

            Button {
                withAnimation(.smooth) { center.showHUD.toggle() }
            } label: {
                barIcon(center.showHUD ? "Hide Statistics" : "Show Statistics",
                        center.showHUD ? "gauge.with.dots.needle.67percent" : "gauge.with.dots.needle.0percent")
            }
            .hoverEffect(.highlight)
            .help(center.showHUD ? "Hide statistics (⌥⌘H)" : "Show statistics (⌥⌘H)")
            if session.clipboard.isEnabled {
                // The system paste control: reads the iPad clipboard without a permission
                // prompt, sends it to the PC, then presses Ctrl+V there.
                let clip = session.clipboard
                PasteButton(supportedContentTypes: [.png, .image, .plainText]) { providers in
                    ClipboardSync.load(providers) { p in
                        Task { @MainActor in await clip.pasteToPC(p) }
                    }
                }
                .labelStyle(.iconOnly)
                .buttonBorderShape(.circle)
                .tint(.white)
                .controlSize(.regular)
                .frame(width: 46, height: 46)
                .help("Paste the iPad's clipboard on the PC")
                .accessibilityLabel("Paste to PC")
            }

            if !Device.isPhone {
                Button {
                    center.capturePointer.toggle()
                } label: {
                    barIcon(center.capturePointer ? "Release Pointer" : "Capture Pointer",
                            center.capturePointer ? "cursorarrow.square" : "cursorarrow")
                }
                .hoverEffect(.highlight)
                .help(center.capturePointer ? "Release the pointer to the iPad (⌥⌘P)" : "Give the pointer to the PC (⌥⌘P)")
            }

            Divider().frame(height: 26).padding(.horizontal, 4)

            Button(role: .destructive) { dismiss() } label: {
                Image(systemName: "power")
                    .font(.system(size: 17, weight: .bold))
                    .foregroundStyle(.white)
                    .frame(width: 38, height: 38)
                    .background(Circle().fill(Color.red.gradient))
                    .shadow(color: .red.opacity(0.45), radius: 6, y: 2)
                    .frame(width: 46, height: 46)
                    .contentShape(.circle)
            }
            .hoverEffect(.lift)
            .accessibilityLabel("Disconnect")
            .help("Disconnect (⌥⌘W)")

            Button { setExpanded(false) } label: {
                barIcon("Close Controls", "chevron.right")
            }
            .hoverEffect(.highlight)
            .help("Close controls (⌥⌘C)")
        }
        .buttonStyle(.borderless)
        .tint(.white)
        .padding(.horizontal, 8)
        .padding(.vertical, 6)
        .glassEffect(.regular, in: .capsule)
        .glassEffectID("controls", in: glass)
    }

    /// One round control in the bar: a 46 pt target with breathing room, the symbol morphing
    /// when its state changes.
    private func barIcon(_ title: String, _ symbol: String) -> some View {
        Label(title, systemImage: symbol)
            .labelStyle(.iconOnly)
            .font(.system(size: 19, weight: .medium))
            .contentTransition(.symbolEffect(.replace))
            .frame(width: 46, height: 46)
            .contentShape(.circle)
    }

    private var statusColor: Color { streaming ? .green : (failed ? .red : .orange) }

    /// "LAN · 120 Hz" once streaming.
    private var barSubtitle: String {
        guard streaming else {
            switch session.phase {
            case .pairing: return "Waiting for approval"
            case .hostChanged: return "Not connected: host identity changed"
            default: return failed ? "Disconnected" : "Connecting…"
            }
        }
        let hz = session.videoLabel.components(separatedBy: " @ ").last ?? ""
        let air = session.stats.renderer == "Air Protocol" ? "Air Protocol" : ""
        return [session.path, hz, air].filter { !$0.isEmpty }.joined(separator: " · ")
    }
}


/// "Connecting" card: the host, a pulse, and three steps (reach → secure → stream).
private struct ConnectingCard: View {
    let session: StreamSession
    let cancel: () -> Void
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private var step: Int { session.handshakeDone ? 1 : 0 }
    private var stepText: String {
        session.handshakeDone ? "Starting the stream…" : "Connecting via \(session.path == "LAN" ? "local network" : session.path)…"
    }

    var body: some View {
        VStack(spacing: 18) {
            ZStack {
                if !reduceMotion {
                    ForEach(0..<2) { i in
                        Circle()
                            .stroke(.white.opacity(0.5), lineWidth: 1.5)
                            .frame(width: 84, height: 84)
                            .phaseAnimator([false, true]) { v, on in
                                v.scaleEffect(on ? 1.9 : 1).opacity(on ? 0 : 0.7)
                            } animation: { on in
                                on ? .easeOut(duration: 1.8).delay(Double(i) * 0.9) : .linear(duration: 0)
                            }
                    }
                }
                Image(systemName: session.host.symbol)
                    .font(.system(size: 34, weight: .light))
                    .frame(width: 84, height: 84)
                    .glassEffect(.regular, in: .circle)
            }
            .frame(height: 120)
            .accessibilityHidden(true)

            VStack(spacing: 6) {
                Text(session.host.name)
                    .font(.title2.weight(.semibold))
                    .multilineTextAlignment(.center)
                Text(stepText)
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .contentTransition(.opacity)
                    .animation(.smooth, value: stepText)
                Text(session.address)
                    .font(.caption.monospaced())
                    .foregroundStyle(.tertiary)
            }

            HStack(spacing: 6) {
                ForEach(0..<3) { i in
                    Capsule()
                        .fill(i <= step ? AnyShapeStyle(.white) : AnyShapeStyle(.white.opacity(0.2)))
                        .frame(width: i == step ? 28 : 10, height: 6)
                }
            }
            .animation(.bouncy, value: step)
            .accessibilityHidden(true)

            Button("Cancel", action: cancel)
                .buttonStyle(.glass)
                .controlSize(.large)
                .keyboardShortcut(.cancelAction)
        }
        .padding(.horizontal, 36).padding(.vertical, 28)
        .frame(maxWidth: 360)
        .glassEffect(.regular, in: .rect(cornerRadius: 36))
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Connecting to \(session.host.name)")
    }
}

#Preview { SessionView(host: HostLibrary.preview.hosts[0], demo: .streaming) }

/// The session's shortcuts, shown while ⌘ is held on its own.
private struct ShortcutHints: View {
    private let rows: [(String, String, String)] = [
        ("C", "Controls", "slider.horizontal.3"),
        ("O", "Show the ⋯ button", "ellipsis.circle"),
        ("I", "Statistics", "gauge.with.dots.needle.67percent"),
        ("H", "Latency pill", "capsule"),
        ("P", "Capture / release pointer", "cursorarrow"),
        ("F", "Full Screen / menu bar", "arrow.up.left.and.arrow.down.right"),
        ("W", "Disconnect", "power"),
        ("⌫", "Ctrl + Alt + Del", "lock.shield"),
    ]

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Aether shortcuts")
                .font(.headline)
            ForEach(rows, id: \.0) { key, title, symbol in
                HStack(spacing: 12) {
                    Image(systemName: symbol)
                        .frame(width: 22)
                        .foregroundStyle(.secondary)
                    Text(title)
                    Spacer(minLength: 24)
                    Text("⌥⌘\(key)")
                        .font(.body.monospaced().weight(.medium))
                        .foregroundStyle(.secondary)
                }
            }
            Text("Other ⌘ shortcuts go to the PC as Ctrl.")
                .font(.caption)
                .foregroundStyle(.tertiary)
        }
        .padding(22)
        .frame(width: 340)
        .glassEffect(.regular, in: .rect(cornerRadius: 28))
        .accessibilityElement(children: .combine)
    }
}

/// "Reconnecting in 15 s", counting down, with Cancel. At zero it runs `action` once.
private struct ReconnectCountdown: View {
    let seconds: Int
    let action: () -> Void
    @State private var left: Int?
    @State private var cancelled = false

    var body: some View {
        Group {
            if cancelled {
                Text("Reconnect cancelled").foregroundStyle(.secondary)
            } else {
                HStack(spacing: 10) {
                    ProgressView(value: Double(seconds - (left ?? seconds)), total: Double(seconds))
                        .frame(width: 90)
                    Text("Reconnecting in \(left ?? seconds) s")
                        .monospacedDigit()
                    Button("Cancel") { cancelled = true }
                        .buttonStyle(.glass)
                        .controlSize(.small)
                }
            }
        }
        .font(.callout)
        .task {
            left = seconds
            while let l = left, l > 0 {
                try? await Task.sleep(for: .seconds(1))
                if Task.isCancelled || cancelled { return }
                left = l - 1
            }
            if !cancelled { action() }
        }
    }
}
