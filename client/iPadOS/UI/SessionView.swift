import SwiftUI

/// Full-bleed remote desktop. The only chrome is the glass Orb, which morphs into the Control Bar.
struct SessionView: View {
    let host: Host
    @Environment(\.dismiss) private var dismiss
    @Namespace private var glass
    @State private var expanded = false
    @State private var showHUD = true
    @State private var inputMode: InputMode = .trackpad
    @State private var stats = LatencyStats.preview

    enum InputMode: String, CaseIterable, Identifiable {
        case trackpad = "Trackpad", touch = "Touch", pencil = "Pencil"
        var id: Self { self }
        var symbol: String {
            switch self {
            case .trackpad: "rectangle.and.hand.point.up.left"
            case .touch: "hand.tap"
            case .pencil: "applepencil"
            }
        }
    }

    var body: some View {
        ZStack(alignment: .topTrailing) {
            StreamView()
                .ignoresSafeArea()

            GlassEffectContainer(spacing: 12) {
                VStack(alignment: .trailing, spacing: 12) {
                    if expanded { controlBar } else { orb }
                    if showHUD { LatencyHUD(stats: stats) }
                }
            }
            .padding(20)
        }
        .persistentSystemOverlays(.hidden)
        .statusBarHidden()
        .background(.black)
    }

    private var orb: some View {
        Button { withAnimation(.bouncy) { expanded = true } } label: {
            Image(systemName: "circle.grid.2x2")
                .font(.title3)
                .frame(width: 48, height: 48)
        }
        .buttonStyle(.plain)
        .glassEffect(.regular.interactive(), in: .circle)
        .glassEffectID("controls", in: glass)
        .keyboardShortcut(.escape, modifiers: .command)   // escape chord: ⌘⎋
    }

    private var controlBar: some View {
        HStack(spacing: 6) {
            Menu { Text("Display 1 — 2752×2064 @ 120") } label: { Label("Display", systemImage: "display") }

            Picker("Input", selection: $inputMode) {
                ForEach(InputMode.allCases) { Label($0.rawValue, systemImage: $0.symbol).tag($0) }
            }
            .pickerStyle(.segmented)
            .frame(width: 220)

            Button("Keyboard", systemImage: "keyboard") {}
            Button("Clipboard", systemImage: "doc.on.clipboard") {}
            Button("HUD", systemImage: "gauge.with.dots.needle.67percent") { withAnimation(.snappy) { showHUD.toggle() } }
            Divider().frame(height: 24)
            Button("Disconnect", systemImage: "xmark", role: .destructive) { dismiss() }
            Button("Collapse", systemImage: "chevron.up") { withAnimation(.bouncy) { expanded = false } }
        }
        .labelStyle(.iconOnly)
        .font(.title3)
        .buttonStyle(.borderless)
        .padding(.horizontal, 14).padding(.vertical, 8)
        .glassEffect(.regular, in: .capsule)
        .glassEffectID("controls", in: glass)
        .keyboardShortcut(.escape, modifiers: .command)
    }
}

#Preview { SessionView(host: HostLibrary.preview.hosts[0]) }
