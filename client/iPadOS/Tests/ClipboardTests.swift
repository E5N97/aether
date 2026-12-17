import Foundation
import Testing
@testable import Aether

@Suite struct ClipboardTests {
    @Test func fingerprintTellsContentApart() {
        let text = [("text/plain", Data("hello".utf8))]
        #expect(ClipboardSync.fingerprint(text) == ClipboardSync.fingerprint([("text/plain", Data("hello".utf8))]))
        #expect(ClipboardSync.fingerprint(text) != ClipboardSync.fingerprint([("text/plain", Data("hellp".utf8))]))
        #expect(ClipboardSync.fingerprint(text) != ClipboardSync.fingerprint([("text/html", Data("hello".utf8))]))
        #expect(ClipboardSync.fingerprint([]) != ClipboardSync.fingerprint(text))
    }
}
