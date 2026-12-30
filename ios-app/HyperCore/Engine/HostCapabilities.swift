import CoreGraphics
import Foundation

/// What the engine the app talks to can do, from `ibuilder_host_surface` (the contract `contracts/host-surface.tsv` against the engine's export trie,
/// read without loading it) and, during a game, from the loaded engine itself (`ibuilder_host_symbol`).
///
/// Pure (no FFI, no UIKit): `HostSurfaceProbe` does the calls; the logic tests compile this file alone.
///
/// The label never says « ça marche »: a symbol can be exported and do nothing (a stub).  It says what is known: exported by this engine or not,
/// changed during a game or at the next launch, or done by the app itself when the engine lacks it (the picture's fit / fill).
enum HostCapabilities {

    /// One line of the report: a contract symbol, whether the contract says it changes during a game, whether this engine exports it.
    struct SurfaceRow: Equatable {
        let symbol: String
        let live: Bool
        let exported: Bool
        let note: String
    }

    /// `symbol TAB live TAB exported TAB note` lines (the core's text); a malformed line is skipped.
    static func parse(_ text: String) -> [SurfaceRow] {
        text.split(separator: "\n", omittingEmptySubsequences: true).compactMap { line in
            let c = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            guard c.count >= 4, !c[0].isEmpty, c[1] == "0" || c[1] == "1", c[2] == "0" || c[2] == "1" else { return nil }
            return SurfaceRow(symbol: c[0], live: c[1] == "1", exported: c[2] == "1", note: c[3])
        }
    }

    static func exportedSet(_ rows: [SurfaceRow]) -> Set<String> {
        Set(rows.filter(\.exported).map(\.symbol))
    }

    /// The settings of the in-game menu and of the game's sheet, and what each one needs.
    enum Setting: String, CaseIterable {
        case counter, consoleMode, heatGears, pictureFit, lowLatency, sharpness, liveShaders, rumble, touchFeedback, padLayout, fpsCap

        /// The engine symbol the setting is applied through during a game; nil when the app does it alone (counter, live shaders) or only at launch.
        var liveSymbol: String? {
            switch self {
            case .consoleMode: return "dm_set_opmode"
            case .heatGears: return "dm_heat_gears_set"
            case .pictureFit: return "dm_front_set_picture_fit"
            case .lowLatency: return "mtl_low_latency_set"
            case .sharpness: return "mtl_present_sharp_milli_set"
            case .rumble: return "dm_haptics_set_enabled"
            case .touchFeedback: return "dm_gamepad_touch_feedback"
            case .padLayout: return "dm_pad_layout_set"
            case .counter, .liveShaders, .fpsCap: return nil
            }
        }

        var title: String {
            switch self {
            case .counter: return String(localized: "Compteur à l'écran")
            case .consoleMode: return String(localized: "Mode console (portable / docké)")
            case .heatGears: return String(localized: "Image allégée quand ça chauffe")
            case .pictureFit: return String(localized: "Cadrage (ajuster / remplir / étirer)")
            case .lowLatency: return String(localized: "Faible latence")
            case .sharpness: return String(localized: "Netteté")
            case .liveShaders: return String(localized: "Shaders à la volée")
            case .rumble: return String(localized: "Vibrations")
            case .touchFeedback: return String(localized: "Retour tactile des commandes")
            case .padLayout: return String(localized: "Disposition des boutons")
            case .fpsCap: return String(localized: "Images par seconde (plafond)")
            }
        }
    }

    enum Availability: Equatable {
        /// changed during a game, through the engine, which exports the symbol
        case live
        /// changed during a game by the app itself (the engine lacks it, or it never was the engine's)
        case liveByApp
        /// read by the engine when the game starts: applied at the next launch
        case nextLaunch
        /// the engine does not export what the setting needs: the control would do nothing
        case notExported
        /// this engine was not examined (no report yet)
        case unknown

        var label: String {
            switch self {
            case .live: return String(localized: "En direct")
            case .liveByApp: return String(localized: "En direct (fait par l'app)")
            case .nextLaunch: return String(localized: "Au prochain lancement")
            case .notExported: return String(localized: "Non exporté par ce moteur")
            case .unknown: return String(localized: "Moteur non examiné")
            }
        }
    }

    /// `exported` is the engine's set (nil: not examined).
    static func availability(_ setting: Setting, exported: Set<String>?) -> Availability {
        switch setting {
        case .counter, .liveShaders: return .liveByApp
        case .fpsCap: return .nextLaunch
        default: break
        }
        guard let sym = setting.liveSymbol else { return .liveByApp }
        guard let exported else { return .unknown }
        if exported.contains(sym) { return .live }
        // the picture's fit / fill is the one setting the app can do alone: it sizes the game's layer (`PictureFitFallback`)
        return setting == .pictureFit ? .liveByApp : .notExported
    }

    /// The « Labo » report: plain text, one line per symbol, to copy into a bug report.  `engine` names the engine examined (« intégré » or a short sha).
    static func reportText(_ rows: [SurfaceRow], engine: String, appVersion: String, device: String) -> String {
        let n = rows.filter(\.exported).count
        let liveRows = rows.filter(\.live)
        let liveOk = liveRows.filter(\.exported).count
        let inGame = String(localized: "[en jeu]")
        var out = "iBuilderNX — \(String(localized: "Labo moteur"))\n"
        out += String(localized: "app \(appVersion) · \(device) · moteur \(engine)") + "\n"
        out += String(localized: "\(n)/\(rows.count) fonctions du contrat exportées ; réglages en jeu : \(liveOk)/\(liveRows.count)") + "\n"
        out += String(localized: "(« exportée » ne prouve pas que la fonction agit : seulement qu'elle existe dans ce moteur)") + "\n\n"
        for r in rows.sorted(by: { ($0.exported ? 1 : 0, $0.symbol) < ($1.exported ? 1 : 0, $1.symbol) }) {
            out += "\(r.exported ? "✓" : "✗") \(r.symbol)\(r.live ? " \(inGame)" : "") — \(noteText(r.symbol) ?? r.note)\n"
        }
        out += "\n" + String(localized: "Réglages :") + "\n"
        let set = exportedSet(rows)
        for s in Setting.allCases {
            out += "· \(s.title) — \(availability(s, exported: set).label)\n"
        }
        return out
    }

    /// What a contract symbol is for, in the app's language.  The contract's own note (plain ASCII French) stands in for a symbol this list does
    /// not know yet; `testHostCapabilities` checks the list against `contracts/host-surface.tsv`.
    static func noteText(_ symbol: String) -> String? {
        switch symbol {
        case "dm_amiibo_name": return String(localized: "lit le nom d'un amiibo")
        case "dm_amiibo_remove": return String(localized: "retire un amiibo")
        case "dm_amiibo_scan": return String(localized: "lit un amiibo (appel ponctuel)")
        case "dm_as_holes_version": return String(localized: "laisse au système les adresses que le jeu n'utilise pas, au démarrage")
        case "dm_audio_muted": return String(localized: "dit si le son du jeu est coupé")
        case "dm_audio_reset": return String(localized: "refait les sorties audio quand iOS relance son service audio")
        case "dm_audio_route_changed": return String(localized: "prévient le moteur d'une nouvelle sortie audio")
        case "dm_audio_suspend": return String(localized: "suspend ou reprend l'audio en arrière-plan")
        case "dm_focus_set": return String(localized: "informe le jeu de la perte ou de la reprise du focus")
        case "dm_front_live_shaders_get", "dm_front_live_shaders_set": return String(localized: "mode des shaders manquants, partagé avec le menu du jeu")
        case "dm_front_pad_create": return String(localized: "crée l'écran tactile au démarrage")
        case "dm_front_pad_layout": return String(localized: "place l'écran tactile au démarrage")
        case "dm_front_pad_layout_tv": return String(localized: "place l'écran tactile, variante TV")
        case "dm_front_picture_aspect": return String(localized: "lit la forme de l'image du jeu")
        case "dm_front_picture_mode_get": return String(localized: "lit le cadrage courant")
        case "dm_front_picture_mode_set": return String(localized: "cadrage ajuster/remplir/étirer, en jeu")
        case "dm_front_set_layer": return String(localized: "la CAMetalLayer, une fois au démarrage")
        case "dm_front_set_picture_fit": return String(localized: "cadrage remplir/ajuster, en jeu")
        case "dm_front_show_fps_set": return String(localized: "met le compteur d'images du menu du jeu d'accord avec l'app")
        case "dm_front_tv_attached": return String(localized: "un écran externe est branché")
        case "dm_game_menu": return String(localized: "ouvre le menu du jeu")
        case "dm_gamepad_active": return String(localized: "réactive les manettes au retour au premier plan")
        case "dm_gamepad_inactive": return String(localized: "relâche les entrées manette à la perte du focus")
        case "dm_gamepad_opmode_changed": return String(localized: "replace l'écran tactile après un changement de mode")
        case "dm_gamepad_teardown": return String(localized: "arrête manettes, mouvement et écran tactile avant l'arrêt dans l'app")
        case "dm_gamepad_touch_feedback": return String(localized: "retour tactile de l'écran, en jeu")
        case "dm_gamepad_touch_feedback_on": return String(localized: "lit l'état du retour tactile")
        case "dm_gfx_memtrim": return String(localized: "rend la mémoire GPU (gouverneur d'échelle)")
        case "dm_gfx_suspend": return String(localized: "suspend ou reprend le rendu Metal en arrière-plan")
        case "dm_haptics_apple_init": return String(localized: "met en route les vibrations du jeu, sur le téléphone et les manettes")
        case "dm_haptics_enabled": return String(localized: "lit l'état des vibrations")
        case "dm_haptics_set_enabled": return String(localized: "vibrations, en jeu")
        case "dm_haptics_suspend": return String(localized: "rend les vibrations du jeu après une coupure du son")
        case "dm_heat_gear", "dm_heat_gears_on", "dm_heat_gears_set": return String(localized: "image allégée quand l'appareil chauffe, en jeu")
        case "dm_heat_tv": return String(localized: "l'image du jeu est sur un écran externe : elle n'est pas allégée")
        case "dm_host_probe_boot": return String(localized: "sonde du moteur au démarrage")
        case "dm_host_teardown_for_shell": return String(localized: "arrête le moteur dans l'app quand le joueur quitte (sinon l'app se ferme)")
        case "dm_lan_apply_saved_peers", "dm_lan_discovery_start": return String(localized: "multijoueur local, au démarrage")
        case "dm_lan_discovery_stop": return String(localized: "multijoueur local : arrête la découverte quand le joueur quitte")
        case "dm_lib_pack_version": return String(localized: "lit une bibliothèque de shaders dont les textes sont compressés")
        case "dm_movie_active": return String(localized: "signale l'état actif au décodeur vidéo iOS")
        case "dm_nvn_frame_count": return String(localized: "compteur d'images du HUD")
        case "dm_oe_request_exit": return String(localized: "demande au jeu d'enregistrer avant de le quitter")
        case "dm_oodle_close", "dm_oodle_decode", "dm_oodle_open": return String(localized: "décompression Oodle, par appel (moteur next)")
        case "dm_opmode": return String(localized: "lit le mode courant (docké/portable)")
        case "dm_pad_layout": return String(localized: "lit la disposition courante")
        case "dm_pad_layout_offered": return String(localized: "lit la disposition proposée par le jeu")
        case "dm_pad_layout_set": return String(localized: "disposition des boutons, en jeu")
        case "dm_romfs_set_fs_ops": return String(localized: "point d'entrée RomFS, une fois")
        case "dm_set_opmode": return String(localized: "mode docké/portable, appliqué en jeu")
        case "front_capture_stop", "front_capture_stop_closing", "front_capture_writing": return String(localized: "arrête l'enregistrement d'écran quand on quitte le jeu")
        case "front_web_close": return String(localized: "ferme la page web du jeu quand on le quitte")
        case "dm_wide_aspect_set": return String(localized: "« Format large » : la forme de l'écran qui montre le jeu, en jeu")
        case "dm_wide_frame_set": return String(localized: "« Format large » : place l'image à côté de l'encoche, les touches avec elle")
        case "guest_clock_freeze_for": return String(localized: "gèle l'horloge du jeu en arrière-plan")
        case "mtl_gpu_ms": return String(localized: "mesure GPU du HUD")
        case "mtl_link_mode_set": return String(localized: "mode de liaison de l'écran, une fois")
        case "mtl_low_latency_on": return String(localized: "lit l'état de la faible latence")
        case "mtl_low_latency_set": return String(localized: "active ou désactive la faible latence en jeu")
        case "mtl_prepare_skip": return String(localized: "passe la préparation des pipelines avant la première image")
        case "mtl_present_count": return String(localized: "compte les images affichées (temps de jeu)")
        case "mtl_present_sharp_milli_get": return String(localized: "lit la netteté courante")
        case "mtl_present_sharp_milli_set": return String(localized: "netteté (RCAS) en jeu, en millièmes")
        case "mtl_pso_prebuild_progress": return String(localized: "lit l'avancement de la préparation des pipelines en fin de build")
        case "mtl_pso_prebuild_tool": return String(localized: "prépare les pipelines connus à la fin du build")
        case "mtl_warm_pause", "mtl_warm_thermal_pause": return String(localized: "met en pause ou reprend le préchauffage des pipelines")
        case "mtl_warm_stop": return String(localized: "arrête la préparation des pipelines en sauvegardant ce qui est fait")
        case "nvn_live_ready", "nvn_live_set": return String(localized: "couche NVN live, une fois")
        case "save_sync_flush": return String(localized: "écrit la sauvegarde avant la suspension")
        case "save_sync_report_user": return String(localized: "compare la sauvegarde locale et iCloud (DMSYNC1)")
        default: return nil
        }
    }
}

/// How the game's picture takes the screen: the `picture` row of settings.tsv; the raw value is the engine's (`dm_front_picture_mode_set`).
enum PictureMode: Int32, CaseIterable {
    case fit = 0, fill = 1, stretch = 2

    var row: String { ["fit", "fill", "stretch"][Int(rawValue)] }
    init?(row: String) {
        guard let m = Self.allCases.first(where: { $0.row == row }) else { return nil }
        self = m
    }
    /// The next choice, round and round (a controller's left / right on the in-game row).
    func stepped(_ delta: Int) -> PictureMode {
        let n = Self.allCases.count
        return Self.allCases[((Int(rawValue) + delta) % n + n) % n]
    }
}

/// The picture's framing done by the app (the engine without `dm_front_set_picture_fit`): the engine centres the game's image inside its drawable, so a
/// drawable of the image's shape that COVERS the screen fills it, its edges cropped by the screen.  Fit is the full screen (the engine pillarboxes).
/// Stretch keeps the view full screen with a drawable of the image's shape: no bar in it, and Core Animation scales it to the screen.
enum PictureFitFallback {
    static let defaultAspect: CGFloat = 16.0 / 9.0

    /// Stretch is for a screen held in landscape: upright, a 16:9 image would be three times too tall.
    static func stretches(_ mode: PictureMode, in bounds: CGRect) -> Bool { mode == .stretch && bounds.width > bounds.height && bounds.height > 0 }

    /// The drawable's size, in pixels, of a view of `size` pixels whose drawable keeps the image's shape (`aspect` 0: the view's own).
    static func drawableSize(_ size: CGSize, aspect: CGFloat) -> CGSize {
        guard aspect > 0, size.width > 0, size.height > 0 else { return size }
        return size.width / size.height > aspect ? CGSize(width: (size.height * aspect).rounded(), height: size.height)
                                                 : CGSize(width: size.width, height: (size.width / aspect).rounded())
    }

    /// The layer's frame for `bounds`: the bounds themselves for fit and stretch, a centred rect of the image's shape covering them for fill.
    static func frame(in bounds: CGRect, mode: PictureMode, aspect: CGFloat = defaultAspect) -> CGRect {
        guard mode == .fill, aspect > 0, bounds.width > 0, bounds.height > 0 else { return bounds }
        var w = bounds.width, h = bounds.height
        if w / h > aspect { h = w / aspect } else { w = h * aspect }
        return CGRect(x: bounds.midX - w / 2, y: bounds.midY - h / 2, width: w, height: h)
    }

    /// Custom landscape viewport (`DM_VIEWPORT_CUSTOM`, matching `DmLayout.h` `dm_layout_custom_picture`):
    /// scales the aspect-fitted landscape picture to `0.60...1.00` and moves it within `bounds` by signed
    /// fractions of available travel (`-1` left/top, `0` center, `+1` right/bottom). Portrait stays fitted.
    static func customLandscapeFrame(
        in bounds: CGRect,
        scale rawScale: CGFloat,
        x rawX: CGFloat,
        y rawY: CGFloat,
        aspect: CGFloat = defaultAspect
    ) -> CGRect {
        guard bounds.width > bounds.height, aspect > 0, bounds.height > 0 else { return bounds }
        let scale = rawScale.isFinite ? min(max(rawScale, 0.60), 1.00) : 1.00
        let x = rawX.isFinite ? min(max(rawX, -1.00), 1.00) : 0.0
        let y = rawY.isFinite ? min(max(rawY, -1.00), 1.00) : 0.0
        let fitW = bounds.width / bounds.height > aspect ? bounds.height * aspect : bounds.width
        let fitH = fitW / aspect
        let w = fitW * scale
        let h = fitH * scale
        let freeX = max(bounds.width - w, 0)
        let freeY = max(bounds.height - h, 0)
        return CGRect(
            x: bounds.minX + freeX * (1 + x) / 2,
            y: bounds.minY + freeY * (1 + y) / 2,
            width: w,
            height: h
        )
    }
}
