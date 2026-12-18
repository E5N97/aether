import AetherCore
import Foundation

/// Live reachability of each saved host, from a QUIC handshake probe (`aether_probe`). A probe
/// proves the Aether host process is listening, not just that the machine pings; it never
/// disturbs a running session. The host answers with its name and every address it has
/// (Tailscale and LAN, IPv4 and IPv6); if the saved address stops answering, the others are
/// tried, so the iPad still finds the PC on the local network when Tailscale is off.
@MainActor @Observable
final class HostStatus {
    enum Reachability: Equatable {
        case unknown
        /// `via`: the address that answered.
        case online(rttMs: Double, via: String)
        case offline
        /// It answered, but with a key other than the one pinned at pairing. `via`: that address.
        case identityChanged(via: String)

        var isOnline: Bool { if case .online = self { true } else { false } }
        var via: String? {
            switch self {
            case .online(_, let v), .identityChanged(let v): v
            default: nil
            }
        }
    }

    struct Info: Decodable, Equatable, Sendable {
        var name: String
        var os: String
        var virtual_display: Bool
        var addresses: [HostAddress]
        /// False: the host does not know this device and sent only its name. Nil from hosts
        /// older than pairing.
        var paired: Bool? = nil
        var fingerprint: String? = nil
    }

    private(set) var states: [Host.ID: Reachability] = [:]
    private(set) var infos: [Host.ID: Info] = [:]
    /// Round trip per address, from the last check of each.
    private(set) var addressRTT: [String: Double] = [:]
    @ObservationIgnored var onInfo: (Host.ID, Info) -> Void = { _, _ in }
    @ObservationIgnored private var inFlight: Set<Host.ID> = []

    func state(_ id: Host.ID) -> Reachability { states[id] ?? .unknown }

    /// Best address to connect to right now: the one that last answered, else the saved one.
    func bestAddress(_ host: Host) -> String { state(host.id).via ?? host.address }

    /// Probe every host in parallel; each result lands as soon as it is known.
    func refresh(_ hosts: [Host]) async {
        await withTaskGroup(of: Void.self) { group in
            for host in hosts where !inFlight.contains(host.id) {
                inFlight.insert(host.id)
                let (id, candidates, pin) = (host.id, host.allAddresses, HostPins.pin(for: host.id))
                // Same network as the PC? Then go direct: a LAN address skips Tailscale's VPN
                // (on iPadOS every packet passes through its app), which costs round-trip time
                // and adds jitter to video and audio.
                let lan = host.knownAddresses.filter { $0.kind == "lan" }.sorted { !$0.isIPv6 && $1.isIPv6 }.map(\.ip)
                group.addTask { [weak self] in
                    if let hit = await Self.firstAnswer(lan, pin: pin) {
                        await MainActor.run { [hit] in
                            guard let self else { return }
                            self.inFlight.remove(id)
                            if hit.1.us == Self.probeKeyChanged {
                                self.states[id] = .identityChanged(via: hit.0)
                                return
                            }
                            self.states[id] = .online(rttMs: Double(hit.1.us) / 1000, via: hit.0)
                            self.addressRTT[hit.0] = Double(hit.1.us) / 1000
                            if let info = hit.1.info, self.infos[id] != info {
                                self.infos[id] = info
                                self.onInfo(id, info)
                            }
                        }
                        return
                    }
                    // Otherwise the saved address first; the rest only if it does not answer.
                    var result = await Self.probe(candidates[0], pin: pin)
                    var via = candidates[0]
                    if result.us == Self.probeNoAnswer, candidates.count > 1 {
                        if let hit = await Self.firstAnswer(Array(candidates.dropFirst()), pin: pin) { (via, result) = hit }
                    }
                    await MainActor.run { [result, via] in
                        guard let self else { return }
                        self.inFlight.remove(id)
                        if result.us == Self.probeKeyChanged {
                            self.states[id] = .identityChanged(via: via)
                        } else if result.us >= 0 {
                            self.states[id] = .online(rttMs: Double(result.us) / 1000, via: via)
                            self.addressRTT[via] = Double(result.us) / 1000
                        } else {
                            self.states[id] = .offline
                        }
                        if let info = result.info, self.infos[id] != info {
                            self.infos[id] = info
                            self.onInfo(id, info)
                        }
                    }
                }
            }
        }
    }

    /// Check each of a host's addresses (for the long-press menu).
    func probeAll(_ host: Host) async {
        await withTaskGroup(of: (String, Int64).self) { group in
            let pin = HostPins.pin(for: host.id)
            for a in host.allAddresses { group.addTask { (a, await Self.probe(a, pin: pin).us) } }
            for await (a, us) in group {
                if us >= 0 { addressRTT[a] = Double(us) / 1000 } else { addressRTT.removeValue(forKey: a) }
            }
        }
    }

    /// Re-check every 5 s while the caller's task is alive (tie it to the view with `.task`).
    func monitor(_ hosts: @escaping @MainActor () -> [Host]) async {
        while !Task.isCancelled {
            await refresh(hosts())
            try? await Task.sleep(for: .seconds(5))
        }
    }

    /// `aether_probe` results that are not a round trip.
    nonisolated static let probeNoAnswer: Int64 = -1
    nonisolated static let probeKeyChanged: Int64 = -2

    /// The first address that answers at all (a host with the wrong key counts: it is there).
    private nonisolated static func firstAnswer(_ addrs: [String], pin: String?) async -> (String, (us: Int64, info: Info?))? {
        await withTaskGroup(of: (String, (us: Int64, info: Info?)).self) { group in
            for a in addrs { group.addTask { (a, await probe(a, pin: pin)) } }
            for await (a, r) in group where r.us != probeNoAnswer {
                group.cancelAll()
                return (a, r)
            }
            return nil
        }
    }

    /// One-off check of an address (the editor's "Test Connection"): RTT in ms and the host's name.
    nonisolated static func check(_ address: String) async -> (rttMs: Double, name: String?)? {
        let r = await probe(address, pin: nil)
        return r.us >= 0 ? (Double(r.us) / 1000, r.info?.name) : nil
    }

    #if DEBUG
    /// Fixed states for the `-AetherDemo` launch argument (nothing is probed).
    func showDemo(_ hosts: [Host]) {
        for (i, h) in hosts.enumerated() {
            states[h.id] = i == 2 ? .offline : .online(rttMs: i == 0 ? 2.3 : 14.0, via: h.address)
        }
    }
    #endif

    /// Blocking C call, so it runs on a background thread.
    private nonisolated static func probe(_ address: String, pin: String?) async -> (us: Int64, info: Info?) {
        await withCheckedContinuation { cont in
            DispatchQueue.global(qos: .utility).async {
                var buf = [CChar](repeating: 0, count: 4096)
                let us = pin.withOptionalCString { aether_probe(address, $0, 1500, &buf, buf.count) }
                let json = String(cString: buf)
                let info = json.isEmpty ? nil : try? JSONDecoder().decode(Info.self, from: Data(json.utf8))
                cont.resume(returning: (us, info))
            }
        }
    }
}
