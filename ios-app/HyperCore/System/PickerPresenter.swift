import UIKit
import UniformTypeIdentifiers

/// Presents the document picker the UIKit way, on the top-most view controller.
///
/// Embedding a `UIDocumentPickerViewController` inside a SwiftUI `.sheet` is what the first version
/// did, and the picker then never reached `viewDidAppear` on a real device: the sheet hosts it as a
/// child, and its own remote view never comes up.  Presenting it directly from the window's root is
/// what the documentation assumes, and it is the only path that reliably reports back.
@MainActor
final class PickerPresenter: NSObject, UIDocumentPickerDelegate, UIAdaptivePresentationControllerDelegate {
    static let shared = PickerPresenter()

    private var onPick: ((URL) -> Void)?
    private var onCancel: (() -> Void)?
    private weak var presented: UIDocumentPickerViewController?
    private var copied = false

    /// The picker's mode follows the signature.  `asCopy: false` asks `fileproviderd` for a sandbox
    /// extension, and it refuses one when the process's `application-identifier` (checked on its
    /// `audit_token`, not on a client-supplied value) differs from the bundle id: an explicit profile
    /// such as FlareStore's.  In that case the picker is opened in copy mode instead of failing
    /// silently, and the copy is triaged at once by `IncomingFileRouter`.
    func present(onPick: @escaping (URL) -> Void, onCancel: @escaping () -> Void) {
        if let p = presented, p.presentingViewController == nil {
            let prevCancel = self.onCancel
            finish()
            prevCancel?()
        }
        guard presented == nil else {
            onCancel()
            return
        }
        self.onPick = onPick
        self.onCancel = onCancel

        let signing = SigningInspector.current
        let copy = signing.hasMismatch || signing.isWildcard
        copied = copy
        PickerLog.shared.add("présentation demandée · signé=\(signing.infoPlistBundleID) · entitlement=\(signing.entitledBundleID ?? "illisible") · mode=\(copy ? "copie (profil décalé)" : "sur place")")

        guard let host = TopPresenter.topViewController(), !host.isBeingDismissed, host.presentedViewController == nil else {
            PickerLog.shared.add("aucun contrôleur pour présenter le sélecteur")
            let cancel = self.onCancel
            finish()
            cancel?()
            return
        }

        let picker = LoggingDocumentPicker(
            forOpeningContentTypes: [.ibuilderSwitchArchive, .data, .folder],
            asCopy: copy)
        picker.delegate = self
        picker.presentationController?.delegate = self
        picker.allowsMultipleSelection = true
        presented = picker
        host.present(picker, animated: true)
    }

    private func finish() {
        presented = nil
        onPick = nil
        onCancel = nil
    }

    func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) {
        PickerLog.shared.add("didPickDocumentsAt: \(urls.map(\.lastPathComponent).joined(separator: ", "))")
        let handler = onPick
        finish()
        guard !urls.isEmpty else { return }
        guard copied else {
            for url in urls { handler?(url) }
            return
        }
        // A copy: iOS hands it in a temporary directory that can be purged at any moment, and it is
        // the archive the chain reads while the game runs.  Adopt it, then rename it into games/.
        Task { @MainActor in
            for url in urls {
                guard let adopted = TemporaryImportCleanup.adopt(url) else { continue }
                // C2-C-1.6: route shader packs to pack import (APFS move) before keepInGames(),
                // otherwise they sit invisible in games/ and never install.
                let lower = adopted.lastPathComponent.lowercased()
                if lower.hasSuffix(".shaders.tar") || ShaderPackNames.isUnfinishedPackName(adopted.lastPathComponent) {
                    PickerLog.shared.add("copie adoptée (pack de shaders) → \(adopted.lastPathComponent)")
                    IncomingFileRouter.shared.handle(url: adopted, openInPlace: false)
                    continue
                }
                // neither a game nor an archive (a .iso, a `prod.keys` picked here by mistake): games/ would keep it for good without a word.  The router says that it is not supported
                let folder = (try? adopted.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) ?? false
                guard folder || IncomingFileRouter.kinds.contains(adopted.pathExtension.lowercased()) || IncomingFileRouter.needsNormalization(adopted) else {
                    PickerLog.shared.add("copie d'un fichier qui n'est pas un jeu → \(adopted.lastPathComponent)")
                    IncomingFileRouter.shared.handle(url: adopted, openInPlace: false)
                    TemporaryImportCleanup.discard(adopted)
                    continue
                }
                guard let kept = TemporaryImportCleanup.keepInGames(adopted) else { continue }
                PickerLog.shared.add("copie adoptée → \(kept.lastPathComponent)")
                handler?(kept)
            }
            GamesFolder.shared.scan()
        }
    }

    func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) {
        PickerLog.shared.add("annulé par l'utilisateur")
        let handler = onCancel
        finish()
        handler?()
    }

    func presentationControllerDidDismiss(_ presentationController: UIPresentationController) {
        let handler = onCancel
        finish()
        handler?()
    }
}
