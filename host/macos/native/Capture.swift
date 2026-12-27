// Aether host for macOS: screen capture and HEVC encode, called from Rust through a C API.
//
// Latency path, all on Apple silicon's media engine with no CPU copies:
//   ScreenCaptureKit (NV12 IOSurface, delivered as soon as the screen changes, shallow queue)
//   → VideoToolbox HEVC in low-latency rate-control mode (real time, no frame reordering, no
//     look-ahead, keyframes only on request)
//   → Annex B access unit (parameter sets in front of every keyframe) → Rust callback.
// One capture at a time (the host serves one session at a time).
import CoreMedia
import CoreVideo
import Foundation
import IOKit.pwr_mgt
import ScreenCaptureKit
import VideoToolbox

public typealias FrameCallback = @convention(c) (
    UnsafeMutableRawPointer?, UnsafePointer<UInt8>?, Int, Bool, UInt64, UInt64
) -> Void
public typealias AudioCallback = @convention(c) (UnsafeMutableRawPointer?, UnsafePointer<Float>?, Int) -> Void

/// Microseconds on the host clock: mach_absolute_time, the clock ScreenCaptureKit stamps frames with.
let timingDebug = ProcessInfo.processInfo.environment["AETHER_TIMING"] != nil
nonisolated(unsafe) var timingCount = 0

func nowUs() -> UInt64 {
    var tb = mach_timebase_info_data_t()
    mach_timebase_info(&tb)
    let t = mach_absolute_time()
    return UInt64((Double(t) * Double(tb.numer) / Double(tb.denom)) / 1000.0)
}

func copyError(_ msg: String, _ out: UnsafeMutablePointer<CChar>?, _ len: Int) {
    guard let out, len > 0 else { return }
    let bytes = Array(msg.utf8.prefix(len - 1))
    for (i, b) in bytes.enumerated() { out[i] = CChar(bitPattern: b) }
    out[bytes.count] = 0
}

// MARK: displays

struct DisplayInfo { let id: CGDirectDisplayID; let width: Int; let height: Int; let hz: Int }

// MARK: power

/// Wake the screen as a keypress would: a sleeping display is not in the active list and gives no frames.
func declareUserActivity() {
    var id: IOPMAssertionID = 0
    if IOPMAssertionDeclareUserActivity("Aether remote session" as CFString, kIOPMUserActiveLocal, &id) == kIOReturnSuccess {
        IOPMAssertionRelease(id)
    }
}

/// Held while streaming: the display stays on (released when the session ends).
nonisolated(unsafe) var displayAwake: IOPMAssertionID = 0

func holdDisplayAwake(_ on: Bool) {
    if on, displayAwake == 0 {
        IOPMAssertionCreateWithName(kIOPMAssertionTypePreventUserIdleDisplaySleep as CFString,
                                    IOPMAssertionLevel(kIOPMAssertionLevelOn), "Aether remote session" as CFString, &displayAwake)
    } else if !on, displayAwake != 0 {
        IOPMAssertionRelease(displayAwake)
        displayAwake = 0
    }
}

func listDisplays() -> [DisplayInfo] {
    var d = activeDisplays()
    if d.isEmpty {
        // Asleep: wake it and give it up to 3 s to come back.
        declareUserActivity()
        for _ in 0..<30 where d.isEmpty {
            Thread.sleep(forTimeInterval: 0.1)
            d = activeDisplays()
        }
    }
    return d
}

func activeDisplays(waitForMode: Bool = true) -> [DisplayInfo] {
    var count: UInt32 = 0
    CGGetActiveDisplayList(0, nil, &count)
    var ids = [CGDirectDisplayID](repeating: 0, count: Int(count))
    CGGetActiveDisplayList(count, &ids, &count)
    // Main display first, as on Windows (display 0 = primary).
    let main = CGMainDisplayID()
    ids.sort { a, b in a == main && b != main }
    return ids.map { id in
        // Just after waking the mode can be briefly unavailable: wait for it (it gives the pixel size).
        var mode = CGDisplayCopyDisplayMode(id)
        for _ in 0..<(waitForMode ? 20 : 0) where mode == nil {
            Thread.sleep(forTimeInterval: 0.05)
            mode = CGDisplayCopyDisplayMode(id)
        }
        let w = mode?.pixelWidth ?? Int(CGDisplayPixelsWide(id))
        let h = mode?.pixelHeight ?? Int(CGDisplayPixelsHigh(id))
        let hz = Int((mode?.refreshRate ?? 0).rounded())
        return DisplayInfo(id: id, width: w, height: h, hz: hz > 0 ? hz : 60)
    }
}

/// The same without waking the screen, for devices only looking whether this Mac is there (every few
/// seconds, from their home screen).
@_cdecl("aether_mac_display_peek")
public func aether_mac_display_peek(_ index: UInt32, _ w: UnsafeMutablePointer<UInt32>, _ h: UnsafeMutablePointer<UInt32>,
                                    _ hz: UnsafeMutablePointer<UInt32>, _ id: UnsafeMutablePointer<UInt32>) -> Bool {
    let d = activeDisplays(waitForMode: false)
    guard Int(index) < d.count else { return false }
    let x = d[Int(index)]
    w.pointee = UInt32(x.width); h.pointee = UInt32(x.height); hz.pointee = UInt32(x.hz); id.pointee = x.id
    return true
}

@_cdecl("aether_mac_display_count")
public func aether_mac_display_count() -> UInt32 { UInt32(listDisplays().count) }

/// Pixel size and refresh rate of display `index`; false if there is no such display.
@_cdecl("aether_mac_display_info")
public func aether_mac_display_info(_ index: UInt32, _ w: UnsafeMutablePointer<UInt32>, _ h: UnsafeMutablePointer<UInt32>,
                                    _ hz: UnsafeMutablePointer<UInt32>, _ id: UnsafeMutablePointer<UInt32>) -> Bool {
    let d = listDisplays()
    guard Int(index) < d.count else { return false }
    let x = d[Int(index)]
    w.pointee = UInt32(x.width); h.pointee = UInt32(x.height); hz.pointee = UInt32(x.hz); id.pointee = x.id
    return true
}

// MARK: encoder

/// VideoToolbox takes it by name; its headers have no constant for it.
private let hevc444 = "HEVC_Main444_AutoLevel" as CFString

/// This Mac's encoder has 4:4:4 (Apple silicon).
@_cdecl("aether_mac_full_chroma")
public func aether_mac_full_chroma() -> Bool {
    var s: VTCompressionSession?
    let spec = [kVTVideoEncoderSpecification_EnableLowLatencyRateControl: true,
                kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: true] as CFDictionary
    guard VTCompressionSessionCreate(allocator: nil, width: 1920, height: 1080, codecType: kCMVideoCodecType_HEVC,
                                     encoderSpecification: spec, imageBufferAttributes: nil, compressedDataAllocator: nil,
                                     outputCallback: nil, refcon: nil, compressionSessionOut: &s) == noErr, let s else { return false }
    defer { VTCompressionSessionInvalidate(s) }
    return VTSessionSetProperty(s, key: kVTCompressionPropertyKey_ProfileLevel, value: hevc444) == noErr
}

/// ScreenCaptureKit has no 8-bit 4:4:4, and the encoder takes five times as long over anything else:
/// its pictures are converted here, by the media engine (3 ms for an iPad's 2752×2064).
final class ChromaConverter {
    private let transfer: VTPixelTransferSession
    private let pool: CVPixelBufferPool

    init?(width: Int, height: Int) {
        var t: VTPixelTransferSession?
        var p: CVPixelBufferPool?
        let attrs: [CFString: Any] = [kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_444YpCbCr8BiPlanarVideoRange,
                                      kCVPixelBufferWidthKey: width, kCVPixelBufferHeightKey: height,
                                      kCVPixelBufferIOSurfacePropertiesKey: [:] as [CFString: Any]]
        guard VTPixelTransferSessionCreate(allocator: nil, pixelTransferSessionOut: &t) == noErr, let t,
              CVPixelBufferPoolCreate(nil, nil, attrs as CFDictionary, &p) == kCVReturnSuccess, let p else { return nil }
        VTSessionSetProperty(t, key: kVTPixelTransferPropertyKey_RealTime, value: kCFBooleanTrue)
        // Only the matrix: the picture's sRGB stays as it is, as with 4:2:0.
        VTSessionSetProperty(t, key: kVTPixelTransferPropertyKey_DestinationYCbCrMatrix, value: kCVImageBufferYCbCrMatrix_ITU_R_709_2)
        transfer = t
        pool = p
    }

    func convert(_ picture: CVPixelBuffer) -> CVPixelBuffer? {
        var out: CVPixelBuffer?
        guard CVPixelBufferPoolCreatePixelBuffer(nil, pool, &out) == kCVReturnSuccess, let out,
              VTPixelTransferSessionTransferImage(transfer, from: picture, to: out) == noErr else { return nil }
        return out
    }
}

final class Encoder: @unchecked Sendable {
    private var session: VTCompressionSession?
    private let ctx: UnsafeMutableRawPointer?
    private let onFrame: FrameCallback
    private var bitrate: UInt64
    let lowLatency: Bool
    /// 4:4:4 as asked: colour as sharp as brightness. False when this Mac's encoder has none.
    let fullChroma: Bool

    init(width: Int, height: Int, fps: Int, bitrate: UInt64, fullChroma: Bool, ctx: UnsafeMutableRawPointer?, onFrame: @escaping FrameCallback) throws {
        self.ctx = ctx
        self.onFrame = onFrame
        self.bitrate = bitrate
        var s: VTCompressionSession?
        // Low-latency rate control: no look-ahead, each frame sized to go out at once.
        let spec: [CFString: Any] = [
            kVTVideoEncoderSpecification_EnableLowLatencyRateControl: true,
            kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: true,
        ]
        var status = VTCompressionSessionCreate(allocator: nil, width: Int32(width), height: Int32(height),
                                                codecType: kCMVideoCodecType_HEVC, encoderSpecification: spec as CFDictionary,
                                                imageBufferAttributes: nil, compressedDataAllocator: nil,
                                                outputCallback: nil, refcon: nil, compressionSessionOut: &s)
        var low = true
        if status != noErr {
            low = false
            let hw: [CFString: Any] = [kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: true]
            status = VTCompressionSessionCreate(allocator: nil, width: Int32(width), height: Int32(height),
                                                codecType: kCMVideoCodecType_HEVC, encoderSpecification: hw as CFDictionary,
                                                imageBufferAttributes: nil, compressedDataAllocator: nil,
                                                outputCallback: nil, refcon: nil, compressionSessionOut: &s)
        }
        guard status == noErr, let s else { throw NSError(domain: "VideoToolbox", code: Int(status)) }
        lowLatency = low
        session = s
        self.fullChroma = fullChroma && VTSessionSetProperty(s, key: kVTCompressionPropertyKey_ProfileLevel, value: hevc444) == noErr
        func set(_ k: CFString, _ v: Any) { VTSessionSetProperty(s, key: k, value: v as CFTypeRef) }
        set(kVTCompressionPropertyKey_RealTime, kCFBooleanTrue!)
        set(kVTCompressionPropertyKey_MaximizePowerEfficiency, kCFBooleanFalse!)
        set(kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse!)
        // Fine Retina text needs the encoder's full quality; AETHER_SPEED=1 trades it for speed.
        let speed = ProcessInfo.processInfo.environment["AETHER_SPEED"] != nil
        set(kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality, speed ? kCFBooleanTrue! : kCFBooleanFalse!)
        if !self.fullChroma { set(kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_HEVC_Main_AutoLevel) }
        set(kVTCompressionPropertyKey_ExpectedFrameRate, fps as CFNumber)
        set(kVTCompressionPropertyKey_MaxFrameDelayCount, 0 as CFNumber)
        // Keyframes only when asked for (loss recovery, a new client): an infinite GOP, as on AMF.
        set(kVTCompressionPropertyKey_MaxKeyFrameInterval, Int32.max as CFNumber)
        set(kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2)
        set(kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2)
        set(kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2)
        applyBitrate(bitrate)
        VTCompressionSessionPrepareToEncodeFrames(s)
    }

    func applyBitrate(_ bps: UInt64) {
        guard let s = session else { return }
        bitrate = bps
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_AverageBitRate, value: Int64(bps) as CFNumber)
        // Cap each second near the target so one big frame can't queue up behind the others.
        let bytesPerSecond = Double(bps) / 8 * 1.5
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_DataRateLimits, value: [bytesPerSecond, 1.0] as CFArray)
    }

    func encode(_ pixels: CVPixelBuffer, pts: CMTime, captureUs: UInt64, keyframe: Bool) {
        guard let s = session else { return }
        let props: CFDictionary? = keyframe ? ([kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue!] as CFDictionary) : nil
        VTCompressionSessionEncodeFrame(s, imageBuffer: pixels, presentationTimeStamp: pts, duration: .invalid,
                                        frameProperties: props, infoFlagsOut: nil) { [weak self] status, _, sample in
            guard status == noErr, let sample, let self else { return }
            self.deliver(sample, captureUs: captureUs)
        }
    }

    private func deliver(_ sample: CMSampleBuffer, captureUs: UInt64) {
        guard let block = CMSampleBufferGetDataBuffer(sample) else { return }
        let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [[CFString: Any]]
        let notSync = (attachments?.first?[kCMSampleAttachmentKey_NotSync] as? Bool) ?? false
        let key = !notSync
        var out = [UInt8]()
        out.reserveCapacity(CMBlockBufferGetDataLength(block) + 256)
        let startCode: [UInt8] = [0, 0, 0, 1]
        if key, let fmt = CMSampleBufferGetFormatDescription(sample) {
            var count = 0
            CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(fmt, parameterSetIndex: 0, parameterSetPointerOut: nil,
                                                               parameterSetSizeOut: nil, parameterSetCountOut: &count, nalUnitHeaderLengthOut: nil)
            for i in 0..<count {
                var p: UnsafePointer<UInt8>?
                var n = 0
                if CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(fmt, parameterSetIndex: i, parameterSetPointerOut: &p,
                                                                      parameterSetSizeOut: &n, parameterSetCountOut: nil,
                                                                      nalUnitHeaderLengthOut: nil) == noErr, let p {
                    out += startCode
                    out += UnsafeBufferPointer(start: p, count: n)
                }
            }
        }
        // AVCC (4-byte big-endian lengths) → Annex B (start codes).
        var total = 0
        var ptr: UnsafeMutablePointer<CChar>?
        guard CMBlockBufferGetDataPointer(block, atOffset: 0, lengthAtOffsetOut: nil, totalLengthOut: &total, dataPointerOut: &ptr) == noErr,
              let ptr else { return }
        ptr.withMemoryRebound(to: UInt8.self, capacity: total) { b in
            var i = 0
            while i + 4 <= total {
                let n = Int(b[i]) << 24 | Int(b[i + 1]) << 16 | Int(b[i + 2]) << 8 | Int(b[i + 3])
                i += 4
                guard n > 0, i + n <= total else { break }
                out += startCode
                out += UnsafeBufferPointer(start: b + i, count: n)
                i += n
            }
        }
        let done = nowUs()
        out.withUnsafeBufferPointer { onFrame(ctx, $0.baseAddress, $0.count, key, captureUs, done) }
    }

    func stop() {
        if let s = session {
            VTCompressionSessionCompleteFrames(s, untilPresentationTimeStamp: .invalid)
            VTCompressionSessionInvalidate(s)
        }
        session = nil
    }
}

// MARK: capture

final class Capture: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    let encoder: Encoder
    /// Only for 4:4:4.
    let converter: ChromaConverter?
    let videoQueue = DispatchQueue(label: "aether.capture", qos: .userInteractive)
    let audioQueue = DispatchQueue(label: "aether.audio", qos: .userInteractive)
    var stream: SCStream?
    var config: SCStreamConfiguration?
    let fps: Int
    let idleRefreshMs: UInt64
    // Touched only on videoQueue.
    var last: CVPixelBuffer?
    var lastSentUs: UInt64 = 0
    var forceKey = true
    var pendingBitrate: UInt64 = 0
    var idleTimer: DispatchSourceTimer?
    var audioCtx: UnsafeMutableRawPointer?
    var onAudio: AudioCallback?
    var stopped = false
    /// ScreenCaptureKit gave up (the display went away, the Mac slept): no more frames will come.
    private let dead = NSLock()
    private var isDead = false
    var died: Bool { dead.withLock { isDead } }

    init(encoder: Encoder, converter: ChromaConverter?, fps: Int, idleRefreshMs: UInt64) {
        self.encoder = encoder
        self.converter = converter
        self.fps = fps
        self.idleRefreshMs = idleRefreshMs
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
        switch type {
        case .screen: onScreen(sample)
        case .audio: onAudioSample(sample)
        default: break
        }
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        FileHandle.standardError.write("capture stopped: \(error.localizedDescription)\n".data(using: .utf8)!)
        // The last picture must not be sent for ever as if it were live.
        videoQueue.async { self.stopped = true; self.last = nil }
        dead.withLock { isDead = true }
    }

    private func onScreen(_ sample: CMSampleBuffer) {
        // Only complete frames carry an image (idle / blank / suspended ones don't).
        guard let info = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
              let raw = info.first?[.status] as? Int, SCFrameStatus(rawValue: raw) == .complete,
              var pixels = CMSampleBufferGetImageBuffer(sample) else { return }
        let pts = CMSampleBufferGetPresentationTimeStamp(sample)
        let captureUs = pts.isValid ? UInt64(pts.seconds * 1_000_000) : nowUs()
        if timingDebug {
            timingCount += 1
            if timingCount % 30 == 1 {
                let now = nowUs()
                FileHandle.standardError.write("timing: frame arrived \(Int64(now) - Int64(captureUs)) us after its timestamp\n".data(using: .utf8)!)
            }
        }
        if let converter {
            guard let p = converter.convert(pixels) else { return }
            pixels = p
        }
        last = pixels
        send(pixels, pts: pts, captureUs: captureUs)
    }

    /// On videoQueue.
    func send(_ pixels: CVPixelBuffer, pts: CMTime, captureUs: UInt64) {
        if pendingBitrate != 0 { encoder.applyBitrate(pendingBitrate); pendingBitrate = 0 }
        let key = forceKey
        forceKey = false
        lastSentUs = nowUs()
        encoder.encode(pixels, pts: pts, captureUs: captureUs, keyframe: key)
    }

    /// A still screen sends nothing: re-send the last image now and then so the client's stats
    /// stay alive and a lost frame is repaired without waiting for the screen to change.
    func startIdleRefresh() {
        guard idleRefreshMs > 0 else { return }
        let t = DispatchSource.makeTimerSource(queue: videoQueue)
        let ms = Int(max(idleRefreshMs / 2, 20))
        t.schedule(deadline: .now() + .milliseconds(ms), repeating: .milliseconds(ms))
        t.setEventHandler { [weak self] in
            guard let self, !self.stopped, let p = self.last else { return }
            let now = nowUs()
            if now - self.lastSentUs >= self.idleRefreshMs * 1000 || self.forceKey {
                self.send(p, pts: CMTime(value: CMTimeValue(now), timescale: 1_000_000), captureUs: now)
            }
        }
        t.resume()
        idleTimer = t
    }

    private var audioLogged = 0
    private func onAudioSample(_ sample: CMSampleBuffer) {
        if timingDebug, audioLogged < 3 {
            audioLogged += 1
            let fmt = CMSampleBufferGetFormatDescription(sample).flatMap { CMAudioFormatDescriptionGetStreamBasicDescription($0)?.pointee }
            FileHandle.standardError.write("audio: \(CMSampleBufferGetNumSamples(sample)) frames, \(fmt.map { "\($0.mSampleRate) Hz \($0.mChannelsPerFrame) ch flags \($0.mFormatFlags)" } ?? "?")\n".data(using: .utf8)!)
        }
        guard let onAudio else { return }
        // Stereo arrives planar: two buffers, so the list needs room for both (a bare
        // AudioBufferList holds one, and every packet was refused).
        let buffers = AudioBufferList.allocate(maximumBuffers: 2)
        defer { free(buffers.unsafeMutablePointer) }
        var block: CMBlockBuffer?
        let st = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
            sample, bufferListSizeNeededOut: nil, bufferListOut: buffers.unsafeMutablePointer,
            bufferListSize: AudioBufferList.sizeInBytes(maximumBuffers: 2),
            blockBufferAllocator: nil, blockBufferMemoryAllocator: nil,
            flags: kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment, blockBufferOut: &block)
        if st != noErr, timingDebug { FileHandle.standardError.write("audio: buffer list error \(st)\n".data(using: .utf8)!) }
        guard st == noErr else { return }
        let frames = CMSampleBufferGetNumSamples(sample)
        if buffers.count >= 2, let l = buffers[0].mData?.assumingMemoryBound(to: Float.self),
           let r = buffers[1].mData?.assumingMemoryBound(to: Float.self) {
            // Planar (what ScreenCaptureKit delivers): interleave to L R L R.
            var inter = [Float](repeating: 0, count: frames * 2)
            for i in 0..<frames { inter[2 * i] = l[i]; inter[2 * i + 1] = r[i] }
            inter.withUnsafeBufferPointer { onAudio(audioCtx, $0.baseAddress, frames) }
        } else if buffers.count == 1, let p = buffers[0].mData?.assumingMemoryBound(to: Float.self) {
            let ch = Int(buffers[0].mNumberChannels)
            if ch == 2 {
                onAudio(audioCtx, p, frames)
            } else {
                var inter = [Float](repeating: 0, count: frames * 2)
                for i in 0..<frames { inter[2 * i] = p[i]; inter[2 * i + 1] = p[i] }
                inter.withUnsafeBufferPointer { onAudio(audioCtx, $0.baseAddress, frames) }
            }
        }
    }
}

nonisolated(unsafe) var current: Capture?
let control = NSLock()

private final class ResultBox<T>: @unchecked Sendable { var result: Result<T, Error>? }

/// Wait for an async call from a synchronous C entry point.
func blocking<T>(_ f: @escaping @Sendable () async throws -> T) throws -> T {
    let sem = DispatchSemaphore(value: 0), box = ResultBox<T>()
    Task.detached(priority: .userInitiated) {
        do { box.result = .success(try await f()) } catch { box.result = .failure(error) }
        sem.signal()
    }
    // The capture service can hang; the host must not hang with it.
    guard sem.wait(timeout: .now() + 10) == .success, let r = box.result else {
        throw NSError(domain: "Aether", code: 3, userInfo: [NSLocalizedDescriptionKey: "macOS's screen capture did not answer"])
    }
    return try r.get()
}

/// Start capturing display `index` at `width`×`height` (scaled by the GPU if that differs from the
/// display) and `fps`, encoding HEVC at `bitrate` bits/s. Frames go to `onFrame(ctx, …)`; with
/// `onAudio` set, the Mac's sound (48 kHz stereo float, interleaved) goes to `onAudio(audioCtx, …)`.
/// Returns 0, or -1 with a message in `err`.
@_cdecl("aether_mac_capture_start")
public func aether_mac_capture_start(_ index: UInt32, _ width: UInt32, _ height: UInt32, _ fps: UInt32, _ bitrate: UInt64,
                                     _ idleRefreshMs: UInt64, _ showCursor: Bool, _ fullChroma: Bool,
                                     _ ctx: UnsafeMutableRawPointer?, _ onFrame: FrameCallback,
                                     _ audioCtx: UnsafeMutableRawPointer?, _ onAudio: AudioCallback?,
                                     _ err: UnsafeMutablePointer<CChar>?, _ errLen: Int) -> Int32 {
    control.lock(); defer { control.unlock() }
    if let c = current { stopLocked(c) }
    guard CGPreflightScreenCaptureAccess() else {
        copyError("Screen Recording is not allowed for Aether Host (System Settings ▸ Privacy & Security)", err, errLen)
        return -1
    }
    declareUserActivity()
    holdDisplayAwake(true)
    do {
        let displays = listDisplays()
        guard Int(index) < displays.count else { throw NSError(domain: "Aether", code: 1, userInfo: [NSLocalizedDescriptionKey: "no such display"]) }
        let want = displays[Int(index)].id
        // Just after the screens change (a virtual display came or went) ScreenCaptureKit can lag.
        var display: SCDisplay?
        for attempt in 0..<20 where display == nil {
            if attempt > 0 { Thread.sleep(forTimeInterval: 0.1) }
            let content = try blocking { try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true) }
            display = content.displays.first(where: { $0.displayID == want })
        }
        guard let display else {
            throw NSError(domain: "Aether", code: 2, userInfo: [NSLocalizedDescriptionKey: "display not shareable"])
        }
        let w = Int(width) & ~1, h = Int(height) & ~1
        let converter = fullChroma ? ChromaConverter(width: w, height: h) : nil
        let encoder = try Encoder(width: w, height: h, fps: Int(fps), bitrate: bitrate, fullChroma: converter != nil, ctx: ctx, onFrame: onFrame)
        let full = encoder.fullChroma
        let cap = Capture(encoder: encoder, converter: full ? converter : nil, fps: Int(fps), idleRefreshMs: idleRefreshMs)
        cap.audioCtx = audioCtx
        cap.onAudio = onAudio

        let cfg = SCStreamConfiguration()
        cfg.width = w
        cfg.height = h
        cfg.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(max(fps, 30)))
        cfg.queueDepth = 4                        // shallow: never more than a frame or two behind
        // NV12 goes straight into the encoder; 4:4:4 is made from the full colours.
        cfg.pixelFormat = full ? kCVPixelFormatType_32BGRA : kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        cfg.colorMatrix = CGDisplayStream.yCbCrMatrix_ITU_R_709_2
        cfg.colorSpaceName = CGColorSpace.sRGB
        cfg.showsCursor = showCursor
        cfg.scalesToFit = true
        // Retina pixels, not the size in points scaled up (automatic can pick the latter: soft text).
        cfg.captureResolution = .best
        if onAudio != nil {
            cfg.capturesAudio = true
            cfg.sampleRate = 48_000
            cfg.channelCount = 2
            cfg.excludesCurrentProcessAudio = true
        }
        let filter = SCContentFilter(display: display, excludingWindows: [])
        let stream = SCStream(filter: filter, configuration: cfg, delegate: cap)
        try stream.addStreamOutput(cap, type: .screen, sampleHandlerQueue: cap.videoQueue)
        if onAudio != nil { try stream.addStreamOutput(cap, type: .audio, sampleHandlerQueue: cap.audioQueue) }
        try blocking { try await stream.startCapture() }
        cap.stream = stream
        cap.config = cfg
        cap.startIdleRefresh()
        current = cap
        FileHandle.standardError.write("capture: \(w)×\(h) @ \(fps) Hz, HEVC\(full ? " 4:4:4" : "") \(encoder.lowLatency ? "low-latency" : "standard") rate control\n".data(using: .utf8)!)
        return 0
    } catch {
        holdDisplayAwake(false)
        copyError(error.localizedDescription, err, errLen)
        return -1
    }
}

private func stopLocked(_ c: Capture) {
    c.videoQueue.sync { c.stopped = true; c.idleTimer?.cancel() }
    if let s = c.stream { _ = try? blocking { try await s.stopCapture() } }
    c.encoder.stop()
    current = nil
}

@_cdecl("aether_mac_capture_stop")
public func aether_mac_capture_stop() {
    control.lock(); defer { control.unlock() }
    if let c = current { stopLocked(c) }
    holdDisplayAwake(false)
}

/// Draw the cursor into the video only when the device asks (its pointer is locked); otherwise
/// the device shows its own pointer and a second, delayed one in the picture would trail it.
@_cdecl("aether_mac_show_cursor")
public func aether_mac_show_cursor(_ on: Bool) {
    guard let c = current, let stream = c.stream, let cfg = c.config, cfg.showsCursor != on else { return }
    cfg.showsCursor = on
    stream.updateConfiguration(cfg) { _ in }
}

/// False once the running capture has stopped by itself.
@_cdecl("aether_mac_capture_alive")
public func aether_mac_capture_alive() -> Bool { !(current?.died ?? false) }

@_cdecl("aether_mac_request_keyframe")
public func aether_mac_request_keyframe() {
    guard let c = current else { return }
    // Re-send the current picture as a keyframe now, not when the screen next changes.
    c.videoQueue.async {
        c.forceKey = true
        if let p = c.last, !c.stopped {
            let now = nowUs()
            c.send(p, pts: CMTime(value: CMTimeValue(now), timescale: 1_000_000), captureUs: now)
        }
    }
}

@_cdecl("aether_mac_set_bitrate")
public func aether_mac_set_bitrate(_ bps: UInt64) {
    guard let c = current else { return }
    c.videoQueue.async { c.pendingBitrate = bps }
}

@_cdecl("aether_mac_now_us")
public func aether_mac_now_us() -> UInt64 { nowUs() }
