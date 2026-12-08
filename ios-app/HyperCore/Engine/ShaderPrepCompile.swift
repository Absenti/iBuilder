import Foundation
import Metal

/// The compile « Préparer les shaders » asks of Metal, and nothing else: one library's source compiled for the system's compile cache, with the options the engine compiles it with.
///
/// This file imports Foundation and Metal only, on purpose: `tools/prepare/` compiles it on the Mac (with the Rust core's static library) and proves, against the engine's own code, that a library
/// compiled here is a cache HIT for the engine's compile and that another optimization level is not.
///
/// The options are the engine's, field for field (engine-patches-next/0548 `prep_options`, which repeats paches/0007 `src_compile` and engine-patches/0535, and is pinned by `t_prep_libs`;
/// `scripts/build-host.sh` checks the engine's two texts still agree): mathMode relaxed, preserveInvariance, languageVersion 4.0 only for a source that uses `vertex_value<`, optimizationLevel
/// size unless `DM_MTL_OPT_SIZE` is off, every other field the default. Metal's compile cache is keyed by the source AND these options: change one here without the engine and the preparation
/// fills a key the game never asks for (it costs heat and nothing else, and the card's « hit » count says so). The engine host is not loaded into the app for this: two images of the same host
/// in one process make the ObjC runtime keep the first one's classes, and the framework the player boots later would look for the guest's sections in the wrong image.
enum ShaderPrepCompile {
    /// `DM_MTL_OPT_SIZE` as the engine reads it (`dm_env_flag`: 1 / on / true / yes, 0 / off / false / no, any case; anything else keeps the default, on). The app's `env.txt` is in the
    /// process environment from launch (`EnvFile.apply`), as it is for the game.
    static func sizeLevelFromEnvironment() -> Bool {
        guard let raw = getenv("DM_MTL_OPT_SIZE") else { return true }
        switch String(cString: raw).trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "0", "off", "false", "no": return false
        default: return true
        }
    }

    /// `flags` bit 0 of `ibuilder_prepare_start`: compile for size; bit 1: Compute-First priority.
    static var flags: UInt32 { (sizeLevelFromEnvironment() ? 1 : 0) | 2 }

    static func options(for text: String, sizeLevel: Bool) -> MTLCompileOptions {
        let o = MTLCompileOptions()
        if sizeLevel { o.optimizationLevel = .size }                     // 0535: DmMslCompileOptions
        if #available(iOS 18.0, macOS 15.0, *) { o.mathMode = .relaxed }   // 0007 src_compile: the host targets iOS 26, where this always holds
        o.preserveInvariance = true
        if text.range(of: "vertex_value<") != nil {
            if #available(iOS 26.0, macOS 26.0, *) { o.languageVersion = .version4_0 }
        }
        return o
    }

    private static let device: MTLDevice? = MTLCreateSystemDefaultDevice()

    /// Compiles `source` (UTF-8 Metal source) and lets the library go: the cache keeps the work, this process keeps nothing. `ms`: how long it took (a hit is a few ms, a miss hundreds).
    static func compile(name: String = "shader", source: Data, sizeLevel: Bool) -> (ms: Double, error: String?) {
        guard let text = String(data: source, encoding: .utf8) else { return (0, "la source n'est pas de l'UTF-8") }
        guard let dev = device else { return (0, "pas de GPU Metal") }
        return autoreleasepool {
            let opts = options(for: text, sizeLevel: sizeLevel)
            let t0 = clock_gettime_nsec_np(CLOCK_UPTIME_RAW)
            do {
                _ = try dev.makeLibrary(source: text, options: opts)
                return (Double(clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - t0) / 1e6, nil)
            } catch {
                let text = describe(error)
                // the service dying is told by its words; the usual compile error keeps Metal's own short description
                return (Double(clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - t0) / 1e6, isServiceDeath(text) ? text : error.localizedDescription)
            }
        }
    }

    /// The function the Rust core calls from its worker threads (`ibuilder_prepare_compile_fn`): at the QoS of the worker, possibly several at once.
    private static let callback: ibuilder_prepare_compile_fn = { _, name, text, len, flags, ms, err, errCap in
        guard let text else { return 1 }
        let libName = name.map { String(cString: $0) } ?? "shader"
        let r = compile(name: libName, source: Data(bytes: text, count: Int(len)), sizeLevel: flags & 1 != 0)
        ms?.pointee = r.ms
        if let e = r.error {
            // 3: the compiler SERVICE died, not "this source is wrong" (IBUILDER_PREPARE_COMPILE_SERVICE_DIED): the core marks the library failed, never retries it, and pauses ~2 s
            let code: Int32 = isServiceDeath(e) ? 3 : 2
            if let err, errCap > 0 {
                let bytes = Array(e.utf8.prefix(Int(errCap) - 1))
                bytes.withUnsafeBufferPointer { p in
                    if let base = p.baseAddress { memcpy(err, base, bytes.count) }
                }
                err[bytes.count] = 0
            }
            return code
        }
        return 0
    }

    /// Whether a compile error says MTLCompilerService died (it crashes on some very large sources: `XPC_ERROR_CONNECTION_INTERRUPTED`, or `_INVALID` once its connection is gone) rather than the
    /// library's source being wrong. The same words the core looks for in any error text (`prepare::is_service_death`).
    static func isServiceDeath(_ message: String) -> Bool {
        message.contains("XPC_ERROR_CONNECTION_INTERRUPTED") || message.contains("XPC_ERROR_CONNECTION_INVALID")
    }

    /// The compile error's text with everything Metal says about it, so that `isServiceDeath` sees the XPC words wherever they are (the description, the failure reason, the underlying error).
    static func describe(_ error: Error) -> String {
        let ns = error as NSError
        var parts = [error.localizedDescription, String(describing: error)]
        if let r = ns.localizedFailureReason { parts.append(r) }
        if let u = ns.userInfo[NSUnderlyingErrorKey] as? NSError { parts.append(u.localizedDescription) }
        return parts.joined(separator: " | ")
    }

    /// Gives the Rust core the compile function (once, at launch).
    static func register() {
        ibuilder_prepare_set_compiler(callback, nil)
    }
}
