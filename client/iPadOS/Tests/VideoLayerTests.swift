import CoreMedia
import CoreVideo
import Testing
@testable import Aether

@Suite struct VideoLayerTests {
    private func nv12(_ w: Int, _ h: Int) throws -> CVPixelBuffer {
        var pb: CVPixelBuffer?
        let attrs = [kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary] as CFDictionary
        CVPixelBufferCreate(nil, w, h, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, attrs, &pb)
        return try #require(pb)
    }

    @Test func wrapsDecodedFrameForImmediateDisplayInBT709() throws {
        let pb = try nv12(2752, 2064)
        VideoLayerRenderer.tagColour(pb)
        var format: CMVideoFormatDescription?
        let sample = try #require(VideoLayerRenderer.sampleBuffer(pb, format: &format))

        let attachments = try #require(CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [NSDictionary])
        #expect(attachments.first?[kCMSampleAttachmentKey_DisplayImmediately] as? Bool == true)
        #expect(CMSampleBufferGetImageBuffer(sample) === pb)

        let f = try #require(format)
        let ext = { (k: CFString) in CMFormatDescriptionGetExtension(f, extensionKey: k) as? String }
        #expect(ext(kCMFormatDescriptionExtension_YCbCrMatrix) == kCMFormatDescriptionYCbCrMatrix_ITU_R_709_2 as String)
        #expect(ext(kCMFormatDescriptionExtension_ColorPrimaries) == kCMFormatDescriptionColorPrimaries_ITU_R_709_2 as String)
        let size = CMVideoFormatDescriptionGetPresentationDimensions(f, usePixelAspectRatio: true, useCleanAperture: true)
        #expect(size == CGSize(width: 2752, height: 2064))
    }

    @Test func reusesFormatWhileFramesMatch() throws {
        var format: CMVideoFormatDescription?
        let a = try nv12(1920, 1080), b = try nv12(1920, 1080), c = try nv12(2752, 2064)
        for pb in [a, b, c] { VideoLayerRenderer.tagColour(pb) }
        _ = VideoLayerRenderer.sampleBuffer(a, format: &format)
        let first = try #require(format)
        _ = VideoLayerRenderer.sampleBuffer(b, format: &format)
        #expect(format === first)
        _ = VideoLayerRenderer.sampleBuffer(c, format: &format)
        #expect(format !== first)
    }
}
