import AVFoundation
import CoreMedia
import CoreVideo
import IOSurface
import QuartzCore
import UIKit
import os

/// Decoded frames straight into an `AVSampleBufferDisplayLayer`, the path Moonlight uses.
///
/// The Metal renderer's picture is always composited by Core Animation, which costs a second
/// 120 Hz refresh between commit and glass. A video layer showing an IOSurface-backed NV12 buffer
/// can instead be put on a hardware overlay plane (direct scan-out), so the compositor is not in
/// the path. Each decoded `CVPixelBuffer` is wrapped in a `CMSampleBuffer` marked
/// display-immediately and enqueued at once: no timebase, no pacing of our own. If the renderer
/// is not ready for more, one frame waits and a newer one replaces it; nothing queues up.
///
/// On-glass time: the renderer has no presented callback. A display link on its own thread asks
/// once per refresh which buffer is on screen (`displayedPixelBuffer`), and the first refresh
/// at which our buffer shows up is taken as its on-glass time. That is an estimate (see `tick`),
/// and the HUD says so.
final class VideoLayerRenderer: NSObject, FrameSink, @unchecked Sendable {
    let kind = RendererKind.videoLayer
    /// Main thread only. Replaced with a fresh one if the renderer keeps failing.
    private(set) var layer: AVSampleBufferDisplayLayer
    private weak var host: CALayer?
    /// Called when a frame is (estimated to be) on glass.
    let onPresented: (@Sendable (FrameTiming, CFTimeInterval) -> Void)?

    /// Identified by IOSurface, not by holding the buffer: holding them would keep VideoToolbox's
    /// pool from recycling surfaces (8.5 MB each at 2752×2064). The surface on screen is held by
    /// the renderer, so it can't have been reused since, and the newest entry with that ID is the
    /// frame being shown.
    private struct Enqueued {
        let surface: IOSurfaceID
        let timing: FrameTiming
    }
    private struct State {
        var renderer: AVSampleBufferVideoRenderer
        var format: CMVideoFormatDescription?
        var displaySize: CGSize?
        /// Waiting for the renderer to take more; a newer frame overwrites it.
        var pending: (CVPixelBuffer, FrameTiming)?
        var waiting = false
        /// Enqueued but not yet seen on screen, oldest first.
        var onScreen: [Enqueued] = []
        /// `displayedPixelBuffer` has identified one of our frames at least once.
        var feedback = false
        /// No display feedback at all: on-glass is assumed to be the next refresh after enqueue.
        var noFeedback = false
        /// When the first frame was enqueued (0: none yet).
        var firstEnqueue = 0.0
        /// Consecutive frames that found the renderer failed.
        var failures = 0
        var replacing = false
    }
    private let state: OSAllocatedUnfairLock<State>
    private let readyQueue = DispatchQueue(label: "aether.videolayer", qos: .userInteractive)
    private var link: CADisplayLink?

    /// Main thread. Adds the video layer under everything else in `host` (the cursor stays on top).
    @MainActor init(host: CALayer, onPresented: (@Sendable (FrameTiming, CFTimeInterval) -> Void)? = nil) {
        let layer = Self.makeLayer()
        self.layer = layer
        self.host = host
        self.onPresented = onPresented
        state = OSAllocatedUnfairLock(uncheckedState: State(renderer: layer.sampleBufferRenderer))
        super.init()
        host.insertSublayer(layer, at: 0)

        // Its own thread, like the Metal display link: a busy main thread (SwiftUI, input) must
        // not delay the observation and so inflate "render".
        let target = DisplayLinkTarget()
        target.owner = self
        let link = CADisplayLink(target: target, selector: #selector(DisplayLinkTarget.tick(_:)))
        link.preferredFrameRateRange = CAFrameRateRange(minimum: 120, maximum: 120, preferred: 120)
        self.link = link
        let box = Unchecked(link)
        let thread = Thread {
            box.value.add(to: .current, forMode: .default)
            RunLoop.current.run()
        }
        thread.name = "aether.videolayer"
        thread.qualityOfService = .userInteractive
        thread.start()
    }

    deinit { link?.invalidate() }

    @MainActor private static func makeLayer() -> AVSampleBufferDisplayLayer {
        let l = AVSampleBufferDisplayLayer()
        l.videoGravity = .resizeAspect                // black bars, never stretched or cropped
        l.backgroundColor = UIColor.black.cgColor
        l.isOpaque = true
        l.preventsDisplaySleepDuringVideoPlayback = true
        return l
    }

    /// Main thread, from the view's layout.
    @MainActor func layout(frame: CGRect, scale: CGFloat) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        layer.frame = frame
        layer.contentsScale = scale
        CATransaction.commit()
    }

    var displaySize: CGSize? { state.withLockUnchecked { $0.displaySize } }

    var renderNote: String? {
        state.withLockUnchecked { $0.noFeedback }
            ? "Floor: next refresh after enqueue (no feedback)"
            : "First refresh the layer reports it shown, ±1"
    }

    // MARK: frames in (network thread)

    func submit(_ pixelBuffer: CVPixelBuffer, timing: FrameTiming) {
        Self.tagColour(pixelBuffer)
        var replace = false
        state.withLockUnchecked { s in
            let r = s.renderer
            // After backgrounding or a media services reset the renderer fails or asks for a
            // flush. These are decoded images, not compressed frames, so nothing references the
            // past: flushing and enqueueing this frame is the whole recovery (no keyframe needed).
            if r.status == .failed || r.requiresFlushToResumeDecoding {
                r.flush()
                s.format = nil
                s.failures += 1
                if s.failures >= 3, !s.replacing {   // flushing doesn't help: start a new layer
                    s.replacing = true
                    replace = true
                }
            } else {
                s.failures = 0
            }
            if r.isReadyForMoreMediaData {
                s.pending = nil                       // older and never shown: dropped
                enqueue(pixelBuffer, timing, &s)
            } else {
                s.pending = (pixelBuffer, timing)
                if !s.waiting {
                    s.waiting = true
                    r.requestMediaDataWhenReady(on: readyQueue) { [weak self] in self?.drain() }
                }
            }
        }
        if replace { DispatchQueue.main.async { [weak self] in MainActor.assumeIsolated { self?.replaceLayer() } } }
    }

    private func drain() {
        state.withLockUnchecked { s in
            if let (pb, t) = s.pending, s.renderer.isReadyForMoreMediaData {
                s.pending = nil
                enqueue(pb, t, &s)
            }
            if s.pending == nil, s.waiting {
                s.renderer.stopRequestingMediaData()
                s.waiting = false
            }
        }
    }

    /// Under the state lock, which also serialises the renderer's enqueue calls.
    private func enqueue(_ pb: CVPixelBuffer, _ timing: FrameTiming, _ s: inout State) {
        let previous = s.format
        guard let sample = Self.sampleBuffer(pb, format: &s.format) else { return }
        if let f = s.format, previous.map({ !CFEqual($0, f) }) ?? true {
            // What the layer fits into its bounds (clean aperture and pixel aspect included).
            s.displaySize = CMVideoFormatDescriptionGetPresentationDimensions(f, usePixelAspectRatio: true,
                                                                              useCleanAperture: true)
        }
        var t = timing
        t.committed = CACurrentMediaTime()
        s.renderer.enqueue(sample)
        if s.firstEnqueue == 0 { s.firstEnqueue = t.committed }
        s.onScreen.append(Enqueued(surface: Self.surfaceID(pb), timing: t))
        if s.onScreen.count > 8 { s.onScreen.removeFirst() }   // far more than ever wait to show
    }

    /// The Metal shader converts with BT.709 video-range coefficients whatever the stream says, so
    /// the buffers are tagged BT.709 throughout and both renderers show the same colours. (A
    /// missing tag would leave the system guessing, typically BT.601 at this size: wrong greens.)
    /// Unverified detail: the system colour-manages a BT.709 transfer slightly differently from
    /// the Metal path's untagged sRGB output, so dark tones may differ a touch.
    static func tagColour(_ pb: CVPixelBuffer) {
        CVBufferSetAttachment(pb, kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2, .shouldPropagate)
        CVBufferSetAttachment(pb, kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_ITU_R_709_2, .shouldPropagate)
        CVBufferSetAttachment(pb, kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_709_2, .shouldPropagate)
    }

    /// Wrap a decoded image for the renderer. The format description is reused while the
    /// buffers keep matching it (size, pixel format, colour tags).
    static func sampleBuffer(_ pb: CVPixelBuffer, format: inout CMVideoFormatDescription?) -> CMSampleBuffer? {
        if format.map({ !CMVideoFormatDescriptionMatchesImageBuffer($0, imageBuffer: pb) }) ?? true {
            var f: CMVideoFormatDescription?
            guard CMVideoFormatDescriptionCreateForImageBuffer(allocator: nil, imageBuffer: pb,
                                                               formatDescriptionOut: &f) == noErr else { return nil }
            format = f
        }
        guard let format else { return nil }
        // Display-immediately ignores the time; a valid one keeps the renderer's bookkeeping sane.
        var timing = CMSampleTimingInfo(duration: .invalid,
                                        presentationTimeStamp: CMClockGetTime(CMClockGetHostTimeClock()),
                                        decodeTimeStamp: .invalid)
        var sample: CMSampleBuffer?
        guard CMSampleBufferCreateReadyWithImageBuffer(allocator: nil, imageBuffer: pb, formatDescription: format,
                                                       sampleTiming: &timing, sampleBufferOut: &sample) == noErr,
              let sample,
              let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: true) as? [NSMutableDictionary],
              let first = attachments.first else { return nil }
        first[kCMSampleAttachmentKey_DisplayImmediately] = true
        return sample
    }

    private static func surfaceID(_ pb: CVPixelBuffer) -> IOSurfaceID {
        CVPixelBufferGetIOSurface(pb).map { IOSurfaceGetID($0.takeUnretainedValue()) } ?? 0
    }

    // MARK: on glass (display-link thread)

    /// Once per refresh, shortly after the vsync at `link.timestamp`.
    ///
    /// The previous tick (one refresh earlier) did not see our buffer on screen; this one does.
    /// If "displayed" means scanned out, it went on glass at the vsync that just passed,
    /// `link.timestamp`: that is what is reported. If the renderer reports a buffer as displayed
    /// once the compositor has latched it, glass is one refresh later and this reads a refresh
    /// (8.3 ms) low; if the feedback itself lags, it reads high. Hence "estimated" in the HUD.
    /// A frame enqueued after that vsync cannot have been on glass at it, so it gets the next one
    /// (`targetTimestamp`). Using the link's timestamps, not the callback's own time, keeps
    /// callback jitter out of the figure.
    fileprivate func tick(_ link: CADisplayLink) {
        let vsync = link.timestamp, next = link.targetTimestamp
        guard let renderer = state.withLockUnchecked({ $0.onScreen.isEmpty ? nil : $0.renderer }) else { return }
        // Outside the lock: it may be a round trip to the media server, and the network thread
        // must not wait for it.
        let shown = renderer.displayedPixelBuffer()
        let report: (FrameTiming, CFTimeInterval)? = state.withLockUnchecked { s in
            guard s.renderer === renderer else { return nil }
            if let shown {
                let id = Self.surfaceID(shown)
                if id != 0, let i = s.onScreen.lastIndex(where: { $0.surface == id }) {
                    let f = s.onScreen[i]
                    s.onScreen.removeFirst(i + 1)     // older ones were replaced before showing
                    s.feedback = true
                    s.noFeedback = false
                    return (f.timing, f.timing.committed <= vsync ? vsync : next)
                }
            }
            // No feedback after a quarter second of frames: the renderer doesn't report what it
            // shows. Fall back to the earliest possible on-glass time, labelled as such.
            if !s.feedback, s.firstEnqueue > 0, vsync - s.firstEnqueue > 0.25 { s.noFeedback = true }
            guard s.noFeedback, let i = s.onScreen.lastIndex(where: { $0.timing.committed <= vsync }) else { return nil }
            let f = s.onScreen[i]
            s.onScreen.removeFirst(i + 1)
            return (f.timing, vsync)
        }
        if let (t, at) = report { onPresented?(t, at) }
    }

    // MARK: recovery (main thread)

    /// Flushing didn't bring the renderer back: give the view a new video layer in the same spot.
    @MainActor private func replaceLayer() {
        let old = layer
        let new = Self.makeLayer()
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        new.frame = old.frame
        new.contentsScale = old.contentsScale
        if let host, old.superlayer === host { host.replaceSublayer(old, with: new) }
        CATransaction.commit()
        layer = new
        state.withLockUnchecked { s in
            if s.waiting { s.renderer.stopRequestingMediaData() }
            s = State(renderer: new.sampleBufferRenderer)
        }
        old.sampleBufferRenderer.flush(removingDisplayedImage: true, completionHandler: nil)
    }
}

/// CADisplayLink retains its target; this keeps the renderer free to go away with the view.
private final class DisplayLinkTarget: NSObject {
    weak var owner: VideoLayerRenderer?
    @objc func tick(_ link: CADisplayLink) { owner?.tick(link) }
}
