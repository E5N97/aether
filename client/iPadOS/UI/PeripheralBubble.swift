import GameController
import SwiftUI

/// Watches keyboards, game controllers and mice/trackpads coming and going (names as iPadOS
/// exposes them: "Magic Keyboard", "DualSense Wireless Controller", …) and shows each change as a
/// small Liquid Glass bubble at the top of the screen.
@MainActor @Observable
final class PeripheralMonitor {
    struct Event: Identifiable, Equatable {
        let id = UUID()
        let name: String
        let symbol: String
        let connected: Bool
        let battery: Float?
    }

    static let shared = PeripheralMonitor()
    private(set) var current: Event?
    @ObservationIgnored private var queue: [Event] = []
    @ObservationIgnored private var started = Date()
    @ObservationIgnored private var tokens: [NSObjectProtocol] = []
    @ObservationIgnored private var showing: Task<Void, Never>?

    private init() {
        let nc = NotificationCenter.default
        func watch(_ name: Notification.Name, _ handler: @escaping @MainActor (Notification) -> Void) {
            tokens.append(nc.addObserver(forName: name, object: nil, queue: .main) { n in
                // Delivered on the main queue, so handing it to the main actor is safe.
                nonisolated(unsafe) let n = n
                MainActor.assumeIsolated { handler(n) }
            })
        }
        watch(.GCKeyboardDidConnect) { [weak self] n in self?.keyboard(n, connected: true) }
        watch(.GCKeyboardDidDisconnect) { [weak self] n in self?.keyboard(n, connected: false) }
        watch(.GCControllerDidConnect) { [weak self] n in self?.controller(n, connected: true) }
        watch(.GCControllerDidDisconnect) { [weak self] n in self?.controller(n, connected: false) }
        watch(.GCMouseDidConnect) { [weak self] n in self?.mouse(n, connected: true) }
        watch(.GCMouseDidDisconnect) { [weak self] n in self?.mouse(n, connected: false) }
        GCController.startWirelessControllerDiscovery {}
    }

    /// Call once at launch so notifications start flowing.
    func start() { started = Date() }

    private func keyboard(_ n: Notification, connected: Bool) {
        let k = n.object as? GCKeyboard
        post(k?.vendorName ?? "Keyboard", "keyboard", connected, battery: nil)
    }

    private func controller(_ n: Notification, connected: Bool) {
        guard let c = n.object as? GCController else { return }
        // Keyboards and mice also appear as "controllers" on some setups; they get their own events.
        if c.extendedGamepad == nil && c.microGamepad == nil { return }
        let category = c.productCategory.lowercased()
        let symbol = category.contains("dualsense") || category.contains("dualshock") ? "playstation.logo"
            : category.contains("xbox") ? "xbox.logo" : "gamecontroller.fill"
        let level = c.battery.map { $0.batteryLevel }
        post(c.vendorName ?? c.productCategory, symbol, connected, battery: level)
    }

    private func mouse(_ n: Notification, connected: Bool) {
        let m = n.object as? GCMouse
        let name = m?.vendorName ?? "Mouse"
        post(name, name.localizedCaseInsensitiveContains("trackpad") || name.localizedCaseInsensitiveContains("keyboard")
             ? "rectangle.and.hand.point.up.left" : "computermouse", connected, battery: nil)
    }

    private func post(_ name: String, _ symbol: String, _ connected: Bool, battery: Float?) {
        // Devices already attached at launch announce themselves at once: not news.
        guard Date().timeIntervalSince(started) > 1.5 else { return }
        let e = Event(name: name, symbol: symbol, connected: connected, battery: battery.flatMap { $0 > 0 ? $0 : nil })
        if e.name == current?.name && e.connected == current?.connected { return }
        queue.removeAll { $0.name == name }   // a newer state replaces a queued one
        queue.append(e)
        // One accessory often arrives as several devices at once (the Magic Keyboard is a named
        // keyboard, an unnamed "Keyboard" and its trackpad). Collect for a moment, then show
        // only the named ones.
        if showing == nil {
            showing = Task { [weak self] in
                try? await Task.sleep(for: .milliseconds(350))
                guard !Task.isCancelled else { return }
                self?.collapseQueue()
                self?.showNext()
            }
        }
    }

    private static let generic: Set<String> = ["Keyboard", "Mouse", "Trackpad", "Controller", "Gamepad"]

    private func collapseQueue() {
        for connected in [true, false] {
            let same = queue.filter { $0.connected == connected }
            guard same.contains(where: { !Self.generic.contains($0.name) }) else { continue }
            queue.removeAll { $0.connected == connected && Self.generic.contains($0.name) }
        }
        // A generic device that follows its named one already on screen.
        if let c = current, !Self.generic.contains(c.name) {
            queue.removeAll { $0.connected == c.connected && Self.generic.contains($0.name) }
        }
    }

    private func showNext() {
        collapseQueue()
        guard !queue.isEmpty else {
            showing = nil
            withAnimation(.smooth(duration: 0.35)) { current = nil }
            return
        }
        let e = queue.removeFirst()
        withAnimation(.bouncy(duration: 0.45)) { current = e }
        showing = Task { [weak self] in
            try? await Task.sleep(for: .seconds(2.4))
            guard !Task.isCancelled else { return }
            self?.showNext()
        }
    }
}

/// The bubble itself: icon, name, "Connected" / "Disconnected", battery if known.
struct PeripheralBubble: View {
    let event: PeripheralMonitor.Event

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: event.symbol)
                .font(.title3)
                .symbolEffect(.bounce, value: event.id)
                .foregroundStyle(event.connected ? .primary : .secondary)
                .frame(width: 28)
            VStack(alignment: .leading, spacing: 1) {
                Text(event.name).font(.subheadline.weight(.semibold)).lineLimit(1)
                Text(event.connected ? "Connected" : "Disconnected")
                    .font(.caption).foregroundStyle(event.connected ? .green : .secondary)
            }
            if let b = event.battery, event.connected {
                Label("\(Int(b * 100))%", systemImage: b > 0.2 ? "battery.75percent" : "battery.25percent")
                    .labelStyle(.titleAndIcon).font(.caption.monospacedDigit()).foregroundStyle(.secondary)
            }
        }
        .padding(.leading, 12).padding(.trailing, 16).padding(.vertical, 9)
        .glassEffect(.regular, in: .capsule)
        .accessibilityElement(children: .combine)
    }
}

extension View {
    /// Shows peripheral bubbles over this view (attach to every full-screen root).
    func peripheralBubbles() -> some View {
        overlay(alignment: .top) {
            if let e = PeripheralMonitor.shared.current {
                PeripheralBubble(event: e)
                    .padding(.top, 12)
                    .transition(.move(edge: .top).combined(with: .opacity).combined(with: .scale(0.85)))
                    .id(e.id)
                    .allowsHitTesting(false)
            }
        }
    }
}
