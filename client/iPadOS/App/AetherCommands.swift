import SwiftUI

/// Shared state between the iPad menu bar and whatever is on screen.
@MainActor @Observable
final class SessionCenter {
    static let shared = SessionCenter()

    /// The session streaming now, if any.
    var session: StreamSession?
    var showHUD = true
    /// Lock the pointer to the stream: no menu bar or Dock on hover, raw mouse movement, and
    /// the PC draws its own cursor. Falls back to an iPad-drawn cursor if iPadOS refuses the lock.
    var capturePointer = true
    // Requests the visible views act on (counters, so repeats still fire).
    var disconnectRequest = 0
    var addHostRequest = 0
    var connectRequest: Host?
}

/// The iPad menu bar: Aether's commands in Session, Display and Input menus. While streaming,
/// shortcuts use ⌥⌘ chords only, so ordinary shortcuts (⌘C, ⌘V, ⌘Z) still reach the PC.
struct AetherCommands: Commands {
    let library: HostLibrary
    private var center: SessionCenter { .shared }

    private var liveHost: Host? { center.session.flatMap { library.host($0.host.id) } }

    private func setting<V>(_ key: WritableKeyPath<Host, V>, _ fallback: V) -> Binding<V> {
        Binding(get: { liveHost?[keyPath: key] ?? fallback },
                set: { v in if let h = liveHost { library.update(h.id) { $0[keyPath: key] = v } } })
    }

    var body: some Commands {
        CommandGroup(replacing: .newItem) {
            Button("Add Host…") { center.addHostRequest += 1 }
                .keyboardShortcut("n")
                .disabled(center.session != nil)
        }

        CommandMenu("Session") {
            Menu("Connect To") {
                ForEach(library.hosts) { h in
                    Button(h.name, systemImage: h.symbol) { center.connectRequest = h }
                }
            }
            .disabled(center.session != nil || library.hosts.isEmpty)
            Button("Disconnect", systemImage: "xmark") { center.disconnectRequest += 1 }
                .keyboardShortcut("w", modifiers: [.command, .option])
                .disabled(center.session == nil)
            Divider()
            Menu("Send Keys to PC") {
                Button("Windows Key") { send([0xE3]) }
                Button("Alt + Tab") { send([0xE2, 0x2B]) }
                Button("Task Manager (Ctrl + Shift + Esc)") { send([0xE0, 0xE1, 0x29]) }
                Button("Close Window (Alt + F4)") { send([0xE2, 0x3D]) }
                Button("Show Desktop (Win + D)") { send([0xE3, 0x07]) }
                Button("Screenshot (Win + Shift + S)") { send([0xE3, 0xE1, 0x16]) }
                Button("Lock PC (Win + L)") { send([0xE3, 0x0F]) }
            }
            .disabled(center.session == nil)
        }

        CommandMenu("Display") {
            Toggle("Show Latency HUD", isOn: Binding(get: { center.showHUD }, set: { center.showHUD = $0 }))
                .keyboardShortcut("h", modifiers: [.command, .option])
            Divider()
            Picker("Resolution (next connection)", selection: setting(\.resolution, .native)) {
                ForEach(StreamResolution.allCases) { Text($0.title).tag($0) }
            }
            Picker("Refresh Rate", selection: setting(\.refreshHz, 120)) {
                Text("120 Hz").tag(120)
                Text("60 Hz").tag(60)
            }
            Toggle("Turn Off PC Monitors", isOn: setting(\.monitorsOff, true))
        }

        CommandMenu("Input") {
            Toggle("Capture Pointer", isOn: Binding(get: { center.capturePointer }, set: { center.capturePointer = $0 }))
                .keyboardShortcut("p", modifiers: [.command, .option])
            Toggle("⌘ Acts as Ctrl", isOn: setting(\.swapCommandControl, true))
        }
    }

    /// Press the keys in order, release in reverse: a chord on the PC.
    private func send(_ usages: [UInt32]) {
        guard let p = center.session?.pipeline else { return }
        for u in usages { p.key(u, down: true, modifiers: 0) }
        for u in usages.reversed() { p.key(u, down: false, modifiers: 0) }
    }
}
