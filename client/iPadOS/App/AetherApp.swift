import SwiftUI

@main
struct AetherApp: App {
    @State private var library: HostLibrary

    init() {
        DeviceIdentity.install()   // before any probe or connection
        PeripheralMonitor.shared.start()
        #if DEBUG
        // UI work in the simulator: `-AetherDemo library|empty|connecting|pairing|changed|session|hud|failed`
        // shows sample hosts / a stand-in session that never touches the network.
        if let demo = UserDefaults.standard.string(forKey: "AetherDemo") {
            _library = State(initialValue: demo == "empty" ? HostLibrary(hosts: []) : .preview)
            return
        }
        #endif
        _library = State(initialValue: HostLibrary.load())
    }

    var body: some Scene {
        WindowGroup {
            LibraryView()
                .environment(library)
                .peripheralBubbles()
        }
        .commands { AetherCommands(library: library) }
        // Session ▸ Connect To while this window streams: a new window that connects to that PC.
        WindowGroup("Session", for: ConnectRequest.self) { $request in
            LibraryView(autoConnect: request)
                .environment(library)
                .peripheralBubbles()
        }
    }
}
