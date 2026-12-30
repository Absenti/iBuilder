import MessageUI
import SwiftUI
import UniformTypeIdentifiers

/// Remembers and restores `shader_minify` and `pipelined_metal_prep` across `apple_silicon_turbo` ON/OFF transitions.
enum TurboToggleLogic {
    static let prevMinifyKey = "apple_silicon_turbo_prev_minify"
    static let prevPipelinedKey = "apple_silicon_turbo_prev_pipelined"

    struct State: Equatable {
        var minify: Bool
        var pipelinedPrep: Bool
    }

    struct Transition: Equatable {
        let next: State
        let savePrev: State?
        let clearPrev: Bool
    }

    static func toggle(to on: Bool, current: State, savedPrev: State?) -> Transition {
        if on {
            // Capture the pre-turbo state once on OFF -> ON without overwriting an existing snapshot.
            return Transition(
                next: State(minify: true, pipelinedPrep: true),
                savePrev: savedPrev ?? current,
                clearPrev: false
            )
        }
        return Transition(
            next: savedPrev ?? current,
            savePrev: nil,
            clearPrev: true
        )
    }

    static func loadSaved(defaults: UserDefaults = .standard) -> State? {
        guard defaults.object(forKey: prevMinifyKey) != nil || defaults.object(forKey: prevPipelinedKey) != nil else {
            return nil
        }
        return State(
            minify: defaults.bool(forKey: prevMinifyKey),
            pipelinedPrep: defaults.bool(forKey: prevPipelinedKey)
        )
    }

    static func savePrev(_ state: State, defaults: UserDefaults = .standard) {
        defaults.set(state.minify, forKey: prevMinifyKey)
        defaults.set(state.pipelinedPrep, forKey: prevPipelinedKey)
    }

    static func clearPrev(defaults: UserDefaults = .standard) {
        defaults.removeObject(forKey: prevMinifyKey)
        defaults.removeObject(forKey: prevPipelinedKey)
    }
}

/// Réglages tab, in the reference app's order: four tiles, the storage bar, the BUILD group, SOURCES,
/// DIAGNOSTICS, a footer.  Everything the previous Réglages held (storage, signature, profils en ligne, the
/// Memoryless card, the saves, the certificate import) is the « Avancé » row.
struct SettingsHome: View {
    var isActive: Bool = true
    @EnvironmentObject private var library: LibraryStore
    @EnvironmentObject private var chain: ChainRunner
    @EnvironmentObject private var sources: SourceStore
    @EnvironmentObject private var shelf: Shelf
    @ObservedObject private var optimizeRequest = StorageOptimizeRequest.shared
    @ObservedObject private var prep = ShaderPrep.shared
    @State private var page: String?
    @State private var parallel = AppSettings.bool("parallel_shaders", default: true)
    @State private var lowPerf = AppSettings.bool("low_performance", default: false)
    @State private var optimized = AppSettings.bool("xlate_optimized", default: false)
    @State private var fast = AppSettings.bool("fast_build", default: false)
    @State private var gentleBg = AppSettings.bool("build_gentle_bg", default: false)
    @State private var keepCache = AppSettings.bool("shader_cache_keep", default: false)
    @State private var adaptiveThermal = AppSettings.bool("adaptive_thermal", default: false)
    @State private var fastBootMode = AppSettings.fastBootShaders
    @State private var sharingLogs = false
    @State private var minify = AppSettings.bool("shader_minify", default: false)
    @State private var shaderCarve = AppSettings.bool("shader_carve", default: false)
    @State private var fp16Relax = AppSettings.bool("shader_fp16_relax", default: false)
    @State private var structDedup = AppSettings.bool("shader_struct_dedup", default: false)
    @State private var glCapture = AppSettings.bool("shader_gl_capture", default: false)
    @State private var gameHUD = AppSettings.bool("game_hud", default: false)
    @State private var pipelinedPrep = AppSettings.bool("pipelined_metal_prep", default: false)
    @State private var autoOvernightPrep = AppSettings.bool("auto_overnight_prep", default: false)
    @State private var singleFileCas = AppSettings.bool("shader_single_file_cas", default: true)
    @State private var airEmit = AppSettings.bool("shader_air_emit", default: true)
    @State private var autoShaderPrep = AppSettings.bool("auto_shader_prep", default: true)
    @State private var buildPrebuildPipelines = AppSettings.bool(PipelinePrebuildLogic.settingKey, default: PipelinePrebuildLogic.defaultEnabled)
    @State private var pipelinePrepareMode = PipelinePrebuildLogic.prepareMode(raw: AppSettings.string(PipelinePrebuildLogic.prepareModeKey))
    @State private var appleTurbo = AppSettings.bool("apple_silicon_turbo", default: false)
    @State private var mirrorEnabled = AppSettings.bool("shader_pack_mirror_enabled", default: false)
    @State private var mirrorURL = AppSettings.string("shader_pack_mirror_url") ?? ""
    @State private var autoSaveSourceId = AppSettings.string(AutoSaveSync.sourceKey) ?? ""
    @State private var shaderSyncSourceId = AppSettings.string(ShaderPackSyncLogic.settingKey) ?? ""
    @State private var buildAdvancedOpen = false
    @State private var buildExperimentalOpen = false
    @State private var playPrefsOpen = false
    @State private var playAudioMute = AppSettings.string(GlobalPlayPrefsLogic.audioMuteKey) == "1"
    @State private var playAudioMix = AppSettings.string(GlobalPlayPrefsLogic.audioMixKey) == "1"
    @State private var playAudioChannels = GlobalPlayPrefsLogic.audioChannels(global: AppSettings.string) ?? "2"
    @State private var playShowFps = InGameLiveBridge.effectiveGlobalShowFps()
    @State private var playTouchHaptics = GlobalPlayPrefsLogic.touchHaptics(global: AppSettings.string) ?? true
    @State private var playMenuButton = AppSettings.string(GlobalPlayPrefsLogic.menuButtonKey) ?? "dim"
    @State private var playPadLetters = AppSettings.string(GlobalPlayPrefsLogic.padLettersKey) == "1"
    @State private var playPressToJoin = AppSettings.string(GlobalPlayPrefsLogic.padPressToJoinKey) == "1"
    @State private var playStickDeadzone = MergedSettings.StickDeadzoneMode.normalize(AppSettings.string(GlobalPlayPrefsLogic.stickDeadzoneKey)).rawValue
    @State private var playSw2Controllers = AppSettings.string(GlobalPlayPrefsLogic.sw2ControllersKey) == "1"
    @State private var playSw2Motion = AppSettings.string(GlobalPlayPrefsLogic.sw2MotionKey) != "0"
    @State private var playSw2MotionSide = AppSettings.string(GlobalPlayPrefsLogic.sw2MotionSideKey) ?? "R"
    @State private var playPadBack = AppSettings.string(GlobalPlayPrefsLogic.padBackKey) ?? "auto"
    @State private var playVirtualNmouse = AppSettings.string(GlobalPlayPrefsLogic.virtualNmouseKey) != "0"
    @State private var notify = UIPrefs.notifyOnBuildEnd
    @State private var impactBadges = AppSettings.bool("perf_impact_badges", default: true)
    @State private var quitClosesApp = UIPrefs.quitClosesApp
    @State private var storage = StorageBar()
    @State private var reloadGen: UInt64 = 0
    /// the app language chosen in the « Langue » row (nil: « Système »), and whether the running app still shows another one
    @State private var identity = -1
    @State private var identityGeneration = 0
    @State private var info = ibuilder_address_space()
    @State private var haveInfo = false
    @State private var confirmClear = false
    @State private var shaderCache: Int64 = 0
    @State private var confirmShow = false
    @State private var shareURL: URL?
    @State private var airMailPayload: AirReportStore.Payload?
    @State private var buildingAirReport = false
    @State private var note: (text: String, ok: Bool)?
    @State private var notifyDenied = false
    @State private var logsMessage: String?
    /// what is typed in the search field: the matching rows of the whole screen, in one list
    @State private var query = ""
    @State private var matchCount = 0
    @State private var showCompatible = false
    /// the card of the « Avancé » sheet to open on (its `.id`), nil: its top
    @State private var advancedSection: String?

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    Text("Réglages").font(Theme.display(28, .bold)).foregroundStyle(Theme.text)
                    if SigningInspector.current.hasMismatch || SigningInspector.current.isWildcard {
                        Banner(text: "Profil décalé : le sélecteur copie au lieu d'ouvrir sur place", level: .warn, symbol: "exclamationmark.triangle.fill") {
                            GamesFolder.shared.openInFiles()
                        }
                    }
                    SettingsSearchField(query: $query)
                    // `AnyView`, here and in `found`: the nested type of the whole screen took more than the 1 MB stack an iPhone gives the main
                    // thread (the simulator gives 8 MB), so the app crashed at launch in the Swift runtime. Keep each section erased.
                    if searching {
                        AnyView(searchResults)
                    } else {
                        AnyView(tiles)
                        AnyView(storageCard)
                        AnyView(playPrefsGroup)
                        AnyView(buildGroup)
                        AnyView(sourcesCard)
                        AnyView(diagnostics)
                    }
                    Text("Tes propres jeux et clés uniquement. Rien n'est inclus ni envoyé, sauf les sources NAS/iCloud que tu actives.")
                        .font(Theme.body(12)).foregroundStyle(Theme.dim)
                    if let note { Text(note.text).font(Theme.body(12)).foregroundStyle(note.ok ? Theme.ok : Theme.warn) }
                }
                .padding(.horizontal, Theme.inset).padding(.top, 8).padding(.bottom, 24)
                .frame(maxWidth: 700).frame(maxWidth: .infinity)
            }
            .scrollIndicators(.hidden)
            .scrollDismissesKeyboard(.interactively)
            .background(Theme.ground.ignoresSafeArea())
            .preferredColorScheme(.dark)
            // Inside the stack, not only around it: the NavigationStack is hosted by UIKit and an
            // `.accessibilityHidden` set outside it does not reach its content, so VoiceOver read this tab
            // from under Bibliothèque/Build (the tabs stay mounted, RootView).
            .accessibilityHidden(!isActive)
            .navigationBarHidden(true)
            .navigationDestination(item: $page) { p in
                Group {
                    switch p {
                    case "sources": SourcesPage()
                    case "cles": KeysPage()
                    case "stockage": StoragePage()
                    case "labo": EngineLabView()
                    case "pourquoi": WhyView()
                    case "licences": LicensesPage()
                    default: EmptyView()
                    }
                }
                .accessibilityHidden(!isActive) // a pushed page too (same reason as above)
            }
        }
        .onAppear { if isActive { reload() } }
        .onReceive(NotificationCenter.default.publisher(for: .identityDidChange)) { _ in
            identityGeneration &+= 1
            if isActive { reload() }
        }
        .onChange(of: isActive) { _, active in if active { reload() } }
        .onChange(of: showAdvanced) { _, shown in if !shown { advancedSection = nil; if isActive { reload() } } }
        .onChange(of: optimizeRequest.pending, initial: true) { _, asked in if asked { openAdvanced("stockage") } }
        .onChange(of: chain.runEndCount) { _, _ in if isActive { reload() } }
        .onChange(of: library.refreshCount) { _, _ in if isActive { reload(measureFree: false) } }
        .onChange(of: sources.sources) { _, _ in validateAutoSaveTarget() }
        .onChange(of: shelf.settingsPage) { _, p in if let p { page = p; shelf.settingsPage = nil } }
        .task { if let p = shelf.settingsPage { page = p; shelf.settingsPage = nil } }
        .sheet(isPresented: $showAdvanced) { ToolsSheet { SettingsView(openAt: advancedSection).environmentObject(library) } }
        .sheet(isPresented: $showLog) { BuildLogSheet().environmentObject(chain) }
        .sheet(isPresented: $showCompatible) { CompatibleGamesView().environmentObject(library).environmentObject(chain) }
        .sheet(item: $shareURL) { ShareSheet(url: $0) }
        .sheet(item: $airMailPayload) { MailComposerSheet(payload: $0) }
        .alert("Vider le cache de shaders ?", isPresented: $confirmClear) {
            Button("Vider", role: .destructive) {
                // the state may have changed while the confirmation was up
                guard !busy else {
                    note = (String(localized: "Un build, un jeu ou une préparation de shaders est en cours : rien n'est vidé."), false)
                    return
                }
                // off the main thread, the size shown on the tile (not walked again)
                Task {
                    let r = await Storage.clearShaderCacheOutcome(bytes: shaderCache)
                    note = r.error.map { (String(localized: "Suppression impossible : \($0)"), false) } ?? (String(localized: "Cache libéré : \(byteText(r.freed))"), true)
                    reload()
                }
            }
            Button("Annuler", role: .cancel) {}
        } message: { Text(clearCacheMessage) }
        .alert("Remontrer les jeux masqués ?", isPresented: $confirmShow) {
            Button("Les remontrer") { shelf.showHidden() }
            Button("Annuler", role: .cancel) {}
        }
    }

    private var clearCacheMessage: String {
        let base = String(localized: "Libère \(byteText(shaderCache)). Les jeux déjà construits gardent leurs shaders ; les prochains builds retraduisent chaque shader.")
        if let warning = Storage.shaderCachePausedWarning {
            return base + "\n\n" + warning
        }
        return base
    }

    /// Same rule as the storage page (G-1.27): a build, a game or a shader preparation reads the shader cache, so it is not emptied under them.
    private var busy: Bool { prep.busyElsewhere || prep.current != nil || prep.clearing || RunJournal.running }
    @State private var showAdvanced = false
    @State private var showLog = false

    // MARK: Tiles

    private var tiles: some View {
        let cols = [GridItem(.flexible(), spacing: 12), GridItem(.flexible(), spacing: 12)]
        return LazyVGrid(columns: cols, spacing: 12) {
            tile(String(localized: "Clés"), "key.fill", library.keysPresent ? String(localized: "Importées") : String(localized: "Manquantes"), library.keysPresent ? Theme.ok : Theme.error,
                 library.keysPresent ? String(localized: "prod.keys, sur cet \(DeviceCompat.deviceWord) seulement") : String(localized: "Touche pour importer ton prod.keys")) { page = "cles" }
            let _ = identityGeneration
            let profileWarn = SigningInspector.current.isExpired || SigningInspector.current.isExpiringSoon
            let certEval = CertTeamCheck.evaluate(identityPresent: identity == 1, metadata: CertTeamCheck.loadMetadata(), inProfile: CertProfileCheck.current)
            let certTone: Color = (certEval.health.isProblem || profileWarn) ? Theme.warn : (certEval.health.isHealthy ? Theme.ok : Theme.muted)
            let certValue: String = {
                guard identity == 1 else { return identityText }
                switch certEval.health {
                case .expired: return String(localized: "Expiré")
                case .wrongTeam: return String(localized: "Mauvaise équipe")
                case .notInProfile: return String(localized: "Pas celui de l'app")
                case .distribution: return String(localized: "Distribution")
                case .valid, .presentUnknown, .missing: return identityText
                }
            }()
            let certNote: String = {
                if certEval.health.isProblem {
                    return certEval.label
                }
                if let exp = SigningInspector.current.expirationSummary, profileWarn {
                    return String(localized: "Profil : \(exp)")
                }
                return identity == 1 ? String(localized: "Pour jouer dans iBuilderNX") : String(localized: "Utile seulement pour jouer dans iBuilderNX : sans lui, un build s'exporte")
            }()
            tile(String(localized: "Certificat"), "checkmark.seal.fill", certValue, certTone,
                 certNote) { showAdvanced = true }
            let availBytes = ibuilder_available_bytes()
            let incMem = SigningInspector.current.increasedMemory(file: haveInfo ? info.increased_memory : -1)
            let extVA = SigningInspector.current.extendedAddressing(file: haveInfo ? info.extended : -1)
            tile(String(localized: "Mémoire étendue"), "memorychip.fill", incMem.map { $0 ? String(localized: "Oui") : String(localized: "Non") } ?? "—",
                 incMem == true ? Theme.ok : Theme.warn,
                 availBytes > 0 ? String(localized: "Ce qu'iOS laisse au jeu : \(byteText(availBytes))") : String(localized: "Ce qu'iOS laisse au jeu")) { page = "cles" }
            tile(String(localized: "Adressage étendu"), "gauge.with.dots.needle.67percent", haveInfo ? byteText(Int64(info.largest)) : "—", extVA == true ? Theme.ok : Theme.accent,
                 haveInfo ? (extVA == true ? String(localized: "Plus grand trou : EVA oui") : String(localized: "Plus grand trou : EVA non")) : String(localized: "Indisponible ici")) { page = "cles" }
        }
    }

    /// The certificate tile's value, from the status `gameapp_identity_status` gave (1 in the Keychain, 0 not imported, else unreadable).
    private var identityText: String {
        identity == 1 ? String(localized: "Dans le Keychain") : identity == 0 ? String(localized: "Non importé") : identity < 0 ? "—" : String(localized: "Illisible")
    }

    /// The four strings are already localized (or data): shown as they are.
    private func tile(_ head: String, _ symbol: String, _ value: String, _ tone: Color, _ note: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            VStack(alignment: .leading, spacing: 5) {
                HStack(spacing: 6) {
                    Image(systemName: symbol)
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(tone)
                    Text(verbatim: head.uppercased()).font(Theme.body(11, .semibold)).foregroundStyle(Theme.muted)
                }
                Text(verbatim: value).font(Theme.display(17, .semibold)).foregroundStyle(tone)
                Text(verbatim: note).font(Theme.body(12)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
            }
            .padding(14).frame(maxWidth: .infinity, minHeight: 100, alignment: .topLeading)
            .cardSurface(border: tone.opacity(0.24))
        }
        .buttonStyle(.plain)
    }

    // MARK: Storage

    struct StorageBar {
        var games: Int64 = 0, builds: Int64 = 0, shaders: Int64 = 0, apps: Int64 = 0, total: Int64 = 0
    }

    private var storageCard: some View {
        Button { page = "stockage" } label: {
            Theme.card(VStack(alignment: .leading, spacing: 12) {
                HStack {
                    Text("Stockage").font(Theme.body(13, .semibold)).foregroundStyle(Theme.text)
                    Spacer()
                    HStack(spacing: 4) {
                        Text(storage.total > 0 ? "\(byteText(max(0, library.freeBytes))) libres sur \(byteText(storage.total))" : "\(byteText(library.freeBytes)) libres")
                            .font(Theme.body(12, .semibold)).foregroundStyle(Theme.muted)
                        Image(systemName: "chevron.right")
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(Theme.dim)
                    }
                }
                GeometryReader { g in
                    let total = Double(max(storage.total, 1))
                    let parts: [(Int64, Color)] = [(storage.games, Theme.accent), (storage.builds, Theme.ok), (storage.shaders, Theme.text.opacity(0.6)),
                                                   (storage.apps, Theme.text.opacity(0.34)), (max(0, library.freeBytes), Color.white.opacity(0.16))]
                    HStack(spacing: 2) {
                        ForEach(Array(parts.enumerated()), id: \.offset) { _, p in
                            if p.0 > 0 { RoundedRectangle(cornerRadius: 2).fill(p.1).frame(width: max(3, g.size.width * Double(p.0) / total)) }
                        }
                    }
                    .clipShape(RoundedRectangle(cornerRadius: 4))
                }
                .frame(height: 8)
                FlowLegend(items: [(String(localized: "Jeux"), byteText(storage.games), Theme.accent), (String(localized: "Builds"), byteText(storage.builds), Theme.ok),
                                   (String(localized: "Shaders"), byteText(storage.shaders), Theme.text.opacity(0.6))]
                           + (storage.apps > 0 ? [(String(localized: "Exports"), byteText(storage.apps), Theme.text.opacity(0.34))] : [])
                           + [(String(localized: "Libre"), byteText(max(0, library.freeBytes)), Color.white.opacity(0.4))])
            })
        }
        .buttonStyle(.plain)
    }

    // MARK: Play prefs (device-wide Audio, HUD & Controllers)

    private var playPrefsGroup: some View {
        VStack(alignment: .leading, spacing: 10) {
            SectionLabel(title: "Jeu, audio & manettes")
            GroupCard {
                DisclosureHeader(
                    title: "Audio, affichage & manettes",
                    subtitle: "Son, compteur fps, retour tactile, manettes physiques et Switch 2",
                    open: $playPrefsOpen
                )
                .accessibilityIdentifier("settings-play-prefs")
                if playPrefsOpen {
                    Hairline()
                    playPrefsRows
                }
            }
        }
    }

    @ViewBuilder private var playPrefsRows: some View {
        switchRow("Couper le son des jeux", "Lance les jeux en mode muet.", $playAudioMute) {
            AppSettings.set(GlobalPlayPrefsLogic.audioMuteKey, string: $0 ? "1" : "0")
        }
        separator
        switchRow("Mixer avec les autres apps", "Laisse jouer la musique ou les podcasts en fond avec le son du jeu.", $playAudioMix) {
            AppSettings.set(GlobalPlayPrefsLogic.audioMixKey, string: $0 ? "1" : "0")
        }
        separator
        found("Audio surround 5.1", "Stéréo par défaut, ou 5.1 (6 canaux) sur sortie HDMI ou AirPlay compatible.") {
            Segmented(
                label: "Audio surround 5.1",
                caption: "Stéréo par défaut, ou 5.1 (6 canaux) sur sortie HDMI ou AirPlay compatible.",
                options: [("2", "Stéréo"), ("auto", "5.1 auto")],
                selection: Binding(
                    get: { playAudioChannels == "auto" ? "auto" : "2" },
                    set: { playAudioChannels = $0; AppSettings.set(GlobalPlayPrefsLogic.audioChannelsKey, string: $0) }
                )
            )
            .padding(.horizontal, 16).padding(.vertical, 12)
        }
        separator
        switchRow("Afficher les images par seconde", "Affiche le compteur de fps en haut de l'écran pendant la partie. Modifiable aussi dans le menu en jeu.", $playShowFps) { on in
            AppSettings.set(GlobalPlayPrefsLogic.showFpsKey, string: on ? "1" : "0")
            UserDefaults.standard.set(on, forKey: "DMShowFPS")
            GameSettingsFile.clearRowAcrossGames(key: "show_fps")
        }
        separator
        switchRow("Retour tactile", "Un léger tap quand tu appuies sur un bouton à l'écran.", $playTouchHaptics) { on in
            AppSettings.set(GlobalPlayPrefsLogic.touchHapticsKey, string: on ? "1" : "0")
            GameSettingsFile.clearRowAcrossGames(key: "DM_TOUCH_HAPTICS")
        }
        separator
        found("Bouton menu en jeu", "Le bouton de menu pendant la partie : atténué, invisible jusqu'au toucher, ou caché.") {
            Segmented(
                label: "Bouton menu en jeu",
                caption: "Le bouton de menu pendant la partie : atténué, invisible jusqu'au toucher, ou caché.",
                options: [("dim", "Atténué"), ("fade", "Auto"), ("off", "Caché")],
                selection: Binding(
                    get: { playMenuButton },
                    set: { playMenuButton = $0; AppSettings.set(GlobalPlayPrefsLogic.menuButtonKey, string: $0) }
                )
            )
            .padding(.horizontal, 16).padding(.vertical, 12)
        }
        separator
        switchRow("Boutons par lettre", "Manette non Nintendo : ses boutons font ce que dit leur lettre (le A d'une manette Xbox fait A). Désactivé : ils gardent leur place.", $playPadLetters) {
            AppSettings.set(GlobalPlayPrefsLogic.padLettersKey, string: $0 ? "1" : "0")
        }
        separator
        switchRow("Appuyer pour rejoindre", "Avec plusieurs manettes : une manette devient un joueur quand tu appuies sur un bouton, au lieu de prendre un numéro dès sa connexion.", $playPressToJoin) {
            AppSettings.set(GlobalPlayPrefsLogic.padPressToJoinKey, string: $0 ? "1" : "0")
        }
        separator
        found("Zone morte des sticks", "Appliquée aux deux sticks d'une manette physique si un stick dérive au repos.", names: ["deadzone", "stick"]) {
            Segmented(
                label: "Zone morte des sticks",
                caption: "Appliquée aux deux sticks d'une manette physique si un stick dérive au repos.",
                options: [("default", "Auto"), ("5", "5 %"), ("10", "10 %"), ("15", "15 %"), ("20", "20 %"), ("30", "30 %")],
                selection: Binding(
                    get: { playStickDeadzone },
                    set: { playStickDeadzone = $0; AppSettings.set(GlobalPlayPrefsLogic.stickDeadzoneKey, string: $0) }
                )
            )
            .padding(.horizontal, 16).padding(.vertical, 12)
        }
        separator
        switchRow("Manettes Switch 2", "Active les Joy-Con 2 et la Pro Controller 2 en Bluetooth. Maintiens Sync pendant le jeu pour jumeler.", $playSw2Controllers) {
            AppSettings.set(GlobalPlayPrefsLogic.sw2ControllersKey, string: $0 ? "1" : "0")
        }
        if playSw2Controllers || searching {
            separator
            switchRow("Mouvement Switch 2", "Transmet le gyroscope des manettes Switch 2.", $playSw2Motion) {
                AppSettings.set(GlobalPlayPrefsLogic.sw2MotionKey, string: $0 ? "1" : "0")
            }
            separator
            found("Côté mouvement Joy-Con 2", "Joy-Con 2 utilisé pour le capteur de mouvement d'une paire.") {
                Segmented(
                    label: "Côté mouvement Joy-Con 2",
                    caption: "Joy-Con 2 utilisé pour le capteur de mouvement d'une paire.",
                    options: [("R", "Droit"), ("L", "Gauche")],
                    selection: Binding(
                        get: { playSw2MotionSide },
                        set: { playSw2MotionSide = $0; AppSettings.set(GlobalPlayPrefsLogic.sw2MotionSideKey, string: $0) }
                    )
                )
                .padding(.horizontal, 16).padding(.vertical, 12)
            }
            separator
            found("Boutons arrière GL / GR", "Manettes Switch 2 : ce que font les deux boutons à l'arrière.") {
                Segmented(
                    label: "Boutons arrière GL / GR",
                    caption: "Manettes Switch 2 : ce que font les deux boutons à l'arrière.",
                    options: [("auto", "Aucun"), ("zlzr", "ZL / ZR"), ("lr", "L / R"), ("l3r3", "L3 / R3")],
                    selection: Binding(
                        get: { playPadBack },
                        set: { playPadBack = $0; AppSettings.set(GlobalPlayPrefsLogic.padBackKey, string: $0) }
                    )
                )
                .padding(.horizontal, 16).padding(.vertical, 12)
            }
        }
        // Engine enables DM_VIRTUAL_NMOUSE independently of DM_SW2 (hle_hid.c).
        separator
        switchRow("Souris virtuelle Switch 2", "Émule la souris Joy-Con 2 via le tactile ou un pointeur quand le jeu la demande.", $playVirtualNmouse) {
            AppSettings.set(GlobalPlayPrefsLogic.virtualNmouseKey, string: $0 ? "1" : "0")
        }
    }

    // MARK: Build group

    private var buildGroup: some View {
        VStack(alignment: .leading, spacing: 10) {
            SectionLabel(title: "Moteur de Build")
            GroupCard { buildRows }
        }
    }

    @ViewBuilder private var buildRows: some View {
        let curPace = buildPaceSelection.wrappedValue
        found("Appliquer les réglages recommandés") {
            Button { applyRecommendedBuildSettings() } label: {
                ListRow(title: "Appliquer les réglages recommandés", symbol: "wand.and.stars", chevron: false,
                        caption: "Cadence équilibrée, cache conservé et gouverneur thermique activés ; options expérimentales coupées.")
            }.buttonStyle(.plain)
        }
        separator
        found("Cadence de build", "Doux : une tâche sur les cœurs éco, continue en arrière-plan. Équilibré : tous les cœurs (recommandé). Rapide : priorité haute (plus chaud).") {
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 6) {
                    Text("Cadence de build").font(Theme.body(14, .medium)).foregroundStyle(Theme.text)
                    InfoHintButton(
                        title: "Cadence de build",
                        message: "Doux : une tâche sur les cœurs éco, continue en arrière-plan. Équilibré : tous les cœurs (recommandé). Rapide : priorité haute (plus chaud)."
                    )
                }
                HStack(spacing: 8) {
                    ForEach([
                        ("gentle", "wind", String(localized: "Doux")),
                        ("balanced", "scalemass", String(localized: "Équilibré")),
                        ("fast", "bolt.fill", String(localized: "Rapide")),
                    ], id: \.0) { key, symbol, label in
                        let on = curPace == key
                        Button { buildPaceSelection.wrappedValue = key } label: {
                            VStack(spacing: 5) {
                                Image(systemName: symbol)
                                    .font(.system(size: 14, weight: .semibold))
                                    .foregroundStyle(on ? Theme.accent : Theme.muted)
                                HStack(spacing: 3) {
                                    Text(label)
                                        .font(Theme.body(12, .semibold))
                                        .foregroundStyle(on ? Theme.text : Theme.muted)
                                    if on {
                                        Image(systemName: "checkmark")
                                            .font(.system(size: 10, weight: .bold))
                                            .foregroundStyle(Theme.accent)
                                    }
                                }
                            }
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 10)
                            .background(
                                RoundedRectangle(cornerRadius: 12, style: .continuous)
                                    .fill(on ? Theme.accent.opacity(0.14) : Theme.ground)
                                    .overlay(
                                        RoundedRectangle(cornerRadius: 12, style: .continuous)
                                            .strokeBorder(on ? Theme.accent.opacity(0.7) : Theme.line, lineWidth: 1)
                                    )
                            )
                        }
                        .buttonStyle(.plain)
                    }
                }
            }
            .padding(.horizontal, 16).padding(.vertical, 12)
        }
        separator
        switchRow("Compilateur AIR automatique", "Compile chaque shader compatible en binaire AIR (.metallib) et bascule automatiquement en .metal sur les autres. Plus rapide au lancement et sans compilation en jeu.", $airEmit) { AppSettings.set("shader_air_emit", bool: $0) }
        separator
        switchRow("Préparer les shaders .metal après le build", "Si le compilateur AIR n'a pas pu tout couvrir, prépare automatiquement le reliquat .metal en arrière-plan dès la fin du build.", $autoShaderPrep) { AppSettings.set("auto_shader_prep", bool: $0) }
        separator
        found("Préparation des pipelines", "« Base » prépare le début du jeu : démarre vite, avec de possibles saccades dans un endroit nouveau. « Rien » lance tout de suite et prépare en jeu. « Tout » prépare toutes les listes : long la première fois (plusieurs minutes sur un gros jeu), puis plus fluide.") {
            VStack(alignment: .leading, spacing: 6) {
                Segmented(label: "Préparation des pipelines",
                          caption: "« Base » prépare le début du jeu : démarre vite, avec de possibles saccades dans un endroit nouveau. « Rien » lance tout de suite et prépare en jeu. « Tout » prépare toutes les listes : long la première fois (plusieurs minutes sur un gros jeu), puis plus fluide.",
                          options: [("none", "Rien"), ("base", "Base"), ("all", "Tout")],
                          selection: Binding(
                              get: { pipelinePrepareMode.rawValue },
                              set: { raw in
                                  let mode = PipelinePrebuildLogic.prepareMode(raw: raw)
                                  pipelinePrepareMode = mode
                                  AppSettings.set(PipelinePrebuildLogic.prepareModeKey, string: mode.rawValue)
                              }
                          ))
            }
            .padding(.horizontal, 16).padding(.vertical, 12)
        }
        separator
        switchRow(
            "Préparer les pipelines à la fin du build",
            "Prépare les pipelines selon le choix « Préparation des pipelines » juste après la traduction des shaders, au lieu du premier lancement. Désactivé quand « Préparation des pipelines » est sur « Rien ». Il faut fermer puis rouvrir l'app avant de jouer. Une seule préparation par ouverture de l'app : les autres builds se préparent au premier lancement.",
            Binding(
                get: { PipelinePrebuildLogic.effectivePostBuildEnabled(settingEnabled: buildPrebuildPipelines, prepareMode: pipelinePrepareMode) },
                set: { buildPrebuildPipelines = $0 }
            )
        ) { AppSettings.set(PipelinePrebuildLogic.settingKey, bool: $0) }
        .disabled(pipelinePrepareMode == .none)
        .opacity(pipelinePrepareMode == .none ? 0.55 : 1)
        separator
        switchRow("Garder le cache de traduction", "Un rebuild réutilise les shaders déjà traduits au lieu de tout retraduire (Ocarina sur Mac : 1 042 s → 41 s). Occupe jusqu'à 4 Go, les plus anciens sont retirés d'abord. Désactivé, il est quand même gardé si « Shaders construits avant le premier lancement » n'est pas sur « Tous ».", $keepCache) { AppSettings.set("shader_cache_keep", bool: $0) }
        separator
        found("Shaders construits avant le premier lancement", "« Tous » prépare tout le jeu : le build est plus long et prend plus de place. « Essentiels » va plus vite : les autres shaders sont traduits pendant la partie, avec de courtes pauses, et le build d'après complète la bibliothèque. S'applique au prochain build.") {
            VStack(alignment: .leading, spacing: 6) {
                Segmented(label: "Shaders construits avant le premier lancement",
                          caption: "« Tous » prépare tout le jeu : le build est plus long et prend plus de place. « Essentiels » va plus vite : les autres shaders sont traduits pendant la partie, avec de courtes pauses, et le build d'après complète la bibliothèque. S'applique au prochain build.",
                          options: [("off", "Tous"), ("seen", "Essentiels"), ("no_effects", "Sans effets")],
                          selection: Binding(get: { fastBootMode }, set: { fastBootMode = $0; AppSettings.set("fast_boot_shaders", string: $0) }))
            }
            .padding(.horizontal, 16).padding(.vertical, 12)
        }
        separator
        switchRow("Me prévenir à la fin d'un build", "Une notification quand un build ou la file se termine. iOS demande l'autorisation la première fois.", $notify) { on in
            if on { BuildQueue.requestPermission { ok in notify = ok; UIPrefs.notifyOnBuildEnd = ok; notifyDenied = !ok } } else { UIPrefs.notifyOnBuildEnd = false; notifyDenied = false }
        }
        if notifyDenied, !searching {
            // iOS asks only once: after a refusal only its Settings can turn notifications back on
            VStack(alignment: .leading, spacing: 6) {
                Text(BuildQueue.permissionDeniedMessage).font(Theme.body(12)).foregroundStyle(Theme.warn)
                    .fixedSize(horizontal: false, vertical: true)
                Button(String(localized: "Ouvrir les Réglages")) { BuildQueue.openSystemSettings() }
                    .font(Theme.body(13, .medium)).foregroundStyle(Theme.accent)
            }
            .padding(.horizontal, 16).padding(.bottom, 10)
        }
        separator
        switchRow("Estimations d'impact des réglages", "Sur la fiche d'un jeu, trois pastilles (images par seconde, chauffe, mémoire) estiment l'effet de ses réglages. Ce sont des ordres de grandeur, pas des mesures.", $impactBadges) { AppSettings.set("perf_impact_badges", bool: $0) }
        separator
        switchRow("Fermer l'app en quittant un jeu", "Désactivé : Quitter arrête le jeu et te ramène dans iBuilderNX (rouvrir l'app pour lancer un autre jeu). Activé : Quitter ferme l'app, comme avant.", $quitClosesApp) { UIPrefs.quitClosesApp = $0 }
        separator
        found("Cache de shaders : \(byteText(shaderCache))") {
            HStack {
                Text("Cache de shaders : \(byteText(shaderCache))").font(Theme.display(16, .medium)).foregroundStyle(Theme.text)
                Spacer()
                Button("Vider") { confirmClear = true }.font(Theme.body(14, .medium)).foregroundStyle(Theme.muted)
                    .padding(.horizontal, 14).frame(height: 32).background(Capsule().fill(Theme.raised)).disabled(shaderCache == 0 || busy)
            }
            .padding(.horizontal, 16).padding(.vertical, 12)
        }
        if SeedLists.store != nil {
            separator
            found("Listes de départ", SeedListsRow.caption, "Tout télécharger pour jouer hors ligne") { SeedListsRow() }
        }
        separator
        if !searching {
            DisclosureHeader(title: "Options avancées du build", subtitle: "Chauffe, taille des shaders, cache et miroir", open: $buildAdvancedOpen)
                .accessibilityIdentifier("settings-build-advanced")
        }
        if buildAdvancedOpen || searching {
            separator
            switchRow("Gouverneur thermique", "Ralentit le build dès que l'\(DeviceCompat.deviceWord) chauffe (moins de tâches, petites pauses) au lieu de rester à pleine vitesse. Activé ou non, le build attend si l'\(DeviceCompat.deviceWord) devient critique. S'applique au prochain build.", $adaptiveThermal) { AppSettings.set("adaptive_thermal", bool: $0) }
            separator
            switchRow("Barre de diagnostic en jeu", "La barre en haut de l'écran pendant la partie : temps GPU, thermique, chemin MetalFX et état de CoolBoost. Éteinte par défaut.", $gameHUD) { AppSettings.set("game_hud", bool: $0) }
            separator
            // the shared ranges of identical files are not part of this: every build makes them (`shaderpack::lib_dedup_wanted`), and unlike this they translate nothing again
            switchRow("Réduire la taille des shaders", "Allège le code des shaders : plus de shaders tiennent dans le cache de Metal. S'applique au prochain build, qui traduit de nouveau tous les shaders.", $minify) { AppSettings.set("shader_minify", bool: $0) }
            separator
            switchRow("Pré-chauffe nocturne sur chargeur", "Après un build, prépare les shaders restants quand l'\(DeviceCompat.deviceWord) est branché et n'est pas chaud, le plus souvent la nuit.", $autoOvernightPrep) { AppSettings.set("auto_overnight_prep", bool: $0) }
            separator
            switchRow("Cache de traduction en deux fichiers", "Au lieu d'environ 42 000 petits fichiers : les scans d'iOS sont plus rapides. S'applique au prochain build.", $singleFileCas) { AppSettings.set("shader_single_file_cas", bool: $0) }
            separator
            found("Dépôt de packs de shaders (.shaders.tar)") { mirrorRow }
        }
        separator
        if !searching {
            DisclosureHeader(title: "Expérimental (build)", subtitle: "Turbo Apple Silicon, traducteur optimisé", tint: Theme.warn, open: $buildExperimentalOpen)
                .accessibilityIdentifier("settings-build-experimental")
        }
        if buildExperimentalOpen || searching {
            separator
            if !searching { Label("Options expérimentales de compilation : peuvent allonger le build ou provoquer des erreurs graphiques.",
                  systemImage: "exclamationmark.triangle.fill")
                .font(Theme.body(11, .medium))
                .foregroundStyle(Theme.warn)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.horizontal, 16).padding(.vertical, 10) }
            separator
            switchRow("Turbo Apple Silicon (expérimental)", "Réécrit les boucles atomiques et active aussi la réduction des shaders et la pré-compilation Metal en parallèle. Gain non mesuré. S'applique au prochain build.", $appleTurbo) { on in
                AppSettings.set("apple_silicon_turbo", bool: on)
                let transition = TurboToggleLogic.toggle(
                    to: on,
                    current: TurboToggleLogic.State(minify: minify, pipelinedPrep: pipelinedPrep),
                    savedPrev: TurboToggleLogic.loadSaved()
                )
                if let prev = transition.savePrev {
                    TurboToggleLogic.savePrev(prev)
                }
                if transition.clearPrev {
                    TurboToggleLogic.clearPrev()
                }
                minify = transition.next.minify
                pipelinedPrep = transition.next.pipelinedPrep
                AppSettings.set("shader_minify", bool: transition.next.minify)
                AppSettings.set("pipelined_metal_prep", bool: transition.next.pipelinedPrep)
            }
            separator
            switchRow("Traducteur optimisé (expérimental)", "Shaders plus petits et plus rapides, mais un jeu construit avec peut avoir des erreurs graphiques. S'applique au prochain build ; coupe-le et reconstruis si un jeu est abîmé.", $optimized) { AppSettings.set("xlate_optimized", bool: $0) }
            separator
            switchRow("Pré-compilation Metal en parallèle", "Prépare les shaders prioritaires sur le GPU pendant que le CPU traduit le reste. Gain non mesuré.", $pipelinedPrep) { AppSettings.set("pipelined_metal_prep", bool: $0) }
            separator
            switchRow("Recherche générique de shaders (expérimental)", "Automatique par défaut quand le format des shaders d'un jeu n'est pas reconnu. Activer cette option force la recherche octet par octet sur tous les fichiers non ouverts, même pour les formats connus (build plus long). S'applique au prochain build.", $shaderCarve) { AppSettings.set("shader_carve", bool: $0) }
            separator
            switchRow("FP16 des pixel shaders (expérimental)", "Passe en demi-précision (half) les variables de couleur sûres des pixel shaders en .metal : moins de travail GPU. Les shaders compilés en AIR ne changent pas. Peut causer du banding ; coupe-le et reconstruis si un jeu est abîmé. S'applique au prochain build.", $fp16Relax) { AppSettings.set("shader_fp16_relax", bool: $0) }
            separator
            switchRow("Fusion des shaders identiques (expérimental)", "Un shader identique à un autre, au nommage près, reprend exactement le même texte : moins de compilations Metal en double. S'applique au prochain build.", $structDedup) { AppSettings.set("shader_struct_dedup", bool: $0) }
            separator
            switchRow("Shaders OpenGL gardés d'une session à l'autre (expérimental)", "Les shaders OpenGL qu'un jeu compile en jouant sont gardés, puis traduits au lancement suivant : ce qui manquait à l'écran apparaît dès la session d'après. S'applique au prochain lancement du jeu.", $glCapture) { AppSettings.set("shader_gl_capture", bool: $0) }
        }
    }

    private var buildPaceSelection: Binding<String> {
        Binding(
            get: {
                MergedSettings.BuildPaceMode.read(
                    gentleBg: gentleBg,
                    lowPerf: lowPerf,
                    parallel: parallel,
                    fast: fast
                ).rawValue
            },
            set: { raw in
                guard let mode = MergedSettings.BuildPaceMode(rawValue: raw) else { return }
                let v = MergedSettings.BuildPaceMode.values(for: mode)
                gentleBg = v.gentleBg
                lowPerf = v.lowPerf
                parallel = v.parallel
                fast = v.fast
                AppSettings.set("build_gentle_bg", bool: v.gentleBg)
                AppSettings.set("low_performance", bool: v.lowPerf)
                AppSettings.set("parallel_shaders", bool: v.parallel)
                AppSettings.set("fast_build", bool: v.fast)
                ibuilder_set_gentle_build(v.gentleBg ? 1 : 0)
                ibuilder_set_fast_build(v.fast ? 1 : 0)
            }
        )
    }

    private var mirrorRow: some View {
        VStack(alignment: .leading, spacing: 10) {
            Toggle(isOn: Binding(get: { mirrorEnabled }, set: {
                mirrorEnabled = $0
                AppSettings.set("shader_pack_mirror_enabled", bool: $0)
            })) {
                VStack(alignment: .leading, spacing: 3) {
                    Text("Dépôt de packs de shaders (.shaders.tar)").font(Theme.display(16, .medium)).foregroundStyle(Theme.text)
                    Text("Télécharge un pack déjà traduit depuis ton serveur HTTPS (avec son fichier .sha256, obligatoire) avant de lancer la traduction sur l'\(DeviceCompat.deviceWord).")
                        .font(Theme.body(12)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                }
            }
            .tint(Theme.accent)
            if mirrorEnabled {
                TextField("https://exemple.local/shaders/", text: $mirrorURL)
                    .font(.system(size: 14, design: .monospaced))
                    .foregroundStyle(Theme.text)
                    .keyboardType(.URL)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .submitLabel(.done)
                    .padding(.horizontal, 12).padding(.vertical, 9)
                    .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Theme.ground))
                    .onSubmit { AppSettings.set("shader_pack_mirror_url", string: mirrorURL.trimmingCharacters(in: .whitespacesAndNewlines)) }
                    .onChange(of: mirrorURL) { _, v in AppSettings.set("shader_pack_mirror_url", string: v.trimmingCharacters(in: .whitespacesAndNewlines)) }
                let chain = FrameworkCheck.appShaderChain
                let rawBase = mirrorURL.trimmingCharacters(in: .whitespacesAndNewlines)
                let basePrefix = rawBase.isEmpty ? "https://exemple.local/shaders" : (rawBase.hasSuffix("/") ? String(rawBase.dropLast()) : rawBase)
                let expectedPath = "\(basePrefix)/\(chain.isEmpty ? "<chain>" : chain)/<id>.shaders.tar"
                Text("Chemin attendu sur le serveur : \(expectedPath) (avec .sha256)")
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(Theme.muted)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(16)
    }

    private func switchRow(_ title: LocalizedStringKey, _ caption: LocalizedStringKey, _ value: Binding<Bool>, _ onChange: @escaping (Bool) -> Void) -> some View {
        found(title, caption) {
            HStack(spacing: 8) {
                HStack(spacing: 6) {
                    Text(title).font(Theme.body(15, .medium)).foregroundStyle(Theme.text).accessibilityHidden(true)
                    InfoHintButton(title: title, message: caption)
                }
                Spacer(minLength: 4)
                Toggle(title, isOn: Binding(get: { value.wrappedValue }, set: { value.wrappedValue = $0; onChange($0) }))
                    .labelsHidden()
                    .accessibilityLabel(title)
                    .accessibilityHint(caption)
                    .toggleStyle(SwitchToggleStyle(tint: Theme.accent))
            }
            .padding(.horizontal, 16).padding(.vertical, 11)
        }
    }

    // MARK: Search

    private var searching: Bool { !SettingsSearchLogic.words(query).isEmpty }

    /// Between two rows of a group; in the results each row brings its own.
    @ViewBuilder private var separator: some View { if !searching { Hairline() } }

    /// A setting of the screen: always there without a search, else only when one of its texts matches.
    /// `names`: proper names it is also looked up by and that are not on its row, the same in every language.
    /// Type-erased, so a list of rows stays a shallow type (see `body`).
    private func found<V: View>(_ title: LocalizedStringKey, _ caption: LocalizedStringKey? = nil, _ more: LocalizedStringKey? = nil,
                                names: [String] = [], @ViewBuilder _ content: () -> V) -> AnyView {
        if !searching {
            return AnyView(content())
        } else if SettingsSearchLogic.matches(query, texts: title.searchTexts + (caption?.searchTexts ?? []) + (more?.searchTexts ?? []) + names) {
            return AnyView(VStack(spacing: 0) {
                content()
                Hairline()
            }
            .preference(key: SettingsMatchCount.self, value: 1))
        }
        return AnyView(EmptyView())
    }

    /// A page or a card found by the search: one row that opens it.
    private func place(_ title: LocalizedStringKey, _ value: LocalizedStringKey? = nil, _ symbol: String, names: [String] = [], _ open: @escaping () -> Void) -> some View {
        found(title, value, names: names) {
            Button(action: open) { ListRow(title: title, symbol: symbol, caption: value) }.buttonStyle(.plain)
        }
    }

    private func openAdvanced(_ section: String) { advancedSection = section; showAdvanced = true }

    private var searchResults: some View {
        VStack(alignment: .leading, spacing: 10) {
            GroupCard {
                Group {
                    place("Clés", "Touche pour importer ton prod.keys", "key.fill") { page = "cles" }
                    place("Certificat", "pour jouer dans l'app", "checkmark.seal.fill", names: CertStore.allCases.map(\.name) + ["p12"]) { openAdvanced("certificat") }
                    place("Mémoire étendue", "Ce qu'iOS laisse au jeu", "memorychip.fill") { page = "cles" }
                    place("Adressage étendu", nil, "gauge.with.dots.needle.67percent") { page = "cles" }
                    place("Stockage", "Optimiser le stockage", "internaldrive") { page = "stockage" }
                }
                playPrefsRows
                buildRows
                sourceRows
                diagnosticRows
                place("Jeux compatibles", "liste & fiches", "checkmark.seal") { showCompatible = true }
                Group {
                    place("Sauvegardes", "snapshots · Exports", "clock.arrow.circlepath") { openAdvanced("sauvegardes") }
                    place("Export IPA", "signature par défaut", "shippingbox") { openAdvanced("export") }
                    place("Accessibilité", nil, "accessibility") { openAdvanced("accessibilite") }
                    place("Profils en ligne", nil, "arrow.down.circle") { openAdvanced("profils") }
                    place("Packs de profils", "hors ligne · signés", "shippingbox") { openAdvanced("packs") }
                    place("Moteur", "mise à jour sans IPA", "cpu") { openAdvanced("moteur") }
                    place("Lecteurs de formats", "hors ligne · signés", "doc.text.magnifyingglass") { openAdvanced("lecteurs") }
                    place("Accélérateurs", "ce que le moteur lit", "bolt") { openAdvanced("accel") }
                    place("Signature", nil, "signature") { openAdvanced("signature") }
                    place("Dossier Games", "dépôt direct", "folder") { openAdvanced("games") }
                    place("Diagnostic", "Copier le diagnostic", "stethoscope") { openAdvanced("diagnostic") }
                }
            }
            .opacity(matchCount == 0 ? 0 : 1)
            .onPreferenceChange(SettingsMatchCount.self) { matchCount = $0 }
            if matchCount == 0 {
                Text("Aucun réglage trouvé.").font(Theme.body(14)).foregroundStyle(Theme.muted)
                    .accessibilityIdentifier("settings-search-none")
            }
            Text("Les réglages d'un jeu (langue, image, commandes…) se cherchent sur sa fiche, dans l'onglet Réglages.")
                .font(Theme.body(12)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
        }
    }

    // MARK: Sources

    private var sourcesCard: some View {
        VStack(alignment: .leading, spacing: 10) {
            SectionLabel(title: "Sources")
            GroupCard { sourceRows }
        }
    }

    @ViewBuilder private var sourceRows: some View {
        ForEach(sources.sources) { s in
            if !searching { Button { page = "sources" } label: {
                ListRow(title: Text(verbatim: s.kind == .lan ? String(localized: "Réseau local") : s.kind == .sftp ? String(localized: "NAS (SFTP)") : s.location),
                        value: Text(verbatim: s.count == 1 ? String(localized: "\(s.name) · 1 jeu") : String(localized: "\(s.name) · \(s.count) jeux")),
                        symbol: s.kind == .lan ? "network" : s.kind == .sftp ? "externaldrive.connected.to.line.below" : "icloud")
            }.buttonStyle(.plain)
            Hairline() }
        }
        if !UIPrefs.hidden.isEmpty {
            found("Masqués de la bibliothèque") { Button { confirmShow = true } label: { ListRow(title: "Masqués de la bibliothèque", value: "\(UIPrefs.hidden.count) · les remontrer", symbol: "eye.slash") }.buttonStyle(.plain) }
            separator
        }
        found("Ajouter une source", "iCloud, NAS (SFTP), dossier") {
            Button { page = "sources" } label: {
                ListRow(title: "Ajouter une source", value: sources.sources.isEmpty ? "iCloud, NAS (SFTP), dossier" : nil, symbol: "plus")
            }.buttonStyle(.plain)
        }
        // shown while a source is chosen even when none is usable now: its « (indisponible) » line is reachable and « Désactivé » can be picked
        if !UploadStore.shared.targets.isEmpty || !autoSaveSourceId.isEmpty {
            separator
            found("Sauvegarde auto des parties", "Envoie les nouvelles copies de sauvegarde vers ta NAS ou un dossier.") {
                sourcePicker("Sauvegarde auto des parties", caption: Text("Envoie les nouvelles copies de sauvegarde vers ta NAS ou un dossier."),
                             symbol: "arrow.triangle.2.circlepath.icloud", targets: UploadStore.shared.targets, selection: $autoSaveSourceId) { value in
                    AppSettings.set(AutoSaveSync.sourceKey, string: value)
                }
            }
        }
        let nasTargets = UploadStore.shared.targets.filter { $0.kind == .sftp }
        if !nasTargets.isEmpty || !shaderSyncSourceId.isEmpty {
            separator
            found("Synchroniser les packs de shaders sur le NAS") {
                sourcePicker("Synchroniser les packs de shaders sur le NAS",
                             caption: Text("Envoie le pack de shaders de chaque jeu construit vers ta NAS, et le récupère avant de traduire les shaders sur un autre appareil ou après une réinstallation.")
                                 .fixedSize(horizontal: false, vertical: true),
                             symbol: "cpu", targets: nasTargets, selection: $shaderSyncSourceId) { value in
                    AppSettings.set(ShaderPackSyncLogic.settingKey, string: value)
                    if !value.isEmpty, AppSettings.string("shader_cache_keep") == nil {
                        keepCache = true
                        AppSettings.set("shader_cache_keep", bool: true)
                    }
                }
            }
        }
    }

    /// A row that picks the source something is sent to, or none.
    private func sourcePicker(_ title: LocalizedStringKey, caption: some View, symbol: String, targets: [GameSource], selection: Binding<String>,
                              changed: @escaping (String) -> Void) -> some View {
        let chosen = selection.wrappedValue
        return HStack(spacing: 10) {
            Image(systemName: symbol)
                .font(.system(size: 16, weight: .semibold))
                .foregroundStyle(Theme.muted)
                .frame(width: 24)
            VStack(alignment: .leading, spacing: 2) {
                Text(title).font(Theme.body(15, .medium)).foregroundStyle(Theme.text)
                caption.font(Theme.body(12)).foregroundStyle(Theme.muted)
            }
            Spacer(minLength: 8)
            Picker("", selection: selection) {
                Text("Désactivé").tag("")
                ForEach(targets) { t in
                    Text(verbatim: t.name).tag(t.id)
                }
                // a chosen source that is unusable for now (host key forgotten, password missing…) stays chosen: it is shown, not erased
                if !chosen.isEmpty, !targets.contains(where: { $0.id == chosen }), let unusable = sources.sources.first(where: { $0.id == chosen }) {
                    Text("\(unusable.name) (indisponible)").tag(unusable.id)
                }
            }
            .labelsHidden()
            .tint(Theme.accent)
            .onChange(of: chosen) { _, value in changed(value) }
        }
        .padding(.horizontal, 16).padding(.vertical, 11)
    }

    // MARK: Diagnostics

    private var diagnostics: some View {
        VStack(alignment: .leading, spacing: 10) {
            SectionLabel(title: "Diagnostics")
            GroupCard { diagnosticRows }
        }
    }

    @ViewBuilder private var diagnosticRows: some View {
        found("Langue", "La langue de l'app ; « Système » suit celle de l'\(DeviceCompat.deviceWord).") { AppLanguageRow() }
        separator
        found("Cet \(DeviceCompat.deviceWord)", "clés, certificat, mémoire") {
            Button { page = "cles" } label: { ListRow(title: "Cet \(DeviceCompat.deviceWord)", value: "clés, certificat, mémoire", symbol: DeviceCompat.deviceSymbol) }.buttonStyle(.plain)
        }
        separator
        found("Assistant de démarrage", "clés, certificat, mémoire, premier jeu") {
            Button { WelcomeRequest.shared.asked = true } label: { ListRow(title: "Assistant de démarrage", value: "clés, certificat, mémoire, premier jeu", symbol: "list.bullet.clipboard") }
                .buttonStyle(.plain).disabled(chain.running).opacity(chain.running ? 0.45 : 1)
                .accessibilityIdentifier("settings-welcome")
        }
        separator
        found("Logs") {
            Button { showLog = true } label: { ListRow(title: "Logs", value: chain.lines.isEmpty ? nil : (chain.lines.count == 1 ? String(localized: "1 ligne") : String(localized: "\(chain.lines.count) lignes")), symbol: "doc.text") }.buttonStyle(.plain)
        }
        separator
        found("Partager les logs") {
            Button { shareLogs() } label: { ListRow(title: "Partager les logs", symbol: "square.and.arrow.up") }.buttonStyle(.plain)
            if let logsMessage {
                Text(logsMessage).font(Theme.body(12)).foregroundStyle(Theme.warn)
                    .padding(.horizontal, 16).padding(.bottom, 10)
            }
        }
        separator
        found("Envoyer les logs") {
            Button { sendAirReport() } label: {
                ListRow(title: "Envoyer les logs",
                        value: buildingAirReport ? "…" : nil,
                        symbol: "envelope",
                        caption: "Un problème ? Envoie tes logs pour aider à améliorer l'app (sans données privées).")
            }.buttonStyle(.plain).disabled(buildingAirReport).accessibilityIdentifier("settings-air-report")
        }
        separator
        found("Avancé", "stockage, signature, preuves") {
            Button { showAdvanced = true } label: { ListRow(title: "Avancé", value: "stockage, signature, preuves", symbol: "slider.horizontal.3") }.buttonStyle(.plain)
        }
        separator
        found("Pourquoi ?", "moteur choisi, lancements, fins de partie") {
            Button { page = "pourquoi" } label: { ListRow(title: "Pourquoi ?", value: "moteur choisi, lancements, fins de partie", symbol: "questionmark.bubble") }.buttonStyle(.plain)
        }
        separator
        found("Labo moteur", "fonctions exportées, réglages en jeu") {
            Button { page = "labo" } label: { ListRow(title: "Labo moteur", value: "fonctions exportées, réglages en jeu", symbol: "cpu") }.buttonStyle(.plain)
        }
        separator
        found("Licences", "ce que l'app embarque", names: LicensesPage.searchNames) {
            Button { page = "licences" } label: { ListRow(title: "Licences", value: "ce que l'app embarque", symbol: "doc.plaintext") }.buttonStyle(.plain)
                .accessibilityIdentifier("settings-licenses")
        }
        separator
        found("Diagnostics cachés") { ListRow(title: "Diagnostics cachés", value: "dossier .diag de l'app", chevron: false) }
        separator
        found("Version") { ListRow(title: "Version", value: Self.versionText, chevron: false) }
    }

    /// « 1.0 (12) »: data, shown as it is.
    private static var versionText: String {
        "\(Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "?") (\(Bundle.main.infoDictionary?["CFBundleVersion"] as? String ?? "?"))"
    }

    // MARK: Actions

    private func applyRecommendedBuildSettings() {
        parallel = true
        lowPerf = false
        fast = false
        gentleBg = false
        keepCache = true
        fastBootMode = AppSettings.fastBootDefault
        adaptiveThermal = true
        airEmit = true
        autoShaderPrep = true
        singleFileCas = true
        minify = false
        pipelinedPrep = false
        appleTurbo = false
        optimized = false
        shaderCarve = false
        fp16Relax = false
        structDedup = false
        glCapture = false

        AppSettings.set("parallel_shaders", bool: true)
        AppSettings.set("low_performance", bool: false)
        AppSettings.set("fast_build", bool: false)
        ibuilder_set_fast_build(0)
        AppSettings.set("build_gentle_bg", bool: false)
        ibuilder_set_gentle_build(0)
        AppSettings.set("shader_cache_keep", bool: true)
        AppSettings.set("fast_boot_shaders", string: AppSettings.fastBootDefault)
        AppSettings.set("adaptive_thermal", bool: true)
        AppSettings.set("shader_air_emit", bool: true)
        AppSettings.set("auto_shader_prep", bool: true)
        buildPrebuildPipelines = PipelinePrebuildLogic.defaultEnabled
        AppSettings.set(PipelinePrebuildLogic.settingKey, bool: PipelinePrebuildLogic.defaultEnabled)
        pipelinePrepareMode = PipelinePrebuildLogic.defaultPrepareMode
        AppSettings.set(PipelinePrebuildLogic.prepareModeKey, string: PipelinePrebuildLogic.defaultPrepareMode.rawValue)
        AppSettings.set("shader_single_file_cas", bool: true)
        AppSettings.set("shader_minify", bool: false)
        AppSettings.set("pipelined_metal_prep", bool: false)
        AppSettings.set("apple_silicon_turbo", bool: false)
        TurboToggleLogic.clearPrev()
        AppSettings.set("xlate_optimized", bool: false)
        AppSettings.set("shader_carve", bool: false)
        AppSettings.set("shader_fp16_relax", bool: false)
        AppSettings.set("shader_struct_dedup", bool: false)
        AppSettings.set("shader_gl_capture", bool: false)
        note = (String(localized: "Réglages recommandés appliqués."), true)
    }

    /// Forgets the auto-save destination only when its source was deleted.  A source that is merely unusable for now (its SFTP host key was
    /// forgotten, its password is missing) keeps the choice: `AutoSaveSync` skips it until it is usable again.
    /// The same rule for the shader-pack NAS sync (`ShaderPackSync` skips an unusable source the same way).
    private func validateAutoSaveTarget() {
        autoSaveSourceId = validatedSourceChoice(AutoSaveSync.sourceKey)
        shaderSyncSourceId = validatedSourceChoice(ShaderPackSyncLogic.settingKey)
    }

    /// A source id saved under `key`, forgotten (and returned empty) only when that source was deleted.
    private func validatedSourceChoice(_ key: String) -> String {
        let saved = AppSettings.string(key) ?? ""
        if !saved.isEmpty && !sources.sources.contains(where: { $0.id == saved }) {
            AppSettings.set(key, string: "")
            return ""
        }
        return saved
    }

    /// `measureFree`: false after a `refresh()`, which has just published its own figure
    private func reload(measureFree: Bool = true) {
        if measureFree { library.measureFreeBytes() }
        parallel = AppSettings.bool("parallel_shaders", default: true)
        lowPerf = AppSettings.bool("low_performance", default: false)
        optimized = AppSettings.bool("xlate_optimized", default: false)
        fast = AppSettings.bool("fast_build", default: false)
        gentleBg = AppSettings.bool("build_gentle_bg", default: false)
        keepCache = AppSettings.bool("shader_cache_keep", default: false)
        adaptiveThermal = AppSettings.bool("adaptive_thermal", default: false)
        fastBootMode = AppSettings.fastBootShaders
        minify = AppSettings.bool("shader_minify", default: false)
        shaderCarve = AppSettings.bool("shader_carve", default: false)
        fp16Relax = AppSettings.bool("shader_fp16_relax", default: false)
        structDedup = AppSettings.bool("shader_struct_dedup", default: false)
        glCapture = AppSettings.bool("shader_gl_capture", default: false)
        gameHUD = AppSettings.bool("game_hud", default: false)
        pipelinedPrep = AppSettings.bool("pipelined_metal_prep", default: false)
        autoOvernightPrep = AppSettings.bool("auto_overnight_prep", default: false)
        singleFileCas = AppSettings.bool("shader_single_file_cas", default: true)
        airEmit = AppSettings.bool("shader_air_emit", default: true)
        autoShaderPrep = AppSettings.bool("auto_shader_prep", default: true)
        buildPrebuildPipelines = AppSettings.bool(PipelinePrebuildLogic.settingKey, default: PipelinePrebuildLogic.defaultEnabled)
        pipelinePrepareMode = PipelinePrebuildLogic.prepareMode(raw: AppSettings.string(PipelinePrebuildLogic.prepareModeKey))
        appleTurbo = AppSettings.bool("apple_silicon_turbo", default: false)
        mirrorEnabled = AppSettings.bool("shader_pack_mirror_enabled", default: false)
        mirrorURL = AppSettings.string("shader_pack_mirror_url") ?? ""
        playAudioMute = AppSettings.string(GlobalPlayPrefsLogic.audioMuteKey) == "1"
        playAudioMix = AppSettings.string(GlobalPlayPrefsLogic.audioMixKey) == "1"
        playAudioChannels = GlobalPlayPrefsLogic.audioChannels(global: AppSettings.string) ?? "2"
        playShowFps = InGameLiveBridge.effectiveGlobalShowFps()
        playTouchHaptics = GlobalPlayPrefsLogic.touchHaptics(global: AppSettings.string) ?? true
        playMenuButton = AppSettings.string(GlobalPlayPrefsLogic.menuButtonKey) ?? "dim"
        playPadLetters = AppSettings.string(GlobalPlayPrefsLogic.padLettersKey) == "1"
        playPressToJoin = AppSettings.string(GlobalPlayPrefsLogic.padPressToJoinKey) == "1"
        playStickDeadzone = MergedSettings.StickDeadzoneMode.normalize(AppSettings.string(GlobalPlayPrefsLogic.stickDeadzoneKey)).rawValue
        playSw2Controllers = AppSettings.string(GlobalPlayPrefsLogic.sw2ControllersKey) == "1"
        playSw2Motion = AppSettings.string(GlobalPlayPrefsLogic.sw2MotionKey) != "0"
        playSw2MotionSide = AppSettings.string(GlobalPlayPrefsLogic.sw2MotionSideKey) ?? "R"
        playPadBack = AppSettings.string(GlobalPlayPrefsLogic.padBackKey) ?? "auto"
        playVirtualNmouse = AppSettings.string(GlobalPlayPrefsLogic.virtualNmouseKey) != "0"
        notify = UIPrefs.notifyOnBuildEnd
        validateAutoSaveTarget()
        var len = 0
        let st = gameapp_identity_status(&len)
        identity = Int(st)
        haveInfo = ibuilder_address_space_info(&info) == 0
        let games = library.imports.reduce(Int64(0)) { $0 + $1.size }
        reloadGen &+= 1
        let gen = reloadGen
        Task.detached {
            let docs = Engine.documents
            let builds = Storage.totalBuildsBytes(docs: docs)
            let cache = Storage.size(of: docs.appendingPathComponent("shadercache"))
            let sh = Storage.size(of: docs.appendingPathComponent("shaders")) + cache + Storage.size(of: SeedLists.folderURL)
            let apps = Storage.exclusiveExportsBytes(docs: docs)
            let attrs = try? FileManager.default.attributesOfFileSystem(forPath: docs.path)
            let total = (attrs?[.systemSize] as? Int64) ?? 0
            await MainActor.run {
                guard reloadGen == gen else { return }
                storage = StorageBar(games: games, builds: builds, shaders: sh, apps: apps, total: total)
                shaderCache = cache
            }
        }
    }

    private func shareLogs() {
        guard !sharingLogs else { return }
        sharingLogs = true
        Task {
            // every log is read, scrubbed (LogRedactor) and zipped: seconds, off the main thread.  nil when there is no log yet (same message as PlayerHome)
            let url = await Task.detached(priority: .userInitiated) { DiagnosticLogs.zip(name: "iBuilderNX") }.value
            sharingLogs = false
            if let url { shareURL = url; logsMessage = nil } else { logsMessage = String(localized: "Il n'y a pas encore de log.") }
        }
    }

    private func sendAirReport() {
        guard !buildingAirReport else { return }
        buildingAirReport = true
        Task.detached {
            let payload = AirReportStore.preparePayload()
            await MainActor.run {
                buildingAirReport = false
                guard let payload else {
                    note = (String(localized: "Impossible de préparer les logs."), false)
                    return
                }
                if MFMailComposeViewController.canSendMail() {
                    airMailPayload = payload
                } else {
                    shareURL = payload.url
                }
            }
        }
    }
}

/// Presents iOS Mail with the redacted AIR report attached (falls back to `ShareSheet` when Mail is unavailable).
struct MailComposerSheet: UIViewControllerRepresentable {   // also the exported player's Diagnostic (PlayerSheets.swift)
    let payload: AirReportStore.Payload
    @Environment(\.dismiss) private var dismiss

    func makeCoordinator() -> Coordinator { Coordinator(url: payload.url, dismiss: dismiss) }

    func makeUIViewController(context: Context) -> MFMailComposeViewController {
        let vc = MFMailComposeViewController()
        vc.mailComposeDelegate = context.coordinator
        if let recipient = payload.recipient, !recipient.isEmpty {
            vc.setToRecipients([recipient])
        }
        vc.setSubject(payload.subject)
        vc.setMessageBody(payload.body, isHTML: false)
        if let data = try? Data(contentsOf: payload.url) {
            vc.addAttachmentData(data, mimeType: payload.mimeType, fileName: payload.fileName)
        }
        return vc
    }

    func updateUIViewController(_ uiViewController: MFMailComposeViewController, context: Context) {}

    final class Coordinator: NSObject, MFMailComposeViewControllerDelegate {
        let url: URL
        let dismiss: DismissAction
        init(url: URL, dismiss: DismissAction) {
            self.url = url
            self.dismiss = dismiss
        }

        func mailComposeController(_ controller: MFMailComposeViewController, didFinishWith result: MFMailComposeResult, error: Error?) {
            TempSweepLogic.shared([url])
            dismiss()
        }
    }
}

/// The legend under the storage bar: a coloured dot, the name, the size.
struct FlowLegend: View {
    let items: [(String, String, Color)]
    var body: some View {
        let cols = [GridItem(.adaptive(minimum: 120), alignment: .leading)]
        LazyVGrid(columns: cols, alignment: .leading, spacing: 6) {
            ForEach(Array(items.enumerated()), id: \.offset) { _, it in
                HStack(spacing: 5) {
                    Circle().fill(it.2).frame(width: 7, height: 7)
                    Text(verbatim: "\(it.0) \(it.1)").font(Theme.body(12, .medium)).foregroundStyle(Theme.muted)
                }
            }
        }
    }
}

// MARK: - Clés et certificat

struct KeysPage: View {
    @EnvironmentObject private var library: LibraryStore
    @State private var importing = false
    @State private var pickingP12 = false
    @State private var message = ""
    @State private var info = ibuilder_address_space()
    @State private var haveInfo = false
    @State private var identity = 0
    @State private var identityGeneration = 0

    var body: some View {
        let _ = identityGeneration
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                Text("Clés et certificat").font(Theme.display(28, .bold)).foregroundStyle(Theme.text)
                Theme.card(VStack(alignment: .leading, spacing: 10) {
                    check(library.keysPresent ? .good : .bad, Text(verbatim: "prod.keys"), library.keysPresent ? Self.keyCountText(Engine.keyCount) : String(localized: "manquant"))
                    let certEval = CertTeamCheck.evaluate(identityPresent: identity == 1, metadata: CertTeamCheck.loadMetadata(), inProfile: CertProfileCheck.current)
                    let certDot: Mark = certEval.health.isHealthy ? .good : (certEval.health.isProblem ? .bad : .none)
                    check(certDot, Text("Certificat de signature"), certEval.label)
                    let play = CertTeamCheck.playInApp(health: identity < 0 ? .presentUnknown : certEval.health, relaxedEnv: String(cString: gameapp_relaxed_signing_env()))
                    check(play.can == true ? .good : (play.can == false ? .bad : .warn), Text("Jouer dans iBuilderNX"), play.label)
                    if let exp = SigningInspector.current.expirationSummary {
                        check((SigningInspector.current.isExpired || SigningInspector.current.isExpiringSoon) ? .bad : .good,
                              Text("Expiration du profil"), exp)
                    }
                    let signing = SigningInspector.current
                    let incMem = signing.increasedMemory(file: haveInfo ? info.increased_memory : -1)
                    let extVA = signing.extendedAddressing(file: haveInfo ? info.extended : -1)
                    check(incMem == true ? .good : .warn, Text("Mémoire augmentée"), SigningInspector.Status.entitlementSummary(incMem))
                    check(extVA == true ? .good : .warn, Text("Adressage étendu"), SigningInspector.Status.entitlementSummary(extVA))
                    let availBytes = ibuilder_available_bytes()
                    check(.none, Text("Plafond mémoire"), availBytes > 0 ? byteText(availBytes) : "—")
                    check(.none, Text("Plus grand espace d'adresses"), haveInfo ? byteText(Int64(info.largest)) : "—")
                    check(gameapp_gpu_bc_textures() == 1 ? .good : .warn, Text("Textures BC"), gameapp_gpu_bc_textures() == 1 ? String(localized: "matériel") : String(localized: "décodées sur le CPU (plus de mémoire)"))
                })
                HStack(spacing: 10) {
                    CapsuleButton(title: "Importer prod.keys", symbol: "key", height: 48, font: 15) { importing = true }
                    CapsuleButton(title: "Importer un .p12", symbol: "key.horizontal", kind: .secondary, height: 48, font: 15) { pickingP12 = true }
                }
                OneTapCertificate()
                if !message.isEmpty { Text(message).font(Theme.body(12)).foregroundStyle(Theme.muted) }
                Text("prod.keys ouvre les fichiers de jeu ; il reste sur cet \(DeviceCompat.deviceWord) (Documents/prod.keys), il n'est jamais envoyé. Le certificat est gardé dans le Keychain de l'app, avec sa phrase (importable en 1 tap depuis SideStore, AltStore ou Feather, ou en .p12 dans Réglages › Avancé).")
                    .font(Theme.body(12)).foregroundStyle(Theme.dim)
            }
            .padding(Theme.inset)
        }
        .background(Theme.ground.ignoresSafeArea())
        .onAppear {
            haveInfo = ibuilder_address_space_info(&info) == 0
            var len = 0
            identity = Int(gameapp_identity_status(&len))
        }
        .onReceive(NotificationCenter.default.publisher(for: .identityDidChange)) { _ in
            var len = 0
            identity = Int(gameapp_identity_status(&len))
            identityGeneration &+= 1
        }
        .modifier(IdentityImports(pickingKeys: $importing, pickingP12: $pickingP12, message: $message))
    }

    enum Mark { case good, warn, bad, none }

    private static func keyCountText(_ n: Int) -> String { n == 1 ? String(localized: "1 clé") : String(localized: "\(n) clés") }

    /// `title` is a `Text` (« prod.keys » is a file name); `value` is already localized, or data.
    private func check(_ mark: Mark, _ title: Text, _ value: String) -> some View {
        let (sym, tone): (String, Color) = switch mark {
        case .good: ("checkmark", Theme.ok)
        case .warn: ("exclamationmark", Theme.warn)
        case .bad: ("xmark", Theme.error)
        case .none: ("circle.fill", Theme.dim)
        }
        return HStack(spacing: 10) {
            Image(systemName: sym).font(.system(size: mark == .none ? 5 : 12, weight: .bold)).foregroundStyle(tone).frame(width: 18)
            title.font(Theme.body(14)).foregroundStyle(Theme.text)
            Spacer()
            Text(verbatim: value).font(Theme.body(13)).foregroundStyle(tone == Theme.dim ? Theme.muted : tone).multilineTextAlignment(.trailing)
        }
    }
}

// MARK: - Sources

struct SourcesPage: View {
    @EnvironmentObject private var sources: SourceStore
    @State private var addFolder = false
    @State private var removing: GameSource?
    @State private var sftpSheet: SFTPTarget?
    /// « Envoyer… » : the source a file is being picked for, and the picker
    @State private var sendTo: GameSource?
    @State private var sendPicker = false
    @State private var sentFromHere = Set<String>()
    @ObservedObject private var uploads = UploadStore.shared

    /// the NAS sheet: a new one, or an existing one (an empty `source` is a new one)
    struct SFTPTarget: Identifiable { let id = UUID(); let source: GameSource? }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                HStack {
                    Text("Sources").font(Theme.display(28, .bold)).foregroundStyle(Theme.text)
                    InfoHintButton(
                        title: "Sources",
                        message: "Les jeux (.nsp, .xci, .nsz, .nup) de ces sources s'affichent dans la bibliothèque, grisés tant que tu ne les as pas téléchargés. Rien n'est contacté tant que tu n'ajoutes rien."
                    )
                    Spacer()
                    if !sources.sources.isEmpty {
                        if sources.refreshing {
                            RoundIconButton(symbol: "xmark", size: 38, label: "Arrêter l'actualisation") { sources.cancelRefresh() }
                        } else {
                            RoundIconButton(symbol: "arrow.triangle.2.circlepath", size: 38, label: "Actualiser") { sources.refreshAll() }
                        }
                    }
                }

                UploadsCard()

                HStack(spacing: 6) {
                    SectionLabel(title: "Dossiers : iCloud, NAS, Fichiers")
                    InfoHintButton(
                        title: "Dossiers locaux & iCloud",
                        message: "Choisis un dossier dans l'app Fichiers (iCloud Drive, Drive, Dropbox ou partage SMB). iBuilderNX garde un signet, lit le dossier et deux niveaux de sous-dossiers, et copie un jeu à la demande."
                    )
                }
                GroupCard {
                    let folders = sources.sources.filter { $0.kind == .folder }
                    ForEach(folders) { s in sourceRow(s); Hairline() }
                    if ImportMode.copyOnly {
                        ListRow(title: "Ajouter un dossier", value: "indisponible", symbol: "folder.badge.plus")
                        Text("Avec cette signature (FlareStore), iOS refuse d'ouvrir un dossier sur place. Dépose les jeux dans Fichiers › iBuilderNX › games, ou utilise le NAS SFTP.")
                            .font(Theme.body(12)).foregroundStyle(Theme.warn).fixedSize(horizontal: false, vertical: true)
                    } else {
                        Button { addFolder = true } label: { ListRow(title: "Ajouter un dossier", value: nil, symbol: "folder.badge.plus") }.buttonStyle(.plain)
                    }
                }

                HStack(spacing: 6) {
                    SectionLabel(title: "NAS (SFTP)")
                    InfoHintButton(
                        title: "NAS (SFTP)",
                        message: "Connexion chiffrée (SSH/SFTP) avec clé serveur épinglée. Le mot de passe ou la clé privée reste dans le Trousseau de cet \(DeviceCompat.deviceWord). « Envoyer… » permet aussi d'y déposer jeux, exports et sauvegardes."
                    )
                }
                GroupCard {
                    let nas = sources.sources.filter { $0.kind == .sftp }
                    ForEach(nas) { s in sourceRow(s); Hairline() }
                    Button { sftpSheet = SFTPTarget(source: nil) } label: { ListRow(title: "Ajouter une NAS…", symbol: "externaldrive.connected.to.line.below") }
                        .buttonStyle(.plain).accessibilityIdentifier("sftp-add")
                }
            }
            .padding(Theme.inset)
        }
        .background(Theme.ground.ignoresSafeArea())
        .preferredColorScheme(.dark)
        .sheet(item: $sftpSheet) { target in SFTPSetupSheet(editing: target.source).environmentObject(sources) }
        .fileImporter(isPresented: $addFolder, allowedContentTypes: [.folder]) { r in
            if case .success(let url) = r { sources.addFolder(url) }
        }
        .safeFileImporter(isPresented: $sendPicker, allowedContentTypes: [.item]) { r in
            guard case .success(let url) = r, let target = sendTo else { return }
            let name = url.lastPathComponent
            let kind: UploadKind = GameImport.isGameFile(name) ? .game : .export
            sentFromHere.insert(UploadStore.key(file: url, kind: kind))
            uploads.upload(file: url, kind: kind, to: target.id, scoped: true)
        }
        .alert(uploads.last?.ok == false ? "Envoi impossible" : "Envoi", isPresented: Binding(get: { uploads.last.map { sentFromHere.contains($0.key) } ?? false }, set: { if !$0 { uploads.last = nil } })) {
            Button("OK") { uploads.last = nil }
        } message: { Text(uploads.last?.text ?? "") }
        .alert("Retirer cette source ?", isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } }), presenting: removing) { s in
            Button("Retirer", role: .destructive) { sources.remove(s.id) }
            Button("Annuler", role: .cancel) {}
        } message: { s in Text(verbatim: sources.removalMessage(s)) }
    }

    private func sourceRow(_ s: GameSource) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 12) {
                Image(systemName: s.kind == .lan ? "network" : s.kind == .sftp ? "externaldrive.connected.to.line.below" : "icloud").foregroundStyle(Theme.muted).frame(width: 22)
                VStack(alignment: .leading, spacing: 2) {
                    Text(verbatim: s.kind == .folder ? "\(s.location) · \(s.name)" : "\(s.name) · \(s.location)").font(Theme.body(15, .medium)).foregroundStyle(Theme.text).lineLimit(2)
                    Text(verbatim: state(s)).font(Theme.body(12)).foregroundStyle(s.error == nil ? Theme.muted : Theme.error)
                    if let n = s.notice, !n.isEmpty {
                        Text(verbatim: n).font(Theme.body(11)).foregroundStyle(Theme.warn).fixedSize(horizontal: false, vertical: true)
                    }
                }
                Spacer()
            }
            HStack(spacing: 10) {
                if sources.refreshing {
                    Button("Arrêter") { sources.cancelRefresh() }.font(Theme.body(13, .semibold)).foregroundStyle(Theme.warn)
                } else {
                    Button("Actualiser") { sources.refresh(s.id) }.font(Theme.body(13, .semibold)).foregroundStyle(Theme.accent)
                }
                if uploads.targets.contains(where: { $0.id == s.id }) {
                    Button("Envoyer…") { sendTo = s; sendPicker = true }.font(Theme.body(13, .semibold)).foregroundStyle(Theme.accent)
                        .accessibilityIdentifier("source-send")
                }
                if s.kind == .sftp {
                    Button("Modifier") { sftpSheet = SFTPTarget(source: s) }.font(Theme.body(13, .semibold)).foregroundStyle(Theme.accent)
                    if s.sftp?.hostKey.isEmpty == false {
                        Button("Oublier la clé") { sources.forgetHostKey(s.id) }.font(Theme.body(13, .semibold)).foregroundStyle(Theme.warn)
                    }
                }
                Button("Retirer") { removing = s }.font(Theme.body(13, .semibold)).foregroundStyle(Theme.error)
            }
            .padding(.leading, 34)
        }
        .padding(.horizontal, 16).padding(.vertical, 12)
    }

    private func state(_ s: GameSource) -> String {
        if let e = s.error { return String(localized: "Actualisation impossible : \(e)") }
        guard let t = s.refreshed else { return String(localized: "Pas encore lu") }
        let time = t.formatted(date: .omitted, time: .shortened)
        return s.count == 1 ? String(localized: "1 fichier · actualisé \(time)") : String(localized: "\(s.count) fichiers · actualisé \(time)")
    }
}

/// The « Langue » row: « Système » (iOS's list, as Réglages › <app> › Langue sets it) or one of the shipped languages, written to the app's own
/// `AppleLanguages` (docs/LOCALIZATION.md); `Bundle.main` reads it at launch, so a change shows after a relaunch.  Shared by the app's Réglages
/// and the exported player's Réglages sheet.
struct AppLanguageRow: View {
    @State private var choice = AppLanguageLogic.choice(UserDefaults.standard.string(forKey: AppLanguageLogic.choiceKey))

    private var pending: Bool {
        let d = UserDefaults.standard
        let system = (d.array(forKey: AppLanguageLogic.defaultsKey) as? [String]) ?? Locale.preferredLanguages
        return AppLanguageLogic.needsRelaunch(choice: choice, running: Bundle.main.preferredLocalizations.first ?? "en", system: system)
    }

    var body: some View {
        Menu {
            Button { set(nil) } label: {
                if choice == nil { Label("Système", systemImage: "checkmark") } else { Text("Système") }
            }
            ForEach(AppLanguageLogic.codes, id: \.self) { code in
                Button { set(code) } label: {
                    if choice == code { Label(AppLanguageLogic.ownName(code), systemImage: "checkmark") } else { Text(verbatim: AppLanguageLogic.ownName(code)) }
                }
            }
            Divider()
            Button { BuildQueue.openSystemSettings() } label: { Label("Réglages iOS de l'app", systemImage: "gear") }
        } label: {
            ListRow(title: "Langue", value: value, symbol: "globe", chevron: true,
                    caption: pending ? "Ferme puis rouvre l'app pour changer de langue." : "La langue de l'app ; « Système » suit celle de l'\(DeviceCompat.deviceWord).")
        }
        .buttonStyle(.plain).accessibilityIdentifier("settings-language")
    }

    /// The language the app runs in (the one `Bundle.main` resolved among the shipped ones), written in that language: « English », « Français ».
    static var currentLanguageName: String {
        AppLanguageLogic.ownName(Bundle.main.preferredLocalizations.first ?? "en")
    }

    /// Display text for a language choice: the chosen language, or « Système (Français) ».
    static func displayValue(choice: String?) -> String {
        if let c = AppLanguageLogic.choice(choice) { return AppLanguageLogic.ownName(c) }
        return String(localized: "Système (\(currentLanguageName))")
    }

    /// The currently configured language label (read from UserDefaults).
    static var currentValue: String {
        displayValue(choice: UserDefaults.standard.string(forKey: AppLanguageLogic.choiceKey))
    }

    /// The row's value: the chosen language, or « Système (Français) ».
    private var value: String {
        Self.displayValue(choice: choice)
    }

    /// The choice is written: `AppleLanguages` of the app's own domain (removed for « Système »: iOS's list shows through again).
    private func set(_ code: String?) {
        let d = UserDefaults.standard
        if let list = AppLanguageLogic.appleLanguages(for: code) {
            d.set(list, forKey: AppLanguageLogic.defaultsKey)
            d.set(code, forKey: AppLanguageLogic.choiceKey)
        } else {
            d.removeObject(forKey: AppLanguageLogic.defaultsKey)
            d.removeObject(forKey: AppLanguageLogic.choiceKey)
        }
        choice = AppLanguageLogic.choice(code)
    }
}
