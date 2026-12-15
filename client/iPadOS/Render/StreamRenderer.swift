import Metal
import QuartzCore
import CoreVideo
import UIKit
import SwiftUI

/// Present-on-arrival renderer (PROJECT.md §9: never wait for vsync before submitting).
///
/// Decoded NV12 `CVPixelBuffer` → `CVMetalTextureCache` (zero-copy) → one YUV→RGB pass → present.
/// One frame in flight; a newer decoded frame replaces a waiting one instead of queueing.
/// On the iPad this runs on Metal 4 (`Metal4Backend`). The iOS Simulator has no Metal 4, so it
/// gets a minimal Metal 3 backend that exists only so the app can be tested there.
/// A `CADisplayLink` pinned at 120 Hz only holds ProMotion at 120; it never gates drawing.
final class StreamRenderer: @unchecked Sendable {
    let layer: CAMetalLayer
    private let backend: RenderBackend
    private var textureCache: CVMetalTextureCache!
    private let renderQueue = DispatchQueue(label: "aether.render", qos: .userInteractive)
    // Only touched on renderQueue:
    private var inFlight = false
    private var pending: (CVPixelBuffer, FrameTiming)?     // single "latest frame" slot, overwritten
    private var planes: (CVMetalTexture, CVMetalTexture)?  // kept alive until the GPU is done
    /// Called when a frame actually reaches the glass.
    let onPresented: (@Sendable (FrameTiming, CFTimeInterval) -> Void)?

    init?(layer: CAMetalLayer, onPresented: (@Sendable (FrameTiming, CFTimeInterval) -> Void)? = nil) {
        guard let device = MTLCreateSystemDefaultDevice(), let library = device.makeDefaultLibrary() else { return nil }
        layer.device = device
        layer.pixelFormat = .bgra8Unorm
        layer.framebufferOnly = true
        layer.maximumDrawableCount = 2                 // lowest latency the layer allows
        layer.presentsWithTransaction = false
        #if targetEnvironment(simulator)
        guard let backend = Metal3Backend(device: device, library: library, layer: layer) else { return nil }
        #else
        guard let backend = Metal4Backend(device: device, library: library, layer: layer) else { return nil }
        #endif
        self.backend = backend
        self.layer = layer
        self.onPresented = onPresented
        CVMetalTextureCacheCreate(nil, nil, device, nil, &textureCache)
    }

    /// Called from the decoder output. Newest frame wins; never queues more than one.
    func submit(_ pixelBuffer: CVPixelBuffer, timing: FrameTiming) {
        let box = Unchecked(pixelBuffer) // CVPixelBuffer is thread-safe but not marked Sendable
        renderQueue.async { [self] in
            if inFlight { pending = (box.value, timing); return }   // replace, don't queue
            draw(box.value, timing)
        }
    }

    private func draw(_ pb: CVPixelBuffer, _ timing: FrameTiming) {
        guard let y = texture(pb, plane: 0, format: .r8Unorm),
              let uv = texture(pb, plane: 1, format: .rg8Unorm),
              let yTex = CVMetalTextureGetTexture(y), let uvTex = CVMetalTextureGetTexture(uv),
              let drawable = layer.nextDrawable() else { return }

        // Aspect-fit: a 16:9 desktop on the 4:3 iPad gets black bars, never stretching.
        let dw = Double(drawable.texture.width), dh = Double(drawable.texture.height)
        let sw = Double(CVPixelBufferGetWidth(pb)), sh = Double(CVPixelBufferGetHeight(pb))
        let scale = min(dw / sw, dh / sh)
        let w = (sw * scale).rounded(), h = (sh * scale).rounded()
        let viewport = MTLViewport(originX: ((dw - w) / 2).rounded(), originY: ((dh - h) / 2).rounded(),
                                   width: w, height: h, znear: 0, zfar: 1)

        planes = (y, uv)
        inFlight = true
        let onPresented = onPresented
        let submitted = backend.render(y: yTex, uv: uvTex, viewport: viewport, drawable: drawable,
            presented: { at in onPresented?(timing, at) },
            gpuDone: { [self] in
                renderQueue.async { [self] in
                    inFlight = false
                    planes = nil
                    if let next = pending { pending = nil; draw(next.0, next.1) }
                }
            })
        if !submitted { inFlight = false; planes = nil }
    }

    private func texture(_ pb: CVPixelBuffer, plane: Int, format: MTLPixelFormat) -> CVMetalTexture? {
        var tex: CVMetalTexture?
        CVMetalTextureCacheCreateTextureFromImage(
            nil, textureCache, pb, nil, format,
            CVPixelBufferGetWidthOfPlane(pb, plane), CVPixelBufferGetHeightOfPlane(pb, plane), plane, &tex)
        return tex
    }
}

/// One NV12 → BGRA pass into a drawable, then present. Called only on the render queue.
private protocol RenderBackend: AnyObject {
    /// Returns false if nothing was submitted (then neither callback fires).
    func render(y: MTLTexture, uv: MTLTexture, viewport: MTLViewport, drawable: CAMetalDrawable,
                presented: @escaping @Sendable (CFTimeInterval) -> Void,
                gpuDone: @escaping @Sendable () -> Void) -> Bool
}

private func clearPass(_ attachment: MTLRenderPassColorAttachmentDescriptor, _ texture: MTLTexture) {
    attachment.texture = texture
    attachment.loadAction = .clear                     // black letterbox bars
    attachment.clearColor = MTLClearColor(red: 0, green: 0, blue: 0, alpha: 1)
    attachment.storeAction = .store
}

#if !targetEnvironment(simulator)
/// Metal 4: `MTL4CommandQueue`, one reusable command buffer + allocator (one frame in flight),
/// textures bound through an argument table and made resident through a residency set.
private final class Metal4Backend: RenderBackend {
    private let queue: MTL4CommandQueue
    private let commandBuffer: MTL4CommandBuffer
    private let allocator: MTL4CommandAllocator
    private let argumentTable: MTL4ArgumentTable
    private let frameResidency: MTLResidencySet       // this frame's two video planes
    private let pipeline: MTLRenderPipelineState

    init?(device: MTLDevice, library: MTLLibrary, layer: CAMetalLayer) {
        guard device.supportsFamily(.metal4),
              let queue = device.makeMTL4CommandQueue(),
              let commandBuffer = device.makeCommandBuffer(),
              let allocator = device.makeCommandAllocator() else { return nil }
        self.queue = queue
        self.commandBuffer = commandBuffer
        self.allocator = allocator
        let tableDesc = MTL4ArgumentTableDescriptor()
        tableDesc.maxTextureBindCount = 2
        let residencyDesc = MTLResidencySetDescriptor()
        residencyDesc.initialCapacity = 4
        do {
            argumentTable = try device.makeArgumentTable(descriptor: tableDesc)
            frameResidency = try device.makeResidencySet(descriptor: residencyDesc)
            let compiler = try device.makeCompiler(descriptor: MTL4CompilerDescriptor())
            let vertex = MTL4LibraryFunctionDescriptor()
            vertex.name = "fullscreen_vertex"
            vertex.library = library
            let fragment = MTL4LibraryFunctionDescriptor()
            fragment.name = "nv12_bt709_fragment"
            fragment.library = library
            let desc = MTL4RenderPipelineDescriptor()
            desc.vertexFunctionDescriptor = vertex
            desc.fragmentFunctionDescriptor = fragment
            desc.colorAttachments[0].pixelFormat = layer.pixelFormat
            pipeline = try compiler.makeRenderPipelineState(descriptor: desc)
        } catch {
            return nil
        }
        queue.addResidencySet(layer.residencySet)     // the layer's drawables
        queue.addResidencySet(frameResidency)
    }

    func render(y: MTLTexture, uv: MTLTexture, viewport: MTLViewport, drawable: CAMetalDrawable,
                presented: @escaping @Sendable (CFTimeInterval) -> Void,
                gpuDone: @escaping @Sendable () -> Void) -> Bool {
        // Safe to reuse: the previous frame's GPU work has finished.
        allocator.reset()
        frameResidency.removeAllAllocations()
        frameResidency.addAllocation(y)
        frameResidency.addAllocation(uv)
        frameResidency.commit()

        commandBuffer.beginCommandBuffer(allocator: allocator)
        let pass = MTL4RenderPassDescriptor()
        clearPass(pass.colorAttachments[0], drawable.texture)
        guard let enc = commandBuffer.makeRenderCommandEncoder(descriptor: pass) else {
            commandBuffer.endCommandBuffer()
            return false
        }
        enc.setRenderPipelineState(pipeline)
        enc.setViewport(viewport)
        argumentTable.setTexture(y.gpuResourceID, index: 0)
        argumentTable.setTexture(uv.gpuResourceID, index: 1)
        enc.setArgumentTable(argumentTable, stages: .fragment)
        enc.drawPrimitives(primitiveType: .triangle, vertexStart: 0, vertexCount: 3)
        enc.endEncoding()
        commandBuffer.endCommandBuffer()

        drawable.addPresentedHandler { d in
            if d.presentedTime > 0 { presented(d.presentedTime) }
        }
        let options = MTL4CommitOptions()
        options.addFeedbackHandler { _ in gpuDone() }
        queue.waitForDrawable(drawable)
        queue.commit([commandBuffer], options: options)
        queue.signalDrawable(drawable)
        drawable.present()
        return true
    }
}
#else
/// Simulator only: Metal 3 command buffers. Present time ≈ GPU completion (no presented handler).
private final class Metal3Backend: RenderBackend {
    private let queue: MTLCommandQueue
    private let pipeline: MTLRenderPipelineState

    init?(device: MTLDevice, library: MTLLibrary, layer: CAMetalLayer) {
        guard let queue = device.makeCommandQueue() else { return nil }
        let desc = MTLRenderPipelineDescriptor()
        desc.vertexFunction = library.makeFunction(name: "fullscreen_vertex")
        desc.fragmentFunction = library.makeFunction(name: "nv12_bt709_fragment")
        desc.colorAttachments[0].pixelFormat = layer.pixelFormat
        guard let pipeline = try? device.makeRenderPipelineState(descriptor: desc) else { return nil }
        self.queue = queue
        self.pipeline = pipeline
    }

    func render(y: MTLTexture, uv: MTLTexture, viewport: MTLViewport, drawable: CAMetalDrawable,
                presented: @escaping @Sendable (CFTimeInterval) -> Void,
                gpuDone: @escaping @Sendable () -> Void) -> Bool {
        guard let cmd = queue.makeCommandBuffer() else { return false }
        let pass = MTLRenderPassDescriptor()
        clearPass(pass.colorAttachments[0], drawable.texture)
        guard let enc = cmd.makeRenderCommandEncoder(descriptor: pass) else { return false }
        enc.setRenderPipelineState(pipeline)
        enc.setViewport(viewport)
        enc.setFragmentTexture(y, index: 0)
        enc.setFragmentTexture(uv, index: 1)
        enc.drawPrimitives(type: .triangle, vertexStart: 0, vertexCount: 3)
        enc.endEncoding()
        cmd.present(drawable)
        cmd.addCompletedHandler { _ in
            presented(CACurrentMediaTime())
            gpuDone()
        }
        cmd.commit()
        return true
    }
}
#endif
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
    var onPresented: (@Sendable (FrameTiming, CFTimeInterval) -> Void)?
    private(set) lazy var renderer = StreamRenderer(layer: metalLayer, onPresented: onPresented)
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
    /// Hands the renderer to the session once the Metal layer exists.
    var onRenderer: (StreamRenderer) -> Void = { _ in }
    var onPresented: (@Sendable (FrameTiming, CFTimeInterval) -> Void)?

    func makeUIViewController(context: Context) -> StreamViewController {
        let vc = StreamViewController()
        vc.streamView.onPresented = onPresented
        if let r = vc.streamView.renderer { onRenderer(r) }
        return vc
    }
    func updateUIViewController(_ vc: StreamViewController, context: Context) {}
}
