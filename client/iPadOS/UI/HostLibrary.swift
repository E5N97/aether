import SwiftUI

/// One way to reach a host, as the host itself reports it (probe → HostInfo).
struct HostAddress: Codable, Hashable, Sendable {
    var ip: String
    /// "tailscale" | "lan"
    var kind: String
    var interface: String

    var isIPv6: Bool { ip.contains(":") }
    var label: String { (kind == "tailscale" ? "Tailscale" : "Local network") + (isIPv6 ? " · IPv6" : " · IPv4") }
    var symbol: String { kind == "tailscale" ? "point.3.filled.connected.trianglepath.dotted" : "wifi" }
}

/// What the host should show. Everything but `.mirror` gives Windows a display of its own.
enum StreamResolution: String, Codable, CaseIterable, Identifiable, Sendable {
    case native, balanced, custom, mirror
    var id: Self { self }
    var title: String {
        switch self {
        case .native: "Match iPad"
        case .balanced: "Balanced (75%)"
        case .custom: "Custom"
        case .mirror: "Mirror PC display"
        }
    }
}

struct Host: Identifiable, Hashable, Codable, Sendable {
    enum OS: String, Codable, CaseIterable, Sendable { case windows, macOS }

    var id: String = UUID().uuidString
    var name: String
    var os: OS
    /// Tailscale IP, LAN IP (v4 or v6) or MagicDNS name, optionally with `:port` (default 9777).
    var address: String
    /// Every address the host reported on its last probe.
    var knownAddresses: [HostAddress] = []
    var resolution: StreamResolution = .native
    var customWidth = 2752
    var customHeight = 2064
    var refreshHz = 120
    /// Turn the PC's own monitors off while streaming (only the iPad display stays on).
    var monitorsOff = true
    /// ⌘ on the iPad keyboard acts as Ctrl on the PC (⌘C copies), Ctrl becomes the Windows key.
    var swapCommandControl = true

    var symbol: String { os == .windows ? "pc" : "macbook" }

    init(id: String = UUID().uuidString, name: String, os: OS, address: String) {
        self.id = id
        self.name = name
        self.os = os
        self.address = address
    }

    // Saved hosts from older builds lack the newer fields: fill in defaults.
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        name = try c.decode(String.self, forKey: .name)
        os = try c.decode(OS.self, forKey: .os)
        address = try c.decode(String.self, forKey: .address)
        knownAddresses = try c.decodeIfPresent([HostAddress].self, forKey: .knownAddresses) ?? []
        resolution = try c.decodeIfPresent(StreamResolution.self, forKey: .resolution) ?? .native
        customWidth = try c.decodeIfPresent(Int.self, forKey: .customWidth) ?? 2752
        customHeight = try c.decodeIfPresent(Int.self, forKey: .customHeight) ?? 2064
        refreshHz = try c.decodeIfPresent(Int.self, forKey: .refreshHz) ?? 120
        monitorsOff = try c.decodeIfPresent(Bool.self, forKey: .monitorsOff) ?? true
        swapCommandControl = try c.decodeIfPresent(Bool.self, forKey: .swapCommandControl) ?? true
    }

    /// The saved address plus every reported one, without duplicates, saved address first.
    var allAddresses: [String] {
        var seen = Set<String>()
        return ([address] + knownAddresses.map(\.ip)).filter { seen.insert($0).inserted }
    }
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

    func update(_ id: Host.ID, _ change: (inout Host) -> Void) {
        guard let i = hosts.firstIndex(where: { $0.id == id }) else { return }
        var h = hosts[i]
        change(&h)
        guard h != hosts[i] else { return }
        hosts[i] = h
        save()
    }

    /// Remember what a probe told us about the host.
    func learn(_ id: Host.ID, _ info: HostStatus.Info) {
        update(id) { $0.knownAddresses = info.addresses }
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
