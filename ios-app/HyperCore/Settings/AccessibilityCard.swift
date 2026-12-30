import SwiftUI

/// Settings card for Point 9 (Accessibilité):
/// - One-handed mode and hold-to-toggle for physical controllers (`GCController`): in the game (`AccessibilityLogic.engineEnv`) and its menu.
/// - Reduced motion option for in-game overlays.
/// - What they do not reach: the touch pad (`dm_front_pad_*`).
struct AccessibilityCard: View {
    @State private var prefs = Self.loadPrefs()

    var body: some View {
        Theme.card(
            VStack(alignment: .leading, spacing: 12) {
                SectionHeader(title: "Accessibilité")
                    .accessibilityAddTraits(.isHeader)

                VStack(alignment: .leading, spacing: 6) {
                    Text("Mode une main (manette physique)")
                        .font(Theme.body(13, .semibold))
                        .foregroundStyle(Theme.text)
                    Picker("Mode une main", selection: Binding(
                        get: { prefs.oneHandedMode },
                        set: { mode in
                            prefs.oneHandedMode = mode
                            save()
                        }
                    )) {
                        Text("Désactivé").tag(AccessibilityLogic.OneHandedMode.off)
                        Text("Main gauche").tag(AccessibilityLogic.OneHandedMode.leftHand)
                        Text("Main droite").tag(AccessibilityLogic.OneHandedMode.rightHand)
                    }
                    .pickerStyle(.segmented)
                    .accessibilityLabel(Text("Mode une main pour manette physique"))
                    Text("Main gauche : L2 envoie R1. Main droite : R2 envoie L1.")
                        .font(Theme.body(11))
                        .foregroundStyle(Theme.muted)
                        .fixedSize(horizontal: false, vertical: true)
                }

                Divider().overlay(Theme.line)

                VStack(alignment: .leading, spacing: 6) {
                    Text("Appui maintenu → interrupteur (manette physique)")
                        .font(Theme.body(13, .semibold))
                        .foregroundStyle(Theme.text)
                    Text("Une pression active le bouton jusqu'à la pression suivante.")
                        .font(Theme.body(11))
                        .foregroundStyle(Theme.muted)
                        .fixedSize(horizontal: false, vertical: true)

                    LazyVGrid(columns: [GridItem(.adaptive(minimum: 56), spacing: 6)], spacing: 6) {
                        ForEach(AccessibilityLogic.PhysicalButton.allCases) { btn in
                            let on = prefs.holdToToggle.contains(btn)
                            Button {
                                if on {
                                    prefs.holdToToggle.remove(btn)
                                } else {
                                    prefs.holdToToggle.insert(btn)
                                }
                                save()
                            } label: {
                                Text(verbatim: btn.rawValue)
                                    .font(Theme.display(12, .bold))
                                    .foregroundStyle(on ? Theme.onAccent : Theme.text)
                                    .frame(maxWidth: .infinity)
                                    .frame(height: 30)
                                    .background(Capsule().fill(on ? Theme.accent : Theme.raised))
                            }
                            .buttonStyle(.plain)
                            .accessibilityLabel(Text("Bouton \(btn.rawValue) en mode interrupteur"))
                            .accessibilityValue(Text(on ? "Activé" : "Désactivé"))
                            .accessibilityAddTraits(on ? .isSelected : [])
                        }
                    }
                }

                Divider().overlay(Theme.line)

                Toggle(isOn: Binding(
                    get: { prefs.reduceOverlayMotion },
                    set: { on in
                        prefs.reduceOverlayMotion = on
                        save()
                    }
                )) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Réduire les animations du menu en jeu")
                            .font(Theme.body(13, .semibold))
                            .foregroundStyle(Theme.text)
                        Text("Ouvre et ferme le menu en jeu sans transition.")
                            .font(Theme.body(11))
                            .foregroundStyle(Theme.muted)
                    }
                }
                .tint(Theme.accent)

                Text("Le mode une main et l'interrupteur s'appliquent aux manettes physiques, dans le jeu dès son prochain lancement. La manette tactile n'est pas concernée.")
                    .font(Theme.body(11))
                    .foregroundStyle(Theme.dim)
                    .fixedSize(horizontal: false, vertical: true)
            }
        )
        .accessibilityIdentifier("accessibility-card")
    }

    private func save() {
        if let data = prefs.encode(), let str = String(data: data, encoding: .utf8) {
            AppSettings.set(AccessibilityLogic.settingsKey, string: str)
            NotificationCenter.default.post(name: .hyperCoreAccessibilityPrefsChanged, object: nil)
        }
    }

    static func loadPrefs() -> AccessibilityLogic.Prefs {
        guard let raw = AppSettings.string(AccessibilityLogic.settingsKey),
              let data = raw.data(using: .utf8),
              let decoded = AccessibilityLogic.Prefs.decode(data) else {
            return AccessibilityLogic.Prefs()
        }
        return decoded
    }
}

extension Notification.Name {
    static let hyperCoreAccessibilityPrefsChanged = Notification.Name("HyperCoreAccessibilityPrefsChanged")
}
