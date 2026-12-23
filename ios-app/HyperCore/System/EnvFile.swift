import Foundation

/// `Documents/env.txt`: the host switches that have no in-app switch, written as `KEY=VALUE` one per
/// line with `#` comments.  The engine reads `DM_*` from `getenv` (`docs/ENGINE.md`), so this file is
/// the only way to change one on a phone without rebuilding.
///
/// Read once, in `HyperCoreApp.init`, **before the first call into the Rust core**: several switches
/// are consumed when the host initialises (Metal device, NVN scratch, present path), so a `setenv`
/// after that first call would land too late and the UI would claim a state the engine never saw.
enum EnvFile {
    /// One applied line.  Kept apart from the raw text: the UI shows the file, the log shows what
    /// was actually put in the environment.
    struct Assignment: Hashable {
        let name: String
        let value: String
    }

    static var url: URL { Engine.documents.appendingPathComponent("env.txt") }

    /// Names whose value must never reach a log: a `prod.keys`-adjacent secret or a token dropped in
    /// the file for a host feature.  Only the name is logged for these, never the value.
    private static let sensitiveMarks = ["TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL", "APIKEY", "PRIVATE_KEY", "COOKIE"]
    /// A name ending in one of these holds a credential (`DM_SOMETHING_KEY` is an engine switch only when it does not).
    private static let sensitiveSuffixes = ["_API_KEY", "_SECRET_KEY", "_ACCESS_KEY", "_AUTH_KEY", "_PRIVATE_KEY"]

    /// Only engine/Metal switches (`DM_*`, `MTL_*`) may be injected via `Documents/env.txt`
    /// (matches `ENV_FILE_PREFIXES` in `crates/ibuilder-pipeline/src/settings.rs`).
    private static let allowedPrefixes = ["DM_", "MTL_"]

    static func isAllowed(_ name: String) -> Bool {
        allowedPrefixes.contains { name.hasPrefix($0) }
    }

    // MARK: - Reading

    /// `KEY=VALUE` per line; `#` starts a comment, blank lines are skipped, a leading `export ` is
    /// accepted (the same file is copied from a shell script), matching quotes are stripped, and
    /// nothing else is interpreted — a value is taken literally, `=` included.
    static func parse(_ text: String) -> [Assignment] {
        var out: [Assignment] = []
        for rawLine in text.split(whereSeparator: \.isNewline) {
            var line = rawLine.trimmingCharacters(in: .whitespaces)
            if line.isEmpty || line.hasPrefix("#") { continue }
            if line.hasPrefix("export ") {
                line = String(line.dropFirst("export ".count)).trimmingCharacters(in: .whitespaces)
            }
            guard let eq = line.firstIndex(of: "=") else { continue }
            let name = line[line.startIndex..<eq].trimmingCharacters(in: .whitespaces)
            guard !name.isEmpty, !name.contains(" ") else { continue }
            var value = line[line.index(after: eq)...].trimmingCharacters(in: .whitespaces)
            if value.count >= 2, let f = value.first, let l = value.last, f == l, f == "\"" || f == "'" {
                value = String(value.dropFirst().dropLast())
            }
            out.append(Assignment(name: name, value: value))
        }
        return out
    }

    static func read(at fileURL: URL = url) -> [Assignment] {
        guard let text = Engine.readCappedString(at: fileURL, maxBytes: 1_048_576) else { return [] }
        return parse(text)
    }

    /// The file as it is on disk, for the screen that must show exactly what it wrote.  `nil` when
    /// the file is absent (not the same thing as an empty one).
    static func rawText() -> String? {
        Engine.readCappedString(at: url, maxBytes: 1_048_576)
    }

    // MARK: - Applying

    /// Puts every key of `Documents/env.txt` in this process's environment.  Called once, from `HyperCoreApp.init`, while the process is still single-threaded: never while the app runs and says so in the log:
    /// the count, then one line per key.  Values are printed only for keys that cannot be secrets;
    /// for the others the name alone is enough to prove the line was read.
    ///
    /// Returns what was applied, so callers (the settings screen, a selftest) need not re-read.
    @discardableResult
    static func apply(reason: String = "lancement") -> [Assignment] {
        let parsed = read()
        if parsed.isEmpty {
            let exists = FileManager.default.fileExists(atPath: url.path)
            NSLog("[env] env.txt: 0 clé(s) posées (%@)", exists ? "fichier sans affectation" : "fichier absent")
            writeTrace(parsed, reason: reason, note: exists ? "fichier sans affectation" : "fichier absent")
            return []
        }
        let assignments = parsed.filter { isAllowed($0.name) }
        let refused = parsed.filter { !isAllowed($0.name) }
        for a in assignments { setenv(a.name, a.value, 1) }
        NSLog("[env] env.txt: %d clé(s) posées (%d refusée(s) hors DM_/MTL_)", assignments.count, refused.count)
        for a in assignments { NSLog("[env]   %@", describe(a)) }
        for a in refused { NSLog("[env]   refusée : %@", a.name) }
        writeTrace(assignments, reason: reason, note: refused.isEmpty ? nil : "\(refused.count) hors DM_/MTL_ ignorée(s)")
        return assignments
    }

    /// `NAME=value`, the value masked for a name that looks like a secret and truncated otherwise:
    /// the log proves the key was read without turning into a place secrets leak from.
    static func describe(_ a: Assignment) -> String {
        if isSensitive(a.name) { return "\(a.name)=*** (\(a.value.count) octets)" }
        let shown = a.value.count > 40 ? String(a.value.prefix(40)) + "…" : a.value
        return "\(a.name)=\(shown)"
    }

    static func isSensitive(_ name: String) -> Bool {
        let upper = name.uppercased()
        return sensitiveMarks.contains { upper.contains($0) } || sensitiveSuffixes.contains { upper.hasSuffix($0) }
    }

    // MARK: - The memoryless protocol

    /// The four lines of §3 of the memoryless proof (`docs/MEMORYLESS-PROOF.md`): the direct-MFX
    /// path off, GPU timestamps from submission, the `.memoryless` promotion on
    /// (`engine-patches/0543`), and the game frame the A/B capture takes as B
    /// (`engine-patches/0544`: frame N memoryless, N+1..N+3 private, the files written at N+4).
    /// Written verbatim — no comment header, no other key — so the file the button leaves is the
    /// protocol and nothing else.
    static let memorylessProtocol: [Assignment] = [
        Assignment(name: "DM_NVN_MFX_DIRECT", value: "0"),
        Assignment(name: "DM_NVN_GPU_TS", value: "submission"),
        Assignment(name: "DM_NVN_MEMLESS", value: "1"),
        Assignment(name: "DM_NVN_MEMLESS_AB", value: "600"),
    ]

    static var memorylessProtocolText: String {
        memorylessProtocol.map { "\($0.name)=\($0.value)" }.joined(separator: "\n") + "\n"
    }

    /// The capture key, named once so the card and the status line agree. The engine reads it from
    /// `engine-patches/0544` on (a host built without that patch ignores the line: the card says so).
    static let memorylessCaptureKey = "DM_NVN_MEMLESS_AB"

    /// The B frame of the protocol as `env.txt` holds it now (`nil` when the key is absent or not a
    /// number): the shots are then `ab_shot_<N>.png` … `ab_shot_<N+3>.png`.
    static func memorylessCaptureFrame() -> Int? {
        read().last { $0.name == memorylessCaptureKey }.flatMap { Int($0.value) }
    }

    /// Whether every line of the protocol is present with its exact value.
    static func memorylessProtocolPresent() -> Bool {
        let now = read()
        return memorylessProtocol.allSatisfy { wanted in
            now.contains { $0.name == wanted.name && $0.value == wanted.value }
        }
    }

    /// Writes the protocol and nothing else: the next launch applies it (`apply` runs once, in `HyperCoreApp.init`; a live `setenv` while other threads call `getenv`
    /// is undefined behaviour).  Returns false only when the write itself failed.
    @discardableResult
    static func writeMemorylessProtocol() -> Bool {
        do {
            try memorylessProtocolText.write(to: url, atomically: true, encoding: .utf8)
        } catch {
            NSLog("[env] protocole memoryless : écriture impossible (%@)", error.localizedDescription)
            return false
        }
        NSLog("[env] protocole memoryless écrit dans Documents/env.txt (appliqué au prochain lancement)")
        return true
    }

    /// Removes the file.  The process environment is not touched (no live `unsetenv`): the keys it set at this launch stay until the next one.
    @discardableResult
    static func clear() -> Bool {
        let fm = FileManager.default
        var ok = true
        if fm.fileExists(atPath: url.path) {
            do { try fm.removeItem(at: url) } catch { ok = false }
        }
        NSLog("[env] env.txt effacé")
        return ok
    }

    // MARK: - The trace

    /// `Documents/.diag/env-applied.txt`: the same lines as the log, as a file, because a phone's
    /// console is not always at hand and this is what a bug report needs.  Written after the setenv
    /// calls, never instead of them.
    private static func writeTrace(_ assignments: [Assignment], reason: String, note: String?) {
        let diag = Engine.documents.appendingPathComponent(".diag", isDirectory: true)
        try? FileManager.default.createDirectory(at: diag, withIntermediateDirectories: true)
        var lines = ["# \(reason) · \(assignments.count) clé(s) posées" + (note.map { " · \($0)" } ?? "")]
        lines.append(Engine.cwdReport)
        lines.append(contentsOf: assignments.map(describe))
        let text = lines.joined(separator: "\n") + "\n"
        try? text.write(to: diag.appendingPathComponent("env-applied.txt"), atomically: true, encoding: .utf8)
    }
}
