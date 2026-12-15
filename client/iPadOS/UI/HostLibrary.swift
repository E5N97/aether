import SwiftUI

struct Host: Identifiable, Hashable {
    enum OS: String { case windows, macOS }
    enum Path: Hashable { case direct, relay, offline }

    let id: String          // Tailscale stable node ID
    var name: String
    var os: OS
    var tailnetAddress: String
    var path: Path
    var paired: Bool

    var symbol: String { os == .windows ? "pc" : "macbook" }
}

@MainActor @Observable
final class HostLibrary {
    var hosts: [Host]
    init(hosts: [Host]) { self.hosts = hosts }
    func host(_ id: Host.ID) -> Host? { hosts.first { $0.id == id } }

    /// Sample data so the Liquid Glass UI can be designed in Xcode Previews before the host exists.
    static let preview = HostLibrary(hosts: [
        Host(id: "n1", name: "Studio PC", os: .windows, tailnetAddress: "100.85.176.71", path: .direct, paired: true),
        Host(id: "n2", name: "MacBook Air", os: .macOS, tailnetAddress: "100.64.0.2", path: .relay, paired: true),
        Host(id: "n3", name: "Workstation", os: .windows, tailnetAddress: "100.64.0.3", path: .offline, paired: false),
    ])
}
