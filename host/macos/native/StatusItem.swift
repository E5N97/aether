// The menu-bar icon (the Windows host's tray icon): status, addresses, live figures, Disconnect, Quit.
import AppKit
import ServiceManagement

public typealias ActionCallback = @convention(c) (Int32) -> Void
public typealias RemoveCallback = @convention(c) (UnsafePointer<CChar>) -> Void

/// Run on the main thread even while a box or the menu is open. (The main dispatch queue waits for
/// those: a box asked to close itself stayed until someone clicked it.)
func onMain(_ f: @escaping @MainActor () -> Void) {
    CFRunLoopPerformBlock(CFRunLoopGetMain(), CFRunLoopMode.commonModes.rawValue) { MainActor.assumeIsolated { f() } }
    CFRunLoopWakeUp(CFRunLoopGetMain())
}

/// The two things only the person at the Mac can allow.
enum Permission: CaseIterable {
    case screen, control
    var isGranted: Bool { self == .screen ? CGPreflightScreenCaptureAccess() : AXIsProcessTrusted() }
    var title: String { self == .screen ? "Allow Screen Recording…" : "Allow Keyboard and Mouse Control…" }
    var pane: String { self == .screen ? "Privacy_ScreenCapture" : "Privacy_Accessibility" }
    /// macOS's own question. It shows it once; after that the menu items lead to System Settings.
    func ask() {
        if self == .screen {
            CGRequestScreenCaptureAccess()
        } else {
            _ = AXIsProcessTrustedWithOptions([kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary)
        }
    }
}

/// Run AppKit on the main thread (the session engine runs on another one). Never returns.
@_cdecl("aether_mac_app_run")
public func aether_mac_app_run() {
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    app.run()
}

@MainActor final class StatusMenu: NSObject, NSMenuDelegate {
    static var shared: StatusMenu?
    let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
    let menu = NSMenu()
    let status = NSMenuItem(title: "Waiting for a device", action: nil, keyEquivalent: "")
    let live = NSMenuItem(title: "", action: nil, keyEquivalent: "")
    let disconnect = NSMenuItem(title: "Disconnect", action: #selector(onDisconnect), keyEquivalent: "")
    let sharp = NSMenuItem(title: "Sharp (full Retina)", action: #selector(onSharp), keyEquivalent: "")
    let balanced = NSMenuItem(title: "Balanced (75%, lower latency)", action: #selector(onBalanced), keyEquivalent: "")
    let devices = NSMenuItem(title: "Paired Devices", action: nil, keyEquivalent: "")
    let mute = NSMenuItem(title: "Silence Speakers While Connected", action: #selector(onMute), keyEquivalent: "")
    let files = NSMenuItem(title: "File Transfer with Paired Devices", action: #selector(onFiles), keyEquivalent: "")
    let onAction: ActionCallback
    let onRemove: RemoveCallback
    private var addressItems: [NSMenuItem] = []
    private var permissionItems: [(Permission, NSMenuItem)] = []

    init(addresses: [String], scale: UInt32, onAction: @escaping ActionCallback, onRemove: @escaping RemoveCallback) {
        self.onAction = onAction
        self.onRemove = onRemove
        super.init()
        menu.delegate = self
        menu.autoenablesItems = false
        let title = NSMenuItem(title: "Aether Host", action: nil, keyEquivalent: "")
        title.isEnabled = false
        menu.addItem(title)
        status.isEnabled = false
        menu.addItem(status)
        live.isEnabled = false
        live.isHidden = true
        menu.addItem(live)
        for p in Permission.allCases {
            let i = NSMenuItem(title: p.title, action: #selector(onPermission(_:)), keyEquivalent: "")
            i.target = self
            i.image = NSImage(systemSymbolName: "exclamationmark.triangle.fill", accessibilityDescription: "Needed")
            i.isHidden = p.isGranted
            menu.addItem(i)
            permissionItems.append((p, i))
        }
        menu.addItem(.separator())
        setAddresses(addresses)
        menu.addItem(.separator())
        devices.submenu = NSMenu()
        devices.submenu?.autoenablesItems = false
        menu.addItem(devices)
        // Picture: how many of the display's pixels are sent (the Mac's layout is the same either way).
        let picture = NSMenuItem(title: "Picture", action: nil, keyEquivalent: "")
        let sub = NSMenu()
        sub.autoenablesItems = false
        for i in [sharp, balanced] { i.target = self; sub.addItem(i) }
        picture.submenu = sub
        menu.addItem(picture)
        setScale(scale)
        mute.target = self
        menu.addItem(mute)
        files.target = self
        menu.addItem(files)
        let login = NSMenuItem(title: "Start at Login", action: #selector(onLogin(_:)), keyEquivalent: "")
        login.target = self
        login.state = SMAppService.mainApp.status == .enabled ? .on : .off
        menu.addItem(login)
        menu.addItem(.separator())
        disconnect.target = self
        disconnect.isEnabled = false
        menu.addItem(disconnect)
        let quit = NSMenuItem(title: "Quit Aether Host", action: #selector(onQuit), keyEquivalent: "q")
        quit.target = self
        menu.addItem(quit)
        item.menu = menu
        setStreaming(false)
    }

    func setStreaming(_ on: Bool) {
        // The Aether tile, with the green dot while a device is connected (as on Windows).
        let image = NSImage(named: on ? "aether-live-menu" : "aether-menu")
            ?? NSImage(systemSymbolName: on ? "play.display" : "display", accessibilityDescription: "Aether")
        image?.size = NSSize(width: 18, height: 18)
        item.button?.image = image
        disconnect.isEnabled = on
        live.isHidden = !on
    }

    func menuWillOpen(_ menu: NSMenu) {
        for (p, i) in permissionItems { i.isHidden = p.isGranted }
        onAction(5)   // answered at once with the paired devices
    }

    @objc func onPermission(_ item: NSMenuItem) {
        guard let p = permissionItems.first(where: { $0.1 === item })?.0 else { return }
        p.ask()
        if let u = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(p.pane)") { NSWorkspace.shared.open(u) }
    }

    /// Above the first separator after them, wherever the menu has grown.
    func setAddresses(_ list: [String]) {
        guard list != addressItems.map(\.title) else { return }
        let at = addressItems.first.map { menu.index(of: $0) } ?? menu.numberOfItems
        for i in addressItems { menu.removeItem(i) }
        addressItems = list.map { NSMenuItem(title: $0, action: nil, keyEquivalent: "") }
        for (n, i) in addressItems.enumerated() {
            i.isEnabled = false
            menu.insertItem(i, at: at + n)
        }
    }

    /// Name and key of each paired device; picking one asks whether to remove it.
    func setDevices(_ list: [(name: String, key: String)]) {
        guard let sub = devices.submenu else { return }
        sub.removeAllItems()
        for d in list {
            let i = NSMenuItem(title: d.name, action: #selector(onDevice(_:)), keyEquivalent: "")
            i.target = self
            i.representedObject = d.key
            sub.addItem(i)
        }
        if list.isEmpty {
            let i = NSMenuItem(title: "None yet", action: nil, keyEquivalent: "")
            i.isEnabled = false
            sub.addItem(i)
        }
    }

    @objc func onDevice(_ item: NSMenuItem) {
        guard let key = item.representedObject as? String else { return }
        let a = NSAlert()
        a.messageText = "Remove \(item.title)?"
        a.informativeText = "It is disconnected now, and has to be approved here again before it can connect."
        a.icon = NSImage(named: "AppIcon")
        a.addButton(withTitle: "Remove")
        a.addButton(withTitle: "Cancel")
        NSApp.activate(ignoringOtherApps: true)
        if a.runModal() == .alertFirstButtonReturn { key.withCString { onRemove($0) } }
    }

    func setScale(_ s: UInt32) {
        sharp.state = s >= 100 ? .on : .off
        balanced.state = s < 100 ? .on : .off
    }

    /// Login item through macOS's own service (System Settings ▸ General ▸ Login Items).
    @objc func onLogin(_ item: NSMenuItem) {
        let s = SMAppService.mainApp
        do {
            if s.status == .enabled { try s.unregister() } else { try s.register() }
        } catch {
            let a = NSAlert()
            a.messageText = "Aether Host"
            a.informativeText = "Could not change Start at Login: \(error.localizedDescription)"
            a.runModal()
        }
        if s.status == .requiresApproval { SMAppService.openSystemSettingsLoginItems() }
        item.state = s.status == .enabled ? .on : .off
    }

    @objc func onDisconnect() { onAction(1) }
    @objc func onSharp() { setScale(100); onAction(3) }
    @objc func onBalanced() { setScale(75); onAction(4) }
    @objc func onMute() { onAction(6) }
    @objc func onFiles() { onAction(7) }
    @objc func onQuit() { onAction(2) }
}

private func str(_ p: UnsafePointer<CChar>?) -> String { p.map { String(cString: $0) } ?? "" }

@_cdecl("aether_mac_tray_create")
public func aether_mac_tray_create(_ addresses: UnsafePointer<CChar>?, _ scale: UInt32, _ onAction: ActionCallback,
                                   _ onRemove: RemoveCallback) {
    let list = str(addresses).split(separator: "\n").map(String.init)
    onMain {
        StatusMenu.shared = StatusMenu(addresses: list, scale: scale, onAction: onAction, onRemove: onRemove)
        // A new install, or macOS forgot: ask now, not when a device meets a black screen.
        for p in Permission.allCases where !p.isGranted { p.ask() }
    }
}

@_cdecl("aether_mac_tray_mute")
public func aether_mac_tray_mute(_ on: Bool) {
    onMain { StatusMenu.shared?.mute.state = on ? .on : .off }
}

@_cdecl("aether_mac_tray_files")
public func aether_mac_tray_files(_ on: Bool) {
    onMain { StatusMenu.shared?.files.state = on ? .on : .off }
}

@_cdecl("aether_mac_tray_addresses")
public func aether_mac_tray_addresses(_ text: UnsafePointer<CChar>?) {
    let list = str(text).split(separator: "\n").map(String.init)
    onMain { StatusMenu.shared?.setAddresses(list) }
}

/// Lines of "key<tab>name". On the main thread (from `menuWillOpen`) it takes effect at once.
@_cdecl("aether_mac_tray_devices")
public func aether_mac_tray_devices(_ text: UnsafePointer<CChar>?) {
    let list = str(text).split(separator: "\n").compactMap { line -> (name: String, key: String)? in
        let p = line.split(separator: "\t", maxSplits: 1).map(String.init)
        return p.count == 2 ? (name: p[1], key: p[0]) : nil
    }
    if Thread.isMainThread { MainActor.assumeIsolated { StatusMenu.shared?.setDevices(list) } } else { onMain { StatusMenu.shared?.setDevices(list) } }
}

@_cdecl("aether_mac_tray_status")
public func aether_mac_tray_status(_ text: UnsafePointer<CChar>?, _ streaming: Bool) {
    let t = str(text)
    onMain {
        guard let m = StatusMenu.shared else { return }
        m.status.title = t
        m.item.button?.toolTip = "Aether Host: \(t)"
        m.setStreaming(streaming)
    }
}

@_cdecl("aether_mac_tray_live")
public func aether_mac_tray_live(_ text: UnsafePointer<CChar>?) {
    let t = str(text)
    onMain { StatusMenu.shared?.live.title = t }
}

/// A message box, from any thread (waits for OK).
@_cdecl("aether_mac_alert")
public func aether_mac_alert(_ title: UnsafePointer<CChar>?, _ text: UnsafePointer<CChar>?) {
    let t = str(title), m = str(text)
    let show = {
        MainActor.assumeIsolated {
            NSApplication.shared.setActivationPolicy(.accessory)
            NSApp.activate(ignoringOtherApps: true)
            let a = NSAlert()
            a.messageText = t
            a.informativeText = m
            a.icon = NSImage(named: "AppIcon")
            a.runModal()
        }
    }
    if Thread.isMainThread { show() } else { DispatchQueue.main.sync(execute: show) }
}

// MARK: pairing

public typealias AnswerCallback = @convention(c) (UInt64, Bool) -> Void

/// Approve / Deny boxes on screen, by id (the device gave up or timed out: closed from Rust).
@MainActor var pairPrompts: [UInt64: NSAlert] = [:]

/// Ask at the Mac whether a new device may connect. `answer(id, true)` only for Approve; any other
/// way the box goes (Deny, closed by `aether_mac_pair_close`) answers false. Exactly once.
@_cdecl("aether_mac_pair_prompt")
public func aether_mac_pair_prompt(_ id: UInt64, _ title: UnsafePointer<CChar>?, _ text: UnsafePointer<CChar>?,
                                   _ answer: AnswerCallback) {
    let t = str(title), m = str(text)
    onMain {
        let a = NSAlert()
        a.messageText = t
        a.informativeText = m
        a.icon = NSImage(named: "AppIcon")
        a.addButton(withTitle: "Approve")
        a.addButton(withTitle: "Deny")
        a.window.level = .modalPanel
        pairPrompts[id] = a
        NSApp.activate(ignoringOtherApps: true)
        let r = a.runModal()
        let open = pairPrompts.removeValue(forKey: id) != nil
        answer(id, open && r == .alertFirstButtonReturn)
    }
}

@_cdecl("aether_mac_pair_close")
public func aether_mac_pair_close(_ id: UInt64) {
    onMain {
        guard let a = pairPrompts.removeValue(forKey: id) else { return }
        if NSApp.modalWindow === a.window {
            NSApp.stopModal(withCode: .abort)
            // The box looks up only after an event.
            if let e = NSEvent.otherEvent(with: .applicationDefined, location: .zero, modifierFlags: [], timestamp: 0,
                                          windowNumber: 0, context: nil, subtype: 0, data1: 0, data2: 0) { NSApp.postEvent(e, atStart: true) }
        }
        a.window.orderOut(nil)
    }
}
