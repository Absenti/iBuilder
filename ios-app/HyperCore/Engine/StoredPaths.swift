import Foundation

/// Paths that follow the app's containers.
///
/// iOS gives the app a new data container (`/var/mobile/Containers/Data/Application/<UUID>/`) and a new bundle
/// (`/var/containers/Bundle/Application/<UUID>/<Name>.app`) when the IPA is reinstalled or updated, and moves the contents of the
/// data container along.  `Documents/gameapp.config` is written at BUILD time with absolute paths; « Jouer » boots later with that
/// file, so after a reinstall it names a container that no longer exists although every file is in the new one.
///
/// The Rust core rebases every value it loads (`crates/ibuilder-pipeline/src/rebase.rs`: the same two rules, for every reader);
/// this is the Swift side of it, for what Swift reads or hands over itself: the config is rewritten from the CURRENT `Documents`
/// and bundle before every boot, so the file on disk is right too, and a path persisted by the app can be read back with `rebase`.
///
/// * a path in the data container goes to the current container (the files moved with it);
/// * a path in the bundle goes to the current bundle (the old one is gone; the new one ships whatever this install needs).
/// * `/var/...` and `/private/var/...` are one place: nothing is rewritten for a difference of that prefix alone.
enum StoredPaths {
    private static let dataMarker = "/Containers/Data/Application/"
    private static let bundleMarker = "/Bundle/Application/"

    /// The end of the `<UUID>` that follows `marker` in `s`, if there is one.
    private static func uuidEnd(in s: String, after marker: String) -> String.Index? {
        guard let m = s.range(of: marker) else { return nil }
        let start = m.upperBound
        guard let end = s.index(start, offsetBy: 36, limitedBy: s.endIndex) else { return nil }
        let id = s[start..<end]
        for (i, c) in id.enumerated() {
            let dash = i == 8 || i == 13 || i == 18 || i == 23
            if dash ? c != "-" : !c.isHexDigit { return nil }
        }
        guard end == s.endIndex || s[end] == "/" else { return nil }
        return end
    }

    /// `/var/mobile/Containers/Data/Application/<UUID>` of a path inside a data container.
    static func dataRoot(of path: String) -> String? {
        uuidEnd(in: path, after: dataMarker).map { String(path[..<$0]) }
    }

    /// `/var/containers/Bundle/Application/<UUID>/<Name>.app` of a path inside an app bundle.
    static func bundleRoot(of path: String) -> String? {
        guard let e = uuidEnd(in: path, after: bundleMarker), e < path.endIndex else { return nil }
        let rest = path[path.index(after: e)...]
        guard let app = rest.split(separator: "/", omittingEmptySubsequences: false).first, app.hasSuffix(".app") else { return nil }
        return String(path[..<path.index(path.index(after: e), offsetBy: app.count)])
    }

    private static func plain(_ root: String) -> String { root.hasPrefix("/private/") ? String(root.dropFirst(8)) : root }

    /// The current roots.  A Mac or a test has none of the shape, and nothing is rewritten for it.
    private static var currentData: String? { dataRoot(of: Engine.documents.path) }
    private static var currentBundle: String? {
        let b = Bundle.main.bundlePath
        return bundleRoot(of: b) == b ? b : nil
    }

    /// `path` with a stale data container or bundle replaced by the current one (`value` may hold several paths separated by `|`).
    static func rebase(_ value: String) -> String {
        rebase(value, data: currentData, bundle: currentBundle).value
    }

    static func rebase(_ value: String, data: String?, bundle: String?) -> (value: String, moved: Bool) {
        var moved = false
        let parts = value.split(separator: "|", omittingEmptySubsequences: false).map { part -> String in
            let p = String(part)
            guard p.hasPrefix("/") else { return p }
            if let now = data, let old = dataRoot(of: p), plain(old) != plain(now) {
                moved = true
                return now + p.dropFirst(old.count)
            }
            if let now = bundle, let old = bundleRoot(of: p), plain(old) != plain(now) {
                moved = true
                return now + p.dropFirst(old.count)
            }
            return p
        }
        return (parts.joined(separator: "|"), moved)
    }

    /// Rewrites `gameapp.config` so that no value names a container or a bundle from before a reinstall; one journal line says so.
    /// A missing config (nothing was ever built) is left alone.  Returns the number of values that moved.
    @discardableResult
    static func refreshConfig(at url: URL = Engine.documents.appendingPathComponent("gameapp.config")) -> Int {
        guard let text = try? String(contentsOf: url, encoding: .utf8) else { return 0 }
        let data = currentData, bundle = currentBundle
        var changed: [String] = []
        let out = text.split(separator: "\n", omittingEmptySubsequences: false).map { line -> String in
            guard let eq = line.firstIndex(of: "="), !line.hasPrefix("#") else { return String(line) }
            let key = String(line[..<eq])
            let r = rebase(String(line[line.index(after: eq)...]), data: data, bundle: bundle)
            guard r.moved else { return String(line) }
            changed.append(key.trimmingCharacters(in: .whitespaces))
            return key + "=" + r.value
        }
        guard !changed.isEmpty else { return 0 }
        try? out.joined(separator: "\n").write(to: url, atomically: true, encoding: .utf8)
        RunJournal.app("gameapp.config : l'app a été réinstallée ou mise à jour, \(changed.count) chemin(s) suivent le conteneur actuel (\(changed.joined(separator: ", ")))")
        return changed.count
    }
}
