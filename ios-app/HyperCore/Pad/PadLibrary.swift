import SwiftUI

/// The Library in the iPad layout (iBuilderRust patch 0081): a hero of the selected game (a 250 pt cover, the state pill, the
/// title at 34 pt, the meta line, the state's buttons at 52 pt, the round settings button) above « Tous les jeux », a grid of
/// 4 columns (3 while the inspector is open).  A tap on a card selects the hero's game; the hero's settings button or its cover
/// opens the inspector (the game's page, `RootView`); a long press is the same menu as the phone's.  The carousel is not shown.
///
/// `LibraryView` keeps everything around it (header, banners, the exported apps, the alerts), and calls this in place of its
/// carousel or grid when `padLayout` is on.
struct PadLibrary: View {
    let items: [ShelfItem]
    @EnvironmentObject private var library: LibraryStore
    @EnvironmentObject private var chain: ChainRunner
    @EnvironmentObject private var sources: SourceStore
    @EnvironmentObject private var queue: BuildQueue
    @EnvironmentObject private var shelf: Shelf
    @Environment(\.padLibraryActive) private var padLibraryActive
    @State private var selectedID: String?
    @State private var searchText = ""
    @FocusState private var searchFocused: Bool
    @State private var filter: LibraryView.LibraryFilter = .all
    @State private var sortMode: LibrarySort = LibrarySort(rawValue: UIPrefs.librarySort) ?? .recent

    private var filteredItems: [ShelfItem] {
        let q = searchText.trimmingCharacters(in: .whitespacesAndNewlines)
        let filtered = items.filter { item in
            let matchFilter: Bool = {
                switch filter {
                case .all: return true
                case .ready: return item.state == .built
                case .switch2: return item.kind == "NUP" || (item.titleId?.uppercased().hasPrefix("04") ?? false)
                case .unbuilt: return item.state == .notBuilt || item.state == .paused
                }
            }()
            guard matchFilter else { return false }
            if q.isEmpty { return true }
            return item.name.localizedCaseInsensitiveContains(q)
                || (item.titleId?.localizedCaseInsensitiveContains(q) ?? false)
                || (item.game?.otherNames.contains { $0.localizedCaseInsensitiveContains(q) } ?? false)
        }
        return Shelf.sort(filtered, by: sortMode)
    }

    private var hero: ShelfItem {
        let pool = filteredItems.isEmpty ? items : filteredItems
        return pool.first { $0.id == selectedID } ?? pool[0]
    }

    var body: some View {
        let _ = shelf.prefsVersion
        let hero = hero
        let shown = filteredItems
        VStack(alignment: .leading, spacing: 24) {
            heroBlock(hero)
            HStack(spacing: 12) {
                HStack(spacing: 8) {
                    Image(systemName: "magnifyingglass").font(.system(size: 13)).foregroundStyle(Theme.muted)
                    TextField("Rechercher…", text: $searchText)
                        .font(Theme.body(14)).foregroundStyle(Theme.text).autocorrectionDisabled()
                        .focused($searchFocused)
                    if !searchText.isEmpty {
                        Button { searchText = "" } label: {
                            Image(systemName: "xmark.circle.fill")
                                .font(.system(size: 14))
                                .foregroundStyle(Theme.dim)
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(.horizontal, 12).padding(.vertical, 8)
                .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Theme.surface))
                .frame(maxWidth: 280)

                ScrollView(.horizontal) {
                    HStack(spacing: 8) {
                        Menu {
                            ForEach(LibrarySort.allCases) { m in
                                Button {
                                    sortMode = m
                                    UIPrefs.librarySort = m.rawValue
                                } label: {
                                    if sortMode == m { Label(m.title, systemImage: "checkmark") } else { Text(m.title) }
                                }
                            }
                        } label: {
                            HStack(spacing: 4) {
                                Image(systemName: "arrow.up.arrow.down").font(.system(size: 11, weight: .semibold))
                                Text(sortMode.title).font(Theme.body(12, .semibold))
                            }
                            .foregroundStyle(Theme.text)
                            .padding(.horizontal, 10).padding(.vertical, 6)
                            .background(Capsule().fill(Theme.raised))
                        }
                        ForEach(LibraryView.LibraryFilter.allCases) { f in
                            let on = filter == f
                            Button { filter = f } label: {
                                Text(f.title)
                                    .font(Theme.body(12, .semibold))
                                    .foregroundStyle(on ? Theme.onAccent : Theme.text.opacity(0.8))
                                    .padding(.horizontal, 12).padding(.vertical, 6)
                                    .background(Capsule().fill(on ? Theme.accent : Theme.surface))
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }
                .scrollIndicators(.hidden)
            }
            SectionLabel(title: "Tous les jeux", trailing: String(shown.count))
            if shown.isEmpty {
                Text("Aucun jeu ne correspond à ce filtre.")
                    .font(Theme.body(13))
                    .foregroundStyle(Theme.muted)
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 24)
            } else {
                grid(selected: hero.id, list: shown)
            }
        }
        // Return and Space press the selected game's main button, as iBuilderRust's key commands did; only while the library tab is active and nothing is on top (C2-G-2.5)
        .background(
            Group {
                Button("Jouer ou construire le jeu sélectionné") { guard !shown.isEmpty else { return }; primary(hero) }.keyboardShortcut(.return, modifiers: [])
                Button("Lancer le jeu sélectionné (espace)") { guard !shown.isEmpty else { return }; primary(hero) }.keyboardShortcut(.space, modifiers: [])
            }
            .disabled(!padLibraryActive || shelf.sheet != nil || shelf.playing != nil || searchFocused)
            .opacity(0).allowsHitTesting(false).accessibilityHidden(true))
    }

    // MARK: The hero

    private func heroBlock(_ item: ShelfItem) -> some View {
        let palette = CoverPalette.forItem(name: item.name, iconData: item.icon)
        return ViewThatFits(in: .horizontal) {
            HStack(alignment: .center, spacing: 28) { cover(item); text(item, palette: palette) }
            VStack(alignment: .leading, spacing: 20) { cover(item); text(item, palette: palette) }
        }
        .padding(20)
        .background(
            RoundedRectangle(cornerRadius: 24, style: .continuous)
                .fill(
                    LinearGradient(
                        colors: [palette.glow.opacity(0.32), Theme.surface],
                        startPoint: .topLeading,
                        endPoint: .bottomTrailing
                    )
                )
                .overlay(RoundedRectangle(cornerRadius: 24, style: .continuous).strokeBorder(palette.primary.opacity(0.28), lineWidth: 1))
        )
        .accessibilityElement(children: .contain).accessibilityIdentifier("pad-hero")
    }

    private func cover(_ item: ShelfItem) -> some View {
        CoverCard(item: item)
            .frame(width: PadLayout.heroCover, height: PadLayout.heroCover)
            .contentShape(Rectangle())
            .onTapGesture { shelf.sheet = item }
            .contextMenu { ItemMenu(item: item) }
    }

    private func text(_ item: ShelfItem, palette: CoverPalette) -> some View {
        let tid = item.game?.id ?? item.titleId ?? ""
        let rec = tid.isEmpty ? nil : SessionTelemetryStore.load(titleID: tid, documentsDir: Engine.documents)
        let isFav = UIPrefs.isFavorite(item.favoriteKey)
        let playtime = UIPrefs.formatPlaytime(UIPrefs.playtimeSeconds(for: tid))
        return VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 8) {
                StatusPill(text: item.pill.text, tint: item.pill.tone)
                if isFav {
                    Image(systemName: "star.fill")
                        .font(.system(size: 11, weight: .bold))
                        .foregroundStyle(Theme.warn)
                        .padding(6)
                        .background(Circle().fill(Theme.warn.opacity(0.16)))
                }
                if !tid.isEmpty && UIPrefs.lastPlayedID?.caseInsensitiveCompare(tid) == .orderedSame {
                    Text("Dernier joué")
                        .font(Theme.display(11, .bold))
                        .foregroundStyle(palette.onPrimary)
                        .padding(.horizontal, 9).padding(.vertical, 4)
                        .background(Capsule().fill(palette.primary))
                }
                if let rec, rec.avgFps > 0 {
                    HStack(spacing: 4) {
                        Text(String(format: "%.0f", rec.avgFps))
                        Text("i/s")
                        Text("·")
                        Text(rec.thermalDisplayLabel)
                    }
                    .font(Theme.body(11, .semibold))
                    .foregroundStyle(palette.primary)
                    .padding(.horizontal, 9).padding(.vertical, 4)
                    .background(Capsule().fill(palette.primary.opacity(0.15)))
                }
                if !playtime.isEmpty {
                    HStack(spacing: 4) {
                        Image(systemName: "clock")
                            .font(.system(size: 10, weight: .semibold))
                        Text(playtime)
                    }
                    .font(Theme.body(11, .semibold))
                    .foregroundStyle(Theme.muted)
                    .padding(.horizontal, 9).padding(.vertical, 4)
                    .background(Capsule().fill(Theme.raised))
                }
            }
            Text(item.name).font(Theme.display(34, .bold)).foregroundStyle(Theme.text)
                .lineLimit(2).minimumScaleFactor(0.7).padding(.top, 12).accessibilityAddTraits(.isHeader)
            Text(item.meta).font(Theme.body(14)).foregroundStyle(Color.white.opacity(0.66)).lineLimit(2).padding(.top, 6)
            StateButtons(item: item, height: 52, font: 16).frame(maxWidth: 440).padding(.top, 20)
            if item.state == .built {
                Text("Touche la couverture pour la fiche Perf et les réglages.").font(Theme.body(12)).foregroundStyle(Theme.muted).padding(.top, 12)
            } else if item.state == .building {
                Text("Le build continue si tu quittes l'app.").font(Theme.body(12)).foregroundStyle(Theme.muted).padding(.top, 12)
            }
        }
        .frame(minWidth: 280, alignment: .leading)
    }

    /// Return / Space.
    private func primary(_ item: ShelfItem) {
        guard AppActions.keysAreFree, !chain.running || item.state == .notBuilt else { return }
        switch item.state {
        case .built: shelf.play(item)
        case .notBuilt where library.keysPresent || !item.needsProdKeys: shelf.build(item, library: library, chain: chain, queue: queue)
        case .paused: shelf.resume(item, library: library, chain: chain, queue: queue)
        case .cloudOnly: if let r = item.remote { sources.download(r) }
        default: break
        }
    }

    // MARK: The grid

    private func grid(selected: String, list: [ShelfItem]) -> some View {
        let columns = Array(repeating: GridItem(.flexible(), spacing: 14, alignment: .top),
                            count: PadLayout.columns(inspectorOpen: shelf.sheet != nil))
        return LazyVGrid(columns: columns, spacing: 14) {
            ForEach(list) { item in
                card(item, selected: item.id == selected)
                    .onTapGesture { selectedID = item.id }
                    .contextMenu { ItemMenu(item: item) }
                    .accessibilityElement(children: .combine)
                    .accessibilityAddTraits(item.id == selected ? [.isButton, .isSelected] : .isButton)
                    .accessibilityIdentifier("pad-card-" + item.id)
            }
        }
    }

    private func card(_ item: ShelfItem, selected: Bool) -> some View {
        let isFav = UIPrefs.isFavorite(item.favoriteKey)
        return VStack(alignment: .leading, spacing: 6) {
            ZStack(alignment: .topTrailing) {
                CoverView(name: item.name, icon: item.icon, cloud: item.state == .cloudOnly || item.state == .downloading, radius: 12, initialsSize: 48)
                    .aspectRatio(1, contentMode: .fit)
                    .overlay(alignment: .topLeading) {
                        if isFav {
                            Image(systemName: "star.fill")
                                .font(.system(size: 10, weight: .bold))
                                .foregroundStyle(Theme.warn)
                                .padding(5)
                                .background(Circle().fill(Theme.ground.opacity(0.78)))
                                .padding(6)
                        }
                    }
                if item.state == .cloudOnly || item.state == .downloading {
                    Image(systemName: "icloud").font(.system(size: 13, weight: .semibold)).foregroundStyle(Theme.text)
                        .frame(width: 28, height: 28).background(Circle().fill(Theme.ground.opacity(0.72))).padding(6)
                }
            }
            Text(item.name).font(Theme.body(14, .semibold)).foregroundStyle(Theme.text).lineLimit(1)
            Text(item.pill.text).font(Theme.body(12)).foregroundStyle(item.pill.tone).lineLimit(1)
            if item.state == .building || item.state == .downloading { ProgressBar(value: item.progress, height: 3) }
        }
        .padding(10)
        .background(RoundedRectangle(cornerRadius: 16, style: .continuous).fill(Theme.surface))
        .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(selected ? Theme.accent : Theme.line, lineWidth: selected ? 2 : 1))
        .contentShape(RoundedRectangle(cornerRadius: 16, style: .continuous))
        .hoverEffect(.highlight)
    }
}
