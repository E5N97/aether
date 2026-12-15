import SwiftUI

/// Tiny glass capsule: "5.9 ms · 120 fps · HEVC". Tap to expand per-stage p50/p95.
struct LatencyHUD: View {
    let stats: LatencyStats
    @State private var expanded = false

    private var tint: Color {
        switch stats.endToEnd {
        case 0: .gray
        case ..<10: .green
        case ..<16: .yellow
        default: .orange
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 8) {
                Circle().fill(tint).frame(width: 7, height: 7)
                Text(stats.summary).monospacedDigit().contentTransition(.numericText())
            }
            if expanded {
                Grid(alignment: .leading, horizontalSpacing: 16, verticalSpacing: 4) {
                    GridRow { Text("Stage"); Text("p50"); Text("p95") }.foregroundStyle(.secondary)
                    ForEach(stats.stages, id: \.name) { s in
                        GridRow {
                            Text(s.name)
                            Text(s.p50, format: .number.precision(.fractionLength(1)))
                            Text(s.p95, format: .number.precision(.fractionLength(1)))
                        }
                        .fontWeight(s.name == "Total" ? .semibold : .regular)
                    }
                }
                .monospacedDigit()
                Text("RTT \(stats.rttMs, format: .number.precision(.fractionLength(1))) ms")
                    .foregroundStyle(.secondary)
            }
        }
        .font(.caption.weight(.medium))
        .padding(.horizontal, 14).padding(.vertical, 8)
        .glassEffect(.regular, in: .rect(cornerRadius: expanded ? 18 : 999))
        .onTapGesture { withAnimation(.snappy) { expanded.toggle() } }
        .accessibilityElement(children: .combine)
    }
}
