import SwiftUI

struct Host: Identifiable, Hashable, Codable, Sendable {
    enum OS: String, Codable, CaseIterable, Sendable { case windows, macOS }

    var id: String = UUID().uuidString
    var name: String
    var os: OS
    /// Tailscale IP or MagicDNS name, optionally with `:port` (default 9777).
    var address: String

    var symbol: String { os == .windows ? "pc" : "macbook" }
}

/// Hosts the user has added, persisted in UserDefaults. (Tailnet discovery arrives with pairing in M4.)
@MainActor @Observable
final class HostLibrary {
    private(set) var hosts: [Host]
    @ObservationIgnored private let defaults: UserDefaults?
    private static let key = "hosts.v1"

    init(hosts: [Host], defaults: UserDefaults? = nil) {
        self.hosts = hosts
        self.defaults = defaults
    }

    static func load(_ defaults: UserDefaults = .standard) -> HostLibrary {
        let saved = defaults.data(forKey: key).flatMap { try? JSONDecoder().decode([Host].self, from: $0) }
        return HostLibrary(hosts: saved ?? [], defaults: defaults)
    }

    func host(_ id: Host.ID) -> Host? { hosts.first { $0.id == id } }

    func upsert(_ host: Host) {
        if let i = hosts.firstIndex(where: { $0.id == host.id }) { hosts[i] = host } else { hosts.append(host) }
        save()
    }

    func remove(_ id: Host.ID) {
        hosts.removeAll { $0.id == id }
        save()
    }

    private func save() {
        guard let defaults, let data = try? JSONEncoder().encode(hosts) else { return }
        defaults.set(data, forKey: Self.key)
    }

    /// Sample data for Xcode Previews.
    static let preview = HostLibrary(hosts: [
        Host(name: "Studio PC", os: .windows, address: "100.85.176.71"),
        Host(name: "MacBook Air", os: .macOS, address: "100.70.134.19"),
    ])
}
