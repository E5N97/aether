import SwiftUI

@main
struct AetherApp: App {
    @State private var library = HostLibrary.load()

    var body: some Scene {
        WindowGroup {
            LibraryView()
                .environment(library)
                .preferredColorScheme(.dark)
        }
        // Each Stage Manager window can host its own session (later milestone).
        WindowGroup("Session", for: Host.ID.self) { $hostID in
            if let id = hostID, let host = library.host(id) {
                SessionView(host: host)
            }
        }
    }
}
