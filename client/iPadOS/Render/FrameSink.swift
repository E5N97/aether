import CoreGraphics
import CoreVideo
import Foundation

/// Where decoded frames go: the Metal renderer or the video layer. The decoder output calls
/// `submit` on the network thread, with no queue in between.
protocol FrameSink: AnyObject, Sendable {
    var kind: RendererKind { get }
    /// Newest frame wins; never queues more than one.
    func submit(_ pixelBuffer: CVPixelBuffer, timing: FrameTiming)
    /// Size the picture is shown at (aspect fit), if it differs from the stream's pixel size:
    /// pointer mapping must use exactly what the layer shows. Any thread.
    var displaySize: CGSize? { get }
    /// Set when "render" (on glass) is not an exact measurement: says what it is instead.
    var renderNote: String? { get }
}

/// Display menu → Renderer. Applies to the next connection.
enum RendererKind: String, CaseIterable, Identifiable, Sendable {
    /// AVSampleBufferDisplayLayer: the system may scan the video out directly (overlay plane)
    /// instead of compositing it, which saves a refresh.
    case videoLayer
    /// CAMetalLayer + CAMetalDisplayLink: exact present timestamps, always composited.
    case metal

    var id: String { rawValue }
    var title: String {
        switch self {
        case .videoLayer: "Air Protocol (lowest latency)"
        case .metal: "Metal (compatibility)"
        }
    }
    /// Short form for the HUD and the host's session log.
    var shortName: String {
        switch self {
        case .videoLayer: "Air Protocol"
        case .metal: "Metal"
        }
    }

    static let defaultsKey = "renderer"
    static var current: RendererKind {
        UserDefaults.standard.string(forKey: defaultsKey).flatMap(RendererKind.init(rawValue:)) ?? .videoLayer
    }
}
