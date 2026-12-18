import SwiftUI

/// Home: a drifting colour wash behind glass host cards. One tap zooms into the session.
struct LibraryView: View {
    @Environment(HostLibrary.self) private var library
    @Environment(\.horizontalSizeClass) private var sizeClass
    @State private var activeHost: Launch?
    /// This window's session state (each iPadOS window streams on its own).
    @State private var center = SessionCenter()
    @State private var editing: Host?
    @State private var removing: Host?
    @State private var status = HostStatus()
    @State private var connectTap = 0
    /// Session ▸ Connect To from a window that is already streaming opens a new window that
    /// connects to this host straight away.
    var autoConnect: ConnectRequest? = nil

    private var compact: Bool { sizeClass == .compact }

    var body: some View {
        NavigationStack {
            ZStack {
                LibraryBackdrop()
                if library.hosts.isEmpty {
                    EmptyLibraryView { addHost() }
                        .transition(.opacity.combined(with: .scale(0.96)))
                } else {
                    hostGrid.transition(.opacity)
                }
            }
            .animation(.smooth(duration: 0.45), value: library.hosts.isEmpty)
            .navigationTitle("Aether")
            .toolbar {
                ToolbarItem(placement: .primaryAction) {
                    Button("Add Host", systemImage: "plus") { addHost() }   // ⌘N lives in the menu bar
                }
            }
        }
        .sheet(item: $editing) { HostEditor(host: $0, isNew: library.host($0.id) == nil) }
        .confirmationDialog("Remove \(removing?.name ?? "host")?", isPresented: Binding(
            get: { removing != nil }, set: { if !$0 { removing = nil } }), titleVisibility: .visible, presenting: removing) { h in
            Button("Remove", role: .destructive) { withAnimation(.smooth) { library.remove(h.id) } }
        } message: { _ in
            Text("Its settings are deleted from this \(Device.noun). The PC is not changed.")
        }
        .sensoryFeedback(.impact(weight: .medium), trigger: connectTap)
        // Menu bar: Aether ▸ Add Host…, Session ▸ Connect To.
        .onChange(of: center.addHostRequest) { addHost() }
        .onChange(of: center.connectRequest) { _, h in
            // From the menu bar: wait for the menu to finish closing before presenting.
            if let h { center.connectRequest = nil; DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { connect(h) } }
        }
        .background { SessionPresenter(launch: activeHost, library: library, center: center) }
        .background { KeyWindowTracker(center: center) }
        .onChange(of: center.disconnectRequest) { activeHost = nil }
        // Check hosts while the library is on screen; pause while streaming.
        .task(id: activeHost == nil) {
            guard activeHost == nil, !isDemo else { return }
            status.onInfo = { id, info in library.learn(id, info) }
            await status.monitor { library.hosts }
        }
        // Latency of every address, for the long-press menu.
        .task(id: activeHost == nil) {
            guard !isDemo else { return }
            while activeHost == nil, !Task.isCancelled {
                try? await Task.sleep(for: .seconds(2))
                for h in library.hosts where status.state(h.id).isOnline { await status.probeAll(h) }
                try? await Task.sleep(for: .seconds(13))
            }
        }
        .onAppear {
            guard let r = autoConnect, r.isFresh, activeHost == nil, let h = library.host(r.host) else { return }
            // Let the new window settle before presenting the session over it.
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.4) { connect(h) }
        }
        #if DEBUG
        .onAppear(perform: debugLaunch)
        #endif
    }

    // MARK: grid

    private var columns: [GridItem] {
        compact ? [GridItem(.flexible(), spacing: 16)]
                : [GridItem(.adaptive(minimum: 300, maximum: 440), spacing: 24)]
    }

    private var hostGrid: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: compact ? 14 : 20) {
                summary
                LazyVGrid(columns: columns, spacing: compact ? 16 : 24) {
                    ForEach(library.hosts) { host in
                        HostCard(host: host, state: status.state(host.id), waking: waking.contains(host.id), compact: compact) { connect(host) }
                            .contextMenu { hostActions(host) }
                            .scrollTransition(.interactive, axis: .vertical) { v, phase in
                                v.opacity(phase.isIdentity ? 1 : 0.6)
                                    .scaleEffect(phase.isIdentity ? 1 : 0.94)
                                    .blur(radius: phase.isIdentity ? 0 : 2)
                            }
                            .transition(.scale(0.9).combined(with: .opacity))
                    }
                }
                .animation(.bouncy(duration: 0.5), value: library.hosts.map(\.id))
            }
            .padding(.horizontal, compact ? 16 : 28)
            .padding(.bottom, 32)
        }
        .scrollBounceBehavior(.basedOnSize)
        .refreshable { await status.refresh(library.hosts) }
    }

    /// "3 computers · 2 online"
    private var summary: some View {
        let online = library.hosts.filter { status.state($0.id).isOnline }.count
        let n = library.hosts.count
        return HStack(spacing: 6) {
            Text(n == 1 ? "1 computer" : "\(n) computers")
            Text("·").foregroundStyle(.tertiary)
            Text("\(online) online")
                .contentTransition(.numericText(value: Double(online)))
                .foregroundStyle(online > 0 ? AnyShapeStyle(Color.green) : AnyShapeStyle(.secondary))
        }
        .font(.subheadline.weight(.medium))
        .foregroundStyle(.secondary)
        .animation(.smooth, value: online)
        .accessibilityElement(children: .combine)
    }

    // MARK: actions

    private var isDemo: Bool {
        #if DEBUG
        UserDefaults.standard.string(forKey: "AetherDemo") != nil
        #else
        false
        #endif
    }

    private func addHost() { editing = Host(name: "", os: .windows, address: "") }

    /// Hosts being woken: their card says so until they answer (then they connect) or give up.
    @State private var waking: Set<Host.ID> = []

    /// Wake a sleeping PC, wait for its host to answer (the 5-second status checks, plus a
    /// faster one here), then connect if ndConnect.
    private func wake(_ host: Host, andConnect: Bool) {
        let host = library.host(host.id) ?? host
        guard let mac = host.wakeMAC, !waking.contains(host.id) else { return }
        waking.insert(host.id)
        Task {
            defer { waking.remove(host.id) }
            for i in 0..<45 {
                if i % 5 == 0 { WakeOnLan.wake(mac: mac, lanIPv4: host.lanIPv4) }
                try? await Task.sleep(for: .seconds(2))
                await status.refresh([library.host(host.id) ?? host])
                if status.state(host.id).isOnline {
                    if andConnect { waking.remove(host.id); connect(host) }
                    return
                }
            }
        }
    }

    private func connect(_ host: Host, via address: String? = nil) {
        guard activeHost == nil else { return }
        // Asleep: wake it first, then connect once it answers.
        if address == nil, status.state(host.id) == .offline, (library.host(host.id) ?? host).wakeMAC != nil {
            wake(host, andConnect: true)
            return
        }
        connectTap += 1
        activeHost = Launch(host: library.host(host.id) ?? host, address: address ?? status.bestAddress(host))
    }

    #if DEBUG
    /// Dev hooks: `-AetherAutoConnect 100.x.y.z` connects at launch; `-AetherDemo …` shows
    /// sample states without any network traffic.
    private func debugLaunch() {
        let d = UserDefaults.standard
        if let addr = d.string(forKey: "AetherAutoConnect"), activeHost == nil {
            activeHost = Launch(host: Host(name: addr, os: .windows, address: addr), address: addr)
        }
        guard let demo = d.string(forKey: "AetherDemo"), let first = library.hosts.first else { return }
        status.showDemo(library.hosts)
        let phase: StreamSession.Phase? = switch demo {
        case "connecting": .connecting
        case "session", "hud", "controls": .streaming
        case "failed": .failed("No answer from 100.64.0.10:9777 within 5 s. Is aether-host running on the PC?")
        case "pairing": .pairing(code: "295 104")
        case "changed": .hostChanged(seen: "e7c28d2edf5fd53262f65b5322620ae308f4135a6b0629eed4b2ac32e6a4abe0")
        default: nil
        }
        if demo == "hud" { center.hudExpanded = true }
        if demo == "editor" { editing = first }
        if demo == "add" { addHost() }
        if let phase { activeHost = Launch(host: first, address: first.address, demo: phase) }
    }
    #endif

    /// Two-way binding to one setting of a saved host.
    private func setting<V>(_ host: Host, _ key: WritableKeyPath<Host, V>) -> Binding<V> {
        Binding(get: { library.host(host.id)?[keyPath: key] ?? host[keyPath: key] },
                set: { v in library.update(host.id) { $0[keyPath: key] = v } })
    }

    /// A menu row with a checkmark when `key` equals `value`.
    private func choice<V: Equatable>(_ host: Host, _ key: WritableKeyPath<Host, V>, _ value: V) -> Binding<Bool> {
        Binding(get: { (library.host(host.id) ?? host)[keyPath: key] == value },
                set: { on in if on { library.update(host.id) { $0[keyPath: key] = value } } })
    }

    /// Long press on a host: every address it can be reached on, display and input options.
    @ViewBuilder private func hostActions(_ host: Host) -> some View {
        let host = library.host(host.id) ?? host
        let state = status.state(host.id)
        Button("Connect", systemImage: "play.fill") { connect(host) }
        if host.wakeMAC != nil, !state.isOnline {
            Button("Wake PC", systemImage: "sunrise") { wake(host, andConnect: false) }
        }
        Menu {
            ForEach(host.allAddresses, id: \.self) { ip in
                let known = host.knownAddresses.first { $0.ip == ip }
                Button { connect(host, via: ip) } label: {
                    Label(ip, systemImage: state.via == ip ? "checkmark" : (known?.symbol ?? "bookmark"))
                    Text(addressDetail(ip, known: known, saved: ip == host.address))
                }
            }
        } label: {
            Label("Connect Using", systemImage: "network")
            Text(state.via.map { host.pathLabel($0) } ?? "Choose an address")
        }
        Section("Display") {
            Menu {
                ForEach(StreamResolution.allCases) { r in
                    Toggle(isOn: choice(host, \.resolution, r)) {
                        Text(r.title)
                        Text(resolutionDetail(r, host))
                    }
                }
            } label: {
                Label("Resolution", systemImage: "aspectratio")
                Text("\(host.resolution.title) · \(resolutionDetail(host.resolution, host))")
            }
            Menu {
                ForEach(refreshRates, id: \.self) { hz in
                    Toggle(isOn: choice(host, \.refreshHz, hz)) {
                        Text("\(hz) Hz")
                        if hz >= 120 { Text("ProMotion") }
                    }
                }
            } label: {
                Label("Refresh Rate", systemImage: "gauge.with.dots.needle.67percent")
                Text("\(host.refreshHz) Hz")
            }
            Toggle(isOn: setting(host, \.monitorsOff)) {
                Label("Turn Off PC Monitors", systemImage: "display.slash")
                Text("Only the \(Device.noun) display stays on while streaming")
            }
            .disabled(host.resolution == .mirror)
        }
        Section("Keyboard") {
            Toggle(isOn: setting(host, \.swapCommandControl)) {
                Label("⌘ Acts as Ctrl", systemImage: "command")
                Text("⌘C, ⌘V, ⌘Z work as on the \(Device.noun)")
            }
        }
        Section {
            Menu("Copy Address", systemImage: "doc.on.doc") {
                ForEach(host.allAddresses, id: \.self) { ip in
                    Button(ip) { UIPasteboard.general.string = ip }
                }
            }
            Button("Edit", systemImage: "pencil") { editing = host }
            Button("Remove", systemImage: "trash", role: .destructive) { removing = host }
        }
    }

    private func addressDetail(_ ip: String, known: HostAddress?, saved: Bool) -> String {
        var parts = [known?.label ?? "Saved address"]
        if let ms = status.addressRTT[ip] { parts.append(formatMs(ms)) }
        if saved, known != nil { parts.append("saved") }
        return parts.joined(separator: " · ")
    }
}

/// Refresh rates this screen can show (120 Hz only on ProMotion panels).
@MainActor var refreshRates: [Int] {
    (currentScreen?.maximumFramesPerSecond ?? 120) >= 120 ? [120, 60] : [60]
}

/// "2868 × 1320", the size the host will be asked for (or what Mirror means).
@MainActor func resolutionDetail(_ r: StreamResolution, _ host: Host) -> String {
    guard r != .mirror else { return "PC display as it is" }
    var h = host
    h.resolution = r
    let o = StreamSession.options(for: h, screen: currentScreen)
    return "\(o.width) × \(o.height)"
}

@MainActor var currentScreen: UIScreen? {
    let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
    // The active scene; while one is still activating (launch, a sheet opening), any of ours.
    return (scenes.first { $0.activationState == .foregroundActive } ?? scenes.first)?.screen
}

// MARK: - host card

private struct HostCard: View {
    let host: Host
    let state: HostStatus.Reachability
    var waking = false
    let compact: Bool
    let connect: () -> Void
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private var palette: HostPalette { HostPalette(seed: host.id, offline: state == .offline) }
    private var corner: CGFloat { compact ? 26 : 30 }

    var body: some View {
        Button(action: connect) {
            ZStack(alignment: .bottom) {
                HostMesh(palette: palette)
                    .overlay {
                        Image(systemName: host.symbol)
                            .font(.system(size: compact ? 54 : 64, weight: .ultraLight))
                            .foregroundStyle(.white.opacity(state == .offline ? 0.5 : 0.92))
                            .shadow(color: .black.opacity(0.25), radius: 12, y: 6)
                            .symbolEffect(.bounce, options: .nonRepeating, value: state.isOnline)
                            .offset(y: compact ? -26 : -30)
                    }
                    .overlay(alignment: .topTrailing) { StatusPill(state: state).padding(12) }

                infoBar
                    .padding(10)
            }
            .aspectRatio(compact ? 1.55 : 1.4, contentMode: .fit)
            .clipShape(.rect(cornerRadius: corner))
            .background { ZoomSourceAnchor(id: host.id) }
            .contentShape(.rect(cornerRadius: corner))
        }
        .buttonStyle(CardPressStyle())
        .contentShape(.contextMenuPreview, .rect(cornerRadius: corner))
        .hoverEffect(.lift)
        .animation(reduceMotion ? nil : .smooth(duration: 0.5), value: state)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(host.name), \(host.os == .windows ? "Windows" : "Mac")")
        .accessibilityValue(state.accessibilityText)
        .accessibilityHint("Connects. Touch and hold for options.")
        .accessibilityAddTraits(.isButton)
    }

    private var infoBar: some View {
        HStack(spacing: 12) {
            VStack(alignment: .leading, spacing: 2) {
                Text(host.name)
                    .font(.headline)
                    .lineLimit(1)
                Text(detail)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .contentTransition(.opacity)
            }
            Spacer(minLength: 8)
            Image(systemName: "play.fill")
                .font(.body.weight(.semibold))
                .foregroundStyle(state.isOnline ? .white : .secondary)
                .frame(width: 40, height: 40)
                .glassEffect(state.isOnline ? .regular.tint(palette.base.opacity(0.85)) : .regular, in: .circle)
        }
        .padding(.leading, 16).padding(.trailing, 8).padding(.vertical, 8)
        .glassEffect(.regular, in: .rect(cornerRadius: corner - 10))
    }

    private var detail: String {
        switch state {
        case .online(_, let via): "\(host.pathLabel(via)) · \(via)"
        case .offline: waking ? "Waking… · \(host.address)" : (host.wakeMAC != nil ? "Asleep or off · tap to wake" : "Offline · \(host.address)")
        case .identityChanged: "Identity changed · tap for details"
        case .unknown: host.address
        }
    }
}

/// Cards sink a little under the finger and spring back.
private struct CardPressStyle: ButtonStyle {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .scaleEffect(configuration.isPressed && !reduceMotion ? 0.97 : 1)
            .brightness(configuration.isPressed ? -0.03 : 0)
            .animation(.spring(response: 0.3, dampingFraction: 0.65), value: configuration.isPressed)
    }
}

/// Glass capsule on a host card: "● 2.3 ms" / "Offline" / "Checking".
private struct StatusPill: View {
    let state: HostStatus.Reachability
    var body: some View {
        HStack(spacing: 6) {
            if state == .unknown {
                ProgressView().controlSize(.mini)
            } else {
                StatusDot(state: state)
            }
            Text(state.shortLabel)
                .monospacedDigit()
                .contentTransition(.numericText())
        }
        .font(.caption.weight(.semibold))
        .padding(.horizontal, 10).padding(.vertical, 6)
        .glassEffect(.regular, in: .capsule)
        .animation(.smooth, value: state)
    }
}

/// Status light; online ones glow softly.
private struct StatusDot: View {
    let state: HostStatus.Reachability
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    var body: some View {
        Circle()
            .fill(state.tint)
            .frame(width: 7, height: 7)
            .background {
                if state.isOnline && !reduceMotion {
                    Circle().fill(state.tint)
                        .phaseAnimator([false, true]) { v, on in
                            v.scaleEffect(on ? 2.6 : 1).opacity(on ? 0 : 0.6)
                        } animation: { on in on ? .easeOut(duration: 1.6) : .linear(duration: 0) }
                }
            }
            .accessibilityHidden(true)
    }
}

extension HostStatus.Reachability {
    var tint: Color {
        switch self {
        case .online: .green
        case .identityChanged: .red
        case .offline: .gray
        case .unknown: .secondary
        }
    }

    var shortLabel: String {
        switch self {
        case .online(let ms, _): formatMs(ms)
        case .identityChanged: "Not trusted"
        case .offline: "Offline"
        case .unknown: "Checking"
        }
    }

    var accessibilityText: String {
        switch self {
        case .online(let ms, _): "Online, \(formatMs(ms)) round trip"
        case .identityChanged: "Answering with a different identity than when it was paired"
        case .offline: "Offline"
        case .unknown: "Checking"
        }
    }
}

// MARK: - empty state

/// First run: what Aether is and the two steps to the first stream.
private struct EmptyLibraryView: View {
    let add: () -> Void
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var appeared = false

    var body: some View {
        ScrollView {
            VStack(spacing: 28) {
                Spacer(minLength: 24)
                hero
                VStack(spacing: 10) {
                    Text("Your PC, on your \(Device.noun)")
                        .font(.largeTitle.weight(.bold))
                        .multilineTextAlignment(.center)
                    Text("Stream your computer's desktop with the lowest latency your network allows.")
                        .font(.title3)
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                        .frame(maxWidth: 460)
                }
                steps
                Button(action: add) {
                    Label("Add Host", systemImage: "plus")
                        .font(.headline)
                        .padding(.horizontal, 12).padding(.vertical, 4)
                }
                .buttonStyle(.glassProminent)
                .controlSize(.large)
                Spacer(minLength: 24)
            }
            .padding(.horizontal, 24)
            .frame(maxWidth: .infinity)
            .opacity(appeared ? 1 : 0)
            .offset(y: appeared || reduceMotion ? 0 : 16)
        }
        .scrollBounceBehavior(.basedOnSize)
        .onAppear { withAnimation(.smooth(duration: 0.7)) { appeared = true } }
    }

    private var hero: some View {
        ZStack {
            Circle()
                .fill(.indigo.gradient.opacity(0.35))
                .frame(width: 180, height: 180)
                .blur(radius: 40)
            HStack(spacing: 14) {
                Image(systemName: "display")
                Image(systemName: "arrow.right")
                    .font(.system(size: 28, weight: .semibold))
                    .foregroundStyle(.secondary)
                    .symbolEffect(.wiggle.right, options: .repeat(.periodic(delay: 2.5)), isActive: !reduceMotion)
                Image(systemName: Device.isPhone ? "iphone.landscape" : "ipad.landscape")
            }
            .font(.system(size: 52, weight: .light))
            .padding(.horizontal, 30).padding(.vertical, 24)
            .glassEffect(.regular, in: .capsule)
        }
        .accessibilityHidden(true)
    }

    private var steps: some View {
        VStack(alignment: .leading, spacing: 16) {
            step(1, "Run aether-host on your PC", "As administrator, so it can give your \(Device.noun) a display of its own.")
            step(2, "Add it here", "By its Tailscale address or name, or its address on your local network.")
        }
        .padding(20)
        .frame(maxWidth: 460, alignment: .leading)
        .glassEffect(.regular, in: .rect(cornerRadius: 24))
    }

    private func step(_ n: Int, _ title: String, _ detail: String) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 14) {
            Text("\(n)")
                .font(.callout.weight(.bold).monospacedDigit())
                .frame(width: 28, height: 28)
                .background(.tint.opacity(0.18), in: .circle)
                .foregroundStyle(.tint)
            VStack(alignment: .leading, spacing: 3) {
                Text(title).font(.headline)
                Text(detail).font(.subheadline).foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .accessibilityElement(children: .combine)
    }
}

#Preview { LibraryView().environment(HostLibrary.preview) }

/// A host to open, and the address to reach it on.
struct Launch: Identifiable {
    let host: Host
    let address: String
    /// Debug only: a stand-in session in this phase that never connects.
    var demo: StreamSession.Phase? = nil
    var id: String { host.id + "|" + address }
}
