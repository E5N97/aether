// Draws the DMG window's background (660×400 pt, 1× and 2×): the Aether gradient, a title, and an
// arrow from the app to Applications. Run: swift dmg-background.swift <app-icon.png> <out-dir>
import AppKit

let args = CommandLine.arguments
let icon = NSImage(contentsOfFile: args[1])
let out = args[2]
let W: CGFloat = 660, H: CGFloat = 400

func render(scale: CGFloat) -> Data {
    let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(W * scale), pixelsHigh: Int(H * scale),
                               bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                               colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    rep.size = NSSize(width: W, height: H)
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    let rect = NSRect(x: 0, y: 0, width: W, height: H)
    NSGradient(colors: [NSColor(red: 0.05, green: 0.07, blue: 0.16, alpha: 1),
                        NSColor(red: 0.16, green: 0.08, blue: 0.30, alpha: 1),
                        NSColor(red: 0.36, green: 0.10, blue: 0.36, alpha: 1)])!.draw(in: rect, angle: -35)
    // Title with the small logo.
    icon?.draw(in: NSRect(x: 230, y: 330, width: 34, height: 34))
    let title = NSAttributedString(string: "Aether Host", attributes: [
        .font: NSFont.systemFont(ofSize: 24, weight: .semibold), .foregroundColor: NSColor.white])
    title.draw(at: NSPoint(x: 274, y: 333))
    let sub = NSAttributedString(string: "Drag Aether Host into Applications", attributes: [
        .font: NSFont.systemFont(ofSize: 13, weight: .regular), .foregroundColor: NSColor(white: 1, alpha: 0.7)])
    sub.draw(at: NSPoint(x: (W - sub.size().width) / 2, y: 304))
    // Arrow between the icon positions (Finder icons at y = 200 from the top → 200 here).
    let arrow = NSBezierPath()
    arrow.move(to: NSPoint(x: 262, y: 200)); arrow.line(to: NSPoint(x: 388, y: 200))
    arrow.lineWidth = 3; arrow.lineCapStyle = .round
    NSColor(white: 1, alpha: 0.55).setStroke(); arrow.stroke()
    let head = NSBezierPath()
    head.move(to: NSPoint(x: 376, y: 212)); head.line(to: NSPoint(x: 392, y: 200)); head.line(to: NSPoint(x: 376, y: 188))
    head.lineWidth = 3; head.lineCapStyle = .round; head.lineJoinStyle = .round; head.stroke()
    let foot = NSAttributedString(string: "Remote into this Mac from your iPad or iPhone", attributes: [
        .font: NSFont.systemFont(ofSize: 11), .foregroundColor: NSColor(white: 1, alpha: 0.45)])
    foot.draw(at: NSPoint(x: (W - foot.size().width) / 2, y: 28))
    NSGraphicsContext.restoreGraphicsState()
    return rep.representation(using: .png, properties: [:])!
}

try! render(scale: 1).write(to: URL(fileURLWithPath: "\(out)/background.png"))
try! render(scale: 2).write(to: URL(fileURLWithPath: "\(out)/background@2x.png"))
