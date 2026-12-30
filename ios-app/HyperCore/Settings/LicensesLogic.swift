import Foundation

/// The list of licence texts the app carries (`Licenses/components.tsv`, written by scripts/licenses.py): `file<TAB>name<TAB>version<TAB>licence`.
enum LicensesLogic {
    struct Entry: Equatable, Identifiable {
        let file: String
        let name: String
        let version: String
        let licence: String
        var id: String { file }
        /// « 1.3.2 · MIT »: names and numbers, the same in every language.
        var detail: String { version.isEmpty ? licence : "\(version) · \(licence)" }
    }

    static let folder = "Licenses"
    static let index = "components.tsv"
    static let notice = "NOTICE.md"

    /// The rows that name a text; a line of another shape is skipped (scripts/verify-ipa.sh refuses an app that has one).
    static func parse(_ text: String) -> [Entry] {
        text.split(whereSeparator: \.isNewline).compactMap { line in
            guard !line.hasPrefix("#") else { return nil }
            let c = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            guard c.count == 4, !c[0].isEmpty, !c[0].contains("/"), !c[1].isEmpty else { return nil }
            return Entry(file: c[0], name: c[1], version: c[2], licence: c[3])
        }
    }

    /// The list of an app bundle: its components whose text is there, then the letters of the console's stand-ins (`dm/font/LICENSE*`, the set the build was
    /// given) and NOTICE.md, which says what each one is used for.
    static func entries(bundle: URL, fontsName: String, noticeName: String) -> [Entry] {
        let fm = FileManager.default
        let dir = bundle.appendingPathComponent(folder, isDirectory: true)
        var out = parse((try? String(contentsOf: dir.appendingPathComponent(index), encoding: .utf8)) ?? "")
            .filter { fm.fileExists(atPath: dir.appendingPathComponent($0.file).path) }
        let fonts = ((try? fm.contentsOfDirectory(atPath: bundle.appendingPathComponent("dm/font").path)) ?? []).filter { $0.hasPrefix("LICENSE") }.sorted()
        out += fonts.map { Entry(file: "../dm/font/\($0)", name: fontsName, version: "", licence: "OFL-1.1") }
        if fm.fileExists(atPath: dir.appendingPathComponent(notice).path) { out.append(Entry(file: notice, name: noticeName, version: "", licence: "")) }
        return out
    }

    static func text(of entry: Entry, bundle: URL) -> String? {
        try? String(contentsOf: bundle.appendingPathComponent(folder, isDirectory: true).appendingPathComponent(entry.file), encoding: .utf8)
    }
}
