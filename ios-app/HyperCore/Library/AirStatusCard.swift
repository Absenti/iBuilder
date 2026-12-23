import SwiftUI

/// Displays this device's real AIR (`.metallib`) vs `.metal` fallback ratio from the game's installed `pack.txt`.
/// Never presents Mac benchmark figures as iPhone figures.
struct AirStatusCard: View {
    let titleID: String
    let flags: UInt32

    @Environment(\.gameAccent) private var accent
    @State private var stats = ShaderDeltaSyncLogic.AirPackStats(state: .noPack)

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Label("Shaders natifs (AIR)", systemImage: "cpu")
                    .font(Theme.display(14, .semibold))
                    .foregroundStyle(Theme.text)
                Spacer(minLength: 6)
                if let pct = stats.metallibSharePercent {
                    Text(String(format: "%.1f %%", locale: .current, pct))
                        .font(Theme.display(13, .bold))
                        .foregroundStyle(accent)
                }
            }

            switch stats.state {
            case .noPack:
                Text("Aucun pack de shaders installé sur cet appareil pour ce jeu.")
                    .font(Theme.body(12))
                    .foregroundStyle(Theme.muted)
                    .fixedSize(horizontal: false, vertical: true)

            case .mslOnly(let total):
                Text("Compilé en source Metal (.metal) sur cet appareil (\(total) shaders). Active « Compilateur AIR automatique » dans Réglages, puis reconstruis le jeu, pour mesurer la part .metallib locale.")
                    .font(Theme.body(12))
                    .foregroundStyle(Theme.muted)
                    .fixedSize(horizontal: false, vertical: true)

            case .airEnabledNoBreakdown(let total, let fp):
                Text("Émission AIR active (\(total) shaders), mais ce pack ne détaille pas encore la répartition .metallib / .metal.")
                    .font(Theme.body(12))
                    .foregroundStyle(Theme.muted)
                    .fixedSize(horizontal: false, vertical: true)
                if let fp, !fp.isEmpty {
                    Text("Compilateur AIR : \(fp)")
                        .font(.system(size: 10, design: .monospaced))
                        .foregroundStyle(Theme.dim)
                }

            case .airMeasured(let metallib, let fallback, let fp, let topReasons):
                let total = max(1, metallib + fallback)
                let fraction = Double(metallib) / Double(total)
                GeometryReader { geo in
                    ZStack(alignment: .leading) {
                        Capsule().fill(Theme.raised)
                        Capsule()
                            .fill(accent)
                            .frame(width: max(4, geo.size.width * fraction))
                    }
                }
                .frame(height: 8)
                .accessibilityLabel(Text("Part de shaders AIR compilés nativement"))
                .accessibilityValue(Text("\(metallib) en .metallib sur \(metallib + fallback)"))

                HStack {
                    Text("\(metallib) .metallib")
                        .font(Theme.body(12, .semibold))
                        .foregroundStyle(Theme.text)
                    Spacer()
                    Text("\(fallback) repli .metal")
                        .font(Theme.body(12))
                        .foregroundStyle(Theme.muted)
                }

                if let topReasons, !topReasons.isEmpty {
                    Text("Causes de repli : \(topReasons)")
                        .font(Theme.body(11))
                        .foregroundStyle(Theme.dim)
                        .fixedSize(horizontal: false, vertical: true)
                }
                if let fp, !fp.isEmpty {
                    Text("Compilateur AIR : \(fp)")
                        .font(.system(size: 10, design: .monospaced))
                        .foregroundStyle(Theme.dim)
                }
            }

            Text("Chiffres mesurés uniquement sur cet \(DeviceCompat.deviceWord) (aucune estimation Mac).")
                .font(Theme.body(10))
                .foregroundStyle(Theme.dim)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous)
                .fill(Theme.surface)
                .overlay(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).strokeBorder(Theme.line))
        )
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("air-status-card")
        .onAppear { reload() }
    }

    private func reload() {
        let tid = titleID.uppercased()
        guard ShaderPackNames.isTitleID(tid) else {
            stats = ShaderDeltaSyncLogic.AirPackStats(state: .noPack)
            return
        }
        let profile = Engine.cacheDir(word: flags)
        let candidates = [
            Engine.documents.appendingPathComponent("shaders/\(profile)/\(tid)/pack.txt"),
            Engine.documents.appendingPathComponent("shaders/\(tid)/pack.txt"),
        ]
        for url in candidates {
            if let text = try? String(contentsOf: url, encoding: .utf8) {
                stats = ShaderDeltaSyncLogic.parseAirStats(packTxt: text)
                return
            }
        }
        stats = ShaderDeltaSyncLogic.AirPackStats(state: .noPack)
    }
}
