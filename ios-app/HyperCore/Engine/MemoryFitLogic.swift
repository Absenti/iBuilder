import Foundation

/// The game page's memory advisory: the text of `ibuilder_memory_fit` (the Rust core's `memfit`, which decides with the engine's own rules and this device's measured
/// limits), parsed and worded.  Pure: no UIKit, no FFI (`scripts/gate-swift-tests.sh`).  Informational only: nothing here stops a game from being played.
struct MemoryFit: Equatable {
    enum Level: String, Comparable {
        case info, fits, tight, nofit
        private var rank: Int { switch self { case .info: 0; case .fits: 1; case .tight: 2; case .nofit: 3 } }
        static func < (a: Level, b: Level) -> Bool { a.rank < b.rank }
    }

    struct Reason: Equatable {
        let level: Level
        let code: String
        /// two byte figures, their meaning the code's (what is needed, what there is)
        let a: UInt64
        let b: UInt64
    }

    /// nil: no verdict (no memory limit on this host, as on the simulator, or no profile for the game): show nothing
    var level: Level?
    var ceiling: UInt64 = 0
    var room: UInt64 = 0
    var pool: UInt64 = 0
    var margin: UInt64 = 0
    var files: Bool?
    var block: UInt64 = 0
    var largest: UInt64 = 0
    var alias: UInt64 = 0
    var extended = false
    var source = ""
    /// worst first, as the core sorts them
    var reasons: [Reason] = []

    /// Shown under « Jouer » only when it will not fit (non-blocking).
    var warnsBeforePlay: Bool { level == .nofit }
}

enum MemoryFitLogic {
    /// The export's text: `key TAB value` lines, then `reason TAB level TAB code TAB a TAB b`.  Unknown keys and malformed reasons are skipped.
    static func parse(_ text: String) -> MemoryFit {
        var f = MemoryFit()
        for line in text.split(separator: "\n", omittingEmptySubsequences: true) {
            let cols = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            guard let key = cols.first, cols.count >= 2 else { continue }
            let v = cols[1]
            let n = UInt64(v) ?? 0
            switch key {
            case "level": f.level = MemoryFit.Level(rawValue: v)   // "unknown" → nil
            case "ceiling": f.ceiling = n
            case "room": f.room = n
            case "pool": f.pool = n
            case "margin": f.margin = n
            case "files": f.files = v == "1" ? true : (v == "0" ? false : nil)
            case "block": f.block = n
            case "largest": f.largest = n
            case "alias": f.alias = n
            case "extended": f.extended = v == "1"
            case "source": f.source = v
            case "reason":
                guard cols.count >= 5, let lv = MemoryFit.Level(rawValue: cols[1]), let a = UInt64(cols[3]), let b = UInt64(cols[4]) else { continue }
                f.reasons.append(.init(level: lv, code: cols[2], a: a, b: b))
            default: break
            }
        }
        if f.level == .info { f.level = nil }
        return f
    }

    /// Bytes as the engine prints them (GB = 2^30), one decimal: « 3,2 Go ».
    static func gb(_ bytes: UInt64) -> String {
        let v = (Double(bytes) / 1_073_741_824.0).formatted(.number.precision(.fractionLength(1)))
        return String(localized: "\(v) Go")
    }

    /// The row's title.  `device`: « iPhone » or « iPad » (`DeviceCompat.deviceWord`).
    static func headline(_ f: MemoryFit, device: String) -> String? {
        switch f.level {
        case .fits: return String(localized: "Mémoire : OK sur cet \(device)")
        case .tight: return String(localized: "Mémoire juste sur cet \(device)")
        case .nofit: return String(localized: "Mémoire insuffisante sur cet \(device)")
        case .info, nil: return nil
        }
    }

    /// One sentence per reason, or nil for a reason not worth a line (`primary`: the reason that decided the verdict, always worded).
    static func sentence(_ r: MemoryFit.Reason, in f: MemoryFit, device: String, primary: Bool) -> String? {
        let a = gb(r.a), b = gb(r.b)
        switch r.code {
        case "fits":
            return String(localized: "Le jeu peut utiliser jusqu'à \(gb(f.pool)), l'app dispose de \(gb(f.ceiling)).")
        case "files":
            return String(localized: "Le jeu peut utiliser \(gb(f.pool)) et le moteur environ \(gb(f.margin)) de plus, pour \(gb(f.ceiling)) donnés à l'app : sa mémoire passera dans des fichiers sur le stockage (plus lent, jusqu'à \(gb(f.pool)) d'espace).")
        case "files_forced":
            return String(localized: "« Mémoire du jeu sur le stockage » est sur « Activé » : la mémoire du jeu est dans des fichiers.")
        case "host_over":
            return String(localized: "Ce jeu demande \(gb(f.pool)), cet \(device) en donne \(gb(f.ceiling)) à l'app : même avec sa mémoire en fichiers, le moteur seul (environ \(a)) dépasse la place libre. Il risque d'être fermé par iOS.")
        case "over":
            return String(localized: "Ce jeu demande \(gb(f.pool)) (\(a) avec le moteur), cet \(device) en donne \(gb(f.ceiling)) à l'app : il risque d'être fermé par iOS.")
        case "files_off":
            return String(localized: "« Mémoire du jeu sur le stockage » est sur « Non » : \(a) en RAM avec le moteur pour \(b) libres, le jeu risque d'être fermé par iOS.")
        case "disk_refused":
            return String(localized: "Pas assez d'espace libre pour mettre la mémoire du jeu en fichiers (il faut 2 Go) : \(a) avec le moteur pour \(b) libres, il risque d'être fermé par iOS. Libère de l'espace.")
        case "disk_low":
            return String(localized: "Ses fichiers de mémoire peuvent prendre jusqu'à \(gb(f.pool)) et il ne reste que \(b) de libre : le jeu s'arrête s'il reste moins de 2 Go.")
        case "measured_over":
            return String(localized: "Mesuré à \(a) en jeu par le moteur, plus que les \(b) libres.")
        case "near_limit":
            return String(localized: "Mesuré à \(a) en jeu : proche de la limite avec \(b) pour l'app (notes du moteur).")
        case "measured_iphone":
            return String(localized: "Mesuré à environ \(a) en jeu sur iPhone (notes du moteur).")
        case "measured_mac":
            return String(localized: "Mesuré à environ \(a) en jeu sur Mac (notes du moteur).")
        case "untested_iphone":
            return String(localized: "Pas encore testé sur iPhone d'après les notes du moteur.")
        case "alias_short":
            return String(localized: "Le jeu utilise des adresses jusqu'à \(a) dans sa région et le moteur ne peut lui en donner que \(b) ici : il s'arrêtera probablement au démarrage.")
        case "alias_holds":
            return String(localized: "Ses adresses (jusqu'à \(a)) tiennent dans les \(b) que le moteur lui donne ici.")
        case "alloc_capped":
            return r.a > r.b ? String(localized: "Son allocateur demande \(a) d'adresses, le moteur lui en donne \(b).") : nil
        case "block_fits":
            return primary ? String(localized: "Bloc d'adresses de \(a) : OK (\(b) libres d'un seul tenant).") : nil
        case "block_early":
            return String(localized: "Le bloc d'adresses de \(a) sera pris dès le lancement et peut être réduit (\(b) libres d'un seul tenant maintenant).")
        case "block_no_hole_now":
            return String(localized: "Aucune plage d'adresses libre de \(a) d'un seul tenant pour l'instant (\(b)) : le démarrage peut échouer.")
        case "block_no_hole":
            return String(localized: "Le jeu réserve \(a) d'adresses d'un seul tenant, cet \(device) n'en a que \(b) : il s'arrêtera probablement au démarrage (il faut une app signée avec l'adressage étendu).")
        default:
            return nil
        }
    }

    /// The row's caption: the deciding reason, then the other ones worth a line.
    static func lines(_ f: MemoryFit, device: String) -> [String] {
        guard f.level != nil else { return [] }
        var out: [String] = []
        for (i, r) in f.reasons.enumerated() {
            if let s = sentence(r, in: f, device: device, primary: i == 0) { out.append(s) }
        }
        return out
    }

    /// The line under « Jouer » when it will not fit, else nil.
    static func playWarning(_ f: MemoryFit, device: String) -> String? {
        guard f.warnsBeforePlay, let r = f.reasons.first, let s = sentence(r, in: f, device: device, primary: true) else { return nil }
        return String(localized: "Mémoire insuffisante : \(s)")
    }
}

/// Pre-launch physical memory purge (mirrors NX2Apple's `DM_MEM_PURGE_MB`): touches anonymous chunks up to `capMB`
/// while leaving at least `minHeadroomMB` (1200 MiB) of `os_proc_available_memory()`, then unmaps every chunk before
/// the game framework loads. Opt-in via `mem_purge_mb` in `settings.tsv` (`0` = off, `2048`, `4096`).
enum PreLaunchMemoryPurge {
    static let chunkBytes = 16 * 1024 * 1024
    static let minHeadroomBytes: UInt64 = 1200 * 1024 * 1024
    static let maxCapMB = 4096

    /// Pure planner: how many 16 MiB chunks to touch given `capMB` and current `availableBytes`.
    static func plannedChunks(capMB: Int, availableBytes: UInt64) -> Int {
        let clampedCap = min(max(capMB, 0), maxCapMB)
        guard clampedCap > 0, availableBytes > minHeadroomBytes else { return 0 }
        let budgetBytes = min(UInt64(clampedCap) * 1024 * 1024, availableBytes - minHeadroomBytes)
        return Int(budgetBytes / UInt64(chunkBytes))
    }

    #if os(iOS)
    /// Runs the purge synchronously before loading the game framework, returning how many MiB were purged.
    @discardableResult
    static func run(capMB: Int) -> Int {
        guard capMB > 0 else { return 0 }
        let clampedCap = min(capMB, maxCapMB)
        let pageSize = Int(getpagesize())
        var mappings: [UnsafeMutableRawPointer] = []
        var touchedMB = 0
        defer {
            for ptr in mappings { munmap(ptr, chunkBytes) }
        }
        while touchedMB < clampedCap {
            let avail = UInt64(os_proc_available_memory())
            guard avail > minHeadroomBytes + UInt64(chunkBytes) else { break }
            guard let ptr = mmap(nil, chunkBytes, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0),
                  ptr != MAP_FAILED else { break }
            mappings.append(ptr)
            var off = 0
            while off < chunkBytes {
                ptr.storeBytes(of: UInt8(1), toByteOffset: off, as: UInt8.self)
                off += pageSize
            }
            touchedMB += chunkBytes / (1024 * 1024)
        }
        return touchedMB
    }
    #endif
}
