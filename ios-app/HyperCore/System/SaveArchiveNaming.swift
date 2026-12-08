import Foundation

/// Pure-Swift filename and collision-free `.zip` path helper for exported save archives.
enum SaveArchiveNaming {
    private static let stampFormatter: DateFormatter = {
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.dateFormat = "yyyy-MM-dd HH.mm.ss"
        return f
    }()

    /// Sanitizes a game name or timestamp component for iOS, macOS, and Windows filesystems.
    static func safeComponent(_ raw: String, fallback: String = "Jeu") -> String {
        let forbidden = CharacterSet(charactersIn: "/\\:*?\"<>|\n\r\t")
        let replaced = raw.unicodeScalars.map { forbidden.contains($0) ? " " : String($0) }.joined()
        let collapsed = replaced
            .components(separatedBy: .whitespacesAndNewlines)
            .filter { !$0.isEmpty }
            .joined(separator: " ")
            .trimmingCharacters(in: CharacterSet.whitespaces.union(CharacterSet(charactersIn: ".")))
        if collapsed.isEmpty { return fallback }
        return String(collapsed.prefix(80))
    }

    static func stamp(from date: Date) -> String {
        stampFormatter.string(from: date)
    }

    static func baseFilename(game: String, titleID: String, stamp: String) -> String {
        let safeGame = safeComponent(game, fallback: safeComponent(titleID, fallback: "Jeu"))
        let safeStamp = safeComponent(stamp, fallback: "export")
        return "\(safeGame) - \(safeStamp)"
    }

    /// Returns a collision-free `.zip` file URL inside `dir`.
    static func uniqueZipURL(
        in dir: URL,
        game: String,
        titleID: String,
        stamp: String,
        exists: (URL) -> Bool = { FileManager.default.fileExists(atPath: $0.path) }
    ) -> URL {
        uniqueURL(in: dir, base: baseFilename(game: game, titleID: titleID, stamp: stamp), ext: "zip", exists: exists)
    }

    /// `<base>.<ext>` inside `dir`, else `<base> - 2.<ext>`, `<base> - 3.<ext>`…: never the path of a file already there (two exports in
    /// the same second share their stamp).
    static func uniqueURL(
        in dir: URL,
        base: String,
        ext: String,
        exists: (URL) -> Bool = { FileManager.default.fileExists(atPath: $0.path) }
    ) -> URL {
        var candidate = dir.appendingPathComponent("\(base).\(ext)", isDirectory: false)
        var n = 2
        while exists(candidate) {
            candidate = dir.appendingPathComponent("\(base) - \(n).\(ext)", isDirectory: false)
            n += 1
        }
        return candidate
    }
}
