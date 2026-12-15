import Foundation
import os

/// Per-stage timings in milliseconds, p50/p95 only (never averages).
///
/// The host and the iPad have different clocks, so glass-to-glass is assembled from pieces that
/// are each measured on one clock: capture→encoded on the host, half the QUIC RTT for the
/// network, and arrival→on-screen on the iPad.
struct LatencyStats: Sendable {
    struct Stage: Sendable { let name: String; let p50: Double; let p95: Double }

    var stages: [Stage]
    var fps: Int
    var codec: String
    var rttMs: Double

    var total: Stage? { stages.first { $0.name == "Total" } }
    var endToEnd: Double { total?.p50 ?? 0 }
    var summary: String {
        guard fps > 0 else { return "Waiting for video…" }
        return "\(endToEnd.formatted(.number.precision(.fractionLength(1)))) ms · \(fps) fps · \(codec)"
    }

    static let empty = LatencyStats(stages: [], fps: 0, codec: "", rttMs: 0)

    static let preview = LatencyStats(
        stages: [
            .init(name: "Capture + encode", p50: 4.7, p95: 4.8),
            .init(name: "Network (½ RTT)", p50: 1.1, p95: 2.0),
            .init(name: "Decode", p50: 1.4, p95: 1.8),
            .init(name: "Wait for refresh", p50: 2.1, p95: 4.0),
            .init(name: "Render → glass", p50: 8.3, p95: 9.0),
            .init(name: "Total", p50: 11.4, p95: 16.9),
        ],
        fps: 120, codec: "HEVC", rttMs: 2.2)
}

/// Fixed-size ring of samples; percentiles computed off the hot path (HUD refresh, 4 Hz).
struct StageRecorder {
    private var samples: [Double]
    private var next = 0
    private var filled = false

    init(capacity: Int = 512) { samples = .init(repeating: 0, count: capacity) }

    mutating func record(_ ms: Double) {
        samples[next] = ms
        next = (next + 1) % samples.count
        if next == 0 { filled = true }
    }

    func percentile(_ p: Double) -> Double {
        let n = filled ? samples.count : next
        guard n > 0 else { return 0 }
        let sorted = samples[0..<n].sorted()
        return sorted[min(n - 1, Int(Double(n - 1) * p + 0.5))]
    }

    func stage(_ name: String) -> LatencyStats.Stage {
        .init(name: name, p50: percentile(0.5), p95: percentile(0.95))
    }
}

/// Timestamps one frame carries from arrival to the screen (CACurrentMediaTime seconds).
struct FrameTiming: Sendable {
    var encodeMs: Double
    var arrived: Double
    var decoded: Double = 0
    /// GPU work submitted (after waiting for the refresh slot).
    var committed: Double = 0
}

/// Thread-safe sink for per-frame timings. Written from the network/decode thread and the Metal
/// completion handler; read by the HUD four times a second.
final class Telemetry: Sendable {
    private struct State {
        var encode = StageRecorder(), decode = StageRecorder(), wait = StageRecorder(), glass = StageRecorder(),
            total = StageRecorder()
        var halfRttMs = 0.0
        var presented = 0
        var lastSnapshot = Date()
        var lastPresented = 0
        var codec = ""
    }
    private let state = OSAllocatedUnfairLock(initialState: State())

    func setNetwork(rttMs: Double) { state.withLock { $0.halfRttMs = rttMs / 2 } }
    func setCodec(_ c: String) { state.withLock { $0.codec = c } }

    func presented(_ t: FrameTiming, at presentedTime: Double) {
        let decodeMs = (t.decoded - t.arrived) * 1000
        let displayMs = (presentedTime - t.decoded) * 1000
        guard decodeMs >= 0, displayMs >= 0, displayMs < 1000 else { return }
        state.withLock { s in
            s.encode.record(t.encodeMs)
            s.decode.record(decodeMs)
            // Display = waiting for the next refresh slot + rendering, then compositor → glass.
            s.wait.record(max(0, (t.committed - t.decoded) * 1000))
            s.glass.record(max(0, (presentedTime - t.committed) * 1000))
            s.total.record(t.encodeMs + s.halfRttMs + decodeMs + displayMs)
            s.presented += 1
        }
    }

    func snapshot() -> LatencyStats {
        state.withLock { s in
            let now = Date()
            let dt = now.timeIntervalSince(s.lastSnapshot)
            let fps = dt > 0 ? Int((Double(s.presented - s.lastPresented) / dt).rounded()) : 0
            s.lastSnapshot = now
            s.lastPresented = s.presented
            return LatencyStats(
                stages: [
                    s.encode.stage("Capture + encode"),
                    .init(name: "Network (½ RTT)", p50: s.halfRttMs, p95: s.halfRttMs),
                    s.decode.stage("Decode"),
                    s.wait.stage("Wait for refresh"),
                    s.glass.stage("Render → glass"),
                    s.total.stage("Total"),
                ],
                fps: fps, codec: s.codec, rttMs: s.halfRttMs * 2)
        }
    }
}
