import SwiftUI

/// One window's session state, shared between the iPad menu bar and that window's views. Each
/// window (iPadOS "New Window") has its own, so two windows can stream two PCs side by side.
@MainActor @Observable
final class SessionCenter {
    /// The key window's center: what the menu bar and keyboard act on.
    static var shared: SessionCenter { KeyWindow.state.center }

    /// The session streaming now, if any.
    var session: StreamSession?
    var showHUD = true
    /// The HUD's detail panel is open (otherwise just the pill).
    var hudExpanded = false { didSet { lockChanged() } }
    /// Lock the pointer to the stream: no menu bar or Dock on hover, raw mouse movement, and
    /// the PC draws its own cursor. Falls back to an iPad-drawn cursor if iPadOS refuses the lock.
    var capturePointer = true { didSet { lockChanged() } }
    /// The session's control bar is open.
    var controlsOpen = false { didSet { lockChanged() } }
    /// Full Screen: the stream takes the whole screen. Off keeps the status bar, where iPadOS shows
    /// its menu bar, with the stream below it.
    /// Every session starts in Full Screen (menu bar hidden); ⌥⌘F or Display ▸ Full Screen shows
    /// the menu bar. (Starting with it shown left its menus empty on the first session.)
    var fullScreen = true {
        didSet { onFullScreenChange?(fullScreen) }
    }
    @ObservationIgnored var onFullScreenChange: ((Bool) -> Void)?
    /// The pointer was pushed past the top of the PC screen: the iPad has it, so its menu bar can be
    /// reached. A click on the stream hands it back to the PC.
    var edgeReleased = false { didSet { lockChanged() } }
    /// Video is on screen. Before the first frame, or after the PC drops, the pointer stays the iPad's.
    var streamActive = false { didSet { lockChanged() } }
    /// The full-screen session controller (UIKit, outside SwiftUI's updates) follows the lock here.
    @ObservationIgnored var onPointerLockChange: ((Bool) -> Void)?
    private func lockChanged() { onPointerLockChange?(pointerLocked) }
    /// What the stream actually does: captured, except while the control bar or the stats panel
    /// is open, so the trackpad can click them (with the pointer captured every click goes to
    /// the PC). Closing them captures it again.
    var pointerLocked: Bool { capturePointer && streamActive && !edgeReleased && !controlsOpen && !hudExpanded }
    /// The orb is showing (it fades away a few seconds after use, leaving the video alone on screen).
    var orbVisible = true
    /// ⌘ held on its own during a session: the shortcut list is showing.
    var shortcutHints = false
    // Requests the visible views act on (counters, so repeats still fire).
    var disconnectRequest = 0 { didSet { onDisconnect?() } }
    /// The full-screen session closes itself through this: the library behind it is covered by a
    /// UIKit modal, and SwiftUI holds its onChange until it is on screen again.
    @ObservationIgnored var onDisconnect: (() -> Void)?
    /// Open or close the session's control bar (⌘⎋).
    var controlsRequest = 0
    /// Bring the faded ⋯ orb back (⌥⌘O).
    var orbRequest = 0
    var addHostRequest = 0
    var connectRequest: Host?
}

/// Tracks which window is key, so `SessionCenter.shared` (menus, shortcuts) follows focus.
@MainActor @Observable
final class KeyWindow {
    static let state = KeyWindow()
    private(set) var center = SessionCenter()
    /// Switch only on a real change: every assignment re-evaluates the menu bar's commands.
    func make(_ c: SessionCenter) { if center !== c { center = c } }
}

/// Put in each window's view tree: makes that window's center the shared one whenever the
/// window becomes key.
struct KeyWindowTracker: UIViewRepresentable {
    let center: SessionCenter

    final class Probe: UIView {
        var sessionCenter: SessionCenter?
        nonisolated(unsafe) private var token: NSObjectProtocol?
        override func didMoveToWindow() {
            super.didMoveToWindow()
            if let token { NotificationCenter.default.removeObserver(token) }
            token = nil
            guard let window else { return }
            token = NotificationCenter.default.addObserver(forName: UIWindow.didBecomeKeyNotification, object: window, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { if let c = self?.sessionCenter { KeyWindow.state.make(c) } }
            }
            if window.isKeyWindow, let sessionCenter { KeyWindow.state.make(sessionCenter) }
        }
        deinit { if let token { NotificationCenter.default.removeObserver(token) } }
    }

    func makeUIView(context: Context) -> Probe {
        let v = Probe()
        v.isUserInteractionEnabled = false
        v.sessionCenter = center
        return v
    }
    func updateUIView(_ v: Probe, context: Context) { v.sessionCenter = center }
}

/// The iPad menu bar: Aether's commands in Session, Display and Input menus. The session's ⌥⌘
/// shortcuts are handled by the stream view itself (it is first responder while streaming); as
/// menu key commands they were claimed by the menu, whose actions don't reach the full-screen
/// session. Their keys are shown in the titles. Ordinary shortcuts (⌘C, ⌘V, ⌘Z) go to the PC.
struct AetherCommands: Commands {
    let library: HostLibrary
    private var center: SessionCenter { .shared }

    var body: some Commands {
        CommandGroup(replacing: .newItem) {
            Button("Add Host…") { center.addHostRequest += 1 }
                .keyboardShortcut("n")
                .disabled(center.session != nil)
        }
        CommandMenu("Session") { SessionMenuItems(library: library) }
        CommandMenu("Display") { DisplayMenuItems(library: library) }
        CommandMenu("Input") { InputMenuItems(library: library) }
    }
}

/// Settings of the host being streamed, as menu bindings (the iPad menu bar and the session's own bar).
@MainActor private struct LiveHostSettings {
    let library: HostLibrary
    var center: SessionCenter { .shared }
    var liveHost: Host? { center.session.flatMap { library.host($0.host.id) } }

    func binding<V>(_ key: WritableKeyPath<Host, V>, _ fallback: V) -> Binding<V> {
        Binding(get: { liveHost?[keyPath: key] ?? fallback },
                set: { v in if let h = liveHost { library.update(h.id) { $0[keyPath: key] = v } } })
    }
}

struct SessionMenuItems: View {
    let library: HostLibrary
    private var center: SessionCenter { .shared }
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        Menu("Connect To") {
            ForEach(library.hosts) { h in
                // A window that is already streaming opens a new window for the other PC.
                Button(h.name, systemImage: h.symbol) {
                    if center.session != nil { openWindow(value: ConnectRequest(host: h.id)) } else { center.connectRequest = h }
                }
            }
        }
        .disabled(library.hosts.isEmpty)
        Button("Disconnect  ⌥⌘W", systemImage: "xmark") { center.disconnectRequest += 1 }
            .disabled(center.session == nil)
        Divider()
        Menu("Send Keys to PC") {
            ForEach(PCShortcut.all) { k in
                Button("\(k.title) (\(k.keys))") { if let s = center.session { k.send(to: s.pipeline) } }
            }
        }
        .disabled(center.session == nil)
    }
}

struct DisplayMenuItems: View {
    let library: HostLibrary
    private var center: SessionCenter { .shared }

    var body: some View {
        let s = LiveHostSettings(library: library)
        Toggle("Full Screen  ⌥⌘F", isOn: Binding(
            get: { center.fullScreen },
            set: { on in withAnimation(.smooth(duration: 0.3)) { center.fullScreen = on } }))
        Divider()
        Toggle("Show Latency HUD  ⌥⌘H", isOn: Binding(get: { center.showHUD }, set: { center.showHUD = $0 }))
        // The pill can't be clicked while the pointer belongs to the PC: open the panel from here.
        Toggle("Statistics Details  ⌥⌘I", isOn: Binding(
            get: { center.hudExpanded },
            set: { on in withAnimation(.bouncy(duration: 0.45)) { center.hudExpanded = on; if on { center.showHUD = true } } }))
        Divider()
        Picker("Resolution (next connection)", selection: s.binding(\.resolution, .native)) {
            ForEach(StreamResolution.allCases) { Text($0.title).tag($0) }
        }
        Picker("Refresh Rate", selection: s.binding(\.refreshHz, 120)) {
            Text("120 Hz").tag(120)
            Text("60 Hz").tag(60)
        }
        Toggle("Turn Off PC Monitors", isOn: s.binding(\.monitorsOff, true))
        Picker("Renderer (next connection)", selection: Binding(
            get: { RendererKind.current },
            set: { UserDefaults.standard.set($0.rawValue, forKey: RendererKind.defaultsKey) })) {
            ForEach(RendererKind.allCases) { Text($0.title).tag($0) }
        }
    }
}

struct InputMenuItems: View {
    let library: HostLibrary
    private var center: SessionCenter { .shared }

    var body: some View {
        let s = LiveHostSettings(library: library)
        Toggle("Capture Pointer  ⌥⌘P", isOn: Binding(get: { center.capturePointer }, set: { center.capturePointer = $0 }))
        Toggle("⌘ Acts as Ctrl", isOn: s.binding(\.swapCommandControl, true))
        Picker("Pointer Speed", selection: Binding(
            get: { UserDefaults.standard.object(forKey: "pointerSpeed") as? Double ?? 1.0 },
            set: { UserDefaults.standard.set($0, forKey: "pointerSpeed") })) {
            Text("Slow").tag(0.6)
            Text("Normal").tag(1.0)
            Text("Fast").tag(1.5)
            Text("Fastest").tag(2.2)
        }
        Toggle("Share Clipboard with PC", isOn: Binding(
            get: { center.session?.clipboard.isEnabled ?? ClipboardSync.enabled },
            set: { on in
                if let s = center.session { s.clipboard.setEnabled(on) } else { UserDefaults.standard.set(on, forKey: ClipboardSync.enabledKey) }
            }))
    }
}

/// Key chords for the PC that a touch screen (or an iPad keyboard) cannot type directly.
struct PCShortcut: Identifiable, Sendable {
    let title: String
    let keys: String
    let symbol: String
    let usages: [UInt32]
    var id: String { title }

    static let all: [PCShortcut] = [
        .init(title: "Start Menu", keys: "Win", symbol: "square.grid.2x2", usages: [0xE3]),
        .init(title: "Switch Apps", keys: "Alt + Tab", symbol: "square.on.square", usages: [0xE2, 0x2B]),
        .init(title: "Task Manager", keys: "Ctrl + Shift + Esc", symbol: "list.bullet.rectangle", usages: [0xE0, 0xE1, 0x29]),
        .init(title: "Close Window", keys: "Alt + F4", symbol: "xmark.rectangle", usages: [0xE2, 0x3D]),
        .init(title: "Show Desktop", keys: "Win + D", symbol: "menubar.dock.rectangle", usages: [0xE3, 0x07]),
        .init(title: "Screenshot", keys: "Win + Shift + S", symbol: "camera.viewfinder", usages: [0xE3, 0xE1, 0x16]),
        .init(title: "Lock PC", keys: "Win + L", symbol: "lock", usages: [0xE3, 0x0F]),
        // Not a keystroke: Windows only accepts Ctrl+Alt+Del from the host (SendSAS).
        .init(title: "Ctrl + Alt + Del", keys: "⌥⌘⌫", symbol: "lock.shield", usages: []),
    ]

    /// Press the keys in order, release in reverse: a chord on the PC.
    @MainActor func send(to p: StreamPipeline) {
        if usages.isEmpty { p.secureAttention(); return }
        for u in usages { p.key(u, down: true, modifiers: 0) }
        for u in usages.reversed() { p.key(u, down: false, modifiers: 0) }
    }
}

/// Session ▸ Connect To from a streaming window: opens a new window that connects to `host`.
/// A fresh value every time (so iPadOS opens a new window rather than raising an old one), and
/// only honoured while new (so a window iPadOS restores later doesn't connect by itself).
struct ConnectRequest: Codable, Hashable {
    var host: Host.ID
    var made = Date()
    var nonce = UUID()
    var isFresh: Bool { Date().timeIntervalSince(made) < 20 }
}
