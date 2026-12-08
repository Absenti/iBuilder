import SwiftUI
import UIKit

/// Réglages › Diagnostics › Labo moteur: what the engine the next game uses exports, read from its file (no game launched), and which setting
/// changes during a game, at the next launch, or not at all with it.  The text is the one to copy into a bug report.
struct EngineLabView: View {
    @State private var report: String?
    @State private var failed = false
    @State private var copied = false

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                Text("Labo moteur").font(Theme.display(28, .bold)).foregroundStyle(Theme.text)
                Text("Ce que le moteur exporte, lu dans son fichier sans le lancer. « Exportée » veut dire présente dans ce moteur, pas qu'elle fonctionne.")
                    .font(Theme.body(12)).foregroundStyle(Theme.dim)
                if let report {
                    Theme.card(Text(verbatim: report).font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.text)
                        .textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading))
                    CapsuleButton(title: copied ? "Copié" : "Copier le rapport", symbol: copied ? "checkmark" : "doc.on.doc", height: 48, font: 15) {
                        UIPasteboard.general.string = report
                        copied = true
                    }
                } else if failed {
                    Text("Le moteur n'a pas pu être examiné ; la raison est dans les logs.").font(Theme.body(13)).foregroundStyle(Theme.warn)
                } else {
                    ProgressView().frame(maxWidth: .infinity)
                }
            }
            .padding(Theme.inset)
        }
        .background(Theme.ground.ignoresSafeArea())
        .onAppear {
            HostSurfaceProbe.refresh { rows, path in
                guard let rows else { failed = true; return }
                report = HostCapabilities.reportText(rows, engine: HostSurfaceProbe.engineName(path: path),
                                                     appVersion: HostSurfaceProbe.appVersion, device: DeviceCompat.hardwareModel())
            }
        }
    }
}
