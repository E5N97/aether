import Foundation
import os

/// One second-ish view of the stream, as the HUD shows it and the host receives it.
///
/// The PC and this device have different clocks, so end-to-end latency is assembled from pieces
/// that are each measured on one clock:
///   host      capture → encoded, both host (QPC) timestamps carried in the frame header
///   network   half the QUIC round trip (≈ one way: assumes the path is symmetric)
///   decode    arrival → decoded, here
///   queue     decoded → handed to the display (waiting for the next refresh slot), here
///   render    handed to the display → presented (GPU + compositor + scan-out), here; exact on
///             Metal, estimated to the refresh on the video layer (see VideoLayerRenderer). The
///             panel's own pixel response comes after this and is not measured.
/// No cross-clock subtraction happens anywhere, so no clock offset is needed.
struct LatencyStats: Sendable, Equatable {
    struct Figure: Sendable, Equatable {
        var avg: Double
        var p95: Double
        static let zero = Figure(avg: 0, p95: 0)
    }

    var host = Figure.zero
    var network = Figure.zero
    var decode = Figure.zero
    var queue = Figure.zero
    var render = Figure.zero
    var total = Figure.zero
    /// Per-frame host + network + decode: its p95 is the real p95 of the stream latency.
    var streamFrame = Figure.zero
    var rttMs = 0.0
    /// Standard deviation of the round trip over the last ten seconds.
    var rttVarMs = 0.0
    /// Frames on glass per second.
    var fps = 0.0
    /// Frames received from the network per second.
    var networkFps = 0.0
    var mbps = 0.0
    /// Frames lost in the last second (not recoverable by FEC), percent of frames sent.
    var lossPercent = 0.0
    var delivered: UInt64 = 0
    var dropped: UInt64 = 0
    var recovered: UInt64 = 0
    var width = 0
    var height = 0
    var refreshHz = 0
    var codec = ""
    var path = ""
    /// "Air Protocol" (the video layer) or "Metal".
    var renderer = ""
    /// Set when "render" is an estimate rather than a measurement: what it is instead.
    var renderNote: String?
    var audioBufferMs = 0.0
    var audioUnderruns = 0

    var hasVideo: Bool { fps > 0 || delivered > 0 }

    static let empty = LatencyStats()

    // MARK: rating

    enum Rating: Int, Sendable, Comparable, CaseIterable {
        case excellent, good, fair, poor
        static func < (a: Self, b: Self) -> Bool { a.rawValue < b.rawValue }
        var title: String {
            switch self {
            case .excellent: "Excellent"
            case .good: "Good"
            case .fair: "Fair"
            case .poor: "Poor"
            }
        }
        /// Stream latency (average, p95) and frame loss limits (inclusive) for this rating.
        var limits: (avgMs: Double, p95Ms: Double, lossPercent: Double) {
            switch self {
            case .excellent: (12, 20, 0.5)
            case .good: (20, 30, 2)
            case .fair: (35, 50, 5)
            case .poor: (.infinity, .infinity, 100)
            }
        }
        var rule: String {
            switch self {
            case .poor: "worse than Fair"
            default:
                "≤ \(Int(limits.avgMs)) ms · p95 ≤ \(Int(limits.p95Ms)) · loss ≤ \(limits.lossPercent.formatted()) %"
            }
        }
    }

    /// What Moonlight / Sunshine overlays add up: host processing + network (one way) + decode,
    /// i.e. until the frame is ready to show. The display's own refresh (render: one to two 120 Hz
    /// refreshes on top) is excluded, as in those overlays, so the numbers line up with theirs.
    /// The p95 is taken over per-frame sums: adding each stage's p95 overstates it, as the stages
    /// rarely spike on the same frame (that sum is only the fallback before any frame is timed).
    var stream: Figure {
        .init(avg: host.avg + network.avg + decode.avg,
              p95: streamFrame.p95 > 0 ? streamFrame.p95 : host.p95 + network.p95 + decode.p95)
    }

    /// The best rating whose average and loss limits hold, one step lower if its p95 limit
    /// doesn't: occasional spikes (a busy host GPU) cost one level, not a fall straight to Poor.
    var rating: Rating {
        let base = Rating.allCases.first { r in
            stream.avg <= r.limits.avgMs && lossPercent <= r.limits.lossPercent
        } ?? .poor
        guard stream.p95 > base.limits.p95Ms, let lower = Rating(rawValue: base.rawValue + 1) else { return base }
        return lower
    }

    // MARK: samples

    static let preview = LatencyStats(
        host: .init(avg: 4.7, p95: 5.2), network: .init(avg: 1.1, p95: 1.6),
        decode: .init(avg: 1.4, p95: 1.9), queue: .init(avg: 2.1, p95: 4.0),
        render: .init(avg: 8.3, p95: 9.0), total: .init(avg: 17.6, p95: 21.3),
        rttMs: 2.2, rttVarMs: 0.4, fps: 120, networkFps: 120, mbps: 62.4, lossPercent: 0,
        delivered: 48_213, dropped: 3, recovered: 41, width: 2752, height: 2064, refreshHz: 120,
        codec: "HEVC", path: "Tailscale", renderer: "Air Protocol", audioBufferMs: 15, audioUnderruns: 0)
}

/// Fixed-size ring of samples; percentiles computed off the hot path (HUD refresh, 4 Hz).
struct StageRecorder {
    private var samples: [Double]
    private var next = 0
    private var filled = false

    init(capacity: Int = 512) { samples = .init(repeating: 0, count: capacity) }

    private var count: Int { filled ? samples.count : next }

    mutating func record(_ ms: Double) {
        samples[next] = ms
        next = (next + 1) % samples.count
        if next == 0 { filled = true }
    }

    func percentile(_ p: Double) -> Double {
        let n = count
        guard n > 0 else { return 0 }
        let sorted = samples[0..<n].sorted()
        return sorted[min(n - 1, Int(Double(n - 1) * p + 0.5))]
    }

    var mean: Double {
        let n = count
        return n > 0 ? samples[0..<n].reduce(0, +) / Double(n) : 0
    }

    var standardDeviation: Double {
        let n = count
        guard n > 1 else { return 0 }
        let m = mean
        return (samples[0..<n].reduce(0) { $0 + ($1 - m) * ($1 - m) } / Double(n - 1)).squareRoot()
    }

    var figure: LatencyStats.Figure { .init(avg: mean, p95: percentile(0.95)) }
}

/// Timestamps one frame carries from arrival to the screen (CACurrentMediaTime seconds).
struct FrameTiming: Sendable {
    /// capture → encoded on the host (host clock), ms.
    var encodeMs: Double
    var arrived: Double
    var decoded: Double = 0
    /// Handed to the display: Metal work committed (after waiting for the refresh slot), or
    /// enqueued on the video layer.
    var committed: Double = 0
}

/// Thread-safe sink for per-frame timings. Written from the network/decode thread and the Metal
/// completion handler; read by the HUD four times a second and the host report once a second.
final class Telemetry: Sendable {
    /// Cumulative counters from the core's once-a-second Stats event.
    struct NetworkSample: Sendable {
        var rttMs: Double
        var frames: UInt64
        var bytes: UInt64
        var recovered: UInt64
        var dropped: UInt64
        var width: Int
        var height: Int
    }

    private struct State {
        var host = StageRecorder(), decode = StageRecorder(), queue = StageRecorder(), render = StageRecorder(),
            total = StageRecorder(), stream = StageRecorder()
        var rtt = StageRecorder(capacity: 10)
        var halfRttMs = 0.0
        var presented = 0
        var fpsSince = Date()
        var fpsFrom = 0
        var fps = 0.0
        var last: (sample: NetworkSample, at: Date)?
        var mbps = 0.0, lossPercent = 0.0, networkFps = 0.0
        var delivered: UInt64 = 0, dropped: UInt64 = 0, recovered: UInt64 = 0
        var width = 0, height = 0, refreshHz = 0
        var codec = ""
        var path = ""
    }
    private let state = OSAllocatedUnfairLock(initialState: State())

    func setCodec(_ c: String) { state.withLock { $0.codec = c } }
    func setPath(_ p: String) { state.withLock { $0.path = p } }
    func setVideo(width: Int, height: Int, refreshHz: Int) {
        state.withLock { $0.width = width; $0.height = height; $0.refreshHz = refreshHz }
    }

    /// Once a second, from the core's Stats event.
    func network(_ n: NetworkSample) {
        let now = Date()
        state.withLock { s in
            s.rtt.record(n.rttMs)
            s.halfRttMs = n.rttMs / 2
            if let last = s.last {
                let prev = last.sample
                let dt = now.timeIntervalSince(last.at)
                if dt > 0.2 {
                    let frames = Double(n.frames &- prev.frames), lost = Double(n.dropped &- prev.dropped)
                    s.mbps = Double(n.bytes &- prev.bytes) * 8 / dt / 1_000_000
                    s.networkFps = frames / dt
                    s.lossPercent = frames + lost > 0 ? lost / (frames + lost) * 100 : 0
                }
            }
            s.last = (n, now)
            s.delivered = n.frames
            s.dropped = n.dropped
            s.recovered = n.recovered
            if n.width > 0 { s.width = n.width; s.height = n.height }
        }
    }

    func presented(_ t: FrameTiming, at presentedTime: Double) {
        let decodeMs = (t.decoded - t.arrived) * 1000
        let displayMs = (presentedTime - t.decoded) * 1000
        guard decodeMs >= 0, displayMs >= 0, displayMs < 1000 else { return }
        state.withLock { s in
            s.host.record(t.encodeMs)
            s.decode.record(decodeMs)
            s.queue.record(max(0, (t.committed - t.decoded) * 1000))
            s.render.record(max(0, (presentedTime - t.committed) * 1000))
            s.total.record(t.encodeMs + s.halfRttMs + decodeMs + displayMs)
            s.stream.record(t.encodeMs + s.halfRttMs + decodeMs)
            s.presented += 1
        }
    }

    func snapshot(audioBufferMs: Double = 0, audioUnderruns: Int = 0) -> LatencyStats {
        state.withLock { s in
            let now = Date()
            let dt = now.timeIntervalSince(s.fpsSince)
            if dt >= 0.5 {   // several readers: only refresh the rate over a long enough window
                s.fps = Double(s.presented - s.fpsFrom) / dt
                s.fpsSince = now
                s.fpsFrom = s.presented
            }
            return LatencyStats(
                host: s.host.figure,
                network: .init(avg: s.rtt.mean / 2, p95: s.rtt.percentile(0.95) / 2),
                decode: s.decode.figure, queue: s.queue.figure, render: s.render.figure, total: s.total.figure,
                streamFrame: s.stream.figure, rttMs: s.rtt.mean, rttVarMs: s.rtt.standardDeviation,
                fps: s.fps, networkFps: s.networkFps, mbps: s.mbps, lossPercent: s.lossPercent,
                delivered: s.delivered, dropped: s.dropped, recovered: s.recovered,
                width: s.width, height: s.height, refreshHz: s.refreshHz, codec: s.codec, path: s.path,
                audioBufferMs: audioBufferMs, audioUnderruns: audioUnderruns)
        }
    }
}
