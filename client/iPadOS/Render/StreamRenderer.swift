import Metal
import QuartzCore
import CoreVideo
import UIKit
import SwiftUI

/// Present-on-arrival renderer (PROJECT.md §9: never wait for vsync before submitting).
///
/// Decoded NV12 `CVPixelBuffer` → `CVMetalTextureCache` (zero-copy) → one YUV→RGB pass → present.
/// A `CADisplayLink` pinned at 120 Hz exists only to hold ProMotion at 120; it does not gate drawing.
/// M2 will A/B this against a `CAMetalDisplayLink`-paced path on device with a photodiode.
final class StreamRenderer: @unchecked Sendable {
    let layer: CAMetalLayer
    private let device: MTLDevice
    private let queue: MTLCommandQueue
    private let pipeline: MTLRenderPipelineState
    private var textureCache: CVMetalTextureCache!
    private let renderQueue = DispatchQueue(label: "aether.render", qos: .userInteractive)
    private var inFlight = false                       // only touched on renderQueue
    private var pending: CVPixelBuffer?                // single "latest frame" slot, overwritten

    init?(layer: CAMetalLayer) {
        guard let device = MTLCreateSystemDefaultDevice(),
              let queue = device.makeCommandQueue(),
              let library = device.makeDefaultLibrary() else { return nil }
        self.layer = layer
        self.device = device
        self.queue = queue

        layer.device = device
        layer.pixelFormat = .bgra8Unorm
        layer.framebufferOnly = true
        layer.maximumDrawableCount = 2                 // lowest latency the layer allows
        layer.presentsWithTransaction = false

        let desc = MTLRenderPipelineDescriptor()
        desc.vertexFunction = library.makeFunction(name: "fullscreen_vertex")
        desc.fragmentFunction = library.makeFunction(name: "nv12_bt709_fragment")
        desc.colorAttachments[0].pixelFormat = layer.pixelFormat
        guard let pipeline = try? device.makeRenderPipelineState(descriptor: desc) else { return nil }
        self.pipeline = pipeline
        CVMetalTextureCacheCreate(nil, nil, device, nil, &textureCache)
    }

    /// Called from the decoder output callback. Newest frame wins; never queues more than one.
    func submit(_ pixelBuffer: CVPixelBuffer) {
        let box = Unchecked(pixelBuffer) // CVPixelBuffer is thread-safe but not marked Sendable
        renderQueue.async { [self] in
            if inFlight { pending = box.value; return }   // replace, don't queue
            draw(box.value)
        }
    }

    private func draw(_ pb: CVPixelBuffer) {
        guard let y = texture(pb, plane: 0, format: .r8Unorm),
              let uv = texture(pb, plane: 1, format: .rg8Unorm),
              let drawable = layer.nextDrawable(),
              let cmd = queue.makeCommandBuffer() else { return }

        let pass = MTLRenderPassDescriptor()
        pass.colorAttachments[0].texture = drawable.texture
        pass.colorAttachments[0].loadAction = .dontCare
        pass.colorAttachments[0].storeAction = .store
        guard let enc = cmd.makeRenderCommandEncoder(descriptor: pass) else { return }
        enc.setRenderPipelineState(pipeline)
        enc.setFragmentTexture(CVMetalTextureGetTexture(y), index: 0)
        enc.setFragmentTexture(CVMetalTextureGetTexture(uv), index: 1)
        enc.drawPrimitives(type: .triangle, vertexStart: 0, vertexCount: 3)
        enc.endEncoding()

        cmd.present(drawable)
        inFlight = true
        let keepAlive = Unchecked((y, uv)) // CVMetalTextures must outlive the GPU work
        cmd.addCompletedHandler { [self] _ in
            _ = keepAlive
            renderQueue.async { [self] in
                inFlight = false
                if let next = pending { pending = nil; draw(next) }
            }
        }
        cmd.commit()
    }

    private func texture(_ pb: CVPixelBuffer, plane: Int, format: MTLPixelFormat) -> CVMetalTexture? {
        var tex: CVMetalTexture?
        CVMetalTextureCacheCreateTextureFromImage(
            nil, textureCache, pb, nil, format,
            CVPixelBufferGetWidthOfPlane(pb, plane), CVPixelBufferGetHeightOfPlane(pb, plane), plane, &tex)
        return tex
    }
}

/// Carries a CoreVideo object across queues. CVPixelBuffer/CVMetalTexture are immutable,
/// reference-counted and thread-safe, but CoreVideo predates Sendable annotations.
struct Unchecked<T>: @unchecked Sendable {
    let value: T
    init(_ value: T) { self.value = value }
}

/// UIKit host view: owns the CAMetalLayer and the 120 Hz frame-rate hint.
final class StreamUIView: UIView {
    override class var layerClass: AnyClass { CAMetalLayer.self }
    var metalLayer: CAMetalLayer { layer as! CAMetalLayer }
    private(set) lazy var renderer = StreamRenderer(layer: metalLayer)
    private var link: CADisplayLink?

    override func didMoveToWindow() {
        super.didMoveToWindow()
        link?.invalidate()
        guard let window else { return }
        metalLayer.contentsScale = window.screen.nativeScale  // 1:1 pixels on the XDR panel
        let l = CADisplayLink(target: self, selector: #selector(tick))
        l.preferredFrameRateRange = CAFrameRateRange(minimum: 120, maximum: 120, preferred: 120)
        l.add(to: .main, forMode: .common)
        link = l
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        metalLayer.drawableSize = CGSize(width: bounds.width * metalLayer.contentsScale,
                                         height: bounds.height * metalLayer.contentsScale)
    }

    @objc private func tick(_ link: CADisplayLink) {}
}

/// Pointer lock is a view-controller property, so the stream lives in its own controller.
final class StreamViewController: UIViewController {
    let streamView = StreamUIView()
    override func loadView() { view = streamView }
    // Trackpad: hide the iPad pointer and receive raw deltas; the host draws the cursor.
    // (iPadOS grants the lock only when the scene is full screen / frontmost.)
    override var prefersPointerLocked: Bool { true }
    override var prefersHomeIndicatorAutoHidden: Bool { true }
    override var preferredScreenEdgesDeferringSystemGestures: UIRectEdge { .all }
}

struct StreamView: UIViewControllerRepresentable {
    func makeUIViewController(context: Context) -> StreamViewController { StreamViewController() }
    func updateUIViewController(_ vc: StreamViewController, context: Context) {}
}
