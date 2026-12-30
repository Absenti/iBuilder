import SwiftUI
import UniformTypeIdentifiers

/// Réglages › Avancé › Lecteurs de formats (docs/OTA-READERS.md): signed packs (`.ibreaders`) of small programs that find a game's shaders in a container this app does not know,
/// without a new IPA.  Interpreted by the core, never native code; the app's own readers always go first.
///
/// The trust model is the engine's: a pack carries its publisher's key, an unknown publisher gets the question first (`TrustPublisherSheet`), the list is `TrustedPublishers`.
/// Nothing is downloaded unless the player turns « Chercher en ligne » on (off by default) and taps the button.
struct FormatReadersCard: View {
    @EnvironmentObject private var chain: ChainRunner
    @AppStorage(FormatReaders.onlineKey) private var online = false
    @State private var state = FormatReadersLogic.State()
    @State private var picking = false
    @State private var working = false
    @State private var note = ""
    @State private var noteIsError = false
    @State private var asking: FormatReadersLogic.Pack?
    /// The picked pack while the question is on screen (a copy in the temporary folder, removed on every way out).
    @State private var parked: URL?
    @State private var removing: FormatReadersLogic.Pack?

    private var busy: Bool { chain.running || working }

    var body: some View {
        Theme.card(
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 6) {
                    SectionHeader(title: "Lecteurs de formats", caption: "hors ligne · signés")
                    InfoHintButton(
                        title: "Lecteurs de formats",
                        message: "Un lecteur apprend à l'app à trouver les shaders dans les fichiers d'un nouveau jeu, sans nouvelle IPA. Il ne sert qu'aux fichiers que l'app ne connaît pas. Les jeux déjà faits ne changent pas."
                    )
                }
                if state.packs.isEmpty {
                    Text("Aucun lecteur installé.").font(.hyper(11)).foregroundStyle(Theme.dim)
                }
                ForEach(state.packs) { row($0) }
                ForEach(state.refused) { r in
                    let what = "\(r.file) (\(FormatReadersLogic.refusal(kind: r.kind, why: r.why)))"
                    Text("Fichier ignoré : \(what)").font(.hyper(10)).foregroundStyle(Theme.warn).fixedSize(horizontal: false, vertical: true)
                }
                HStack(spacing: 8) {
                    Button { picking = true } label: { pill("Importer un pack…") }
                        .accessibilityIdentifier("readers-import")
                    if online {
                        Button { search() } label: { pill("Chercher maintenant") }
                            .accessibilityIdentifier("readers-search")
                    }
                    if working { ProgressView().controlSize(.small) }
                }
                .buttonStyle(.plain)
                .disabled(busy)
                .opacity(busy ? 0.45 : 1)
                Toggle(isOn: $online) {
                    Text("Chercher en ligne").font(.hyper(12)).foregroundStyle(Theme.text)
                }
                .toggleStyle(SwitchToggleStyle(tint: Theme.tint))
                .accessibilityIdentifier("readers-online")
                if chain.running {
                    Text("Un build ou un jeu tourne : réessaie quand il sera fini.").font(.hyper(10)).foregroundStyle(Theme.warn)
                }
                if !note.isEmpty {
                    Text(note).font(.hyper(11)).foregroundStyle(noteIsError ? Theme.error : Theme.ok)
                        .fixedSize(horizontal: false, vertical: true)
                        .accessibilityIdentifier("readers-note")
                }
            })
        .onAppear { state = FormatReaders.state() }
        .onReceive(NotificationCenter.default.publisher(for: TrustedPublishers.changed)) { _ in state = FormatReaders.state() }
        .safeFileImporter(isPresented: $picking, allowedContentTypes: [UTType(filenameExtension: "ibreaders") ?? .data, .data], allowsMultipleSelection: false) { result in
            if case .success(let urls) = result, let url = urls.first { open(url) }
        }
        .sheet(item: $asking, onDismiss: abandon) { pack in
            TrustPublisherSheet(assessment: pack, onTrust: { trust(pack, name: $0) }, onCancel: { asking = nil })
        }
        .confirmationDialog(
            removing.map { String(localized: "Supprimer « \($0.title) » ?") } ?? "",
            isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } }),
            titleVisibility: .visible
        ) {
            Button("Supprimer", role: .destructive) { if let p = removing { change(p, previous: false) } }
            Button("Annuler", role: .cancel) { removing = nil }
        } message: {
            Text("Les jeux déjà faits gardent leurs shaders. Un nouveau build ne lira plus ces formats.")
        }
    }

    private func row(_ p: FormatReadersLogic.Pack) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                Text(p.title).font(.hyper(12, .semibold)).foregroundStyle(Theme.text).lineLimit(1)
                Text("version \(p.version)").font(.hyper(10)).foregroundStyle(Theme.dim)
                Spacer(minLength: 6)
                Text(verbatim: p.created).font(.hyper(10)).foregroundStyle(Theme.dim)
            }
            Text(p.trusted ? "éditeur : \(p.trustedName) · \(p.publisherShort)" : "éditeur non approuvé : \(p.publisherShort)")
                .font(.system(size: 10, design: .monospaced)).foregroundStyle(p.trusted ? Theme.dim : Theme.warn)
            DisclosureGroup {
                VStack(alignment: .leading, spacing: 3) {
                    ForEach(p.readers) { r in
                        Text(verbatim: "\(r.title) · \(r.name) r\(r.revision)").font(.hyper(10)).foregroundStyle(Theme.dim)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading).padding(.top, 2)
            } label: {
                Text(verbatim: p.readers.count == 1 ? String(localized: "1 lecteur") : String(localized: "\(p.readers.count) lecteurs"))
                    .font(.hyper(11, .medium)).foregroundStyle(Theme.muted)
            }
            HStack(spacing: 8) {
                if let before = p.previous {
                    Button { change(p, previous: true) } label: { pill("Revenir à la version \(before)") }
                }
                Button { removing = p } label: { pill("Supprimer", tint: Theme.error) }
                    .accessibilityIdentifier("readers-remove")
            }
            .buttonStyle(.plain)
            .disabled(busy)
        }
        .padding(10).frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 12).fill(Color.white.opacity(0.04)))
    }

    private func pill(_ text: LocalizedStringKey, tint: Color = Theme.text) -> some View {
        Text(text).font(.hyper(11, .semibold))
            .padding(.horizontal, 10).padding(.vertical, 7)
            .background(Capsule().fill(Theme.panel))
            .overlay(Capsule().strokeBorder(Color.white.opacity(0.09)))
            .foregroundStyle(tint)
    }

    // MARK: - Work

    private func say(_ text: String, error: Bool) {
        note = text
        noteIsError = error
        state = FormatReaders.state()
    }

    private func open(_ url: URL) {
        guard !busy else { return }
        run { await FormatReaders.copy(url) }
    }

    private func search() {
        guard !busy else { return }
        run { await FormatReaders.download() }
    }

    /// The pack is read, nothing written: installed at once when its publisher is trusted, else the question first.
    private func run(_ bring: @escaping () async -> FormatReaders.Brought) {
        working = true
        note = ""
        Task {
            let brought = await bring()
            guard let tmp = brought.file else {
                working = false
                return say(brought.why, error: true)
            }
            let (pack, why) = await FormatReaders.assess(tmp)
            guard let pack else {
                working = false
                try? FileManager.default.removeItem(at: tmp)
                return say(why, error: true)
            }
            if pack.trusted { return install(tmp, pack) }
            working = false
            parked = tmp
            asking = pack
        }
    }

    private func install(_ tmp: URL, _ pack: FormatReadersLogic.Pack) {
        working = true
        Task {
            let why = await FormatReaders.install(tmp)
            try? FileManager.default.removeItem(at: tmp)
            working = false
            if let why { return say(why, error: true) }
            RunJournal.app("lecteurs de formats : « \(pack.title) » version \(pack.version) installé (\(pack.readers.count))")
            say(pack.replaces == pack.version ? String(localized: "Cette version est déjà installée.") : String(localized: "Lecteurs installés. Le prochain build d'un jeu qui en a besoin les utilise."), error: false)
        }
    }

    private func trust(_ pack: FormatReadersLogic.Pack, name: String) -> String? {
        guard let tmp = parked else { return String(localized: "Le fichier n'a pas pu être lu.") }
        let added = TrustedPublishers.add(name: name, keyOrFingerprint: pack.publisherKey)
        guard added.ok else { return added.message }
        parked = nil
        asking = nil
        install(tmp, pack)
        return nil
    }

    /// Every way out of the question that is not « oui »
    private func abandon() {
        guard let tmp = parked else { return }
        parked = nil
        try? FileManager.default.removeItem(at: tmp)
        say(String(localized: "Installation annulée : l'éditeur n'a pas été approuvé, rien n'a été écrit."), error: false)
    }

    private func change(_ p: FormatReadersLogic.Pack, previous: Bool) {
        removing = nil
        guard !busy else { return }
        if let why = FormatReaders.remove(p.publisher, previous: previous) { return say(why, error: true) }
        RunJournal.app("lecteurs de formats : « \(p.title) » version \(p.version) \(previous ? "remplacé par la version d'avant" : "supprimé")")
        say(previous ? String(localized: "Version d'avant remise.") : String(localized: "Lecteurs supprimés."), error: false)
    }
}

extension FormatReadersLogic.Pack: PublisherQuestion {}

/// The core's side of the card, and the build's row
enum FormatReaders {
    /// Off until the player turns it on, like « Profils en ligne ».
    static let onlineKey = "formatReadersOnline"
    /// The same file for everybody: neither a title ID nor a name leaves the device.
    static let onlineURL = "https://raw.githubusercontent.com/Absenti/iBuilder/main/readers.ibreaders"
    /// `hc_ota::readers::MAX_BYTES`
    static let maxBytes: Int64 = 8 << 20

    struct Brought { var file: URL?; var why = "" }

    static func state() -> FormatReadersLogic.State {
        let r = Engine.documents.path.withCString { d in (TrustedPublishers.rawJSON ?? "").withCString { t in CoreTextLogic.read { ibuilder_readers_installed(d, t, $0, $1) } } }
        return (r.rc < 0 ? nil : FormatReadersLogic.decode(FormatReadersLogic.State.self, r.text)) ?? FormatReadersLogic.State()
    }

    /// The row of `gameapp.config`, nil without a pack to use.  The folder is looked at first: a build without readers does not even read the Keychain for them.
    static func configLine() -> String? {
        guard FileManager.default.fileExists(atPath: Engine.documents.appendingPathComponent("format-readers").path) else { return nil }
        return FormatReadersLogic.configLine(state().packs)
    }

    private static func temporary() -> URL {
        FileManager.default.temporaryDirectory.appendingPathComponent("readers-\(UUID().uuidString).ibreaders")
    }

    /// A copy of the picked file, out of the picker's scope
    static func copy(_ url: URL) async -> Brought {
        await Task.detached { () -> Brought in
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            var out = Brought(why: String(localized: "Le fichier n'a pas pu être lu."))
            var err: NSError?
            NSFileCoordinator().coordinate(readingItemAt: url, options: [], error: &err) { u in
                if let size = try? u.resourceValues(forKeys: [.fileSizeKey]).fileSize, Int64(size) > maxBytes {
                    out.why = String(localized: "Ce fichier est trop gros pour un pack de lecteurs.")
                    return
                }
                let tmp = temporary()
                if (try? FileManager.default.copyItem(at: u, to: tmp)) != nil { out = Brought(file: tmp) }
            }
            return out
        }.value
    }

    /// The published pack, asked for by a tap only (« Chercher en ligne » on)
    static func download() async -> Brought {
        await Task.detached { () -> Brought in
            guard UserDefaults.standard.bool(forKey: onlineKey), let url = URL(string: onlineURL) else { return Brought(why: "") }
            let tmp = temporary()
            var message = ""
            let cache = UpstreamETagCache(directory: FileManager.default.temporaryDirectory.appendingPathComponent("readers-etags", isDirectory: true))
            let status = UpstreamConditionalGet(session: UpstreamProfiles.session, cache: cache)
                .get(url: url, urlString: onlineURL, accept: "application/octet-stream", maxBytes: maxBytes, outPath: tmp.path, allowConditional: false, message: &message)
            if status == 200 { return Brought(file: tmp) }
            try? FileManager.default.removeItem(at: tmp)
            if status == 404 { return Brought(why: String(localized: "Aucun pack de lecteurs n'est publié pour l'instant.")) }
            let reason = status < 0 ? message : "HTTP \(status)"
            return Brought(why: String(localized: "Recherche impossible : \(reason)"))
        }.value
    }

    /// What the pack is, nothing written; else why it is refused.
    static func assess(_ file: URL) async -> (FormatReadersLogic.Pack?, String) {
        let r = await run(file) { d, t, p in CoreTextLogic.read { ibuilder_readers_assess(d, t, p, $0, $1) } }
        guard r.rc >= 0 else { return (nil, FormatReadersLogic.refusal(r.text)) }
        return (FormatReadersLogic.decode(FormatReadersLogic.Pack.self, r.text), String(localized: "Réponse illisible du noyau."))
    }

    /// nil when installed, else why not (nothing was written)
    static func install(_ file: URL) async -> String? {
        let r = await run(file) { d, t, p in CoreTextLogic.read(again: false) { ibuilder_readers_install(d, t, p, $0, $1) } }
        return r.rc < 0 ? FormatReadersLogic.refusal(r.text) : nil
    }

    private static func run(_ file: URL, _ f: @escaping @Sendable (UnsafePointer<CChar>, UnsafePointer<CChar>, UnsafePointer<CChar>) -> (rc: Int32, text: String)) async -> (rc: Int32, text: String) {
        let trusted = TrustedPublishers.rawJSON ?? ""
        let docs = Engine.documents.path
        return await Task.detached {
            docs.withCString { d in trusted.withCString { t in file.path.withCString { p in f(d, t, p) } } }
        }.value
    }

    static func remove(_ publisher: String, previous: Bool) -> String? {
        let r = Engine.documents.path.withCString { d in publisher.withCString { p in CoreTextLogic.read(again: false) { ibuilder_readers_remove(d, p, previous ? 1 : 0, $0, $1) } } }
        return r.rc < 0 ? FormatReadersLogic.refusal(r.text) : nil
    }
}
