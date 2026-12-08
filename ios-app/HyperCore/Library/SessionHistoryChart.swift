import SwiftUI

/// Style H "Historique dernière session" card: dual-line FPS (cyan) vs Thermal (green/amber/coral)
/// timeline chart, 4 metric pills, and a 1-tap "Réduire la chauffe" smart action.
struct SessionHistoryChartCard: View {
    let record: SessionRecord?
    let accent: Color
    let onReduceHeat: (() -> Void)?

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Text("Historique dernière session")
                    .font(Theme.display(16, .semibold))
                    .foregroundStyle(Theme.text)
                Spacer()
                if let record {
                    HStack(spacing: 10) {
                        legendDot(color: accent, label: "i/s")
                        legendDot(color: thermalColor(raw: record.peakThermalRaw), label: "Thermique")
                    }
                }
            }

            if let record, record.points.count >= 2 {
                chart(record: record)
                    .frame(height: 112)
                metricsRow(record: record)
            } else if let record {
                metricsRow(record: record)
            } else {
                HStack(spacing: 10) {
                    Image(systemName: "waveform.path.ecg")
                        .font(.system(size: 18))
                        .foregroundStyle(accent)
                    Text("Lancez une partie pour enregistrer la courbe FPS et thermique.")
                        .font(Theme.body(13))
                        .foregroundStyle(Theme.muted)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .padding(.vertical, 8)
            }

            if let onReduceHeat {
                Button(action: onReduceHeat) {
                    HStack(spacing: 8) {
                        Image(systemName: "snowflake")
                            .font(.system(size: 13, weight: .semibold))
                        Text("Réduire la chauffe")
                            .font(Theme.body(14, .semibold))
                    }
                    .foregroundStyle(Theme.warn)
                    .frame(maxWidth: .infinity)
                    .frame(height: 40)
                    .background(
                        RoundedRectangle(cornerRadius: 12, style: .continuous)
                            .fill(Theme.warn.opacity(0.14))
                            .overlay(
                                RoundedRectangle(cornerRadius: 12, style: .continuous)
                                    .strokeBorder(Theme.warn.opacity(0.35), lineWidth: 1)
                            )
                    )
                }
                .buttonStyle(.plain)
            }
        }
        .padding(16)
        .background(
            RoundedRectangle(cornerRadius: 20, style: .continuous)
                .fill(Theme.surface)
                .overlay(RoundedRectangle(cornerRadius: 20, style: .continuous).strokeBorder(Theme.line))
        )
    }

    private func legendDot(color: Color, label: LocalizedStringKey) -> some View {
        HStack(spacing: 5) {
            Circle().fill(color).frame(width: 7, height: 7)
            Text(label).font(Theme.body(11, .medium)).foregroundStyle(Theme.muted)
        }
    }

    private func chart(record: SessionRecord) -> some View {
        let pts = record.points
        let maxFps = max(60.0, (pts.map(\.fps).max() ?? 60.0) * 1.1)
        let peakColor = thermalColor(raw: record.peakThermalRaw)

        return VStack(spacing: 4) {
            Canvas { ctx, size in
                let w = size.width
                let h = size.height
                guard pts.count >= 2, w > 10, h > 10 else { return }

                // Subtle horizontal grid lines
                for frac in [0.25, 0.5, 0.75] {
                    let y = h * frac
                    var grid = Path()
                    grid.move(to: CGPoint(x: 0, y: y))
                    grid.addLine(to: CGPoint(x: w, y: y))
                    ctx.stroke(grid, with: .color(.white.opacity(0.06)), lineWidth: 1)
                }

                func buildPath(_ valueAt: (SessionPoint) -> Double) -> Path {
                    var p = Path()
                    for (idx, pt) in pts.enumerated() {
                        let x = w * Double(idx) / Double(pts.count - 1)
                        let v = max(0, min(1, valueAt(pt)))
                        let y = h - (v * (h - 10) + 5)
                        if idx == 0 { p.move(to: CGPoint(x: x, y: y)) }
                        else { p.addLine(to: CGPoint(x: x, y: y)) }
                    }
                    return p
                }

                // Thermal curve (0..3 mapped smoothly)
                let thermPath = buildPath { Double($0.thermalRaw) / 3.0 }
                var thermFill = thermPath
                thermFill.addLine(to: CGPoint(x: w, y: h))
                thermFill.addLine(to: CGPoint(x: 0, y: h))
                thermFill.closeSubpath()
                ctx.fill(
                    thermFill,
                    with: .linearGradient(
                        Gradient(colors: [peakColor.opacity(0.24), peakColor.opacity(0.01)]),
                        startPoint: .zero,
                        endPoint: CGPoint(x: 0, y: h)
                    )
                )
                ctx.stroke(thermPath, with: .color(peakColor), style: StrokeStyle(lineWidth: 2, lineCap: .round, lineJoin: .round))

                // FPS curve
                let fpsPath = buildPath { $0.fps / maxFps }
                ctx.stroke(fpsPath, with: .color(accent), style: StrokeStyle(lineWidth: 2.2, lineCap: .round, lineJoin: .round))
            }

            HStack {
                Text("0m").font(Theme.body(10)).foregroundStyle(Theme.dim)
                Spacer()
                let mins = max(1, record.durationSec / 60)
                Text("\(mins)m").font(Theme.body(10)).foregroundStyle(Theme.dim)
            }
        }
    }

    private func metricsRow(record: SessionRecord) -> some View {
        HStack(spacing: 8) {
            metricPill(
                title: "FPS",
                value: record.avgFps > 0 ? String(format: "%.1f", record.avgFps) : "—",
                tint: accent
            )
            metricPill(
                title: "GPU",
                value: record.avgGpuMs.map { String(format: "%.1f ms", $0) } ?? "—",
                tint: Theme.ok
            )
            metricPill(
                title: "Thermique",
                value: record.thermalDisplayLabel,
                tint: thermalColor(raw: record.peakThermalRaw)
            )
            metricPill(
                title: "RAM",
                value: record.peakMemMB > 0 ? String(format: "%.1f Go", Double(record.peakMemMB) / 1024.0) : "—",
                tint: Theme.text
            )
        }
    }

    private func metricPill(title: LocalizedStringKey, value: String, tint: Color) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title)
                .font(Theme.body(10, .semibold))
                .foregroundStyle(Theme.dim)
            Text(value)
                .font(Theme.display(12, .bold))
                .foregroundStyle(tint)
                .lineLimit(1)
                .minimumScaleFactor(0.7)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
        .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Theme.ground))
    }

    private func thermalColor(raw: Int) -> Color {
        switch raw {
        case 0: return Theme.ok
        case 1: return Theme.accent
        case 2: return Theme.warn
        default: return Theme.error
        }
    }
}
