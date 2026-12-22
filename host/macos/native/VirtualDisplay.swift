// A display sized for the device (CGVirtualDisplay): the Mac draws a real Retina screen at the
// iPad's or iPhone's resolution and refresh rate, so nothing is scaled. It belongs to this process:
// when the session ends (or the host exits or crashes) macOS removes it and puts the Mac's own
// screens back as they were.
import CoreGraphics
import Foundation

nonisolated(unsafe) var virtualDisplay: CGVirtualDisplay?
/// The screens that mirror the virtual display, with the mode each had before, to put back.
nonisolated(unsafe) var mirroredScreens: [(CGDirectDisplayID, CGDisplayMode?)] = []
/// A new serial each time: macOS remembers displays by serial and is slow to forget a removed one.
nonisolated(unsafe) var virtualSerial: UInt32 = UInt32(truncatingIfNeeded: Int(Date().timeIntervalSince1970)) & 0xFFFF
let virtualQueue = DispatchQueue(label: "aether.virtual-display")

/// Create a `width`×`height` pixel display at `hz` (HiDPI: half that in points, like the device).
/// With `only`, the Mac's other screens mirror it, so every window is on the streamed display.
/// Returns its CGDirectDisplayID, or 0.
@_cdecl("aether_mac_vd_create")
public func aether_mac_vd_create(_ width: UInt32, _ height: UInt32, _ hz: UInt32, _ only: Bool,
                                 _ err: UnsafeMutablePointer<CChar>?, _ errLen: Int) -> UInt32 {
    control.lock(); defer { control.unlock() }
    // A sleeping screen is woken first: a display created meanwhile never came online.
    _ = listDisplays()
    // Right after the last one went away macOS sometimes never brings a new one online: try again.
    for attempt in 0..<3 {
        removeVirtual()
        if attempt > 0 { Thread.sleep(forTimeInterval: 0.5) }
        let id = createVirtual(width, height, hz, only, err, errLen)
        if id != 0, activeDisplays(waitForMode: false).contains(where: { $0.id == id }) { return id }
    }
    removeVirtual()
    copyError("the virtual display did not come online", err, errLen)
    return 0
}

private func createVirtual(_ width: UInt32, _ height: UInt32, _ hz: UInt32, _ only: Bool,
                           _ err: UnsafeMutablePointer<CChar>?, _ errLen: Int) -> UInt32 {
    let w = width & ~1, h = height & ~1
    let desc = CGVirtualDisplayDescriptor()
    desc.queue = virtualQueue
    desc.name = "Aether"
    desc.maxPixelsWide = w
    desc.maxPixelsHigh = h
    // A 13" tablet-sized panel, so macOS picks sensible text sizes.
    let ppmm = 264.0 / 25.4
    desc.sizeInMillimeters = CGSize(width: Double(w) / ppmm, height: Double(h) / ppmm)
    desc.vendorID = 0xAE7E
    desc.productID = 0x0001
    virtualSerial &+= 1
    desc.serialNum = virtualSerial
    desc.terminationHandler = { _, _ in }
    guard let display = CGVirtualDisplay(descriptor: desc), display.displayID != 0 else {
        copyError("macOS refused to create the virtual display", err, errLen)
        return 0
    }
    let settings = CGVirtualDisplaySettings()
    settings.hiDPI = 1
    // WindowServer composites no faster than the Mac's fastest real screen: above that, frames on a
    // virtual display queue up (measured on a 60 Hz MacBook Air: ~40 ms late at 120 or 240 Hz,
    // on time at 60). So run it at the Mac's own top rate (120 on ProMotion), not the device's.
    let physical = activeDisplays(waitForMode: false).map(\.hz).max() ?? 60
    var rate = Double(min(max(hz, 30), UInt32(max(physical, 60))))
    if let o = ProcessInfo.processInfo.environment["AETHER_VD_HZ"], let v = Double(o) { rate = v }
    var modes = [CGVirtualDisplayMode(width: w / 2, height: h / 2, refreshRate: rate)]
    if rate > 60 { modes.append(CGVirtualDisplayMode(width: w / 2, height: h / 2, refreshRate: 60)) }
    settings.modes = modes.compactMap { $0 }
    guard display.apply(settings) else {
        copyError("macOS refused the virtual display's mode \(w / 2)×\(h / 2) @ \(Int(rate)) Hz", err, errLen)
        return 0
    }
    virtualDisplay = display
    let id = display.displayID
    // Wait for it to come online (it takes a moment), then arrange the screens.
    for _ in 0..<60 where !activeDisplays(waitForMode: false).contains(where: { $0.id == id }) {
        Thread.sleep(forTimeInterval: 0.05)
    }
    guard activeDisplays(waitForMode: false).contains(where: { $0.id == id }) else { return 0 }
    if only { mirrorOthers(onto: id) }
    return id
}

@_cdecl("aether_mac_vd_destroy")
public func aether_mac_vd_destroy() {
    control.lock(); defer { control.unlock() }
    removeVirtual()
}

/// Put the Mac's own screens back (un-mirror) before the virtual display goes.
func removeVirtual() {
    if !mirroredScreens.isEmpty {
        var config: CGDisplayConfigRef?
        if CGBeginDisplayConfiguration(&config) == .success, let config {
            for (o, mode) in mirroredScreens {
                CGConfigureDisplayMirrorOfDisplay(config, o, kCGNullDirectDisplay)
                if let mode { CGConfigureDisplayWithDisplayMode(config, o, mode, nil) }
            }
            if CGCompleteDisplayConfiguration(config, .forSession) != .success { CGCancelDisplayConfiguration(config) }
        }
        mirroredScreens = []
        Thread.sleep(forTimeInterval: 0.3)
    }
    virtualDisplay = nil
}

/// Make `id` the main display and have every other screen mirror it (macOS undoes this by itself
/// when the virtual display goes away).
func mirrorOthers(onto id: CGDirectDisplayID) {
    let others = activeDisplays(waitForMode: false).map(\.id).filter { $0 != id }
    let saved = others.map { ($0, CGDisplayCopyDisplayMode($0)) }
    var config: CGDisplayConfigRef?
    guard CGBeginDisplayConfiguration(&config) == .success, let config else { return }
    CGConfigureDisplayOrigin(config, id, 0, 0)
    for o in others { CGConfigureDisplayMirrorOfDisplay(config, o, id) }
    if CGCompleteDisplayConfiguration(config, .forSession) == .success {
        mirroredScreens = saved
    } else {
        CGCancelDisplayConfiguration(config)
    }
    // Let the new arrangement settle before capture starts.
    Thread.sleep(forTimeInterval: 0.3)
}
