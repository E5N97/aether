import SwiftUI
import UIKit

/// What this device is called in user-facing text ("iPad" / "iPhone").
enum Device {
    @MainActor static var isPhone: Bool { UIDevice.current.userInterfaceIdiom == .phone }
    /// "iPad" or "iPhone", for strings such as "Match iPhone".
    @MainActor static var noun: String { isPhone ? "iPhone" : "iPad" }
}

/// Colours of one host, derived from its id so each card keeps its own hue.
struct HostPalette: Equatable {
    let base: Color
    let mesh: [Color]

    init(seed: String, offline: Bool = false) {
        // FNV-1a: stable across launches (unlike `hashValue`).
        var h: UInt64 = 0xcbf2_9ce4_8422_2325
        for b in seed.utf8 { h = (h ^ UInt64(b)) &* 0x100_0000_01b3 }
        let hue = Double(h % 360) / 360
        let sat = offline ? 0.08 : 0.62
        func c(_ dh: Double, _ s: Double, _ b: Double) -> Color {
            Color(hue: (hue + dh + 1).truncatingRemainder(dividingBy: 1), saturation: sat * s, brightness: b)
        }
        base = c(0, 1, 0.78)
        mesh = [
            c(-0.06, 0.9, 0.95), c(0.00, 1.0, 0.85), c(0.08, 0.8, 0.95),
            c(0.04, 1.0, 0.55), c(0.12, 0.7, 0.78), c(-0.04, 1.0, 0.62),
            c(0.10, 1.0, 0.32), c(0.02, 1.0, 0.42), c(0.16, 0.9, 0.36),
        ]
    }
}

/// Soft mesh gradient in a host's colours. Drifts slowly unless Reduce Motion is on.
struct HostMesh: View {
    let palette: HostPalette
    var animated = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        if animated && !reduceMotion {
            TimelineView(.animation(minimumInterval: 1 / 30)) { t in
                mesh(phase: t.date.timeIntervalSinceReferenceDate)
            }
        } else {
            mesh(phase: 0)
        }
    }

    private func mesh(phase: Double) -> some View {
        let a = Float(sin(phase * 0.35)) * 0.12, b = Float(cos(phase * 0.27)) * 0.12
        return MeshGradient(width: 3, height: 3, points: [
            [0, 0], [0.5, 0], [1, 0],
            [0, 0.5 + b], [0.5 + a, 0.5 - b], [1, 0.5 + a],
            [0, 1], [0.5 - a, 1], [1, 1],
        ], colors: palette.mesh, smoothsColors: true)
    }
}

/// Backdrop for the library: a quiet, slowly drifting wash of colour behind the glass.
struct LibraryBackdrop: View {
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        ZStack {
            Color(uiColor: .systemBackground)
            if reduceMotion {
                mesh(0)
            } else {
                TimelineView(.animation(minimumInterval: 1 / 20)) { t in mesh(t.date.timeIntervalSinceReferenceDate) }
            }
        }
        .ignoresSafeArea()
        .accessibilityHidden(true)
    }

    private func mesh(_ t: Double) -> some View {
        let dark = scheme == .dark
        let a = Float(sin(t * 0.12)) * 0.15, b = Float(cos(t * 0.09)) * 0.15
        let clear = dark ? Color.black : Color.white
        let colors: [Color] = dark
            ? [.indigo.opacity(0.55), .black, .teal.opacity(0.35),
               .black, .purple.opacity(0.22), .black,
               .blue.opacity(0.28), .black, .black]
            : [.indigo.opacity(0.22), clear, .teal.opacity(0.18),
               clear, .purple.opacity(0.10), clear,
               .blue.opacity(0.14), clear, .mint.opacity(0.10)]
        return MeshGradient(width: 3, height: 3, points: [
            [0, 0], [0.5 + a, 0], [1, 0],
            [0, 0.5 - b], [0.5 + b, 0.5 + a], [1, 0.5 + b],
            [0, 1], [0.5 - a, 1], [1, 1],
        ], colors: colors)
    }
}

/// "2.3 ms" / "14 ms": one decimal below 10.
func formatMs(_ ms: Double) -> String {
    ms < 10 ? ms.formatted(.number.precision(.fractionLength(1))) + " ms"
            : ms.formatted(.number.precision(.fractionLength(0))) + " ms"
}

/// UIViews behind host cards, so the session can zoom out of the card that launched it.
@MainActor
final class ZoomSources {
    static let shared = ZoomSources()
    private var views: [String: WeakView] = [:]
    private final class WeakView { weak var view: UIView?; init(_ v: UIView) { view = v } }

    func register(_ view: UIView, for id: String) { views[id] = WeakView(view) }
    func view(for id: String) -> UIView? {
        guard let v = views[id]?.view, v.window != nil else { return nil }
        return v
    }
}

/// Invisible view that marks a zoom source (place it as a card's background).
struct ZoomSourceAnchor: UIViewRepresentable {
    let id: String
    func makeUIView(context: Context) -> UIView {
        let v = UIView()
        v.isUserInteractionEnabled = false
        v.backgroundColor = .clear
        ZoomSources.shared.register(v, for: id)
        return v
    }
    func updateUIView(_ v: UIView, context: Context) { ZoomSources.shared.register(v, for: id) }
}
