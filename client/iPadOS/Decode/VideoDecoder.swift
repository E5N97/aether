import VideoToolbox
import CoreMedia

/// Hardware-only VideoToolbox decoder. Input: one complete Annex-B access unit per call
/// (from the reassembler). Output: NV12 IOSurface-backed, Metal-compatible pixel buffers.
/// H.264 now; HEVC (VPS/SPS/PPS) and AV1 (sequence header OBU) in M5.
final class VideoDecoder: @unchecked Sendable {
    typealias Output = @Sendable (CVPixelBuffer, _ frameID: UInt32) -> Void
    enum DecodeError: Error { case noFormat, formatCreate(OSStatus), session(OSStatus), block(OSStatus) }

    private var format: CMVideoFormatDescription?
    private var session: VTDecompressionSession?
    private let output: Output

    init(output: @escaping Output) { self.output = output }

    func decodeH264(annexB: Data, frameID: UInt32) throws {
        let nalus = Self.splitAnnexB(annexB)
        if let sps = nalus.first(where: { $0.first.map { $0 & 0x1F == 7 } ?? false }),
           let pps = nalus.first(where: { $0.first.map { $0 & 0x1F == 8 } ?? false }) {
            try updateFormat(sps: sps, pps: pps)
        }
        guard let format, let session = try ensureSession(format) else { throw DecodeError.noFormat }

        // AVCC: 4-byte big-endian length prefix per NALU, parameter sets stripped.
        var avcc = Data(capacity: annexB.count + nalus.count * 4)
        for n in nalus where ![7, 8, 9].contains(n.first! & 0x1F) {
            var len = UInt32(n.count).bigEndian
            withUnsafeBytes(of: &len) { avcc.append(contentsOf: $0) }
            avcc.append(n)
        }

        var block: CMBlockBuffer?
        var status = avcc.withUnsafeBytes { raw -> OSStatus in
            CMBlockBufferCreateWithMemoryBlock(allocator: nil, memoryBlock: nil, blockLength: raw.count,
                                               blockAllocator: nil, customBlockSource: nil, offsetToData: 0,
                                               dataLength: raw.count, flags: 0, blockBufferOut: &block)
        }
        guard status == noErr, let block else { throw DecodeError.block(status) }
        status = avcc.withUnsafeBytes { CMBlockBufferReplaceDataBytes(with: $0.baseAddress!, blockBuffer: block,
                                                                      offsetIntoDestination: 0, dataLength: $0.count) }
        var sample: CMSampleBuffer?
        var size = avcc.count
        CMSampleBufferCreateReady(allocator: nil, dataBuffer: block, formatDescription: format, sampleCount: 1,
                                  sampleTimingEntryCount: 0, sampleTimingArray: nil, sampleSizeEntryCount: 1,
                                  sampleSizeArray: &size, sampleBufferOut: &sample)
        guard let sample else { throw DecodeError.block(status) }

        // Synchronous decode: we want each frame out ASAP, not throughput.
        VTDecompressionSessionDecodeFrame(session, sampleBuffer: sample, flags: [._1xRealTimePlayback],
                                          infoFlagsOut: nil) { [output] status, _, image, _, _ in
            guard status == noErr, let image else { return }
            output(image, frameID)
        }
    }

    private func updateFormat(sps: Data, pps: Data) throws {
        var fmt: CMFormatDescription?
        let status = sps.withUnsafeBytes { s in pps.withUnsafeBytes { p in
            let ptrs = [s.bindMemory(to: UInt8.self).baseAddress!, p.bindMemory(to: UInt8.self).baseAddress!]
            let sizes = [sps.count, pps.count]
            return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                allocator: nil, parameterSetCount: 2, parameterSetPointers: ptrs, parameterSetSizes: sizes,
                nalUnitHeaderLength: 4, formatDescriptionOut: &fmt)
        } }
        guard status == noErr, let fmt else { throw DecodeError.formatCreate(status) }
        if let session, let old = format, !VTDecompressionSessionCanAcceptFormatDescription(session, formatDescription: fmt) || !CMFormatDescriptionEqual(old, otherFormatDescription: fmt) {
            VTDecompressionSessionInvalidate(session)
            self.session = nil
        }
        format = fmt
    }

    private func ensureSession(_ format: CMVideoFormatDescription) throws -> VTDecompressionSession? {
        if let session { return session }
        let spec = [kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder: true] as CFDictionary
        let attrs = [
            kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            kCVPixelBufferMetalCompatibilityKey: true,
            kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary,
        ] as CFDictionary
        var s: VTDecompressionSession?
        let status = VTDecompressionSessionCreate(allocator: nil, formatDescription: format, decoderSpecification: spec,
                                                  imageBufferAttributes: attrs, outputCallback: nil,
                                                  decompressionSessionOut: &s)
        guard status == noErr, let s else { throw DecodeError.session(status) }
        VTSessionSetProperty(s, key: kVTDecompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        session = s
        return s
    }

    /// Split an Annex-B byte stream on 3- or 4-byte start codes.
    static func splitAnnexB(_ d: Data) -> [Data] {
        var out: [Data] = []
        let b = [UInt8](d)
        var i = 0, start = -1
        while i + 2 < b.count {
            if b[i] == 0, b[i + 1] == 0, b[i + 2] == 1 {
                if start >= 0 {
                    var end = i
                    if end > start, b[end - 1] == 0 { end -= 1 }   // 4-byte start code
                    out.append(Data(b[start..<end]))
                }
                i += 3; start = i
            } else { i += 1 }
        }
        if start >= 0, start < b.count { out.append(Data(b[start...])) }
        return out
    }
}
