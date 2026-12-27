// Pictures of the menu-bar menu with sample data, light and dark, without running the host. On a Mac,
// from a Terminal window (it needs the desktop):
//   swiftc -swift-version 5 -parse-as-library ../native/StatusItem.swift menu-pictures.swift -o /tmp/menu-pictures
//   /tmp/menu-pictures <folder>
import AppKit

@main @MainActor enum MenuPictures {
    static var said: [Int32] = []
    static var folder = URL(fileURLWithPath: CommandLine.arguments.dropFirst().first ?? ".")

    static func main() {
        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)
        // What the bundle has at hand.
        let icons = URL(fileURLWithPath: "/Applications/Aether Host.app/Contents/Resources")
        for n in ["aether-menu", "aether-live-menu"] { NSImage(contentsOf: icons.appendingPathComponent("\(n)@2x.png"))?.setName(n) }
        NSImage(contentsOf: icons.appendingPathComponent("AppIcon.icns"))?.setName("AppIcon")
        let m = StatusMenu(addresses: ["100.64.0.7", "192.168.1.20", "fd7a:115c:a1e0::1234:5678"], onAction: { c in
            MainActor.assumeIsolated { MenuPictures.said.append(c) }
        }, onRemove: { _ in })
        m.settings = TraySettings(scale: 100, bitrate: 80, deviceSize: true, mute: true, files: true)
        m.devices = [("iPad Pro 13-inch (M4)", "a", Date(), false), ("iPhone 17 Pro Max", "b", Date(timeIntervalSinceNow: -5 * 86400), false)]
        DispatchQueue.main.async { MainActor.assumeIsolated { run(m) } }
        app.run()
    }

    static func run(_ m: StatusMenu) {
        for (look, name) in [(NSAppearance.Name.aqua, "light"), (.darkAqua, "dark")] {
            NSApp.appearance = NSAppearance(named: look)
            m.setStatus(client: "", detail: "")
            picture(m.menu, "\(name)-waiting")
            m.setStatus(client: "iPad Pro 13-inch (M4)", detail: "2752×2064 @ 120 Hz · HEVC")
            m.setLive("46 Mbit/s · 14.2 ms", rate: "Now 46 Mbit/s · full rate (80)")
            picture(m.menu, "\(name)-connected")
            for t in ["Picture", "Maximum Bitrate", "Paired Devices", "More"] {
                if let s = m.menu.items.first(where: { $0.title == t })?.submenu { picture(s, "\(name)-\(t.lowercased().replacingOccurrences(of: " ", with: "-"))") }
            }
        }
        // Choices tell the host the right thing.
        said = []
        func choose(_ menu: NSMenu, _ title: String) {
            if let i = menu.items.firstIndex(where: { $0.title == title }) { menu.performActionForItem(at: i) } else { print("no item \(title)") }
        }
        func sub(_ title: String) -> NSMenu { m.menu.items.first { $0.title == title }?.submenu ?? NSMenu() }
        choose(sub("Picture"), "Balanced"); choose(sub("Picture"), "Sharp")
        choose(sub("Maximum Bitrate"), "Automatic"); choose(sub("Maximum Bitrate"), "120 Mbit/s")
        for t in ["Display in the Device's Own Size", "Silence This Mac While Connected", "File Transfer", "Disconnect iPad Pro 13-inch (M4)", "Quit Aether"] { choose(m.menu, t) }
        choose(sub("More"), "Session Logs"); choose(sub("More"), "Host Log")
        let want: [Int32] = [4, 3, 1000, 1120, 8, 6, 7, 1, 2, 9, 10]
        print(said == want ? "choices right" : "choices WRONG: \(said)")
        // A disconnect while the menu is open.
        m.setStatus(client: "", detail: "")
        let gone = m.menu.items.first { $0.title.hasPrefix("Disconnect") }?.isHidden ?? false
        print(gone ? "disconnect hidden" : "disconnect still there: WRONG")
        exit(0)
    }

    static func picture(_ menu: NSMenu, _ name: String) {
        let before = Set(NSApp.windows.map(\.windowNumber))
        let t = Timer(timeInterval: 0.8, repeats: false) { _ in
            MainActor.assumeIsolated {
                let new = NSApp.windows.filter { $0.isVisible && !before.contains($0.windowNumber) && $0.frame.height > 40 }
                for w in new {
                    // Drawn here, not taken from the screen: it works on a locked Mac, too. Without the glass.
                    guard let v = w.contentView, let r = v.bitmapImageRepForCachingDisplay(in: v.bounds) else { print("\(name): no picture"); continue }
                    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: r)
                    (name.hasPrefix("dark") ? NSColor(white: 0.16, alpha: 1) : NSColor(white: 0.96, alpha: 1)).setFill()
                    v.bounds.fill()
                    v.cacheDisplay(in: v.bounds, to: r)
                    NSGraphicsContext.current = nil
                    try? r.representation(using: .png, properties: [:])?.write(to: folder.appendingPathComponent("\(name).png"))
                    print("\(name): \(Int(v.bounds.width))x\(Int(v.bounds.height))")
                }
                if new.isEmpty { print("\(name): no window") }
                menu.cancelTrackingWithoutAnimation()
            }
        }
        RunLoop.main.add(t, forMode: .common)
        menu.popUp(positioning: nil, at: NSPoint(x: 200, y: 800), in: nil)
    }
}
