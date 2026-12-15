import AetherCore
import Foundation
import QuartzCore
import UIKit
import os

/// The hot path, off the main thread: Rust core (QUIC, reassembly, FEC) → VideoToolbox → Metal.
///
/// Callbacks from the core arrive on its network thread. Each access unit is decoded right there,
/// synchronously, and handed to the renderer, with no queue in between.
final class StreamPipeline: @unchecked Sendable {
    typealias EventHandler = @Sendable (_ kind: Int, _ text: String, _ stats: AetherStats) -> Void

    let telemetry = Telemetry()
    private let renderer = OSAllocatedUnfairLock<StreamRenderer?>(initialState: nil)
    private var handle: OpaquePointer?          // AetherSession*, touched only on the main actor
    private var onEvent: EventHandler = { _, _, _ in }
    private var decoder: VideoDecoder!
    // Network thread only:
    private var timing = FrameTiming(encodeMs: 0, arrived: 0)
    private var lastKeyframeRequest = 0.0

    init() {
        decoder = VideoDecoder(
            output: { [unowned self] pixelBuffer, _ in
                var t = timing
                t.decoded = CACurrentMediaTime()
                renderer.withLock { $0 }?.submit(pixelBuffer, timing: t)
            },
            onError: { [unowned self] _ in requestKeyframe(throttled: true) })
    }

    func attach(_ r: StreamRenderer) { renderer.withLock { $0 = r } }

    func connect(address: String, deviceName: String, onEvent: @escaping EventHandler) {
        precondition(handle == nil)
        self.onEvent = onEvent
        let ctx = Unmanaged.passUnretained(self).toOpaque()
        handle = aether_connect(address, 0, deviceName, ctx,
            { ctx, frame in
                guard let ctx, let frame else { return }
                Unmanaged<StreamPipeline>.fromOpaque(ctx).takeUnretainedValue().handle(frame: frame.pointee)
            },
            { ctx, kind, text, stats in
                guard let ctx, let stats else { return }
                let s = text.map { String(cString: $0) } ?? ""
                Unmanaged<StreamPipeline>.fromOpaque(ctx).takeUnretainedValue().handle(event: Int(kind), s, stats.pointee)
            })
    }

    /// Take the core handle (main actor), then free it with `disconnect` off the main thread:
    /// that blocks until the network thread has exited (≈ 100 ms).
    func detach() -> Unchecked<OpaquePointer>? {
        defer { handle = nil }
        return handle.map(Unchecked.init)
    }

    static func disconnect(_ h: Unchecked<OpaquePointer>) { aether_disconnect(h.value) }

    /// After the app comes back from the background: VideoToolbox sessions do not survive it.
    func resumeAfterBackground() {
        decoder.reset()
        requestKeyframe(throttled: false)
    }

    private func requestKeyframe(throttled: Bool) {
        let now = CACurrentMediaTime()
        if throttled && now - lastKeyframeRequest < 0.1 { return }
        lastKeyframeRequest = now
        if let handle { aether_request_keyframe(handle) }
    }

    // MARK: network thread

    private func handle(frame f: AetherFrame) {
        timing = FrameTiming(encodeMs: Double(Int64(f.encode_us) - Int64(f.capture_us)) / 1000,
                             arrived: CACurrentMediaTime())
        let codec: VideoDecoder.Codec = f.codec == 1 ? .hevc : .h264
        let data = Data(bytes: f.data, count: f.len)
        do {
            try decoder.decode(annexB: data, codec: codec, frameID: f.frame_id)
        } catch {
            requestKeyframe(throttled: true)
        }
    }

    private func handle(event kind: Int, _ text: String, _ stats: AetherStats) {
        if kind == AETHER_EVENT_STATS { telemetry.setNetwork(rttMs: Double(stats.rtt_us) / 1000) }
        if kind == AETHER_EVENT_VIDEO { telemetry.setCodec(text) }
        onEvent(kind, text, stats)
    }
}

/// UI-facing state of one remote session.
@MainActor @Observable
final class StreamSession {
    enum Phase: Equatable {
        case connecting
        case streaming
        case failed(String)
        case ended
    }

    let host: Host
    private(set) var phase: Phase = .connecting
    private(set) var stats = LatencyStats.empty
    private(set) var videoLabel = ""
    private(set) var fingerprint = ""
    @ObservationIgnored let pipeline = StreamPipeline()
    @ObservationIgnored private var hudTimer: Timer?
    @ObservationIgnored private var started = false

    init(host: Host) { self.host = host }

    var onPresented: @Sendable (FrameTiming, CFTimeInterval) -> Void {
        { [telemetry = pipeline.telemetry] t, at in telemetry.presented(t, at: at) }
    }

    func start() {
        guard !started else { return }
        started = true
        phase = .connecting
        pipeline.connect(address: host.address, deviceName: UIDevice.current.name) { [weak self] kind, text, stats in
            Task { @MainActor in self?.handle(kind, text, stats) }
        }
        hudTimer = Timer.scheduledTimer(withTimeInterval: 0.25, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, self.phase == .streaming else { return }
                self.stats = self.pipeline.telemetry.snapshot()
            }
        }
    }

    func stop() {
        hudTimer?.invalidate()
        hudTimer = nil
        started = false
        guard let h = pipeline.detach() else { return }
        let p = pipeline   // must outlive the core thread, which calls back into it
        Task.detached(priority: .userInitiated) {
            StreamPipeline.disconnect(h)
            _ = p
        }
    }

    func retry() {
        stop()
        // The old core thread is shutting down on its own; a new connection gets a new core session.
        Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(250))
            start()
        }
    }

    private func handle(_ kind: Int, _ text: String, _ s: AetherStats) {
        switch kind {
        case AETHER_EVENT_CONNECTED:
            fingerprint = text
        case AETHER_EVENT_VIDEO:
            videoLabel = "\(text) · \(s.width)×\(s.height) @ \(s.stream_fps)"
            phase = .streaming
        case AETHER_EVENT_ERROR:
            stop()   // frees the core session; its thread has already finished
            phase = .failed(text)
        case AETHER_EVENT_CLOSED:
            if phase != .ended, started { phase = .failed("The host ended the session.") }
        default:
            break
        }
    }
}
