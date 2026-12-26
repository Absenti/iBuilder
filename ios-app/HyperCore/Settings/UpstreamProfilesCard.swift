import SwiftUI

/// Réglages › Profils en ligne: the switch of upstream game profiles (docs/UPSTREAM-PROFILES.md) and its cache.
/// Off by default: the app makes no network request unless this is on.  On, it asks for the profile of a game the bundle has
/// no table for (the title ID's folder of github.com/seedds/nxnative), and, at most once a day and never during a build or a game,
/// for newer start-time tables (seed list, seen shaders, bench) of the games of the Library.
struct UpstreamProfilesCard: View {
    @AppStorage(UpstreamProfiles.defaultsKey) private var enabled = false
    @AppStorage(UpstreamRefresh.autoKey) private var auto = true
    @EnvironmentObject private var library: LibraryStore
    @EnvironmentObject private var chain: ChainRunner
    @ObservedObject private var refresh = UpstreamRefresh.shared
    @State private var cached: [String] = []
    @State private var note = ""
    @State private var listing = false

    private var busy: Bool { chain.running || RunJournal.running }

    var body: some View {
        Theme.card(
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 6) {
                    SectionHeader(title: Text("Profils en ligne"), caption: Text(verbatim: "seedds/nxnative"))
                    InfoHintButton(
                        title: "Profils en ligne",
                        message: "Désactivé par défaut. Activé, l'app récupère sur GitHub le profil d'un jeu inconnu et les tables plus récentes de ta bibliothèque (hors ligne, le cache reste utilisé)."
                    )
                }
                Toggle(isOn: $enabled) {
                    Text("Profil d'un jeu inconnu depuis GitHub")
                        .font(.hyper(13, .medium)).foregroundStyle(Theme.text)
                }
                .toggleStyle(SwitchToggleStyle(tint: Theme.tint))
                .accessibilityIdentifier("upstream-profiles-toggle")
                InfoRow(label: "En cache",
                        value: cached.isEmpty ? String(localized: "aucun profil") : (cached.count == 1 ? String(localized: "1 profil") : String(localized: "\(cached.count) profils")),
                        mono: true, tint: Theme.dim)
                ForEach(cached.prefix(4), id: \.self) { id in
                    Text(id).font(.system(size: 10, design: .monospaced)).foregroundStyle(Theme.dim)
                }
                if !cached.isEmpty {
                    Button {
                        guard !busy, !refresh.running else { return }
                        let n = UpstreamProfiles.clearCache()
                        note = String(localized: "Cache des profils vidé : \(fileByteText(n))")
                        cached = UpstreamProfiles.cachedIds()
                    } label: {
                        pillLabel("Vider le cache des profils")
                    }
                    .buttonStyle(.plain)
                    .disabled(busy || refresh.running)
                    .opacity((busy || refresh.running) ? 0.4 : 1)
                }
                if !note.isEmpty {
                    Text(note).font(.hyper(11)).foregroundStyle(Theme.ok)
                }

                Hairline()
                tablesBlock
                Hairline()
                UpstreamTokenField()
                Hairline()
                Button { listing = true } label: { pillLabel("Jeux compatibles") }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("compatible-games-open")
            })
            .onAppear {
                cached = UpstreamProfiles.cachedIds()
                refresh.reload()
            }
            .sheet(isPresented: $listing) {
                CompatibleGamesView().environmentObject(library).environmentObject(chain)
            }
    }

    /// The newer start-time tables: when they were last compared, from which commit, and the button.
    private var tablesBlock: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                Text("Tables plus récentes").font(.hyper(13, .medium)).foregroundStyle(Theme.text)
                InfoHintButton(
                    title: "Tables plus récentes",
                    message: "Liste de départ, shaders vus et bench de ta bibliothèque. Jamais pendant un build ou un jeu. La vérification automatique ne se fait jamais sur cellulaire ni en économie de données."
                )
            }
            Toggle(isOn: $auto) {
                Text("Vérifier tout seul, au plus une fois par jour")
                    .font(.hyper(12)).foregroundStyle(Theme.text)
            }
            .toggleStyle(SwitchToggleStyle(tint: Theme.tint))
            .disabled(!enabled)
            .accessibilityIdentifier("upstream-refresh-auto")
            InfoRow(label: "Dernière vérification",
                    value: refresh.status.lastChecked.map { $0.formatted(date: .abbreviated, time: .shortened) } ?? String(localized: "jamais"),
                    tint: refresh.status.lastChecked == nil ? Theme.dim : Theme.text)
            InfoRow(label: "Commit",
                    value: refresh.status.commit.isEmpty ? "—" : String(refresh.status.commit.prefix(12)),
                    mono: true, tint: Theme.dim)
            InfoRow(label: "Jeux avec des tables plus récentes",
                    value: String(refresh.status.refreshedGames), mono: true, tint: refresh.status.refreshedGames > 0 ? Theme.ok : Theme.dim)
            if refresh.status.chainDiffers {
                Text("La chaîne de shaders du dépôt (\(String(refresh.status.chain.prefix(12)))) n'est pas celle de l'app (\(String(UpstreamRefresh.ownChain.prefix(12)))) : ses lignes qui nomment un shader absent de ta bibliothèque sont ignorées par le jeu, et comptées dans le log.")
                    .font(.hyper(10)).foregroundStyle(Theme.warn).fixedSize(horizontal: false, vertical: true)
            }
            Button {
                refresh.refreshNow(ids: UpstreamRefresh.ids(library: library), busy: busy)
            } label: {
                HStack(spacing: 6) {
                    if refresh.running { ProgressView().scaleEffect(0.7) }
                    Text("Mettre à jour maintenant").font(.hyper(11, .semibold))
                }
                .padding(.horizontal, 10).padding(.vertical, 7)
                .background(Capsule().fill(Theme.panel))
                .overlay(Capsule().strokeBorder(Color.white.opacity(0.09)))
                .foregroundStyle(Theme.text)
                .opacity(enabled && !refresh.running ? 1 : 0.45)
            }
            .buttonStyle(.plain)
            .disabled(!enabled || refresh.running)
            .accessibilityIdentifier("upstream-refresh-now")
            if !enabled {
                Text("Active « Profils en ligne » pour mettre à jour.").font(.hyper(10)).foregroundStyle(Theme.dim)
            } else if busy {
                Text("Un build ou un jeu tourne : réessaie quand il sera fini.").font(.hyper(10)).foregroundStyle(Theme.warn)
            }
            if !refresh.message.isEmpty {
                Text(refresh.message).font(.hyper(11)).foregroundStyle(refresh.messageIsError ? Theme.warn : Theme.ok)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("upstream-refresh-message")
            }
        }
    }

    private func pillLabel(_ text: LocalizedStringKey) -> some View {
        Text(text)
            .font(.hyper(11, .semibold))
            .padding(.horizontal, 10).padding(.vertical, 7)
            .background(Capsule().fill(Theme.panel))
            .overlay(Capsule().strokeBorder(Color.white.opacity(0.09)))
            .foregroundStyle(Theme.text)
    }
}

private struct UpstreamTokenField: View {
    @State private var input = ""
    @State private var saved = false
    @State private var busy = true
    @State private var failed = false

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Jeton GitHub (facultatif)").font(.hyper(13, .medium)).foregroundStyle(Theme.text)
            Text("Pour augmenter le quota de l'API, utilise un jeton en lecture seule limité aux dépôts publics. GitHub pourra associer les identifiants des jeux à ton compte.")
                .font(.hyper(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
            SecureField(text: $input) { Text(verbatim: "github_pat_… / ghp_…") }
                .textInputAutocapitalization(.never).autocorrectionDisabled()
                .textFieldStyle(.roundedBorder)
                .accessibilityIdentifier("upstream-github-token-field")
            HStack {
                Button("Enregistrer") { update(input) }
                    .disabled(UpstreamGitHub.token(input) == nil)
                if saved {
                    Button("Effacer", role: .destructive) { update(nil) }
                    Spacer()
                    Text("Dans le Keychain").foregroundStyle(Theme.ok)
                }
            }
            .buttonStyle(.bordered).font(.hyper(11, .semibold))
            if failed {
                Text("Impossible de modifier le jeton dans le trousseau.").font(.hyper(11)).foregroundStyle(Theme.warn)
            } else if !input.isEmpty && UpstreamGitHub.token(input) == nil {
                Text("Format de jeton invalide.").font(.hyper(11)).foregroundStyle(Theme.warn)
            }
        }
        .disabled(busy)
        .task {
            saved = await Task.detached { UpstreamProfileToken.read() != nil }.value
            busy = false
        }
        .onDisappear { input = "" }
    }

    private func update(_ value: String?) {
        busy = true
        Task {
            let ok = await Task.detached { UpstreamProfileToken.set(value) }.value
            if ok { saved = value != nil; input = "" }
            failed = !ok
            busy = false
        }
    }
}
