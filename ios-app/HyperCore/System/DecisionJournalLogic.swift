import Foundation

/// « Pourquoi ? »: the decisions journal the core keeps (`Documents/gameapp.decisions.tsv`, its `.1`: `hc_core::decisions`), read back and said in
/// plain words.  Pure (no FFI, no UI): the logic tests compile this file alone.
///
/// A line is `<unix> TAB <kind> TAB key=value …`.  The words below only restate what a line says; a kind or a value this code does not know is
/// shown as it is, never guessed.
enum DecisionJournalLogic {
    struct Entry: Equatable, Identifiable {
        let at: Date
        let kind: String
        let fields: [(String, String)]
        /// position in the journal (oldest first): two lines of the same second stay distinct
        let index: Int
        var id: Int { index }

        func value(_ key: String) -> String? { fields.first { $0.0 == key }?.1 }

        static func == (a: Entry, b: Entry) -> Bool {
            a.at == b.at && a.kind == b.kind && a.index == b.index && a.fields.map(\.0) == b.fields.map(\.0) && a.fields.map(\.1) == b.fields.map(\.1)
        }
    }

    static let fileName = "gameapp.decisions.tsv"

    /// The `.1` then the current file, as one text: the journal oldest first.
    static func files(in documents: URL) -> [URL] {
        [documents.appendingPathComponent(fileName + ".1"), documents.appendingPathComponent(fileName)]
    }

    static func parse(_ text: String) -> [Entry] {
        var out: [Entry] = []
        for line in text.split(separator: "\n", omittingEmptySubsequences: true) {
            let parts = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            guard parts.count >= 2, let secs = Int64(parts[0].trimmingCharacters(in: .whitespaces)), !parts[1].isEmpty else { continue }
            let fields: [(String, String)] = parts.dropFirst(2).compactMap { p in
                guard let eq = p.firstIndex(of: "=") else { return nil }
                return (String(p[..<eq]), String(p[p.index(after: eq)...]))
            }
            out.append(Entry(at: Date(timeIntervalSince1970: TimeInterval(secs)), kind: parts[1], fields: fields, index: out.count))
        }
        return out
    }

    /// The most recent first, at most `limit`.
    static func recent(_ entries: [Entry], limit: Int = 50) -> [Entry] {
        Array(entries.reversed().prefix(max(0, limit)))
    }

    /// A title and an explanation for one line.
    static func explain(_ e: Entry) -> (title: String, detail: String) {
        let v = { (k: String) in e.value(k) ?? "" }
        switch e.kind {
        case "app":
            return (String(localized: "App démarrée"), String(localized: "Version \(v("version")) sur \(v("device"))."))
        case "engine":
            if e.value("run") == "reconciled" {
                switch v("outcome") {
                case "confirmed":
                    return (String(localized: "Moteur confirmé"), String(localized: "Le moteur \(v("engine")) est gardé : une partie s'est terminée normalement avec lui."))
                case "rolled back":
                    return (String(localized: "Moteur retiré"), String(localized: "Le moteur \(v("engine")) a été remplacé après des fins anormales (\(v("why")))."))
                default:
                    let note = v("note")
                    return (String(localized: "Moteur gardé, sans verdict"),
                            note.isEmpty ? String(localized: "Le moteur \(v("engine")) reste en place : la partie précédente ne permet pas de conclure.")
                                         : String(localized: "Le moteur \(v("engine")) reste en place : \(note)"))
                }
            }
            switch v("use") {
            case "bundled":
                return (String(localized: "Moteur intégré utilisé"), String(localized: "Aucun moteur installé n'est actif."))
            case "active":
                return (String(localized: "Moteur installé utilisé"), String(localized: "Le moteur actif \(v("label")) (\(v("engine"))) a été chargé."))
            case "fallen back":
                let to = v("to") == "bundled" ? String(localized: "le moteur intégré") : v("to")
                return (String(localized: "Retour à un autre moteur"), String(localized: "Le moteur \(v("from")) a été écarté au profit de \(to) : \(v("why"))"))
            default:
                return (String(localized: "Choix du moteur"), raw(e))
            }
        case "launch":
            let what: String
            switch v("kind") {
            case "Nothing": what = String(localized: "Rien n'a été lancé automatiquement.")
            case "Run": what = String(localized: "Une demande en attente a été lancée une fois.")
            case "ContinueBuild": what = String(localized: "La construction a repris là où elle s'était arrêtée.")
            case "BootOnly": what = String(localized: "Le jeu déjà construit a été démarré.")
            default: what = raw(e)
            }
            let why = v("interrupted") == "yes" ? " " + String(localized: "La partie précédente avait été interrompue : rien ne repart tout seul, pour éviter une boucle.") : ""
            return (String(localized: "Lancement"), what + why)
        case "exit":
            let what: String
            switch v("run") {
            case "DesignedEnd": what = String(localized: "Fin prévue (limite de temps), sortie propre.")
            case "PlayerEnd": what = String(localized: "Tu as quitté le jeu ; la sortie s'est terminée proprement.")
            case "GuestExit": what = String(localized: "Le jeu s'est arrêté de lui-même (svcExitProcess), ce n'est pas un plantage de l'app.")
            case "DesignedEndWithoutCleanExit": what = String(localized: "Arrêt demandé, mais la sortie du jeu ne s'est pas terminée.")
            case "FaultInGuest": what = String(localized: "Le jeu a planté (un signal dans le jeu lui-même).")
            case "KilledOrUnknown": what = String(localized: "Arrêt sans trace : iOS a probablement fermé l'app (mémoire, chaleur) ou elle a été tuée.")
            default: what = raw(e)
            }
            let stage = v("stage")
            return (String(localized: "Fin de la partie précédente"), stage.isEmpty || stage == "(none)" ? what : what + "\n" + String(localized: "Dernière étape : \(stage)"))
        default:
            return (e.kind, raw(e))
        }
    }

    /// The line's facts as they are.
    static func raw(_ e: Entry) -> String {
        e.fields.map { "\($0.0)=\($0.1)" }.joined(separator: " · ")
    }
}
