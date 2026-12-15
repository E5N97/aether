import SwiftUI

/// Full-bleed remote desktop. The only chrome is the glass Orb, which morphs into the Control Bar.
struct SessionView: View {
    @State private var session: StreamSession
    /// Close the session (the library dismisses the full-screen controller).
    private func dismiss() { SessionCenter.shared.disconnectRequest += 1 }
    @Environment(\.scenePhase) private var scenePhase
    @Namespace private var glass
    @State private var expanded = false
    @State private var center = SessionCenter.shared
    private var showHUD: Bool { center.showHUD }
    @State private var inputMode: InputMode = .trackpad

    init(host: Host, address: String? = nil) { _session = State(initialValue: StreamSession(host: host, address: address)) }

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
            StreamView(pipeline: session.pipeline, swapCommandControl: session.host.swapCommandControl,
                       capturePointer: center.capturePointer,
                       onRenderer: { session.pipeline.attach($0) }, onPresented: session.onPresented)
                .ignoresSafeArea()

            GlassEffectContainer(spacing: 12) {
                VStack(alignment: .trailing, spacing: 12) {
                    if expanded { controlBar } else { orb }
                    if showHUD, session.phase == .streaming { LatencyHUD(stats: session.stats) }
                }
            }
            .padding(20)

            statusOverlay
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .persistentSystemOverlays(.hidden)
        .statusBarHidden()
        .background(.black)
        .peripheralBubbles()
        .onAppear {
            center.session = session
            session.start()
        }
        .onDisappear {
            if center.session === session { center.session = nil }
            session.stop()
        }
        .onChange(of: scenePhase) { old, new in
            if new == .active, old != .active { session.pipeline.resumeAfterBackground() }
        }
    }

    @ViewBuilder private var statusOverlay: some View {
        switch session.phase {
        case .connecting:
            HStack(spacing: 12) {
                ProgressView()
                Text("Connecting to \(session.host.name)…")
            }
            .font(.headline)
            .padding(.horizontal, 22).padding(.vertical, 14)
            .glassEffect(.regular, in: .capsule)
            .transition(.blurReplace)
        case .failed(let reason):
            VStack(spacing: 14) {
                Image(systemName: "wifi.exclamationmark").font(.largeTitle).foregroundStyle(.orange)
                Text("Couldn't reach \(session.host.name)").font(.title3.weight(.semibold))
                Text(reason).font(.callout).foregroundStyle(.secondary).multilineTextAlignment(.center)
                    .lineLimit(4)
                HStack(spacing: 12) {
                    Button("Close") { dismiss() }.buttonStyle(.glass)
                    Button("Try Again") { session.retry() }.buttonStyle(.glassProminent)
                }
                .padding(.top, 4)
            }
            .padding(28)
            .frame(maxWidth: 420)
            .glassEffect(.regular, in: .rect(cornerRadius: 28))
            .transition(.blurReplace)
        case .streaming, .ended:
            EmptyView()
        }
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
            Menu {
                Text(session.videoLabel.isEmpty ? "Display 1" : session.videoLabel)
                Text("via \(session.address)")
                if !session.fingerprint.isEmpty {
                    Text("Host key \(session.fingerprint.prefix(16))…")
                }
            } label: { Label("Display", systemImage: "display") }

            Picker("Input", selection: $inputMode) {
                ForEach(InputMode.allCases) { Label($0.rawValue, systemImage: $0.symbol).tag($0) }
            }
            .pickerStyle(.segmented)
            .frame(width: 220)

            Button("Keyboard", systemImage: "keyboard") {}
            Button("Clipboard", systemImage: "doc.on.clipboard") {}
            Button("HUD", systemImage: "gauge.with.dots.needle.67percent") { withAnimation(.snappy) { center.showHUD.toggle() } }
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
