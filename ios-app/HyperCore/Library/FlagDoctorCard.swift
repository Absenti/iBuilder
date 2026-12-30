import SwiftUI

/// The « Médecin automatique » card of the game sheet (System/FlagDoctor.swift): the proposal after a failed play run, the search under
/// way (step k of at most N, what the next boot runs with, what each boot gave, « Arrêter »), and its result.  It shows nothing otherwise.
struct FlagDoctorCard: View {
    let titleID: String
    let gameName: String
    let built: Bool
    /// The sheet closes itself and plays the game (the test's settings are already written).
    let onLaunchTrial: () -> Void
    let onFeedback: (String, Bool) -> Void

    @EnvironmentObject private var chain: ChainRunner
    @EnvironmentObject private var library: LibraryStore
    @EnvironmentObject private var shelf: Shelf
    @ObservedObject private var doctor = FlagDoctor.shared
    @ObservedObject private var batch = BatchReassembleRunner.shared
    @ObservedObject private var prep = ShaderPrep.shared
    @State private var offer: FlagDoctor.Offer?
    @State private var confirmStart = false
    @State private var confirmKnown = false
    @State private var confirmApply = false

    private struct OfferKey: Hashable {
        let rc: Int32?
        let running: Bool
        let game: String?
        let play: Bool
        let revision: Int
    }

    private var mySession: FlagDoctorSession? {
        guard let s = doctor.session, s.titleID.caseInsensitiveCompare(titleID) == .orderedSame else { return nil }
        return s
    }

    var body: some View {
        Group {
            if let s = mySession {
                sessionCard(s)
            } else if let offer {
                offerCard(offer)
            }
        }
        .task(id: OfferKey(rc: chain.lastRC, running: chain.running, game: chain.lastRunGameID, play: chain.lastRunWasPlay, revision: doctor.revision)) {
            offer = await doctor.offer(for: titleID, chain: chain)
        }
        .onAppear {
            doctor.library = library
            doctor.disarmIfIdle(chain: chain, shelf: shelf)
        }
        .confirmationDialog("Trouver le bon réglage ?", isPresented: $confirmStart, titleVisibility: .visible) {
            Button("Commencer") {
                if let offer { doctor.start(offer, gameName: gameName) }
            }
            Button("Annuler", role: .cancel) {}
        } message: {
            Text(startQuestion)
        }
        .confirmationDialog("Appliquer le correctif connu ?", isPresented: $confirmKnown, titleVisibility: .visible) {
            Button("Appliquer") {
                if let offer {
                    let r = doctor.applyKnown(offer)
                    onFeedback(r.text, r.ok)
                }
            }
            Button("Annuler", role: .cancel) {}
        } message: {
            Text(knownQuestion)
        }
        .confirmationDialog("Appliquer ce réglage ?", isPresented: $confirmApply, titleVisibility: .visible) {
            Button("Appliquer") {
                let r = doctor.applyConclusion()
                onFeedback(r.text, r.ok)
            }
            Button("Annuler", role: .cancel) {}
        } message: {
            Text(applyQuestion)
        }
    }

    // MARK: Words

    private var startQuestion: String {
        let seconds = FlagDoctorLogic.targetSeconds(previousSurvival: {
            guard let r = offer?.report else { return nil }
            if case .returned = r.end { return 0 }
            return r.survivedSeconds
        }())
        return String(localized: "Chaque essai lance le jeu avec une partie de ces réglages pendant \(seconds) s, puis l'app se ferme d'elle-même : rouvre-la pour voir le résultat et lancer l'essai suivant (\(FlagDoctorLogic.maxRuns) essais au plus). Tes réglages d'origine sont remis après chaque essai, et tu peux arrêter à tout moment.")
    }

    private var knownQuestion: String {
        guard let offer else { return "" }
        return String(localized: "Ce jeu tournera sans \(FlagDoctor.list(offer.known)). Tu pourras le réactiver dans ses réglages.")
    }

    private var applyQuestion: String {
        guard let s = mySession, case .fixed(let keep, _)? = s.conclusion else { return "" }
        let off = FlagDoctorLogic.members(FlagDoctorLogic.fullMask(s.candidates.count) & ~keep, of: s.candidates)
        return String(localized: "Ce jeu tournera sans \(FlagDoctor.list(off)). Tu pourras le réactiver dans ses réglages.")
    }

    // MARK: Parts

    private func card<Content: View>(@ViewBuilder _ content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            content()
        }
        .padding(16)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).fill(Theme.surface))
        .accessibilityIdentifier("flag-doctor")
    }

    private func heading(_ title: String, _ subtitle: String?) -> some View {
        HStack(alignment: .top, spacing: 10) {
            Image(systemName: "stethoscope").font(.system(size: 15, weight: .medium)).foregroundStyle(Theme.warn).frame(width: 22)
            VStack(alignment: .leading, spacing: 3) {
                Text(verbatim: title).font(Theme.body(15, .semibold)).foregroundStyle(Theme.warn)
                if let subtitle {
                    Text(verbatim: subtitle).font(Theme.body(12)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                }
            }
        }
    }

    private func note(_ text: String, tint: Color = Theme.muted) -> some View {
        Text(verbatim: text).font(Theme.body(12)).foregroundStyle(tint).fixedSize(horizontal: false, vertical: true)
    }

    @ViewBuilder private func offerCard(_ offer: FlagDoctor.Offer) -> some View {
        let block = doctor.blockText(titleID: titleID, built: built, chain: chain, shelf: shelf)
        card {
            if !offer.known.isEmpty {
                heading(String(localized: "Médecin automatique"),
                        String(localized: "Ce plantage a déjà été corrigé en désactivant \(FlagDoctor.list(offer.known)) : appliquer ?"))
                HStack(spacing: 8) {
                    CapsuleButton(title: "Appliquer", kind: .secondary, height: 40, font: 14) { confirmKnown = true }
                        .accessibilityIdentifier("flag-doctor-known")
                    CapsuleButton(title: "Chercher quand même", kind: .secondary, height: 40, font: 14, enabled: block == nil) { confirmStart = true }
                }
            } else {
                heading(String(localized: "Médecin automatique"),
                        String(localized: "Ce plantage peut venir d'un réglage expérimental actif : \(FlagDoctor.list(offer.candidates)). Le médecin peut chercher lequel en \(FlagDoctorLogic.maxRuns) essais au plus."))
                HStack(spacing: 8) {
                    CapsuleButton(title: "Trouver le bon réglage", kind: .secondary, height: 40, font: 14, enabled: block == nil) { confirmStart = true }
                        .accessibilityIdentifier("flag-doctor-start")
                    CapsuleButton(title: "Non merci", kind: .secondary, height: 40, font: 14, expand: false) { doctor.dismiss(offer) }
                }
            }
            if let block { note(block, tint: Theme.dim) }
        }
    }

    @ViewBuilder private func sessionCard(_ s: FlagDoctorSession) -> some View {
        card {
            switch s.conclusion {
            case nil:
                runningCard(s)
            case .fixed(let keep, let culprit)?:
                let full = FlagDoctorLogic.fullMask(s.candidates.count)
                let off = FlagDoctorLogic.members(full & ~keep, of: s.candidates)
                let kept = FlagDoctorLogic.members(keep, of: s.candidates)
                heading(String(localized: "Médecin automatique · trouvé"),
                        String(localized: "Le jeu a tenu \(s.targetSeconds) s sans \(FlagDoctor.list(off))."))
                if let culprit, culprit != 0 {
                    let culprits = FlagDoctorLogic.members(culprit, of: s.candidates)
                    note(culprits.count > 1
                         ? String(localized: "En cause : \(FlagDoctor.list(culprits)), ensemble.")
                         : String(localized: "En cause : \(FlagDoctor.list(culprits))."))
                } else {
                    note(String(localized: "Le coupable exact n'a pas été isolé dans le nombre d'essais permis, mais cette combinaison a tenu."))
                }
                if !kept.isEmpty { note(String(localized: "Restent actifs : \(FlagDoctor.list(kept)).")) }
                note(String(localized: "Tes réglages d'origine sont en place tant que tu n'appliques rien."))
                HStack(spacing: 8) {
                    CapsuleButton(title: "Appliquer", kind: .primary, height: 40, font: 14) { confirmApply = true }
                        .accessibilityIdentifier("flag-doctor-apply")
                    CapsuleButton(title: "Ne rien changer", kind: .secondary, height: 40, font: 14) { doctor.closeSession() }
                }
                history(s)
            case .noCulprit?:
                heading(String(localized: "Médecin automatique · pas de coupable"),
                        String(localized: "Le jeu plante de la même façon sans aucun réglage expérimental : ils n'en sont pas la cause. Tes réglages d'origine sont remis."))
                history(s)
                CapsuleButton(title: "Fermer", kind: .secondary, height: 40, font: 14) { doctor.closeSession() }
            case .notFound?:
                heading(String(localized: "Médecin automatique · rien trouvé"),
                        s.runsUsed == 1 ? String(localized: "Aucune combinaison essayée n'a tenu \(s.targetSeconds) s en 1 essai. Tes réglages d'origine sont remis.")
                                        : String(localized: "Aucune combinaison essayée n'a tenu \(s.targetSeconds) s en \(s.runsUsed) essais. Tes réglages d'origine sont remis."))
                history(s)
                CapsuleButton(title: "Fermer", kind: .secondary, height: 40, font: 14) { doctor.closeSession() }
            }
        }
    }

    @ViewBuilder private func runningCard(_ s: FlagDoctorSession) -> some View {
        if let p = s.pending, p.started {
            heading(String(localized: "Médecin automatique · essai \(s.runsUsed) sur \(s.maxRuns) au plus"),
                    String(localized: "Essai en cours, \(FlagDoctor.trialText(p.mask, s)). L'app se fermera d'elle-même après \(s.targetSeconds) s : rouvre-la pour la suite."))
        } else if case .test(let mask) = s.step {
            let block = doctor.blockText(titleID: titleID, built: built, chain: chain, shelf: shelf)
            heading(String(localized: "Médecin automatique · essai \(s.runsUsed + 1) sur \(s.maxRuns) au plus"),
                    String(localized: "Prochain essai : \(FlagDoctor.trialText(mask, s)). Le jeu tournera \(s.targetSeconds) s, puis l'app se fermera d'elle-même : rouvre-la pour la suite. Quitter le jeu avant rend l'essai non concluant."))
            history(s)
            HStack(spacing: 8) {
                CapsuleButton(title: "Lancer l'essai", symbol: "play.fill", kind: .primary, height: 40, font: 14, enabled: block == nil) {
                    if doctor.armTrial() {
                        onLaunchTrial()
                    } else {
                        onFeedback(String(localized: "L'essai n'a pas pu être préparé : tes réglages d'origine sont remis."), false)
                    }
                }
                .accessibilityIdentifier("flag-doctor-run")
                CapsuleButton(title: "Arrêter", kind: .destructive, height: 40, font: 14, enabled: !chain.running) {
                    onFeedback(doctor.stop(), true)
                }
                .accessibilityIdentifier("flag-doctor-stop")
            }
            if let block { note(block, tint: Theme.dim) }
        } else {
            // the cap was reached or the search ended between two launches: the next step is the result
            heading(String(localized: "Médecin automatique"), String(localized: "La recherche est terminée."))
            CapsuleButton(title: "Voir le résultat", kind: .secondary, height: 40, font: 14) { _ = doctor.armTrial() }
        }
    }

    @ViewBuilder private func history(_ s: FlagDoctorSession) -> some View {
        if !s.trials.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                ForEach(Array(s.trials.enumerated()), id: \.offset) { i, t in
                    let ok = t.outcome == .pass
                    Label {
                        Text(verbatim: String(localized: "Essai \(i + 1), \(FlagDoctor.trialText(t.mask, s)) : \(FlagDoctor.outcomeText(t.outcome, seconds: t.seconds, target: s.targetSeconds))"))
                            .font(Theme.body(12)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                    } icon: {
                        Image(systemName: ok ? "checkmark.circle" : (t.outcome == .unresolved ? "questionmark.circle" : "xmark.circle"))
                            .foregroundStyle(ok ? Theme.ok : (t.outcome == .unresolved ? Theme.dim : Theme.error))
                    }
                }
            }
        }
    }
}
