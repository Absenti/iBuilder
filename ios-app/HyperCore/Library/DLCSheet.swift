import SwiftUI
import UniformTypeIdentifiers

/// DLC (add-on content) of a `.nsp` / `.xci` game, docs/DLC.md.
///
/// The player attaches containers to a game: a `.nsp` of one DLC (from Files, copied into `games/` like an update), a file already in the library, or the game's own
/// file when it is a SuperXCI that holds its DLC.  The list is `Documents/games/<id>/dlc.list` (one path per line, relative to Documents); the next build gives it to the chain as
/// `nsp_dlc=` (`ChainRunner.writeConfig`), whose stage 1 pairs each file with the game by title id, writes `games/<id>/aoc/<index>.img` and removes the images of DLC taken off.
/// A file is checked here too, before it is listed (`ibuilder_dlc_inspect`, with the keys of `Documents/prod.keys`): one for another game is refused by name.
enum DLCStore {
    /// One add-on content a file holds (a line of `ibuilder_dlc_inspect`).
    struct Found: Hashable {
        let titleId: String
        let application: String
        let version: String
        let romfs: Int64
        let status: String
        var ok: Bool { status == "ok" }
    }

    static func listURL(_ id: String) -> URL { Engine.gameDir(id).appendingPathComponent("dlc.list") }

    /// Pre-extracted DLC `<index>.img` files staged in `Documents/games/<id>/aoc/` (same layout as `--aoc-dir`).
    static func stagedImgFiles(_ id: String) -> [URL] {
        guard !id.isEmpty else { return [] }
        let aocDir = Engine.gameDir(id).appendingPathComponent("aoc")
        let items = (try? FileManager.default.contentsOfDirectory(at: aocDir, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles])) ?? []
        return items.filter { u in
            u.pathExtension.lowercased() == "img"
                && !u.deletingPathExtension().lastPathComponent.isEmpty
                && u.deletingPathExtension().lastPathComponent.allSatisfy(\.isNumber)
        }.sorted { $0.lastPathComponent.localizedStandardCompare($1.lastPathComponent) == .orderedAscending }
    }

    /// The player's own images (« Dossier DLC (.img)… »), kept apart from `aoc/`: a build prunes from `aoc/` every image that no attached container makes, then stages these
    /// again (`aoc_dir=`, `ChainRunner.writeConfig`). Hidden, so an export does not carry them twice.
    static func userImagesDir(_ id: String) -> URL { Engine.gameDir(id).appendingPathComponent(".aoc-user", isDirectory: true) }

    /// `<1..2000>.img` without leading zero, the only names stage 1 takes (`stage_aoc_dir`).
    static func isImageName(_ name: String) -> Bool {
        guard name.hasSuffix(".img") else { return false }
        let stem = name.dropLast(4)
        guard !stem.isEmpty, stem.count <= 4, !stem.hasPrefix("0"), stem.utf8.allSatisfy({ $0 >= 48 && $0 <= 57 }), let n = Int(stem) else { return false }
        return n <= 2000
    }

    static func userImages(_ id: String) -> [URL] {
        guard !id.isEmpty else { return [] }
        return ((try? FileManager.default.contentsOfDirectory(at: userImagesDir(id), includingPropertiesForKeys: nil)) ?? []).filter { isImageName($0.lastPathComponent) }
    }

    /// Takes the player's own images off the game: those of `aoc/` with the same index too (the next build makes again the ones an attached container holds).
    static func removeUserImages(_ id: String) {
        let fm = FileManager.default
        for u in userImages(id) {
            try? fm.removeItem(at: Engine.gameDir(id).appendingPathComponent("aoc").appendingPathComponent(u.lastPathComponent))
        }
        if !id.isEmpty { try? fm.removeItem(at: userImagesDir(id)) }
    }

    private enum ImageKind { case standalone, directArchive, invalid }

    private static func imageKind(_ url: URL) -> ImageKind {
        guard let h = try? FileHandle(forReadingFrom: url) else { return .invalid }
        defer { try? h.close() }
        guard let head = try? h.read(upToCount: 8) else { return .invalid }
        if head == Data("DMROMFS1".utf8) { return .standalone }
        if head == Data("DMROMFS2".utf8) { return .directArchive }
        return .invalid
    }

    /// Copies the `<index>.img` images of a user-picked folder into the player's own images and `aoc/` (equivalent to CLI `--aoc-dir`): the game takes them at
    /// once, and the next builds keep them. `DMROMFS2` images are refused (they require their source container, C2-G-2.13). `failure`: the first copy that failed, with its reason.
    nonisolated static func stageAocFolder(_ folder: URL, for id: String) -> (copied: Int, failed: Int, failure: String?) {
        let scoped = folder.startAccessingSecurityScopedResource()
        defer { if scoped { folder.stopAccessingSecurityScopedResource() } }
        let fm = FileManager.default
        let keep = userImagesDir(id), aoc = Engine.gameDir(id).appendingPathComponent("aoc", isDirectory: true)
        /// written aside then renamed; the temporary name has no `.img`, so a copy cut by a kill is never taken for an image
        func put(_ src: URL, _ dst: URL) throws {
            if src.standardizedFileURL == dst.standardizedFileURL { return }
            try fm.createDirectory(at: dst.deletingLastPathComponent(), withIntermediateDirectories: true)
            let tmp = dst.deletingLastPathComponent().appendingPathComponent(".stage-\(UUID().uuidString).tmp")
            do {
                try fm.copyItem(at: src, to: tmp)
                if fm.fileExists(atPath: dst.path) {
                    _ = try fm.replaceItemAt(dst, withItemAt: tmp)
                } else {
                    try fm.moveItem(at: tmp, to: dst)
                }
            } catch {
                try? fm.removeItem(at: tmp)
                throw error
            }
        }
        for n in (try? fm.contentsOfDirectory(atPath: keep.path)) ?? [] where n.hasPrefix(".stage-") {
            try? fm.removeItem(at: keep.appendingPathComponent(n))
        }
        let items = (try? fm.contentsOfDirectory(at: folder, includingPropertiesForKeys: [.isRegularFileKey], options: [.skipsHiddenFiles])) ?? []
        var copied = 0, failed = 0
        var failure: String?
        for src in items where isImageName(src.lastPathComponent) {
            let name = src.lastPathComponent
            switch imageKind(src) {
            case .invalid:
                continue
            case .directArchive:
                failed += 1
                if failure == nil {
                    failure = String(localized: "\(name) : image liée à son conteneur (DMROMFS2), joins le fichier d'origine (.nsp, .xci ou .nsz) à la place.")
                }
            case .standalone:
                do {
                    try put(src, keep.appendingPathComponent(name))
                    try put(keep.appendingPathComponent(name), aoc.appendingPathComponent(name))
                    // Remove any stale DirectArchive sidecars left by an earlier DMROMFS2 image with the same index.
                    for dir in [keep, aoc] {
                        try? fm.removeItem(at: dir.appendingPathComponent(name + ".src"))
                        try? fm.removeItem(at: dir.appendingPathComponent(name + ".inputs.json"))
                    }
                    copied += 1
                } catch {
                    failed += 1
                    if failure == nil { failure = "\(name) (\(error.localizedDescription))" }
                }
            }
        }
        return (copied, failed, failure)
    }

    /// The paths of the list, as stored (relative to Documents when inside it).
    static func stored(_ id: String) -> [String] {
        guard let text = Engine.readCappedString(at: listURL(id), maxBytes: 1_048_576) else { return [] }
        return DLCListLogic.parse(text).active
    }

    static func url(forStored path: String) -> URL {
        // an absolute path stored by an earlier install names that install's container: it follows the current one (StoredPaths)
        path.hasPrefix("/") ? URL(fileURLWithPath: StoredPaths.rebase(path)) : Engine.documents.appendingPathComponent(path)
    }

    static func stored(path url: URL) -> String {
        let docs = Engine.documents.standardizedFileURL.path + "/"
        let p = url.standardizedFileURL.path
        return p.hasPrefix(docs) ? String(p.dropFirst(docs.count)) : p
    }

    static func listExists(_ id: String) -> Bool {
        FileManager.default.fileExists(atPath: listURL(id).path)
    }

    /// The entries `discoveredFiles` looks through: `dir` (and `Engine.importsDir` when using default `Engine.gamesDir`), in that order.  Listed once
    /// by a caller that asks for many games (`Shelf.items`, at every render).
    static func listing(in dir: URL = Engine.gamesDir) -> [URL] {
        let dirs = dir == Engine.gamesDir ? [Engine.gamesDir, Engine.importsDir] : [dir]
        return dirs.flatMap { (try? FileManager.default.contentsOfDirectory(at: $0, includingPropertiesForKeys: nil, options: [.skipsHiddenFiles])) ?? [] }
    }

    /// The files of `dir` (and `Engine.importsDir` when using default `Engine.gamesDir`) whose filename's `[ID]` says they are DLCs of `id` (`.nsp`/`.xci`/`.nsz`/`.xcz`), sorted by name.
    /// `listing`: those folders' entries already listed (`listing(in:)`).
    static func discoveredFiles(for id: String, in dir: URL = Engine.gamesDir, listing: [URL]? = nil) -> [URL] {
        guard !id.isEmpty else { return [] }
        var seen = Set<String>()
        var found: [URL] = []
        for u in listing ?? Self.listing(in: dir) where ["nsp", "xci", "nsz", "xcz"].contains(u.pathExtension.lowercased()) {
            // `nsp_dlc=` separates its files with "|": such a name would be cut in two and stop the build
            guard !u.lastPathComponent.contains("|"), let tid = FolderScan.titleId(in: u.lastPathComponent),
                  case .dlc(let of) = ContentKind.of(titleId: tid),
                  matches(application: of, game: id) else { continue }
            if seen.insert(u.lastPathComponent.lowercased()).inserted {
                found.append(u)
            }
        }
        return found.sorted { $0.lastPathComponent.localizedCaseInsensitiveCompare($1.lastPathComponent) == .orderedAscending }
    }

    private static func discoveredEntries(for id: String, in dir: URL = Engine.gamesDir, listing: [URL]? = nil) -> [DLCListLogic.DiscoveredFile] {
        discoveredFiles(for: id, in: dir, listing: listing).map { url in
            let mod = (try? url.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate
            return DLCListLogic.DiscoveredFile(storedPath: stored(path: url), modifiedAt: mod)
        }
    }

    private static func readListWithMtime(_ id: String) -> (text: String?, modifiedAt: Date?) {
        let u = listURL(id)
        let text = try? String(contentsOf: u, encoding: .utf8)
        let mod = (try? FileManager.default.attributesOfItem(atPath: u.path))?[.modificationDate] as? Date
        return (text, mod)
    }

    /// Stored paths for `id`: merges `dlc.list` with newly arrived DLCs in `dir` that were not manually removed.
    static func effectiveStored(_ id: String, in dir: URL = Engine.gamesDir, listing: [URL]? = nil) -> [String] {
        let (text, mod) = readListWithMtime(id)
        return DLCListLogic.effectiveStored(listText: text, listModifiedAt: mod, discovered: discoveredEntries(for: id, in: dir, listing: listing))
    }

    /// The files of the list that are still there, as absolute paths.
    static func files(_ id: String, in dir: URL = Engine.gamesDir, listing: [URL]? = nil) -> [URL] {
        effectiveStored(id, in: dir, listing: listing).map(url(forStored:)).filter { FileManager.default.fileExists(atPath: $0.path) }
    }

    /// What the chain's config key `nsp_dlc` says: the files, `|`-separated (`ibuilder_pipeline::config::NSP_DLC_SEP`); empty for none.
    static func configValue(for id: String?, extra: [URL] = [], in dir: URL = Engine.gamesDir) -> String {
        var all: [URL] = []
        if let id, !id.isEmpty { all.append(contentsOf: files(id, in: dir)) }
        all.append(contentsOf: extra)
        var seen = Set<String>()
        var out: [String] = []
        for u in all {
            let key = u.standardizedFileURL.path
            if seen.insert(key).inserted { out.append(u.path) }
        }
        return out.joined(separator: "|")
    }

    private static let listLock = NSLock()

    /// False when nothing was written: the disk refused, or the list there cannot be read (writing would lose what it holds).
    private static func writeList(_ id: String, _ text: String, had: String?) -> Bool {
        let u = listURL(id)
        if had == nil, FileManager.default.fileExists(atPath: u.path) { return false }
        try? FileManager.default.createDirectory(at: Engine.gameDir(id), withIntermediateDirectories: true)
        return (try? text.write(to: u, atomically: true, encoding: .utf8)) != nil
    }

    /// Explicit user addition (Files, `DLCSheet`, or explicit NAS choice): attaches `file` and clears any manual removal for it.
    @discardableResult
    static func add(_ id: String, file: URL, in dir: URL = Engine.gamesDir) -> Bool {
        listLock.lock()
        defer { listLock.unlock() }
        let (text, mod) = readListWithMtime(id)
        let next = DLCListLogic.adding(stored(path: file), to: text, listModifiedAt: mod, discovered: discoveredEntries(for: id, in: dir))
        return writeList(id, next, had: text)
    }

    /// Automatic arrival from a source (NAS / LAN / folder): attaches `file` unless the player previously removed it by hand.
    static func addFromSource(_ id: String, file: URL, in dir: URL = Engine.gamesDir) {
        listLock.lock()
        defer { listLock.unlock() }
        let (text, mod) = readListWithMtime(id)
        guard let next = DLCListLogic.addingFromSource(stored(path: file), to: text, listModifiedAt: mod, discovered: discoveredEntries(for: id, in: dir)) else {
            return
        }
        _ = writeList(id, next, had: text)
    }

    /// Resolves the target base game(s) of a newly landed DLC (by `hintTitleId` / filename `[ID]`, falling back to CNMT
    /// inspection when keys are loaded) and registers it in `dlc.list`. When `explicitChoice` is `false`, a DLC previously
    /// removed by the player stays excluded.
    static func registerArrivedDLC(file: URL, hintTitleId: String? = nil, explicitChoice: Bool, in dir: URL = Engine.gamesDir) {
        guard !file.lastPathComponent.contains("|") else { return }
        var bases: [String] = []
        if let tid = hintTitleId ?? FolderScan.titleId(in: file.lastPathComponent),
           case .dlc(let base) = ContentKind.of(titleId: tid) {
            bases.append(base)
        } else if Engine.keysPresent {
            let found = inspect(file).found.filter { $0.ok && !$0.application.isEmpty }
            var seen = Set<String>()
            for f in found {
                let app = f.application.uppercased()
                if seen.insert(app).inserted { bases.append(app) }
            }
        }
        for base in bases {
            if explicitChoice {
                add(base, file: file, in: dir)
            } else {
                addFromSource(base, file: file, in: dir)
            }
        }
    }

    /// Manual removal in `DLCSheet`: removes `s` from the active list and records `# removed:` so auto-discovery
    /// and automatic source arrivals do not re-enable it.
    @discardableResult
    static func remove(_ id: String, stored s: String, in dir: URL = Engine.gamesDir) -> Bool {
        listLock.lock()
        defer { listLock.unlock() }
        let (text, mod) = readListWithMtime(id)
        let next = DLCListLogic.removing(s, from: text, listModifiedAt: mod, discovered: discoveredEntries(for: id, in: dir))
        return writeList(id, next, had: text)
    }

    /// The add-on contents `file` holds, or the reason it cannot be read (no `prod.keys`, not a container...).
    static func inspect(_ file: URL) -> (found: [Found], error: String?) {
        guard Engine.loadDirectKeys(reason: "DLC") else {
            return ([], String(localized: "Il manque prod.keys : sans les clés, un fichier de DLC ne peut pas être lu (Réglages › Clés)."))
        }
        // the usual buf/cap protocol: the length the text needs, or a negative code with the reason in the buffer
        var rc: Int32 = 0
        let out = file.path.withCString { path in Engine.text { buf, cap in rc = ibuilder_dlc_inspect(path, buf, cap); return rc } }
        if rc < 0 { return ([], out.isEmpty ? Engine.lastError() : out) }
        let found: [Found] = out.split(separator: "\n").compactMap { line in
            let f = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            guard f.count >= 5 else { return nil }
            return Found(titleId: f[0], application: f[1], version: f[2], romfs: Int64(f[3]) ?? 0, status: f[4])
        }
        return (found, nil)
    }

    /// Normalizes a program title ID (e.g. a multi-program `.nup` p1 `…001`) to its base application ID (`…000`) for DLC ownership matching (R10-4).
    static func applicationId(for id: String) -> String {
        guard let v = UInt64(id, radix: 16) else { return id }
        return PackageMetaLogic.hex(v & ~UInt64(0xFFF))
    }

    /// Whether `application` (from `ibuilder_dlc_inspect` or `ContentKind.dlc(of:)`) belongs to `id` or its base application `…000`.
    static func matches(application: String, game id: String) -> Bool {
        let appId = applicationId(for: id)
        return application.caseInsensitiveCompare(id) == .orderedSame
            || application.caseInsensitiveCompare(appId) == .orderedSame
    }

    /// Whether `file` may be attached to the game `id`: the add-ons of it that belong to the game, or the reason it is refused (by name).
    static func check(_ file: URL, for id: String) -> (found: [Found], refusal: String?) {
        let name = file.lastPathComponent
        let r = inspect(file)
        if let e = r.error { return ([], "\(name) : \(e)") }
        if r.found.isEmpty { return ([], String(localized: "\(name) : aucun contenu additionnel dedans (ce n'est pas un fichier de DLC).")) }
        let mine = r.found.filter { matches(application: $0.application, game: id) }
        if mine.isEmpty {
            let others = Set(r.found.map(\.application)).sorted().joined(separator: ", ")
            return ([], String(localized: "\(name) : DLC d'un autre jeu (\(others)), pas de ce jeu (\(id))."))
        }
        if let bad = mine.first(where: { !$0.ok }) { return ([], String(localized: "\(name) : \(bad.titleId) illisible (\(bad.status)).")) }
        return (mine, nil)
    }

    /// The summary of the game's row: « aucun », « 1 fichier · 3 DLC ».
    static func summary(_ id: String) -> String {
        let files = files(id)
        if files.isEmpty { return String(localized: "aucun") }
        var n = 0
        for f in files {
            n += inspect(f).found.filter { matches(application: $0.application, game: id) }.count
        }
        return files.count == 1 ? String(localized: "1 fichier · \(n) DLC") : String(localized: "\(files.count) fichiers · \(n) DLC")
    }
}

/// The row of the game sheet: « DLC », with its own sheet.
struct DLCRow: View {
    let item: ShelfItem
    let id: String
    @State private var show = false
    @State private var line = String(localized: "aucun")

    var body: some View {
        Button { show = true } label: { ListRow(title: "DLC", value: line, symbol: "puzzlepiece.extension") }
            .buttonStyle(.plain)
            .accessibilityIdentifier("game-dlc")
            .task { await loadLine() }
            .sheet(isPresented: $show, onDismiss: { Task { await loadLine() } }) { DLCSheet(item: item, id: id) }
    }

    /// `DLCStore.summary` reads every attached file's headers (`ibuilder_dlc_inspect`): off the main thread.
    private func loadLine() async {
        guard !id.isEmpty else { line = "—"; return }
        let id = id
        line = await Task.detached(priority: .userInitiated) { DLCStore.summary(id) }.value
    }
}

/// The DLC of one game: what is attached, how to attach (Files, the library, the game's own file) and remove.  Nothing is built here: the next build takes the list.
struct DLCSheet: View {
    let item: ShelfItem
    let id: String
    @EnvironmentObject private var library: LibraryStore
    @EnvironmentObject private var chain: ChainRunner
    @Environment(\.dismiss) private var dismiss
    @Environment(\.gameAccent) private var gameAccent
    @State private var attached: [Row] = []
    @State private var reloadCount = 0
    @State private var stagedImgs: [URL] = []
    @State private var hasUserImgs = false
    @State private var message = ""
    @State private var picking = false
    @State private var pickingAocDir = false
    /// files picked in Files being copied and checked (off the main thread; several GB can take a while)
    @State private var copying = false
    @State private var offers: [Offer] = []
    /// the updates / DLCs of this game a source holds and this device does not: « Depuis le NAS… » (`CompanionChoiceSheet`)
    @State private var nasOffer: SourceStore.CompanionChoice?
    @State private var nasChoice: SourceStore.CompanionChoice?

    struct Row: Identifiable {
        let stored: String
        let file: URL
        let found: [DLCStore.Found]
        var id: String { stored }
    }

    struct Offer: Identifiable {
        let file: URL
        let found: [DLCStore.Found]
        let own: Bool
        var id: String { file.path }
    }

    var body: some View {
        ZStack(alignment: .bottom) {
            Theme.sheet.ignoresSafeArea()
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    HStack(alignment: .top) {
                        VStack(alignment: .leading, spacing: 3) {
                            HStack(spacing: 6) {
                                Text("DLC").font(Theme.display(22, .bold)).foregroundStyle(Theme.text)
                                InfoHintButton(
                                    title: "Fonctionnement des DLC",
                                    message: "Les DLC attachés sont lus au prochain build : chacun devient une image que le jeu voit comme son contenu additionnel. Un fichier d'un autre jeu est automatiquement refusé."
                                )
                            }
                            Text(verbatim: "\(item.name) · \(id)").font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.dim)
                        }
                        Spacer()
                        RoundIconButton(symbol: "xmark", size: 36, label: "Fermer") { dismiss() }
                    }

                    HStack {
                        VStack(alignment: .leading, spacing: 3) {
                            Text(attached.isEmpty ? String(localized: "Aucun DLC attaché") : (attached.count == 1 ? String(localized: "1 fichier DLC attaché") : String(localized: "\(attached.count) fichiers DLC attachés")))
                                .font(Theme.body(13, .semibold))
                                .foregroundStyle(attached.isEmpty && stagedImgs.isEmpty ? Theme.muted : gameAccent)
                            if !stagedImgs.isEmpty {
                                Text(String(localized: "\(stagedImgs.count) image(s) DLC (.img) prête(s) dans aoc/"))
                                    .font(Theme.body(11))
                                    .foregroundStyle(Theme.dim)
                            }
                        }
                        Spacer()
                        if hasUserImgs {
                            Button("Retirer") {
                                DLCStore.removeUserImages(id)
                                message = ""
                                reload()
                            }
                            .font(Theme.body(13, .semibold)).foregroundStyle(gameAccent).buttonStyle(.plain)
                            .disabled(copying || chain.running)
                            .accessibilityIdentifier("dlc-remove-images")
                        }
                    }
                    .padding(14)
                    .background(
                        RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous)
                            .fill(Theme.surface)
                            .overlay(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).strokeBorder(Theme.line))
                    )

                    if !attached.isEmpty {
                        SectionLabel(title: "Attachés")
                        GroupCard {
                            ForEach(Array(attached.enumerated()), id: \.element.id) { i, row in
                                if i > 0 { Hairline() }
                                attachedRow(row)
                            }
                        }
                    }

                    if !offers.isEmpty {
                        SectionLabel(title: "Détectés dans ta bibliothèque")
                        GroupCard {
                            ForEach(Array(offers.enumerated()), id: \.element.id) { i, o in
                                if i > 0 { Hairline() }
                                Button { attach(o.file) } label: {
                                    ListRow(title: o.own ? Text("Ce fichier contient ses DLC") : Text(verbatim: o.file.lastPathComponent),
                                            value: Text("\(o.found.count) DLC"), symbol: o.own ? "shippingbox" : "square.stack.3d.up",
                                            caption: o.own ? Text(verbatim: o.file.lastPathComponent) : nil)
                                }.buttonStyle(.plain)
                            }
                        }
                    }

                    if copying {
                        HStack(spacing: 8) {
                            ProgressView().controlSize(.small)
                            Text(String(localized: "Copie et vérification du DLC… Garde l'app ouverte.")).font(Theme.body(12)).foregroundStyle(Theme.muted)
                        }
                    } else if !message.isEmpty { Text(message).font(Theme.body(12)).foregroundStyle(Theme.muted) }
                }
                .padding(.horizontal, 20)
                .padding(.top, 16)
                .padding(.bottom, nasOffer == nil ? 92 : 146)
            }
            .scrollIndicators(.hidden)

            VStack(spacing: 8) {
                if nasOffer != nil {
                    CapsuleButton(title: "Depuis le NAS…", symbol: "externaldrive.connected.to.line.below", kind: .secondary, height: 44, font: 14) {
                        nasChoice = SourceStore.shared.companionChoice(forTitleId: id, title: item.name)
                    }
                    .accessibilityIdentifier("dlc-from-nas")
                }
                CapsuleButton(title: "Dossier DLC (.img)…", symbol: "folder", kind: .secondary, height: 44, font: 14) {
                    pickingAocDir = true
                }
                .disabled(copying)
                CapsuleButton(title: "Ajouter depuis Fichiers…", symbol: "folder.badge.plus", height: 50) {
                    picking = true
                }
                .disabled(copying)
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 10)
            .background(.ultraThinMaterial)
        }
        .preferredColorScheme(.dark)
        .onAppear { reload() }
        .onReceive(NotificationCenter.default.publisher(for: SourceStore.landed)) { _ in reload() }
        .safeFileImporter(isPresented: $picking, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
            switch result {
            case .success(let urls): importFromFiles(urls)
            case .failure(let error):
                // « Annuler » in the copy picker (ImportMode.copyOnly) comes back as userCancelled: not a failure
                if (error as? CocoaError)?.code != .userCancelled {
                    message = String(localized: "Les fichiers choisis n'ont pas pu être ouverts : \(error.localizedDescription)")
                }
            }
        }
        .safeFileImporter(isPresented: $pickingAocDir, allowedContentTypes: [.folder], allowsMultipleSelection: false) { result in
            switch result {
            case .success(let urls):
                if let folder = urls.first { importAocFolder(folder) }
            case .failure(let error):
                if (error as? CocoaError)?.code != .userCancelled {
                    message = String(localized: "Le dossier DLC n'a pas pu être ouvert : \(error.localizedDescription)")
                }
            }
        }
        // « Mises à jour et DLC » for this game (no « Jeu seul »): what is checked is downloaded into games/, where the game picks it up like a file added from Files
        .sheet(item: $nasChoice, onDismiss: { reload() }) { choice in CompanionChoiceSheet(choice: choice) }
    }

    private func attachedRow(_ row: Row) -> some View {
        HStack(spacing: 12) {
            VStack(alignment: .leading, spacing: 3) {
                Text(row.file.lastPathComponent).font(Theme.body(14)).foregroundStyle(Theme.text).lineLimit(2)
                Text(row.found.isEmpty ? String(localized: "illisible") : row.found.map { "\($0.titleId.suffix(4)) v\($0.version)" }.joined(separator: " · "))
                    .font(.system(size: 11, design: .monospaced)).foregroundStyle(row.found.isEmpty ? Theme.warn : Theme.dim).lineLimit(2)
            }
            Spacer()
            Button {
                let ok = DLCStore.remove(id, stored: row.stored)
                reload()
                message = ok ? String(localized: "Retiré de la liste ; le prochain build l'enlève du jeu.") : String(localized: "Le réglage n'a pas pu être écrit : rien n'a changé.")
            } label: {
                Image(systemName: "trash").foregroundStyle(Theme.error.opacity(0.85))
            }.buttonStyle(.plain)
        }
        .padding(.horizontal, 14).padding(.vertical, 11)
    }

    private func reload() {
        guard !id.isEmpty else { return }
        nasOffer = item.remote == nil ? SourceStore.shared.companionChoice(forTitleId: id, title: item.name) : nil
        // the library's files that may hold DLC of this game: the game's own file (a SuperXCI), and the others the library knows
        let candidates: [(file: URL, own: Bool)] = library.imports.compactMap { e in
            let file = URL(fileURLWithPath: e.id)
            guard ["nsp", "xci", "nsz", "xcz"].contains(file.pathExtension.lowercased()) else { return nil }
            let own = e.id == item.importEntry?.id
            // a file that is not the game's own is only looked into when its meta (else its name) says it may be a DLC of this game (a title id of this game's family), to keep the sheet quick
            if !own {
                guard case .dlc(let of) = Shelf.contentKind(of: e), DLCStore.matches(application: of, game: id) else { return nil }
            }
            return (file, own)
        }
        reloadCount += 1
        let turn = reloadCount, id = id
        // every file's headers are read: off the main thread, like the row of the game's page
        Task {
            let r = await Task.detached(priority: .userInitiated) { Self.read(id, candidates: candidates) }.value
            guard turn == reloadCount else { return }   // a later reload is under way
            stagedImgs = r.imgs
            hasUserImgs = !DLCStore.userImages(id).isEmpty
            attached = r.attached
            offers = r.offers
        }
    }

    nonisolated private static func read(_ id: String, candidates: [(file: URL, own: Bool)]) -> (imgs: [URL], attached: [Row], offers: [Offer]) {
        let attached: [Row] = DLCStore.effectiveStored(id).compactMap { s in
            let f = DLCStore.url(forStored: s)
            guard FileManager.default.fileExists(atPath: f.path) else { return nil }
            let mine = DLCStore.inspect(f).found.filter { DLCStore.matches(application: $0.application, game: id) }
            return Row(stored: s, file: f, found: mine)
        }
        let have = Set(attached.map(\.file.path))
        var out: [Offer] = []
        for c in candidates where !have.contains(c.file.path) {
            let r = DLCStore.check(c.file, for: id)
            if r.refusal == nil, !r.found.isEmpty { out.append(Offer(file: c.file, found: r.found, own: c.own)) }
        }
        return (DLCStore.stagedImgFiles(id), attached, out)
    }

    /// Files picked in Files: copied (cloned when it can be) into a hidden folder of `games/` (`.dlc-import-<UUID>/`), checked there, and moved to
    /// `games/<name>` only when accepted: a refused file never replaces a file of the same name that was already there (`DLCImportStaging`).
    private func importFromFiles(_ urls: [URL]) {
        guard !urls.isEmpty, !copying else { return }
        copying = true
        message = ""
        let id = id
        let job = LongJob("dlc-import")
        Task.detached(priority: .userInitiated) {
            defer { Task { @MainActor in job.end() } }
            let (ok, refused) = Self.copyAndCheck(urls, id: id)
            await MainActor.run {
                copying = false
                library.refresh()
                reload()
                var out = ""
                if !ok.isEmpty { out += String(localized: "Ajouté : \(ok.joined(separator: ", ")). Reconstruis le jeu pour l'inclure. ") }
                if !refused.isEmpty { out += String(localized: "Refusé : \(refused.joined(separator: " ; ")).") }
                message = out.isEmpty ? String(localized: "Rien n'a été choisi.") : out
            }
        }
    }

    /// The copies and checks of `importFromFiles`, off the main thread (multi-GB copies would freeze the sheet).
    nonisolated private static func copyAndCheck(_ urls: [URL], id: String) -> (ok: [String], refused: [String]) {
        var ok: [String] = [], refused: [String] = []
        for url in urls {
            let scoped = url.startAccessingSecurityScopedResource()
            defer {
                if scoped { url.stopAccessingSecurityScopedResource() }
                if TempSweepLogic.isInTemp(url) { try? FileManager.default.removeItem(at: url) }
            }
            let name = url.lastPathComponent
            guard ["nsp", "xci", "nsz", "xcz"].contains(url.pathExtension.lowercased()) else { refused.append(String(localized: "\(name) (pas un .nsp, .xci, .nsz ou .xcz)")); continue }
            if name.contains("|") { refused.append(String(localized: "\(name) (le nom contient « | »)")); continue }
            let dest = Engine.gamesDir.appendingPathComponent(name)
            let r = DLCImportStaging.importFile(url, to: dest, place: { src, to in
                _ = try GameImport.place(src: src, dest: to, expected: 0, cancel: CancelFlag()) { _, _ in }
            }, check: { DLCStore.check($0, for: id) })
            if let why = r.refusal { refused.append(why); continue }
            let found = r.found
            guard DLCStore.add(id, file: dest) else { refused.append(name + " : " + String(localized: "Le réglage n'a pas pu être écrit : rien n'a changé.")); continue }
            ok.append("\(name) (\(found.count) DLC)")
        }
        return (ok, refused)
    }

    private func importAocFolder(_ folder: URL) {
        guard !id.isEmpty, !copying else { return }
        copying = true
        message = ""
        let gameId = id
        let job = LongJob("dlc-aoc-folder")
        Task.detached(priority: .userInitiated) {
            defer { Task { @MainActor in job.end() } }
            let res = DLCStore.stageAocFolder(folder, for: gameId)
            await MainActor.run {
                copying = false
                reload()
                if let why = res.failure {
                    message = String(localized: "\(res.failed) image(s) DLC (.img) pas copiée(s) : \(why)")
                } else if res.copied > 0 {
                    message = String(localized: "\(res.copied) image(s) DLC (.img) copiée(s) dans aoc/.")
                } else {
                    message = String(localized: "Aucun fichier <index>.img valide trouvé dans ce dossier.")
                }
            }
        }
    }

    private func attach(_ file: URL) {
        let r = DLCStore.check(file, for: id)
        if let why = r.refusal { message = String(localized: "Refusé : \(why)"); return }
        guard DLCStore.add(id, file: file) else { message = String(localized: "Le réglage n'a pas pu être écrit : rien n'a changé."); return }
        reload()
        message = String(localized: "Ajouté : \(file.lastPathComponent) (\(r.found.count) DLC). Reconstruis le jeu pour l'inclure.")
    }
}
