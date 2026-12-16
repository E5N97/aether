import Metal
import os
import QuartzCore
import CoreVideo
import UIKit
import SwiftUI

/// Frame-paced renderer with the shortest path the compositor allows.
///
/// Decoded NV12 `CVPixelBuffer` → `CVMetalTextureCache` (zero-copy) → one YUV→RGB pass → present.
/// A `CAMetalDisplayLink` on its own high-priority thread hands over a drawable just before each
/// 120 Hz refresh with a frame latency of 1, and the newest decoded frame is drawn into it. This
/// replaced presenting on arrival, which waited on `nextDrawable()` (the compositor holds one of
/// the two drawables until the next present) and let Core Animation latch frames one or two
/// refreshes late: 23 ms decode→glass on device. A newer frame always replaces a waiting one.
/// On the iPad this runs on Metal 4 (`Metal4Backend`); the iOS Simulator has no Metal 4, so it
/// gets a minimal Metal 3 backend that exists only so the app can be tested there.
final class StreamRenderer: NSObject, CAMetalDisplayLinkDelegate, FrameSink, @unchecked Sendable {
    let kind = RendererKind.metal
    /// The viewport fits the stream's own pixel size, as the pointer mapping does.
    var displaySize: CGSize? { nil }
    /// Exact: the drawable's presented handler reports when it reached the glass.
    var renderNote: String? { nil }
    let layer: CAMetalLayer
    private let backend: RenderBackend
    private var textureCache: CVMetalTextureCache!
    private var link: CAMetalDisplayLink?

    private struct State {
        var pending: (CVPixelBuffer, FrameTiming)?      // newest decoded frame, overwritten
        var inFlight = false                            // GPU still drawing the previous one
        var planes: (CVMetalTexture, CVMetalTexture)?   // kept alive until the GPU is done
    }
    private let state = OSAllocatedUnfairLock(uncheckedState: State())
    /// Called when a frame actually reaches the glass.
    let onPresented: (@Sendable (FrameTiming, CFTimeInterval) -> Void)?

    init?(layer: CAMetalLayer, onPresented: (@Sendable (FrameTiming, CFTimeInterval) -> Void)? = nil) {
        guard let device = MTLCreateSystemDefaultDevice(), let library = device.makeDefaultLibrary() else { return nil }
        layer.device = device
        layer.pixelFormat = .bgra8Unorm
        layer.framebufferOnly = true
        layer.isOpaque = true                          // lets the compositor skip blending it
        layer.maximumDrawableCount = 3                 // the display link paces; latency stays 1 frame
        layer.presentsWithTransaction = false
        #if targetEnvironment(simulator)
        guard let backend = Metal3Backend(device: device, library: library, layer: layer) else { return nil }
        #else
        guard let backend = Metal4Backend(device: device, library: library, layer: layer) else { return nil }
        #endif
        self.backend = backend
        self.layer = layer
        self.onPresented = onPresented
        super.init()
        CVMetalTextureCacheCreate(nil, nil, device, nil, &textureCache)

        let link = CAMetalDisplayLink(metalLayer: layer)
        link.preferredFrameLatency = 1
        link.preferredFrameRateRange = CAFrameRateRange(minimum: 120, maximum: 120, preferred: 120)
        link.delegate = self
        self.link = link
        let box = Unchecked(link)
        let thread = Thread {
            box.value.add(to: .current, forMode: .default)
            RunLoop.current.run()
        }
        thread.name = "aether.render"
        thread.qualityOfService = .userInteractive
        thread.start()
    }

    deinit { link?.invalidate() }

    /// Called from the decoder output. Newest frame wins; never queues more than one.
    func submit(_ pixelBuffer: CVPixelBuffer, timing: FrameTiming) {
        state.withLockUnchecked { $0.pending = (pixelBuffer, timing) }
    }

    /// Render thread, once per refresh, with a drawable that will be on glass next refresh.
    func metalDisplayLink(_ link: CAMetalDisplayLink, needsUpdate update: CAMetalDisplayLink.Update) {
        let frame: (CVPixelBuffer, FrameTiming)? = state.withLockUnchecked { s in
            guard !s.inFlight, let f = s.pending else { return nil }
            s.pending = nil
            return f
        }
        guard let (pb, timing) = frame else { return }   // nothing new: the last frame stays up
        draw(pb, timing, into: update.drawable)
    }

    private func draw(_ pb: CVPixelBuffer, _ timing: FrameTiming, into drawable: CAMetalDrawable) {
        guard let y = texture(pb, plane: 0, format: .r8Unorm),
              let uv = texture(pb, plane: 1, format: .rg8Unorm),
              let yTex = CVMetalTextureGetTexture(y), let uvTex = CVMetalTextureGetTexture(uv) else { return }

        // Aspect-fit: a 16:9 desktop on the 4:3 iPad gets black bars, never stretching.
        let dw = Double(drawable.texture.width), dh = Double(drawable.texture.height)
        let sw = Double(CVPixelBufferGetWidth(pb)), sh = Double(CVPixelBufferGetHeight(pb))
        let scale = min(dw / sw, dh / sh)
        let w = (sw * scale).rounded(), h = (sh * scale).rounded()
        let viewport = MTLViewport(originX: ((dw - w) / 2).rounded(), originY: ((dh - h) / 2).rounded(),
                                   width: w, height: h, znear: 0, zfar: 1)

        state.withLockUnchecked { $0.planes = (y, uv); $0.inFlight = true }
        var t = timing
        t.committed = CACurrentMediaTime()
        let onPresented = onPresented
        let submitted = backend.render(y: yTex, uv: uvTex, viewport: viewport, drawable: drawable,
            presented: { [t] at in onPresented?(t, at) },
            gpuDone: { [self] in state.withLockUnchecked { $0.inFlight = false; $0.planes = nil } })
        if !submitted { state.withLockUnchecked { $0.inFlight = false; $0.planes = nil } }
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
