// Tells devices on the local network that this Mac runs Aether (Bonjour), so they can offer it
// without anyone typing an address. Only its name, system and local addresses.
import dnssd
import Foundation

private let announceLock = NSLock()
nonisolated(unsafe) private var announced: DNSServiceRef?

/// Announce `name` on `port`, replacing what was announced before; an empty name withdraws it.
@_cdecl("aether_mac_announce")
public func aether_mac_announce(_ name: UnsafePointer<CChar>, _ port: UInt16, _ addresses: UnsafePointer<CChar>) {
    announceLock.withLock {
        if let a = announced { DNSServiceRefDeallocate(a); announced = nil }
        guard name.pointee != 0 else { return }
        var txt: [UInt8] = []
        for pair in ["os=macOS", "a=" + String(cString: addresses)] {
            let b = Array(pair.utf8.prefix(255))
            txt.append(UInt8(b.count)); txt += b
        }
        var ref: DNSServiceRef?
        let r = DNSServiceRegister(&ref, 0, 0, name, "_aether._udp", nil, nil, port.bigEndian, UInt16(txt.count), txt, nil, nil)
        if r == kDNSServiceErr_NoError { announced = ref }
        else { FileHandle.standardError.write("network: devices won't find this Mac by themselves (Bonjour error \(r))\n".data(using: .utf8)!) }
    }
}
