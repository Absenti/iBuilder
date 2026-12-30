import Foundation

/// Which lines « Diagnostic » (`CrashDoctor`) may read, and what a failure may be blamed on (pure: in the logic tests).
enum CrashDoctorLogic {
    /// The chain log from the last run on: an older run's cause, solved since or another game's, is not this one's.  The whole tail when no run starts in it.
    static func lastRun(chainLog: String) -> String {
        chainLog.range(of: "chain run start", options: .backwards).map { String(chainLog[$0.upperBound...]) } ?? chainLog
    }

    /// This run's part of the guest log.  Only a « Jouer » writes there: for a build that failed, the file is the last game played, often another one
    /// (« Activer la capture OpenGL » was offered when the keys were missing).
    static func guestLog(_ text: String, wasPlay: Bool, pid: Int32) -> String {
        wasPlay ? CrashSignature.guestSection(text, pid: pid) ?? "" : ""
    }

    /// The line in which the last build says why it stopped (« stage 1 nsp FAILED: … », `chain.rs`), "" when it says nothing.  It is in `pipeline.stages.log`: the chain log has the
    /// build's return code only.  No other line of that log is a cause: a build that goes on counts the shaders it could not translate (« translation failed 3 ») and the files it left out.
    static func buildFailure(stagesLog: String) -> String {
        let run = stagesLog.range(of: "==== chain run, pid", options: .backwards).map { stagesLog[$0.upperBound...] } ?? stagesLog[...]
        return run.split(whereSeparator: \.isNewline).first { $0.hasPrefix("stage ") && $0.contains(" FAILED: ") }.map(String.init) ?? ""
    }

    /// The build that failed got as far as the chain, so its log is this build's.  Refused before (« construction refusée », `ChainRunner`), the last log there is an older build's.
    static func reachedTheChain(_ lastRun: String) -> Bool { !lastRun.contains("[app] construction refusée") }

    /// The launch that failed got as far as the chain, so its log is this launch's.  Refused before (« démarrage refusé », `ChainRunner.refusePlay`), the last log there is an older run's.
    static func playReachedTheChain(_ lastRun: String) -> Bool { !lastRun.contains("[app] démarrage refusé") }

    /// What a failed build is told to do about it.
    enum BuildCause: Equatable {
        case keys, missingFile, missingAddOn, room, memory
        /// no .p12 where the game's own decoder needs one; iOS refused to load what the imported one signed; the device was locked; the .p12 there cannot sign
        case noCertificate, signatureRefused, locked, certificate
        /// `kept`: the translation itself failed, and what it had finished is in the cache.  Else the stage failed before it, or for the OpenGL / Vulkan library, which is made again whole.
        case shaders(kept: Bool)
        /// the game's files hold their shaders in a form this version does not read: the same build fails the same way
        case unreadShaders
        case unknown
    }

    /// The cause that `buildFailure`'s line gives, by the words of the errors behind it (`ibuilder-pipeline`, `hc-vfs`, `ibuilder-nup`): tested with those lines.  `lastRun`: the chain log
    /// of that build, whose result names the shader stage when it failed without a line of its own.
    static func buildCause(_ buildFailure: String, lastRun: String) -> BuildCause {
        let line = buildFailure.lowercased()
        func says(_ words: String...) -> Bool { words.contains { line.contains($0) } }
        if says("not enough free space", "not enough space", "gb free, the translation needs", "no space left on device", "os error 28") { return .room }
        // a certificate's errors before memory: iOS words a refused signature « … sandbox blocked mmap() »
        if says("require a signing certificate (.p12)", ": no signing certificate") { return .noCertificate }
        if says("ios refused the signature") || says("dlopen failed") && says("mmap", "sandbox", "code sign") { return .signatureRefused }
        if says("sign failed") { return says("the phone was locked") ? .locked : .certificate }
        if says("prod.keys", "header_key", "titlekek", "master_key", "key_area_key") { return .keys }
        if says("out of memory", "cannot allocate memory", "os error 12") { return .memory }
        if line.hasPrefix("stage 1 "), says("no such file", "is not there", "empty placeholder") { return says("nsp_update ", "failed: dlc ") ? .missingAddOn : .missingFile }
        if line.hasPrefix("stage 3 "), says("the split failed"), !says("oserror", "os error ") { return .unreadShaders }
        if line.hasPrefix("stage 3 ") { return .shaders(kept: says("the translation failed")) }
        return line.isEmpty && lastRun.contains("the chain's result failed (shaders)") ? .shaders(kept: false) : .unknown
    }

    /// The profile fix the lines call for.  A build that failed ran no game: only its memory can be the cause, never a capture or a missing module.
    static func cause(wasPlay: Bool, logText: String) -> ProfileFixRules.Action? {
        if wasPlay { return ProfileFixRules.match(logText: logText) }
        let memory = ProfileFixRules.table.filter { $0.action == .memoryPreset }
        let found = logText.split(whereSeparator: \.isNewline).suffix(800).contains { l in
            let line = l.lowercased()
            return memory.contains { ProfileFixRules.matches($0, line) }
        }
        return found ? .memoryPreset : nil
    }

    /// How the engine ended a game by leaving the process itself, without writing a line the launch's verdict reads (it then says « killed by iOS »):
    /// the game's own abort, or the disk left too small for the game's memory files (`hle_svc.c`: `_exit(42)` and `_exit(87)`).
    enum SelfStop: Equatable { case abort, diskFull }

    /// The only trace of such a stop is the session's `end` line (`session_events.c`): this run's, by its process id and written since it started
    /// (ids come back).  nil: the session ended another way, or wrote no end.
    static func selfStop(events: String, pid: Int32, since: TimeInterval) -> SelfStop? {
        for raw in events.split(whereSeparator: \.isNewline).reversed() {
            guard let obj = try? JSONSerialization.jsonObject(with: Data(raw.utf8)) as? [String: Any], obj["ev"] as? String == "end",
                  obj["pid"] as? Int == Int(pid), let at = obj["t"] as? Double, at >= since else { continue }
            guard obj["outcome"] as? String == "crash" else { return nil }
            switch obj["exit_code"] as? Int {
            case 42: return .abort
            case 87: return .diskFull
            default: return nil
            }
        }
        return nil
    }

    /// « Jouer » refused for want of the game's shader library (`IBUILDER_RC_NO_SHADER_LIBRARY`): nothing of the game ran, and no word of the logs says more.
    static func playRefusedForShaders(rc: Int32, wasPlay: Bool) -> Bool { wasPlay && rc == 4 }

    /// True when at least one error line reports a non-Vulkan, non-OpenGL shader failure:
    /// `DM_LIVE_SHADERS` is only read by the NVN path, never by `[vk]` or `[gl]`.
    static func offersLiveShadersSkip(errors: [String]) -> Bool {
        let subjects = ["shader", "spirv", "msl", "metal"]
        let words = ["error", "erreur", "failed", "échec", "echec", "fatal"]
        return errors.contains { raw in
            let l = raw.lowercased()
            guard !l.contains("[vk]"), !l.contains("[gl]") else { return false }
            return subjects.contains { l.contains($0) } && words.contains { l.contains($0) }
        }
    }

    /// A profile only fills what no row of the game chose.  The rows that would win over the one about to be applied are those the profile picker removes
    /// by hand: the rows of the profile before and of the new one.  Those the game has, with their value (`value`).
    static func rowsToClear(oldRows: [String: String], newRows: [String: String], value: (String) -> String?) -> [String: String] {
        var out: [String: String] = [:]
        for k in Set(oldRows.keys).union(newRows.keys) { if let v = value(k) { out[k] = v } }
        return out
    }

    /// The profile `wanted` is in place with no row of the game against it: applying it again would change nothing.
    static func profileInPlace(_ wanted: String, current: String, wantedRows: [String: String], value: (String) -> String?) -> Bool {
        current == wanted && wantedRows.allSatisfy { value($0.key) == nil || value($0.key) == $0.value }
    }

    /// Whether the run that failed really ran the game: a build, a launch refused before the engine started (keys, signature, nothing built) or one that
    /// needs the app opened again says nothing of its compatibility.  `hostSpent`: `ibuilder_host_spent`; `reloadRefused`: `ibuilder_boot_refused_reload`.
    static func gameRan(wasPlay: Bool, hostSpent: Bool, reloadRefused: Bool) -> Bool {
        wasPlay && hostSpent && !reloadRefused
    }
}
