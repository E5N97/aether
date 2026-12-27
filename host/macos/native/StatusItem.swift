// The menu-bar icon and its menu, the same as the tray icon's on Windows (host/windows/src/tray.rs) in
// macOS's own parts: what is connected, addresses, settings, logs.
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
enum Permission: Int, CaseIterable {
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

/// What the menu shows, besides the addresses. Rust sends it as the menu opens.
struct TraySettings {
    var scale: UInt32 = 100
    var bitrate: UInt32 = 0   // Mbit/s, 0 = automatic
    var deviceSize = true
    var mute = false
    var files = true
}

/// What `onAction` is told (host/macos/src/lib.rs, `on_action`).
enum TrayAction {
    static let disconnect: Int32 = 1, quit: Int32 = 2, sharp: Int32 = 3, balanced: Int32 = 4, opening: Int32 = 5
    static let mute: Int32 = 6, files: Int32 = 7, deviceSize: Int32 = 8, sessionLogs: Int32 = 9, hostLog: Int32 = 10
    static let bitrate: Int32 = 1000   // + Mbit/s, + 0 = automatic
}

/// The top of the menu: Aether's tile (with a green dot while a device is connected) and two lines.
@MainActor final class MenuHeader: NSView {
    private let picture = NSImageView()
    private let title = NSTextField(labelWithString: "")
    private let detail = NSTextField(labelWithString: "")
    private var live: Bool?

    init() {
        super.init(frame: NSRect(x: 0, y: 0, width: 300, height: 52))
        autoresizingMask = .width
        title.font = .systemFont(ofSize: 13, weight: .semibold)
        detail.font = .monospacedDigitSystemFont(ofSize: 11, weight: .regular)
        detail.textColor = .secondaryLabelColor
        for t in [title, detail] {
            t.lineBreakMode = .byTruncatingTail
            t.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        }
        let lines = NSStackView(views: [title, detail])
        lines.orientation = .vertical
        lines.alignment = .leading
        lines.spacing = 1
        let row = NSStackView(views: [picture, lines])
        row.spacing = 10
        row.translatesAutoresizingMaskIntoConstraints = false
        addSubview(row)
        NSLayoutConstraint.activate([
            picture.widthAnchor.constraint(equalToConstant: 36), picture.heightAnchor.constraint(equalToConstant: 36),
            row.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 14),
            row.trailingAnchor.constraint(lessThanOrEqualTo: trailingAnchor, constant: -14),
            row.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])
    }
    required init?(coder: NSCoder) { nil }

    func show(_ first: String, _ second: String, live on: Bool) {
        if title.stringValue != first { title.stringValue = first }
        if detail.stringValue != second { detail.stringValue = second }
        guard on != live else { return }
        live = on
        let tile = NSImage(named: "AppIcon") ?? NSApp.applicationIconImage ?? NSImage()
        picture.image = NSImage(size: NSSize(width: 36, height: 36), flipped: false) { r in
            tile.draw(in: r)
            guard on, let c = NSGraphicsContext.current else { return true }
            let dot = NSRect(x: r.maxX - 12, y: 1, width: 11, height: 11)
            c.compositingOperation = .clear   // a gap around the dot, whatever is behind the menu
            NSBezierPath(ovalIn: dot.insetBy(dx: -2, dy: -2)).fill()
            c.compositingOperation = .sourceOver
            NSColor.systemGreen.setFill()
            NSBezierPath(ovalIn: dot).fill()
            return true
        }
    }
}

/// Built anew each time it opens; the header follows a session while it is open.
@MainActor final class StatusMenu: NSObject, NSMenuDelegate {
    static var shared: StatusMenu?
    static let bitrates: [UInt32] = [40, 60, 80, 120, 150]   // config::BITRATES
    let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
    let menu = NSMenu()
    let header = MenuHeader()
    let onAction: ActionCallback
    let onRemove: RemoveCallback
    var addresses: [String]
    var settings = TraySettings()
    var devices: [(name: String, key: String, used: Date, never: Bool)] = []
    /// The connected device and its picture ("" = none); then the live figures and the bitrate's note.
    var client = "", detail = "", live = "", rate = ""
    private var disconnect: NSMenuItem?

    init(addresses: [String], onAction: @escaping ActionCallback, onRemove: @escaping RemoveCallback) {
        self.addresses = addresses
        self.onAction = onAction
        self.onRemove = onRemove
        super.init()
        menu.delegate = self
        menu.autoenablesItems = false
        item.menu = menu
        setStatus(client: "", detail: "")
        build()
    }

    // MARK: building

    private func entry(_ title: String, _ icon: String?, _ action: Selector?, note: String? = nil, badge: String? = nil,
                       on: Bool? = nil, value: Any? = nil) -> NSMenuItem {
        let i = NSMenuItem(title: title, action: action, keyEquivalent: "")
        i.target = self
        i.representedObject = value
        i.isEnabled = action != nil
        if let icon { show(NSImage(systemSymbolName: icon, accessibilityDescription: nil), on: i) }
        if let note, #available(macOS 14.4, *) { i.subtitle = note }
        if let badge { i.badge = NSMenuItemBadge(string: badge) }
        if let on { i.state = on ? .on : .off }
        return i
    }

    /// macOS 27 hides the pictures in menus unless told otherwise.
    private func show(_ image: NSImage?, on i: NSMenuItem) {
        i.image = image
        #if compiler(>=6.4)
        if #available(macOS 27.0, *) { i.preferredImageVisibility = .visible }
        #endif
    }

    /// `note`, not a badge, for what is chosen: a badge runs into the arrow.
    private func sub(_ title: String, _ icon: String, note: String? = nil, _ items: [NSMenuItem]) -> NSMenuItem {
        let i = entry(title, icon, nil, note: note)
        let m = NSMenu()
        m.autoenablesItems = false
        items.forEach(m.addItem)
        i.submenu = m
        i.isEnabled = true
        return i
    }

    private func build() {
        menu.removeAllItems()
        let top = NSMenuItem()
        top.view = header
        menu.addItem(top)
        for p in Permission.allCases where !p.isGranted {
            let i = entry(p.title, nil, #selector(onPermission(_:)), value: p)
            show(NSImage(systemSymbolName: "exclamationmark.triangle.fill", accessibilityDescription: "Needed")?
                .withSymbolConfiguration(.init(hierarchicalColor: .systemOrange)), on: i)
            menu.addItem(i)
        }

        menu.addItem(.separator())
        menu.addItem(.sectionHeader(title: addresses.isEmpty ? "No Network Address" : "Addresses, Click to Copy"))
        var long: [NSMenuItem] = []
        for a in addresses {
            let tailscale = a.hasPrefix("100.") || a.hasPrefix("fd7a:115c:a1e0:")
            let i = entry(a, tailscale ? "globe" : "house", #selector(onCopy(_:)), badge: tailscale ? "Tailscale" : "Local Network", value: a)
            if a.contains(":") { long.append(i) } else { menu.addItem(i) }
        }
        if !long.isEmpty { menu.addItem(sub("IPv6 Addresses", "doc.on.doc", long)) }

        menu.addItem(.separator())
        let d = entry("Disconnect \(client)", "xmark.circle", #selector(onDisconnect))
        d.isHidden = client.isEmpty
        disconnect = d
        menu.addItem(d)
        let s = settings
        menu.addItem(sub("Picture", "sparkles.tv", note: s.scale >= 100 ? "Sharp" : "Balanced", [
            entry("Sharp", nil, #selector(onSharp), note: "Every pixel of the display", on: s.scale >= 100),
            entry("Balanced", nil, #selector(onBalanced), note: "75%, lower latency", on: s.scale < 100),
        ]))
        menu.addItem(sub("Maximum Bitrate", "speedometer", note: s.bitrate == 0 ? "Automatic" : "\(s.bitrate) Mbit/s",
            [.sectionHeader(title: client.isEmpty || rate.isEmpty ? "Lowered by itself when the connection struggles" : rate),
             entry("Automatic", nil, #selector(onBitrate(_:)), note: "Fits the screen and network", on: s.bitrate == 0, value: UInt32(0))]
            + Self.bitrates.map { entry("\($0) Mbit/s", nil, #selector(onBitrate(_:)), on: s.bitrate == $0, value: $0) }))
        menu.addItem(sub("Paired Devices", "ipad.and.iphone", note: devices.isEmpty ? "None yet" : devices.count == 1 ? devices[0].name : "\(devices.count) devices",
            [.sectionHeader(title: devices.isEmpty ? "None yet: a new device asks for approval here" : "Click a Device to Remove It")]
            + devices.map { entry($0.name, $0.name.localizedCaseInsensitiveContains("iphone") ? "iphone" : "ipad", #selector(onDevice(_:)),
                                  note: ($0.never ? "Paired " : "Last used ") + Self.day($0.used), value: $0.key) }))

        menu.addItem(.separator())
        menu.addItem(entry("Display in the Device's Own Size", "display", #selector(onTell(_:)), on: s.deviceSize, value: TrayAction.deviceSize))
        menu.addItem(entry("Silence This Mac While Connected", "speaker.slash", #selector(onTell(_:)), on: s.mute, value: TrayAction.mute))
        menu.addItem(entry("File Transfer", "folder", #selector(onTell(_:)), on: s.files, value: TrayAction.files))

        menu.addItem(.separator())
        menu.addItem(sub("More", "gearshape", [
            entry("Start at Login", "arrow.right.circle", #selector(onLogin), on: SMAppService.mainApp.status == .enabled),
            .separator(),
            entry("Session Logs", "clock.arrow.circlepath", #selector(onTell(_:)), value: TrayAction.sessionLogs),
            entry("Host Log", "doc.text", #selector(onTell(_:)), value: TrayAction.hostLog),
            .separator(),
            entry("About Aether", "info.circle", #selector(onAbout)),
        ]))
        let quit = entry("Quit Aether", "power", #selector(onQuit))
        quit.keyEquivalent = "q"
        menu.addItem(quit)
    }

    /// "today", "yesterday", "27 Dec 2026".
    static func day(_ d: Date) -> String {
        let f = DateFormatter()
        f.dateStyle = .medium
        f.timeStyle = .none
        f.doesRelativeDateFormatting = true
        let s = f.string(from: d)
        return Calendar.current.isDateInToday(d) || Calendar.current.isDateInYesterday(d) ? s.lowercased() : s
    }

    func menuNeedsUpdate(_ menu: NSMenu) {
        onAction(TrayAction.opening)   // answered at once with the settings and the paired devices
        refresh()
        build()
    }

    // MARK: what is going on

    func setStatus(client: String, detail: String) {
        if client != self.client { live = ""; rate = "" }
        self.client = client
        self.detail = detail
        // The Aether tile, with the green dot while a device is connected (as on Windows).
        let on = !client.isEmpty
        let image = NSImage(named: on ? "aether-live-menu" : "aether-menu")
            ?? NSImage(systemSymbolName: on ? "play.display" : "display", accessibilityDescription: "Aether")
        image?.size = NSSize(width: 18, height: 18)
        item.button?.image = image
        item.button?.toolTip = "Aether: " + (on ? "\(client) is connected" : "waiting for a device")
        disconnect?.title = "Disconnect \(client)"
        disconnect?.isHidden = !on
        refresh()
    }

    func setLive(_ figures: String, rate: String) {
        live = figures
        self.rate = rate
        refresh()
    }

    private func refresh() {
        if !client.isEmpty {
            header.show(client, [detail, live].filter { !$0.isEmpty }.joined(separator: " · "), live: true)
        } else if Permission.allCases.contains(where: { !$0.isGranted }) {
            header.show("Needs Your Permission", "Devices can't use this Mac yet", live: false)
        } else {
            header.show("Ready for iPad or iPhone", "No device is connected", live: false)
        }
    }

    // MARK: choices

    @objc func onPermission(_ item: NSMenuItem) {
        guard let p = item.representedObject as? Permission else { return }
        p.ask()
        if let u = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(p.pane)") { NSWorkspace.shared.open(u) }
    }

    @objc func onCopy(_ item: NSMenuItem) {
        guard let a = item.representedObject as? String else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(a, forType: .string)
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

    /// Login item through macOS's own service (System Settings ▸ General ▸ Login Items).
    @objc func onLogin() {
        let s = SMAppService.mainApp
        do {
            if s.status == .enabled { try s.unregister() } else { try s.register() }
        } catch {
            let a = NSAlert()
            a.messageText = "Aether"
            a.informativeText = "Could not change Start at Login: \(error.localizedDescription)"
            a.icon = NSImage(named: "AppIcon")
            NSApp.activate(ignoringOtherApps: true)
            a.runModal()
        }
        if s.status == .requiresApproval { SMAppService.openSystemSettingsLoginItems() }
    }

    @objc func onAbout() {
        NSApp.activate(ignoringOtherApps: true)
        let text = "Streams this Mac to Zephyr on iPad and iPhone, with the lowest latency your network allows."
        NSApp.orderFrontStandardAboutPanel(options: [.applicationName: "Aether", .credits: NSAttributedString(
            string: text, attributes: [.font: NSFont.systemFont(ofSize: 11), .foregroundColor: NSColor.secondaryLabelColor])])
    }

    @objc func onBitrate(_ item: NSMenuItem) {
        if let b = item.representedObject as? UInt32 { onAction(TrayAction.bitrate + Int32(b)) }
    }
    @objc func onTell(_ item: NSMenuItem) {
        if let c = item.representedObject as? Int32 { onAction(c) }
    }
    @objc func onDisconnect() { onAction(TrayAction.disconnect) }
    @objc func onSharp() { onAction(TrayAction.sharp) }
    @objc func onBalanced() { onAction(TrayAction.balanced) }
    @objc func onQuit() { onAction(TrayAction.quit) }
}

private func str(_ p: UnsafePointer<CChar>?) -> String { p.map { String(cString: $0) } ?? "" }

/// At once when already on the main thread (the menu is opening), else as soon as it can.
private func now(_ f: @escaping @MainActor () -> Void) {
    if Thread.isMainThread { MainActor.assumeIsolated { f() } } else { onMain(f) }
}

@_cdecl("aether_mac_tray_create")
public func aether_mac_tray_create(_ addresses: UnsafePointer<CChar>?, _ onAction: ActionCallback, _ onRemove: RemoveCallback) {
    let list = str(addresses).split(separator: "\n").map(String.init)
    onMain {
        StatusMenu.shared = StatusMenu(addresses: list, onAction: onAction, onRemove: onRemove)
        // A new install, or macOS forgot: ask now, not when a device meets a black screen.
        for p in Permission.allCases where !p.isGranted { p.ask() }
    }
}

@_cdecl("aether_mac_tray_settings")
public func aether_mac_tray_settings(_ scale: UInt32, _ bitrate: UInt32, _ deviceSize: Bool, _ mute: Bool, _ files: Bool) {
    now { StatusMenu.shared?.settings = TraySettings(scale: scale, bitrate: bitrate, deviceSize: deviceSize, mute: mute, files: files) }
}

@_cdecl("aether_mac_tray_addresses")
public func aether_mac_tray_addresses(_ text: UnsafePointer<CChar>?) {
    let list = str(text).split(separator: "\n").map(String.init)
    now { StatusMenu.shared?.addresses = list }
}

/// Lines of "key<tab>unix seconds<tab>0 or 1 (never used, only paired)<tab>name".
@_cdecl("aether_mac_tray_devices")
public func aether_mac_tray_devices(_ text: UnsafePointer<CChar>?) {
    let list = str(text).split(separator: "\n").compactMap { line -> (name: String, key: String, used: Date, never: Bool)? in
        let p = line.split(separator: "\t", maxSplits: 3, omittingEmptySubsequences: false).map(String.init)
        guard p.count == 4, let t = Double(p[1]) else { return nil }
        return (name: p[3], key: p[0], used: Date(timeIntervalSince1970: t), never: p[2] == "1")
    }
    now { StatusMenu.shared?.devices = list }
}

/// The connected device and its picture; no name = waiting.
@_cdecl("aether_mac_tray_status")
public func aether_mac_tray_status(_ client: UnsafePointer<CChar>?, _ detail: UnsafePointer<CChar>?) {
    let c = str(client), d = str(detail)
    onMain { StatusMenu.shared?.setStatus(client: c, detail: d) }
}

@_cdecl("aether_mac_tray_live")
public func aether_mac_tray_live(_ figures: UnsafePointer<CChar>?, _ rate: UnsafePointer<CChar>?) {
    let f = str(figures), r = str(rate)
    onMain { StatusMenu.shared?.setLive(f, rate: r) }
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
