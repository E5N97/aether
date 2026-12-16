import UIKit

/// Marketing name of this device ("iPad Pro 13-inch (M4)"), from its hardware identifier.
/// `UIDevice.name` is just "iPad" without a special entitlement, so the host would otherwise
/// see every device as "iPad".
enum DeviceModel {
    static var identifier: String {
        #if targetEnvironment(simulator)
        if let sim = ProcessInfo.processInfo.environment["SIMULATOR_MODEL_IDENTIFIER"] { return sim }
        #endif
        var u = utsname()
        uname(&u)
        return withUnsafeBytes(of: &u.machine) { String(decoding: $0.prefix { $0 != 0 }, as: UTF8.self) }
    }

    /// Full name, e.g. "iPad Pro 13-inch (M4)".
    @MainActor static var name: String { names[identifier]?.full ?? UIDevice.current.model }

    /// At most 13 characters, for the EDID monitor name Windows shows ("iPad Pro M4").
    @MainActor static var shortName: String { names[identifier]?.short ?? String(UIDevice.current.model.prefix(13)) }

    private static let names: [String: (full: String, short: String)] = {
        var m: [String: (String, String)] = [:]
        func add(_ ids: [String], _ full: String, _ short: String) { for i in ids { m[i] = (full, short) } }
        // iPad Pro
        add(["iPad13,4", "iPad13,5", "iPad13,6", "iPad13,7"], "iPad Pro 11-inch (M1)", "iPad Pro M1")
        add(["iPad13,8", "iPad13,9", "iPad13,10", "iPad13,11"], "iPad Pro 12.9-inch (M1)", "iPad Pro M1")
        add(["iPad14,3", "iPad14,4"], "iPad Pro 11-inch (M2)", "iPad Pro M2")
        add(["iPad14,5", "iPad14,6"], "iPad Pro 12.9-inch (M2)", "iPad Pro M2")
        add(["iPad16,3", "iPad16,4"], "iPad Pro 11-inch (M4)", "iPad Pro M4")
        add(["iPad16,5", "iPad16,6"], "iPad Pro 13-inch (M4)", "iPad Pro M4")
        add(["iPad17,1", "iPad17,2"], "iPad Pro 11-inch (M5)", "iPad Pro M5")
        add(["iPad17,3", "iPad17,4"], "iPad Pro 13-inch (M5)", "iPad Pro M5")
        // iPad Air
        add(["iPad13,16", "iPad13,17"], "iPad Air (M1)", "iPad Air M1")
        add(["iPad14,8", "iPad14,9"], "iPad Air 11-inch (M2)", "iPad Air M2")
        add(["iPad14,10", "iPad14,11"], "iPad Air 13-inch (M2)", "iPad Air M2")
        add(["iPad15,3", "iPad15,4"], "iPad Air 11-inch (M3)", "iPad Air M3")
        add(["iPad15,5", "iPad15,6"], "iPad Air 13-inch (M3)", "iPad Air M3")
        // iPad mini / iPad
        add(["iPad16,1", "iPad16,2"], "iPad mini (A17 Pro)", "iPad mini")
        add(["iPad15,7", "iPad15,8"], "iPad (A16)", "iPad A16")
        // iPhone
        add(["iPhone16,1"], "iPhone 15 Pro", "iPhone 15 Pro")
        add(["iPhone16,2"], "iPhone 15 Pro Max", "iPhone 15 PM")
        add(["iPhone17,1"], "iPhone 16 Pro", "iPhone 16 Pro")
        add(["iPhone17,2"], "iPhone 16 Pro Max", "iPhone 16 PM")
        add(["iPhone17,3"], "iPhone 16", "iPhone 16")
        add(["iPhone17,4"], "iPhone 16 Plus", "iPhone 16+")
        add(["iPhone17,5"], "iPhone 16e", "iPhone 16e")
        add(["iPhone18,1"], "iPhone 17 Pro", "iPhone 17 Pro")
        add(["iPhone18,2"], "iPhone 17 Pro Max", "iPhone 17 PM")
        add(["iPhone18,3"], "iPhone 17", "iPhone 17")
        add(["iPhone18,4"], "iPhone Air", "iPhone Air")
        return m
    }()
}
