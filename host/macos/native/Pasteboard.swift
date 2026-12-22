// The Mac's clipboard (NSPasteboard) for the shared clipboard: text and PNG images.
import AppKit

public typealias ClipItemCallback = @convention(c) (UnsafeMutableRawPointer?, UnsafePointer<CChar>?, UnsafePointer<UInt8>?, Int) -> Void

@_cdecl("aether_mac_clip_change_count")
public func aether_mac_clip_change_count() -> Int { autoreleasepool { NSPasteboard.general.changeCount } }

/// The clipboard now, item by item through `cb`: "text/plain" (UTF-8) and/or "image/png"
/// (a TIFF or other image is converted to PNG).
@_cdecl("aether_mac_clip_read")
public func aether_mac_clip_read(_ ctx: UnsafeMutableRawPointer?, _ cb: ClipItemCallback) {
    autoreleasepool { readClipboard(ctx, cb) }   // called from a plain thread, which has no pool
}

/// The paths of the files copied in Finder, one by one through `cb`.
@_cdecl("aether_mac_clip_files")
public func aether_mac_clip_files(_ ctx: UnsafeMutableRawPointer?, _ cb: ClipItemCallback) {
    autoreleasepool {
        let urls = NSPasteboard.general.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL] ?? []
        for u in urls {
            let path = Array(u.path.utf8)
            path.withUnsafeBufferPointer { p in "file".withCString { cb(ctx, $0, p.baseAddress, p.count) } }
        }
    }
}

/// The Downloads stack in the Dock bounces for a finished download.
@_cdecl("aether_mac_file_received")
public func aether_mac_file_received(_ path: UnsafePointer<CChar>?) {
    guard let path else { return }
    DistributedNotificationCenter.default().post(name: .init("com.apple.DownloadFileFinished"), object: String(cString: path))
}

private func readClipboard(_ ctx: UnsafeMutableRawPointer?, _ cb: ClipItemCallback) {
    let pb = NSPasteboard.general
    func emit(_ mime: String, _ data: Data) {
        data.withUnsafeBytes { raw in
            mime.withCString { cb(ctx, $0, raw.bindMemory(to: UInt8.self).baseAddress, data.count) }
        }
    }
    let types = Set(pb.types ?? [])
    if let s = pb.string(forType: .string), let d = s.data(using: .utf8), !d.isEmpty {
        emit("text/plain", d)
        // Spreadsheet cells and formatted text come with a picture of themselves; it's the text that was copied.
        if !types.isDisjoint(with: [.rtf, .rtfd, .html, .tabularText]) { return }
    }
    if types.contains(.fileURL) { return }   // a file: its icon is not what was copied
    if let png = pb.data(forType: .png) {
        emit("image/png", png)
    } else if let img = NSImage(pasteboard: pb), let tiff = img.tiffRepresentation,
              let rep = NSBitmapImageRep(data: tiff), let png = rep.representation(using: .png, properties: [:]) {
        emit("image/png", png)
    }
}

/// Replace the clipboard with text and/or a PNG (also offered as TIFF, which older apps read).
/// Returns the new change count, so the watcher can tell its own write from other apps'.
@_cdecl("aether_mac_clip_write")
public func aether_mac_clip_write(_ text: UnsafePointer<UInt8>?, _ textLen: Int,
                                  _ png: UnsafePointer<UInt8>?, _ pngLen: Int) -> Int {
    let pb = NSPasteboard.general
    pb.clearContents()
    if let text, textLen > 0, let s = String(bytes: UnsafeBufferPointer(start: text, count: textLen), encoding: .utf8) {
        pb.setString(s, forType: .string)
    }
    if let png, pngLen > 0 {
        let d = Data(bytes: png, count: pngLen)
        pb.setData(d, forType: .png)
        if let rep = NSBitmapImageRep(data: d), let tiff = rep.tiffRepresentation { pb.setData(tiff, forType: .tiff) }
    }
    return pb.changeCount
}
