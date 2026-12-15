import AetherCore
import Foundation

/// Live reachability of each saved host, from a QUIC handshake probe (`aether_probe`). A probe
/// proves the Aether host process is listening, not just that the machine pings; the host drops
/// it silently and it never disturbs a running session.
@MainActor @Observable
final class HostStatus {
    enum Reachability: Equatable {
        case unknown
        case online(rttMs: Double)
        case offline

        var isOnline: Bool { if case .online = self { true } else { false } }
    }

    private(set) var states: [Host.ID: Reachability] = [:]
    @ObservationIgnored private var inFlight: Set<Host.ID> = []

    func state(_ id: Host.ID) -> Reachability { states[id] ?? .unknown }

    /// Probe every host in parallel; each result lands as soon as it is known.
    func refresh(_ hosts: [Host]) async {
        await withTaskGroup(of: Void.self) { group in
            for host in hosts where !inFlight.contains(host.id) {
                inFlight.insert(host.id)
                let (id, address) = (host.id, host.address)
                group.addTask { [weak self] in
                    let us = await Self.probe(address)
                    await MainActor.run {
                        guard let self else { return }
                        self.inFlight.remove(id)
                        self.states[id] = us >= 0 ? .online(rttMs: Double(us) / 1000) : .offline
                    }
                }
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

    /// Blocking C call, so it runs on a background thread.
    private nonisolated static func probe(_ address: String) async -> Int64 {
        await withCheckedContinuation { cont in
            DispatchQueue.global(qos: .utility).async {
                cont.resume(returning: aether_probe(address, 1500))
            }
        }
    }
}
