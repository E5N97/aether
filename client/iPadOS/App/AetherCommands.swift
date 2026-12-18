import SwiftUI

/// Shared state between the iPad menu bar and whatever is on screen.
@MainActor @Observable
final class SessionCenter {
    static let shared = SessionCenter()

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
    /// Full Screen: the stream takes the whole screen. Off shows the session's own menu bar above
    /// it (Settings ▸ Aether ▸ Menu Bar Above Stream; off by default, the iPad's menu bar is used).
    var fullScreen = !UserDefaults.standard.bool(forKey: SessionCenter.menuBarKey) {
        didSet { UserDefaults.standard.set(!fullScreen, forKey: SessionCenter.menuBarKey) }
    }
    static let menuBarKey = "sessionMenuBar"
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
    var addHostRequest = 0
    var connectRequest: Host?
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

    var body: some View {
        Menu("Connect To") {
            ForEach(library.hosts) { h in
                Button(h.name, systemImage: h.symbol) { center.connectRequest = h }
            }
        }
        .disabled(center.session != nil || library.hosts.isEmpty)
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

/// The session's own menu bar, always on screen above the stream unless Full Screen is on (the
/// iPad's menu bar can't be pinned, and with the pointer captured it never appears).
struct SessionMenuBar: View {
    @Environment(HostLibrary.self) private var library
    private var center: SessionCenter { .shared }

    var body: some View {
        HStack(spacing: 20) {
            Menu("Session") { SessionMenuItems(library: library) }
            Menu("Display") { DisplayMenuItems(library: library) }
            Menu("Input") { InputMenuItems(library: library) }
            Spacer()
            if let s = center.session {
                Text(s.host.name).foregroundStyle(.secondary)
            }
            Button {
                withAnimation(.smooth(duration: 0.3)) { center.fullScreen = true }
            } label: {
                Label("Full Screen", systemImage: "arrow.up.left.and.arrow.down.right")
            }
            .help("Full Screen (⌥⌘F)")
        }
        .font(.subheadline.weight(.medium))
        .menuStyle(.button)
        .buttonStyle(.plain)
        .padding(.horizontal, 18)
        .frame(height: 38)
        .frame(maxWidth: .infinity)
        .background(.bar)
        .overlay(alignment: .bottom) { Divider() }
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
