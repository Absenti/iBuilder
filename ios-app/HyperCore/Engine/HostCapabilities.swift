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
        case counter, consoleMode, pictureFit, lowLatency, sharpness, liveShaders, rumble, touchFeedback, padLayout, fpsCap

        /// The engine symbol the setting is applied through during a game; nil when the app does it alone (counter, live shaders) or only at launch.
        var liveSymbol: String? {
            switch self {
            case .consoleMode: return "dm_set_opmode"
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
            case .pictureFit: return String(localized: "Cadrage (ajuster / remplir)")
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

    /// The app does the fill itself when the engine lacks the fit / fill entry point.
    static func appDoesPictureFill(exported: Set<String>?) -> Bool {
        guard let exported else { return false }
        return !exported.contains("dm_front_set_picture_fit")
    }

    /// The « Labo » report: plain text, one line per symbol, to copy into a bug report.  `engine` names the engine examined (« intégré » or a short sha).
    static func reportText(_ rows: [SurfaceRow], engine: String, appVersion: String, device: String) -> String {
        let n = rows.filter(\.exported).count
        let liveRows = rows.filter(\.live)
        let liveOk = liveRows.filter(\.exported).count
        var out = "iBuilderNX — Labo moteur\n"
        out += "app \(appVersion) · \(device) · moteur \(engine)\n"
        out += "\(n)/\(rows.count) fonctions du contrat exportées ; réglages en jeu : \(liveOk)/\(liveRows.count)\n"
        out += "(« exportée » ne prouve pas que la fonction agit : seulement qu'elle existe dans ce moteur)\n\n"
        for r in rows.sorted(by: { ($0.exported ? 1 : 0, $0.symbol) < ($1.exported ? 1 : 0, $1.symbol) }) {
            out += "\(r.exported ? "✓" : "✗") \(r.symbol)\(r.live ? " [en jeu]" : "") — \(r.note)\n"
        }
        out += "\nRéglages :\n"
        let set = exportedSet(rows)
        for s in Setting.allCases {
            out += "· \(s.title) : \(availability(s, exported: set).label)\n"
        }
        return out
    }
}

/// The picture's fill done by the app (the engine without `dm_front_set_picture_fit`): the engine centres a 16:9 image inside its drawable, so a
/// drawable of the 16:9 shape that COVERS the screen fills it, its edges cropped by the screen.  Fit is the full screen (the engine pillarboxes).
enum PictureFitFallback {
    static let aspect: CGFloat = 16.0 / 9.0

    /// The layer's frame for `bounds`: the bounds themselves for fit, a centred 16:9 rect covering them for fill.
    static func frame(in bounds: CGRect, fill: Bool) -> CGRect {
        guard fill, bounds.width > 0, bounds.height > 0 else { return bounds }
        var w = bounds.width, h = bounds.height
        if w / h > aspect { h = w / aspect } else { w = h * aspect }
        return CGRect(x: bounds.midX - w / 2, y: bounds.midY - h / 2, width: w, height: h)
    }
}
