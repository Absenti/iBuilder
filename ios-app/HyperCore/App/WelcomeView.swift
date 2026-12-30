import SwiftUI

/// « Assistant de démarrage » asked from Réglages.
@MainActor
final class WelcomeRequest: ObservableObject {
    static let shared = WelcomeRequest()
    @Published var asked = false
}

/// Shows the assistant: once by itself to somebody with neither keys nor games, never over a build or a game; then only from Réglages.  An exported game has no such
/// screen (`RootView` gives it its own).
struct WelcomePresenter: ViewModifier {
    @EnvironmentObject private var library: LibraryStore
    @EnvironmentObject private var chain: ChainRunner
    @EnvironmentObject private var shelf: Shelf
    @EnvironmentObject private var sources: SourceStore
    @ObservedObject private var request = WelcomeRequest.shared
    @State private var shown = false
    /// what the last button asked for, done once the sheet is gone: iOS presents one thing at a time
    @State private var then: WelcomeView.Exit?

    func body(content: Content) -> some View {
        content
            .sheet(isPresented: $shown, onDismiss: left) {
                WelcomeView { exit in then = exit; shown = false }
                    .environmentObject(library)
            }
            .onChange(of: library.hasLoaded, initial: true) { _, loaded in if loaded { offer() } }
            .onChange(of: request.asked) { _, asked in
                guard asked else { return }
                request.asked = false
                if !chain.running, shelf.playing == nil { shown = true }
            }
    }

    private func offer() {
        let defaults = UserDefaults.standard
        let args = ProcessInfo.processInfo.arguments
        let answer = WelcomeLogic.atLaunch(.init(
            seen: defaults.bool(forKey: WelcomeLogic.seenKey), isPlayer: ExportedGame.isPlayer, hasKeys: library.keysPresent,
            hasGames: !library.games.isEmpty || !library.imports.isEmpty || !library.externals.isEmpty || !sources.sources.isEmpty,
            busy: chain.running || shelf.playing != nil || RunJournal.running || ResumeBuild.shared.note != nil))
        switch answer {
        case .show: shown = true
        case .never: if !ExportedGame.isPlayer { defaults.set(true, forKey: WelcomeLogic.seenKey) }
        case .notNow: break
        }
        if args.contains("-showWelcome") { shown = true }   // for the screenshots, on a simulator that has keys or games
    }

    private func left() {
        UserDefaults.standard.set(true, forKey: WelcomeLogic.seenKey)
        switch then {
        case .addFile: AppActions.events.send(.addFile)   // the picker of ⌘I and of the « + » menus
        case .sources: shelf.requestedTab = "Sources"
        case nil, .close: break
        }
        then = nil
    }
}

/// The first-launch assistant: four short steps, each with what is already in place checked.  It reads and imports through what Réglages uses (`IdentityImports`,
/// `OneTapCertificate`, `CertTeamCheck`, `SigningInspector`); nothing in it is needed to go on.
struct WelcomeView: View {
    enum Exit { case close, addFile, sources }
    typealias L = WelcomeLogic
    let leave: (Exit) -> Void

    @EnvironmentObject private var library: LibraryStore
    @ObservedObject private var oneTap = SideStoreCertImport.shared
    @State private var step = Self.firstStep
    @State private var pickingKeys = false
    @State private var pickingP12 = false
    @State private var message = ""
    @State private var state = L.State(hasKeys: false, canPlayInApp: nil, hasCertificate: false, memory: .unknown, hasGames: false)
    @State private var facts = Facts()
    @AccessibilityFocusState private var titleFocused: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private struct Facts: Equatable { var available: Int64 = 0; var certificate = ""; var increased: Bool?; var extended: Bool? }

    /// `-showWelcome 0…3`: the step to open on, for the screenshots
    private static var firstStep: L.Step {
        let args = ProcessInfo.processInfo.arguments
        guard let i = args.firstIndex(of: "-showWelcome"), i + 1 < args.count, let n = Int(args[i + 1]) else { return .keys }
        return L.Step(rawValue: n) ?? .keys
    }

    var body: some View {
        VStack(spacing: 0) {
            header
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    Image(systemName: symbol).font(.system(size: 34, weight: .medium)).foregroundStyle(Theme.accent).accessibilityHidden(true)
                    Text(title).font(Theme.display(28, .bold)).foregroundStyle(Theme.text).fixedSize(horizontal: false, vertical: true)
                        .dynamicTypeSize(...DynamicTypeSize.accessibility2)   // larger, « certificat » is cut in two on a small iPhone
                        .accessibilityAddTraits(.isHeader).accessibilityFocused($titleFocused)
                        .accessibilityIdentifier("welcome-title")
                    Text(explanation).font(Theme.body(15)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                    status
                    actions
                    if !message.isEmpty {
                        Text(message).font(Theme.body(13)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true).accessibilityIdentifier("welcome-message")
                    }
                }
                .frame(maxWidth: 520, alignment: .leading).frame(maxWidth: .infinity)
                .padding(.horizontal, 22).padding(.top, 8).padding(.bottom, 20)
            }
            .id(step)   // each step starts at its top
            footer
        }
        .background(Theme.sheet.ignoresSafeArea())
        .preferredColorScheme(.dark)
        .modifier(IdentityImports(pickingKeys: $pickingKeys, pickingP12: $pickingP12, message: $message))
        .onAppear { read() }
        .onChange(of: message) { _, _ in read() }
        .onChange(of: library.hasLoaded) { _, _ in read() }
        .onReceive(NotificationCenter.default.publisher(for: .identityDidChange)) { _ in read() }
        .onReceive(NotificationCenter.default.publisher(for: Engine.prodKeysDidChange)) { _ in read() }
    }

    // MARK: The frame

    private var header: some View {
        HStack {
            HStack(spacing: 6) {
                ForEach(L.Step.allCases) { s in
                    Capsule().fill(s == step ? Theme.accent : Color.white.opacity(0.18)).frame(width: s == step ? 22 : 8, height: 6)
                }
            }
            .accessibilityElement(children: .ignore)
            .accessibilityLabel("Étape \(step.rawValue + 1) sur \(L.Step.allCases.count)")
            Spacer()
            Button("Passer") { leave(.close) }
                .font(Theme.body(15, .medium)).foregroundStyle(Theme.muted)
                .lineLimit(1).minimumScaleFactor(0.6)
                .frame(minWidth: 44, minHeight: 44)
                .accessibilityHint("Tu peux rouvrir l'assistant depuis Réglages.")
                .accessibilityIdentifier("welcome-skip")
        }
        .padding(.horizontal, 22).padding(.top, 10)
    }

    private var footer: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 10) { footerButtons }
            VStack(spacing: 8) { footerButtons }
        }
        .minimumScaleFactor(0.6)   // the largest text sizes: a smaller word, never a cut one
        .frame(maxWidth: 520)
        .padding(.horizontal, 22).padding(.vertical, 12)
        .frame(maxWidth: .infinity)
        .background(Theme.sheet)
        .overlay(alignment: .top) { Hairline() }
    }

    @ViewBuilder private var footerButtons: some View {
        if let previous = step.previous {
            CapsuleButton(title: "Retour", kind: .secondary, height: 50, font: 15) { go(previous) }
                .accessibilityIdentifier("welcome-back")
        }
        if let next = step.next {
            CapsuleButton(title: "Continuer", kind: step == .keys && !state.hasKeys ? .secondary : .primary, height: 50) { go(next) }
                .accessibilityIdentifier("welcome-next")
        } else {
            CapsuleButton(title: state.hasGames ? "Terminer" : "Plus tard", kind: state.hasGames ? .primary : .secondary, height: 50) { leave(.close) }
                .accessibilityIdentifier("welcome-end")
        }
    }

    private func go(_ to: L.Step) {
        withAnimation(reduceMotion ? nil : .easeInOut(duration: 0.2)) { step = to }
        message = ""
        read()
        // VoiceOver goes on from the new title, not from the button that brought it
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.4) { titleFocused = true }
    }

    // MARK: The steps

    private var symbol: String {
        switch step {
        case .keys: "key.fill"
        case .certificate: "checkmark.seal.fill"
        case .memory: "memorychip.fill"
        case .game: "gamecontroller.fill"
        }
    }

    private var title: LocalizedStringKey {
        switch step {
        case .keys: "Tes clés"
        case .certificate: "Ton certificat"
        case .memory: "La mémoire"
        case .game: "Ajoute ton premier jeu"
        }
    }

    private var explanation: LocalizedStringKey {
        switch step {
        case .keys: "Le fichier prod.keys de ta console ouvre tes jeux. Il reste sur cet \(DeviceCompat.deviceWord). Seuls les jeux .nup s'en passent."
        case .certificate: "Un certificat .p12 sert à jouer dans iBuilderNX. Il est inutile si tu veux seulement exporter tes jeux en IPA."
        case .memory:
            switch state.memory {
            case .liveContainer: "Dans LiveContainer, un jeu a moins de place en mémoire. Si un gros jeu ne démarre pas, installe iBuilderNX directement, avec SideStore ou AltStore."
            case .notIncreased: "Le certificat qui a installé l'app ne donne pas la mémoire augmentée : un gros jeu peut se fermer tout seul."
            case .fine, .unknown: "Un gros jeu demande beaucoup de mémoire. Voici ce que l'app a le droit d'utiliser."
            }
        case .game: "Un jeu à toi, en .nsp, .xci, .nsz ou .nup. Il apparaît dans la bibliothèque, et un build le transforme en jeu natif."
        }
    }

    @ViewBuilder private var status: some View {
        GroupCard {
            switch step {
            case .keys:
                line(state.hasKeys, Text(verbatim: "prod.keys"), state.hasKeys ? String(localized: "en place") : String(localized: "manquant"))
            case .certificate:
                line(L.isDone(.certificate, state), Text("Jouer dans iBuilderNX"), facts.certificate)
            case .memory:
                line(nil, Text("Ce qu'iOS laisse au jeu"), facts.available > 0 ? byteText(facts.available) : "—")
                Hairline()
                line(facts.increased, Text("Mémoire augmentée"), SigningInspector.Status.entitlementSummary(facts.increased))
                Hairline()
                line(facts.extended, Text("Adressage étendu"), SigningInspector.Status.entitlementSummary(facts.extended))
            case .game:
                line(state.hasGames, Text("Bibliothèque"), state.hasGames ? String(localized: "un jeu est là") : String(localized: "aucun jeu"))
            }
        }
    }

    /// `done`: checked, to do, or (nil) only said
    private func line(_ done: Bool?, _ title: Text, _ value: String) -> some View {
        HStack(spacing: 12) {
            Image(systemName: done == true ? "checkmark.circle.fill" : done == false ? "circle" : "info.circle")
                .font(.system(size: 18, weight: .semibold)).foregroundStyle(done == true ? Theme.ok : Theme.dim)
            // side by side when both fit, else the value under its title: large text, German
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 12) {
                    title.font(Theme.body(15, .medium)).foregroundStyle(Theme.text)
                    Spacer(minLength: 8)
                    Text(verbatim: value).font(Theme.body(14)).foregroundStyle(done == true ? Theme.ok : Theme.muted)
                }
                VStack(alignment: .leading, spacing: 2) {
                    title.font(Theme.body(15, .medium)).foregroundStyle(Theme.text)
                    Text(verbatim: value).font(Theme.body(14)).foregroundStyle(done == true ? Theme.ok : Theme.muted).fixedSize(horizontal: false, vertical: true)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .padding(.horizontal, 16).padding(.vertical, 14)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("welcome-status")
    }

    @ViewBuilder private var actions: some View {
        switch step {
        case .keys:
            CapsuleButton(title: "Importer prod.keys", symbol: "key", kind: state.hasKeys ? .secondary : .primary, height: 48, font: 15) { pickingKeys = true }
                .accessibilityIdentifier("welcome-keys")
        case .certificate:
            CapsuleButton(title: "Importer un .p12", symbol: "key.horizontal", kind: .secondary, height: 48, font: 15) { pickingP12 = true }
                .accessibilityIdentifier("welcome-p12")
            OneTapCertificate()
        case .memory:
            EmptyView()
        case .game:
            CapsuleButton(title: "Ajouter un fichier de jeu", symbol: "doc.badge.plus", kind: state.hasGames ? .secondary : .primary, height: 48, font: 15) { leave(.addFile) }
                .accessibilityIdentifier("welcome-add")
            CapsuleButton(title: "iCloud, NAS (SFTP), dossier", symbol: "externaldrive.connected.to.line.below", kind: .secondary, height: 48, font: 15) { leave(.sources) }
                .accessibilityIdentifier("welcome-sources")
        }
    }

    // MARK: What is already there

    private func read() {
        var length = 0
        let identity = Int(gameapp_identity_status(&length))
        let certificate = CertTeamCheck.evaluate(identityPresent: identity == 1, metadata: CertTeamCheck.loadMetadata(), inProfile: CertProfileCheck.current)
        let play = CertTeamCheck.playInApp(health: identity < 0 ? .presentUnknown : certificate.health, relaxedEnv: String(cString: gameapp_relaxed_signing_env()))
        var space = ibuilder_address_space()
        let read = ibuilder_address_space_info(&space) == 0
        let signing = SigningInspector.current
        facts = Facts(available: ibuilder_available_bytes(), certificate: play.label,
                      increased: signing.increasedMemory(file: read ? space.increased_memory : -1),
                      extended: signing.extendedAddressing(file: read ? space.extended : -1))
        state = L.State(hasKeys: library.keysPresent, canPlayInApp: play.can, hasCertificate: identity == 1,
                        memory: L.memory(inLiveContainer: SideStoreCertImport.runsInLiveContainer, increased: facts.increased),
                        hasGames: !library.games.isEmpty || !library.imports.isEmpty || !library.externals.isEmpty)
    }
}
