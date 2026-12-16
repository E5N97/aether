import AVFAudio
import Foundation
import os

/// PC audio playout: 48 kHz stereo s16 frames (5 ms each) from the Rust core → jitter buffer →
/// AVAudioSourceNode → speaker.
///
/// Threads: `push` runs on the core's network thread, the render block on the Core Audio I/O
/// thread, engine control on a private serial queue. The jitter buffer is shared by the first
/// two and guarded by an unfair lock; everything engine-related lives on `queue` only.
final class AudioPlayer: @unchecked Sendable {
    static let sampleRate = 48_000.0

    let buffer = JitterBuffer()
    private let queue = DispatchQueue(label: "dev.aether.audio", qos: .userInteractive)
    private let log = Logger(subsystem: "dev.aether", category: "audio")
    // `queue` only:
    private var engine: AVAudioEngine?
    private var wanted = false
    private var observers: [NSObjectProtocol] = []

    init() {
        let nc = NotificationCenter.default
        observers.append(nc.addObserver(forName: AVAudioSession.interruptionNotification, object: nil, queue: nil) { [weak self] note in
            let raw = note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt
            guard let self, let raw, let type = AVAudioSession.InterruptionType(rawValue: raw) else { return }
            self.queue.async {
                switch type {
                case .began: self.teardown()            // the system has already paused us
                case .ended: self.startIfWanted()       // a live stream always resumes
                @unknown default: break
                }
            }
        })
        observers.append(nc.addObserver(forName: AVAudioSession.routeChangeNotification, object: nil, queue: nil) { [weak self] note in
            let raw = note.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt
            let reason = raw.flatMap(AVAudioSession.RouteChangeReason.init(rawValue:))
            guard let self else { return }
            self.queue.async {
                // Headphones in/out, AirPlay, Bluetooth: rebuild for the new route (its rate and
                // I/O buffer). Other reasons (e.g. our own category change) only need a restart
                // if the engine stopped.
                switch reason {
                case .newDeviceAvailable?, .oldDeviceUnavailable?, .override?:
                    self.restart()
                default:
                    if let e = self.engine, !e.isRunning { self.restart() }
                }
            }
        })
        observers.append(nc.addObserver(forName: .AVAudioEngineConfigurationChange, object: nil, queue: nil) { [weak self] _ in
            guard let self else { return }
            self.queue.async { self.restart() }   // the engine stops itself on a hardware format change
        })
        observers.append(nc.addObserver(forName: AVAudioSession.mediaServicesWereResetNotification, object: nil, queue: nil) { [weak self] _ in
            guard let self else { return }
            self.queue.async {
                self.engine = nil                    // the old engine is dead; do not touch it
                self.startIfWanted()
            }
        })
    }

    deinit {
        for o in observers { NotificationCenter.default.removeObserver(o) }
    }

    /// Before connecting: accept audio again (after a `stop`).
    func prepare() {
        buffer.setAccepting(true)
    }

    /// Any thread: audio buffered ahead of the speaker (ms) and underruns this session.
    var level: (bufferedMs: Double, underruns: Int) { buffer.level }

    /// Network thread. Copies the frame; starts playback on the first one.
    func push(seq: UInt32, pcm: UnsafePointer<Int16>, frames: Int) {
        if buffer.push(seq: seq, pcm: pcm, frames: frames) { start() }
    }

    /// Any thread; idempotent.
    func start() {
        queue.async {
            self.wanted = true
            self.startIfWanted()
        }
    }

    /// Any thread. Drops audio that is still in flight and releases the audio session.
    func stop() {
        buffer.setAccepting(false)
        queue.async {
            self.wanted = false
            self.teardown()
            self.buffer.reset()
            try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
        }
    }

    // MARK: queue

    private func restart() {
        teardown()
        startIfWanted()
    }

    private func teardown() {
        engine?.stop()
        engine = nil
    }

    private func startIfWanted() {
        guard wanted, engine == nil else { return }
        let session = AVAudioSession.sharedInstance()
        do {
            try session.setCategory(.playback, mode: .default, options: [])
            try? session.setPreferredSampleRate(Self.sampleRate)
            try? session.setPreferredIOBufferDuration(0.005)
            try session.setActive(true)
        } catch {
            log.error("audio session: \(error.localizedDescription, privacy: .public)")
            return
        }
        guard let format = AVAudioFormat(standardFormatWithSampleRate: Self.sampleRate, channels: 2) else { return }
        let ring = buffer
        let source = AVAudioSourceNode(format: format) { _, _, frameCount, abl -> OSStatus in
            let buffers = UnsafeMutableAudioBufferListPointer(abl)
            let n = Int(frameCount)
            if buffers.count >= 2,
               let l = buffers[0].mData?.assumingMemoryBound(to: Float.self),
               let r = buffers[1].mData?.assumingMemoryBound(to: Float.self) {
                ring.render(left: l, right: r, frames: n)
            } else {
                for b in buffers { if let d = b.mData { memset(d, 0, Int(b.mDataByteSize)) } }
            }
            return noErr
        }
        let e = AVAudioEngine()
        e.attach(source)
        e.connect(source, to: e.mainMixerNode, format: format)
        e.prepare()
        do {
            try e.start()
        } catch {
            log.error("audio engine: \(error.localizedDescription, privacy: .public)")
            return
        }
        engine = e
        buffer.reprime()
        log.info("audio: \(session.sampleRate, privacy: .public) Hz, I/O buffer \(session.ioBufferDuration * 1000, privacy: .public) ms, output latency \(session.outputLatency * 1000, privacy: .public) ms")
    }
}

/// Jitter buffer between the network thread (`push`) and the audio render thread (`render`).
///
/// * Playback starts once `target` (adaptive, 10–40 ms, starting at 15 ms) is buffered, with a
///   2 ms fade-in.
/// * Underrun: the last output sample fades to zero (no click), then the buffer re-primes and the
///   target grows by 5 ms. Ten seconds without an underrun shrink it by 1 ms again.
/// * Latency never creeps: above target + 20 ms the buffer is played 1–2 % fast (linear
///   interpolation) until it is back near the target; a backlog over 200 ms is skipped outright.
/// * Packet loss (sequence gap ≤ 8 frames): the last frame is repeated, fading out over the gap,
///   and the next real frame fades in.
///
/// Storage is preallocated; the render path takes the lock and never allocates.
final class JitterBuffer: @unchecked Sendable {
    private static func ms(_ x: Int) -> Int { x * 48 }
    private static let capacity = 24_000         // frames (500 ms)
    private static let lastCapacity = 4_800      // longest frame we keep for concealment (100 ms)
    private static let fade = 96                 // 2 ms

    private let lock = OSAllocatedUnfairLock()
    // Everything below is guarded by `lock`.
    private let ring = UnsafeMutablePointer<Int16>.allocate(capacity: JitterBuffer.capacity * 2)
    private let last = UnsafeMutablePointer<Int16>.allocate(capacity: JitterBuffer.lastCapacity * 2)
    private var lastFrames = 0
    private var lastSeq: UInt32?
    private var readPos = 0                      // absolute frame counters; count = writePos - readPos
    private var writePos = 0
    private var frac = 0.0                       // fractional read position while catching up
    private var primed = false
    private var catchingUp = false
    private var target = JitterBuffer.ms(15)
    private var gain: Float = 0                  // fade-in after priming
    private var fadeInNext = 0                   // samples of the next pushed frame to fade in
    private var lastOut: (Float, Float) = (0, 0)
    private var cleanFrames = 0
    private var accepting = false
    private var started = false
    // Counters (diagnostics; read them under the lock).
    private var underruns = 0
    private var concealed = 0
    private var skipped = 0

    deinit {
        ring.deallocate()
        last.deallocate()
    }

    func setAccepting(_ on: Bool) {
        lock.lock(); defer { lock.unlock() }
        accepting = on
        if on { started = false }
    }

    /// Any thread: audio waiting to play (ms) and underruns since the session started.
    var level: (bufferedMs: Double, underruns: Int) {
        lock.lock(); defer { lock.unlock() }
        return (Double(writePos - readPos) / 48, underruns)
    }

    /// Clear everything (engine stopped).
    func reset() {
        lock.lock(); defer { lock.unlock() }
        resetLocked()
        target = Self.ms(15)
        lastSeq = nil
        lastFrames = 0
    }

    /// After the engine (re)started: wait for `target` again before playing.
    func reprime() {
        lock.lock(); defer { lock.unlock() }
        primed = false
        catchingUp = false
        frac = 0
    }

    private func resetLocked() {
        readPos = 0
        writePos = 0
        frac = 0
        primed = false
        catchingUp = false
        gain = 0
        lastOut = (0, 0)
    }

    /// Network thread. Returns true for the first frame since `setAccepting(true)`.
    func push(seq: UInt32, pcm: UnsafePointer<Int16>, frames: Int) -> Bool {
        lock.lock(); defer { lock.unlock() }
        guard accepting, frames > 0, frames <= Self.lastCapacity else { return false }
        if let ls = lastSeq {
            let d = Int32(bitPattern: seq &- ls)
            if d <= 0 { return false }           // duplicate or reordered late: its slot is gone
            let missing = Int(d) - 1
            if missing > 0 && missing <= 8 && lastFrames > 0 {
                // Conceal: repeat the last frame, fading out across the gap.
                let total = missing * lastFrames
                for k in 0..<total {
                    let g = Float(total - k) / Float(total + 1)
                    let i = (k % lastFrames) * 2
                    write(Int16(Float(last[i]) * g), Int16(Float(last[i + 1]) * g))
                }
                concealed += missing
                fadeInNext = Self.fade
            } else if missing > 0 {
                fadeInNext = Self.fade
            }
        }
        for f in 0..<frames {
            var l = pcm[2 * f], r = pcm[2 * f + 1]
            if fadeInNext > 0 {
                let g = Float(Self.fade - fadeInNext + 1) / Float(Self.fade + 1)
                l = Int16(Float(l) * g); r = Int16(Float(r) * g)
                fadeInNext -= 1
            }
            write(l, r)
        }
        last.update(from: pcm, count: frames * 2)
        lastFrames = frames
        lastSeq = seq
        let first = !started
        started = true
        return first
    }

    @inline(__always)
    private func write(_ l: Int16, _ r: Int16) {
        if writePos - readPos >= Self.capacity {   // full: drop the oldest
            readPos += 1
        }
        let i = (writePos % Self.capacity) * 2
        ring[i] = l
        ring[i + 1] = r
        writePos += 1
    }

    @inline(__always)
    private func sample(_ offset: Int) -> (Float, Float) {
        let i = ((readPos + offset) % Self.capacity) * 2
        return (Float(ring[i]) / 32768, Float(ring[i + 1]) / 32768)
    }

    /// Audio render thread.
    func render(left: UnsafeMutablePointer<Float>, right: UnsafeMutablePointer<Float>, frames n: Int) {
        lock.lock(); defer { lock.unlock() }
        var avail = writePos - readPos
        if !primed {
            guard avail >= target else {
                left.update(repeating: 0, count: n)
                right.update(repeating: 0, count: n)
                return
            }
            primed = true
            gain = 0
            frac = 0
        }
        if avail > target + Self.ms(200) {
            // Huge backlog (the app was stalled): jump to the newest audio and fade in.
            readPos = writePos - target
            avail = target
            frac = 0
            gain = 0
            skipped += 1
        }
        if avail > target + Self.ms(20) {
            catchingUp = true
        } else if catchingUp && avail <= target + Self.ms(5) {
            catchingUp = false
            frac = 0                                    // back to bit-exact playback
        }
        let step = catchingUp ? (avail > target + Self.ms(60) ? 1.02 : 1.01) : 1.0

        for i in 0..<n {
            let idx = Int(frac)
            let t = Float(frac - Double(idx))
            if (t > 0 ? idx + 1 : idx) >= avail {
                // Underrun: fade the last output to silence, then re-prime with a larger target.
                for j in i..<n {
                    let g = max(0, 1 - Float(j - i + 1) / Float(Self.fade))
                    left[j] = lastOut.0 * g
                    right[j] = lastOut.1 * g
                }
                lastOut = (0, 0)
                readPos = writePos
                frac = 0
                primed = false
                catchingUp = false
                target = min(target + Self.ms(5), Self.ms(40))
                underruns += 1
                cleanFrames = 0
                return
            }
            var (l, r) = sample(idx)
            if t > 0 {
                let b = sample(idx + 1)
                l += (b.0 - l) * t
                r += (b.1 - r) * t
            }
            if gain < 1 {
                gain = min(1, gain + 1 / Float(Self.fade))
                l *= gain
                r *= gain
            }
            left[i] = l
            right[i] = r
            lastOut = (l, r)
            frac += step
        }
        let advance = Int(frac)
        readPos += advance
        frac -= Double(advance)

        cleanFrames += n
        if cleanFrames >= 48_000 * 10 {
            cleanFrames = 0
            target = max(target - Self.ms(1), Self.ms(10))
        }
    }
}
