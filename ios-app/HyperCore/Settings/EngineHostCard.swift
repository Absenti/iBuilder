import SwiftUI

/// Réglages › Avancé › Moteur: the engine host's over-the-air update (docs/HOST-OTA.md).
///
/// The host is embedded in the app and only loaded when a build or a game starts.  A `.ibhost` pack from Files replaces it WITHOUT a new IPA, to
/// one condition: the shader chain, the ABI and the symbols the app needs are the ones this app already has (the core checks the pack's signature
/// and compatibility; this card says so when it refuses).  Nothing is downloaded: the file comes from Files.
///
/// Who may provide an engine is the user's choice (trust on first use, like SSH): a pack carries its publisher's key; an unknown publisher gets the
/// question « Faire confiance à cet éditeur ? » with its fingerprint before anything is written, a known one installs without it.  The trusted
/// publishers are listed here (Keychain, `TrustedPublishers`) with « Retirer » and « Ajouter une clé… ».
///
/// Every installed version is kept (3 by default, the bundled host never counted and never removed); one tap goes back to an older one, a version
/// can be pinned, and an automatic rollback after two abnormal ends in a row is shown here with its reason.  Nothing changes while a build or a game runs.
struct EngineHostCard: View {
    @EnvironmentObject private var chain: ChainRunner
    @EnvironmentObject private var library: LibraryStore
    /// App-wide: the batch goes on (and reports) when this card or the Settings sheet goes away.
    @ObservedObject private var batch = BatchReassembleRunner.shared
    @State private var state: HostStore.State?
    @State private var note = ""
    /// the built games whose shaders are of another version of the app: re-assembled, they would not start any more
    @State private var otherChain: Set<String> = []
    @State private var noteIsError = false
    @State private var importing = false
    @State private var working = false
    @State private var showRemotePacks = false
    @State private var remotePacks: [RemoteSourceFile] = []
    /// The sources the last listing could not read (`"<source> : <reason>"`), shown above the list.
    @State private var remotePackListErrors: [String] = []
    @State private var loadingRemotePacks = false
    @State private var downloadingRemotePack = false
    /// The pack being fetched (its row shows the progress), its progress, its cancel flag, and the error of the last try (shown in the list).
    @State private var downloadingPackID: String?
    @State private var packProgress: Double = 0
    @State private var packCancel: CancelFlag?
    @State private var remotePackError: String?
    @State private var remoteListTask: Task<Void, Never>?
    @State private var pendingDownloadedPack: URL?
    @State private var toDelete: HostStore.Entry?
    @State private var showEvents = false
    @State private var publishers: [TrustedPublishers.Publisher] = []
    @State private var pendingTrust: PendingTrust?
    /// The pack waiting for the answer of the trust question (a copy in the temporary folder, removed on every way out).
    @State private var parkedPack: URL?
    @State private var addingKey = false
    @State private var toRemove: TrustedPublishers.Publisher?

    struct PendingTrust: Identifiable {
        let id = UUID()
        let assessment: HostStore.Assessment
    }

    private var busy: Bool { chain.running }

    var body: some View {
        Theme.card(
            VStack(alignment: .leading, spacing: 10) {
                SectionHeader(title: "Moteur", caption: "mise à jour sans IPA")
                if let state {
                    summary(state)
                    if let rb = state.lastRollback { rollbackBanner(rb) }
                    if busy {
                        Text("Un build ou une partie tourne : le moteur ne peut pas être changé avant sa fin.")
                            .font(.hyper(11)).foregroundStyle(Theme.warn)
                    }
                    ForEach(ordered(state)) { entry in
                        entryBlock(entry, state: state)
                    }
                    actions(state)
                        .task(id: library.games.map { "\($0.id)|\($0.built)|\($0.flags)" }) { await readOtherChain() }
                    publishersSection(state)
                    keptControl(state)
                    history(state)
                } else {
                    Text("L'état du moteur est illisible.").font(.hyper(12)).foregroundStyle(Theme.error)
                }
                if !note.isEmpty {
                    Text(note).font(.hyper(11)).foregroundStyle(noteIsError ? Theme.error : Theme.ok)
                        .fixedSize(horizontal: false, vertical: true)
                }
                Text("Un moteur est du code natif qui s'exécute dans l'app : il n'est installé que si son éditeur est de confiance (ta décision, à la première rencontre, comme SSH). Un moteur installé est signé par ton certificat puis mis à l'essai : une partie qui se termine normalement le confirme ; deux fins anormales d'affilée le retirent et reviennent au dernier moteur confirmé (ou à l'intégré). Les jeux déjà construits avec un autre moteur sont à reconstruire (assemblage et signature, pas les shaders). Un moteur qui change la chaîne de shaders demande une mise à jour de l'app : il est refusé.")
                    .font(.hyper(10)).foregroundStyle(Theme.dim)
                    .fixedSize(horizontal: false, vertical: true)
            })
            .onAppear { refresh() }
            .onReceive(NotificationCenter.default.publisher(for: TrustedPublishers.changed)) { _ in refresh() }
            .sheet(item: $pendingTrust, onDismiss: abandonParkedPack) { pending in
                TrustPublisherSheet(assessment: pending.assessment,
                                    onTrust: { name in trustAndInstall(name: name) },
                                    onCancel: { pendingTrust = nil })
            }
            .sheet(isPresented: $addingKey, onDismiss: { refresh() }) { AddPublisherSheet() }
            .sheet(isPresented: $showRemotePacks, onDismiss: {
                remoteListTask?.cancel()
                remoteListTask = nil
                if let url = pendingDownloadedPack {
                    pendingDownloadedPack = nil
                    install(url, deleteSource: true)
                }
            }) {
                RemoteHostPacksSheet(
                    packs: remotePacks,
                    loading: loadingRemotePacks,
                    downloadingID: downloadingPackID,
                    progress: packProgress,
                    error: remotePackError,
                    listErrors: remotePackListErrors,
                    blocked: busy || batch.running,
                    onSelect: { pack in downloadAndInstall(pack) },
                    onCancelDownload: { packCancel?.set() },
                    onClose: { showRemotePacks = false }
                )
            }
            .safeFileImporter(isPresented: $importing, allowedContentTypes: [.data], allowsMultipleSelection: false) { result in
                if case .success(let urls) = result, let url = urls.first { install(url) }
            }
            .confirmationDialog(
                toDelete.map { String(localized: "Supprimer le moteur \($0.short) ?") } ?? "",
                isPresented: Binding(get: { toDelete != nil }, set: { if !$0 { toDelete = nil } }),
                titleVisibility: .visible
            ) {
                Button("Supprimer", role: .destructive) { if let e = toDelete { delete(e) } }
                Button("Annuler", role: .cancel) { toDelete = nil }
            } message: {
                if let e = toDelete {
                    Text("\(byteText(e.size)) seront libérés. Cette version ne pourra être réinstallée qu'avec son fichier .ibhost. Irréversible.")
                }
            }
    }

    // MARK: - Pieces

    private func summary(_ s: HostStore.State) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            let active = s.entries.first { $0.id == s.active }
            let bundledText = String(localized: "intégré à l'app")
            InfoRow(label: "Actif",
                    value: active.map { $0.bundled ? bundledText : "\($0.label.isEmpty ? $0.title : $0.label) · \($0.short)" } ?? bundledText,
                    mono: true, tint: Theme.ok)
            InfoRow(label: "Chaîne de shaders de l'app", value: s.appChain.isEmpty ? "—" : s.appChain, mono: true, tint: Theme.dim)
            InfoRow(label: "Espace des moteurs gardés", value: byteText(s.diskBytes), mono: true, tint: Theme.dim)
        }
    }

    private func rollbackBanner(_ rb: HostStore.Rollback) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(rb.kind == "crash" ? "Retour arrière automatique" : rb.kind == "incompatible" ? "Moteur abandonné : plus compatible avec l'app"
                 : rb.kind == "untrusted" ? "Moteur abandonné : son éditeur n'est plus de confiance" : "Moteur abandonné : fichier altéré")
                .font(.hyper(12, .semibold)).foregroundStyle(Theme.warn)
            Text(verbatim: rollbackLine(rb))
                .font(.system(size: 10, design: .monospaced)).foregroundStyle(Theme.dim)
            Text(rb.reason).font(.hyper(11)).foregroundStyle(Theme.muted)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 12).fill(Theme.warn.opacity(0.10)))
        .accessibilityIdentifier("engine-rollback-banner")
    }

    private func rollbackLine(_ rb: HostStore.Rollback) -> String {
        let to = rb.to == "bundled" ? String(localized: "moteur intégré") : String(rb.to.prefix(8))
        return "\(dateText(rb.at)) · \(rb.from.prefix(8)) → \(to)"
    }

    /// Active first, then the kept versions newest first, the bundled host last (as the core lists them).
    private func ordered(_ s: HostStore.State) -> [HostStore.Entry] {
        let active = s.entries.filter { $0.id == s.active }
        let rest = s.entries.filter { $0.id != s.active }
        return active + rest
    }

    private func badge(_ e: HostStore.Entry) -> (String, Color) {
        switch e.status {
        case "active": (String(localized: "actif"), Theme.ok)
        case "confirmed": (String(localized: "confirmé"), Theme.dim)
        case "pending": (String(localized: "à l'essai"), Theme.warn)
        default: (String(localized: "écarté"), Theme.error)
        }
    }

    private func entryBlock(_ e: HostStore.Entry, state: HostStore.State) -> some View {
        let (word, color) = badge(e)
        return VStack(alignment: .leading, spacing: 5) {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                (e.bundled ? Text("Moteur intégré") : Text(verbatim: e.label.isEmpty ? e.title : e.label))
                    .font(.hyper(13, .semibold)).foregroundStyle(Theme.text)
                Text(verbatim: word).font(.hyper(9, .semibold))
                    .padding(.horizontal, 6).padding(.vertical, 2)
                    .background(Capsule().fill(color.opacity(0.18))).foregroundStyle(color)
                if e.pinned {
                    Image(systemName: "pin.fill").font(.system(size: 10)).foregroundStyle(Theme.tint)
                }
                Spacer()
            }
            if e.bundled {
                Text("celui de l'app · chaîne \(e.chain) · jamais supprimé : c'est le repli permanent")
                    .font(.system(size: 10, design: .monospaced)).foregroundStyle(Theme.dim)
            } else {
                Text("\(e.short) · installé le \(dateText(e.installedAt)) · chaîne \(e.chain) · \(byteText(e.size))")
                    .font(.system(size: 10, design: .monospaced)).foregroundStyle(Theme.dim)
                if !e.engineBase.isEmpty {
                    Text("base : \(e.engineSeries.isEmpty ? e.engineBase : "\(e.engineBase) · \(e.engineSeries)")")
                        .font(.hyper(10)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
                }
            }
            if !e.bundled, !e.publisher.isEmpty {
                Text(e.publisherTrusted ? "éditeur : \(e.publisherName) · \(e.publisherShort)" : "éditeur non approuvé : \(e.publisherShort)")
                    .font(.system(size: 10, design: .monospaced)).foregroundStyle(e.publisherTrusted ? Theme.dim : Theme.warn)
            }
            if !e.bundled, !e.publisherTrusted, e.id == state.active {
                Text("Son éditeur n'est plus de confiance : ce moteur sera abandonné au prochain build ou lancement (retour au dernier moteur confirmé d'un éditeur de confiance, sinon à l'intégré).")
                    .font(.hyper(10)).foregroundStyle(Theme.warn).fixedSize(horizontal: false, vertical: true)
            }
            if e.status == "rolled_back", !e.statusReason.isEmpty {
                Text("écarté : \(e.statusReason)").font(.hyper(10)).foregroundStyle(Theme.error)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if e.abnormal > 0, e.status != "rolled_back" {
                Text(verbatim: e.abnormal == 1 ? String(localized: "1 fin anormale d'affilée") : String(localized: "\(e.abnormal) fins anormales d'affilée")).font(.hyper(10)).foregroundStyle(Theme.warn)
            }
            if let why = e.disabledReason, e.id != state.active {
                Text("Indisponible : \(why)").font(.hyper(10)).foregroundStyle(Theme.warn)
                    .fixedSize(horizontal: false, vertical: true)
            }
            HStack(spacing: 8) {
                if e.id != state.active {
                    Button { activate(e) } label: { pill("Utiliser cette version", tint: e.usable && !busy ? Theme.text : Theme.dim) }
                        .disabled(!e.usable || busy || working)
                        .accessibilityIdentifier("engine-use-\(e.short)")
                }
                if !e.bundled {
                    Button { togglePin(e) } label: { pill(e.pinned ? "Désépingler" : "Épingler") }
                        .accessibilityIdentifier("engine-pin-\(e.short)")
                    if e.deletable && e.id != state.active {
                        Button { toDelete = e } label: { pill("Supprimer", tint: busy ? Theme.dim : Theme.error) }
                            .disabled(busy || working)
                            .accessibilityIdentifier("engine-delete-\(e.short)")
                    }
                }
            }
            .buttonStyle(.plain)
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 12).fill(Color.white.opacity(e.id == state.active ? 0.07 : 0.03)))
    }

    private func actions(_ s: HostStore.State) -> some View {
        let builtTargets = BatchReassemblePlanner.plan(games: library.games.map {
            BatchReassembleTarget(id: $0.id, name: $0.name, built: $0.built && !otherChain.contains($0.id.uppercased()))
        })
        let left = library.games.filter { $0.built && otherChain.contains($0.id.uppercased()) }.count
        return VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 8) {
                Button { importing = true } label: { pill("Installer un moteur…", tint: !busy ? Theme.text : Theme.dim) }
                    .disabled(busy || working || batch.running || downloadingRemotePack)
                    .accessibilityIdentifier("engine-install")
                if !UploadStore.shared.targets.isEmpty {
                    Button { openRemotePacks() } label: { pill("Depuis la NAS…", tint: !busy ? Theme.text : Theme.dim) }
                        .disabled(busy || working || batch.running || downloadingRemotePack)
                        .accessibilityIdentifier("engine-install-nas")
                }
                if s.active != "bundled" {
                    Button { useBundled() } label: { pill("Revenir au moteur intégré", tint: busy ? Theme.dim : Theme.text) }
                        .disabled(busy || working || batch.running || downloadingRemotePack)
                        .accessibilityIdentifier("engine-use-bundled")
                }
                if working || downloadingRemotePack { ProgressView().controlSize(.small) }
            }
            .buttonStyle(.plain)
            if !builtTargets.isEmpty {
                HStack(spacing: 8) {
                    if batch.running, let st = batch.state {
                        VStack(alignment: .leading, spacing: 4) {
                            HStack(spacing: 8) {
                                if !st.cancelled, let cur = st.current {
                                    Text("Réassemblage : \(cur.name) (\(st.index + 1)/\(st.targets.count))")
                                        .font(.hyper(11, .medium)).foregroundStyle(Theme.text).lineLimit(1)
                                } else {
                                    Text("Annulation du réassemblage…")
                                        .font(.hyper(11, .medium)).foregroundStyle(Theme.warn).lineLimit(1)
                                }
                                Spacer()
                                if !st.cancelled {
                                    Button("Annuler") { batch.cancel() }
                                        .font(.hyper(11, .semibold)).foregroundStyle(Theme.warn).buttonStyle(.plain)
                                }
                            }
                            ProgressView(value: st.fraction)
                        }
                    } else {
                        Button {
                            // looked at again: a game may have been built or changed since the card was read
                            Task {
                                await readOtherChain()
                                batch.start(targets: builtTargets.filter { !otherChain.contains($0.id.uppercased()) }, chain: chain)
                            }
                        } label: {
                            pill("Réassembler tous les jeux (\(builtTargets.count))", tint: (busy || working || downloadingRemotePack) ? Theme.dim : Theme.accent)
                        }
                        .disabled(busy || working || downloadingRemotePack || chain.running)
                        .buttonStyle(.plain)
                        .accessibilityIdentifier("engine-reassemble-all")
                    }
                }
            }
            if left > 0 {
                Text(left == 1 ? String(localized: "1 jeu laissé de côté : ses shaders viennent d'une ancienne version. Il se lance avec son propre moteur ; pour le moteur actuel, il faut le reconstruire.")
                               : String(localized: "\(left) jeux laissés de côté : leurs shaders viennent d'une ancienne version. Ils se lancent avec leur propre moteur ; pour le moteur actuel, il faut les reconstruire."))
                    .font(.hyper(11)).foregroundStyle(Theme.muted)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("engine-reassemble-left")
            }
            if let summary = batch.summary, !batch.running {
                Text(summary).font(.hyper(11)).foregroundStyle(batch.lastHadFailures ? Theme.warn : Theme.ok)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if s.trustedCount == 0 {
                Text("Aucun éditeur de confiance pour l'instant : à l'installation d'un moteur, son éditeur te sera présenté (empreinte) et tu décideras de lui faire confiance ou non.")
                    .font(.hyper(10)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    /// Reads which built games keep shaders of another version (off the main thread: one folder listing a game).
    private func readOtherChain() async {
        let games = library.games.filter(\.built).map { ($0.id, $0.flags) }
        let chain = FrameworkCheck.appShaderChain
        otherChain = await Task.detached(priority: .userInitiated) {
            Set(games.filter { FrameworkCheck.libraryOfAnotherChain(titleID: $0.0, flags: $0.1, chain: chain) }.map { $0.0.uppercased() })
        }.value
    }

    // MARK: - Trusted publishers

    private func hostCount(_ p: TrustedPublishers.Publisher, _ s: HostStore.State) -> Int {
        s.entries.filter { !$0.bundled && $0.publisher == p.fingerprint }.count
    }

    private func publishersSection(_ s: HostStore.State) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Éditeurs de confiance").font(.hyper(12, .medium)).foregroundStyle(Theme.muted)
            if publishers.isEmpty {
                Text("Personne. Un moteur ne s'installe que si son éditeur est dans cette liste (la question est posée à l'installation) ; le moteur intégré, lui, n'en dépend pas.")
                    .font(.hyper(10)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
            }
            ForEach(publishers) { p in
                let n = hostCount(p, s)
                HStack(alignment: .top, spacing: 8) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(p.name).font(.hyper(13, .semibold)).foregroundStyle(Theme.text)
                        Text(p.short).font(.system(size: 10, design: .monospaced)).foregroundStyle(Theme.dim).textSelection(.enabled)
                        Text(verbatim: String(localized: "ajouté le \(dateText(p.added)) · \(n == 0 ? String(localized: "aucun moteur installé") : n == 1 ? String(localized: "1 moteur installé") : String(localized: "\(n) moteurs installés"))"))
                            .font(.hyper(10)).foregroundStyle(Theme.dim)
                    }
                    Spacer()
                    Button { toRemove = p } label: { pill("Retirer", tint: Theme.error) }
                        .buttonStyle(.plain)
                        .accessibilityIdentifier("engine-publisher-remove-\(p.fingerprint.dropFirst(8).prefix(8))")
                }
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(RoundedRectangle(cornerRadius: 12).fill(Color.white.opacity(0.03)))
            }
            Button { addingKey = true } label: { pill("Ajouter une clé…") }
                .buttonStyle(.plain)
                .accessibilityIdentifier("engine-publisher-add")
            if !TrustedPublishers.persisted {
                Text("Le Trousseau refuse d'enregistrer la liste dans ce build (simulateur) : elle n'est gardée que jusqu'à la fermeture de l'app.")
                    .font(.hyper(10)).foregroundStyle(Theme.warn).fixedSize(horizontal: false, vertical: true)
            }
        }
        .confirmationDialog(
            toRemove.map { String(localized: "Retirer l'éditeur « \($0.name) » ?") } ?? "",
            isPresented: Binding(get: { toRemove != nil }, set: { if !$0 { toRemove = nil } }),
            titleVisibility: .visible
        ) {
            Button("Retirer", role: .destructive) { if let p = toRemove { removePublisher(p, s) } }
            Button("Annuler", role: .cancel) { toRemove = nil }
        } message: {
            if let p = toRemove {
                let n = hostCount(p, s)
                Text(verbatim: (n == 0 ? String(localized: "Aucun moteur installé ne vient de lui.")
                                : n == 1 ? String(localized: "Le moteur installé de cet éditeur reste listé mais ne pourra plus être activé tant que tu ne lui refais pas confiance ; s'il est actif, l'app revient au dernier moteur confirmé d'un éditeur de confiance, sinon à l'intégré, au prochain build ou lancement.")
                                : String(localized: "Les \(n) moteurs installés de cet éditeur restent listés mais ne pourront plus être activés tant que tu ne lui refais pas confiance ; si l'un est actif, l'app revient au dernier moteur confirmé d'un éditeur de confiance, sinon à l'intégré, au prochain build ou lancement."))
                         + " " + String(localized: "Le moteur intégré n'est pas concerné.")
                         + (FormatReaders.state().packs.contains { $0.publisher == p.fingerprint } ? " " + String(localized: "Ses lecteurs de formats ne serviront plus non plus.") : ""))
            }
        }
    }

    private func keptControl(_ s: HostStore.State) -> some View {
        Stepper(value: Binding(get: { s.maxKept }, set: { HostStore.setMaxKept($0); refresh() }), in: 1...10) {
            VStack(alignment: .leading, spacing: 1) {
                Text("Versions gardées : \(s.maxKept)").font(.hyper(12, .medium)).foregroundStyle(Theme.text)
                Text("Hors moteur intégré. La plus ancienne part après la confirmation d'une nouvelle ; une version épinglée ne part jamais seule.")
                    .font(.hyper(10)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
            }
        }
        .disabled(busy)
    }

    @ViewBuilder
    private func history(_ s: HostStore.State) -> some View {
        if !s.events.isEmpty {
            DisclosureGroup(isExpanded: $showEvents) {
                VStack(alignment: .leading, spacing: 4) {
                    ForEach(s.events) { ev in
                        Text(verbatim: "\(dateText(ev.at)) · \(ev.text)").font(.hyper(10)).foregroundStyle(Theme.dim)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                .padding(.top, 4)
            } label: {
                Text("Log du moteur").font(.hyper(12, .medium)).foregroundStyle(Theme.muted)
            }
        }
    }

    // MARK: - Actions

    private func refresh() {
        state = HostStore.state()
        publishers = TrustedPublishers.list()
    }

    private func say(_ text: String, error: Bool) {
        note = text
        noteIsError = error
        refresh()
        NotificationCenter.default.post(name: Storage.exportsChanged, object: nil)   // the exported apps are judged against the active engine
    }

    private func install(_ url: URL, deleteSource: Bool = false) {
        // re-checked here: a build or a batch may have started while a picker or the NAS list was open (`HostStore.install` does not check)
        guard !busy, !batch.running else {
            if deleteSource { try? FileManager.default.removeItem(at: url) }
            say(String(localized: "Un build ou un réassemblage est en cours : réessaie quand il sera fini."), error: true)
            return
        }
        // a copy outside the picker's scope: the core reads the file by path, and a signature can take a moment.  Off the main thread, through a
        // file coordinator (as ProfilePacksCard does): a pack of a few hundred MB, or an iCloud one not on the device yet, does not freeze the page.
        let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("engine-\(UUID().uuidString).ibhost")
        working = true
        Task.detached(priority: .userInitiated) {
            let scoped = url.startAccessingSecurityScopedResource()
            defer {
                if scoped { url.stopAccessingSecurityScopedResource() }
                if deleteSource { try? FileManager.default.removeItem(at: url) }
            }
            var err: NSError?
            var copied = false
            var copyError: Error?
            NSFileCoordinator().coordinate(readingItemAt: url, options: [], error: &err) { u in
                do { try FileManager.default.copyItem(at: u, to: tmp); copied = true } catch { copyError = error }
            }
            guard copied else {
                // the real reason: the coordinator's (file not downloaded, no access) or the copy's (no space left)
                let reason = copyError?.localizedDescription ?? err?.localizedDescription
                await MainActor.run {
                    working = false
                    say(reason.map { String(localized: "Le fichier n'a pas pu être lu : \($0)") } ?? String(localized: "Le fichier n'a pas pu être lu."), error: true)
                }
                return
            }
            // 1. examine the pack, writing nothing: authentic, compatible, and whose publisher?
            let (assessment, message) = HostStore.assess(pack: tmp)
            await MainActor.run {
                guard let assessment else {
                    working = false
                    try? FileManager.default.removeItem(at: tmp)
                    say(message, error: true)
                    return
                }
                if assessment.trusted {
                    // a known publisher: no question
                    proceedInstall(tmp)
                } else {
                    // an unknown publisher: the question first; nothing is written until the answer is yes
                    working = false
                    note = ""
                    parkedPack = tmp
                    pendingTrust = PendingTrust(assessment: assessment)
                }
            }
        }
    }

    /// 2. the install itself (the core checks the publisher is trusted again, and refuses otherwise).
    private func proceedInstall(_ tmp: URL) {
        working = true
        Task.detached(priority: .userInitiated) {
            let r = HostStore.install(pack: tmp)
            try? FileManager.default.removeItem(at: tmp)
            await MainActor.run {
                working = false
                say(r.message, error: !r.ok)
            }
        }
    }

    /// The answer « oui » of the trust question: the publisher is added under the name the user gave, then the install proceeds.  Returns the reason when
    /// the publisher could not be added (the sheet shows it and stays), nil on success.
    private func trustAndInstall(name: String) -> String? {
        guard let tmp = parkedPack, let a = pendingTrust?.assessment else { return String(localized: "Le moteur à installer n'est plus là : recommence.") }
        let added = TrustedPublishers.add(name: name, keyOrFingerprint: a.publisherKey)
        guard added.ok else { return added.message }
        parkedPack = nil
        pendingTrust = nil
        refresh()
        proceedInstall(tmp)
        return nil
    }

    /// Every way out of the question that is not « oui » (« Annuler », a swipe down): the pack's copy goes, nothing was written, nobody was trusted.
    private func abandonParkedPack() {
        guard let tmp = parkedPack else { return }
        parkedPack = nil
        try? FileManager.default.removeItem(at: tmp)
        say(String(localized: "Installation annulée : l'éditeur n'a pas été approuvé, rien n'a été écrit."), error: false)
    }

    private func removePublisher(_ p: TrustedPublishers.Publisher, _ s: HostStore.State) {
        toRemove = nil
        let activeIsHis = s.entries.first { $0.id == s.active }?.publisher == p.fingerprint
        let r = TrustedPublishers.remove(fingerprint: p.fingerprint)
        // the active engine of that publisher is dropped now rather than at the next build, unless a build or a game is running (the next launch does it)
        if r.ok, activeIsHis, !busy { _ = HostStore.resolveHostPath() }
        say(r.ok ? String(localized: "Éditeur « \(p.name) » retiré. Ses moteurs restent listés mais ne peuvent plus être activés.") : r.message, error: !r.ok)
    }

    private func activate(_ e: HostStore.Entry) {
        let r = HostStore.activate(e.id)
        say(r.message, error: !r.ok)
    }

    private func useBundled() {
        let r = HostStore.activate("bundled")
        say(r.ok ? String(localized: "Moteur intégré actif. Les jeux construits avec un autre moteur sont à reconstruire.") : r.message, error: !r.ok)
    }

    private func togglePin(_ e: HostStore.Entry) {
        _ = HostStore.pin(e.id, !e.pinned)
        refresh()
    }

    private func delete(_ e: HostStore.Entry) {
        toDelete = nil
        let r = HostStore.delete(e.id)
        say(r.ok ? String(localized: "Moteur \(e.short) supprimé : \(r.message).") : r.message, error: !r.ok)
    }

    // MARK: - Text

    private func byteText(_ n: Int64) -> String { fileByteText(n) }

    private func dateText(_ epoch: UInt64) -> String {
        guard epoch > 0 else { return "—" }
        let f = DateFormatter()
        f.locale = Locale.current
        f.dateStyle = .medium
        f.timeStyle = .short
        return f.string(from: Date(timeIntervalSince1970: TimeInterval(epoch)))
    }

    private func openRemotePacks() {
        remoteListTask?.cancel()
        remotePacks = []
        remotePackListErrors = []
        remotePackError = nil
        loadingRemotePacks = true
        showRemotePacks = true
        remoteListTask = Task {
            let found = await SourceRemoteFiles.listHostPacks()
            guard !Task.isCancelled else { return }   // a newer listing (or the sheet closing) owns the state now
            remotePacks = found.files
            remotePackListErrors = found.errors
            loadingRemotePacks = false
        }
    }

    private func downloadAndInstall(_ pack: RemoteSourceFile) {
        guard !downloadingRemotePack else { return }
        // said, not swallowed (the rows are disabled too, but a build may start between a render and the tap)
        guard !busy, !batch.running else {
            remotePackError = String(localized: "Un build ou un réassemblage est en cours : réessaie quand il sera fini.")
            return
        }
        let cancel = CancelFlag()
        downloadingRemotePack = true
        downloadingPackID = pack.id
        packProgress = 0
        packCancel = cancel
        remotePackError = nil
        Task {
            let tmp = FileManager.default.temporaryDirectory
                .appendingPathComponent("nas-host-\(UUID().uuidString).ibhost")
            let dl = await SourceRemoteFiles.download(pack, to: tmp, cancel: cancel) { done, total in
                let fraction = total > 0 ? min(1, Double(done) / Double(total)) : 0
                Task { @MainActor in if downloadingPackID == pack.id { packProgress = fraction } }
            }
            downloadingRemotePack = false
            downloadingPackID = nil
            packCancel = nil
            switch dl {
            case .success(let localURL):
                pendingDownloadedPack = localURL
                showRemotePacks = false
            case .failure(let err):
                // the list stays open: another pack (or another try) is one tap away
                remotePackError = err.isCancelled ? nil : err.text
            }
        }
    }
}

/// « Réassembler tous les jeux »: one hot re-assembly after another.  It lives for the whole app (`shared`), not in the card: closing the Settings
/// sheet mid-batch must not drop the remaining games silently.
@MainActor
final class BatchReassembleRunner: ObservableObject {
    static let shared = BatchReassembleRunner()

    @Published private(set) var running = false
    @Published private(set) var state: BatchReassembleState?
    @Published private(set) var summary: String?
    @Published private(set) var lastHadFailures = false

    func start(targets: [BatchReassembleTarget], chain: ChainRunner) {
        guard !running, !targets.isEmpty, !chain.running else { return }
        running = true
        summary = nil
        lastHadFailures = false
        state = BatchReassembleState(targets: targets)
        step(chain: chain)
    }

    func cancel() {
        state?.cancel()
    }

    private func step(chain: ChainRunner) {
        guard let currentState = state else {
            running = false
            return
        }
        guard let target = currentState.next else {
            finish(currentState)
            return
        }
        chain.reassembleHost(for: target.id) { [self] rc in
            guard var latest = self.state else {
                self.running = false
                return
            }
            if rc == 0 {
                latest.recordSuccess()
            } else {
                let reason = chain.lastResult.isEmpty ? String(localized: "code \(rc)") : chain.lastResult
                latest.recordFailure(reason: reason)
            }
            self.state = latest
            if latest.isFinished {
                self.finish(latest)
            } else {
                // the next re-assembly starts in this same turn: `chain.running` never reads false between two games, so neither a queued
                // shader preparation nor a queued build slips in between (a re-assembly moves `reassembleCount`, which no build observer reads)
                self.step(chain: chain)
            }
        }
    }

    private func finish(_ final: BatchReassembleState) {
        running = false
        lastHadFailures = !final.failed.isEmpty
        if final.cancelled {
            summary = String(localized: "Réassemblage annulé. Réussis : \(final.succeeded.count), en échec : \(final.failed.count).")
        } else if final.failed.isEmpty {
            summary = final.succeeded.count == 1 ? String(localized: "1 jeu réassemblé avec succès.") : String(localized: "\(final.succeeded.count) jeux réassemblés avec succès.")
        } else {
            summary = String(localized: "Réussis : \(final.succeeded.count), en échec : \(final.failed.count).")
        }
        // one notification for the whole batch (a re-assembly is not a build: the queue posts nothing for each game)
        if UIPrefs.notifyOnBuildEnd, let summary {
            BuildQueue.post(title: String(localized: "Réassemblage terminé"), body: summary)
        }
    }
}

private struct RemoteHostPacksSheet: View {
    let packs: [RemoteSourceFile]
    let loading: Bool
    /// The pack being downloaded: only its row shows the progress, the others wait.
    let downloadingID: String?
    let progress: Double
    let error: String?
    /// The sources that could not be read: an empty list then does not mean there is no pack.
    let listErrors: [String]
    /// A build or a batch re-assembly runs: installing a host now would swap it under them (said, rows disabled).
    let blocked: Bool
    let onSelect: (RemoteSourceFile) -> Void
    let onCancelDownload: () -> Void
    let onClose: () -> Void

    private var downloading: Bool { downloadingID != nil }

    var body: some View {
        NavigationStack {
            List {
                if let error {
                    Label(error, systemImage: "exclamationmark.triangle.fill")
                        .font(Theme.body(13)).foregroundStyle(Theme.error)
                } else if blocked && !downloading {
                    Label("Un build ou un réassemblage est en cours : réessaie quand il sera fini.", systemImage: "hourglass")
                        .font(Theme.body(13)).foregroundStyle(Theme.warn)
                }
                if !loading {
                    ForEach(listErrors, id: \.self) { line in
                        Label(String(localized: "Lecture impossible : \(line)"), systemImage: "exclamationmark.triangle.fill")
                            .font(Theme.body(13)).foregroundStyle(Theme.error)
                    }
                }
                if loading {
                    HStack(spacing: 10) {
                        ProgressView()
                        Text("Recherche des packs .ibhost…").font(Theme.body(14)).foregroundStyle(Theme.muted)
                    }
                } else if packs.isEmpty && !listErrors.isEmpty {
                    Text("Aucun fichier .ibhost trouvé sur les sources lisibles.")
                        .font(Theme.body(14)).foregroundStyle(Theme.muted)
                } else if packs.isEmpty {
                    Text("Aucun fichier .ibhost trouvé sur tes sources NAS ou dossier.")
                        .font(Theme.body(14)).foregroundStyle(Theme.muted)
                } else {
                    ForEach(packs) { pack in
                        Button { onSelect(pack) } label: {
                            VStack(alignment: .leading, spacing: 6) {
                                HStack(spacing: 12) {
                                    VStack(alignment: .leading, spacing: 3) {
                                        Text(pack.name).font(Theme.body(14, .semibold)).foregroundStyle(Theme.text)
                                        Text(verbatim: "\(pack.sourceName) · \(fileByteText(pack.size))")
                                            .font(Theme.body(12)).foregroundStyle(Theme.muted)
                                    }
                                    Spacer()
                                    if downloadingID == pack.id {
                                        Text(verbatim: "\(Int((progress * 100).rounded())) %")
                                            .font(Theme.body(12, .semibold)).foregroundStyle(Theme.muted).monospacedDigit()
                                    } else {
                                        Text("Installer").font(Theme.body(13, .semibold))
                                            .foregroundStyle(downloading || blocked ? Theme.dim : Theme.accent)
                                    }
                                }
                                if downloadingID == pack.id {
                                    ProgressView(value: progress)
                                }
                            }
                        }
                        .disabled(downloading || blocked)
                    }
                }
            }
            .navigationTitle("Moteurs sur la NAS")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    if downloading {
                        Button("Annuler", role: .cancel, action: onCancelDownload)
                    } else {
                        Button("Fermer", action: onClose)
                    }
                }
            }
        }
        .interactiveDismissDisabled(downloading)
        .preferredColorScheme(.dark)
    }
}

/// The capsule label of the settings' buttons.
@MainActor func pill(_ text: LocalizedStringKey, tint: Color = Theme.text) -> some View {
    Text(text)
        .font(.hyper(11, .semibold))
        .padding(.horizontal, 10).padding(.vertical, 7)
        .background(Capsule().fill(Theme.panel))
        .overlay(Capsule().strokeBorder(Color.white.opacity(0.09)))
        .foregroundStyle(tint)
}
