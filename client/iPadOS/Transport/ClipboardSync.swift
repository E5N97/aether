import AetherCore
import SwiftUI
import UIKit
import UniformTypeIdentifiers

/// One clipboard for the iPad and the PC.
///
/// - PC → iPad: whatever the PC copies arrives at once and goes straight onto
///   `UIPasteboard.general` (writing never prompts). Universal Clipboard carries it on to the
///   user's Mac and iPhone too.
/// - iPad → PC: iPadOS asks the user before an app *reads* the pasteboard, unless the read is a
///   paste the user started (Edit ▸ Paste, ⌘V, or a system paste button). So nothing is read
///   ahead of time: `changeCount` (free to read) says whether the iPad copied something new, and
///   only when the user pastes on the PC (⌘V, the menu, or the Paste button) is it read and
///   sent, with the V held back until the PC confirms its clipboard has it (~5 ms on a LAN).
///   With nothing new, ⌘V goes through untouched.
@MainActor @Observable
final class ClipboardSync {
    // MARK: setting

    nonisolated static let enabledKey = "shareClipboard"
    /// "Share Clipboard with PC" (default on).
    nonisolated static var enabled: Bool { UserDefaults.standard.object(forKey: enabledKey) as? Bool ?? true }

    private(set) var isEnabled = ClipboardSync.enabled

    func setEnabled(_ on: Bool) {
        UserDefaults.standard.set(on, forKey: Self.enabledKey)
        isEnabled = on
        if on { receivedAny = false }
        pipeline?.setClipboardEnabled(on)
        if !on { failPending() }
    }

    // MARK: state

    struct Toast: Identifiable, Equatable {
        let id = UUID()
        let text: String
        let symbol: String
    }
    /// A brief "Copied from PC" for images and long text (small text needs no announcement).
    private(set) var toast: Toast?

    /// What one paste takes from the pasteboard. `image` only when the pasteboard had no PNG
    /// (a JPEG photo, say); it is converted off the main thread.
    struct Pending: Sendable {
        var text: String?
        var png: Data?
        var image: ImageBox?
    }
    struct ImageBox: @unchecked Sendable { let image: UIImage }

    @ObservationIgnored private weak var pipeline: StreamPipeline?
    @ObservationIgnored private var nextSeq: UInt64 = 1
    @ObservationIgnored private var waiting: [UInt64: CheckedContinuation<Bool, Never>] = [:]
    /// The host's first message after sharing turns on is its clipboard as it is, not a new copy.
    @ObservationIgnored private var receivedAny = false
    @ObservationIgnored private var toastTask: Task<Void, Never>?

    private static let syncedKey = "clipboardSyncedChangeCount"
    private static let receivedKey = "clipboardReceivedFingerprint"
    /// The pasteboard's `changeCount` right after the last sync in either direction. Kept across
    /// sessions, so a copy made on the iPad while disconnected is recognised as newer.
    private var synced: Int {
        get { UserDefaults.standard.object(forKey: Self.syncedKey) as? Int ?? -1 }
        set { UserDefaults.standard.set(newValue, forKey: Self.syncedKey) }
    }
    private var lastReceived: Int? {
        get { UserDefaults.standard.object(forKey: Self.receivedKey) as? Int }
        set { UserDefaults.standard.set(newValue, forKey: Self.receivedKey) }
    }

    func attach(_ p: StreamPipeline) {
        pipeline = p
        receivedAny = false
        isEnabled = Self.enabled
    }

    func sessionEnded() {
        failPending()
        receivedAny = false
    }

    // MARK: from the core (network thread → main)

    func handle(kind: Int32, seq: UInt64, items: [(String, Data)]) {
        switch Int(kind) {
        case AETHER_CLIPBOARD_CONTENT: received(items)
        case AETHER_CLIPBOARD_ACK: finish(seq, ok: true)
        default: finish(seq, ok: false)
        }
    }

    /// The PC's clipboard: put it on the iPad's.
    private func received(_ items: [(String, Data)]) {
        guard isEnabled else { return }
        let pb = UIPasteboard.general
        let first = !receivedAny
        receivedAny = true
        // Connecting brings the PC's clipboard as it is. If the iPad copied something since the
        // last sync, that copy is newer: keep it (it goes to the PC at the next paste there).
        if first, synced != -1, pb.changeCount != synced { return }
        let fp = Self.fingerprint(items)
        if fp == lastReceived, pb.changeCount == synced { return }   // already there
        var item: [String: Any] = [:]
        var textLength = 0
        var image = false
        for (mime, data) in items {
            switch mime {
            case "text/plain":
                if let s = String(data: data, encoding: .utf8) {
                    item[UTType.utf8PlainText.identifier] = s
                    textLength = s.count
                }
            case "image/png":
                item[UTType.png.identifier] = data
                image = true
            case "text/html":
                if let s = String(data: data, encoding: .utf8) { item[UTType.html.identifier] = s }
            default:
                break
            }
        }
        guard !item.isEmpty else { return }
        pb.setItems([item])
        synced = pb.changeCount
        lastReceived = fp
        if !first, image || textLength > 1000 {
            show(Toast(text: "Copied from PC", symbol: image ? "photo.on.rectangle" : "doc.on.clipboard"))
        }
    }

    // MARK: iPad → PC

    /// The iPad copied something the PC doesn't have yet. Reading `changeCount` never prompts.
    var needsSync: Bool {
        guard isEnabled, pipeline != nil else { return false }
        let pb = UIPasteboard.general
        guard pb.changeCount != synced else { return false }
        if !pb.hasStrings && !pb.hasImages {
            synced = pb.changeCount   // nothing the PC could paste (files, say): nothing to wait for
            return false
        }
        return true
    }

    /// Take the pasteboard now, inside the user's paste (so iPadOS doesn't ask).
    func readPasteboard() -> Pending? {
        let pb = UIPasteboard.general
        var p = Pending()
        if pb.hasImages {
            p.png = pb.data(forPasteboardType: UTType.png.identifier)
            if p.png == nil, let i = pb.image { p.image = ImageBox(image: i) }
        }
        if pb.hasStrings { p.text = pb.string }
        synced = pb.changeCount
        return p.text == nil && p.png == nil && p.image == nil ? nil : p
    }

    /// Send to the PC and wait (briefly) until its clipboard has it. Returns false on timeout,
    /// failure, or content over 32 MB.
    func send(_ p: Pending) async -> Bool {
        guard let pipeline else { return false }
        var items: [(String, Data)] = []
        if let t = p.text, !t.isEmpty { items.append(("text/plain", Data(t.utf8))) }
        var png = p.png
        if png == nil, let box = p.image {
            png = await Task.detached(priority: .userInitiated) { box.image.pngData() }.value
        }
        if let png { items.append(("image/png", png)) }
        guard !items.isEmpty else { return false }
        let size = items.reduce(0) { $0 + $1.1.count }
        let seq = nextSeq
        nextSeq += 1
        guard pipeline.sendClipboard(seq: seq, items: items) else {
            show(Toast(text: "Too large to paste on the PC", symbol: "exclamationmark.triangle"))
            return false
        }
        // Small content is on the PC within a round trip; give big images time to travel
        // (≈ 4 MB/s worst case), up to 3 s.
        let timeout = 0.3 + min(Double(size) / 4_000_000, 2.7)
        return await withCheckedContinuation { c in
            waiting[seq] = c
            Task { @MainActor [weak self] in
                try? await Task.sleep(for: .seconds(timeout))
                self?.finish(seq, ok: false)
            }
        }
    }

    /// The control bar's Paste button: system paste control, so no prompt either. Loads what
    /// it was given, sends it, then presses Ctrl+V on the PC.
    nonisolated static func load(_ providers: [NSItemProvider], done: @escaping @Sendable (Pending) -> Void) {
        final class Box: @unchecked Sendable {
            let lock = NSLock()
            var p = Pending()
            func set(_ f: (inout Pending) -> Void) { lock.lock(); f(&p); lock.unlock() }
        }
        let box = Box()
        let group = DispatchGroup()
        if let ip = providers.first(where: { $0.hasItemConformingToTypeIdentifier(UTType.image.identifier) }) {
            let isPNG = ip.hasItemConformingToTypeIdentifier(UTType.png.identifier)
            group.enter()
            _ = ip.loadDataRepresentation(forTypeIdentifier: (isPNG ? UTType.png : UTType.image).identifier) { data, _ in
                if let data {
                    let png = isPNG ? data : UIImage(data: data)?.pngData()
                    box.set { $0.png = png }
                }
                group.leave()
            }
        }
        if let tp = providers.first(where: { $0.canLoadObject(ofClass: String.self) }) {
            group.enter()
            _ = tp.loadObject(ofClass: String.self) { s, _ in
                box.set { $0.text = s }
                group.leave()
            }
        }
        group.notify(queue: .global(qos: .userInitiated)) {
            box.lock.lock()
            let p = box.p
            box.lock.unlock()
            done(p)
        }
    }

    func pasteToPC(_ p: Pending) async {
        synced = UIPasteboard.general.changeCount
        _ = await send(p)
        guard let pipeline else { return }
        // Ctrl+V on the PC.
        let chord: [(UInt32, Bool)] = [(0xE0, true), (0x19, true), (0x19, false), (0xE0, false)]
        for (u, down) in chord {
            pipeline.key(u, down: down, modifiers: 0)
        }
    }

    // MARK: helpers

    private func finish(_ seq: UInt64, ok: Bool) {
        waiting.removeValue(forKey: seq)?.resume(returning: ok)
    }

    private func failPending() {
        let all = waiting
        waiting.removeAll()
        for c in all.values { c.resume(returning: false) }
    }

    private func show(_ t: Toast) {
        toastTask?.cancel()
        withAnimation(.bouncy(duration: 0.4)) { toast = t }
        toastTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .seconds(1.6))
            guard !Task.isCancelled else { return }
            withAnimation(.smooth(duration: 0.4)) { self?.toast = nil }
        }
    }

    /// FNV-1a over the content: the same PC copy arriving again (a reconnect) is not re-applied.
    nonisolated static func fingerprint(_ items: [(String, Data)]) -> Int {
        var h: UInt64 = 0xcbf2_9ce4_8422_2325
        for (mime, data) in items {
            for b in mime.utf8 { h = (h ^ UInt64(b)) &* 0x0000_0100_0000_01b3 }
            data.withUnsafeBytes { raw in
                for b in raw { h = (h ^ UInt64(b)) &* 0x0000_0100_0000_01b3 }
            }
        }
        return Int(truncatingIfNeeded: h)
    }
}

/// The "Copied from PC" bubble: small, glass, gone in a moment.
struct ClipboardToast: View {
    let toast: ClipboardSync.Toast

    var body: some View {
        Label(toast.text, systemImage: toast.symbol)
            .font(.footnote.weight(.semibold))
            .symbolEffect(.bounce, value: toast.id)
            .padding(.horizontal, 14).padding(.vertical, 8)
            .glassEffect(.regular, in: .capsule)
            .accessibilityElement(children: .combine)
    }
}
