import Foundation

/// `Documents/gameapp.settings.tsv`: the app's own settings, `key TAB value` per line, written here and
/// read by the Rust chain (`ibuilder_pipeline::shaders::app_setting`).  Only keys the core really reads
/// are offered on screen: `parallel_shaders`, `xlate_optimized`, `fast_build`, `low_performance` and `shader_cache_keep`.
/// Unknown rows, and comments, are kept as they are.
enum AppSettings {
    static var url: URL { Engine.documents.appendingPathComponent("gameapp.settings.tsv") }

    private struct FileStamp: Equatable {
        var path: String
        var exists: Bool
        var ino: UInt64
        var size: Int64
        var mtimeSec: Int
        var mtimeNsec: Int
    }

    private struct Cache {
        var stamp: FileStamp
        var rows: [(String, String)]
        var map: [String: String]
    }

    private static let cacheLock = NSLock()
    private static let writeLock = NSLock()
    private static var cache: Cache?

    private static func fileStamp(for fileURL: URL) -> FileStamp {
        let path = fileURL.path
        var st = stat()
        if stat(path, &st) == 0 {
            return FileStamp(
                path: path,
                exists: true,
                ino: st.st_ino,
                size: st.st_size,
                mtimeSec: st.st_mtimespec.tv_sec,
                mtimeNsec: st.st_mtimespec.tv_nsec
            )
        }
        return FileStamp(path: path, exists: false, ino: 0, size: 0, mtimeSec: 0, mtimeNsec: 0)
    }

    private static func parse(_ text: String) -> ([(String, String)], [String: String]) {
        var parsed: [(String, String)] = []
        var map: [String: String] = [:]
        for line in text.split(omittingEmptySubsequences: true, whereSeparator: \.isNewline) {
            let s = String(line)
            if s.hasPrefix("#") {
                parsed.append(("#", s))
                continue
            }
            guard let tab = s.firstIndex(of: "\t") else { continue }
            let k = String(s[..<tab]).trimmingCharacters(in: .whitespaces)
            let v = String(s[s.index(after: tab)...]).trimmingCharacters(in: .whitespaces)
            parsed.append((k, v))
            if map[k] == nil { map[k] = v }
        }
        return (parsed, map)
    }

    private static func loaded() -> ([(String, String)], [String: String]) {
        let fileURL = url
        let stamp = fileStamp(for: fileURL)
        cacheLock.lock()
        if let c = cache, c.stamp == stamp {
            let res = (c.rows, c.map)
            cacheLock.unlock()
            return res
        }
        cacheLock.unlock()

        var parsed: ([(String, String)], [String: String]) = ([], [:])
        if stamp.exists {
            // a failed read is not an empty file: not kept, the next call reads again
            guard let text = readText(fileURL) else { return parsed }
            parsed = parse(text)
        }
        cacheLock.lock()
        cache = Cache(stamp: stamp, rows: parsed.0, map: parsed.1)
        cacheLock.unlock()
        return parsed
    }

    /// As the Rust chain reads it: a stray non-UTF-8 byte does not hide the other rows.
    private static func readText(_ fileURL: URL) -> String? {
        (try? Data(contentsOf: fileURL)).map { String(decoding: $0, as: UTF8.self) }
    }

    static func string(_ key: String) -> String? {
        loaded().1[key]
    }

    static func bool(_ key: String, default def: Bool) -> Bool {
        guard let v = string(key)?.lowercased() else { return def }
        return ["1", "on", "yes", "true"].contains(v)
    }

    static func set(_ key: String, bool value: Bool) { set(key, string: value ? "1" : "0") }

    /// « Tous » (`fast_boot_shaders=off`, every shader of the game) is the default for a build that has no explicit choice.
    /// A stored row (`off`, `seen`, `no_effects`) is the user's choice and always wins.  The default is WRITTEN at the first build that
    /// needs it so the Rust side (`shaderpack::fast_boot_wanted`) reads the same value, and not the game profile's own (`ios_seen_shaders`).
    /// A partial library (« Essentiels ») is completed by the game's NEXT build (`shaders.rs`, `complete_partial`), not in the background.
    static let fastBootDefault = "off"
    /// « Essentiels » was the default until December 23, 2026, and written like a choice: such a row becomes « Tous », once.  « Essentiels » picked again after that stays.
    static func moveToAllShaders() {
        guard string("fast_boot_all_default") == nil else { return }
        if string("fast_boot_shaders") == "seen" { set("fast_boot_shaders", string: fastBootDefault) }
        set("fast_boot_all_default", bool: true)
    }
    static var fastBootShaders: String { string("fast_boot_shaders") ?? fastBootDefault }
    @discardableResult
    static func resolveFastBootShaders() -> String {
        if let v = string("fast_boot_shaders") { return v }
        set("fast_boot_shaders", string: fastBootDefault)
        return fastBootDefault
    }

    static func set(_ key: String, string value: String) {
        let cleanKey = key.replacingOccurrences(of: "\t", with: " ").replacingOccurrences(of: "\n", with: " ").replacingOccurrences(of: "\r", with: " ")
        let cleanVal = value.replacingOccurrences(of: "\t", with: " ").replacingOccurrences(of: "\n", with: " ").replacingOccurrences(of: "\r", with: " ")
        writeLock.lock()
        defer { writeLock.unlock() }
        // a file there but unreadable (a read error, not a missing file): rewriting it with this one key would lose every other setting
        let current = readText(url)
        if current == nil, FileManager.default.fileExists(atPath: url.path) {
            RunJournal.app("réglage « \(cleanKey) » non enregistré : gameapp.settings.tsv illisible")
            return
        }
        var out = parse(current ?? "").0
        if let i = out.firstIndex(where: { $0.0 == cleanKey }) { out[i].1 = cleanVal } else { out.append((cleanKey, cleanVal)) }
        let text = out.map { $0.0 == "#" ? $0.1 : "\($0.0)\t\($0.1)" }.joined(separator: "\n") + "\n"
        let tmp = url.appendingPathExtension("part")
        do {
            try text.write(to: tmp, atomically: false, encoding: .utf8)
            if FileManager.default.fileExists(atPath: url.path) {
                _ = try FileManager.default.replaceItemAt(url, withItemAt: tmp)
            } else {
                try FileManager.default.moveItem(at: tmp, to: url)
            }
        } catch {
            try? FileManager.default.removeItem(at: tmp)
            do {
                try text.write(to: url, atomically: true, encoding: .utf8)
            } catch {
                RunJournal.app("réglage « \(cleanKey) » non enregistré : \(error.localizedDescription)")
            }
        }
        cacheLock.lock()
        cache = nil
        cacheLock.unlock()
    }
}

/// Small per-user choices that are the UI's own (never read by the core): kept in UserDefaults.
import SwiftUI

enum LibrarySort: String, CaseIterable, Identifiable {
    case recent, name, size, ready
    var id: String { rawValue }
    var title: LocalizedStringKey {
        switch self {
        case .recent: "Récents"
        case .name: "Nom"
        case .size: "Taille"
        case .ready: "Prêts"
        }
    }
}

enum UIPrefs {
    private static let d = UserDefaults.standard
    static var libraryGrid: Bool {
        get { d.string(forKey: "library_view") == "grid" }
        set { d.set(newValue ? "grid" : "carousel", forKey: "library_view") }
    }
    static var librarySort: String {
        get { d.string(forKey: "library_sort") ?? LibrarySort.recent.rawValue }
        set { d.set(newValue, forKey: "library_sort") }
    }
    /// « Fermer l'app en quittant un jeu »: Quit ends the process as it always did (SIGTERM, the host's graceful exit) instead of tearing the host down in this process and coming back
    /// to the app (`Engine.quitGame`).  Off by default; the way back for a device where the in-process teardown misbehaves.
    static var quitClosesApp: Bool {
        get { d.bool(forKey: "quit_closes_app") }
        set { d.set(newValue, forKey: "quit_closes_app") }
    }
    static var lastPlayedID: String? {
        d.string(forKey: "library_last_played_id")
    }
    static func recordPlayed(_ titleID: String) {
        let tid = titleID.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard !tid.isEmpty else { return }
        var map = (d.dictionary(forKey: "library_last_played") as? [String: Double]) ?? [:]
        map[tid] = Date().timeIntervalSince1970
        d.set(map, forKey: "library_last_played")
        d.set(tid, forKey: "library_last_played_id")
    }
    static func lastPlayedSnapshot() -> [String: Double] {
        (d.dictionary(forKey: "library_last_played") as? [String: Double]) ?? [:]
    }
    static func lastPlayedTimestamp(for titleID: String?) -> Double {
        guard let tid = titleID?.trimmingCharacters(in: .whitespacesAndNewlines).uppercased(), !tid.isEmpty else { return 0 }
        return lastPlayedSnapshot()[tid] ?? 0
    }
    /// Games hidden from the library (their cloud copy stays on the Sources page).
    static var hidden: Set<String> {
        get { Set(d.stringArray(forKey: "library_hidden") ?? []) }
        set { d.set(Array(newValue).sorted(), forKey: "library_hidden") }
    }
    static var notifyOnBuildEnd: Bool {
        get { d.bool(forKey: "notify_build_end") }
        set { d.set(newValue, forKey: "notify_build_end") }
    }

    static var favorites: Set<String> {
        get { Set((d.stringArray(forKey: "library_favorites") ?? []).map { $0.uppercased() }) }
        set { d.set(Array(Set(newValue.map { $0.uppercased() })).sorted(), forKey: "library_favorites") }
    }

    static func isFavorite(_ titleID: String?) -> Bool {
        guard let tid = titleID?.trimmingCharacters(in: .whitespacesAndNewlines).uppercased(), !tid.isEmpty else { return false }
        return favorites.contains(tid)
    }

    @discardableResult
    static func toggleFavorite(_ titleID: String) -> Bool {
        let tid = titleID.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard !tid.isEmpty else { return false }
        var set = favorites
        let nowFav: Bool
        if set.contains(tid) {
            set.remove(tid)
            nowFav = false
        } else {
            set.insert(tid)
            nowFav = true
        }
        favorites = set
        return nowFav
    }

    static func playtimeSeconds(for titleID: String?) -> Int {
        guard let tid = titleID?.trimmingCharacters(in: .whitespacesAndNewlines).uppercased(), !tid.isEmpty else { return 0 }
        let map = (d.dictionary(forKey: "library_playtime_sec") as? [String: Int]) ?? [:]
        return max(0, map[tid] ?? 0)
    }

    static func addPlaytime(_ deltaSeconds: Int, for titleID: String) {
        let tid = titleID.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard deltaSeconds > 0, !tid.isEmpty else { return }
        var map = (d.dictionary(forKey: "library_playtime_sec") as? [String: Int]) ?? [:]
        map[tid] = max(0, map[tid] ?? 0) + deltaSeconds
        d.set(map, forKey: "library_playtime_sec")
    }

    static func formatPlaytime(_ seconds: Int) -> String {
        guard seconds > 0 else { return "" }
        if seconds < 60 { return String(localized: "< 1 min") }
        let minutes = seconds / 60
        if minutes < 60 { return String(localized: "\(minutes) min") }
        let hours = minutes / 60
        let remMin = minutes % 60
        return String(localized: "\(hours) h \(String(format: "%02d", remMin))")
    }
}
