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

    /// Whether the run that failed really ran the game: a build, a launch refused before the engine started (keys, signature, nothing built) or one that
    /// needs the app opened again says nothing of its compatibility.  `hostSpent`: `ibuilder_host_spent`; `reloadRefused`: `ibuilder_boot_refused_reload`.
    static func gameRan(wasPlay: Bool, hostSpent: Bool, reloadRefused: Bool) -> Bool {
        wasPlay && hostSpent && !reloadRefused
    }
}
