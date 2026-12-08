import SwiftUI

/// Settings card for Point 9 (Accessibilité):
/// - One-handed mode and hold-to-toggle for physical controllers (`GCController`) and app menus.
/// - Reduced motion option for in-game overlays.
/// - Honest explanation of what depends on the host-rendered touch pad (`dm_front_pad_*`).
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
                    .accessibilityHint(Text("Regroupe les gâchettes sur un côté de la manette physique."))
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

                Text("Le jeu à une main et l'appui maintenu en interrupteur s'appliquent ici aux manettes physiques et à l'interface de l'app. Sur la manette tactile dessinée par le moteur (dm_front_pad_*), ils dépendent d'un support côté moteur.")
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
