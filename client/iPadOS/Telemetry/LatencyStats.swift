import Foundation

/// Per-stage timings in milliseconds. Fed by StageRecorder; p50/p95 only — never averages.
struct LatencyStats: Sendable {
    struct Stage: Sendable { let name: String; let p50: Double; let p95: Double }

    var stages: [Stage]
    var fps: Int
    var codec: String
    var direct: Bool

    var endToEnd: Double { stages.first { $0.name == "Total" }?.p50 ?? 0 }
    var summary: String {
        "\(endToEnd.formatted(.number.precision(.fractionLength(1)))) ms · \(fps) fps · \(codec) · \(direct ? "direct" : "relay")"
    }

    static let preview = LatencyStats(
        stages: [
            .init(name: "Capture", p50: 1.2, p95: 1.9),
            .init(name: "Encode", p50: 2.6, p95: 3.4),
            .init(name: "Network", p50: 1.1, p95: 2.0),
            .init(name: "Decode", p50: 1.4, p95: 1.8),
            .init(name: "Render", p50: 0.6, p95: 0.9),
            .init(name: "Total", p50: 6.9, p95: 9.6),
        ],
        fps: 120, codec: "HEVC", direct: true)
}

/// Fixed-size ring of samples per stage; percentiles computed off the hot path (HUD refresh, ~4 Hz).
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
}
