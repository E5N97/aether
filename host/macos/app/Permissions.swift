// Aether Host for macOS: the permissions step. Run once at the Mac: it asks for everything the
// host needs, so later builds (same bundle ID, same signing certificate) keep them.
//   Screen Recording: capture the screen and its sound (ScreenCaptureKit).
//   Accessibility: move the pointer and type (CGEvent).
//   Local Network: answer devices on the LAN.
// `AetherHost --check` prints the state without asking.
import AppKit
import ApplicationServices
import CoreGraphics
import Network

let checkOnly = CommandLine.arguments.contains("--check")

func report() {
    print("screen-recording:", CGPreflightScreenCaptureAccess() ? "granted" : "not granted")
    print("accessibility:", AXIsProcessTrusted() ? "granted" : "not granted")
}

if checkOnly {
    report()
    exit(0)
}

// Local Network: browsing for our own service triggers the prompt (only the first time).
let browser = NWBrowser(for: .bonjour(type: "_aether._udp", domain: nil), using: .udp)
browser.start(queue: .main)
_ = CGRequestScreenCaptureAccess()
_ = AXIsProcessTrustedWithOptions([kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary)

// Keep running a while so the prompts stay up, reporting as they are answered.
var last = ""
Timer.scheduledTimer(withTimeInterval: 2, repeats: true) { t in
    let now = "\(CGPreflightScreenCaptureAccess()) \(AXIsProcessTrusted())"
    if now != last { last = now; report() }
}
DispatchQueue.main.asyncAfter(deadline: .now() + 600) { exit(0) }
NSApplication.shared.run()
