import VideoToolbox
import CoreMedia

/// Hardware-only VideoToolbox decoder. Input: one complete Annex-B access unit per call
/// (from the reassembler). Output: NV12 IOSurface-backed, Metal-compatible pixel buffers.
/// H.264 and HEVC (the host default on AMD). AV1 (sequence header OBU) later.
final class VideoDecoder: @unchecked Sendable {
    typealias Output = @Sendable (CVPixelBuffer, _ frameID: UInt32) -> Void
    enum Codec: Sendable { case h264, hevc }
    enum DecodeError: Error { case noFormat, formatCreate(OSStatus), session(OSStatus), block(OSStatus) }

    private var format: CMVideoFormatDescription?
    private var session: VTDecompressionSession?
    private let output: Output
    private let onError: @Sendable (OSStatus) -> Void

    /// `onError` fires when a frame fails to decode; the caller should request a keyframe.
    init(output: @escaping Output, onError: @escaping @Sendable (OSStatus) -> Void = { _ in }) {
        self.output = output
        self.onError = onError
    }

    /// Drop the session (e.g. after iPadOS invalidated it in the background). The next frame
    /// rebuilds it; references are gone, so the caller must also request a keyframe.
    func reset() {
        if let session { VTDecompressionSessionInvalidate(session) }
        session = nil
    }

    /// NAL unit type and whether it is a parameter set / AUD (stripped from the sample).
    private static func nalType(_ n: Data, _ codec: Codec) -> UInt8 {
        guard let b = n.first else { return 0 }
        return codec == .h264 ? b & 0x1F : (b >> 1) & 0x3F
    }

    private static func isHeaderNAL(_ t: UInt8, _ codec: Codec) -> Bool {
        codec == .h264 ? [7, 8, 9].contains(t) : [32, 33, 34, 35].contains(t) // VPS SPS PPS AUD
    }

    func decode(annexB: Data, codec: Codec, frameID: UInt32) throws {
        let nalus = Self.splitAnnexB(annexB)
        let sets: [Data]
        switch codec {
        case .h264: sets = [7, 8].compactMap { t in nalus.first { Self.nalType($0, codec) == t } }
        case .hevc: sets = [32, 33, 34].compactMap { t in nalus.first { Self.nalType($0, codec) == t } }
        }
        if sets.count == (codec == .h264 ? 2 : 3) {
            try updateFormat(parameterSets: sets, codec: codec)
        }
        guard let format, let session = try ensureSession(format) else { throw DecodeError.noFormat }

        // Length-prefixed (4-byte BE) NAL units, parameter sets stripped.
        var sample = Data(capacity: annexB.count + nalus.count * 4)
        for n in nalus where !Self.isHeaderNAL(Self.nalType(n, codec), codec) {
            var len = UInt32(n.count).bigEndian
            withUnsafeBytes(of: &len) { sample.append(contentsOf: $0) }
            sample.append(n)
        }

        var block: CMBlockBuffer?
        var status = CMBlockBufferCreateWithMemoryBlock(
            allocator: nil, memoryBlock: nil, blockLength: sample.count, blockAllocator: nil,
            customBlockSource: nil, offsetToData: 0, dataLength: sample.count, flags: 0, blockBufferOut: &block)
        guard status == noErr, let block else { throw DecodeError.block(status) }
        status = sample.withUnsafeBytes {
            CMBlockBufferReplaceDataBytes(with: $0.baseAddress!, blockBuffer: block, offsetIntoDestination: 0, dataLength: $0.count)
        }
        guard status == noErr else { throw DecodeError.block(status) }

        var sampleBuffer: CMSampleBuffer?
        var size = sample.count
        status = CMSampleBufferCreateReady(
            allocator: nil, dataBuffer: block, formatDescription: format, sampleCount: 1,
            sampleTimingEntryCount: 0, sampleTimingArray: nil, sampleSizeEntryCount: 1,
            sampleSizeArray: &size, sampleBufferOut: &sampleBuffer)
        guard status == noErr, let sampleBuffer else { throw DecodeError.block(status) }

        // Synchronous decode: we want each frame out ASAP, not throughput.
        let status2 = VTDecompressionSessionDecodeFrame(session, sampleBuffer: sampleBuffer, flags: [._1xRealTimePlayback],
                                                        infoFlagsOut: nil) { [output, onError] status, _, image, _, _ in
            guard status == noErr, let image else { onError(status); return }
            output(image, frameID)
        }
        if status2 == kVTInvalidSessionErr { reset() }
        if status2 != noErr { onError(status2) }
    }

    private func updateFormat(parameterSets: [Data], codec: Codec) throws {
        var fmt: CMFormatDescription?
        // Keep every Data alive while VideoToolbox reads the raw pointers.
        let arrays = parameterSets.map { [UInt8]($0) }
        let status: OSStatus = arrays[0].withUnsafeBufferPointer { a in
            arrays[1].withUnsafeBufferPointer { b in
                let third = arrays.count > 2 ? arrays[2] : []
                return third.withUnsafeBufferPointer { c in
                    var ptrs = [a.baseAddress!, b.baseAddress!]
                    var sizes = [a.count, b.count]
                    if codec == .hevc { ptrs.append(c.baseAddress!); sizes.append(c.count) }
                    switch codec {
                    case .h264:
                        return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                            allocator: nil, parameterSetCount: ptrs.count, parameterSetPointers: ptrs,
                            parameterSetSizes: sizes, nalUnitHeaderLength: 4, formatDescriptionOut: &fmt)
                    case .hevc:
                        return CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                            allocator: nil, parameterSetCount: ptrs.count, parameterSetPointers: ptrs,
                            parameterSetSizes: sizes, nalUnitHeaderLength: 4, extensions: nil, formatDescriptionOut: &fmt)
                    }
                }
            }
        }
        guard status == noErr, let fmt else { throw DecodeError.formatCreate(status) }
        if let old = format, !CMFormatDescriptionEqual(old, otherFormatDescription: fmt), let session {
            VTDecompressionSessionInvalidate(session)
            self.session = nil
        }
        format = fmt
    }

    private func ensureSession(_ format: CMVideoFormatDescription) throws -> VTDecompressionSession? {
        if let session { return session }
        #if targetEnvironment(simulator)
        let spec = [:] as CFDictionary   // the simulator has no hardware decoder to require
        #else
        let spec = [kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder: true] as CFDictionary
        #endif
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
