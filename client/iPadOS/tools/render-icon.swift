// Renders the 1024×1024 app icon: a glass "a" over a deep aurora gradient.
// Run on a Mac:  swift client/iPadOS/tools/render-icon.swift <out.png> [dark|tinted]
import AppKit
import CoreGraphics
import CoreText

let args = CommandLine.arguments
let out = args.count > 1 ? args[1] : "icon-1024.png"
let variant = args.count > 2 ? args[2] : "light"
let S: CGFloat = 1024
let cs = CGColorSpace(name: CGColorSpace.displayP3)!
let ctx = CGContext(data: nil, width: Int(S), height: Int(S), bitsPerComponent: 8, bytesPerRow: 0,
                    space: cs, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!

func c(_ r: CGFloat, _ g: CGFloat, _ b: CGFloat, _ a: CGFloat = 1) -> CGColor {
    CGColor(colorSpace: cs, components: [r, g, b, a])!
}

// Background (full bleed; the system applies the squircle mask).
if variant == "tinted" {
    ctx.setFillColor(c(0, 0, 0)); ctx.fill(CGRect(x: 0, y: 0, width: S, height: S))
} else {
    let bg = CGGradient(colorsSpace: cs, colors: [c(0.02, 0.03, 0.10), c(0.07, 0.05, 0.22), c(0.02, 0.10, 0.20)] as CFArray,
                        locations: [0, 0.55, 1])!
    ctx.drawLinearGradient(bg, start: CGPoint(x: 0, y: S), end: CGPoint(x: S, y: 0), options: [])
    if variant != "dark" {
        // Aurora glows behind the glass.
        for (p, col, r) in [(CGPoint(x: 300, y: 720), c(0.36, 0.30, 1.0, 0.85), 520.0),
                            (CGPoint(x: 1000, y: 330), c(0.10, 0.85, 0.95, 0.70), 480.0),
                            (CGPoint(x: 640, y: 820), c(0.95, 0.40, 0.85, 0.45), 360.0)] {
            let g = CGGradient(colorsSpace: cs, colors: [col, c(0, 0, 0, 0)] as CFArray, locations: [0, 1])!
            ctx.drawRadialGradient(g, startCenter: p, startRadius: 0, endCenter: p, endRadius: r, options: [])
        }
    }
}

// The "a" as a path, so it can be filled, clipped and stroked like glass.
let font = CTFontCreateWithName("SFProRounded-Heavy" as CFString, 1000, nil)
let fallback = NSFont.systemFont(ofSize: 1000, weight: .heavy)
let useFont: CTFont = CTFontCopyFamilyName(font) as String == "SF Pro Rounded" ? font
    : (NSFont(descriptor: fallback.fontDescriptor.withDesign(.rounded) ?? fallback.fontDescriptor, size: 1000) ?? fallback) as CTFont
var glyph = CGGlyph(0)
var ch: UniChar = 0x61
CTFontGetGlyphsForCharacters(useFont, &ch, &glyph, 1)
let raw = CTFontCreatePathForGlyph(useFont, glyph, nil)!
let b = raw.boundingBoxOfPath
var move = CGAffineTransform(translationX: (S - b.width) / 2 - b.minX, y: (S - b.height) / 2 - b.minY - 10)
let glyphPath = raw.copy(using: &move)!

// Soft drop shadow under the glass.
ctx.saveGState()
ctx.setShadow(offset: CGSize(width: 0, height: -28), blur: 60, color: c(0, 0, 0, 0.55))
ctx.addPath(glyphPath); ctx.setFillColor(c(1, 1, 1, 0.10)); ctx.fillPath()
ctx.restoreGState()

// Glass body: translucent vertical gradient.
ctx.saveGState()
ctx.addPath(glyphPath); ctx.clip()
let body = variant == "tinted"
    ? CGGradient(colorsSpace: cs, colors: [c(1, 1, 1, 0.95), c(0.75, 0.75, 0.75, 0.9)] as CFArray, locations: [0, 1])!
    : CGGradient(colorsSpace: cs, colors: [c(1, 1, 1, 0.55), c(0.80, 0.86, 1.0, 0.22), c(0.70, 0.95, 1.0, 0.38)] as CFArray,
                 locations: [0, 0.55, 1])!
ctx.drawLinearGradient(body, start: CGPoint(x: 0, y: S), end: CGPoint(x: 0, y: 0), options: [])
// Specular sweep across the top.
let spec = CGGradient(colorsSpace: cs, colors: [c(1, 1, 1, 0.55), c(1, 1, 1, 0)] as CFArray, locations: [0, 1])!
ctx.drawRadialGradient(spec, startCenter: CGPoint(x: 380, y: 1000), startRadius: 0,
                       endCenter: CGPoint(x: 380, y: 1000), endRadius: 420, options: [])
// Inner rim light: a blurred stroke clipped inside the glyph.
ctx.setShadow(offset: .zero, blur: 18, color: c(1, 1, 1, 0.9))
ctx.addPath(glyphPath); ctx.setStrokeColor(c(1, 1, 1, 0.6)); ctx.setLineWidth(10); ctx.strokePath()
ctx.restoreGState()

// Crisp edge highlight.
ctx.addPath(glyphPath); ctx.setStrokeColor(c(1, 1, 1, 0.75)); ctx.setLineWidth(3); ctx.strokePath()

let img = ctx.makeImage()!
let rep = NSBitmapImageRep(cgImage: img)
try! rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: out))
print("wrote \(out)")
