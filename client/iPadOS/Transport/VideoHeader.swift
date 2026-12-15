import Foundation

/// Swift mirror of `aether-protocol::header` (PROJECT.md §8.2). Must pass the shared golden vector.
struct VideoHeader: Equatable, Sendable {
    static let length = 32
    static let version: UInt8 = 1

    enum Codec: UInt8, Sendable { case h264 = 0, hevc = 1, av1 = 2 }
    enum ParseError: Error, Equatable {
        case tooShort, badVersion(UInt8), reservedFlags, unknownCodec, noDataShards, shardIndexOutOfRange, payloadLenMismatch
    }

    var keyframe: Bool
    var fec: Bool
    var codec: Codec
    var hdr: Bool
    var streamID: UInt16
    var frameID: UInt32
    var shardIndex: UInt16
    var dataShards: UInt16
    var parityShards: UInt16
    var payloadLen: UInt16
    var captureTimestampUs: UInt64
    var encodeTimestampUs: UInt64

    var isParity: Bool { shardIndex >= dataShards }

    /// Parses without copying; `payload` is a slice of the input.
    static func parse(_ d: UnsafeRawBufferPointer) throws(ParseError) -> (VideoHeader, UnsafeRawBufferPointer) {
        guard d.count >= length else { throw .tooShort }
        guard d[0] == version else { throw .badVersion(d[0]) }
        let flags = d[1]
        guard flags & 0b1110_0000 == 0 else { throw .reservedFlags }
        guard let codec = Codec(rawValue: (flags >> 2) & 0b11) else { throw .unknownCodec }

        func u16(_ i: Int) -> UInt16 { UInt16(d[i]) << 8 | UInt16(d[i + 1]) }
        func u32(_ i: Int) -> UInt32 { (0..<4).reduce(0) { $0 << 8 | UInt32(d[i + $1]) } }
        func u64(_ i: Int) -> UInt64 { (0..<8).reduce(0) { $0 << 8 | UInt64(d[i + $1]) } }

        let h = VideoHeader(
            keyframe: flags & 1 != 0, fec: flags & 2 != 0, codec: codec, hdr: flags & 0x10 != 0,
            streamID: u16(2), frameID: u32(4), shardIndex: u16(8), dataShards: u16(10),
            parityShards: u16(12), payloadLen: u16(14),
            captureTimestampUs: u64(16), encodeTimestampUs: u64(24))

        guard h.dataShards > 0 else { throw .noDataShards }
        guard UInt32(h.shardIndex) < UInt32(h.dataShards) + UInt32(h.parityShards) else { throw .shardIndexOutOfRange }
        let payload = UnsafeRawBufferPointer(rebasing: d[length...])
        guard payload.count == Int(h.payloadLen) else { throw .payloadLenMismatch }
        return (h, payload)
    }
}

/// `true` if `a` is newer than `b`, tolerant of wraparound (matches Rust `frame_newer`).
@inline(__always) func frameNewer(_ a: UInt32, _ b: UInt32) -> Bool { Int32(bitPattern: a &- b) > 0 }
