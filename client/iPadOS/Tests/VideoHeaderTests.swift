import Testing
import Foundation
@testable import Aether

@Suite struct VideoHeaderTests {
    @Test func goldenVectorMatchesRust() throws {
        let url = try #require(Bundle(for: Marker.self).url(forResource: "header_v1", withExtension: "hex"))
        let hex = try String(contentsOf: url, encoding: .utf8).filter { !$0.isWhitespace }
        let bytes = stride(from: 0, to: hex.count, by: 2).map { i -> UInt8 in
            let s = hex.index(hex.startIndex, offsetBy: i)
            return UInt8(hex[s..<hex.index(s, offsetBy: 2)], radix: 16)!
        }
        try bytes.withUnsafeBytes { buf in
            let (h, payload) = try VideoHeader.parse(buf)
            #expect(h.keyframe && h.fec && !h.hdr && h.codec == .hevc)
            #expect(h.streamID == 0x0102 && h.frameID == 0xDEADBEEF)
            #expect(h.shardIndex == 3 && h.dataShards == 10 && h.parityShards == 2 && h.payloadLen == 4)
            #expect(h.captureTimestampUs == 0x0011_2233_4455_6677 && h.encodeTimestampUs == 0x0011_2233_4455_7788)
            #expect(Array(payload) == [0xCA, 0xFE, 0xBA, 0xBE])
        }
    }

    @Test func wraparound() {
        #expect(frameNewer(0, .max))
        #expect(!frameNewer(.max, 0))
    }
}

private final class Marker {}
