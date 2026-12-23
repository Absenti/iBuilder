import Foundation

/// The notices of the engine's heat gearbox (engine-patches-next/0711).  While the device is hot the engine first has a docked game draw its own handheld picture, then
/// holds the frame rate, and goes back in the opposite order once the device is cool; `dm_heat_gear` says where it stands: 0 nothing, 1 the handheld picture, 2 the frame
/// rate held.  Pure logic: the player's view reads the gear every other second and shows what this answers.
enum HeatGearLogic {
    enum Notice: Equatable {
        /// 0 → 1: the game draws fewer pixels
        case lighterPicture
        /// anything → 2
        case rateHeld
        /// 2 → 1: the frame rate is the game's again, the picture is still the handheld one
        case rateBack
        /// anything → 0, the device cool again.  The gears also go when the player turns them off, picks a mode or connects a TV: nothing has cooled then, and nothing is said
        case normal
    }

    /// `old` is nil at the first reading: a game that starts in the normal state is told nothing.
    static func notice(from old: Int?, to new: Int, hot: Bool = false) -> Notice? {
        guard (0...2).contains(new), new != (old ?? 0) else { return nil }
        switch new {
        case 0: return hot ? nil : .normal
        case 1: return old == 2 ? .rateBack : .lighterPicture
        default: return .rateHeld
        }
    }
}
