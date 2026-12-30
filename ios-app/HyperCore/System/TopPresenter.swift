import UIKit

/// Alerts and the share sheet presented the UIKit way, on the top-most view controller.
///
/// Several of the questions the app asks (« Reprendre le build ? », « Ce jeu ne dessinera rien », « Écarter le build partiel ? ») come from
/// code that has no SwiftUI view of its own to hang an `.alert` on (the play guard, the launch, a menu): going through the window's top
/// controller works from anywhere, over a sheet or a full-screen cover as well.
@MainActor
enum TopPresenter {
    struct Action {
        enum Kind { case normal, destructive, cancel }
        let title: String
        var kind: Kind = .normal
        var run: (() -> Void)?
    }

    /// The app's own scene.  A connected display has one too (External/ExternalDisplay.swift), without a window until a game shows there and which nobody can touch: taken for the app's (the set
    /// has no order), no question could be asked and nothing said so.
    static func appScene() -> UIWindowScene? {
        let own = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.filter { $0.session.role == .windowApplication }
        return own.first { $0.activationState == .foregroundActive } ?? own.first
    }

    private static func activeRootController() -> UIViewController? {
        let scene = appScene()
        var vc = scene?.windows.first { $0.isKeyWindow }?.rootViewController ?? scene?.windows.first?.rootViewController
        while let presented = vc?.presentedViewController, !presented.isBeingDismissed { vc = presented }
        return vc
    }

    static func topViewController() -> UIViewController? {
        activeRootController()
    }

    /// `otherwise` runs, once, when the controller cannot be presented: at once, or after the wait for the one that is closing.
    private static func presentWhenReady(_ makeVC: @escaping (UIViewController) -> UIViewController, otherwise: @escaping @MainActor () -> Void) {
        var host: UIViewController?
        PresentWhenReadyLogic.run(
            host: {
                host = activeRootController()
                guard let host else { return .none }
                return host.presentedViewController?.isBeingDismissed == true ? .closing : .ready
            },
            wait: { next in
                guard let transition = host?.presentedViewController?.transitionCoordinator else {
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.04) { next() }
                    return
                }
                transition.animate(alongsideTransition: nil) { _ in DispatchQueue.main.async { next() } }
                DispatchQueue.main.asyncAfter(deadline: .now() + 2) { next() }   // a completion that never comes must not leave the asker waiting
            },
            present: { if let host { host.present(makeVC(host), animated: true) } },
            failed: otherwise)
    }

    /// Presents an alert; `otherwise` runs when there is nothing to present it on (the caller then falls back to its default).
    static func alert(title: String, message: String, actions: [Action], id: String? = nil, otherwise: @escaping @MainActor () -> Void = {}) {
        presentWhenReady({ _ in
            let a = UIAlertController(title: title, message: message, preferredStyle: .alert)
            for action in actions {
                let style: UIAlertAction.Style = switch action.kind {
                case .normal: .default
                case .destructive: .destructive
                case .cancel: .cancel
                }
                let ua = UIAlertAction(title: action.title, style: style) { _ in action.run?() }
                a.addAction(ua)
            }
            if let id { a.view.accessibilityIdentifier = id }
            return a
        }, otherwise: otherwise)
    }

    /// The same for a question asked by a button that also closes its own sheet (`dismiss(); shelf.build(…)`).  SwiftUI only starts to close the sheet on a later turn of the run loop: an alert
    /// presented on it before that is what goes away instead, the sheet stays, and nothing was answered.  So it is presented a moment later, once the sheet is on its way out (`presentWhenReady`
    /// waits for its end).  `otherwise` runs when there is nothing to present on.
    /// Until it is there the button can still be touched: the question of a second tap is the one on its way (two of them, one over the other, were to be answered twice).
    static func alertBehindDismissal(title: String, message: String, actions: [Action], id: String, otherwise: @escaping @MainActor () -> Void) {
        guard onTheirWay.insert(id).inserted else { return }
        Task { @MainActor in
            try? await Task.sleep(nanoseconds: 120_000_000)
            onTheirWay.remove(id)
            alert(title: title, message: message, actions: actions, id: id, otherwise: otherwise)
        }
    }

    private static var onTheirWay = Set<String>()
    private static var sharing = false

    /// The system share sheet for files (the journal, an exported save).
    static func share(_ urls: [URL]) {
        guard !urls.isEmpty, !sharing else { return }
        sharing = true
        presentWhenReady({ host in
            let vc = UIActivityViewController(activityItems: urls, applicationActivities: nil)
            vc.popoverPresentationController?.sourceView = host.view
            vc.popoverPresentationController?.sourceRect = CGRect(x: host.view.bounds.midX, y: host.view.bounds.midY, width: 1, height: 1)
            vc.completionWithItemsHandler = { _, _, _, _ in
                TempSweepLogic.shared(urls)
                Task { @MainActor in sharing = false }
            }
            return vc
        }, otherwise: { sharing = false })
    }
}
