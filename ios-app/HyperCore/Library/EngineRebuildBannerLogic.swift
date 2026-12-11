import Foundation

/// The banner at the top of the game page when the game was built by an older engine than this app's.  Pure: in the logic tests.
///
/// WHY.  After an app update that changes the engine (v1.5.4, 2026-12-08), a game built before only said so in the library's state word
/// (« À reconstruire ») or in the « Moteur du build » row at the bottom of the « Mods & Fichiers » tab: on the game page itself nothing said
/// why « Jouer » had become « Build », nor that a game still playable with its own engine would get the new fixes only once rebuilt.
/// The banner sits above the tabs (every tab shows it) with its one action, « Reconstruire ».
enum EngineRebuildBannerLogic {
    enum Kind: Equatable {
        /// the boot refuses this build (`ShelfItem.staleReason`): a rebuild is the only way to play
        case mustRebuild
        /// built by an earlier engine that still boots it (`ShelfItem.previousEngineNote`): it plays, a rebuild brings the new engine
        case olderEngine
    }

    struct Banner: Equatable {
        var kind: Kind
        var title: String
        var detail: String
        /// the technical reason, shown small under the detail (the stale reason or the previous-engine note), nil when there is none
        var reason: String?
    }

    /// The banner for a game, or nil.  `busy`: the game is being built or its build is paused (the build CTA already says so).
    /// `isPlayer`: an exported single-game app, which cannot rebuild.
    static func banner(staleReason: String?, previousEngineNote: String?, busy: Bool, isPlayer: Bool) -> Banner? {
        guard !busy, !isPlayer else { return nil }
        if let reason = clean(staleReason) {
            return Banner(kind: .mustRebuild,
                          title: String(localized: "Ancien moteur : à reconstruire"),
                          detail: String(localized: "Ce jeu a été construit avec un moteur plus ancien que celui de l'app. Reconstruis-le pour pouvoir y jouer."),
                          reason: reason)
        }
        if let note = clean(previousEngineNote) {
            return Banner(kind: .olderEngine,
                          title: String(localized: "Ancien moteur"),
                          detail: String(localized: "Ce jeu se lance encore avec son moteur d'origine. Reconstruis-le pour profiter des corrections du nouveau moteur."),
                          reason: note)
        }
        return nil
    }

    /// Why « Build » / « Reconstruire » cannot start: the game's file (.xci, .nsp…) is neither imported nor on a NAS source any more.  nil when it is there.
    /// WHY.  Without it the buttons were only greyed (or, for « Build », did nothing at all) and nothing on screen said why.
    static func sourceMissing(hasSource: Bool) -> String? {
        hasSource ? nil : String(localized: "Le fichier du jeu (.xci, .nsp…) n'est plus dans l'app ni sur la NAS : impossible de le reconstruire. Réimporte-le pour pouvoir le reconstruire ; tes sauvegardes ne sont pas touchées.")
    }

    /// Why « Build » / « Reconstruire » is greyed, shown under the button; nil when it can start.  `keysNeeded`: false for a .nup (no prod.keys
    /// needed); `deviceBlockReason`: `DeviceCompat.blockReason`.  The device first (nothing else helps then), then the file, then the keys.
    /// WHY.  The button was greyed for missing keys or an unsupported device and nothing on the game page said so (only the library's banners).
    static func buildBlockedReason(hasSource: Bool, keysNeeded: Bool, keysPresent: Bool, deviceBlockReason: String?) -> String? {
        if let device = clean(deviceBlockReason) { return device }
        if let missing = sourceMissing(hasSource: hasSource) { return missing }
        if keysNeeded && !keysPresent { return String(localized: "prod.keys manquant — importe-le") }
        return nil
    }

    /// Why « Réassembler le moteur » is not offered: the game's shaders are of another shader chain than this app's, which the engine refuses;
    /// re-assembling keeps the shaders, so only a full rebuild (which needs the game's file) moves this game.
    static func reassembleRefused(otherChain: Bool) -> String? {
        otherChain ? String(localized: "Impossible ici : les shaders de ce jeu viennent d'une ancienne chaîne, que le moteur actif refuse. Seule une reconstruction complète (avec le fichier du jeu) le met à jour.") : nil
    }

    /// The title read by VoiceOver, with the detail: one element, then the button.
    static func accessibilityText(_ b: Banner) -> String { b.title + ". " + b.detail }

    private static func clean(_ s: String?) -> String? {
        guard let t = s?.trimmingCharacters(in: .whitespacesAndNewlines), !t.isEmpty else { return nil }
        return t
    }
}
