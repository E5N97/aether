import Darwin
import Foundation

/// Wake-on-LAN: the "magic packet" (6 × 0xFF, then the network card's MAC 16 times) that a
/// sleeping PC's network card listens for. Sent over UDP to ports 9 and 7:
/// - to the PC's own LAN address: with the PC asleep its card still answers ARP (Windows ARP
///   offload), so a unicast packet reaches it, and iOS needs no special entitlement for it;
/// - to the subnet's broadcast address and 255.255.255.255, for cards without ARP offload.
///   iOS may refuse broadcasts from a sideloaded app; that path is best effort.
/// Only works on the same network as the PC (not over Tailscale: the PC's Tailscale is asleep too).
enum WakeOnLan {
    static func packet(mac: String) -> [UInt8]? {
        let bytes = mac.split(whereSeparator: { $0 == ":" || $0 == "-" }).compactMap { UInt8($0, radix: 16) }
        guard bytes.count == 6 else { return nil }
        return [UInt8](repeating: 0xFF, count: 6) + Array([[UInt8]](repeating: bytes, count: 16).joined())
    }

    /// Sends the packet a few times (UDP is lossy and the card may be mid-transition), off the main thread.
    static func wake(mac: String, lanIPv4: [String]) {
        guard let packet = packet(mac: mac) else { return }
        var targets = lanIPv4
        for ip in lanIPv4 {
            let parts = ip.split(separator: ".")
            if parts.count == 4 { targets.append(parts.prefix(3).joined(separator: ".") + ".255") }   // /24 guess
        }
        targets.append("255.255.255.255")
        DispatchQueue.global(qos: .userInitiated).async {
            let fd = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP)
            guard fd >= 0 else { return }
            defer { close(fd) }
            var on: Int32 = 1
            setsockopt(fd, SOL_SOCKET, SO_BROADCAST, &on, socklen_t(MemoryLayout<Int32>.size))
            for round in 0..<3 {
                if round > 0 { usleep(300_000) }
                for ip in targets {
                    for port: UInt16 in [9, 7] {
                        var addr = sockaddr_in()
                        addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
                        addr.sin_family = sa_family_t(AF_INET)
                        addr.sin_port = port.bigEndian
                        guard inet_pton(AF_INET, ip, &addr.sin_addr) == 1 else { continue }
                        _ = packet.withUnsafeBytes { buf in
                            withUnsafePointer(to: &addr) {
                                $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                                    sendto(fd, buf.baseAddress, buf.count, 0, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}