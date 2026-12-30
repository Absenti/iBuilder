import Foundation

/// Pure decision, progress, and outcome logic for the opt-in post-build pipeline prebuild
/// (`Settings > Build > "Préparer les pipelines à la fin du build"`).
///
/// The setting is OFF by default. When ON, after a build finishes and the game is stamped ready,
/// the app calls `mtl_pso_prebuild_tool()` once per app open (in-process) and then marks the host
/// spent so the player closes and reopens the app before playing. Subsequent builds in the same
/// app open skip this step and prepare pipelines at first launch.
enum PipelinePrebuildLogic {
    static let settingKey = "build_prebuild_pipelines"
    static let defaultEnabled = false

    /// App-wide « Préparation des pipelines » choice (`none` = Rien, `base` = Base, `all` = Tout).
    /// Stored in `Documents/gameapp.settings.tsv` under `prepareModeKey`.
    enum PrepareMode: String, CaseIterable, Equatable {
        case none = "none"
        case base = "base"
        case all = "all"
    }

    static let prepareModeKey = "pipeline_prepare_mode"
    static let defaultPrepareMode: PrepareMode = .base

    /// Parses the stored `pipeline_prepare_mode` value. Missing, empty, or unknown values (including
    /// upgrades from 0.2.8 where the key did not exist) default to `.base`.
    static func prepareMode(raw: String?) -> PrepareMode {
        switch raw?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "none": return .none
        case "all": return .all
        default: return .base
        }
    }

    /// Effective state of « Préparer les pipelines à la fin du build »: always false when
    /// « Préparation des pipelines » is « Rien », so the switch never lies by staying ON.
    static func effectivePostBuildEnabled(settingEnabled: Bool, prepareMode: PrepareMode) -> Bool {
        prepareMode != .none && settingEnabled
    }

    /// Monotonic progress snapshot (`total == 0` means total is not known yet or host lacks the
    /// progress symbol: the card shows the indeterminate spinner until `total > 0`).
    struct Progress: Equatable {
        let done: Int
        let total: Int

        static let unknown = Progress(done: 0, total: 0)

        var showsBar: Bool { total > 0 }

        var fraction: Double? {
            guard total > 0 else { return nil }
            return min(1, max(0, Double(done) / Double(total)))
        }
    }

    /// Mirror of `IBUILDER_PREBUILD_*` in `crates/ibuilder-ffi/include/ibuilder.h`.
    enum Outcome: Equatable {
        case done
        case stopped
        case stoppedBeforeLoad
        case skippedSpent
        case skippedDepth
        case skippedNoInputs
        case skippedUnloadable
        case failed

        init(ffiCode: Int32) {
            switch ffiCode {
            case 0: self = .done
            case 1: self = .stopped
            case 2: self = .skippedSpent
            case 3: self = .skippedDepth
            case 4: self = .skippedNoInputs
            case 5: self = .skippedUnloadable
            case 6: self = .stoppedBeforeLoad
            default: self = .failed
            }
        }

        /// True when the engine host was loaded and spent in this process, so the player must
        /// close and reopen the app before playing a game.
        var requiresAppReopen: Bool {
            switch self {
            case .done, .stopped: return true
            case .stoppedBeforeLoad, .skippedSpent, .skippedDepth, .skippedNoInputs, .skippedUnloadable, .failed: return false
            }
        }
    }

    /// Whether a just-finished build should run the post-build pipeline prebuild step.
    static func shouldRunAfterBuild(
        settingEnabled: Bool,
        prepareMode: PrepareMode = .base,
        engineSpent: Bool,
        alreadyRunning: Bool,
        buildRC: Int32,
        isExportedPlayer: Bool,
        titleID: String?
    ) -> Bool {
        guard effectivePostBuildEnabled(settingEnabled: settingEnabled, prepareMode: prepareMode),
              !engineSpent, !alreadyRunning, buildRC == 0, !isExportedPlayer else {
            return false
        }
        guard let tid = titleID?.trimmingCharacters(in: .whitespacesAndNewlines), !tid.isEmpty else {
            return false
        }
        return true
    }

    /// Whether the prebuild should proceed to FFI after `ShaderPrep.quiesceForEnvironmentChange()`.
    /// False if quiescing failed or the player already tapped « Arrêter » while waiting.
    static func shouldProceedAfterQuiesce(quiesced: Bool, stopRequested: Bool) -> Bool {
        quiesced && !stopRequested
    }

    /// Initial suspend flag seeded into `ibuilder_prebuild_pipelines_suspend` before FFI starts
    /// so a build that finishes while the phone is locked starts paused (`prepare_away`).
    static func initialSuspendFlag(isBackground: Bool) -> Int32 {
        isBackground ? 1 : 0
    }

    /// Applies a raw `(done, total)` reading monotonically so the displayed count never regresses.
    static func nextProgress(current: Progress, rawDone: Int, rawTotal: Int) -> Progress {
        guard rawTotal > 0 else {
            return current.total > 0 ? current : .unknown
        }
        let clampedDone = min(max(rawDone, 0), rawTotal)
        let monotonicDone = current.total == rawTotal ? max(current.done, clampedDone) : clampedDone
        return Progress(done: monotonicDone, total: rawTotal)
    }

    /// Whether the app should defer `auto_shader_prep` until the pipeline prebuild finishes
    /// (to avoid concurrent `setenv`/`getenv` and Metal compiler contention).
    static func shouldDeferShaderPrep(willRunPrebuild: Bool) -> Bool {
        willRunPrebuild
    }

    /// Whether tapping Play should be blocked immediately while a pipeline prebuild is still active
    /// (once finished, `Engine.engineSpentInProcess` takes over with the existing reopen flow).
    static func blocksPlayWhileRunning(prebuildRunning: Bool) -> Bool {
        prebuildRunning
    }
}
