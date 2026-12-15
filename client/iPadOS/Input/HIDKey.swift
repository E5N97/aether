import UIKit

/// Keyboard → wire. `UIKey.keyCode` is already a USB HID usage (page 0x07), which is exactly
/// what the protocol carries; hosts map HID → Windows scancode / macOS CGKeyCode.
struct HIDKeyEvent: Sendable {
    let usage: UInt32
    let down: Bool
    let modifiers: UInt32

    @MainActor init?(_ press: UIPress, down: Bool) {
        guard let key = press.key else { return nil }
        usage = UInt32(key.keyCode.rawValue)
        self.down = down
        var m: UInt32 = 0
        if key.modifierFlags.contains(.shift) { m |= 1 }
        if key.modifierFlags.contains(.control) { m |= 2 }
        if key.modifierFlags.contains(.alternate) { m |= 4 }
        if key.modifierFlags.contains(.command) { m |= 8 }
        if key.modifierFlags.contains(.alphaShift) { m |= 16 }
        modifiers = m
    }
}
