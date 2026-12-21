// Does the element with keyboard focus take typed text? Asked just after a tap, so an iPhone or
// iPad can bring up its keyboard. Accessibility API; safe on any thread, bounded in time.
import AppKit
import ApplicationServices

/// What the decision needs to know about the focused element. nil = the app didn't say.
struct TextFocusFacts {
    var role: String?
    var enabled: Bool?
    var valueSettable: Bool?
    var selectionSettable: Bool?
    /// AXEditableAncestor: browsers set it inside editable content.
    var hasEditableAncestor = false
    var inTerminal = false
}

private let textRoles: Set<String> = ["AXTextField", "AXTextArea", "AXSearchField", "AXComboBox"]
/// Roles contenteditable content is given; AXWebArea when the whole document is editable (Mail).
private let containerRoles: Set<String> = ["AXGroup", "AXWebArea", "AXHeading", "AXList"]
/// Focus on one of these (or on nothing) may mean the app hasn't built its accessibility tree.
private let vagueRoles: Set<String> = ["AXApplication", "AXWindow", "AXWebArea", "AXGroup", "AXScrollArea", "AXUnknown"]
/// Their AXTextArea takes typing though its value can't be set.
private let terminalApps: Set<String> = ["com.apple.Terminal", "com.googlecode.iterm2", "com.mitchellh.ghostty"]

func acceptsText(_ f: TextFocusFacts) -> Bool {
    guard let role = f.role else { return false }
    if f.inTerminal && role == "AXTextArea" { return true }
    if f.enabled == false { return false }
    if textRoles.contains(role) {
        // Selectable read-only text has a settable selection (and Safari gives read-only fields an
        // editable ancestor), so those count only when the app doesn't say if the value is settable.
        return f.valueSettable ?? (f.selectionSettable == true || f.hasEditableAncestor)
    }
    // Only containers: sliders, checkboxes and the like have settable values too.
    return containerRoles.contains(role) && (f.valueSettable == true || f.hasEditableAncestor)
}

/// One lookup. Each call into the other app may take `callTimeout`; none starts after `deadline`,
/// so a hung app costs at most about 0.75 s in all.
private struct TextFocusQuery {
    static let callTimeout: Float = 0.25
    let deadline = DispatchTime.now().uptimeNanoseconds + 500_000_000
    var inTime: Bool { DispatchTime.now().uptimeNanoseconds < deadline }

    func focused(of root: AXUIElement) -> AXUIElement? {
        guard inTime else { return nil }
        AXUIElementSetMessagingTimeout(root, Self.callTimeout)
        var v: CFTypeRef?
        guard AXUIElementCopyAttributeValue(root, kAXFocusedUIElementAttribute as CFString, &v) == .success,
              let e = axElement(v) else { return nil }
        AXUIElementSetMessagingTimeout(e, Self.callTimeout)
        return e
    }

    func settable(_ e: AXUIElement, _ attribute: String) -> Bool? {
        guard inTime else { return nil }
        var yes: DarwinBoolean = false
        return AXUIElementIsAttributeSettable(e, attribute as CFString, &yes) == .success ? yes.boolValue : nil
    }

    func facts(_ e: AXUIElement, pid: pid_t) -> TextFocusFacts {
        var f = TextFocusFacts()
        guard inTime else { return f }
        // One round trip; an attribute the element lacks comes back as an AXValue holding the error.
        let names = [kAXRoleAttribute, kAXEnabledAttribute, "AXEditableAncestor"]
        var raw: CFArray?
        guard AXUIElementCopyMultipleAttributeValues(e, names as CFArray, AXCopyMultipleAttributeOptions(), &raw) == .success,
              let v = raw as? [AnyObject], v.count == names.count else { return f }
        f.role = v[0] as? String
        f.enabled = (v[1] as? NSNumber)?.boolValue
        f.hasEditableAncestor = axElement(v[2]) != nil
        guard let role = f.role, textRoles.contains(role) || containerRoles.contains(role) else { return f }
        if role == "AXTextArea", let app = NSRunningApplication(processIdentifier: pid)?.bundleIdentifier {
            f.inTerminal = terminalApps.contains(app)
        }
        f.valueSettable = settable(e, kAXValueAttribute)
        if f.valueSettable == nil { f.selectionSettable = settable(e, kAXSelectedTextRangeAttribute) }
        return f
    }
}

/// `v` as an element, if it is one: a Swift cast to a CF type isn't checked.
private func axElement(_ v: CFTypeRef?) -> AXUIElement? {
    guard let v, CFGetTypeID(v) == AXUIElementGetTypeID() else { return nil }
    return unsafeBitCast(v, to: AXUIElement.self)
}

private let wokenLock = NSLock()
private var woken = Set<pid_t>()

/// Electron and Chromium apps build their accessibility tree when asked. Once per process; others
/// ignore it. The tree comes a little later, for the next lookup.
private func wakeAccessibility(_ pid: pid_t) {
    wokenLock.lock()
    let first = woken.insert(pid).inserted
    wokenLock.unlock()
    guard first else { return }
    let app = AXUIElementCreateApplication(pid)
    AXUIElementSetMessagingTimeout(app, TextFocusQuery.callTimeout)
    AXUIElementSetAttributeValue(app, "AXManualAccessibility" as CFString, kCFBooleanTrue)
}

@_cdecl("aether_mac_text_editable")
public func aether_mac_text_editable() -> Bool {
    guard AXIsProcessTrusted() else { return false }
    return autoreleasepool {
        let front = NSWorkspace.shared.frontmostApplication?.processIdentifier
        // Accessibility calls to our own process run AppKit code on this thread, which isn't safe.
        if front == getpid() { return false }
        let q = TextFocusQuery()
        // The system-wide query fails for some apps.
        let focus = q.focused(of: AXUIElementCreateSystemWide())
            ?? front.flatMap { q.focused(of: AXUIElementCreateApplication($0)) }
        var pid = front ?? 0
        var facts = TextFocusFacts()
        if let focus {
            guard AXUIElementGetPid(focus, &pid) == .success, pid != getpid() else { return false }
            facts = q.facts(focus, pid: pid)
        }
        if acceptsText(facts) { return true }
        if pid > 0, q.inTime, facts.role.map(vagueRoles.contains) ?? true { wakeAccessibility(pid) }
        return false
    }
}
