import SwiftUI

/// Tiny glass capsule: "8.7 ms · 120 fps · AV1 · direct". Tap to expand per-stage p50/p95.
struct LatencyHUD: View {
    let stats: LatencyStats
    @State private var expanded = false

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 8) {
                Circle().fill(stats.direct ? .green : .orange).frame(width: 7, height: 7)
                Text(stats.summary).monospacedDigit()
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
                    }
                }
                .monospacedDigit()
            }
        }
        .font(.caption.weight(.medium))
        .padding(.horizontal, 14).padding(.vertical, 8)
        .glassEffect(.regular, in: .rect(cornerRadius: expanded ? 18 : 999))
        .onTapGesture { withAnimation(.snappy) { expanded.toggle() } }
        .accessibilityElement(children: .combine)
    }
}
