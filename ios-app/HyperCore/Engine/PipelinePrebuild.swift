import Foundation
import SwiftUI
import UIKit

/// Runs the engine's `mtl_pso_prebuild_tool()` after a finished build when the opt-in setting
/// `build_prebuild_pipelines` is enabled (one preparation per app open).
///
/// The build is already complete and stamped before this runs, so an iOS kill mid-prebuild never
/// marks the build as failed. `LongJob` keeps the screen awake and holds iOS's background grace
/// without cancelling on expiration (the engine is already paused via `dm_gfx_suspend(1)` and
/// resumes when the app returns to foreground). On completion the host is marked spent
/// (`Engine.engineSpentInProcess`), so tapping « Jouer » reuses `reopenToPlayText`.
@MainActor
final class PipelinePrebuild: ObservableObject {
    static let shared = PipelinePrebuild()

    @Published private(set) var running = false
    @Published private(set) var stopping = false
    @Published private(set) var gameID = ""
    @Published private(set) var gameName = ""
    @Published private(set) var progress: PipelinePrebuildLogic.Progress = .unknown
    @Published var notice: String?

    private var ffiStarted = false
    private var longJob: LongJob?
    private var bgObservers: [NSObjectProtocol] = []
    /// One serial queue keeps background / foreground in order; the call can block, never on main.
    private let suspendQueue = DispatchQueue(label: "pipeline-prebuild.suspend", qos: .userInitiated)
    private var progressTask: Task<Void, Never>?

    /// Starts the post-build pipeline prebuild if eligible, else invokes `onFinished` immediately.
    /// `onFinished` runs on `@MainActor` once the prebuild ends (or is skipped) so `auto_shader_prep`
    /// and the build queue never compete with `setenv` or Metal compilation.
    func startAfterBuild(
        titleID: String?,
        name: String,
        configURL: URL,
        buildRC: Int32,
        onFinished: @escaping @MainActor () -> Void
    ) {
        let enabled = AppSettings.bool(PipelinePrebuildLogic.settingKey, default: PipelinePrebuildLogic.defaultEnabled)
        let prepareMode = PipelinePrebuildLogic.prepareMode(raw: AppSettings.string(PipelinePrebuildLogic.prepareModeKey))
        let shouldRun = PipelinePrebuildLogic.shouldRunAfterBuild(
            settingEnabled: enabled,
            prepareMode: prepareMode,
            engineSpent: Engine.engineSpentInProcess,
            alreadyRunning: running,
            buildRC: buildRC,
            isExportedPlayer: ExportedGame.isPlayer,
            titleID: titleID
        )
        guard shouldRun, let tid = titleID?.uppercased() else {
            if PipelinePrebuildLogic.effectivePostBuildEnabled(settingEnabled: enabled, prepareMode: prepareMode),
               buildRC == 0, Engine.engineSpentInProcess, !ExportedGame.isPlayer {
                RunJournal.app("préparation des pipelines ignorée (\(titleID ?? "?")) : moteur déjà utilisé dans cette ouverture de l'app (se fera au premier lancement)")
            }
            onFinished()
            return
        }

        running = true
        stopping = false
        ffiStarted = false
        gameID = tid
        gameName = name
        progress = .unknown
        notice = nil

        let docsPath = Engine.documents.path
        let bundlePath = Bundle.main.bundlePath
        let cfgPath = configURL.path
        let gpuNoBC: Int32 = gameapp_gpu_bc_textures() == 0 ? 1 : 0

        Task { @MainActor in
            // Stop any active ShaderPrep workers before mutating POSIX environ for the engine tool.
            let quiet = await ShaderPrep.shared.quiesceForEnvironmentChange()
            guard PipelinePrebuildLogic.shouldProceedAfterQuiesce(quiesced: quiet, stopRequested: self.stopping) else {
                if self.stopping {
                    RunJournal.app("préparation des pipelines arrêtée par le joueur avant démarrage (\(tid))")
                } else {
                    RunJournal.app("préparation des pipelines ignorée (\(tid)) : la préparation des shaders ne s'est pas arrêtée à temps")
                }
                self.running = false
                self.stopping = false
                self.progress = .unknown
                onFinished()
                return
            }

            self.beginBackgroundSupport()
            self.ffiStarted = true
            self.startProgressPolling()
            RunJournal.app("préparation des pipelines démarrée après le build (\(tid), \(name))")

            let code: Int32 = await Task.detached(priority: .userInitiated) {
                docsPath.withCString { d in
                    bundlePath.withCString { b in
                        cfgPath.withCString { c in
                            ibuilder_prebuild_pipelines(d, b, c, gpuNoBC)
                        }
                    }
                }
            }.value

            self.stopProgressPolling()
            self.endBackgroundSupport()
            self.ffiStarted = false
            self.running = false
            self.stopping = false
            self.progress = .unknown

            let outcome = PipelinePrebuildLogic.Outcome(ffiCode: code)
            switch outcome {
            case .done:
                RunJournal.app("préparation des pipelines terminée (\(tid)) : fermer puis rouvrir l'app pour jouer")
                self.notice = String(localized: "Pipelines prêts pour \(name) : ferme puis rouvre iBuilderNX pour jouer.")
            case .stopped:
                RunJournal.app("préparation des pipelines arrêtée par le joueur (\(tid)) : ce qui est écrit est gardé")
                self.notice = String(localized: "Préparation des pipelines arrêtée pour \(name) : ce qui est fait est gardé. Ferme puis rouvre iBuilderNX pour jouer.")
            case .stoppedBeforeLoad:
                RunJournal.app("préparation des pipelines arrêtée par le joueur avant chargement du moteur (\(tid))")
            case .skippedDepth:
                RunJournal.app("préparation des pipelines ignorée (\(tid)) : mode de profondeur inconnu dans game.tsv (se fera au premier lancement)")
                self.notice = String(localized: "Mode de profondeur inconnu pour \(name) : les pipelines seront préparés au premier lancement.")
            case .skippedSpent:
                RunJournal.app("préparation des pipelines ignorée (\(tid)) : moteur déjà utilisé dans cette session")
            case .skippedNoInputs:
                RunJournal.app("préparation des pipelines ignorée (\(tid)) : aucune liste ni paire à préparer")
            case .skippedUnloadable:
                RunJournal.app("préparation des pipelines ignorée (\(tid)) : framework non chargeable en session (export seul ou JIT absent)")
            case .failed:
                RunJournal.app("préparation des pipelines échouée (\(tid), code \(code)) : le jeu reste prêt et les préparera au premier lancement")
            }

            onFinished()
        }
    }

    /// Stops an active or starting prebuild cleanly via `mtl_warm_stop()`, keeping already-written archive files.
    func stop() {
        guard running, !stopping else { return }
        stopping = true
        RunJournal.app("arrêt demandé pour la préparation des pipelines (\(gameID))")
        guard ffiStarted else { return }
        Task.detached(priority: .userInitiated) {
            _ = ibuilder_prebuild_pipelines_stop()
        }
    }

    private func startProgressPolling() {
        stopProgressPolling()
        progressTask = Task { @MainActor [weak self] in
            while !Task.isCancelled {
                guard let self, self.running else { break }
                var d: Int32 = 0
                var t: Int32 = 0
                ibuilder_prebuild_pipelines_progress(&d, &t)
                let next = PipelinePrebuildLogic.nextProgress(
                    current: self.progress,
                    rawDone: Int(d),
                    rawTotal: Int(t)
                )
                if next != self.progress {
                    self.progress = next
                }
                try? await Task.sleep(nanoseconds: 250_000_000)
            }
        }
    }

    private func stopProgressPolling() {
        progressTask?.cancel()
        progressTask = nil
    }

    private func beginBackgroundSupport() {
        endBackgroundSupport()
        longJob = LongJob("pipeline-prebuild")
        // Seed initial state synchronously (non-blocking atomic store before FFI loads the host)
        // so a build that finished while locked starts paused in the engine right away.
        let initialBg = PipelinePrebuildLogic.initialSuspendFlag(
            isBackground: UIApplication.shared.applicationState == .background
        )
        ibuilder_prebuild_pipelines_suspend(initialBg)
        let nc = NotificationCenter.default
        let queue = suspendQueue
        bgObservers.append(nc.addObserver(forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main) { _ in
            queue.async { ibuilder_prebuild_pipelines_suspend(1) }
        })
        bgObservers.append(nc.addObserver(forName: UIApplication.willEnterForegroundNotification, object: nil, queue: .main) { _ in
            queue.async { ibuilder_prebuild_pipelines_suspend(0) }
        })
    }

    private func endBackgroundSupport() {
        for obs in bgObservers { NotificationCenter.default.removeObserver(obs) }
        bgObservers.removeAll()
        longJob?.end()
        longJob = nil
    }
}

/// Card shown on the Build tab while pipelines are prepared after a build, and briefly afterwards
/// to remind the player to close and reopen the app before playing.
struct PipelinePrebuildBuildCard: View {
    @ObservedObject private var prebuild = PipelinePrebuild.shared

    var body: some View {
        if prebuild.running {
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 8) {
                    if !prebuild.progress.showsBar {
                        ProgressView().controlSize(.small).tint(Theme.accent)
                    }
                    Text("Préparation des pipelines")
                        .font(Theme.display(15, .semibold))
                        .foregroundStyle(Theme.text)
                    Spacer()
                    Button(prebuild.stopping ? String(localized: "Arrêt en cours…") : String(localized: "Arrêter")) {
                        prebuild.stop()
                    }
                    .font(Theme.body(13, .semibold))
                    .foregroundStyle(Theme.warn)
                    .disabled(prebuild.stopping)
                }
                Text(prebuild.gameName)
                    .font(Theme.body(13, .medium))
                    .foregroundStyle(Theme.muted)
                    .lineLimit(1)
                if let frac = prebuild.progress.fraction {
                    ProgressBar(value: frac, height: 6)
                    Text(String(localized: "\(grouped(prebuild.progress.done)) / \(grouped(prebuild.progress.total)) pipelines préparés"))
                        .font(Theme.body(12))
                        .foregroundStyle(Theme.muted)
                        .monospacedDigit()
                }
            }
            .padding(14)
            .background(
                RoundedRectangle(cornerRadius: 14, style: .continuous)
                    .fill(Theme.surface)
                    .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.line))
            )
        } else if let note = prebuild.notice {
            HStack(alignment: .top, spacing: 10) {
                Image(systemName: "checkmark.circle.fill")
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(Theme.accent)
                    .padding(.top, 2)
                Text(note)
                    .font(Theme.body(12))
                    .foregroundStyle(Theme.text)
                    .fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 4)
                Button {
                    prebuild.notice = nil
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(Theme.muted)
                }
                .buttonStyle(.plain)
            }
            .padding(12)
            .background(
                RoundedRectangle(cornerRadius: 14, style: .continuous)
                    .fill(Theme.surface)
                    .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.line))
            )
        }
    }
}
