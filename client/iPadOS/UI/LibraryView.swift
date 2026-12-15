import SwiftUI

/// Home: glass sidebar of hosts + a grid of host cards. One tap → session.
struct LibraryView: View {
    @Environment(HostLibrary.self) private var library
    @State private var selection: Host.ID?
    @State private var activeHost: Launch?
    @State private var editing: Host?
    @State private var status = HostStatus()

    var body: some View {
        NavigationSplitView {
            List(library.hosts, selection: $selection) { host in
                HStack {
                    Label(host.name, systemImage: host.symbol)
                    Spacer()
                    StatusDot(state: status.state(host.id))
                }
                .contextMenu { hostActions(host) }
            }
            .navigationTitle("Aether")
            .toolbar {
                ToolbarItem { Button("Add Host", systemImage: "plus") { editing = Host(name: "", os: .windows, address: "") } }
            }
            .onChange(of: selection) { _, id in
                if let id, let h = library.host(id) { connect(h); selection = nil }
            }
        } detail: {
            Group {
                if library.hosts.isEmpty {
                    emptyState
                } else {
                    ScrollView {
                        LazyVGrid(columns: [GridItem(.adaptive(minimum: 280, maximum: 420), spacing: 20)], spacing: 20) {
                            ForEach(library.hosts) { host in
                                HostCard(host: host, state: status.state(host.id)) { connect(host) }
                                    .contextMenu { hostActions(host) }
                            }
                        }
                        .padding(28)
                    }
                    .refreshable { await status.refresh(library.hosts) }
                }
            }
            .background(.background.secondary)
        }
        .sheet(item: $editing) { HostEditor(host: $0) }
        // Menu bar: Aether ▸ Add Host…, Session ▸ Connect To.
        .onChange(of: SessionCenter.shared.addHostRequest) { editing = Host(name: "", os: .windows, address: "") }
        .onChange(of: SessionCenter.shared.connectRequest) { _, h in
            if let h { connect(h); SessionCenter.shared.connectRequest = nil }
        }
        .background { SessionPresenter(launch: activeHost, library: library) }
        .onChange(of: SessionCenter.shared.disconnectRequest) { activeHost = nil }
        // Check hosts while the library is on screen; pause while streaming.
        .task(id: activeHost == nil) {
            guard activeHost == nil else { return }
            status.onInfo = { id, info in library.learn(id, info) }
            await status.monitor { library.hosts }
        }
        // Latency of every address, for the long-press menu.
        .task(id: activeHost == nil) {
            while activeHost == nil, !Task.isCancelled {
                try? await Task.sleep(for: .seconds(2))
                for h in library.hosts where status.state(h.id).isOnline { await status.probeAll(h) }
                try? await Task.sleep(for: .seconds(13))
            }
        }
        #if DEBUG
        // Dev hook for automated runs: `simctl launch … -AetherAutoConnect 100.x.y.z`
        .onAppear {
            if let addr = UserDefaults.standard.string(forKey: "AetherAutoConnect"), activeHost == nil {
                activeHost = Launch(host: Host(name: addr, os: .windows, address: addr), address: addr)
            }
        }
        #endif
    }

    private func connect(_ host: Host, via address: String? = nil) {
        activeHost = Launch(host: host, address: address ?? status.bestAddress(host))
    }

    /// Two-way binding to one setting of a saved host.
    private func setting<V>(_ host: Host, _ key: WritableKeyPath<Host, V>) -> Binding<V> {
        Binding(get: { library.host(host.id)?[keyPath: key] ?? host[keyPath: key] },
                set: { v in library.update(host.id) { $0[keyPath: key] = v } })
    }

    /// Long press on a host: every address it can be reached on, display and input options.
    @ViewBuilder private func hostActions(_ host: Host) -> some View {
        let host = library.host(host.id) ?? host
        let state = status.state(host.id)
        Button("Connect", systemImage: "play.fill") { connect(host) }
        Menu("Connect Using", systemImage: "network") {
            ForEach(host.allAddresses, id: \.self) { ip in
                let known = host.knownAddresses.first { $0.ip == ip }
                Button { connect(host, via: ip) } label: {
                    Label(ip, systemImage: state.via == ip ? "checkmark" : (known?.symbol ?? "bookmark"))
                    Text(addressDetail(ip, known: known, saved: ip == host.address))
                }
            }
        }
        Section("Display") {
            Picker(selection: setting(host, \.resolution)) {
                ForEach(StreamResolution.allCases) { r in
                    Text(r.title)
                    Text(resolutionDetail(r, host)).tag(r)
                }
            } label: {
                Label("Resolution", systemImage: "aspectratio")
                Text(resolutionDetail(host.resolution, host))
            }
            .pickerStyle(.menu)
            Picker(selection: setting(host, \.refreshHz)) {
                Text("120 Hz · ProMotion").tag(120)
                Text("60 Hz").tag(60)
            } label: {
                Label("Refresh Rate", systemImage: "gauge.with.dots.needle.67percent")
                Text("\(host.refreshHz) Hz")
            }
            .pickerStyle(.menu)
            Toggle(isOn: setting(host, \.monitorsOff)) {
                Label("Turn Off PC Monitors", systemImage: "display.slash")
                Text("Only the iPad display stays on while streaming")
            }
            .disabled(host.resolution == .mirror)
        }
        Section("Keyboard") {
            Toggle(isOn: setting(host, \.swapCommandControl)) {
                Label("⌘ Acts as Ctrl", systemImage: "command")
                Text("⌘C, ⌘V, ⌘Z work as on the iPad")
            }
        }
        Section {
            Menu("Copy Address", systemImage: "doc.on.doc") {
                ForEach(host.allAddresses, id: \.self) { ip in
                    Button(ip) { UIPasteboard.general.string = ip }
                }
            }
            Button("Edit", systemImage: "pencil") { editing = host }
            Button("Remove", systemImage: "trash", role: .destructive) { library.remove(host.id) }
        }
    }

    private func addressDetail(_ ip: String, known: HostAddress?, saved: Bool) -> String {
        var parts = [known?.label ?? "Saved address"]
        if let ms = status.addressRTT[ip] { parts.append(ms < 10 ? String(format: "%.1f ms", ms) : String(format: "%.0f ms", ms)) }
        if saved, known != nil { parts.append("saved") }
        return parts.joined(separator: " · ")
    }

    private func resolutionDetail(_ r: StreamResolution, _ host: Host) -> String {
        let o = StreamSession.options(for: { var h = host; h.resolution = r; return h }(), screen: currentScreen)
        return r == .mirror ? "PC display as it is" : "\(o.width) × \(o.height)"
    }

    private var currentScreen: UIScreen? {
        (UIApplication.shared.connectedScenes.first { $0.activationState == .foregroundActive } as? UIWindowScene)?.screen
    }

    private var emptyState: some View {
        ContentUnavailableView {
            Label("No hosts yet", systemImage: "sparkles.tv")
        } description: {
            Text("Run aether-host on your PC or Mac, then add it by its Tailscale address.")
        } actions: {
            Button("Add Host", systemImage: "plus") { editing = Host(name: "", os: .windows, address: "") }
                .buttonStyle(.glassProminent)
        }
    }
}

private struct HostCard: View {
    let host: Host
    let state: HostStatus.Reachability
    let connect: () -> Void

    var body: some View {
        Button(action: connect) {
            ZStack(alignment: .bottomLeading) {
                // Last-frame thumbnail goes here (blurred). Gradient placeholder for now.
                LinearGradient(colors: [.indigo, .teal], startPoint: .topLeading, endPoint: .bottomTrailing)
                    .aspectRatio(16 / 10, contentMode: .fit)
                    .saturation(state == .offline ? 0.15 : 1)
                    .overlay(alignment: .topTrailing) {
                        StatusPill(state: state).padding(12)
                    }

                HStack(spacing: 12) {
                    Image(systemName: host.symbol).font(.title2)
                    VStack(alignment: .leading, spacing: 2) {
                        Text(host.name).font(.headline)
                            Text(state.via ?? host.address).font(.caption.monospaced()).foregroundStyle(.secondary)
                    }
                    Spacer()
                    Image(systemName: "arrow.right.circle.fill").font(.title2)
                        .opacity(state == .offline ? 0.35 : 1)
                }
                .padding(.horizontal, 16).padding(.vertical, 12)
                .glassEffect(.regular.interactive(), in: .rect(cornerRadius: 18))
                .padding(10)
            }
            .clipShape(.rect(cornerRadius: 26))
        }
        .buttonStyle(.plain)
        .hoverEffect(.lift)
        .animation(.smooth, value: state)
    }
}

/// Add or edit a host. Address is a Tailscale IP or MagicDNS name, optionally `:port`.
private struct HostEditor: View {
    @Environment(HostLibrary.self) private var library
    @Environment(\.dismiss) private var dismiss
    @State var host: Host

    private var valid: Bool { !host.address.trimmingCharacters(in: .whitespaces).isEmpty }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("Name", text: $host.name, prompt: Text("Studio PC"))
                    TextField("Address", text: $host.address, prompt: Text("100.x.y.z or my-pc"))
                        .keyboardType(.URL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .font(.body.monospaced())
                    Picker("System", selection: $host.os) {
                        Label("Windows", systemImage: "pc").tag(Host.OS.windows)
                        Label("macOS", systemImage: "macbook").tag(Host.OS.macOS)
                    }
                } footer: {
                    Text("Tailscale IP or name, or a local IPv4/IPv6 address. Port 9777 unless you add one. Aether learns the PC's other addresses once it connects.")
                }
                Section {
                    Picker("Resolution", selection: $host.resolution) {
                        ForEach(StreamResolution.allCases) { Text($0.title).tag($0) }
                    }
                    if host.resolution == .custom {
                        HStack {
                            TextField("Width", value: $host.customWidth, format: .number.grouping(.never))
                            Text("×").foregroundStyle(.secondary)
                            TextField("Height", value: $host.customHeight, format: .number.grouping(.never))
                        }
                        .keyboardType(.numberPad)
                        .font(.body.monospacedDigit())
                    }
                    Picker("Refresh Rate", selection: $host.refreshHz) {
                        Text("120 Hz").tag(120)
                        Text("60 Hz").tag(60)
                    }
                    Toggle("Turn Off PC Monitors", isOn: $host.monitorsOff)
                        .disabled(host.resolution == .mirror)
                    Toggle("⌘ Acts as Ctrl", isOn: $host.swapCommandControl)
                } header: {
                    Text("Display & Keyboard")
                } footer: {
                    Text("Match iPad gives the PC a display of its own at this iPad's exact resolution and refresh rate. Needs the host running as administrator.")
                }
            }
            .navigationTitle(library.host(host.id) == nil ? "Add Host" : "Edit Host")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel", role: .cancel) { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Save", role: .confirm) {
                        host.address = host.address.trimmingCharacters(in: .whitespaces)
                        if host.name.trimmingCharacters(in: .whitespaces).isEmpty { host.name = host.address }
                        library.upsert(host)
                        dismiss()
                    }
                    .disabled(!valid)
                }
            }
        }
        .presentationDetents([.large])
    }
}

#Preview { LibraryView().environment(HostLibrary.preview) }

/// Small status light for the sidebar.
private struct StatusDot: View {
    let state: HostStatus.Reachability
    var body: some View {
        Circle()
            .fill(state.tint)
            .frame(width: 8, height: 8)
            .shadow(color: state.isOnline ? state.tint.opacity(0.8) : .clear, radius: 4)
            .accessibilityLabel(state.label)
    }
}

/// Glass capsule on a host card: "Online · 2 ms" / "Offline" / "Checking".
private struct StatusPill: View {
    let state: HostStatus.Reachability
    var body: some View {
        HStack(spacing: 6) {
            if state == .unknown {
                ProgressView().controlSize(.mini)
            } else {
                StatusDot(state: state)
            }
            Text(state.label).monospacedDigit().contentTransition(.numericText())
        }
        .font(.caption.weight(.semibold))
        .padding(.horizontal, 10).padding(.vertical, 6)
        .glassEffect(.regular, in: .capsule)
    }
}

extension HostStatus.Reachability {
    var tint: Color {
        switch self {
        case .online: .green
        case .offline: .gray
        case .unknown: .secondary
        }
    }

    var label: String {
        switch self {
        case .online(let ms, _): "Online · \(ms < 10 ? ms.formatted(.number.precision(.fractionLength(1))) : ms.formatted(.number.precision(.fractionLength(0)))) ms"
        case .offline: "Offline"
        case .unknown: "Checking"
        }
    }
}
/// A host to open, and the address to reach it on.
struct Launch: Identifiable {
    let host: Host
    let address: String
    var id: String { host.id + "|" + address }
}