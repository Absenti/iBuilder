import SwiftUI

/// What the app's ⚙︎ opens during a game, in place of the engine's own gear menu (`DM_MENU_BUTTON` is always off: `ChainRunner.bootNow`):
/// the game's settings (`GameSettingsCard`, the same card as the game sheet's), a way to apply them by restarting the game, and « Quitter ».
struct InGameSettingsSheet: View {
    let title: String
    let gameID: String?
    /// « Appliquer et relancer »: offered when the game can be booted again by itself (`PlayerView.canOfferApplyAndQuit`)
    let canApplyAndRestart: Bool
    let onApplyAndRestart: () -> Void
    let onQuit: () -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var tick = 0

    var body: some View {
        let palette = CoverPalette.forItem(name: title, iconData: nil)
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Réglages").font(Theme.display(24, .bold)).foregroundStyle(Theme.text)
                        Text(verbatim: title).font(Theme.body(13)).foregroundStyle(Theme.muted).lineLimit(1)
                    }
                    Spacer()
                    Button("Fermer") { dismiss() }
                        .foregroundStyle(palette.bright)
                        .accessibilityIdentifier("ingame-settings-close")
                }
                if let id = gameID, !id.isEmpty {
                    GameSettingsCard(id: id, refresh: $tick)
                } else {
                    Text("Ce jeu n'a pas d'identifiant de titre : ses réglages ne peuvent pas être enregistrés.")
                        .font(Theme.body(12)).foregroundStyle(Theme.warn)
                }
                VStack(spacing: 10) {
                    if canApplyAndRestart {
                        CapsuleButton(title: "Appliquer et relancer le jeu", symbol: "arrow.clockwise", kind: .secondary, height: 46, font: 15) {
                            dismiss()
                            onApplyAndRestart()
                        }
                        .accessibilityIdentifier("ingame-settings-apply-restart")
                    }
                    CapsuleButton(title: "Quitter le jeu", symbol: "xmark.circle", kind: .destructive, height: 46, font: 15) {
                        dismiss()
                        onQuit()
                    }
                    .accessibilityIdentifier("ingame-settings-quit")
                }
                .padding(.top, 4)
            }
            .padding(Theme.inset)
        }
        .scrollDismissesKeyboard(.immediately)
        .background(Theme.sheet.ignoresSafeArea())
        .preferredColorScheme(.dark)
        .environment(\.gameAccent, palette.bright)
        .environment(\.gameOnAccent, palette.onAccent)
    }
}

extension Notification.Name {
    /// The TV cover's ⚙︎ (External/GameScreen.swift) asks the player to open `InGameSettingsSheet`.
    static let openInGameSettings = Notification.Name("iBuilderOpenInGameSettings")
}
