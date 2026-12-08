import SwiftUI

/// Réglages › Diagnostics › Pourquoi ?: the last decisions the core took (which engine, what a launch did, how the previous game ended), from
/// `Documents/gameapp.decisions.tsv`, in words (`DecisionJournalLogic`).  The same file goes, scrubbed, into « Partager les journaux ».
struct WhyView: View {
    @State private var entries: [DecisionJournalLogic.Entry]?
    @State private var showRaw = false

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                Text("Pourquoi ?").font(Theme.display(28, .bold)).foregroundStyle(Theme.text)
                Text("Les dernières décisions de l'app : quel moteur, ce qu'a fait un lancement, comment s'est finie la partie précédente.")
                    .font(Theme.body(12)).foregroundStyle(Theme.dim)
                if let entries {
                    if entries.isEmpty {
                        Text("Aucune décision enregistrée pour l'instant.").font(Theme.body(13)).foregroundStyle(Theme.muted)
                    } else {
                        Toggle("Afficher les faits bruts", isOn: $showRaw).font(Theme.body(13)).tint(Theme.accent)
                        ForEach(entries) { e in
                            let x = DecisionJournalLogic.explain(e)
                            Theme.card(VStack(alignment: .leading, spacing: 4) {
                                HStack {
                                    Text(verbatim: x.title).font(Theme.body(14, .semibold)).foregroundStyle(Theme.text)
                                    Spacer()
                                    Text(e.at, format: .dateTime.day().month().hour().minute()).font(Theme.body(11)).foregroundStyle(Theme.dim)
                                }
                                Text(verbatim: x.detail).font(Theme.body(13)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                                if showRaw {
                                    Text(verbatim: "\(e.kind) · \(DecisionJournalLogic.raw(e))").font(.system(size: 11, design: .monospaced))
                                        .foregroundStyle(Theme.dim).textSelection(.enabled)
                                }
                            }.frame(maxWidth: .infinity, alignment: .leading))
                        }
                    }
                } else {
                    ProgressView().frame(maxWidth: .infinity)
                }
            }
            .padding(Theme.inset)
        }
        .background(Theme.ground.ignoresSafeArea())
        .onAppear { load() }
    }

    private func load() {
        let docs = Engine.documents
        Task.detached(priority: .userInitiated) {
            let text = DecisionJournalLogic.files(in: docs).compactMap { try? String(contentsOf: $0, encoding: .utf8) }.joined(separator: "\n")
            let recent = DecisionJournalLogic.recent(DecisionJournalLogic.parse(text), limit: 60)
            await MainActor.run { entries = recent }
        }
    }
}
