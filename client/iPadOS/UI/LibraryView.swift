import SwiftUI

/// Home: glass sidebar of tailnet devices + a grid of host cards. One tap → session.
struct LibraryView: View {
    @Environment(HostLibrary.self) private var library
    @State private var selection: Host.ID?
    @State private var activeHost: Host?

    var body: some View {
        NavigationSplitView {
            List(library.hosts, selection: $selection) { host in
                Label(host.name, systemImage: host.symbol)
                    .badge(Text(host.path.label).font(.caption2))
            }
            .navigationTitle("Aether")
            .toolbar {
                ToolbarItem { Button("Pair", systemImage: "plus") {} }
            }
        } detail: {
            ScrollView {
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 320), spacing: 24)], spacing: 24) {
                    ForEach(library.hosts) { host in
                        HostCard(host: host) { activeHost = host }
                    }
                }
                .padding(32)
            }
            .background(.background.secondary)
        }
        .fullScreenCover(item: $activeHost) { SessionView(host: $0) }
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
                        Text(host.path.label).font(.caption).foregroundStyle(.secondary)
                    }
                    Spacer()
                    Image(systemName: "arrow.right.circle.fill").font(.title2).opacity(host.path == .offline ? 0.3 : 1)
                }
                .padding(.horizontal, 18).padding(.vertical, 14)
                .glassEffect(.regular.interactive(), in: .rect(cornerRadius: 20))
                .padding(12)
            }
            .clipShape(.rect(cornerRadius: 28))
        }
        .buttonStyle(.plain)
        .disabled(host.path == .offline)
        .hoverEffect(.lift)
    }
}

extension Host.Path {
    var label: String {
        switch self {
        case .direct: "Direct"
        case .relay: "Relayed"
        case .offline: "Offline"
        }
    }
}

#Preview { LibraryView().environment(HostLibrary.preview) }
