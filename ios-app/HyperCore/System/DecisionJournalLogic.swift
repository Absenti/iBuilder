import Foundation

/// « Pourquoi ? »: the decisions journal the core keeps (`Documents/gameapp.decisions.tsv`, its `.1`: `hc_core::decisions`; `RunJournal` adds the
/// `exit` lines), read back and said in plain words.  Pure (no FFI, no UI): in the logic tests.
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
        case "exit":
            let last = v("stage")
            // a game's last stage is always its start: only a build's says something
            let stage = last.contains("booting the guest") ? "" : last.split(separator: ":", maxSplits: 1).last?.trimmingCharacters(in: .whitespaces) ?? ""
            return (String(localized: "Fin du run précédent"),
                    runEnd(v("run")) + (stage.isEmpty ? "" : "\n" + String(localized: "Dernière étape : \(StageTextLogic.shown(stage))")))
        default:
            return (e.kind, raw(e))
        }
    }

    /// How a run that left its marker ended (`RunJournal.Verdict.kind`, the `run=` of an `exit` line), in a sentence.
    static func runEnd(_ kind: String) -> String {
        switch kind {
        case "fin conçue": String(localized: "Le run précédent s'est arrêté comme prévu (arrêt demandé).")
        case "fin joueur": String(localized: "Le run précédent s'est terminé par une sortie de jeu.")
        case "fin sans sortie propre": String(localized: "Le run précédent s'est arrêté sans sortie propre : il a probablement été tué pendant l'arrêt.")
        case "faute dans l'invité": String(localized: "Le run précédent a planté dans le code du jeu (voir le log invité).")
        case "sortie du jeu": String(localized: "Le jeu a terminé de lui-même (svcExitProcess).")
        case "plus de place": String(localized: "Le moteur a arrêté le jeu : il n'y avait plus assez de place sur l'appareil. Libère de l'espace, puis relance le jeu.")
        case "tué ou inconnu": String(localized: "Le run précédent a été tué par le système ou s'est arrêté sans rien écrire : mémoire (Jetsam), suspension, ou chien de garde iOS.")
        default: kind
        }
    }

    /// The line's facts as they are.
    static func raw(_ e: Entry) -> String {
        e.fields.map { "\($0.0)=\($0.1)" }.joined(separator: " · ")
    }
}
