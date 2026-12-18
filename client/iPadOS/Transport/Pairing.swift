import AetherCore
import Foundation
import Security

/// This device's identity: a private key made once and kept in the Keychain (this device only,
/// never synced or restored to another device). The core presents it as a client certificate on
/// every connection, and the PC pairs the device by its public key.
enum DeviceIdentity {
    private static let service = "Aether device identity"
    private static let account = "device-key-v1"

    /// SHA-256 of this device's public key (hex), once `install()` has run.
    nonisolated(unsafe) private(set) static var fingerprint = ""

    /// Load the key from the Keychain (making it on first launch) and hand it to the core.
    /// Call once at launch, before any connection or probe.
    static func install() {
        var key = load()
        if key == nil {
            var buf = [UInt8](repeating: 0, count: 512)
            let n = aether_generate_identity(&buf, buf.count)
            guard n > 0 else { return }
            let fresh = Data(buf[0..<n])
            _ = save(fresh)   // if the Keychain refuses, the device is known for this launch only
            key = fresh
        }
        guard let key else { return }
        var fp = [CChar](repeating: 0, count: 65)
        let ok = key.withUnsafeBytes { raw in
            aether_set_identity(raw.bindMemory(to: UInt8.self).baseAddress, key.count, &fp, fp.count)
        }
        if ok { fingerprint = String(decoding: fp.prefix { $0 != 0 }.map { UInt8(bitPattern: $0) }, as: UTF8.self) }
    }

    private static func query() -> [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: service,
         kSecAttrAccount as String: account]
    }

    private static func load() -> Data? {
        var q = query()
        q[kSecReturnData as String] = true
        q[kSecMatchLimit as String] = kSecMatchLimitOne
        var out: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess else { return nil }
        return out as? Data
    }

    private static func save(_ key: Data) -> Bool {
        var q = query()
        q[kSecValueData as String] = key
        // Readable after the first unlock (probes may run early), never leaves this device.
        q[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        SecItemDelete(query() as CFDictionary)
        return SecItemAdd(q as CFDictionary, nil) == errSecSuccess
    }
}

/// The key fingerprint each saved host presented when it was paired. A host that later presents
/// another key is refused (someone else at that address, or the PC was reinstalled) until the user
/// chooses to pair again.
enum HostPins {
    private static let key = "hostPins.v1"

    static func pin(for id: Host.ID, _ defaults: UserDefaults = .standard) -> String? {
        (defaults.dictionary(forKey: key) as? [String: String])?[id]
    }

    static func set(_ fingerprint: String, for id: Host.ID, _ defaults: UserDefaults = .standard) {
        guard fingerprint.count == 64 else { return }
        var all = (defaults.dictionary(forKey: key) as? [String: String]) ?? [:]
        all[id] = fingerprint
        defaults.set(all, forKey: key)
    }

    static func clear(_ id: Host.ID, _ defaults: UserDefaults = .standard) {
        var all = (defaults.dictionary(forKey: key) as? [String: String]) ?? [:]
        all.removeValue(forKey: id)
        defaults.set(all, forKey: key)
    }
}

extension Optional where Wrapped == String {
    /// A C string for the duration of `body` (NULL for nil).
    func withOptionalCString<R>(_ body: (UnsafePointer<CChar>?) -> R) -> R {
        switch self {
        case .some(let s): s.withCString { body($0) }
        case .none: body(nil)
        }
    }
}
