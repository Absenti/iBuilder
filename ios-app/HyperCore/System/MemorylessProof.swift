import Foundation

/// The evidence a memoryless A/B leaves in `Documents/`, and the one thing the app may say about it:
/// what is there, how big it is, and whether the engine actually wrote a `[memless-ab]` line.
///
/// The protocol (§3, `docs/MEMORYLESS-PROOF.md`) has the engine (`engine-patches/0544`) write
/// `ab_shot_600.png` … `ab_shot_603.png` — one per **game frame** 600..603 of
/// `DM_NVN_MEMLESS_AB=600`: 600 is B (the promoted targets memoryless), 601..603 are A1..A3
/// (drawn private) — at frame 604, and append to `log.txt` one line per shot,
/// `[memless-ab] run=… frame=… role=B|A1|A2|A3 shot=… memless_passes=… saved_bytes=… rt_sig=…
/// crop=x,y,w,h …`, then a `done` line.  `hc-validate`'s `ab-check --memless-ab <dossier>` reads
/// exactly these files.  This type only reads: it never creates, renames or deletes a capture, so
/// the list is always exactly what the run produced.
enum MemorylessProof {
    struct Item: Identifiable, Hashable {
        let url: URL
        let bytes: Int64
        let date: Date?
        var id: String { url.path }
        var name: String { url.lastPathComponent }
    }

    static var documents: URL { Engine.documents }
    static let shotPrefix = "ab_shot_"
    static let logName = "log.txt"

    /// `ab_shot_*.png`, in protocol order (`ab_shot_600` before `ab_shot_1000`, which a plain string
    /// sort would not give).  A `.PNG` written by a file provider is the same capture.
    static var shots: [Item] {
        let fm = FileManager.default
        let all = (try? fm.contentsOfDirectory(
            at: documents,
            includingPropertiesForKeys: [.fileSizeKey, .contentModificationDateKey, .isRegularFileKey],
            options: [.skipsHiddenFiles])) ?? []
        return all
            .filter { $0.lastPathComponent.lowercased().hasPrefix(shotPrefix)
                && $0.pathExtension.lowercased() == "png" }
            .compactMap { item($0) }
            .sorted { order($0.name) < order($1.name) }
    }

    static var log: Item? {
        let url = documents.appendingPathComponent(logName)
        guard FileManager.default.fileExists(atPath: url.path) else { return nil }
        return item(url)
    }

    /// Shots first, then the log: the order they are read in.
    static var all: [Item] { shots + (log.map { [$0] } ?? []) }

    /// `ab_shot_600.png` -> 600; anything else -> `Int.max`, so an unexpected name sorts last
    /// instead of throwing the order off.
    static func order(_ name: String) -> Int {
        let base = name.lowercased()
        guard base.hasPrefix(shotPrefix) else { return .max }
        let digits = base.dropFirst(shotPrefix.count).prefix { $0.isNumber }
        return Int(digits) ?? .max
    }

    /// The last `[memless-ab]` line of `log.txt`, verbatim (the `done` line of a finished capture) —
    /// or `nil` when the log holds none: a host built without `engine-patches/0544`, or a run that
    /// has not reached frame N+4.  The app never prints a made-up one.
    static func lastMemorylessLine() -> String? {
        guard let text = try? String(contentsOf: documents.appendingPathComponent(logName), encoding: .utf8)
        else { return nil }
        return text
            .split(whereSeparator: \.isNewline)
            .last { $0.contains("[memless-ab]") }
            .map { $0.trimmingCharacters(in: .whitespaces) }
    }

    static var memorylessLineCount: Int {
        guard let text = try? String(contentsOf: documents.appendingPathComponent(logName), encoding: .utf8)
        else { return 0 }
        return text.split(whereSeparator: \.isNewline).filter { $0.contains("[memless-ab]") }.count
    }

    private static func item(_ url: URL) -> Item? {
        let values = try? url.resourceValues(forKeys: [.fileSizeKey, .contentModificationDateKey, .isRegularFileKey])
        if values?.isRegularFile == false { return nil }
        return Item(url: url,
                    bytes: Int64(values?.fileSize ?? 0),
                    date: values?.contentModificationDate)
    }

    /// The command the Mac runs on the folder the shots and `log.txt` were copied into: the binary
    /// reads the PNG and the log itself (`crates/hc-validate/src/bin/ab_check.rs`, `--memless-ab`).
    static func abCheckCommand(folder: String) -> String {
        "cargo run --release -p hc-validate --bin ab-check -- --memless-ab \(folder)"
    }

    /// Whether `log.txt` ends with a finished capture (its `done` line).
    static var captureFinished: Bool {
        lastMemorylessLine()?.contains(" done ") ?? false
    }
}
