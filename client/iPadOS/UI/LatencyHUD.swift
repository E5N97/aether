import SwiftUI

/// Latency HUD: a small glass pill ("● 17.6 ms · 120 fps"); tap it to morph into the detail
/// panel. Stream latency counts host + network + decode, the usual way streaming overlays do,
/// so the figures compare with other streaming apps.
struct LatencyHUD: View {
    let stats: LatencyStats
    /// The pill's figures: 5-second averages, so they don't flicker.
    var glance = StreamSession.Glance()
    @Binding var expanded: Bool
    let namespace: Namespace.ID
    @Environment(\.horizontalSizeClass) private var sizeClass
    @Environment(\.verticalSizeClass) private var verticalSizeClass

    var body: some View {
        if expanded {
            panel
                .glassEffect(.regular, in: .rect(cornerRadius: 28))
                .glassEffectID("hud", in: namespace)
        } else {
            pill
                .glassEffect(.regular.interactive(), in: .capsule)
                .glassEffectID("hud", in: namespace)
        }
    }

    private func toggle() {
        withAnimation(.bouncy(duration: 0.45, extraBounce: 0.05)) { expanded.toggle() }
    }

    // MARK: pill

    private var pill: some View {
        Button(action: toggle) {
            HStack(spacing: 8) {
                RatingDot(rating: stats.rating, live: stats.hasVideo)
                if stats.hasVideo {
                    Text(ms(glance.ms))
                        .contentTransition(.numericText(value: glance.ms))
                    Text("·").foregroundStyle(.tertiary)
                    Text("\(Int(glance.fps.rounded())) fps")
                        .contentTransition(.numericText(value: glance.fps.rounded()))
                        .foregroundStyle(.secondary)
                    if stats.renderer == "Air Protocol" { AirBadge() }
                } else {
                    Text("Waiting for video…").foregroundStyle(.secondary)
                }
            }
            .font(.footnote.weight(.semibold))
            .monospacedDigit()
            .padding(.horizontal, 14).padding(.vertical, 8)
            .contentShape(.capsule)
            .animation(.smooth, value: glance)
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Latency \(ms(glance.ms)), \(Int(glance.fps.rounded())) frames per second, \(stats.rating.title)")
        .accessibilityHint("Shows details")
    }

    // MARK: panel

    private var panel: some View {
        VStack(alignment: .leading, spacing: 14) {
            header
            // All of it when it fits (iPad); scrolls on a sideways iPhone.
            ViewThatFits(in: .vertical) {
                details
                ScrollView { details }
                    .scrollIndicators(.hidden)
            }
        }
        .padding(18)
        .frame(width: panelWidth)
        .animation(.smooth, value: stats)
    }

    /// Sideways iPhone: short and wide, so the stages and the facts sit side by side.
    private var wide: Bool { verticalSizeClass == .compact }

    @ViewBuilder private var details: some View {
        if wide {
            HStack(alignment: .top, spacing: 22) {
                VStack(alignment: .leading, spacing: 12) {
                    stages
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                VStack(alignment: .leading, spacing: 12) {
                    facts
                    ratingRules
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        } else {
            VStack(alignment: .leading, spacing: 14) {
                stages
                Divider().opacity(0.5)
                facts
                ratingRules
            }
        }
    }

    private var panelWidth: CGFloat { wide ? 680 : (sizeClass == .compact ? 340 : 380) }

    private var header: some View {
        HStack(alignment: .firstTextBaseline) {
            VStack(alignment: .leading, spacing: 2) {
                Text("Stream latency")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)
                    .textCase(.uppercase)
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(number(stats.stream.avg))
                        .font(.system(.largeTitle, design: .rounded, weight: .semibold))
                        .contentTransition(.numericText(value: stats.stream.avg))
                    Text("ms").font(.title3.weight(.medium)).foregroundStyle(.secondary)
                }
                Text("host + network + decode")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Text("On glass \(ms(stats.total.avg)) · p95 \(ms(stats.total.p95)) (incl. display refresh)")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            .monospacedDigit()
            Spacer()
            VStack(alignment: .trailing, spacing: 10) {
                Button(action: toggle) {
                    Image(systemName: "xmark")
                        .font(.footnote.weight(.bold))
                        .frame(width: 30, height: 30)
                }
                .buttonStyle(.glass)
                .buttonBorderShape(.circle)
                .accessibilityLabel("Collapse statistics")
                RatingChip(rating: stats.rating)
            }
        }
    }

    private var stages: some View {
        Grid(alignment: .leading, horizontalSpacing: 12, verticalSpacing: wide ? 6 : 9) {
            GridRow {
                Text("")
                Text("avg").gridColumnAlignment(.trailing)
                Text("p95").gridColumnAlignment(.trailing)
            }
            .font(.caption2.weight(.semibold))
            .foregroundStyle(.tertiary)
            stage("Host processing", note: "Capture to encoded on the PC", stats.host)
            GridRow {
                label("Network (RTT)", note: "Round trip; one way is about half")
                Text(ms(stats.rttMs))
                Text("± \(number(stats.rttVarMs))").foregroundStyle(.secondary)
            }
            stage("Decode", note: "Hardware decode on this device", stats.decode)
            stage("Frame queue", note: "Decoded, waiting to be shown", stats.queue)
            // The video layer has no presented callback: say what the figure is instead.
            stage(stats.renderNote == nil ? "Render" : "Render (est.)",
                  note: stats.renderNote ?? "Until the frame is on screen (incl. refresh)", stats.render)
            GridRow {
                label("Frames lost", note: "Lost on the network and not rebuilt")
                Text("\(number(stats.lossPercent)) %").contentTransition(.numericText(value: stats.lossPercent))
                Text("\(stats.dropped) lost").foregroundStyle(.secondary).contentTransition(.numericText())
            }
        }
        .font(.subheadline)
        .monospacedDigit()
    }

    private func stage(_ name: String, note: String, _ f: LatencyStats.Figure) -> some View {
        GridRow {
            label(name, note: note)
            Text(ms(f.avg)).contentTransition(.numericText(value: f.avg))
            Text(ms(f.p95)).foregroundStyle(.secondary).contentTransition(.numericText(value: f.p95))
        }
    }

    private func label(_ name: String, note: String) -> some View {
        VStack(alignment: .leading, spacing: 1) {
            Text(name).fontWeight(.medium)
            Text(note).font(.caption2).foregroundStyle(.secondary).lineLimit(1).minimumScaleFactor(0.8)
        }
    }

    private var facts: some View {
        let columns = [GridItem(.flexible(), alignment: .topLeading), GridItem(.flexible(), alignment: .topLeading)]
        return LazyVGrid(columns: columns, alignment: .leading, spacing: 12) {
            fact("Stream", stats.width > 0 ? "\(stats.width)×\(stats.height) @ \(stats.refreshHz) Hz" : "—",
                 detail: stats.codec.isEmpty ? nil : stats.codec)
            fact("Frame rate", "\(Int(stats.fps.rounded())) fps",
                 detail: "network \(Int(stats.networkFps.rounded())) fps")
            fact("Bitrate", "\(stats.mbps.formatted(.number.precision(.fractionLength(1)))) Mbit/s", detail: nil)
            fact("Path", stats.path.isEmpty ? "—" : stats.path, detail: nil)
            fact("Renderer", stats.renderer.isEmpty ? "—" : stats.renderer,
                 detail: stats.renderer == "Air Protocol" ? "Hardware overlay, straight to the display" : "Display menu, next connection")
            fact("FEC", "\(stats.recovered) recovered", detail: "frames rebuilt from parity")
            fact("Audio buffer", ms(stats.audioBufferMs),
                 detail: stats.audioUnderruns == 1 ? "1 underrun" : "\(stats.audioUnderruns) underruns")
        }
    }

    private func fact(_ title: String, _ value: String, detail: String?) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title).font(.caption).foregroundStyle(.secondary)
            Text(value).font(.subheadline.weight(.semibold)).monospacedDigit()
                .contentTransition(.numericText())
                .lineLimit(1).minimumScaleFactor(0.8)
            if let detail { Text(detail).font(.caption2).foregroundStyle(.secondary).lineLimit(2) }
        }
        .accessibilityElement(children: .combine)
    }

    private var ratingRules: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text("Rating (stream latency, frames lost)")
                .font(.caption2.weight(.semibold))
                .foregroundStyle(.secondary)
            ForEach(LatencyStats.Rating.allCases, id: \.self) { r in
                HStack(spacing: 6) {
                    Circle().fill(r.color).frame(width: 6, height: 6)
                    Text(r.title).fontWeight(r == stats.rating ? .semibold : .regular)
                    Text(r.rule).foregroundStyle(.secondary)
                }
                .font(.caption2)
            }
            Text("A p95 over its limit lowers the rating by one level.")
                .font(.caption2)
                .foregroundStyle(.tertiary)
            if !wide {
                Text("Network figures from the QUIC round trip; one way is counted as half of it.")
                    .font(.caption2)
                    .foregroundStyle(.tertiary)
                    .padding(.top, 2)
            }
        }
        .padding(.top, 2)
    }

    private func number(_ v: Double) -> String { v.formatted(.number.precision(.fractionLength(1))) }
    private func ms(_ v: Double) -> String { number(v) + " ms" }
}

extension LatencyStats.Rating {
    var color: Color {
        switch self {
        case .excellent: .green
        case .good: .mint
        case .fair: .yellow
        case .poor: .orange
        }
    }
}

/// "Excellent" / "Good" / "Fair" / "Poor" in its colour.
struct RatingChip: View {
    let rating: LatencyStats.Rating
    var body: some View {
        Text(rating.title)
            .font(.caption.weight(.bold))
            .foregroundStyle(rating.color)
            .padding(.horizontal, 10).padding(.vertical, 4)
            .background(rating.color.opacity(0.18), in: .capsule)
            .contentTransition(.interpolate)
            .animation(.smooth, value: rating)
    }
}

private struct RatingDot: View {
    let rating: LatencyStats.Rating
    let live: Bool
    var body: some View {
        Circle()
            .fill(live ? rating.color : .gray)
            .frame(width: 8, height: 8)
            .shadow(color: live ? rating.color.opacity(0.7) : .clear, radius: 4)
            .animation(.smooth, value: rating)
    }
}

/// Marks the Air Protocol path (video straight to the display's hardware overlay): a small
/// shimmering tag in the pill.
struct AirBadge: View {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var shine = false

    var body: some View {
        HStack(spacing: 3) {
            Image(systemName: "wind")
            Text("AIR")
        }
        .font(.system(size: 10, weight: .heavy, design: .rounded))
        .tracking(0.6)
        .foregroundStyle(
            LinearGradient(colors: [.cyan, .white, .mint], startPoint: shine ? .leading : .trailing,
                           endPoint: shine ? .trailing : .leading))
        .padding(.horizontal, 6).padding(.vertical, 3)
        .background(.cyan.opacity(0.16), in: .capsule)
        .overlay(Capsule().strokeBorder(.cyan.opacity(0.35), lineWidth: 0.5))
        .onAppear {
            guard !reduceMotion else { return }
            withAnimation(.easeInOut(duration: 2.4).repeatForever(autoreverses: true)) { shine = true }
        }
        .accessibilityLabel("Air Protocol")
    }
}
