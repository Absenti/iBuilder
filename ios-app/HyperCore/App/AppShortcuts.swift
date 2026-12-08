import SwiftUI
import Combine
import UIKit

/// What a keyboard shortcut asks the app to do.  `AppCommands` (the menu bar and the shortcut overlay) sends them; `RootView`
/// acts on them with the state it owns.
@MainActor
enum AppActions {
    enum Event { case tab(RootView.Tab), refreshSources, addFile, addFolder }

    static let events = PassthroughSubject<Event, Never>()

    /// Nothing is presented over the app (no sheet, alert, picker, game): the bare keys (Return, Space) act only then, as
    /// iBuilderRust's `KeysAreFree` did.  The shortcuts with ⌘ do not need it.
    static var keysAreFree: Bool {
        let scene = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first { $0.activationState == .foregroundActive }
        return scene?.windows.first { $0.isKeyWindow }?.rootViewController?.presentedViewController == nil
    }
}

/// The hardware-keyboard shortcuts of iBuilderRust's library (`GameAppLibrary.cs AddKeyCommands`, patches 0066, 0067), on an
/// iPad with a keyboard (and on an iPhone with one): hold ⌘ and the system lists them in its overlay with these titles, and
/// the iPadOS menu bar shows them.
///
///   ⌘R   Actualiser les sources     (refreshed the cloud)
///   ⌘I   Ajouter un fichier de jeu  (imported a file)
///   ⇧⌘I  Ajouter depuis un dossier sans copier
///   ⌘1   Bibliothèque               ⌘2  Build   ⌘3  Réglages   (iBuilderRust had two tabs: ⌘1 Library, ⌘2 Settings; this app has
///                                    three, in the sidebar's order)
///   ⌘,   Réglages                   (the system's own shortcut for an app's settings)
///   ↩ / Space  Jouer ou construire le jeu sélectionné   (the Library's hero, `PadLibrary`)
struct AppCommands: Commands {
    var body: some Commands {
        CommandGroup(replacing: .newItem) {
            Button("Ajouter un fichier de jeu…") { AppActions.events.send(.addFile) }
                .keyboardShortcut("i", modifiers: .command)
            Button("Ajouter depuis un dossier sans copier…") { AppActions.events.send(.addFolder) }
                .keyboardShortcut("i", modifiers: [.command, .shift])
        }
        CommandMenu("Navigation") {
            Button("Bibliothèque") { AppActions.events.send(.tab(.library)) }.keyboardShortcut("1", modifiers: .command)
            Button("Build") { AppActions.events.send(.tab(.build)) }.keyboardShortcut("2", modifiers: .command)
            Button("Réglages") { AppActions.events.send(.tab(.settings)) }.keyboardShortcut("3", modifiers: .command)
            Divider()
            Button("Actualiser les sources") { AppActions.events.send(.refreshSources) }.keyboardShortcut("r", modifiers: .command)
        }
        // the system's own « Réglages… » (⌘,) opens a Settings scene this app does not have: replaced by the Réglages page
        CommandGroup(replacing: .appSettings) {
            Button("Réglages…") { AppActions.events.send(.tab(.settings)) }.keyboardShortcut(",", modifiers: .command)
        }
    }
}
