import SwiftUI

/// The game sheet's « Préparer les shaders » block: what is to prepare, the buttons, the progress of the run, a way to the queue.
/// Libraries only: the pipelines are built by the engine while the game runs (the card says so; it never claims otherwise).
struct ShaderPrepSection: View {
    let game: GameEntry
    @ObservedObject private var prep = ShaderPrep.shared
    @EnvironmentObject private var chain: ChainRunner
    @Environment(\.gameAccent) private var gameAccent
    @State private var showQueue = false
    /// the player's choice for the next run; nil: the default (« Début du jeu » when the game has a list for it)
    @State private var scopeChoice: ShaderPrep.Scope?
    @State private var gpuArchive = GpuArchiveStatus()
    @State private var confirmGpuArchive = false
    /// the game this block shows: a list that arrives late is of the game before, when the queue went on meanwhile
    @State private var shownID = ""

    private var scope: ShaderPrep.Scope { scopeChoice ?? prep.defaultScope(plan) }
    private var running: Bool { prep.isCurrent(game.id) }
    private var plan: ShaderPrep.Plan? { prep.plan(game.id) }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 6) {
                SectionLabel(title: "Préparation shaders")
                InfoHintButton(
                    title: "Préparation des shaders",
                    message: "Compile à l'avance les bibliothèques Metal du jeu pour éviter les saccades dès la première partie. Les shaders déjà en AIR (.metallib) n'ont aucune compilation requise."
                )
                Spacer()
                Button { showQueue = true } label: {
                    HStack(spacing: 4) {
                        Image(systemName: "slider.horizontal.3").font(.system(size: 11, weight: .semibold))
                        Text("Réglages").font(Theme.body(12, .semibold))
                    }
                    .foregroundStyle(gameAccent)
                }.buttonStyle(.plain)
            }
            if let p = plan, p.airCount + p.total > 0 {
                let totalAll = p.airCount + p.total
                let airFrac = Double(p.airCount) / Double(totalAll)
                let metalFrac = Double(p.prepared) / Double(totalAll)
                VStack(alignment: .leading, spacing: 6) {
                    GeometryReader { g in
                        ZStack(alignment: .leading) {
                            Capsule().fill(Theme.raised)
                            HStack(spacing: 2) {
                                if p.airCount > 0 {
                                    RoundedRectangle(cornerRadius: 3).fill(Theme.ok)
                                        .frame(width: max(4, g.size.width * airFrac))
                                }
                                if p.prepared > 0 {
                                    RoundedRectangle(cornerRadius: 3).fill(gameAccent)
                                        .frame(width: max(4, g.size.width * metalFrac))
                                }
                            }
                            .clipShape(Capsule())
                        }
                    }
                    .frame(height: 8)
                    HStack(spacing: 8) {
                        if p.airCount > 0 {
                            Text("AIR \(grouped(p.airCount))")
                                .font(Theme.body(11, .semibold)).foregroundStyle(Theme.ok)
                        }
                        if p.total > 0 {
                            Text(".metal \(grouped(p.prepared))/\(grouped(p.total))")
                                .font(Theme.body(11, .semibold)).foregroundStyle(gameAccent)
                        }
                        if p.pipelines > 0 {
                            Text("· \(grouped(p.pipelines)) pipelines")
                                .font(Theme.body(11)).foregroundStyle(Theme.dim)
                        }
                    }
                }
            }
            Text(statusLine).font(Theme.body(13)).foregroundStyle(Theme.text).fixedSize(horizontal: false, vertical: true)
            if running { progress } else { buttons }
            if !running, let n = prep.notice { Text(n).font(Theme.body(12)).foregroundStyle(Theme.warn) }
            Divider().background(Theme.line)
            gpuArchiveBlock
        }
        .padding(16)
        .cardSurface()
        .onAppear { load() }
        // « Préparation des shaders » keeps this block in place when the queue goes to its next game: the GPU archive's counts, the chosen scope and a question
        // still asked were the previous game's, and its buttons act on the new one
        .onChange(of: game.id) { _, _ in
            scopeChoice = nil
            confirmGpuArchive = false
            load()
        }
        .onChange(of: chain.runEndCount) { _, _ in
            prep.refreshPlan(game.id, force: true)
            refreshGpuArchive()
        }
        .sheet(isPresented: $showQueue) { ShaderPrepQueueSheet() }
        .alert("Pré-compiler l'archive GPU ?", isPresented: $confirmGpuArchive) {
            Button("Pré-compiler au prochain lancement") {
                GpuArchivePrepLogic.armPrecompile(gameDir: Engine.gameDir(game.id), clearExisting: gpuArchive.staleOS)
                refreshGpuArchive()
            }
            Button("Annuler", role: .cancel) {}
        } message: {
            Text("Archive temporaire : valable uniquement pour cet iPhone et cette version d'iOS (recréée automatiquement après une mise à jour iOS). Supprime les saccades de compilation sans augmenter les FPS.")
        }
    }

    private func load() {
        let asked = game.id
        shownID = asked
        prep.refreshPlan(game.id, force: true)
        refreshGpuArchive()
        // the plan counts and orders the shaders by the game's list: asked for when it is not here, and the plan read again with it
        SeedLists.shared.inBackground(game.id, going: "la préparation se fait") {
            prep.refreshPlan(game.id, force: true)
            if shownID == asked { refreshGpuArchive() }
        }
    }

    private func refreshGpuArchive() {
        let tid = game.id
        let docs = Engine.documents
        var dirs = [
            docs.appendingPathComponent("profile-derived/\(tid)"),
            SeedLists.folderURL.appendingPathComponent(tid),
            docs.appendingPathComponent("profiles-cache/\(tid)"),
        ]
        if let bundle = Bundle.main.resourceURL {
            dirs.append(bundle.appendingPathComponent("dm/games/\(tid)"))
        }
        gpuArchive = GpuArchivePrepLogic.inspect(gameDir: Engine.gameDir(tid), manifestDirs: dirs)
    }

    private var gpuArchiveStatusLine: String {
        if gpuArchive.armed {
            return String(localized: "Pré-compilation de l'archive GPU programmée pour le prochain lancement.")
        }
        if gpuArchive.staleOS {
            return String(localized: "Archive GPU obsolète (mise à jour iOS détectée) · à pré-compiler.")
        }
        if gpuArchive.archivedPipelines > 0 {
            return String(localized: "Archive GPU : \(grouped(gpuArchive.archivedPipelines)) pipelines (\(byteText(gpuArchive.archiveBytes)))")
        }
        if gpuArchive.archiveFiles > 0 {
            return String(localized: "Archive GPU : \(byteText(gpuArchive.archiveBytes))")
        }
        if gpuArchive.userPipelines > 0 {
            return String(localized: "Archive GPU vide · \(grouped(gpuArchive.userPipelines)) pipelines connus prêts à pré-compiler.")
        }
        if gpuArchive.hasSeedManifest {
            return String(localized: "Archive GPU vide · liste du jeu prête à pré-compiler.")
        }
        return String(localized: "Aucune liste de pipelines encore connue : lance le jeu une fois pour enregistrer ses pipelines.")
    }

    private var gpuArchiveBlock: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                SectionLabel(title: "Archive GPU (temporaire)")
                InfoHintButton(
                    title: "Archive GPU temporaire",
                    message: "Stocke les pipelines déjà compilés pour la puce de cet iPhone et cette version d'iOS. Utile après une mise à jour iOS ou après synchronisation NAS : supprime les saccades au lancement sans augmenter les FPS."
                )
                Spacer()
            }
            Text(gpuArchiveStatusLine)
                .font(Theme.body(12))
                .foregroundStyle(gpuArchive.staleOS ? Theme.warn : Theme.text)
                .fixedSize(horizontal: false, vertical: true)
            Text("Temporaire : valable uniquement pour cet iPhone et cette version d'iOS (recréée après une mise à jour iOS). Supprime les saccades sans augmenter les FPS.")
                .font(Theme.body(11))
                .foregroundStyle(Theme.dim)
                .fixedSize(horizontal: false, vertical: true)
            HStack(spacing: 8) {
                if gpuArchive.armed {
                    CapsuleButton(title: "Annuler la pré-compilation", kind: .secondary, height: 40, font: 14) {
                        GpuArchivePrepLogic.cancelPrecompile(gameDir: Engine.gameDir(game.id))
                        refreshGpuArchive()
                    }
                } else {
                    CapsuleButton(title: "Pré-compiler l'archive GPU", symbol: "cpu", kind: .secondary, height: 40, font: 14, enabled: gpuArchive.canPrecompile) {
                        confirmGpuArchive = true
                    }
                }
                if gpuArchive.archiveFiles > 0 {
                    CapsuleButton(title: "Vider", kind: .secondary, height: 40, font: 14, expand: false) {
                        GpuArchivePrepLogic.clearArchives(gameDir: Engine.gameDir(game.id))
                        refreshGpuArchive()
                    }
                }
            }
        }
    }

    private var statusLine: String {
        if running {
            return prep.live.state == "paused" ? String(localized: "En pause") : String(localized: "Préparation en cours")
        }
        guard let p = plan else { return String(localized: "Lecture du paquet…") }
        if let why = p.nothing.map({ StageTextLogic.nothingToPrepare($0) }) {
            var s = why.prefix(1).uppercased() + why.dropFirst()
            if p.airCount > 0 { s += "\n" + String(localized: "Déjà prêts en AIR (.metallib) : \(grouped(p.airCount))") }
            return s
        }
        if prep.isComplete(p), p.total > 0 {
            var s: String
            if p.prepared >= p.total {
                s = p.prepared == 1 ? String(localized: "Préparé : 1 bibliothèque") : String(localized: "Préparé : \(grouped(p.prepared)) bibliothèques")
            } else {
                s = String(localized: "Préparé : \(grouped(p.prepared)) sur \(grouped(p.total)) bibliothèques")
            }
            if p.airCount > 0 { s += "\n" + String(localized: "Déjà prêts en AIR (.metallib) : \(grouped(p.airCount))") }
            return s
        }
        let todo = p.total == 1 ? String(localized: "À préparer : 1 bibliothèque") : String(localized: "À préparer : \(grouped(p.total)) bibliothèques")
        var order: [String] = []
        if p.played > 0 { order.append(String(localized: "\(grouped(p.played)) jouées")) }
        if p.seen > 0 { order.append(String(localized: "\(grouped(p.seen)) vues en test")) }
        if p.seed > 0 { order.append(String(localized: "\(grouped(p.seed)) liste du jeu")) }
        var s = ""
        if prep.isStartReady(p) { s += String(localized: "Début du jeu prêt") + "\n" }
        s += todo + (p.prepared > 0 ? " · " + String(localized: "déjà préparées : \(grouped(p.prepared))") : "")
        if p.airCount > 0 { s += "\n" + String(localized: "Déjà prêts en AIR (.metallib) : \(grouped(p.airCount))") }
        if !order.isEmpty { s += "\n" + String(localized: "\(order.joined(separator: " · ")), du plus utile au moins utile (les plus utiles sont compilées en dernier)") }
        if p.hugeSkipped == 1 { s += "\n" + String(localized: "1 très gros shader jamais demandé par le jeu laissé de côté") }
        else if p.hugeSkipped > 1 { s += "\n" + String(localized: "\(p.hugeSkipped) très gros shaders jamais demandés par le jeu laissés de côté") }
        if prep.isQueued(game.id) { s += "\n" + String(localized: "Dans la file") }
        return s
    }

    private var buttons: some View {
        let p = plan
        let action = prep.primaryAction(p, scope: scope)
        let can = ShaderPrepPolicy.canStart(action)
        let other = prep.current != nil && !prep.isCurrent(game.id)
        let primaryTitle: LocalizedStringKey
        let primarySymbol: String
        if other && can {
            primaryTitle = "Ajouter à la file"
            primarySymbol = "plus"
        } else {
            switch action {
            case .complete:
                primaryTitle = "Shaders préparés"
                primarySymbol = "checkmark"
            case .startReady:
                primaryTitle = "Début du jeu prêt"
                primarySymbol = "checkmark"
            case .resume:
                primaryTitle = "Reprendre"
                primarySymbol = "bolt.fill"
            case .prepare, .unavailable:
                primaryTitle = "Préparer les shaders"
                primarySymbol = "bolt.fill"
            }
        }
        return VStack(spacing: 8) {
            if !prep.isQueued(game.id), let p, p.nothing == nil, p.seen > 0, action != .complete { scopePicker(p) }
            HStack(spacing: 8) {
                if prep.isQueued(game.id) {
                    CapsuleButton(title: prep.stopped ? "Reprendre la file" : "Dans la file", symbol: "list.number", height: 44, font: 15, enabled: prep.stopped) { prep.resumeQueue() }
                    CapsuleButton(title: "Retirer", kind: .secondary, height: 44, font: 15, expand: false) { prep.dequeue(game.id) }
                } else {
                    CapsuleButton(title: primaryTitle, symbol: primarySymbol, height: 44, font: 15, enabled: can) {
                        prep.enqueue(game.id, name: game.name, scope: p == nil ? nil : scope)
                    }
                }
                if prep.showReset(p) {
                    CapsuleButton(title: "Refaire", kind: .secondary, height: 44, font: 15, expand: false) { prep.reset(game.id) }
                }
            }
            if prep.busyElsewhere, prep.isQueued(game.id) {
                Text("Un build ou une partie est en cours : la préparation attend.").font(Theme.body(12)).foregroundStyle(Theme.muted)
            }
        }
    }

    /// « Début du jeu · 7 279 shaders » or « Tout · 42 800 shaders »: what the next run prepares.
    private func scopePicker(_ p: ShaderPrep.Plan) -> some View {
        let startLabel = p.startTotal == 1 ? String(localized: "Début du jeu · 1 shader") : String(localized: "Début du jeu · \(grouped(p.startTotal)) shaders")
        let allLabel = p.total == 1 ? String(localized: "Tout · 1 shader") : String(localized: "Tout · \(grouped(p.total)) shaders")
        return VStack(alignment: .leading, spacing: 4) {
            Picker("Portée de la préparation", selection: Binding(get: { scope }, set: { scopeChoice = $0 })) {
                Text(verbatim: startLabel).tag(ShaderPrep.Scope.start)
                Text(verbatim: allLabel).tag(ShaderPrep.Scope.all)
            }.pickerStyle(.segmented)
            if scope == .start {
                Text("Ce que cet appareil a joué et ce que les tests ont vu en premier : l'écran-titre, l'ouverture, le début du jeu. Le reste se compile au lancement du jeu ou pendant la partie.")
                    .font(Theme.body(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    /// The tick where the START of the game begins on the bar. The run compiles the least important libraries first and the start of the game LAST (the newest in Metal's cache, which evicts the
    /// oldest first), so the start is the tail of the bar, from `Live.startBegin` to the end (`Live.startEnd == total`), and the game is ready when the bar is full. None for a « Début du jeu » run
    /// (the whole bar is the start) or without a start set.
    @ViewBuilder
    private func thresholdTick(_ l: ShaderPrep.Live) -> some View {
        if l.startEnd > 0, l.total > 0, l.startBegin > 0, l.startBegin < l.total {
            GeometryReader { g in
                RoundedRectangle(cornerRadius: 1).fill(Theme.text)
                    .frame(width: 2, height: 12)
                    .position(x: g.size.width * Double(l.startBegin) / Double(l.total), y: g.size.height / 2)
            }
            .allowsHitTesting(false)
        }
    }

    private func thresholdCaption(_ l: ShaderPrep.Live) -> String? {
        guard l.startEnd > 0, l.total > 0 else { return nil }
        if l.startBegin == 0 { return String(localized: "Jouable dès que la barre est pleine") }
        if l.done < l.startBegin { return String(localized: "Jouable quand la barre est pleine : le début du jeu se compile en dernier, à partir de la bibliothèque \(grouped(l.startBegin + 1))") }
        return String(localized: "Début du jeu : \(grouped(l.done - l.startBegin)) sur \(grouped(l.startEnd - l.startBegin))")
    }

    private var progress: some View {
        let l = prep.live
        return VStack(alignment: .leading, spacing: 8) {
            ProgressView(value: l.fraction).tint(gameAccent)
                .overlay { thresholdTick(l) }
            if let caption = thresholdCaption(l) {
                Text(verbatim: caption).font(Theme.body(12)).foregroundStyle(l.done >= l.startBegin ? gameAccent : Theme.muted)
            }
            Text("Bibliothèques \(grouped(l.done)) sur \(grouped(l.total))").font(Theme.body(13, .semibold)).foregroundStyle(Theme.text)
            Text(String(localized: "Déjà dans le cache de Metal : \(grouped(l.hit)) · compilées : \(grouped(l.compiled - l.hit)) · partagées ou déjà faites : \(grouped(l.skipped))") + (l.failed > 0 ? " · " + String(localized: "sans compilation : \(l.failed)") : ""))
                .font(Theme.body(12)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
            if let air = plan?.airCount, air > 0 {
                Text("Déjà prêts en AIR (.metallib) : \(grouped(air))")
                    .font(Theme.body(12)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
            }
            Text([elapsedText(l.elapsed), l.message, l.workers > 0 ? (l.workers == 1 ? String(localized: "1 tâche") : String(localized: "\(l.workers) tâches")) : nil].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · "))
                .font(Theme.body(12)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
            if let chip = BuildHeat.chip(prep.thermal) { Text("Téléphone : \(chip)").font(Theme.body(12)).foregroundStyle(Theme.warn) }
            if prep.busyElsewhere { Text("Un build ou une partie est en cours : en attente.").font(Theme.body(12)).foregroundStyle(Theme.warn) }
            HStack(spacing: 8) {
                if prep.userPaused {
                    CapsuleButton(title: "Reprendre", symbol: "play.fill", height: 40, font: 14) { prep.resume() }
                } else {
                    CapsuleButton(title: "Pause", symbol: "pause.fill", kind: .secondary, height: 40, font: 14) { prep.pause() }
                }
                CapsuleButton(title: "Annuler", kind: .secondary, height: 40, font: 14) { prep.cancel() }
            }
        }
    }
}

/// The queue of games to prepare, and the two settings: how many tasks at once, and at which priority.
struct ShaderPrepQueueSheet: View {
    @ObservedObject private var prep = ShaderPrep.shared
    @EnvironmentObject private var library: LibraryStore
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    Text("File de préparation").font(Theme.display(22, .bold)).foregroundStyle(Theme.text)
                    Spacer()
                    RoundIconButton(symbol: "xmark", size: 36, label: "Fermer") { dismiss() }
                }
                if prep.queue.isEmpty {
                    Text("Aucun jeu en file. Ajoute un jeu depuis sa page ou en appuyant longuement sur sa jaquette.").font(Theme.body(13)).foregroundStyle(Theme.muted)
                } else {
                    GroupCard {
                        ForEach(Array(prep.queue.enumerated()), id: \.element.id) { i, item in
                            if i > 0 { Hairline() }
                            HStack {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(item.name).font(Theme.display(16, .medium)).foregroundStyle(Theme.text).lineLimit(1)
                                    Text(state(of: item)).font(Theme.body(12)).foregroundStyle(Theme.muted)
                                }
                                Spacer()
                                Button { prep.dequeue(item.id) } label: { Image(systemName: "xmark").foregroundStyle(Theme.muted) }.buttonStyle(.plain)
                            }
                            .padding(.horizontal, 16).padding(.vertical, 12)
                        }
                    }
                    HStack(spacing: 8) {
                        if prep.stopped { CapsuleButton(title: "Reprendre la file", symbol: "play.fill", height: 44, font: 15) { prep.resumeQueue() } }
                        CapsuleButton(title: "Vider la file", kind: .secondary, height: 44, font: 15) { prep.clearQueue() }
                    }
                }
                SectionLabel(title: "Réglages")
                GroupCard {
                    HStack {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("Tâches").font(Theme.display(16, .medium)).foregroundStyle(Theme.text)
                            if prep.cooling {
                                Text("1 tâche en Mode doux").font(Theme.body(11)).foregroundStyle(Theme.muted)
                            }
                        }
                        Spacer()
                        Picker("Tâches", selection: Binding(get: { prep.workers }, set: { prep.workers = $0 })) {
                            ForEach(1...4, id: \.self) { Text(verbatim: String($0)).tag($0) }
                        }.pickerStyle(.segmented).frame(maxWidth: 190).disabled(prep.cooling)
                    }
                    .padding(.horizontal, 16).padding(.vertical, 10)
                    Hairline()
                    HStack {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("Priorité").font(Theme.display(16, .medium)).foregroundStyle(Theme.text)
                            if prep.cooling {
                                Text("Basse en Mode doux").font(Theme.body(11)).foregroundStyle(Theme.muted)
                            }
                        }
                        Spacer()
                        Picker("Priorité", selection: Binding(get: { prep.priority }, set: { prep.priority = $0 })) {
                            Text("Basse").tag("background")
                            Text("Normale").tag("utility")
                        }.pickerStyle(.segmented).frame(maxWidth: 220).disabled(prep.cooling)
                    }
                    .padding(.horizontal, 16).padding(.vertical, 10)
                    Hairline()
                    Toggle("Mode doux", isOn: Binding(get: { prep.cooling }, set: { prep.cooling = $0 }))
                        .font(Theme.display(16, .medium)).foregroundStyle(Theme.text)
                        .padding(.horizontal, 16).padding(.vertical, 10)
                    Hairline()
                    Toggle("Continuer quand je quitte l'app", isOn: Binding(get: { prep.continueInBackground }, set: { prep.continueInBackground = $0 }))
                        .font(Theme.display(16, .medium)).foregroundStyle(Theme.text)
                        .padding(.horizontal, 16).padding(.vertical, 10)
                    Hairline()
                    Toggle("Pause quand l'\(DeviceCompat.deviceWord) chauffe", isOn: Binding(get: { prep.heatPause }, set: { prep.heatPause = $0 }))
                        .font(Theme.display(16, .medium)).foregroundStyle(Theme.text)
                        .padding(.horizontal, 16).padding(.vertical, 10)
                    Hairline()
                    // label above, picker full width: a fixed 310 pt picker beside the label overflowed every 375–393 pt iPhone (12 mini to 15)
                    VStack(alignment: .leading, spacing: 8) {
                        Text("Plafond").font(Theme.display(16, .medium)).foregroundStyle(Theme.text)
                        Picker("Plafond", selection: Binding(get: { prep.sourceCapMiB }, set: { prep.sourceCapMiB = $0 })) {
                            Text("400 Mo").tag(400)
                            Text("700 Mo").tag(700)
                            Text("900 Mo").tag(900)
                            Text("1,8 Go").tag(1800)
                            Text("Tout").tag(0)
                        }.pickerStyle(.segmented).frame(maxWidth: .infinity)
                    }
                    .padding(.horizontal, 16).padding(.vertical, 10)
                }
                Text("Plafond : le cache de Metal d'une app fait environ 1 Go et chaque bibliothèque y pèse à peu près le poids de sa source (environ 5 500 bibliothèques d'Ocarina) ; il oublie d'abord les plus anciennes, et le jeu en compile aussi pendant la partie : 700 Mo laisse de la place à celles-là. La préparation garde les bibliothèques les plus utiles qui tiennent sous le plafond et les compile en dernier : le noyau de calcul du jeu, ce que tu as joué, ce que les tests ont vu en premier, puis la liste du jeu et le reste. Les shaders énormes que le jeu ne demande jamais sont laissés de côté. Avant chaque partie, l'app vérifie en quelques secondes que le début du jeu est encore dans le cache.")
                    .font(Theme.body(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
                Text("Mode doux : une seule tâche à la priorité « Basse », quels que soient les réglages Tâches et Priorité ci-dessus. Il ne décide ni de ce qui se passe quand tu quittes l'app ni de la chaleur : ce sont les deux réglages suivants.")
                    .font(Theme.body(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
                Text("Continuer quand je quitte l'app : la préparation se poursuit quand tu quittes l'app (tâche d'arrière-plan d'iOS 26), avec ou sans le Mode doux et quelle que soit la priorité. iOS peut l'arrêter quand il veut ; elle reprend alors quand tu reviens dans l'app.")
                    .font(Theme.body(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
                Text("Pause quand l'\(DeviceCompat.deviceWord) chauffe : désactivé, la préparation ne s'arrête ni ne ralentit jamais à cause de la chaleur et garde tes réglages, même quand l'\(DeviceCompat.deviceWord) est très chaud. Un \(DeviceCompat.deviceWord) chaud, c'est à toi de le décider : iOS peut le ralentir lui-même et la chaleur use la batterie. Activé, elle n'utilise qu'une tâche quand l'\(DeviceCompat.deviceWord) est tiède, s'arrête quand il est chaud et reprend dès qu'il est revenu à tiède ou à froid.")
                    .font(Theme.body(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
                Text("Tâches 1 à 4 : 3 et 4 tâches tournent réellement en parallèle (jusqu'à 4 sur A17 Pro / iPad puce M une fois le Mode doux coupé), mais sur iPhone 2 tâches reste le meilleur compromis car le compilateur Metal gagne peu au-delà tout en chauffant davantage. « Doux » (Réglages › Cadence de build) n'en garde qu'une, avec ou sans la pause à la chaleur. La priorité « Basse » fait travailler les cœurs économes : l'interface et les builds restent fluides, la préparation est plus lente ; « Normale » va plus vite mais se sent davantage. Un changement de priorité vaut pour la prochaine préparation.")
                    .font(Theme.body(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
                Text("Log : \("Documents/gameapp.prepare.log")").font(.system(size: 11, design: .monospaced)).foregroundStyle(Theme.dim)
            }
            .padding(20)
        }
        .background(Theme.sheet.ignoresSafeArea())
        .preferredColorScheme(.dark)
    }

    private func state(of item: ShaderPrep.QueueItem) -> String {
        if prep.isCurrent(item.id) {
            let l = prep.live
            let run = l.state == "paused" || prep.userPaused ? String(localized: "en pause · \(grouped(l.done)) sur \(grouped(l.total))")
                                                             : String(localized: "en cours · \(grouped(l.done)) sur \(grouped(l.total))")
            return item.scope == ShaderPrep.Scope.start.rawValue ? run + " · " + String(localized: "Début du jeu") : run
        }
        let base = prep.stopped ? String(localized: "en attente de la reprise") : String(localized: "en attente")
        return item.scope == ShaderPrep.Scope.start.rawValue ? base + " · " + String(localized: "Début du jeu") : base
    }
}

/// « 3 412 »: a space groups the thousands.
func grouped(_ n: Int) -> String {
    let f = NumberFormatter()
    f.numberStyle = .decimal
    return f.string(from: NSNumber(value: n)) ?? "\(n)"
}

func elapsedText(_ s: Double) -> String? {
    guard s >= 1 else { return nil }
    let t = Int(s)
    if t >= 3600 { return String(localized: "\(t / 3600) h \(String(format: "%02d", t % 3600 / 60)) min") }
    if t >= 60 { return String(localized: "\(t / 60) min \(String(format: "%02d", t % 60)) s") }
    return String(localized: "\(t) s")
}

/// The library's long-press item: « Préparer les shaders », or « Retirer de la file de shaders » when the game is already queued.
struct ShaderPrepMenuItem: View {
    let game: GameEntry
    @ObservedObject private var prep = ShaderPrep.shared
    @EnvironmentObject private var shelf: Shelf

    var body: some View {
        if prep.isQueued(game.id) {
            Button { prep.dequeue(game.id) } label: { Label("Retirer de la file de shaders", systemImage: "xmark") }
        } else if let p = prep.plan(game.id), prep.isComplete(p) {
            EmptyView()
        } else {
            Button { prep.enqueue(game.id, name: game.name) { shelf.notice = $0 } } label: { Label("Préparer les shaders", systemImage: "bolt.fill") }
        }
    }
}

/// The preparation running now, opened from the « Shaders · n % » pill: the game's « Préparation shaders » block (progress, pause, stop) and
/// the way to the queue. It keeps showing the game it opened on once that run ends, so the result stays readable.
struct ShaderPrepNowSheet: View {
    @ObservedObject private var prep = ShaderPrep.shared
    @EnvironmentObject private var library: LibraryStore
    @Environment(\.dismiss) private var dismiss
    @State private var shownID: String?
    @State private var showQueue = false

    private var game: GameEntry? {
        guard let id = prep.current ?? shownID else { return nil }
        return library.games.first { $0.id.caseInsensitiveCompare(id) == .orderedSame }
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Préparation des shaders").font(Theme.display(22, .bold)).foregroundStyle(Theme.text)
                        if let game { Text(game.name).font(Theme.body(13)).foregroundStyle(Theme.muted).lineLimit(1) }
                    }
                    Spacer()
                    RoundIconButton(symbol: "xmark", size: 36, label: "Fermer") { dismiss() }
                }
                if let game {
                    ShaderPrepSection(game: game)
                } else {
                    Text("Aucune préparation en cours.").font(Theme.body(13)).foregroundStyle(Theme.muted)
                }
                if !prep.queue.isEmpty || game == nil {
                    CapsuleButton(title: "File et réglages", symbol: "slider.horizontal.3", kind: .secondary, height: 44, font: 15) { showQueue = true }
                }
            }
            .padding(20)
        }
        .background(Theme.sheet.ignoresSafeArea())
        .preferredColorScheme(.dark)
        .onAppear { shownID = prep.current }
        .onChange(of: prep.current) { _, id in if let id { shownID = id } }
        .sheet(isPresented: $showQueue) { ShaderPrepQueueSheet() }
    }
}

/// The Build tab's card of the shader preparation: the game under way, its progress and what waits in the queue. A tap opens the preparation
/// (`ShaderPrepNowSheet`): no need to look for it on the game's page.
struct ShaderPrepBuildCard: View {
    @ObservedObject private var prep = ShaderPrep.shared
    @EnvironmentObject private var library: LibraryStore
    @State private var open = false

    private func name(_ id: String) -> String {
        prep.queue.first { $0.id == id }?.name
            ?? library.games.first { $0.id.caseInsensitiveCompare(id) == .orderedSame }?.name ?? id
    }

    var body: some View {
        if prep.current != nil || !prep.queue.isEmpty {
            Button { open = true } label: {
                VStack(alignment: .leading, spacing: 8) {
                    HStack(spacing: 8) {
                        Image(systemName: "cpu").font(.system(size: 13, weight: .semibold)).foregroundStyle(Theme.accent)
                        Text("Préparation des shaders").font(Theme.display(15, .semibold)).foregroundStyle(Theme.text)
                        Spacer()
                        Image(systemName: "chevron.right").font(.system(size: 11, weight: .bold)).foregroundStyle(Theme.muted)
                    }
                    if let id = prep.current {
                        let live = prep.live
                        Text(name(id)).font(Theme.body(13, .medium)).foregroundStyle(Theme.text).lineLimit(1)
                        ProgressBar(value: live.fraction, height: 5)
                        HStack {
                            Text(live.state == "paused" ? String(localized: "En pause") : String(localized: "\(live.done) / \(live.total) bibliothèques"))
                            Spacer()
                            Text(verbatim: "\(Int((live.fraction * 100).rounded())) %")
                        }
                        .font(Theme.body(11)).foregroundStyle(Theme.muted)
                    }
                    let waiting = prep.queue.filter { $0.id != prep.current }.count
                    if waiting > 0 {
                        Text(waiting == 1 ? String(localized: "1 jeu en attente") : String(localized: "\(waiting) jeux en attente"))
                            .font(Theme.body(11)).foregroundStyle(Theme.muted)
                    }
                }
                .padding(14)
                .frame(maxWidth: .infinity, alignment: .leading)
                .cardSurface()
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("build-shader-prep")
            .sheet(isPresented: $open) { ShaderPrepNowSheet() }
        }
    }
}
