import Foundation

/// The calls behind `HostCapabilities`: the engine's export trie read by the core (`ibuilder_host_surface`, no `dlopen`), kept per file (path, size,
/// date), and, during a game, the loaded engine asked directly (`ibuilder_host_symbol`).
enum HostSurfaceProbe {
    private struct Key: Hashable { let path: String; let size: Int; let date: Double }
    private static let lock = NSLock()
    private static var cache: [Key: [HostCapabilities.SurfaceRow]] = [:]

    private static var bundledHost: String { "\(Bundle.main.bundlePath)/host-prebuilt.dylib" }

    static var appVersion: String {
        let v = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "?"
        let b = Bundle.main.infoDictionary?["CFBundleVersion"] as? String ?? "?"
        return "\(v) (\(b))"
    }

    /// « intégré » for the app's own engine, else the first 12 characters of the installed engine's sha (its folder's name).
    static func engineName(path: String) -> String {
        if path == bundledHost { return String(localized: "intégré") }
        let folder = URL(fileURLWithPath: path).deletingLastPathComponent().lastPathComponent
        return String(folder.prefix(12))
    }

    /// The report for the engine file at `path` (reads the file once per version of it: a few tens of MB).  nil when the core cannot read it; the
    /// reason goes to the journal.  Call it off the main thread.
    static func rows(forHostAt path: String) -> [HostCapabilities.SurfaceRow]? {
        let attrs = try? FileManager.default.attributesOfItem(atPath: path)
        let key = Key(path: path, size: (attrs?[.size] as? NSNumber)?.intValue ?? -1,
                      date: (attrs?[.modificationDate] as? Date)?.timeIntervalSince1970 ?? 0)
        lock.lock()
        if let hit = cache[key] { lock.unlock(); return hit }
        lock.unlock()
        var buf = [CChar](repeating: 0, count: 16 * 1024)
        var rc = path.withCString { ibuilder_host_surface($0, &buf, Int32(buf.count)) }
        if rc >= Int32(buf.count) {
            buf = [CChar](repeating: 0, count: Int(rc) + 1)
            rc = path.withCString { ibuilder_host_surface($0, &buf, Int32(buf.count)) }
        }
        guard rc >= 0 else {
            RunJournal.app("labo moteur : \(Engine.lastError())")
            return nil
        }
        let rows = HostCapabilities.parse(String(cString: buf))
        lock.lock(); cache[key] = rows; lock.unlock()
        return rows
    }

    /// The active engine's file, read-only: the store's state names it (`HostStore.resolveHostPath` would verify it, write the journal and could fall
    /// back: that is the launch's job, not a look).  The app's own engine when none is active or the state cannot be read.
    static func activeEnginePath() -> String {
        guard let active = HostStore.state()?.active, active != "bundled", !active.isEmpty, !active.contains("/") else { return bundledHost }
        let p = Engine.documents.appendingPathComponent("engine/hosts/\(active)/host.dylib").path
        return FileManager.default.fileExists(atPath: p) ? p : bundledHost
    }

    /// The engine the next build or game uses (the active installed one, or the app's own), examined.
    static func currentEngine() -> (path: String, rows: [HostCapabilities.SurfaceRow]?) {
        let path = activeEnginePath()
        return (path, rows(forHostAt: path))
    }

    /// During a game: the contract's symbols the LOADED engine answers to (nil before an engine is loaded).  This is what the game in front of
    /// the player runs, whatever the next build would use.
    static func loadedEngineExports(contract rows: [HostCapabilities.SurfaceRow]) -> Set<String>? {
        guard "dm_front_set_layer".withCString({ ibuilder_host_symbol($0) }) != nil else { return nil }
        return Set(rows.map(\.symbol).filter { name in name.withCString { ibuilder_host_symbol($0) } != nil })
    }

    private static var lastKnown: Set<String>?

    /// What the menus label their settings with: the loaded engine when a game runs, else the examined one (cached; nil until examined).
    static func exportedForLabels() -> Set<String>? {
        lock.lock(); let known = lastKnown; let any = cache.values.first; lock.unlock()
        if let any, let loaded = loadedEngineExports(contract: any) { return loaded }
        // In a process that went straight to playing a game (before any background `refresh`),
        // probe the setting symbols directly from the already-loaded host.
        if "dm_front_set_layer".withCString({ ibuilder_host_symbol($0) }) != nil {
            let syms = HostCapabilities.Setting.allCases.compactMap(\.liveSymbol)
            return Set(syms.filter { name in name.withCString { ibuilder_host_symbol($0) } != nil })
        }
        return known
    }

    /// Examines the current engine in the background and remembers its set for `exportedForLabels`.  `done` runs on the main actor.
    static func refresh(_ done: (@MainActor ([HostCapabilities.SurfaceRow]?, String) -> Void)? = nil) {
        Task.detached(priority: .utility) {
            let (path, rows) = currentEngine()
            if let rows {
                lock.lock(); lastKnown = HostCapabilities.exportedSet(rows); lock.unlock()
            }
            if let done { await done(rows, path) }
        }
    }
}
