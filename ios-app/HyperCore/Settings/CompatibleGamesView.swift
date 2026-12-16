import SwiftUI

/// One line of « Jeux compatibles »: a game the engine knows (docs/UPSTREAM-PROFILES.md), as the Rust core lists it
/// (`ibuilder_games_list`: the bundle's tables, the upstream cache, the last upstream index).  Every field is what a table says;
/// there is no compatibility rating, because no table carries one (the measured status is in the repository's README.md for the games
/// that have it, which the app does not bundle: `statusInReadme` says so and the row links to the game's folder).
struct CompatibleGame: Identifiable, Hashable {
    let id: String
    let title: String?
    let bundled: Bool
    let online: Bool
    let profile: ProfileState
    let note: String?
    let version: String?
    let fpsTarget: String?
    let seedRows: Int?
    let seenRows: Int?
    let statusInReadme: Bool
    let refreshedCommit: String?

    /// `ProfileState` of crates/ibuilder-profile/src/refresh.rs: about half of upstream's folders hold a start list and no profile.
    enum ProfileState: String { case bundled, online, none, unknown }

    /// A start has the game's seed list to compile its pipelines from (`pso_manifest.tsv` with rows): « démarrage rapide ».
    var quickStart: Bool { (seedRows ?? 0) > 0 }
}

struct CompatibleGamesSnapshot {
    var games: [CompatibleGame] = []
    var indexCommit = ""
    var indexDate: Date?
}

@MainActor
final class CompatibleGamesModel: ObservableObject {
    @Published private(set) var snapshot = CompatibleGamesSnapshot()
    @Published private(set) var loading = true

    func reload() {
        Task.detached(priority: .userInitiated) {
            let s = Self.read()
            await MainActor.run {
                self.snapshot = s
                self.loading = false
            }
        }
    }

    nonisolated static func read() -> CompatibleGamesSnapshot {
        let raw = Engine.text { buf, cap in
            Engine.documents.path.withCString { d in Bundle.main.bundlePath.withCString { ibuilder_games_list(d, $0, buf, cap) } }
        }
        guard let j = (try? JSONSerialization.jsonObject(with: Data(raw.utf8))) as? [String: Any] else { return CompatibleGamesSnapshot() }
        var s = CompatibleGamesSnapshot()
        s.indexCommit = j["index_commit"] as? String ?? ""
        let t = (j["index_unix"] as? NSNumber)?.doubleValue ?? 0
        s.indexDate = t > 0 ? Date(timeIntervalSince1970: t) : nil
        for g in (j["games"] as? [[String: Any]]) ?? [] {
            guard let id = g["id"] as? String else { continue }
            func int(_ k: String) -> Int? { (g[k] as? NSNumber)?.intValue }
            s.games.append(CompatibleGame(
                id: id, title: g["title"] as? String, bundled: g["bundled"] as? Bool ?? false, online: g["online"] as? Bool ?? false,
                profile: CompatibleGame.ProfileState(rawValue: g["profile"] as? String ?? "") ?? .unknown,
                note: g["note"] as? String, version: g["version"] as? String, fpsTarget: g["fps_target"] as? String,
                seedRows: int("seed_rows"), seenRows: int("seen_rows"), statusInReadme: g["status_in_readme"] as? Bool ?? false,
                refreshedCommit: g["refreshed_commit"] as? String))
        }
        s.games.sort { ($0.title ?? "\u{FFFF}" + $0.id).localizedCaseInsensitiveCompare($1.title ?? "\u{FFFF}" + $1.id) == .orderedAscending }
        return s
    }
}

/// Réglages › Profils en ligne › « Jeux compatibles »: every game the engine knows, searchable, with the ones already in the Library marked.
struct CompatibleGamesView: View {
    @EnvironmentObject private var library: LibraryStore
    @EnvironmentObject private var chain: ChainRunner
    @Environment(\.dismiss) private var dismiss
    @StateObject private var model = CompatibleGamesModel()
    @ObservedObject private var refresh = UpstreamRefresh.shared
    @AppStorage(UpstreamProfiles.defaultsKey) private var online = false
    @State private var query = ""
    @State private var filter = Filter.all

    enum Filter: String, CaseIterable, Identifiable {
        case all, bundled, mine, quickStart, fps60, switch2, onlineOnly, noProfile
        var id: String { rawValue }
        var title: LocalizedStringKey {
            switch self {
            case .all: "Tous"
            case .bundled: "Intégrés iBuilderNX"
            case .mine: "Ma bibliothèque"
            case .quickStart: "Démarrage rapide"
            case .fps60: "60 i/s"
            case .switch2: "Switch 2"
            case .onlineOnly: "En ligne (NXNative)"
            case .noProfile: "Sans profil"
            }
        }
    }

    /// the games the Library shows (built, imported, in place): not the games that only have a shader pack folder
    private var libraryIds: [String] {
        var ids = Set(library.games.map(\.id))
        ids.formUnion(library.imports.compactMap(\.titleId))
        ids.formUnion(library.externals.compactMap(\.titleId))
        return ids.map { $0.uppercased() }
    }

    private func filtered(_ mineIds: Set<String>) -> [CompatibleGame] {
        let q = query.trimmingCharacters(in: .whitespaces).lowercased()
        return model.snapshot.games.filter { g in
            switch filter {
            case .all: break
            case .bundled: if !g.bundled { return false }
            case .mine: if !mineIds.contains(g.id) { return false }
            case .quickStart: if !g.quickStart { return false }
            case .fps60: if !(g.fpsTarget?.contains("60") ?? false) { return false }
            case .switch2: if !g.id.uppercased().hasPrefix("04") { return false }
            case .onlineOnly: if g.profile != .online && g.profile != .unknown { return false }
            case .noProfile: if g.profile != .none { return false }
            }
            guard !q.isEmpty else { return true }
            return g.id.lowercased().contains(q) || (g.title ?? "").lowercased().contains(q) || (g.note ?? "").lowercased().contains(q)
        }
    }

    var body: some View {
        let mineIds = Set(libraryIds)
        let shown = filtered(mineIds)
        return NavigationStack {
            ZStack {
                Theme.sheet.ignoresSafeArea()
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 10) {
                        header
                        searchField
                        filterRow
                        if model.loading {
                            ProgressView().frame(maxWidth: .infinity).padding(.top, 30)
                        } else if shown.isEmpty {
                            Text("Aucun jeu ne correspond.").font(.hyper(12)).foregroundStyle(Theme.dim).padding(.top, 12)
                        } else {
                            ForEach(shown) { g in row(g, inLibrary: mineIds.contains(g.id)) }
                        }
                    }
                    .padding(.horizontal, Theme.inset).padding(.vertical, 12)
                }
            }
            .navigationTitle("Jeux compatibles")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) { Button("Fermer") { dismiss() } }
            }
        }
        .preferredColorScheme(.dark)
        .task { model.reload() }
        .onChange(of: refresh.running) { _, running in if !running { model.reload() } }
    }

    private var busy: Bool { chain.running || RunJournal.running }

    private var header: some View {
        let total = model.snapshot.games.count
        let bundled = model.snapshot.games.filter(\.bundled).count
        return VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Text("\(bundled) profils intégrés · \(total) jeux répertoriés")
                    .font(.hyper(13, .semibold)).foregroundStyle(Theme.text)
                    .opacity(model.loading ? 0 : 1)   // not "0 games" while the list is read
                InfoHintButton(
                    title: "Compatibilité iBuilderNX vs NXNative",
                    message: "Profil intégré : les réglages propres à ce jeu sont déjà dans l'app.\n\nProfil en ligne : ils existent dans le dépôt nxnative ; avec « Profils en ligne » activé, l'app les récupère au build.\n\nSans profil : le dépôt n'a qu'une liste de démarrage, pas de réglages. L'app devine un profil au build, sans garantie que le jeu marche. Pour un jeu 32 bits, c'est expérimental."
                )
            }
            if online {
                HStack(spacing: 8) {
                    Button {
                        refresh.refreshList(busy: busy) { model.reload() }
                    } label: {
                        HStack(spacing: 6) {
                            if refresh.running { ProgressView().scaleEffect(0.7) }
                            Text("Actualiser la liste").font(.hyper(11, .semibold))
                        }
                        .padding(.horizontal, 10).padding(.vertical, 7)
                        .background(Capsule().fill(Theme.panel))
                        .overlay(Capsule().strokeBorder(Color.white.opacity(0.09)))
                        .foregroundStyle(Theme.text)
                    }
                    .buttonStyle(.plain)
                    .disabled(refresh.running)
                    .accessibilityIdentifier("games-refresh-list")
                    if let d = model.snapshot.indexDate {
                        Text("liste du \(d.formatted(date: .abbreviated, time: .shortened)) · \(String(model.snapshot.indexCommit.prefix(8)))")
                            .font(.system(size: 10, design: .monospaced)).foregroundStyle(Theme.dim)
                    }
                }
                if !refresh.message.isEmpty {
                    Text(refresh.message).font(.hyper(11)).foregroundStyle(refresh.messageIsError ? Theme.warn : Theme.ok)
                        .fixedSize(horizontal: false, vertical: true)
                }
            } else {
                Text("Active « Profils en ligne » pour voir aussi les jeux que seul le dépôt connaît.")
                    .font(.hyper(11)).foregroundStyle(Theme.warn).fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    private var searchField: some View {
        HStack(spacing: 8) {
            Image(systemName: "magnifyingglass").foregroundStyle(Theme.dim)
            TextField("Titre ou ID du titre", text: $query)
                .textInputAutocapitalization(.never).autocorrectionDisabled()
                .font(.hyper(13)).foregroundStyle(Theme.text)
                .accessibilityIdentifier("games-search")
            if !query.isEmpty {
                Button { query = "" } label: { Image(systemName: "xmark.circle.fill").foregroundStyle(Theme.dim) }
                    .buttonStyle(.plain).accessibilityLabel("Effacer la recherche")
            }
        }
        .padding(.horizontal, 12).padding(.vertical, 9)
        .background(RoundedRectangle(cornerRadius: 12).fill(Theme.surface))
        .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(Theme.line))
    }

    private var filterRow: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                ForEach(Filter.allCases) { f in
                    Button { filter = f } label: {
                        Text(f.title).font(.hyper(11, .semibold))
                            .padding(.horizontal, 10).padding(.vertical, 6)
                            .background(Capsule().fill(filter == f ? Theme.accent : Theme.panel))
                            .foregroundStyle(filter == f ? Theme.onAccent : Theme.text)
                    }
                    .buttonStyle(.plain)
                }
            }
        }
    }

    private func row(_ g: CompatibleGame, inLibrary: Bool) -> some View {
        let isSwitch2 = g.id.uppercased().hasPrefix("04")
        return VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .top, spacing: 8) {
                VStack(alignment: .leading, spacing: 2) {
                    if let t = g.title {
                        Text(verbatim: t)
                            .font(Theme.display(15, .bold))
                            .foregroundStyle(Theme.text)
                            .lineLimit(2)
                    } else {
                        Text(g.profile == .none ? "Titre inconnu" : "Titre pas encore lu")
                            .font(Theme.display(15, .bold))
                            .foregroundStyle(Theme.dim)
                    }
                    HStack(spacing: 6) {
                        Text(verbatim: g.id)
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundStyle(Theme.dim)
                        if isSwitch2 {
                            Text("Switch 2")
                                .font(Theme.display(10, .bold))
                                .foregroundStyle(Theme.accent)
                                .padding(.horizontal, 6)
                                .padding(.vertical, 2)
                                .background(Capsule().fill(Theme.accent.opacity(0.14)))
                        }
                    }
                }
                Spacer(minLength: 4)
                if inLibrary {
                    StatusPill(text: "Installé", tint: Theme.ok, symbol: "checkmark")
                }
            }

            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 6) {
                    if g.bundled {
                        StatusPill(
                            text: "Intégré iBuilderNX",
                            tint: g.quickStart ? Theme.ok : Theme.accent,
                            symbol: "checkmark.seal.fill"
                        )
                    } else if g.profile == .none {
                        StatusPill(text: "Sans profil", tint: Theme.dim, symbol: "questionmark.circle")
                    } else {
                        StatusPill(
                            text: "En ligne · NXNative",
                            tint: Theme.warn,
                            symbol: "icloud"
                        )
                    }
                    if g.quickStart {
                        StatusPill(text: "Démarrage rapide", tint: Theme.ok, symbol: "bolt.fill")
                    }
                    if let fps = g.fpsTarget, !fps.isEmpty {
                        StatusPill(text: "\(fps) i/s", tint: Theme.accent)
                    }
                }
            }

            if !g.bundled {
                profileNote(g.profile)
                    .font(Theme.body(11, .medium))
                    .foregroundStyle(Theme.warn)
                    .fixedSize(horizontal: false, vertical: true)
            }

            if let note = g.note {
                Text(verbatim: note).font(.hyper(11)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
            }
            if let facts = facts(g) {
                Text(verbatim: facts).font(.hyper(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
            }
            if g.statusInReadme, let url = URL(string: "https://github.com/seedds/nxnative/tree/main/dm/games/\(g.id)") {
                Link(destination: url) {
                    Label("Statut mesuré : README du jeu dans le dépôt", systemImage: "arrow.up.right.square")
                        .font(.hyper(11)).foregroundStyle(Theme.tint)
                }
            }
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous)
                .fill(Theme.surface)
                .overlay(
                    RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous)
                        .strokeBorder(g.bundled ? Theme.line : Theme.warn.opacity(0.28), lineWidth: 1)
                )
        )
    }

    private func profileNote(_ p: CompatibleGame.ProfileState) -> Text {
        switch p {
        case .none: Text("Pas de réglages connus pour ce jeu : l'app devine un profil au build, sans garantie.")
        case .unknown: Text("Pas encore vérifié : touche « Actualiser la liste ».")
        default: Text("Le profil de ce jeu est en ligne : avec « Profils en ligne » activé, l'app le récupère au build.")
        }
    }

    /// « version 1.4.1 · 30 i/s · 2512 lignes de départ · 40 shaders vus · tables du commit 2caac44f »: only what the tables say.
    private func facts(_ g: CompatibleGame) -> String? {
        var parts: [String] = []
        if let v = g.version { parts.append(String(localized: "version \(v)")) }
        if let f = g.fpsTarget { parts.append(String(localized: "\(f) i/s visés")) }
        if let n = g.seedRows, n > 0 { parts.append(n == 1 ? String(localized: "1 ligne de départ") : String(localized: "\(n) lignes de départ")) }
        if let n = g.seenRows, n > 0 { parts.append(n == 1 ? String(localized: "1 shader vu") : String(localized: "\(n) shaders vus")) }
        if let c = g.refreshedCommit { parts.append(String(localized: "tables du commit \(String(c.prefix(8)))")) }
        return parts.isEmpty ? nil : parts.joined(separator: " · ")
    }
}
