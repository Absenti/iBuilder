import AppIntents
import Foundation

/// Siri / Apple Shortcuts AppIntents (iOS 17+).
///
/// None of them deletes or builds anything by itself: a Shortcut can run with the phone locked and while a build, a paused build or a transfer is in progress, which are
/// the cases the in-app guards exist for.  « Optimiser le stockage » therefore opens the app on its confirmation screen.
struct OptimizeStorageIntent: AppIntent {
    static var title: LocalizedStringResource = "Optimiser le stockage iBuilderNX"
    static var description = IntentDescription("Ouvre iBuilderNX sur l'écran qui liste ce qui peut être libéré (dossiers de travail abandonnés, anciens snapshots automatiques) et demande confirmation.")
    static var openAppWhenRun: Bool = true

    @MainActor
    func perform() async throws -> some IntentResult & ProvidesDialog {
        if ExportedGame.isPlayer {
            return .result(dialog: "Ce lecteur exporté ne gère pas le stockage de la bibliothèque : ouvre iBuilderNX.")
        }
        StorageOptimizeRequest.shared.pending = true
        return .result(dialog: "iBuilderNX s'ouvre sur la confirmation : rien n'est supprimé avant ton accord.")
    }
}

struct ScheduleShaderWarmupIntent: AppIntent {
    static var title: LocalizedStringResource = "Planifier la préparation des shaders"
    static var description = IntentDescription("Programme la préparation des shaders Metal des jeux de la file pendant la charge, quand iOS le permet.")

    @MainActor
    func perform() async throws -> some IntentResult & ProvidesDialog {
        guard !ExportedGame.isPlayer else {
            return .result(dialog: "Un lecteur exporté ne prépare pas de shaders : fais-le dans iBuilderNX.")
        }
        guard ShaderPrep.shared.scheduleOvernightWarmup() else {
            return .result(dialog: "iOS n'a pas accepté la planification (voir Réglages › Général › Actualisation en arrière-plan).")
        }
        return .result(dialog: ShaderPrep.shared.queue.isEmpty
            ? "Planifié, mais la file de préparation est vide : ajoute un jeu depuis sa page."
            : "Préparation des shaders planifiée pendant la charge (iOS décide du moment).")
    }
}

struct ExportActiveGameIntent: AppIntent {
    static var title: LocalizedStringResource = "Vérifier le jeu prêt à exporter"
    static var description = IntentDescription("Indique le nom du jeu construit dont les fichiers sont en place pour l'export IPA dans iBuilderNX.")

    func perform() async throws -> some IntentResult & ProvidesDialog {
        if ExportedGame.isPlayer {
            return .result(dialog: "Cette app est un lecteur exporté : il n'y a rien à exporter.")
        }
        let name: String? = await Task.detached(priority: .utility) { () -> String? in
            guard let id = IPAExport.exportableGameId() else { return nil }
            let text = try? String(contentsOf: Engine.gameDir(id).appendingPathComponent("name.txt"), encoding: .utf8)
            let n = text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            return n.isEmpty ? id : n
        }.value
        if let name {
            return .result(dialog: "« \(name) » est prêt à être exporté en IPA dans iBuilderNX.")
        }
        return .result(dialog: "Aucun jeu construit n'est en place pour l'export IPA actuellement.")
    }
}

struct IBuilderShortcuts: AppShortcutsProvider {
    static var appShortcuts: [AppShortcut] {
        AppShortcut(
            intent: OptimizeStorageIntent(),
            phrases: ["Optimiser le stockage dans \(.applicationName)"],
            shortTitle: "Optimiser le stockage",
            systemImageName: "internaldrive"
        )
        AppShortcut(
            intent: ScheduleShaderWarmupIntent(),
            phrases: ["Préparer les shaders dans \(.applicationName)"],
            shortTitle: "Préparer les shaders",
            systemImageName: "flame"
        )
        AppShortcut(
            intent: ExportActiveGameIntent(),
            phrases: ["Vérifier l'export IPA dans \(.applicationName)"],
            shortTitle: "Jeu exportable",
            systemImageName: "square.and.arrow.up"
        )
    }
}
