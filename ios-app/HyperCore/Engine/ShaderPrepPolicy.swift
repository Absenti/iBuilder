import Foundation

/// What a « Préparer les shaders » run covers.
enum ShaderPrepScope: String, Equatable {
    case start, all
}

/// Pure, UI-independent snapshot of a game's shader preparation plan, shared by `ShaderPrep`,
/// `ShaderPrepSection`, `ShaderPrepMenuItem`, and `Shelf` so every view and play guard agrees.
struct ShaderPrepPlanState: Equatable {
    var total = 0
    var prepared = 0
    var doneCapMiB: Int? = nil
    var startTotal = 0
    var startDoneCapMiB: Int? = nil
    var seen = 0
    var nothing: String? = nil
}

/// Primary button state for a game's « Préparer les shaders » card.
enum ShaderPrepPrimaryAction: Equatable {
    case unavailable
    case complete
    case startReady
    case resume
    case prepare
}

/// Single source of truth for shader-preparation completeness, default scope, and play prompting.
enum ShaderPrepPolicy {
    static func capSatisfied(_ doneCapMiB: Int?, sourceCapMiB: Int) -> Bool {
        guard let doneCap = doneCapMiB else { return false }
        if doneCap == 0 { return true }
        return sourceCapMiB > 0 && doneCap >= sourceCapMiB
    }

    /// Whether the game's libraries are all prepared (either all libraries or up to the active MiB cap,
    /// read from `prepare.done`); a game with nothing to prepare counts as ready.
    static func isComplete(_ plan: ShaderPrepPlanState, sourceCapMiB: Int) -> Bool {
        if plan.nothing != nil || plan.total == 0 || plan.prepared >= plan.total { return true }
        return capSatisfied(plan.doneCapMiB, sourceCapMiB: sourceCapMiB)
    }

    /// Whether « Début du jeu » is prepared: a whole preparation covers it, else a run of that scope
    /// that finished (read from `prepare.start.done`, up to the active MiB cap like `isComplete`).
    static func isStartReady(_ plan: ShaderPrepPlanState, sourceCapMiB: Int) -> Bool {
        if isComplete(plan, sourceCapMiB: sourceCapMiB) {
            return plan.nothing == nil && plan.total > 0
        }
        guard plan.nothing == nil else { return false }
        return capSatisfied(plan.startDoneCapMiB, sourceCapMiB: sourceCapMiB)
    }

    /// « Début du jeu » when the plan has a `seen` group, else the whole plan. When « Début du jeu » is
    /// already prepared and the whole preparation is not, « Tout »: the sheet must not open on a disabled
    /// « Début du jeu prêt » button when there is more to do.
    static func defaultScope(_ plan: ShaderPrepPlanState?, sourceCapMiB: Int) -> ShaderPrepScope {
        guard let plan, plan.seen > 0 else { return .all }
        return isStartReady(plan, sourceCapMiB: sourceCapMiB) && !isComplete(plan, sourceCapMiB: sourceCapMiB) ? .all : .start
    }

    /// Whether tapping « Jouer » should warn the user that shaders are not prepared yet.
    /// Does not prompt once the full pack is complete, once « Début du jeu » is ready, or when at most
    /// 25 libraries remain.
    static func shouldPromptBeforePlay(_ plan: ShaderPrepPlanState, sourceCapMiB: Int) -> Bool {
        if isComplete(plan, sourceCapMiB: sourceCapMiB) || isStartReady(plan, sourceCapMiB: sourceCapMiB) {
            return false
        }
        return max(0, plan.total - plan.prepared) > 25
    }

    static func primaryAction(_ plan: ShaderPrepPlanState?, scope: ShaderPrepScope, sourceCapMiB: Int) -> ShaderPrepPrimaryAction {
        guard let plan, plan.nothing == nil, plan.total > 0 else { return .unavailable }
        if isComplete(plan, sourceCapMiB: sourceCapMiB) { return .complete }
        if scope == .start && isStartReady(plan, sourceCapMiB: sourceCapMiB) { return .startReady }
        if plan.prepared > 0 && plan.prepared < plan.total { return .resume }
        return .prepare
    }

    static func canStart(_ action: ShaderPrepPrimaryAction) -> Bool {
        action == .resume || action == .prepare
    }

    static func showReset(_ plan: ShaderPrepPlanState?, sourceCapMiB: Int) -> Bool {
        guard let plan else { return false }
        if plan.prepared > 0 { return true }
        return plan.nothing == nil && plan.total > 0
            && (isComplete(plan, sourceCapMiB: sourceCapMiB) || isStartReady(plan, sourceCapMiB: sourceCapMiB))
    }
}
