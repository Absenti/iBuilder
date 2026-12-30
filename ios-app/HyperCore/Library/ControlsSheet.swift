import SwiftUI

/// « Commandes » of one game, from its sheet: the buttons of a physical controller and the size and stick of the touch controls, set before playing.
///
/// Both are read by the host when the game starts, so a change applies at the next launch (a running game keeps what it started with):
/// * the controller's buttons go to `Documents/games/<id>/controller_map.json`, the file of the host's per-game map (`load/pad_remap.h`), under `"*"`
///   (every controller).  The in-game menu's « Remap buttons » edits the same file, per controller model; a model's own entry wins over `"*"`, so the
///   screen says when there is one and can clear it.  Pure logic: `ControllerMapLogic`.
/// * the touch controls are two rows of `settings.tsv` (`touch_size`, `touch_stick`), which the core turns into `DM_TOUCH_SIZE` / `DM_TOUCH_STICK`
///   (settings.rs `game_setting`), read by the host's `DmGamepad.m`, and the layout (« Modifier la disposition », `TouchLayoutEditor`): each group
///   of buttons moved and resized, in `Documents/games/<id>/touch_layout.json`, the file the in-game « Edit controls » edits.
struct ControlsSheet: View {
    let name: String
    let titleId: String

    @Environment(\.dismiss) private var dismiss
    @Environment(\.gameAccent) private var gameAccent
    @State private var map = ControllerMapLogic.Map.identity
    @State private var models: [String] = []
    @State private var error: String?
    @State private var confirmClearModels = false
    @State private var editLayout = false
    @State private var settingsTick = 0

    private typealias L = ControllerMapLogic
    private var fileURL: URL { L.url(gameDir: Engine.gameDir(titleId)) }

    /// What the row or the tile that opens it says: the buttons' layout of `controller_map.json` (every controller), « + manettes » when the in-game menu set some per controller
    static func line(titleId: String) -> String {
        let root = L.root(try? Data(contentsOf: L.url(gameDir: Engine.gameDir(titleId))))
        let base: String
        switch L.preset(of: L.map(root: root)) {
        case .standard?: base = String(localized: "Standard")
        case .swapAB?: base = String(localized: "A/B inversés")
        case .swapABXY?: base = String(localized: "A/B + X/Y")
        case nil: base = String(localized: "Perso")
        }
        return L.modelEntries(root: root).isEmpty ? base : String(localized: "\(base) + manettes")
    }

    var body: some View {
        ZStack {
            Theme.sheet.ignoresSafeArea()
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    header
                    note
                    controllerCard
                    touchCard
                    behaviorCard
                }
                .padding(.horizontal, 20)
                .padding(.top, 14)
                .padding(.bottom, 30)
            }
            .scrollIndicators(.hidden)
        }
        .preferredColorScheme(.dark)
        .onAppear(perform: load)
        .fullScreenCover(isPresented: $editLayout) {
            TouchLayoutEditor(name: name, titleId: titleId, accent: gameAccent)
        }
        .alert("Effacer les réglages par manette ?", isPresented: $confirmClearModels) {
            Button("Effacer", role: .destructive) { save(map, dropModels: true) }
            Button("Annuler", role: .cancel) {}
        } message: {
            Text("Les boutons choisis dans le menu en jeu pour une manette précise sont retirés. Les choix de cet écran restent.")
        }
    }

    // MARK: Parts

    private var header: some View {
        HStack(alignment: .top, spacing: 10) {
            VStack(alignment: .leading, spacing: 3) {
                Text("Commandes").font(Theme.display(22, .bold)).foregroundStyle(Theme.text)
                Text(name).font(Theme.body(13)).foregroundStyle(Theme.muted).lineLimit(2)
            }
            Spacer()
            RoundIconButton(symbol: "xmark", size: 36, label: "Fermer") { dismiss() }
        }
    }

    private var note: some View {
        HStack(alignment: .top, spacing: 10) {
            Image(systemName: "info.circle").font(.system(size: 13, weight: .semibold)).foregroundStyle(gameAccent)
            Text("Appliqué au prochain lancement du jeu. Le menu en jeu « Reconfigurer les boutons » modifie les mêmes boutons.")
                .font(Theme.body(12)).foregroundStyle(Theme.muted)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).fill(Theme.surface))
    }

    private var controllerCard: some View {
        VStack(alignment: .leading, spacing: 8) {
            SectionLabel(title: "Manette")
            GroupCard {
                VStack(alignment: .leading, spacing: 14) {
                    Segmented(
                        label: "Disposition",
                        caption: "Standard : chaque bouton fait ce qui est écrit dessus. A/B inversés : valider avec le bouton du bas, comme sur une manette Xbox ou PlayStation.",
                        options: [("standard", "Standard"), ("swapAB", "A/B inversés"), ("swapABXY", "A/B + X/Y"), ("custom", "Perso")],
                        selection: Binding(
                            get: { L.preset(of: map)?.rawValue ?? "custom" },
                            set: { if let p = L.Preset(rawValue: $0) { save(p.map) } }
                        )
                    )
                    if let error {
                        Text(error).font(Theme.body(12, .medium)).foregroundStyle(Theme.warn)
                    }
                }
                .padding(16)
                Hairline()
                ForEach(L.buttons.indices, id: \.self) { src in
                    buttonRow(src)
                    if src < L.buttons.count - 1 { Hairline() }
                }
                if !models.isEmpty {
                    Hairline()
                    VStack(alignment: .leading, spacing: 8) {
                        Text(models.count == 1
                             ? String(localized: "1 manette a ses propres boutons, choisis en jeu : ils passent avant cet écran pour elle.")
                             : String(localized: "\(models.count) manettes ont leurs propres boutons, choisis en jeu : ils passent avant cet écran pour elles."))
                            .font(Theme.body(12)).foregroundStyle(Theme.warn)
                            .fixedSize(horizontal: false, vertical: true)
                        Text(models.joined(separator: ", ")).font(Theme.body(11)).foregroundStyle(Theme.dim)
                        Button("Effacer les réglages par manette") { confirmClearModels = true }
                            .font(Theme.body(13, .semibold)).foregroundStyle(gameAccent)
                    }
                    .padding(16)
                }
            }
        }
    }

    /// One physical button and what it sends; a choice swaps with the button that sent it (as in the in-game menu).
    private func buttonRow(_ src: Int) -> some View {
        HStack(spacing: 10) {
            buttonTitle(src).font(Theme.body(14, .medium)).foregroundStyle(Theme.text)
            Spacer(minLength: 8)
            Menu {
                ForEach(L.buttons.indices, id: \.self) { t in
                    Button { assign(src, t) } label: { buttonTitle(t) }
                }
                Button(role: .destructive) { assign(src, L.none) } label: { Text("Aucune action") }
            } label: {
                HStack(spacing: 4) {
                    targetTitle(map.to[src]).font(Theme.body(13, .semibold))
                        .foregroundStyle(map.to[src] == src ? Theme.muted : gameAccent)
                    Image(systemName: "chevron.up.chevron.down").font(.system(size: 10, weight: .semibold)).foregroundStyle(Theme.dim)
                }
            }
            .accessibilityIdentifier("controls-button-\(L.buttons[src])")
        }
        .padding(.horizontal, 16).frame(minHeight: 44)
    }

    private var touchCard: some View {
        VStack(alignment: .leading, spacing: 8) {
            SectionLabel(title: "Commandes tactiles")
            GroupCard {
                VStack(alignment: .leading, spacing: 14) {
                    Segmented(
                        label: "Disposition tactile",
                        caption: "« Manette » : les boutons à l'écran. « Tactile » : pas de boutons, tu touches l'image du jeu (mode portable seulement). « Auto » : ce qui est prévu pour ce jeu.",
                        options: [("auto", "Auto"), ("2d", "Manette"), ("tap", "Tactile")],
                        id: titleId, key: "pad_layout_preset", fallback: "auto", after: { settingsTick += 1 }
                    )
                    Segmented(
                        label: "Taille",
                        caption: "La taille des boutons à l'écran. Une taille qui ne tient pas sur l'écran revient vers « Moyenne ».",
                        options: [("auto", "Auto"), ("small", "Petite"), ("medium", "Moyenne"), ("large", "Grande")],
                        id: titleId, key: L.touchSizeKey, fallback: "auto"
                    )
                    Segmented(
                        label: "Stick gauche",
                        caption: "Où se place le stick gauche : dans le coin, plus haut, ou plus vers le centre de l'écran.",
                        options: [("auto", "Auto"), ("corner", "Coin"), ("higher", "Plus haut"), ("inward", "Vers le centre")],
                        id: titleId, key: L.touchStickKey, fallback: "auto"
                    )
                    Segmented(
                        label: "Taille (portrait)",
                        caption: "Taille des boutons tactiles en mode portrait seulement. « Auto » reprend le réglage général.",
                        options: [("auto", "Auto"), ("small", "Petite"), ("medium", "Moyenne"), ("large", "Grande")],
                        id: titleId, key: L.touchSizePortraitKey, fallback: "auto"
                    )
                    Segmented(
                        label: "Stick gauche (portrait)",
                        caption: "Position du stick gauche en mode portrait seulement. « Auto » reprend le réglage général.",
                        options: [("auto", "Auto"), ("corner", "Coin"), ("higher", "Plus haut"), ("inward", "Vers le centre")],
                        id: titleId, key: L.touchStickPortraitKey, fallback: "auto"
                    )
                }
                .padding(16)
                Hairline()
                Button { editLayout = true } label: {
                    HStack(spacing: 10) {
                        Image(systemName: "hand.draw").font(.system(size: 15, weight: .semibold)).foregroundStyle(gameAccent)
                        VStack(alignment: .leading, spacing: 2) {
                            Text("Modifier la disposition").font(Theme.body(14, .semibold)).foregroundStyle(Theme.text)
                            Text("Les boutons comme en jeu : déplace-les, change leur taille, enregistre. Le menu en jeu « Modifier les contrôles » modifie la même disposition.")
                                .font(Theme.body(12)).foregroundStyle(Theme.muted)
                                .fixedSize(horizontal: false, vertical: true)
                                .multilineTextAlignment(.leading)
                        }
                        Spacer(minLength: 8)
                        Image(systemName: "chevron.right").font(.system(size: 12, weight: .semibold)).foregroundStyle(Theme.dim)
                    }
                    .padding(16)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("controls-edit-touch-layout")
            }
        }
    }

    private var vibrationSelection: Binding<String> {
        let _ = settingsTick
        return Binding(
            get: {
                MergedSettings.VibrationMode.read(
                    phoneHaptics: GameSettingsFile.effective(titleId, "phone_haptics")?.value,
                    rumble: GameSettingsFile.effective(titleId, "DM_RUMBLE")?.value,
                    gain: GameSettingsFile.effective(titleId, "DM_RUMBLE_GAIN")?.value,
                    min: GameSettingsFile.effective(titleId, "DM_RUMBLE_MIN")?.value
                ).rawValue
            },
            set: { raw in
                guard let mode = MergedSettings.VibrationMode(rawValue: raw) else { return }
                let plan = MergedSettings.VibrationMode.write(mode)
                if !plan.remove.isEmpty { GameSettingsFile.remove(titleId, keys: plan.remove) }
                for (k, v) in plan.set { GameSettingsFile.set(titleId, k, v) }
                settingsTick += 1
            }
        )
    }

    private var behaviorCard: some View {
        let _ = settingsTick
        let motionOn = GameSettingsFile.effective(titleId, "motion")?.value != "0"
        return VStack(alignment: .leading, spacing: 8) {
            SectionLabel(title: "Vibrations & mouvement")
            GroupCard {
                VStack(alignment: .leading, spacing: 14) {
                    Segmented(
                        label: "Vibrations",
                        caption: "Règle les vibrations de ce jeu sur manette et téléphone. « Douces » baisse la force et coupe le léger bourdonnement continu de certains jeux.",
                        options: [("auto", "Auto"), ("soft", "Douces"), ("strong", "Fortes"), ("off", "Coupées")],
                        selection: vibrationSelection
                    )
                    Segmented(
                        label: "Capteurs de mouvement",
                        caption: "Active le gyroscope et l'accéléromètre de la manette et du téléphone pour ce jeu.",
                        options: [("1", "Activé"), ("0", "Coupé")],
                        id: titleId, key: "motion", fallback: "1", after: { settingsTick += 1 }
                    )
                    if motionOn {
                        Segmented(
                            label: "Gyroscope du téléphone",
                            caption: "Auto : utilise le téléphone quand aucune manette n'envoie de mouvement. Toujours : force le téléphone. Coupé : manette uniquement.",
                            options: [("auto", "Auto"), ("1", "Toujours"), ("0", "Coupé")],
                            id: titleId, key: "phone_motion", fallback: "auto", after: { settingsTick += 1 }
                        )
                        Segmented(
                            label: "Mouvement au stick droit",
                            caption: "Utilise le stick droit du joueur 1 pour piloter le gyroscope virtuel.",
                            options: [("0", "Non"), ("1", "Oui")],
                            id: titleId, key: "stick_motion", fallback: "0", after: { settingsTick += 1 }
                        )
                        Segmented(
                            label: "Sensibilité secousse",
                            caption: "Seuil pour secouer le capteur de mouvement en secouant le téléphone.",
                            options: [("1.0", "1,0 G"), ("1.5", "1,5 G"), ("2.5", "2,5 G")],
                            id: titleId, key: "shake_g", fallback: "1.5", after: { settingsTick += 1 }
                        )
                    }
                    Segmented(
                        label: "Fusionner les manettes en J1",
                        caption: "Toutes les manettes connectées contrôlent le joueur 1.",
                        options: [("0", "Non"), ("1", "Oui")],
                        id: titleId, key: "pad_merge", fallback: "0", after: { settingsTick += 1 }
                    )
                }
                .padding(16)
            }
        }
    }

    // MARK: Words

    /// A button's name: the letters as printed on the controller, the others in words.
    private func buttonTitle(_ i: Int) -> Text {
        switch L.buttons.indices.contains(i) ? L.buttons[i] : "" {
        case "LS": return Text("Clic stick gauche (L3)")
        case "RS": return Text("Clic stick droit (R3)")
        case "Plus": return Text(verbatim: "+")
        case "Minus": return Text(verbatim: "\u{2212}")
        case "Left": return Text("Croix gauche")
        case "Up": return Text("Croix haut")
        case "Right": return Text("Croix droite")
        case "Down": return Text("Croix bas")
        case let b: return Text(verbatim: b)
        }
    }

    private func targetTitle(_ t: Int) -> Text {
        if t == L.none { return Text("Aucune action") }
        if t == L.shake { return Text(verbatim: "Shake") }
        return buttonTitle(t)
    }

    // MARK: File

    private func load() {
        let root = L.root(try? Data(contentsOf: fileURL))
        map = L.map(root: root)
        models = L.modelEntries(root: root)
    }

    private func assign(_ src: Int, _ action: Int) {
        var m = map
        L.assign(&m, source: src, action: action)
        save(m)
    }

    /// Writes the file with this map under `"*"` (the other entries kept), then reads it back so the screen shows what the host will read.
    private func save(_ m: ControllerMapLogic.Map, dropModels: Bool = false) {
        let root = L.root(try? Data(contentsOf: fileURL))
        guard let data = L.json(root: root, map: m, dropModels: dropModels) else { return }
        do {
            try FileManager.default.createDirectory(at: fileURL.deletingLastPathComponent(), withIntermediateDirectories: true)
            try data.write(to: fileURL, options: .atomic)
            error = nil
            RunJournal.app("commandes : \(L.entries(m).count) bouton(s) changé(s)\(dropModels ? ", réglages par manette effacés" : "")")
        } catch {
            self.error = String(localized: "Non enregistré : \(error.localizedDescription)")
        }
        load()
    }
}
