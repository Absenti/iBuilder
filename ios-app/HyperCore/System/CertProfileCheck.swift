import Foundation
import UIKit

/// Is the imported .p12 the certificate this app was installed with?  `CertTeamCheck` compares the team, which two certificates of one account share: iOS looks for the certificate itself in the
/// app's profile, and refuses the game's framework when it is not there.  The shim asks as it signs (`gameapp_certificate_in_profile`, the host app's profile under LiveContainer).
///
/// WHY BEFORE THE BUILD.  The log said it at every build and the player read it nowhere: 8 launches refused, on an iPad Pro M5 (0.2.7, December 24, 2026).  The build still runs when the player
/// wants it: an exported game is signed again by whatever installs it.
@MainActor
enum CertProfileCheck {
    private static var known: (certificate: CertTeamCheck.CertDetails?, answer: Int32)?

    /// An import may leave the metadata as it was (none), and -1 may be a Keychain locked for a moment: the answer is forgotten at an import and when the app comes back.
    private static let watching: Void = {
        for name in [Notification.Name.identityDidChange, UIApplication.willEnterForegroundNotification] {
            _ = NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { _ in
                MainActor.assumeIsolated { known = nil }
            }
        }
    }()

    /// `Shelf.init` calls it, before a screen listens to `identityDidChange`: the answer is forgotten before a screen asks it again.
    static func watch() { _ = watching }

    /// For an import that asks before it says so (`identityDidChange`).
    static func forget() { known = nil }

    /// 1 it is listed, 0 it is not, -1 not known.  Asked once for each certificate (it reads the Keychain and opens the .p12).
    static var current: Int32 {
        watch()
        let certificate = CertTeamCheck.loadMetadata()
        if let known, known.certificate == certificate { return known.answer }
        let answer = gameapp_certificate_in_profile()
        known = (certificate, answer)
        return answer
    }

    static var health: CertTeamCheck.CertHealth {
        var len = 0
        return CertTeamCheck.evaluate(identityPresent: gameapp_identity_status(&len) == 1, metadata: CertTeamCheck.loadMetadata(), inProfile: current).health
    }

    /// `proceed` runs at once with the app's own certificate (or with none: the build says that itself), else after « Construire quand même », remembered for this certificate.
    static func guardBuild(_ name: String, proceed: @escaping () -> Void) {
        let key = "build_with_other_certificate_" + (CertTeamCheck.loadMetadata()?.print ?? "?")
        guard !ExportedGame.isPlayer, !UserDefaults.standard.bool(forKey: key),
              CertTeamCheck.asksBeforeBuild(health: health, relaxedEnv: String(cString: gameapp_relaxed_signing_env())) else { proceed(); return }
        RunJournal.app("build de \(name) : le certificat importé n'est pas celui de l'app, alerte avant de construire")
        TopPresenter.alertBehindDismissal(
            title: String(localized: "Ce n'est pas le bon certificat"),
            message: String(localized: "Le .p12 importé n'est pas celui qui a servi à installer iBuilderNX : iOS refusera de lancer le jeu ici. Importe le bon dans Réglages › Clés et certificat. Tu peux quand même construire le jeu pour l'exporter."),
            actions: [
                .init(title: String(localized: "Construire quand même")) {
                    UserDefaults.standard.set(true, forKey: key)
                    proceed()
                },
                .init(title: String(localized: "Annuler"), kind: .cancel),
            ], id: "other-certificate-alert", otherwise: proceed)   // nothing to present on: never block a build on an alert that cannot show
    }
}
