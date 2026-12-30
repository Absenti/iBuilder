import Foundation

/// Format readers installed over the air (docs/OTA-READERS.md): what the core says of a pack (`ibuilder_readers_*`), and what a build is told.  Pure: in the logic tests.
enum FormatReadersLogic {
    struct Reader: Decodable, Identifiable, Equatable {
        let name: String
        let revision: Int
        let title: String
        var id: String { name }
    }

    /// A pack, installed or picked; its publisher's fields are those of an engine pack (`HostStore.Assessment`).
    struct Pack: Decodable, Identifiable, Equatable {
        let title: String
        let version: Int
        /// `AAAA-MM-JJ`, the publisher's
        let created: String
        let readers: [Reader]
        let publisher: String
        let publisherShort: String
        let publisherGroups: String
        let publisherKey: String
        let trusted: Bool
        let trustedName: String
        let othersTrusted: Int
        let lookalike: String
        /// a picked pack: the version it takes the place of
        let replaces: Int?
        /// an installed one: the version kept beside it
        let previous: Int?
        var id: String { publisher }
    }

    /// A file of the packs' folder that is not one (damaged: never used), and the core's reason
    struct Refused: Decodable, Identifiable, Equatable {
        let file: String
        let kind: String
        let why: String
        var id: String { file }
    }

    /// The installed packs, and the files that are not used
    struct State: Decodable, Equatable {
        var packs: [Pack] = []
        var refused: [Refused] = []
    }

    /// A refusal of the core (`kind` on the first line, then its reason in French: ibuilder.h), said in the player's language.
    static func refusal(_ answer: String) -> String {
        let parts = answer.split(separator: "\n", maxSplits: 1, omittingEmptySubsequences: false).map(String.init)
        return parts.count == 2 ? refusal(kind: parts[0], why: parts[1]) : answer
    }

    static func refusal(kind: String, why: String) -> String {
        switch kind {
        case "signature": return String(localized: "Ce pack est refusé : sa signature n'est pas bonne. Il est abîmé, ou quelqu'un l'a modifié.")
        case "cut": return String(localized: "Ce pack est incomplet : télécharge-le de nouveau.")
        case "version": return String(localized: "Ce pack demande une version plus récente de l'app.")
        case "other": return String(localized: "Ce fichier n'est pas un pack de lecteurs de formats.")
        case "big": return String(localized: "Ce fichier est trop gros pour un pack de lecteurs.")
        case "older": return String(localized: "Une version aussi récente, ou plus récente, de ces lecteurs est déjà installée. Supprime-la d'abord si tu veux vraiment ce pack.")
        case "name": return String(localized: "Un de ces lecteurs est déjà fourni par un autre éditeur : supprime d'abord son pack.")
        case "io": return String(localized: "Le fichier n'a pas pu être lu.")
        default: return String(localized: "Ce pack de lecteurs est refusé : \(why)")
        }
    }

    static func decode<T: Decodable>(_ type: T.Type, _ json: String) -> T? {
        let d = JSONDecoder()
        d.keyDecodingStrategy = .convertFromSnakeCase
        return try? d.decode(type, from: Data(json.utf8))
    }

    /// The build's `format_readers` row: the publishers of the installed packs the player still trusts.  nil: no row, and the core loads no reader but its own.
    static func configLine(_ packs: [Pack]) -> String? {
        let trusted = packs.filter(\.trusted).map(\.publisher)
        return trusted.isEmpty ? nil : "format_readers=" + trusted.joined(separator: " ")
    }

    /// Said in French in the Build log after the core's lines on a game without shaders (`no reader for <file> ...`, one a kind).
    static func logLine(_ text: String) -> String? {
        guard text.hasPrefix("stage 3 shaders: the game ships no shader this split reads") else { return nil }
        return "shaders : aucun trouvé dans ce jeu. Les lignes « no reader for » ci-dessus nomment ses fichiers inconnus (taille, premiers octets) : c'est ce qu'il faut pour écrire un lecteur de formats"
    }
}

/// The core's text answers (`ibuilder.h`) are cut to the buffer they are given, and return the length the whole text needs.  A cut JSON reads as nothing: the packs
/// left Réglages and no downloaded reader was used by a build.  Pure: in the logic tests.
enum CoreTextLogic {
    static let room = 256 * 1024

    /// `call` into `first` bytes; a text that did not fit is asked again with what it needs.  `again`: false for a call that writes something: it is made once.
    static func read(first: Int = room, again: Bool = true, _ call: (UnsafeMutablePointer<CChar>, Int32) -> Int32) -> (rc: Int32, text: String) {
        var buf = [CChar](repeating: 0, count: first)
        var rc = call(&buf, Int32(buf.count))
        // twice: what is read may have grown between two asks
        for _ in 0..<2 where again && Int(rc) >= buf.count {
            buf = [CChar](repeating: 0, count: Int(rc) + 1)
            rc = call(&buf, Int32(buf.count))
        }
        return (rc, String(cString: buf))
    }
}
