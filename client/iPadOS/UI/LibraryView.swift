import SwiftUI

/// Home: glass sidebar of hosts + a grid of host cards. One tap → session.
struct LibraryView: View {
    @Environment(HostLibrary.self) private var library
    @State private var selection: Host.ID?
    @State private var activeHost: Host?
    @State private var editing: Host?

    var body: some View {
        NavigationSplitView {
            List(library.hosts, selection: $selection) { host in
                Label(host.name, systemImage: host.symbol)
                    .badge(Text(host.address).font(.caption2.monospaced()))
                    .contextMenu { hostActions(host) }
            }
            .navigationTitle("Aether")
            .toolbar {
                ToolbarItem { Button("Add Host", systemImage: "plus") { editing = Host(name: "", os: .windows, address: "") } }
            }
            .onChange(of: selection) { _, id in
                if let id, let h = library.host(id) { activeHost = h; selection = nil }
            }
        } detail: {
            Group {
                if library.hosts.isEmpty {
                    emptyState
                } else {
                    ScrollView {
                        LazyVGrid(columns: [GridItem(.adaptive(minimum: 280, maximum: 420), spacing: 20)], spacing: 20) {
                            ForEach(library.hosts) { host in
                                HostCard(host: host) { activeHost = host }
                                    .contextMenu { hostActions(host) }
                            }
                        }
                        .padding(28)
                    }
                }
            }
            .background(.background.secondary)
        }
        .sheet(item: $editing) { HostEditor(host: $0) }
        .fullScreenCover(item: $activeHost) { SessionView(host: $0) }
        #if DEBUG
        // Dev hook for automated runs: `simctl launch … -AetherAutoConnect 100.x.y.z`
        .onAppear {
            if let addr = UserDefaults.standard.string(forKey: "AetherAutoConnect"), activeHost == nil {
                activeHost = Host(name: addr, os: .windows, address: addr)
            }
        }
        #endif
    }

    @ViewBuilder private func hostActions(_ host: Host) -> some View {
        Button("Connect", systemImage: "play.fill") { activeHost = host }
        Button("Edit", systemImage: "pencil") { editing = host }
        Button("Remove", systemImage: "trash", role: .destructive) { library.remove(host.id) }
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
    let connect: () -> Void

    var body: some View {
        Button(action: connect) {
            ZStack(alignment: .bottomLeading) {
                // Last-frame thumbnail goes here (blurred). Gradient placeholder for now.
                LinearGradient(colors: [.indigo, .teal], startPoint: .topLeading, endPoint: .bottomTrailing)
                    .aspectRatio(16 / 10, contentMode: .fit)

                HStack(spacing: 12) {
                    Image(systemName: host.symbol).font(.title2)
                    VStack(alignment: .leading, spacing: 2) {
                        Text(host.name).font(.headline)
                        Text(host.address).font(.caption.monospaced()).foregroundStyle(.secondary)
                    }
                    Spacer()
                    Image(systemName: "arrow.right.circle.fill").font(.title2)
                }
                .padding(.horizontal, 16).padding(.vertical, 12)
                .glassEffect(.regular.interactive(), in: .rect(cornerRadius: 18))
                .padding(10)
            }
            .clipShape(.rect(cornerRadius: 26))
        }
        .buttonStyle(.plain)
        .hoverEffect(.lift)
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
                    Text("Use the host's Tailscale IP or MagicDNS name. Port 9777 unless you add one.")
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
        .presentationDetents([.medium])
    }
}

#Preview { LibraryView().environment(HostLibrary.preview) }
