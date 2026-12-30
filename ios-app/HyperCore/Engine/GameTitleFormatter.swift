import Foundation

/// Cleans raw Switch / NAS / scene filenames into human-readable game titles and extracts
/// dotted version tags (`v4.0.0`, `v1.2.1`) for metadata subtitles.
enum GameTitleFormatter {
    private static let archiveExtensions: Set<String> = ["nsp", "xci", "nsz", "xcz", "nup", "ibz"]
    private static let preservedDotPrefixes: Set<String> = ["dr", "mr", "mrs", "ms", "st", "jr", "sr", "vs"]

    private static let titleIdRegexes: [NSRegularExpression] = [
        #"\[(0[14]00[0-9A-Fa-f]{12})\]"#,
        #"\((0[14]00[0-9A-Fa-f]{12})\)"#,
        #"(?<![A-Za-z0-9])(0[14]00[0-9A-Fa-f]{12})(?![A-Za-z0-9])"#,
    ].compactMap { try? NSRegularExpression(pattern: $0, options: []) }

    /// « [1008f6008c5f001] »: an id written without its leading 0 (brackets or parentheses only).
    private static let shortTitleIdRegex = try? NSRegularExpression(pattern: #"[\[(]([14]00[0-9A-Fa-f]{12})[\])]"#, options: [])

    private static let versionRegex: NSRegularExpression? = try? NSRegularExpression(
        pattern: #"(?<![A-Za-z0-9])v(\d+\.\d+(?:\.\d+)*)"#,
        options: [.caseInsensitive]
    )

    private static let parenthesisRegex = try? NSRegularExpression(pattern: #"\(([^)]*)\)"#, options: [])

    /// Letters with dots between them ("A.I.", "U.S.A."), kept as they are by `replaceSeparatorDots`.
    private static let initialismRegex = try? NSRegularExpression(pattern: #"(?<![A-Za-z0-9])[A-Za-z]\.(?:[A-Za-z]\.)+"#, options: [])

    /// `cleanTitle` by raw name: the shelf asks for the same names at every rebuild.  `NSCache` is safe from any thread, bounded, and compares the names byte for byte.
    private static let cleaned: NSCache<NSString, NSString> = {
        let c = NSCache<NSString, NSString>()
        c.countLimit = 8192
        return c
    }()

    /// Extracts a 16-hex-digit Switch title ID (`0100...` / `0400...`) from brackets, parentheses,
    /// or bare alphanumeric-bounded positions.
    static func titleId(in name: String) -> String? {
        let range = NSRange(name.startIndex..<name.endIndex, in: name)
        for regex in titleIdRegexes {
            if let match = regex.firstMatch(in: name, options: [], range: range),
               match.numberOfRanges >= 2,
               let idRange = Range(match.range(at: 1), in: name) {
                return String(name[idRange]).uppercased()
            }
        }
        if let match = shortTitleIdRegex?.firstMatch(in: name, options: [], range: range), let idRange = Range(match.range(at: 1), in: name) {
            return "0" + name[idRange].uppercased()
        }
        return nil
    }

    /// A cached title (`name.txt`) that is a misread title table: it has the replacement character, which nobody types. Nothing else counts (`hc_core::nacp::looks_corrupt_title`): emoji
    /// joiners, invisible marks and line breaks are in names people wrote.
    static func isCorruptTitle(_ s: String) -> Bool { s.unicodeScalars.contains("\u{FFFD}") }

    /// The cached title without the spaces around it; nil when it is empty or misread.
    static func validCachedTitle(_ raw: String?) -> String? {
        guard let t = raw?.trimmingCharacters(in: .whitespacesAndNewlines), !t.isEmpty, !isCorruptTitle(t) else { return nil }
        return t
    }

    /// The game's titles in the other languages: `name.auto` after its first line, which is the title the app wrote (`ibuilder_pipeline::profile::AUTO_NAME_FILE`).
    static func otherTitles(auto: String?) -> [String] {
        (auto ?? "").split(whereSeparator: \.isNewline).dropFirst().map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
    }

    /// Extracts a dotted version tag such as `"v4.0.0"` or `"v1.2"` from a raw filename/title.
    /// Raw integer build numbers like `[v0]` or `[v65536]` are ignored.
    static func extractVersion(_ raw: String) -> String? {
        guard let regex = versionRegex else { return nil }
        let range = NSRange(raw.startIndex..<raw.endIndex, in: raw)
        guard let match = regex.firstMatch(in: raw, options: [], range: range),
              let fullRange = Range(match.range, in: raw) else {
            return nil
        }
        return "v" + raw[fullRange].dropFirst()
    }

    /// Formats a raw filename or title into a clean display title:
    /// - `"Example.Game.2.Deluxe_(v4.0.0_&_DLC)_(US)_SuperXCI-GRP"` -> `"Example Game 2 Deluxe"`
    /// - `"South Park The Fractured but Whole (14.10 GB)"` -> `"South Park The Fractured but Whole"`
    /// - `"Hollow Knight [0100633007D48000][v0]"` -> `"Hollow Knight"`
    static func cleanTitle(_ raw: String) -> String {
        if let done = cleaned.object(forKey: raw as NSString) { return done as String }
        let title = cleanTitleUncached(raw)
        cleaned.setObject(title as NSString, forKey: raw as NSString)
        return title
    }

    private static func cleanTitleUncached(_ raw: String) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return raw }

        var s = trimmed

        // 1. Strip trailing known archive extension if present.
        let ext = (s as NSString).pathExtension.lowercased()
        if archiveExtensions.contains(ext) {
            s = (s as NSString).deletingPathExtension
        }

        // 2. Strip all bracketed tags like [0100ABCDEF012000], [v0], [NSW].
        s = s.replacingOccurrences(of: #"\s*\[[^\]]*\]"#, with: " ", options: .regularExpression)

        // 3. Strip parenthesized metadata blocks (version, DLC, region, size, language, release tags).
        s = stripMetadataParentheses(s)

        // 4. Replace underscores with spaces and separator dots between words before release-tag stripping.
        s = s.replacingOccurrences(of: "_", with: " ")
        s = replaceSeparatorDots(s)

        // 5. Strip bare Switch title IDs.
        s = s.replacingOccurrences(of: #"(?<![A-Za-z0-9])0[14]00[0-9A-Fa-f]{12}(?![A-Za-z0-9])"#, with: " ", options: .regularExpression)

        // 6. Strip trailing release/scene tags like "SuperXCI-GRP", "SuperXCI", "XCI-GRP", "NSW-GRP" (never bare "Switch"),
        //    followed by trailing version tags (dotted "v1.3.0" case-insensitively, or lowercase "v65536" so "V3" in titles stays).
        s = s.replacingOccurrences(
            of: #"(?:^|[\s\-·]+)(?:SuperXCI|XCI|NSP|NSZ|NUP|NSW|NX)(?:[\s\-]+[A-Z0-9]+)*$"#,
            with: "",
            options: [.regularExpression, .caseInsensitive]
        )
        s = s.replacingOccurrences(
            of: #"(?:^|\s+)(?:v\d+\.\d+(?:\.\d+)*|[v]\d+)$"#,
            with: "",
            options: .regularExpression
        )
        s = s.replacingOccurrences(
            of: #"(?:^|\s+)v\d+\.\d+(?:\.\d+)*$"#,
            with: "",
            options: [.regularExpression, .caseInsensitive]
        )

        // 7. Collapse whitespace and strip trailing stray punctuation.
        s = s.replacingOccurrences(of: #"\s+"#, with: " ", options: .regularExpression)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        s = s.replacingOccurrences(of: #"[\s\-·_&]+$"#, with: "", options: .regularExpression)
            .trimmingCharacters(in: .whitespacesAndNewlines)

        return s.isEmpty ? raw : s
    }

    private static func stripMetadataParentheses(_ input: String) -> String {
        guard let regex = parenthesisRegex else {
            return input
        }
        let ns = input as NSString
        let matches = regex.matches(in: input, options: [], range: NSRange(location: 0, length: ns.length))
        guard !matches.isEmpty else { return input }

        var out = input
        for match in matches.reversed() {
            guard match.numberOfRanges >= 2,
                  let wholeRange = Range(match.range(at: 0), in: out),
                  let innerRange = Range(match.range(at: 1), in: out) else {
                continue
            }
            let inner = String(out[innerRange])
            if isMetadataParen(inner) {
                out.replaceSubrange(wholeRange, with: " ")
            }
        }
        return out
    }

    private static func isMetadataParen(_ inner: String) -> Bool {
        let norm = inner.replacingOccurrences(of: "_", with: " ")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if norm.isEmpty { return true }
        let patterns = [
            #"^v?\d+(?:\.\d+)+"#,
            #"^v\d+$"#,
            #"^[0-9A-Fa-f]{16}$"#,
            #"\bALL\s*DLC\b"#,
            #"\bDLC\b"#,
            #"\b(?:Update|Upd|Base|SuperXCI|XCI|NSP|NSZ|NUP|NSW|NX)\b"#,
            #"^\d+(?:[.,]\d+)?\s*(?:GB|MB|TB|Go|Mo|To)$"#,
            #"^(?:EU|US|JP|USA|EUR|JPN|FR|DE|ES|IT|EN|UK|KOR|CHN|ASIA|WORLD|MULTI\d*)(?:\s*[,+/&]\s*(?:EU|US|JP|USA|EUR|JPN|FR|DE|ES|IT|EN|PT|RU|JA|KO|ZH|WORLD|MULTI\d*))*$"#,
            #"^(?:En|Fr|De|Es|It|Ja|Ko|Zh|Pt|Ru|Nl)(?:\s*,\s*(?:En|Fr|De|Es|It|Ja|Ko|Zh|Pt|Ru|Nl))+$"#,
        ]
        for pat in patterns {
            if norm.range(of: pat, options: [.regularExpression, .caseInsensitive]) != nil {
                return true
            }
        }
        return false
    }

    private static func replaceSeparatorDots(_ input: String) -> String {
        // Protect ellipsis and single-letter dotted initialisms (e.g. "A.I.", "U.S.A.") before touching single dots.
        let ellipsisToken = "\u{E000}"
        var s = input.replacingOccurrences(of: "...", with: ellipsisToken)
        var initialisms: [String] = []
        if let regex = initialismRegex {
            let ns = s as NSString
            let matches = regex.matches(in: s, options: [], range: NSRange(location: 0, length: ns.length))
            for (idx, m) in matches.reversed().enumerated() {
                if let r = Range(m.range, in: s) {
                    let token = "\u{E001}\(idx)\u{E002}"
                    initialisms.append(String(s[r]))
                    s.replaceSubrange(r, with: token)
                }
            }
        }
        let chars = Array(s)
        var out = ""
        out.reserveCapacity(chars.count)

        for i in chars.indices {
            let ch = chars[i]
            guard ch == "." else {
                out.append(ch)
                continue
            }
            let prev = i > 0 ? chars[i - 1] : nil
            let next = i + 1 < chars.count ? chars[i + 1] : nil
            // Keep decimal numbers like "1.5" only if surrounded by digits when not a version,
            // wait — in game filenames, "8.Deluxe" or "Mario.Kart" has letters; keep "2.5" if both sides are digits?
            // Actually "1.2" or "2.5" in titles like "Kingdom.Hearts.1.5" or "2.8" is a decimal!
            let prevIsDigit = prev?.isNumber == true
            let nextIsDigit = next?.isNumber == true
            if prevIsDigit && nextIsDigit {
                out.append(".")
                continue
            }
            // Preserve abbreviations like "Dr. Kawashima" or "vs. Capcom".
            let wordBefore = trailingASCIIWord(in: out).lowercased()
            if preservedDotPrefixes.contains(wordBefore) && (next == nil || next == " " || next?.isLetter == true || next?.isNumber == true) {
                out.append(".")
                if next != nil && next != " " {
                    out.append(" ")
                }
                continue
            }
            // Replace scene dot between word/digit tokens with a space.
            if (prev?.isLetter == true || prevIsDigit) && (next?.isLetter == true || nextIsDigit) {
                out.append(" ")
            } else if prev?.isLetter == true && next == nil {
                // Keep trailing sentence dot only for abbreviations; otherwise drop.
                continue
            } else {
                out.append(ch)
            }
        }

        var restored = out.replacingOccurrences(of: ellipsisToken, with: "...")
        for (idx, val) in initialisms.enumerated() {
            let token = "\u{E001}\(idx)\u{E002}"
            if let range = restored.range(of: token) {
                let after = range.upperBound
                let needsSpace = after < restored.endIndex && (restored[after].isLetter || restored[after].isNumber)
                restored.replaceSubrange(range, with: needsSpace ? "\(val) " : val)
            }
        }
        return restored
    }

    private static func trailingASCIIWord(in s: String) -> String {
        var chars: [Character] = []
        for ch in s.reversed() {
            if ch.isLetter {
                chars.append(ch)
            } else {
                break
            }
        }
        return String(chars.reversed())
    }
}
