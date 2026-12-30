import Foundation

/// The chain's stage text in the player's words, for the screens only (pure: in the logic tests).
///
/// WHY.  `gameapp.stage` is English in every language: it is also a log line, and the core, `BuildClock.shaderCounter`, `PartialBuild.shadersDone` and
/// `BackgroundBuild` read it, so it stays as it is and only what is shown is translated.  The list is every text `write_stage` is given (chain.rs, rewrite.rs,
/// shaders.rs, assemble.rs, boot.rs, and the Switch 2 reader's progress in adapters.rs; the tests compare it with those files).  Any other text is shown as it is.
enum StageTextLogic {
    static func shown(_ raw: String, locale: Locale = .current) -> String {
        if raw.hasPrefix("reading the Switch 2 package (") { return switch2(raw, locale) }
        if raw.hasPrefix("reading the game package (") { return String(localized: "lecture du fichier du jeu") }
        if raw.hasPrefix("reading the dump folder (") { return String(localized: "lecture du dossier du jeu") }
        if raw.hasPrefix("deriving the profile") { return String(localized: "préparation du profil du jeu") }
        if raw.hasPrefix("rewriting the modules ("), let c = counter(raw) {
            return String(localized: "réécriture du module \(c.done) sur \(c.total) (\(c.name))")
        }
        if raw.hasPrefix("rewriting NRO modules ("), let c = counter(raw) {
            return String(localized: "réécriture du module .nro \(c.done) sur \(c.total) (\(c.name))")
        }
        if raw.hasPrefix("shaders: the library for ") { return String(localized: "shaders déjà prêts") }
        if raw.hasPrefix("shaders: reading the game's shaders through its Oodle decoder") {
            return String(localized: "lecture des shaders avec le décodeur du jeu")
        }
        if raw.hasPrefix("shaders: reading the game's shaders (") {
            guard let dlc = numbers(#" and (\d+) DLC\)$"#, raw)?.first.flatMap({ Int($0) }) else { return String(localized: "lecture des shaders du jeu") }
            return String(localized: "lecture des shaders du jeu et de \(dlc) DLC")
        }
        if raw.hasPrefix("shaders: translating for this iPhone ("),
           let n = numbers(#"\((\d+)/(\d+) shaders\)$"#, raw)?.compactMap({ Int($0) }), n.count == 2 {
            let done = n[0].formatted(.number.locale(locale)), total = n[1].formatted(.number.locale(locale))
            return String(localized: "traduction des shaders : \(done) sur \(total)")
        }
        if raw.hasPrefix("shader post-rewrites (") { return String(localized: "retouche des shaders") }
        if raw.hasPrefix("assembling the framework") { return String(localized: "assemblage du jeu") }
        if raw.hasPrefix("signing the framework") { return String(localized: "signature du jeu") }
        if raw.hasPrefix("booting the guest") { return String(localized: "démarrage du jeu…") }
        return raw
    }

    /// Why the shader preparation has nothing to do (`Plan::nothing`, prepare.rs): French in every language, so only what is shown is translated, and in French it reads
    /// as written.  Any other text is shown as it is.
    static func nothingToPrepare(_ raw: String, bundle: Bundle = .main) -> String {
        switch raw {
        case "aucun paquet de shaders pour ce jeu : construis-le d'abord": return String(localized: "aucun paquet de shaders pour ce jeu : construis-le d'abord", bundle: bundle)
        case "la bibliothèque de shaders de ce jeu est illisible : reconstruis-le": return String(localized: "la bibliothèque de shaders de ce jeu est illisible : reconstruis-le", bundle: bundle)
        case "rien à compiler : ce paquet est déjà en .metallib, pas de sources Metal": return String(localized: "rien à compiler : ce paquet est déjà en .metallib, pas de sources Metal", bundle: bundle)
        case "rien à compiler : pas de sources Metal": return String(localized: "rien à compiler : pas de sources Metal", bundle: bundle)
        default: break
        }
        if let g = numbers(#"^ce jeu n'est plus dans la bibliothèque \(pas de dossier games/(.+)\) : rien à préparer$"#, raw) {
            return String(localized: "ce jeu n'est plus dans la bibliothèque (pas de dossier games/\(g[0])) : rien à préparer", bundle: bundle)
        }
        if let g = numbers(#"^rien à préparer : ce jeu utilise la couche (.+) \((.+)\), pas de bibliothèque Metal$"#, raw) {
            return String(localized: "rien à préparer : ce jeu utilise la couche \(g[0]) (\(g[1])), pas de bibliothèque Metal", bundle: bundle)
        }
        if let g = numbers(#"^ce paquet n'a pas de bibliothèque pour la chaîne (.+) : reconstruis le jeu avec cette version de l'app$"#, raw) {
            return String(localized: "ce paquet n'a pas de bibliothèque pour la chaîne \(g[0]) : reconstruis le jeu avec cette version de l'app", bundle: bundle)
        }
        if let g = numbers(#"^rien à compiler : ce paquet est déjà en \.metallib \(AIR\) ; ses (\d+) variantes \.metal restantes sont compilées à la demande pendant le jeu$"#, raw) {
            return String(localized: "rien à compiler : ce paquet est déjà en .metallib (AIR) ; ses \(g[0]) variantes .metal restantes sont compilées à la demande pendant le jeu", bundle: bundle)
        }
        return raw
    }

    /// `reading the Switch 2 package (Game.nup): unpacking 3.4 of 12.1 GB`
    private static func switch2(_ raw: String, _ locale: Locale) -> String {
        guard let n = numbers(#"\): (.*) (\d+\.\d) of (\d+\.\d) GB$"#, raw), n.count == 3, let a = Double(n[1]), let b = Double(n[2]) else {
            return String(localized: "lecture du jeu Switch 2")
        }
        let style = FloatingPointFormatStyle<Double>.number.precision(.fractionLength(1)).locale(locale)
        let done = a.formatted(style), total = b.formatted(style)
        return n[0] == "checking the image" ? String(localized: "vérification du jeu Switch 2 : \(done) sur \(total) Go")
                                            : String(localized: "lecture du jeu Switch 2 : \(done) sur \(total) Go")
    }

    /// `(2/3: subsdk0)` at the end of the text
    private static func counter(_ raw: String) -> (done: Int, total: Int, name: String)? {
        guard let n = numbers(#"\((\d+)/(\d+): (.*)\)$"#, raw), n.count == 3, let a = Int(n[0]), let b = Int(n[1]) else { return nil }
        return (a, b, n[2])
    }

    /// What the groups of `pattern` hold in `text`, nil when it does not match.
    private static func numbers(_ pattern: String, _ text: String) -> [String]? {
        guard let re = try? NSRegularExpression(pattern: pattern),
              let m = re.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)) else { return nil }
        return (1..<m.numberOfRanges).map { Range(m.range(at: $0), in: text).map { String(text[$0]) } ?? "" }
    }
}
