// Aether host for macOS: input from the iPad as CGEvents (needs Accessibility).
// Pointer positions arrive normalized to the streamed display; keys as USB HID usages.
import AppKit
import ApplicationServices
import CoreGraphics
import Foundation
import IOKit.hidsystem
import IOKit.pwr_mgt

final class Injector: @unchecked Sendable {
    let source = CGEventSource(stateID: .hidSystemState)
    var display: CGDirectDisplayID = CGMainDisplayID()
    var pos = CGPoint.zero
    var held: Set<UInt32> = []          // mouse buttons down
    var keys: Set<UInt32> = []          // HID usages down
    var flags: CGEventFlags = []
    // Double clicks: macOS wants a click count on each down/up.
    var lastDown: (button: UInt32, at: TimeInterval, pos: CGPoint)?
    var clickCount: Int64 = 1
    var frac = CGPoint.zero
    var speed: CGFloat = 0          // smoothed pointer speed, points per ms
    var lastRel: TimeInterval = 0
    /// While an event of the pen is made: how it is held.
    private var stylus: Stylus?
    /// The pointer was last put somewhere (a finger, or an unlocked pointer), not moved from where it was.
    var placed = false

    init() { pos = CGEvent(source: nil)?.location ?? .zero }

    var bounds: CGRect { CGDisplayBounds(display) }

    /// Where macOS has the cursor now (global points). Movement is measured from here, never from
    /// a position kept on the side, so the two can't drift apart.
    private var cursor: CGPoint { CGEvent(source: nil)?.location ?? pos }

    private func post(_ e: CGEvent?, extra: CGEventFlags = []) {
        guard let e else { return }
        if let s = stylus { s.mark(e) }
        e.flags = flags.union(extra).union(CapsLock.isOn ? .maskAlphaShift : [])
        e.post(tap: .cghidEventTap)
    }

    private func moveType() -> CGEventType {
        if held.contains(0) { return .leftMouseDragged }
        if held.contains(1) { return .rightMouseDragged }
        if !held.isEmpty { return .otherMouseDragged }
        return .mouseMoved
    }

    private func mouseButton(_ b: UInt32) -> CGMouseButton {
        switch b { case 0: .left; case 1: .right; default: .center }
    }

    /// A move, or a drag with whichever button is held.
    private func moveEvent(_ p: CGPoint) -> CGEvent? {
        let b = held.min() ?? 0
        let e = CGEvent(mouseEventSource: source, mouseType: moveType(), mouseCursorPosition: p, mouseButton: mouseButton(b))
        if b > 1 { e?.setIntegerValueField(.mouseEventButtonNumber, value: Int64(b)) }
        return e
    }

    func moveAbs(_ x: Float, _ y: Float) {
        placed = true
        let r = bounds
        let p = CGPoint(x: r.minX + CGFloat(min(max(x, 0), 1)) * (r.width - 1),
                        y: r.minY + CGFloat(min(max(y, 0), 1)) * (r.height - 1))
        let c = cursor
        let d = CGPoint(x: p.x - c.x, y: p.y - c.y)
        pos = p
        let e = moveEvent(p)
        e?.setIntegerValueField(.mouseEventDeltaX, value: Int64(d.x.rounded()))
        e?.setIntegerValueField(.mouseEventDeltaY, value: Int64(d.y.rounded()))
        post(e)
    }

    /// The device's pencil, as a graphics tablet's pen: mouse events that say how it is held, and
    /// one as it comes near and leaves (apps switch to their brush with it).
    /// Steps: 0 hover, 1 down, 2 move, 3 up, 4 leave.
    func pen(_ step: UInt32, _ x: Float, _ y: Float, _ s: Stylus) {
        stylus = s
        defer { stylus = nil }
        if step == 4 || !penNear {
            penNear = step != 4
            let e = CGEvent(source: source)
            e?.type = .tabletProximity
            e?.location = cursor
            Stylus.proximity(e, entering: penNear)
            post(e)
            if !penNear { return }
        }
        switch step {
        case 1:
            moveAbs(x, y)
            button(0, true)
        case 3: button(0, false)
        default: moveAbs(x, y)
        }
    }
    private var penNear = false

    /// Raw counts from a locked pointer, as pixels; the cursor moves in points.
    func moveRel(_ dx: Float, _ dy: Float) {
        placed = false
        // Pixels per point (2 on Retina). CGDisplayPixelsWide gives points on Apple silicon, so
        // read the mode's pixel width: dividing by 1 moved the cursor twice as far.
        let px = CGDisplayCopyDisplayMode(display).map { CGFloat($0.pixelWidth) } ?? CGFloat(CGDisplayPixelsWide(display))
        let scale = px / max(bounds.width, 1)
        let rx = CGFloat(dx) / max(scale, 1), ry = CGFloat(dy) / max(scale, 1)
        // Raw deltas for games (they read these, unaccelerated).
        let ix = rx.rounded(.towardZero), iy = ry.rounded(.towardZero)
        // The cursor gets pointer acceleration, as macOS gives a real trackpad: injected moves get
        // none. Speed is smoothed over ~30 ms (trackpad events arrive unevenly; per-event speed is
        // noise), then slow moves are finer and flicks travel further.
        let now = ProcessInfo.processInfo.systemUptime
        let dt = max(min(now - lastRel, 0.1), 0.001)
        lastRel = now
        let v = hypot(rx, ry) / (dt * 1000)                 // points per ms
        let a = min(dt / 0.03, 1)
        speed += (v - speed) * a
        let gain = min(max(0.6 + 1.1 * speed, 0.6), 3.0)
        let mx = rx * gain + frac.x, my = ry * gain + frac.y
        let ax = mx.rounded(.towardZero), ay = my.rounded(.towardZero)
        frac = CGPoint(x: mx - ax, y: my - ay)
        let r = bounds
        let c = cursor
        pos = CGPoint(x: min(max(c.x + ax, r.minX), r.maxX - 1), y: min(max(c.y + ay, r.minY), r.maxY - 1))
        let e = moveEvent(pos)
        // Games read the deltas, not the position.
        e?.setIntegerValueField(.mouseEventDeltaX, value: Int64(ix))
        e?.setIntegerValueField(.mouseEventDeltaY, value: Int64(iy))
        post(e)
    }

    func button(_ b: UInt32, _ down: Bool) {
        guard down != held.contains(b) else { return }
        let type: CGEventType
        switch (b, down) {
        case (0, true): type = .leftMouseDown
        case (0, false): type = .leftMouseUp
        case (1, true): type = .rightMouseDown
        case (1, false): type = .rightMouseUp
        case (_, true): type = .otherMouseDown
        case (_, false): type = .otherMouseUp
        }
        if down {
            let now = ProcessInfo.processInfo.systemUptime
            if let l = lastDown, l.button == b, now - l.at < NSEvent.doubleClickInterval, hypot(l.pos.x - pos.x, l.pos.y - pos.y) < (placed ? 14 : 5) {   // two taps never land on one spot
                clickCount += 1
            } else {
                clickCount = 1
            }
            lastDown = (b, now, pos)
            held.insert(b)
        } else {
            held.remove(b)
        }
        let e = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: pos, mouseButton: mouseButton(b))
        e?.setIntegerValueField(.mouseEventClickState, value: clickCount)
        if b > 1 { e?.setIntegerValueField(.mouseEventButtonNumber, value: Int64(b)) }
        post(e)
    }

    /// Wheel units (120 per notch, +y = away from the user) → pixel scrolling.
    /// Trackpad scrolling as a Mac trackpad sends it: while the fingers move, scroll phase
    /// began → changed → ended; then the device's coasting as momentum phase begin → continue →
    /// end. Safari, Chromium apps and paging views (Shorts) all depend on that split. The fingers'
    /// part ends when the device says they lifted: slow fingers pause for longer than any timeout,
    /// and an app that is told of a new gesture each time picks its direction anew and sticks. The
    /// coasting, and the fingers of an app that doesn't tell, end after 60 ms without events. Deltas
    /// are exact points (fixed point), the whole-pixel fields carry the rounded running total.
    private enum ScrollState { case idle, fingers, coasting }
    private var scrollState = ScrollState.idle
    private var scrollFrac = CGPoint.zero

    func scroll(_ dx: Int32, _ dy: Int32) {   // wheel units (unused on the Mac: see scrollPoints)
        scrollPoints(Float(dx) / 3, Float(dy) / 3, momentum: false, fingers: 0)
    }

    // Pacing: deltas arrive from the network in uneven bunches, and an app applies each one as it
    // lands (jitter). They are queued and let out on a steady 120 Hz clock, half the backlog a tick.
    private var pending = CGPoint.zero
    private var pendingMomentum = false
    private var lastScrollInput: TimeInterval = 0
    private var pacer: DispatchSourceTimer?
    private enum Fingers { case untold, down, lifted }
    private var fingers = Fingers.untold

    func scrollPoints(_ dx: Float, _ dy: Float, momentum: Bool, fingers told: UInt32) {
        if fingers == .lifted { finishScroll() }   // the next gesture is here before the last was let out
        fingers = switch told { case 1: .down; case 2: .lifted; default: .untold }
        if momentum != pendingMomentum, pending != .zero {   // finish the old kind first
            emitScroll(Float(pending.x), Float(pending.y), momentum: pendingMomentum)
            pending = .zero
        }
        pendingMomentum = momentum
        pending.x += CGFloat(dx); pending.y += CGFloat(dy)
        lastScrollInput = ProcessInfo.processInfo.systemUptime
        if pacer == nil {
            let t = DispatchSource.makeTimerSource(queue: DispatchQueue.global(qos: .userInteractive))
            t.schedule(deadline: .now(), repeating: .nanoseconds(8_333_333), leeway: .microseconds(500))
            t.setEventHandler { injectLock.withLock { injector.paceTick() } }
            pacer = t
            t.resume()
        }
    }

    func paceTick() {
        if pending != .zero {
            let small = abs(pending.x) < 0.6 && abs(pending.y) < 0.6
            let take = small ? pending : CGPoint(x: pending.x * 0.5, y: pending.y * 0.5)
            pending.x -= take.x; pending.y -= take.y
            emitScroll(Float(take.x), Float(take.y), momentum: pendingMomentum)
        } else if fingers == .lifted {
            finishScroll()
            stopPacer()
        } else if ProcessInfo.processInfo.systemUptime - lastScrollInput > 0.06 {
            if fingers != .down { endScroll() }   // resting fingers keep the gesture
            stopPacer()
        }
    }

    private func stopPacer() {
        pacer?.cancel()
        pacer = nil
    }

    /// Whatever is waiting goes out, and the gesture is over.
    private func finishScroll() {
        if pending != .zero { emitScroll(Float(pending.x), Float(pending.y), momentum: pendingMomentum) }
        pending = .zero
        fingers = .untold
        endScroll()
    }

    // A pinch as a Mac trackpad reports it: a gesture event of the zoom kind. Apple documents only how
    // apps receive it (NSEvent.magnification), not these fields.
    private static let gesture = CGEventType(rawValue: 29)!
    private static let gestureKind = CGEventField(rawValue: 110)!, zoomKind: Int64 = 8
    private static let gestureAmount = CGEventField(rawValue: 113)!, gesturePhase = CGEventField(rawValue: 132)!
    private var pinching = false

    /// Phase: 0 begin, 1 move, 2 end, 3 cancel.
    func pinch(_ phase: Int32, _ magnification: Float) {
        switch phase {
        case 0, 1:
            if !pinching {
                finishScroll()
                postPinch(1, 0)
                pinching = true
            }
            if magnification != 0 { postPinch(2, magnification) }
        default:
            guard pinching else { return }
            pinching = false
            postPinch(phase == 3 ? 8 : 4, 0)
        }
    }

    private func postPinch(_ phase: Int64, _ magnification: Float) {
        guard let e = CGEvent(source: source) else { return }
        e.type = Self.gesture
        e.setIntegerValueField(Self.gestureKind, value: Self.zoomKind)
        e.setIntegerValueField(Self.gesturePhase, value: phase)
        e.setDoubleValueField(Self.gestureAmount, value: Double(magnification))
        e.location = cursor
        post(e)
    }

    private func emitScroll(_ dx: Float, _ dy: Float, momentum: Bool) {
        if momentum {
            if scrollState == .fingers { postScroll(0, 0, phase: 4, momentum: 0) }    // fingers lifted
            postScroll(dy, dx, phase: 0, momentum: scrollState == .coasting ? 2 : 1)
            scrollState = .coasting
        } else {
            if scrollState == .coasting { postScroll(0, 0, phase: 0, momentum: 3) }   // touched again
            postScroll(dy, dx, phase: scrollState == .fingers ? 2 : 1, momentum: 0)
            scrollState = .fingers
        }
    }

    func endScroll() {
        switch scrollState {
        case .fingers: postScroll(0, 0, phase: 4, momentum: 0)
        case .coasting: postScroll(0, 0, phase: 0, momentum: 3)
        case .idle: return
        }
        scrollState = .idle
        scrollFrac = .zero
    }

    private func postScroll(_ dy: Float, _ dx: Float, phase: Int64, momentum: Int64) {
        let fy = CGFloat(dy) + scrollFrac.y, fx = CGFloat(dx) + scrollFrac.x
        let iy = fy.rounded(.towardZero), ix = fx.rounded(.towardZero)
        scrollFrac = CGPoint(x: fx - ix, y: fy - iy)
        guard let e = CGEvent(scrollWheelEvent2Source: source, units: .pixel, wheelCount: 2,
                              wheel1: Int32(iy), wheel2: Int32(ix), wheel3: 0) else { return }
        e.setIntegerValueField(.scrollWheelEventIsContinuous, value: 1)
        e.setDoubleValueField(.scrollWheelEventFixedPtDeltaAxis1, value: Double(dy))
        e.setDoubleValueField(.scrollWheelEventFixedPtDeltaAxis2, value: Double(dx))
        e.setIntegerValueField(.scrollWheelEventPointDeltaAxis1, value: Int64(iy))
        e.setIntegerValueField(.scrollWheelEventPointDeltaAxis2, value: Int64(ix))
        e.setIntegerValueField(.scrollWheelEventScrollPhase, value: phase)
        e.setIntegerValueField(.scrollWheelEventMomentumPhase, value: momentum)
        // At the cursor: Chromium apps hit-test the event's own location (unset, it was the
        // screen's corner, so nothing scrolled).
        e.location = cursor
        post(e)
    }

    func key(_ usage: UInt32, _ down: Bool) {
        guard let code = keycode(usage) else { return }
        if usage == 0x39 {   // Caps Lock is a state of the system, not something a key event changes
            if down, !keys.contains(usage) { CapsLock.toggle() }
            if down { keys.insert(usage) } else { keys.remove(usage) }
            return
        }
        let again = down && keys.contains(usage)
        if down { keys.insert(usage) } else { keys.remove(usage) }
        if let m = modifierFlag(usage) {
            if again { return }
            if down { flags.insert(m) } else if !otherHolds(m, except: usage) { flags.remove(m) }
            let e = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: down)
            e?.type = .flagsChanged
            post(e)
            return
        }
        let e = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: down)
        if again { e?.setIntegerValueField(.keyboardEventAutorepeat, value: 1) }   // held down on the device
        // Real arrow keys carry these two flags; ⌃← / ⌃→ / ⌃↑ (Spaces, Mission Control) look for them.
        post(e, extra: (0x4F...0x52).contains(usage) ? [.maskSecondaryFn, .maskNumericPad] : [])
    }

    /// Type characters: each event carries its own text, so the Mac's keyboard layout doesn't
    /// matter. The key code is the US one where there is one, for apps that look at it.
    func text(_ s: String) {
        for c in s {
            let units = Array(String(c).utf16)
            let (usage, shift) = usKey(c) ?? (0, false)
            let code = keycode(usage) ?? 0
            for down in [true, false] {
                guard let e = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: down) else { continue }
                e.keyboardSetUnicodeString(stringLength: units.count, unicodeString: units)
                e.flags = shift ? .maskShift : []
                e.post(tap: .cghidEventTap)
            }
            usleep(1000)   // in order and none dropped, even for a whole dictated paragraph
        }
    }

    private func usKey(_ c: Character) -> (UInt32, Bool)? {
        guard let a = c.asciiValue else { return nil }
        switch a {
        case 0x61...0x7A: return (UInt32(a) - 0x61 + 0x04, false)
        case 0x41...0x5A: return (UInt32(a) - 0x41 + 0x04, true)
        case 0x31...0x39: return (UInt32(a) - 0x31 + 0x1E, false)
        case 0x30: return (0x27, false)
        case 0x20: return (0x2C, false)
        default: break
        }
        // Punctuation, too: left at key code 0 (the A key), an app reading the code would type "a".
        let s = Character(UnicodeScalar(a))
        let plain = "-=[]\\;'`,./", shifted = "_+{}|:\"~<>?"
        let usages: [UInt32] = [0x2D, 0x2E, 0x2F, 0x30, 0x31, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38]
        if let i = plain.firstIndex(of: s) { return (usages[plain.distance(from: plain.startIndex, to: i)], false) }
        if let i = shifted.firstIndex(of: s) { return (usages[shifted.distance(from: shifted.startIndex, to: i)], true) }
        if let i = "!@#$%^&*()".firstIndex(of: s) {   // Shift + 1…9, 0
            return (0x1E + UInt32("!@#$%^&*()".distance(from: "!@#$%^&*()".startIndex, to: i)), true)
        }
        return nil
    }

    private func otherHolds(_ m: CGEventFlags, except usage: UInt32) -> Bool {
        keys.contains { $0 != usage && modifierFlag($0) == m }
    }

    func releaseAll() {
        finishScroll()
        pinch(3, 0)
        for b in held { button(b, false) }
        for k in keys { key(k, false) }
        flags = []
    }
}

/// How a pen is held, in the terms of a tablet's events.
struct Stylus {
    var pressure: Float     // 0..1
    var tiltX: Float        // degrees from upright, right positive
    var tiltY: Float        // towards the user positive
    var rotation: Float     // degrees
    private static let device: Int64 = 0xAE

    func mark(_ e: CGEvent) {
        guard e.type != .tabletProximity else { return }
        e.setIntegerValueField(.mouseEventSubtype, value: Int64(CGEventMouseSubtype.tabletPoint.rawValue))
        e.setDoubleValueField(.mouseEventPressure, value: Double(pressure))
        e.setDoubleValueField(.tabletEventPointPressure, value: Double(pressure))
        // -1..1; up is positive here.
        e.setDoubleValueField(.tabletEventTiltX, value: Double(tiltX / 90))
        e.setDoubleValueField(.tabletEventTiltY, value: Double(-tiltY / 90))
        e.setDoubleValueField(.tabletEventRotation, value: Double(rotation))
        e.setIntegerValueField(.tabletEventPointButtons, value: pressure > 0 ? 1 : 0)
        e.setIntegerValueField(.tabletEventDeviceID, value: Self.device)
    }

    static func proximity(_ e: CGEvent?, entering: Bool) {
        e?.setIntegerValueField(.tabletProximityEventEnterProximity, value: entering ? 1 : 0)
        e?.setIntegerValueField(.tabletProximityEventPointerType, value: Int64(NSEvent.PointingDeviceType.pen.rawValue))
        e?.setIntegerValueField(.tabletProximityEventDeviceID, value: device)
        e?.setIntegerValueField(.tabletProximityEventPointerID, value: 1)
        e?.setIntegerValueField(.tabletProximityEventSystemTabletID, value: 1)
        e?.setIntegerValueField(.tabletProximityEventTabletID, value: 1)
        e?.setIntegerValueField(.tabletProximityEventVendorPointerType, value: 0x802)      // a general stylus
        e?.setIntegerValueField(.tabletProximityEventVendorUniqueID, value: device)
        // Buttons, tilt x and y, position, pressure, rotation.
        e?.setIntegerValueField(.tabletProximityEventCapabilityMask, value: 0x0001 | 0x0002 | 0x0004 | 0x0040 | 0x0080 | 0x0100 | 0x0400 | 0x2000)
    }
}

/// The Mac's Caps Lock, light included.
enum CapsLock {
    private static let connection: io_connect_t = {
        var c: io_connect_t = 0
        let s = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching(kIOHIDSystemClass))
        guard s != 0 else { return 0 }
        IOServiceOpen(s, mach_task_self_, UInt32(kIOHIDParamConnectType), &c)
        IOObjectRelease(s)
        return c
    }()

    static var isOn: Bool {
        var on = false
        guard connection != 0 else { return false }
        IOHIDGetModifierLockState(connection, Int32(kIOHIDCapsLockState), &on)
        return on
    }

    static func toggle() {
        guard connection != 0 else { return }
        IOHIDSetModifierLockState(connection, Int32(kIOHIDCapsLockState), !isOn)
    }
}

func modifierFlag(_ u: UInt32) -> CGEventFlags? {
    switch u {
    case 0xE0, 0xE4: .maskControl
    case 0xE1, 0xE5: .maskShift
    case 0xE2, 0xE6: .maskAlternate
    case 0xE3, 0xE7: .maskCommand
    default: nil
    }
}

/// USB HID usage (keyboard page) → macOS virtual key code.
func keycode(_ u: UInt32) -> CGKeyCode? {
    let letters: [CGKeyCode] = [0x00, 0x0B, 0x08, 0x02, 0x0E, 0x03, 0x05, 0x04, 0x22, 0x26, 0x28, 0x25, 0x2E,
                                0x2D, 0x1F, 0x23, 0x0C, 0x0F, 0x01, 0x11, 0x20, 0x09, 0x0D, 0x07, 0x10, 0x06]
    let digits: [CGKeyCode] = [0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1A, 0x1C, 0x19, 0x1D]
    switch u {
    case 0x04...0x1D: return letters[Int(u - 0x04)]
    case 0x1E...0x27: return digits[Int(u - 0x1E)]
    case 0x28: return 0x24   // Return
    case 0x29: return 0x35   // Escape
    case 0x2A: return 0x33   // Backspace (Delete)
    case 0x2B: return 0x30   // Tab
    case 0x2C: return 0x31   // Space
    case 0x2D: return 0x1B   // -
    case 0x2E: return 0x18   // =
    case 0x2F: return 0x21   // [
    case 0x30: return 0x1E   // ]
    case 0x31, 0x32: return 0x2A   // \
    case 0x33: return 0x29   // ;
    case 0x34: return 0x27   // '
    case 0x35: return 0x32   // `
    case 0x36: return 0x2B   // ,
    case 0x37: return 0x2F   // .
    case 0x38: return 0x2C   // /
    case 0x39: return 0x39   // Caps Lock
    case 0x3A...0x45:
        let f: [CGKeyCode] = [0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F]
        return f[Int(u - 0x3A)]
    case 0x46: return 0x69   // Print Screen → F13
    case 0x47: return 0x6B   // Scroll Lock → F14
    case 0x48: return 0x71   // Pause → F15
    case 0x49: return 0x72   // Insert → Help
    case 0x4A: return 0x73   // Home
    case 0x4B: return 0x74   // Page Up
    case 0x4C: return 0x75   // Forward Delete
    case 0x4D: return 0x77   // End
    case 0x4E: return 0x79   // Page Down
    case 0x4F: return 0x7C   // Right
    case 0x50: return 0x7B   // Left
    case 0x51: return 0x7D   // Down
    case 0x52: return 0x7E   // Up
    case 0x53: return 0x47   // Num Lock → Clear
    case 0x54: return 0x4B   // keypad /
    case 0x55: return 0x43   // keypad *
    case 0x56: return 0x4E   // keypad -
    case 0x57: return 0x45   // keypad +
    case 0x58: return 0x4C   // keypad Enter
    case 0x59...0x61:
        let k: [CGKeyCode] = [0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5B, 0x5C]
        return k[Int(u - 0x59)]
    case 0x62: return 0x52   // keypad 0
    case 0x63: return 0x41   // keypad .
    case 0x64: return 0x0A   // ISO §
    case 0x65: return 0x6E   // Menu
    case 0x67: return 0x51   // keypad =
    case 0x68...0x6A:
        let f: [CGKeyCode] = [0x69, 0x6B, 0x71]   // F13–F15
        return f[Int(u - 0x68)]
    case 0xE0: return 0x3B   // left Control
    case 0xE1: return 0x38   // left Shift
    case 0xE2: return 0x3A   // left Option
    case 0xE3: return 0x37   // left Command
    case 0xE4: return 0x3E   // right Control
    case 0xE5: return 0x3C   // right Shift
    case 0xE6: return 0x3D   // right Option
    case 0xE7: return 0x36   // right Command
    default: return nil
    }
}

let injector = Injector()
let injectLock = NSLock()

@_cdecl("aether_mac_input_display")
public func aether_mac_input_display(_ id: UInt32) { injectLock.withLock { injector.display = id } }

@_cdecl("aether_mac_move_abs")
public func aether_mac_move_abs(_ x: Float, _ y: Float) { injectLock.withLock { injector.moveAbs(x, y) } }

@_cdecl("aether_mac_move_rel")
public func aether_mac_move_rel(_ dx: Float, _ dy: Float) { injectLock.withLock { injector.moveRel(dx, dy) } }

@_cdecl("aether_mac_pen")
public func aether_mac_pen(_ step: UInt32, _ x: Float, _ y: Float, _ pressure: Float, _ tiltX: Float, _ tiltY: Float, _ rotation: Float) {
    injectLock.withLock { injector.pen(step, x, y, Stylus(pressure: pressure, tiltX: tiltX, tiltY: tiltY, rotation: rotation)) }
}

@_cdecl("aether_mac_button")
public func aether_mac_button(_ b: UInt32, _ down: Bool) { injectLock.withLock { injector.button(b, down) } }

@_cdecl("aether_mac_scroll")
public func aether_mac_scroll(_ dx: Int32, _ dy: Int32) { injectLock.withLock { injector.scroll(dx, dy) } }

@_cdecl("aether_mac_scroll_points")
public func aether_mac_scroll_points(_ dx: Float, _ dy: Float, _ momentum: Bool, _ fingers: UInt32) {
    injectLock.withLock { injector.scrollPoints(dx, dy, momentum: momentum, fingers: fingers) }
}

@_cdecl("aether_mac_pinch")
public func aether_mac_pinch(_ phase: Int32, _ magnification: Float) { injectLock.withLock { injector.pinch(phase, magnification) } }

@_cdecl("aether_mac_key")
public func aether_mac_key(_ usage: UInt32, _ down: Bool) { injectLock.withLock { injector.key(usage, down) } }

/// Another account (or the login window it switched through) has the Mac's screen. macOS then shows
/// nothing of this one and gives it no new displays, and events posted here can reach the other.
@_cdecl("aether_mac_elsewhere")
public func aether_mac_elsewhere() -> Bool {
    guard let s = CGSessionCopyCurrentDictionary() as? [String: Any] else { return false }
    return s[kCGSessionOnConsoleKey as String] as? Int == 0
}

/// This user's screen is locked, and it is the one on the display.
@_cdecl("aether_mac_locked")
public func aether_mac_locked() -> Bool {
    guard let s = CGSessionCopyCurrentDictionary() as? [String: Any] else { return false }
    return s["CGSSessionScreenIsLocked"] as? Int == 1 && s[kCGSessionOnConsoleKey as String] as? Int == 1
}

/// Type the password at the lock screen and press Return. False, with no more typed, once it is not
/// (or no longer) locked: somebody may have unlocked it at the Mac.
@_cdecl("aether_mac_sign_in")
public func aether_mac_sign_in(_ s: UnsafePointer<CChar>) -> Bool {
    let password = String(cString: s)
    func tap(_ usage: UInt32) { injectLock.withLock { injector.key(usage, true); injector.key(usage, false) } }
    guard aether_mac_locked() else { return false }
    var awake = IOPMAssertionID(0)
    IOPMAssertionDeclareUserActivity("Signing in from Zephyr" as CFString, kIOPMUserActiveRemote, &awake)
    // Any key brings up the password field; delete does nothing to an empty one.
    let delete: UInt32 = 0x2A, enter: UInt32 = 0x28
    tap(delete)
    usleep(900_000)
    for _ in 0..<64 {   // what somebody began to type
        guard aether_mac_locked() else { return false }
        tap(delete)
        usleep(2_000)
    }
    usleep(100_000)
    for c in password {
        guard aether_mac_locked() else { return false }
        injectLock.withLock { injector.text(String(c)) }
    }
    usleep(100_000)
    guard aether_mac_locked() else { return false }
    tap(enter)
    return true
}

@_cdecl("aether_mac_text")
public func aether_mac_text(_ s: UnsafePointer<CChar>) {
    let text = String(cString: s)
    injectLock.withLock { injector.text(text) }
}

@_cdecl("aether_mac_release_all")
public func aether_mac_release_all() { injectLock.withLock { injector.releaseAll() } }

@_cdecl("aether_mac_input_allowed")
public func aether_mac_input_allowed() -> Bool { AXIsProcessTrusted() }
