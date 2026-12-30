import SwiftUI

/// Device-wide play preferences (Audio, HUD & feedback, Controllers & Switch 2), stored in
/// `Documents/gameapp.settings.tsv` (`GlobalPlayPrefsLogic`) and applied to every game at launch
/// (`GameSettingsFile.playDefaults` & `GameAudioSession`).
///
/// Embedded in `SettingsHome` (full app) and `PlayerSettingsSheet` (standalone exported game).
struct GlobalPlayPrefsCard: View {
    @State private var audioMute = AppSettings.string(GlobalPlayPrefsLogic.audioMuteKey) == "1"
    @State private var audioMix = AppSettings.string(GlobalPlayPrefsLogic.audioMixKey) == "1"
    @State private var audioChannels = GlobalPlayPrefsLogic.audioChannels(global: AppSettings.string) ?? "2"
    @State private var showFps = InGameLiveBridge.effectiveGlobalShowFps()
    @State private var touchHaptics = (GlobalPlayPrefsLogic.touchHaptics(global: AppSettings.string) ?? true)
    @State private var menuButton = AppSettings.string(GlobalPlayPrefsLogic.menuButtonKey) ?? "dim"
    @State private var padLetters = AppSettings.string(GlobalPlayPrefsLogic.padLettersKey) == "1"
    @State private var pressToJoin = AppSettings.string(GlobalPlayPrefsLogic.padPressToJoinKey) == "1"
    @State private var stickDeadzone = MergedSettings.StickDeadzoneMode.normalize(AppSettings.string(GlobalPlayPrefsLogic.stickDeadzoneKey)).rawValue
    @State private var sw2Controllers = AppSettings.string(GlobalPlayPrefsLogic.sw2ControllersKey) == "1"
    @State private var sw2Motion = AppSettings.string(GlobalPlayPrefsLogic.sw2MotionKey) != "0"
    @State private var sw2MotionSide = AppSettings.string(GlobalPlayPrefsLogic.sw2MotionSideKey) ?? "R"
    @State private var padBack = AppSettings.string(GlobalPlayPrefsLogic.padBackKey) ?? "auto"
    @State private var virtualNmouse = AppSettings.string(GlobalPlayPrefsLogic.virtualNmouseKey) != "0"

    var body: some View {
        Theme.card(
            VStack(alignment: .leading, spacing: 14) {
                SectionHeader(title: "Jeu, audio & manettes")
                    .accessibilityAddTraits(.isHeader)

                toggleRow(
                    "Couper le son des jeux",
                    caption: "Lance les jeux en mode muet.",
                    isOn: $audioMute
                ) { AppSettings.set(GlobalPlayPrefsLogic.audioMuteKey, string: $0 ? "1" : "0") }

                toggleRow(
                    "Mixer avec les autres apps",
                    caption: "Laisse jouer la musique ou les podcasts en fond avec le son du jeu.",
                    isOn: $audioMix
                ) { AppSettings.set(GlobalPlayPrefsLogic.audioMixKey, string: $0 ? "1" : "0") }

                Segmented(
                    label: "Audio surround 5.1",
                    caption: "Stéréo par défaut, ou 5.1 (6 canaux) sur sortie HDMI ou AirPlay compatible.",
                    options: [("2", "Stéréo"), ("auto", "5.1 auto")],
                    selection: Binding(
                        get: { audioChannels == "auto" ? "auto" : "2" },
                        set: { audioChannels = $0; AppSettings.set(GlobalPlayPrefsLogic.audioChannelsKey, string: $0) }
                    )
                )

                Divider().overlay(Theme.line)

                toggleRow(
                    "Afficher les images par seconde",
                    caption: "Affiche le compteur de fps en haut de l'écran pendant la partie. Modifiable aussi dans le menu en jeu.",
                    isOn: $showFps
                ) { on in
                    AppSettings.set(GlobalPlayPrefsLogic.showFpsKey, string: on ? "1" : "0")
                    UserDefaults.standard.set(on, forKey: "DMShowFPS")
                    GameSettingsFile.clearRowAcrossGames(key: "show_fps")
                }

                toggleRow(
                    "Retour tactile",
                    caption: "Un léger tap quand tu appuies sur un bouton à l'écran.",
                    isOn: $touchHaptics
                ) { on in
                    AppSettings.set(GlobalPlayPrefsLogic.touchHapticsKey, string: on ? "1" : "0")
                    GameSettingsFile.clearRowAcrossGames(key: "DM_TOUCH_HAPTICS")
                }

                Segmented(
                    label: "Bouton menu en jeu",
                    caption: "Le bouton de menu pendant la partie : atténué, invisible jusqu'au toucher, ou caché.",
                    options: [("dim", "Atténué"), ("fade", "Auto"), ("off", "Caché")],
                    selection: Binding(
                        get: { menuButton },
                        set: { menuButton = $0; AppSettings.set(GlobalPlayPrefsLogic.menuButtonKey, string: $0) }
                    )
                )

                Divider().overlay(Theme.line)

                toggleRow(
                    "Boutons par lettre",
                    caption: "Manette non Nintendo : ses boutons font ce que dit leur lettre (le A d'une manette Xbox fait A). Désactivé : ils gardent leur place.",
                    isOn: $padLetters
                ) { AppSettings.set(GlobalPlayPrefsLogic.padLettersKey, string: $0 ? "1" : "0") }

                toggleRow(
                    "Appuyer pour rejoindre",
                    caption: "Avec plusieurs manettes : une manette devient un joueur quand tu appuies sur un bouton, au lieu de prendre un numéro dès sa connexion.",
                    isOn: $pressToJoin
                ) { AppSettings.set(GlobalPlayPrefsLogic.padPressToJoinKey, string: $0 ? "1" : "0") }

                Segmented(
                    label: "Zone morte des sticks",
                    caption: "Appliquée aux deux sticks d'une manette physique si un stick dérive au repos.",
                    options: [("default", "Auto"), ("5", "5 %"), ("10", "10 %"), ("15", "15 %"), ("20", "20 %"), ("30", "30 %")],
                    selection: Binding(
                        get: { stickDeadzone },
                        set: { stickDeadzone = $0; AppSettings.set(GlobalPlayPrefsLogic.stickDeadzoneKey, string: $0) }
                    )
                )

                Divider().overlay(Theme.line)

                toggleRow(
                    "Manettes Switch 2",
                    caption: "Active les Joy-Con 2 et la Pro Controller 2 en Bluetooth. Maintiens Sync pendant le jeu pour jumeler.",
                    isOn: $sw2Controllers
                ) { AppSettings.set(GlobalPlayPrefsLogic.sw2ControllersKey, string: $0 ? "1" : "0") }

                if sw2Controllers {
                    toggleRow(
                        "Mouvement Switch 2",
                        caption: "Transmet le gyroscope des manettes Switch 2.",
                        isOn: $sw2Motion
                    ) { AppSettings.set(GlobalPlayPrefsLogic.sw2MotionKey, string: $0 ? "1" : "0") }

                    Segmented(
                        label: "Côté mouvement Joy-Con 2",
                        caption: "Joy-Con 2 utilisé pour le capteur de mouvement d'une paire.",
                        options: [("R", "Droit"), ("L", "Gauche")],
                        selection: Binding(
                            get: { sw2MotionSide },
                            set: { sw2MotionSide = $0; AppSettings.set(GlobalPlayPrefsLogic.sw2MotionSideKey, string: $0) }
                        )
                    )

                    Segmented(
                        label: "Boutons arrière GL / GR",
                        caption: "Manettes Switch 2 : ce que font les deux boutons à l'arrière.",
                        options: [("auto", "Aucun"), ("zlzr", "ZL / ZR"), ("lr", "L / R"), ("l3r3", "L3 / R3")],
                        selection: Binding(
                            get: { padBack },
                            set: { padBack = $0; AppSettings.set(GlobalPlayPrefsLogic.padBackKey, string: $0) }
                        )
                    )
                }

                // Engine enables DM_VIRTUAL_NMOUSE independently of DM_SW2 (hle_hid.c).
                toggleRow(
                    "Souris virtuelle Switch 2",
                    caption: "Émule la souris Joy-Con 2 via le tactile ou un pointeur quand le jeu la demande.",
                    isOn: $virtualNmouse
                ) { AppSettings.set(GlobalPlayPrefsLogic.virtualNmouseKey, string: $0 ? "1" : "0") }

                Text("Ces préférences s'appliquent à tous tes jeux dès le prochain lancement.")
                    .font(Theme.body(11))
                    .foregroundStyle(Theme.dim)
                    .fixedSize(horizontal: false, vertical: true)
            }
        )
        .onAppear { reload() }
        .accessibilityIdentifier("global-play-prefs-card")
    }

    private func toggleRow(_ title: LocalizedStringKey, caption: LocalizedStringKey, isOn: Binding<Bool>, onChange: @escaping (Bool) -> Void) -> some View {
        Toggle(isOn: Binding(get: { isOn.wrappedValue }, set: { isOn.wrappedValue = $0; onChange($0) })) {
            VStack(alignment: .leading, spacing: 2) {
                Text(title).font(Theme.body(13, .semibold)).foregroundStyle(Theme.text)
                Text(caption).font(Theme.body(11)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
            }
        }
        .tint(Theme.accent)
    }

    private func reload() {
        audioMute = AppSettings.string(GlobalPlayPrefsLogic.audioMuteKey) == "1"
        audioMix = AppSettings.string(GlobalPlayPrefsLogic.audioMixKey) == "1"
        audioChannels = GlobalPlayPrefsLogic.audioChannels(global: AppSettings.string) ?? "2"
        showFps = InGameLiveBridge.effectiveGlobalShowFps()
        touchHaptics = GlobalPlayPrefsLogic.touchHaptics(global: AppSettings.string) ?? true
        menuButton = AppSettings.string(GlobalPlayPrefsLogic.menuButtonKey) ?? "dim"
        padLetters = AppSettings.string(GlobalPlayPrefsLogic.padLettersKey) == "1"
        pressToJoin = AppSettings.string(GlobalPlayPrefsLogic.padPressToJoinKey) == "1"
        stickDeadzone = MergedSettings.StickDeadzoneMode.normalize(AppSettings.string(GlobalPlayPrefsLogic.stickDeadzoneKey)).rawValue
        sw2Controllers = AppSettings.string(GlobalPlayPrefsLogic.sw2ControllersKey) == "1"
        sw2Motion = AppSettings.string(GlobalPlayPrefsLogic.sw2MotionKey) != "0"
        sw2MotionSide = AppSettings.string(GlobalPlayPrefsLogic.sw2MotionSideKey) ?? "R"
        padBack = AppSettings.string(GlobalPlayPrefsLogic.padBackKey) ?? "auto"
        virtualNmouse = AppSettings.string(GlobalPlayPrefsLogic.virtualNmouseKey) != "0"
    }
}
