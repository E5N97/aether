// The menu-bar icon (the Windows host's tray icon): status, addresses, live figures, Disconnect, Quit.
import AppKit
import ServiceManagement

public typealias ActionCallback = @convention(c) (Int32) -> Void

/// Run AppKit on the main thread (the session engine runs on another one). Never returns.
@_cdecl("aether_mac_app_run")
public func aether_mac_app_run() {
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    app.run()
}

@MainActor final class StatusMenu: NSObject {
    static var shared: StatusMenu?
    let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
    let menu = NSMenu()
    let status = NSMenuItem(title: "Waiting for a device", action: nil, keyEquivalent: "")
    let live = NSMenuItem(title: "", action: nil, keyEquivalent: "")
    let disconnect = NSMenuItem(title: "Disconnect", action: #selector(onDisconnect), keyEquivalent: "")
    let sharp = NSMenuItem(title: "Sharp (full Retina)", action: #selector(onSharp), keyEquivalent: "")
    let balanced = NSMenuItem(title: "Balanced (75%, lower latency)", action: #selector(onBalanced), keyEquivalent: "")
    let onAction: ActionCallback

    init(addresses: [String], scale: UInt32, onAction: @escaping ActionCallback) {
        self.onAction = onAction
        super.init()
        menu.autoenablesItems = false
        let title = NSMenuItem(title: "Aether Host", action: nil, keyEquivalent: "")
        title.isEnabled = false
        menu.addItem(title)
        status.isEnabled = false
        menu.addItem(status)
        live.isEnabled = false
        live.isHidden = true
        menu.addItem(live)
        menu.addItem(.separator())
        for a in addresses {
            let i = NSMenuItem(title: a, action: nil, keyEquivalent: "")
            i.isEnabled = false
            menu.addItem(i)
        }
        if !addresses.isEmpty { menu.addItem(.separator()) }
        // Picture: how many of the display's pixels are sent (the Mac's layout is the same either way).
        let picture = NSMenuItem(title: "Picture", action: nil, keyEquivalent: "")
        let sub = NSMenu()
        sub.autoenablesItems = false
        for i in [sharp, balanced] { i.target = self; sub.addItem(i) }
        picture.submenu = sub
        menu.addItem(picture)
        setScale(scale)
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
    @objc func onQuit() { onAction(2) }
}

private func str(_ p: UnsafePointer<CChar>?) -> String { p.map { String(cString: $0) } ?? "" }

@_cdecl("aether_mac_tray_create")
public func aether_mac_tray_create(_ addresses: UnsafePointer<CChar>?, _ scale: UInt32, _ onAction: ActionCallback) {
    let list = str(addresses).split(separator: "\n").map(String.init)
    DispatchQueue.main.async {
        MainActor.assumeIsolated { StatusMenu.shared = StatusMenu(addresses: list, scale: scale, onAction: onAction) }
    }
}

@_cdecl("aether_mac_tray_status")
public func aether_mac_tray_status(_ text: UnsafePointer<CChar>?, _ streaming: Bool) {
    let t = str(text)
    DispatchQueue.main.async {
        MainActor.assumeIsolated {
            guard let m = StatusMenu.shared else { return }
            m.status.title = t
            m.item.button?.toolTip = "Aether Host: \(t)"
            m.setStreaming(streaming)
        }
    }
}

@_cdecl("aether_mac_tray_live")
public func aether_mac_tray_live(_ text: UnsafePointer<CChar>?) {
    let t = str(text)
    DispatchQueue.main.async {
        MainActor.assumeIsolated { StatusMenu.shared?.live.title = t }
    }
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
    DispatchQueue.main.async {
        MainActor.assumeIsolated {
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
}

@_cdecl("aether_mac_pair_close")
public func aether_mac_pair_close(_ id: UInt64) {
    DispatchQueue.main.async {
        MainActor.assumeIsolated {
            guard let a = pairPrompts.removeValue(forKey: id) else { return }
            NSApp.abortModal()
            a.window.orderOut(nil)
        }
    }
}
