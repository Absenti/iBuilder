import SwiftUI

/// Réglages › Moteur de Build: the games' seed lists (`SeedLists`), one downloaded when its game needs it, or all of them to play offline.  Their room is also a line of Stockage.
struct SeedListsRow: View {
    static let caption: LocalizedStringKey = "La liste d'un jeu prépare ses shaders pour le premier lancement. L'app la télécharge sur GitHub quand il en a besoin, sans envoyer le nom ni l'identifiant du jeu. Mais la partie du fichier demandée correspond à ce jeu : GitHub peut donc le reconnaître. Tout télécharger sert à jouer hors ligne."
    @ObservedObject private var lists = SeedLists.shared

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                Text(lists.status.bytes > 0 ? "Listes de départ : \(byteText(lists.status.bytes))" : "Listes de départ").font(Theme.display(16, .medium)).foregroundStyle(Theme.text)
                Text(Self.caption).font(Theme.body(12)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
            }
            if lists.allRunning {
                HStack(spacing: 12) {
                    ProgressView(value: lists.allWanted > 0 ? min(1, Double(lists.allDone) / Double(lists.allWanted)) : 0)
                        .tint(Theme.accent)
                        .accessibilityLabel("Listes de départ")
                    Text(verbatim: "\(byteText(lists.allDone)) / \(byteText(lists.allWanted))").font(Theme.body(12)).foregroundStyle(Theme.muted).monospacedDigit()
                    button("Arrêter") { lists.stopAll() }
                }
            } else if lists.status.total > 0, lists.status.here >= lists.status.total {
                Label("Toutes les listes sont là : tu peux construire et jouer hors ligne.", systemImage: "checkmark.circle.fill")
                    .font(Theme.body(12)).foregroundStyle(Theme.ok).fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("seed-lists-whole")
            } else {
                button("Tout télécharger (\(byteText(lists.status.allBytes)))") { lists.downloadAll() }
                    .accessibilityIdentifier("seed-lists-all")
                if let why = lists.allFailure, let text = Self.text(why) {
                    Text(text).font(Theme.body(12)).foregroundStyle(Theme.warn).fixedSize(horizontal: false, vertical: true)
                        .accessibilityIdentifier("seed-lists-failure")
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 16).padding(.vertical, 12)
        .onAppear { lists.reload() }
    }

    private func button(_ title: LocalizedStringKey, _ action: @escaping () -> Void) -> some View {
        Button(title, action: action)
            .font(Theme.body(14, .medium)).foregroundStyle(Theme.text)
            .padding(.horizontal, 14).frame(minHeight: 32).background(Capsule().fill(Theme.raised))
    }

    private static func text(_ why: SeedListsLogic.Failure) -> String? {
        switch why {
        case .stopped: return nil
        case .offline: return String(localized: "Pas de réseau, ou le serveur ne répond pas. Ce qui est arrivé est gardé : réessaie plus tard.")
        case .notPublished: return String(localized: "Les listes ne sont pas encore publiées : réessaie plus tard.")
        case .noRoom: return String(localized: "Pas assez de place : libère de l'espace, puis réessaie.")
        default: return String(localized: "Le serveur n'a pas envoyé les listes attendues. Ce qui est arrivé est gardé : réessaie plus tard.")
        }
    }
}
