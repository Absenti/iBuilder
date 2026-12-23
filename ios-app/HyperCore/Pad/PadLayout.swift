import SwiftUI

/// The iPad layout of the redesign (iBuilderRust patch 0081, `GameAppPad.cs`): a sidebar instead of the tab bar, the Library
/// as a hero of the selected game above a grid, the game's page in a right inspector instead of the bottom sheet.
/// This file is the pure part: when it applies, its sizes, the grid's columns, the sidebar's counts.
enum PadLayout {
    static let sidebarWidth: CGFloat = 250
    static let inspectorWidth: CGFloat = 360
    static let heroCover: CGFloat = 250

    /// The width from which the iPad layout is used: an iPad's full screen or a wide Stage Manager window; never an iPhone, never
    /// Slide Over or Split View's narrow half (those keep the iPhone layout).
    static let minWidth: CGFloat = 820

    /// A REGULAR horizontal size class and at least `minWidth` points on iPad; never an iPhone (Pro Max/Plus landscape), never an exported one-game player.
    static func applies(regularWidth: Bool, width: CGFloat, player: Bool, isPadIdiom: Bool = true) -> Bool {
        !player && isPadIdiom && regularWidth && width >= minWidth
    }

    /// The grid's columns: 4 in the iPad layout, 3 while the inspector is open.
    static func columns(inspectorOpen: Bool) -> Int { inspectorOpen ? 3 : 4 }

    /// The words beside a sidebar entry: the games, what the Build tab is doing.
    static func navCount(_ tab: RootView.Tab, games: Int, queued: Int, building: Bool) -> String {
        switch tab {
        case .library: return games > 0 ? "\(games)" : ""
        case .build:
            if building { return String(localized: "1 en cours") + (queued > 0 ? " · " + String(localized: "\(queued) en file") : "") }
            return queued > 0 ? String(localized: "\(queued) en file") : ""
        case .settings: return ""
        }
    }
}

private struct PadLayoutKey: EnvironmentKey { static let defaultValue = false }
private struct PadLibraryActiveKey: EnvironmentKey { static let defaultValue = true }

extension EnvironmentValues {
    /// true while the iPad layout is on (the sidebar is there, the Library shows its hero): set by `RootView`.
    var padLayout: Bool {
        get { self[PadLayoutKey.self] }
        set { self[PadLayoutKey.self] = newValue }
    }

    /// true while the Library tab is the visible tab in `PadShell` (C2-G-2.5: disables hidden keyboard shortcuts on other tabs).
    var padLibraryActive: Bool {
        get { self[PadLibraryActiveKey.self] }
        set { self[PadLibraryActiveKey.self] = newValue }
    }
}
