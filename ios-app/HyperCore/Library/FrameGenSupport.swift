import Foundation
#if !targetEnvironment(simulator)
import VideoToolbox
#endif

/// « Frame generation » 2× Éco (`DM_FRAMEGEN_ENGINE=auto`, engine patch 0700) and 2× Caméra (`camera`, 0800, which adds the game's own camera to the same search): the motion between two frames is found by the video encoder's motion search, else by the Neural Engine's
/// frame interpolator, instead of the GPU. Both are iOS 26 interfaces and not every device has them, so the choice is offered only where one answers.
enum FrameGenSupport {
    /// Asked once, at the first look at the settings: a session for 1280×720 (what the engine opens at most) takes about 10 ms and is let go at once. The engine still tries both itself
    /// when the game starts and leaves the pictures to the GPU when neither is quick enough, so a wrong « yes » here costs nothing but the name of the choice.
    static let offGPU: Bool = {
        #if targetEnvironment(simulator)
        return false
        #else
        guard #available(iOS 26.0, *) else { return false }
        if (try? VTMotionEstimationSession(width: 1280, height: 720)) != nil { return true }
        return VTLowLatencyFrameInterpolationConfiguration.isSupported
        #endif
    }()

    static func offered(_ offGPU: Bool, chosen: String?) -> Bool { FrameGenSupportLogic.offered(offGPU, chosen: chosen) }
}
