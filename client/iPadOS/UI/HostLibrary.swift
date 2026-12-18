import SwiftUI

/// One way to reach a host, as the host itself reports it (probe → HostInfo).
struct HostAddress: Codable, Hashable, Sendable {
    var ip: String
    /// "tailscale" | "lan"
    var kind: String
    var interface: String
    /// LAN adapters only (hosts from before this field have none until their next probe).
    var mac: String? = nil

    var isIPv6: Bool { ip.contains(":") }
    var label: String { (kind == "tailscale" ? "Tailscale" : "Local network") + (isIPv6 ? " · IPv6" : " · IPv4") }
    var symbol: String { kind == "tailscale" ? "point.3.filled.connected.trianglepath.dotted" : "wifi" }
}

/// What the host should show. Everything but `.mirror` gives Windows a display of its own.
enum StreamResolution: String, Codable, CaseIterable, Identifiable, Sendable {
    case native, balanced, custom, mirror
    var id: Self { self }
    @MainActor var title: String {
        switch self {
        case .native: "Match \(Device.noun)"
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

    var symbol: String { os == .windows ? "display" : "macbook" }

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

    /// The PC's LAN network card, for Wake-on-LAN.
    var wakeMAC: String? { knownAddresses.compactMap(\.mac).first { !$0.isEmpty } }
    /// Its LAN IPv4 addresses (where the wake packet is aimed).
    var lanIPv4: [String] { knownAddresses.filter { $0.kind == "lan" && !$0.isIPv6 }.map(\.ip) }

    /// The saved address plus every reported one, without duplicates, saved address first.
    var allAddresses: [String] {
        var seen = Set<String>()
        return ([address] + knownAddresses.map(\.ip)).filter { seen.insert($0).inserted }
    }

    /// How `ip` reaches this host: "Tailscale", "LAN" or "WAN" (for the HUD and the host's log).
    func pathKind(_ ip: String) -> String {
        if let k = knownAddresses.first(where: { $0.ip == ip })?.kind { return k == "tailscale" ? "Tailscale" : "LAN" }
        return Self.guessPath(ip)
    }

    static func guessPath(_ address: String) -> String {
        var a = address.lowercased()
        if a.hasPrefix("["), let end = a.firstIndex(of: "]") {
            a = String(a[a.index(after: a.startIndex)..<end])
        } else if a.filter({ $0 == ":" }).count == 1, let c = a.firstIndex(of: ":") {
            a = String(a[..<c])   // host:port
        }
        if a.hasSuffix(".ts.net") || a.hasPrefix("fd7a:115c:a1e0") { return "Tailscale" }
        let o = a.split(separator: ".").compactMap { Int($0) }
        if o.count == 4 {
            if o[0] == 100, (64...127).contains(o[1]) { return "Tailscale" }
            if o[0] == 10 || (o[0] == 192 && o[1] == 168) || (o[0] == 172 && (16...31).contains(o[1]))
                || (o[0] == 169 && o[1] == 254) || o[0] == 127 { return "LAN" }
            return "WAN"
        }
        if a.contains(":") { return a.hasPrefix("fe80") || a.hasPrefix("fd") || a.hasPrefix("fc") ? "LAN" : "WAN" }
        return a.contains(".") ? "WAN" : "LAN"   // bare names resolve on the local network
    }

    /// "Tailscale" / "Local network" / "Internet", for the library.
    func pathLabel(_ ip: String) -> String {
        switch pathKind(ip) {
        case "Tailscale": "Tailscale"
        case "LAN": "Local network"
        default: "Internet"
        }
    }
}

/// Hosts the user has added, persisted in UserDefaults. Each host's pinned key is in [`HostPins`].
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
        // A host that has not paired this device sends only its name: keep what we knew.
        guard info.paired != false else { return }
        update(id) { $0.knownAddresses = info.addresses }
    }

    func remove(_ id: Host.ID) {
        hosts.removeAll { $0.id == id }
        if defaults != nil { HostPins.clear(id) }
        save()
    }

    private func save() {
        guard let defaults, let data = try? JSONEncoder().encode(hosts) else { return }
        defaults.set(data, forKey: Self.key)
    }

    /// Sample data for Xcode Previews and the `-AetherDemo` launch argument. Documentation
    /// addresses (RFC 5737): nothing ever answers on them.
    static var preview: HostLibrary {
        HostLibrary(hosts: [
            Host(id: "demo-studio", name: "Studio PC", os: .windows, address: "100.64.0.10"),
            Host(id: "demo-office", name: "Office Workstation", os: .windows, address: "192.168.1.20"),
            Host(id: "demo-mac", name: "MacBook Air", os: .macOS, address: "192.0.2.30"),
        ])
    }
}
