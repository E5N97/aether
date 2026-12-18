import AetherCore
import Foundation
import QuartzCore
import UIKit
import os

/// The hot path, off the main thread: Rust core (QUIC, reassembly, FEC) → VideoToolbox → display.
///
/// Callbacks from the core arrive on its network thread. Each access unit is decoded right there,
/// synchronously, and handed to the renderer, with no queue in between.
final class StreamPipeline: @unchecked Sendable {
    typealias EventHandler = @Sendable (_ kind: Int, _ text: String, _ stats: AetherStats) -> Void

    let telemetry = Telemetry()
    /// Windows paints the cursor into the video itself (a window drag): the stream view hides its own.
    @MainActor var onWindowsCursor: ((Bool) -> Void)?
    /// PC sound. Fed on the network thread; thread-safe.
    let audio = AudioPlayer()
    private let renderer = OSAllocatedUnfairLock<(any FrameSink)?>(initialState: nil)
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

    func attach(_ r: any FrameSink) { renderer.withLock { $0 = r } }

    /// Which renderer shows the stream, and how its on-glass time is known (nil: measured).
    var rendererInfo: (name: String, note: String?) {
        guard let r = renderer.withLock({ $0 }) else { return ("", nil) }
        return (r.kind.shortName, r.renderNote)
    }

    /// Size of the video stream in pixels (main actor), for mapping touches onto the PC display.
    var videoSize = CGSize.zero

    /// `pin`: the host's key fingerprint saved at pairing (nil: not paired yet).
    func connect(address: String, options: AetherOptions, pin: String?, deviceName: String, clipboard: Bool, onEvent: @escaping EventHandler) {
        precondition(handle == nil)
        self.onEvent = onEvent
        let ctx = Unmanaged.passUnretained(self).toOpaque()
        audio.prepare()
        var options = options
        handle = pin.withOptionalCString { pinPtr in
          options.host_pin = pinPtr   // copied by aether_connect
          return aether_connect(address, &options, deviceName, ctx,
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
        // Audio (48 kHz stereo s16, 5 ms frames), registered before any can arrive.
        if let handle {
            aether_set_audio_callback(handle) { ctx, seq, _, pcm, frames in
                guard let ctx, let pcm else { return }
                Unmanaged<StreamPipeline>.fromOpaque(ctx).takeUnretainedValue().audio.push(seq: seq, pcm: pcm, frames: Int(frames))
            }
            // The PC's clipboard, and acks for ours.
            aether_set_clipboard_callback(handle) { ctx, kind, seq, mimes, data, lens, count in
                guard let ctx else { return }
                var items: [(String, Data)] = []
                for i in 0..<count {
                    guard let m = mimes?[i], let len = lens?[i] else { continue }
                    let bytes = data?[i].map { Data(bytes: $0, count: len) } ?? Data()
                    items.append((String(cString: m), bytes))
                }
                Unmanaged<StreamPipeline>.fromOpaque(ctx).takeUnretainedValue().onClipboard?(kind, seq, items)
            }
            aether_set_clipboard_enabled(handle, clipboard)
        }
    }

    /// The PC's clipboard (kind AETHER_CLIPBOARD_CONTENT) and acks, on the network thread.
    /// Set before `connect`.
    var onClipboard: (@Sendable (_ kind: Int32, _ seq: UInt64, _ items: [(String, Data)]) -> Void)?

    func setClipboardEnabled(_ on: Bool) {
        if let handle { aether_set_clipboard_enabled(handle, on) }
    }

    /// Send the iPad's clipboard (copied by the core before this returns). False: nothing sent
    /// (no session, or over 32 MB).
    func sendClipboard(seq: UInt64, items: [(String, Data)]) -> Bool {
        guard let handle, !items.isEmpty else { return false }
        let mimes = items.map { strdup($0.0) }
        defer { mimes.forEach { free($0) } }
        let cMimes: [UnsafePointer<CChar>?] = mimes.map { $0.map { UnsafePointer($0) } }
        let lens = items.map { $0.1.count }
        return Self.withPointers(items.map(\.1)[...], []) { ptrs in
            cMimes.withUnsafeBufferPointer { m in
                ptrs.withUnsafeBufferPointer { d in
                    lens.withUnsafeBufferPointer { l in
                        aether_send_clipboard(handle, seq, m.baseAddress, d.baseAddress, l.baseAddress, items.count)
                    }
                }
            }
        }
    }

    /// Byte pointers to every `Data`, valid inside `body` (no copies).
    private static func withPointers<R>(_ datas: ArraySlice<Data>, _ acc: [UnsafePointer<UInt8>?],
                                        _ body: ([UnsafePointer<UInt8>?]) -> R) -> R {
        guard let first = datas.first else { return body(acc) }
        return first.withUnsafeBytes { raw in
            withPointers(datas.dropFirst(), acc + [raw.bindMemory(to: UInt8.self).baseAddress], body)
        }
    }

    /// Take the core handle (main actor), then free it with `disconnect` off the main thread:
    /// that blocks until the network thread has exited (≈ 100 ms).
    func detach() -> Unchecked<OpaquePointer>? {
        defer { handle = nil }
        if let handle {
            aether_set_audio_callback(handle, nil)
            aether_set_clipboard_callback(handle, nil)
        }
        audio.stop()
        return handle.map(Unchecked.init)
    }

    static func disconnect(_ h: Unchecked<OpaquePointer>) { aether_disconnect(h.value) }

    // MARK: input (main actor; each call only queues a message for the network thread)

    func key(_ usage: UInt32, down: Bool, modifiers: UInt32) {
        if let handle { aether_send_key(handle, usage, down, modifiers) }
    }
    /// 0..1 of the stream.
    func pointer(_ x: Float, _ y: Float) {
        if let handle { aether_send_pointer(handle, x, y) }
    }
    func pointerDelta(_ dx: Float, _ dy: Float) {
        if let handle { aether_send_pointer_delta(handle, dx, dy) }
    }
    func setHostCursor(_ on: Bool) {
        if let handle { aether_set_host_cursor(handle, on) }
    }
    /// Ctrl+Alt+Del on the PC: the real secure screen (Lock, Switch user, Task Manager…).
    func secureAttention() {
        if let handle { aether_send_secure_attention(handle) }
    }
    func button(_ b: UInt32, down: Bool) {
        if let handle { aether_send_button(handle, b, down) }
    }
    func scroll(_ dx: Float, _ dy: Float) {
        if let handle { aether_send_scroll(handle, dx, dy, true) }
    }

    /// One second of statistics for the host's per-session log.
    func sendStats(_ s: LatencyStats) {
        guard let handle else { return }
        // The report has no renderer field (and the protocol is not ours to change here), so the
        // renderer rides along in the path text: "Tailscale / Video layer" in the host's log.
        let pathText = [s.path, s.renderer].filter { !$0.isEmpty }.joined(separator: " / ")
        pathText.withCString { path in
            var c = AetherClientStats(
                host_ms: Float(s.host.avg), host_p95_ms: Float(s.host.p95),
                network_ms: Float(s.network.avg),
                decode_ms: Float(s.decode.avg), decode_p95_ms: Float(s.decode.p95),
                queue_ms: Float(s.queue.avg), queue_p95_ms: Float(s.queue.p95),
                render_ms: Float(s.render.avg), render_p95_ms: Float(s.render.p95),
                total_ms: Float(s.total.avg), total_p95_ms: Float(s.total.p95),
                rtt_ms: Float(s.rttMs), rtt_var_ms: Float(s.rttVarMs),
                fps: Float(s.fps), mbps: Float(s.mbps), loss_percent: Float(s.lossPercent),
                audio_buffer_ms: Float(s.audioBufferMs),
                width: UInt32(s.width), height: UInt32(s.height), refresh_hz: UInt32(s.refreshHz),
                audio_underruns: UInt32(clamping: s.audioUnderruns),
                frames_delivered: s.delivered, frames_dropped: s.dropped, frames_recovered: s.recovered,
                path: pathText.isEmpty ? nil : path)
            aether_send_stats(handle, &c)
        }
    }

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
        if kind == AETHER_EVENT_STATS {
            telemetry.network(.init(rttMs: Double(stats.rtt_us) / 1000, frames: stats.frames, bytes: stats.bytes,
                                    recovered: stats.recovered_frames, dropped: stats.dropped_frames,
                                    width: Int(stats.width), height: Int(stats.height)))
        }
        if kind == AETHER_EVENT_VIDEO {
            telemetry.setCodec(text)
            telemetry.setVideo(width: Int(stats.width), height: Int(stats.height), refreshHz: Int(stats.stream_fps))
            audio.start()
        }
        if kind == AETHER_EVENT_CLOSED || kind == AETHER_EVENT_ERROR || kind == AETHER_EVENT_HOST_CHANGED { audio.stop() }
        onEvent(kind, text, stats)
    }
}

/// UI-facing state of one remote session.
@MainActor @Observable
final class StreamSession {
    /// The window this session streams in (its pointer and menu state).
    @ObservationIgnored weak var center: SessionCenter?
    enum Phase: Equatable {
        case connecting
        /// The PC does not know this device yet: someone there must approve it. Both screens show `code`.
        case pairing(code: String)
        /// The host presented a key other than the one pinned when it was paired. Nothing was sent.
        case hostChanged(seen: String)
        case streaming
        case failed(String)
        case ended
    }

    let host: Host
    /// The address actually used (the saved one, or another the host reported).
    let address: String
    /// "Tailscale", "LAN" or "WAN": how `address` reaches the host.
    let path: String
    private(set) var phase: Phase = .connecting
    /// Video arrived at least once: a later failure is a dropped connection, not a failed one.
    private(set) var everStreamed = false
    /// Counts connection attempts, so a new failure restarts the reconnect countdown.
    private(set) var attempt = 0
    /// The secure connection is up (host key known); video has not started yet.
    private(set) var handshakeDone = false
    private(set) var stats = LatencyStats.empty
    private(set) var videoLabel = ""
    private(set) var fingerprint = ""
    @ObservationIgnored let pipeline = StreamPipeline()
    /// The shared clipboard for this session.
    let clipboard: ClipboardSync
    @ObservationIgnored private var hudTimer: Timer?
    @ObservationIgnored private var ticks = 0
    /// The pill's two figures, averaged and refreshed every 5 s so they can be read at a glance
    /// (the detail panel stays live).
    struct Glance: Equatable { var ms = 0.0; var fps = 0.0 }
    private(set) var glance = Glance()
    @ObservationIgnored private var glanceSum = Glance()
    @ObservationIgnored private var glanceCount = 0
    @ObservationIgnored private var started = false
    /// Counts connections: events still queued from an older one (it shares this pipeline) are
    /// ignored instead of failing the new one.
    @ObservationIgnored private var generation = 0
    /// The previous connection's teardown; a reconnect waits for it, so two connections never
    /// overlap.
    @ObservationIgnored private var teardown: Task<Void, Never>?
    /// Debug: a stand-in session that never connects (UI work in the simulator).
    @ObservationIgnored let demo: Phase?

    init(host: Host, address: String? = nil, demo: Phase? = nil) {
        self.host = host
        self.address = address ?? host.address
        self.path = host.pathKind(address ?? host.address)
        self.demo = demo
        self.clipboard = ClipboardSync()
    }

    /// The stream size this device asks for, in the orientation it will be used.
    /// iPhone: always landscape (long edge across); a PC desktop in portrait is rarely wanted,
    /// and the session turns the phone sideways. iPad: the orientation it is held in now.
    static func options(for host: Host, screen: UIScreen?) -> AetherOptions {
        var o = AetherOptions(display: 0, width: 0, height: 0, refresh_hz: 0, virtual_display: false, only_display: false, host_pin: nil)
        guard host.resolution != .mirror else { return o }
        // Native panel pixels (nativeBounds is always portrait; screen.bounds follows the
        // interface orientation).
        let native = screen?.nativeBounds.size ?? CGSize(width: 2064, height: 2752)
        let phone = UIDevice.current.userInterfaceIdiom == .phone
        let portrait = !phone && (screen.map { $0.bounds.height > $0.bounds.width } ?? false)
        let long = max(native.width, native.height), short = min(native.width, native.height)
        var w = portrait ? short : long, h = portrait ? long : short
        switch host.resolution {
        case .balanced: w *= 0.75; h *= 0.75
        case .custom: w = CGFloat(host.customWidth); h = CGFloat(host.customHeight)
        default: break
        }
        // Encoders want even sizes.
        o.width = UInt32(Int(w.rounded()) & ~1)
        o.height = UInt32(Int(h.rounded()) & ~1)
        let maxHz = screen?.maximumFramesPerSecond ?? 120
        o.refresh_hz = UInt32(min(host.refreshHz, maxHz))
        o.virtual_display = true
        o.only_display = host.monitorsOff
        return o
    }

    var onPresented: @Sendable (FrameTiming, CFTimeInterval) -> Void {
        { [telemetry = pipeline.telemetry] t, at in telemetry.presented(t, at: at) }
    }

    func start() {
        guard !started else { return }
        started = true
        if let demo { startDemo(demo); return }
        phase = .connecting
        handshakeDone = false
        pipeline.telemetry.setPath(path)
        let screen = currentScreen
        generation += 1
        let gen = generation
        clipboard.attach(pipeline)
        pipeline.onClipboard = { [weak self, clipboard] kind, seq, items in
            Task { @MainActor in
                guard self?.generation == gen else { return }
                clipboard.handle(kind: kind, seq: seq, items: items)
            }
        }
        pipeline.connect(address: address, options: Self.options(for: host, screen: screen), pin: HostPins.pin(for: host.id),
                         deviceName: DeviceModel.name,
                         clipboard: clipboard.isEnabled) { [weak self] kind, text, stats in
            Task { @MainActor in
                guard let self, self.generation == gen else { return }
                self.handle(kind, text, stats)
            }
        }
        ticks = 0
        hudTimer = Timer.scheduledTimer(withTimeInterval: 0.25, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.tick() }
        }
    }

    /// 4 Hz: refresh the HUD; once a second, report to the host.
    private func tick() {
        guard phase == .streaming else { return }
        let audio = pipeline.audio.level
        var s = pipeline.telemetry.snapshot(audioBufferMs: audio.bufferedMs, audioUnderruns: audio.underruns)
        (s.renderer, s.renderNote) = pipeline.rendererInfo
        stats = s
        ticks += 1
        if ticks % 4 == 0, stats.hasVideo { pipeline.sendStats(stats) }
        if stats.hasVideo {
            glanceSum.ms += stats.stream.avg
            glanceSum.fps += stats.fps
            glanceCount += 1
            // First figures after 1 s, then every 5 s.
            if glanceCount >= 20 || (glance.fps == 0 && glanceCount >= 4) {
                glance = Glance(ms: glanceSum.ms / Double(glanceCount), fps: glanceSum.fps / Double(glanceCount))
                glanceSum = Glance()
                glanceCount = 0
            }
        }
    }

    func stop() {
        hudTimer?.invalidate()
        hudTimer = nil
        started = false
        clipboard.sessionEnded()
        guard demo == nil, let h = pipeline.detach() else { return }
        let p = pipeline   // must outlive the core thread, which calls back into it
        teardown = Task.detached(priority: .userInitiated) {
            StreamPipeline.disconnect(h)
            _ = p
        }
    }

    /// After a host-key warning, when the user trusts the PC again (it was reinstalled): forget the
    /// old key and connect; the PC asks for approval if it no longer knows this device.
    func repair() {
        HostPins.clear(host.id)
        retry()
    }

    func retry() {
        attempt += 1
        stop()
        // Wait until the old core session has fully shut down (its network thread has exited and
        // can no longer call into the shared pipeline), then connect again.
        let old = teardown
        Task { @MainActor in
            await old?.value
            try? await Task.sleep(for: .milliseconds(50))
            start()
        }
    }

    private func handle(_ kind: Int, _ text: String, _ s: AetherStats) {
        switch kind {
        case AETHER_EVENT_CONNECTED:
            fingerprint = text
            handshakeDone = true
        case AETHER_EVENT_PAIRING:
            phase = .pairing(code: text)
        case AETHER_EVENT_WINDOWS_CURSOR:
            pipeline.onWindowsCursor?(text == "1")
        case AETHER_EVENT_POINTER_TOP_EDGE:
            if let c = center ?? Optional(SessionCenter.shared), c.capturePointer { c.edgeReleased = true }
        case AETHER_EVENT_VIDEO:
            // First session with this host: pin the key it presented (confirmed by the pairing
            // code if it asked; a host that already knew this device proved it by letting it in).
            if HostPins.pin(for: host.id) == nil { HostPins.set(fingerprint, for: host.id) }
            videoLabel = "\(text) · \(s.width)×\(s.height) @ \(s.stream_fps) Hz"
            pipeline.videoSize = CGSize(width: Int(s.width), height: Int(s.height))
            phase = .streaming
            everStreamed = true
        case AETHER_EVENT_ERROR:
            stop()   // frees the core session; its thread has already finished
            phase = .failed(text)
        case AETHER_EVENT_HOST_CHANGED:
            stop()
            phase = .hostChanged(seen: text)
        case AETHER_EVENT_CLOSED:
            if phase != .ended, started { phase = .failed("The host ended the session.") }
        default:
            break
        }
    }

    // MARK: demo (debug UI work only; never touches the network)

    private func startDemo(_ demo: Phase) {
        phase = demo
        handshakeDone = demo == .streaming
        guard demo == .streaming else { return }
        videoLabel = "HEVC · 2752×2064 @ 120 Hz"
        fingerprint = "3f9a1c0be44d7a2c9e"
        stats = .preview
        hudTimer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self else { return }
                var s = LatencyStats.preview
                func j(_ v: Double) -> Double { v * Double.random(in: 0.9...1.1) }
                s.total.avg = j(s.total.avg); s.host.avg = j(s.host.avg); s.decode.avg = j(s.decode.avg)
                s.mbps = j(s.mbps); s.fps = Double(Int.random(in: 118...120))
                self.stats = s
            }
        }
    }
}
