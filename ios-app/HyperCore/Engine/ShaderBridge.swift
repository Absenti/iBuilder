import Foundation

/// The NativeAOT shader bridge, opened lazily: by a build, or by a game that uses a shader its library lacks (`sessionTool`).
///
/// It is embedded in the app but NOT linked (project.yml: `link: false`), so dyld does not load
/// .NET at launch: in a plain game session the process carries no .NET runtime, no GC and no managed
/// signal handlers.  `dlclose` is not supported by NativeAOT: once opened it stays, as in a game played right after its build.
/// Its GC works with segments on Apple systems (dotnet/runtime, gcpriv.h: no regions there), so it reserves 512 MB of addresses, not 256 GB, and 64 MB with the heap a game gets
/// (`ShaderBridgeLogic`).
final class ShaderBridge {
    static let shared = ShaderBridge()

    private typealias VersionFn = @convention(c) () -> UnsafePointer<CChar>?
    private typealias FreeFn = @convention(c) (UnsafeMutablePointer<CChar>?) -> Void
    private typealias TranslateFn = @convention(c) (
        Int32,
        UnsafeMutablePointer<UnsafePointer<CChar>?>?,
        UnsafeMutablePointer<UnsafeMutablePointer<CChar>?>?,
        UnsafeMutablePointer<UnsafeMutablePointer<CChar>?>?
    ) -> Int32

    private typealias TranslateMemRawFn = @convention(c) (
        UnsafePointer<UInt8>?,
        Int32,
        Int32,
        UnsafePointer<UnsafePointer<CChar>?>?,
        UnsafePointer<UnsafePointer<UInt8>?>?,
        UnsafePointer<Int32>?,
        UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>?,
        UnsafeMutablePointer<Int32>?,
        UnsafeMutablePointer<UnsafeMutablePointer<CChar>?>?
    ) -> Int32
    private typealias FreeBlobFn = @convention(c) (UnsafeMutablePointer<UInt8>?) -> Void

    private let lock = NSLock()
    private var handle: UnsafeMutableRawPointer?
    private var freeFn: FreeFn?
    private var translateFn: TranslateFn?
    private var rawTranslate: UnsafeMutableRawPointer?
    private nonisolated(unsafe) static var translateMemFn: TranslateMemRawFn?
    private nonisolated(unsafe) static var freeBlobFn: FreeBlobFn?

    private var _version: String?
    private var _lastError: String?
    private var _loaded = false
    /// What the runtime installed for a bad access, which a managed null reference is: `keepFaultHandler`.
    private var faultAction: sigaction?

    var version: String? {
        lock.lock()
        defer { lock.unlock() }
        return _version
    }

    var lastError: String? {
        lock.lock()
        defer { lock.unlock() }
        return _lastError
    }

    var loaded: Bool {
        lock.lock()
        defer { lock.unlock() }
        return _loaded
    }

    static var frameworkPath: String {
        let exe = Bundle.main.bundlePath
        return "\(exe)/Frameworks/RyujinxShaderBridge.framework/RyujinxShaderBridge"
    }

    static var frameworkPresent: Bool {
        FileManager.default.fileExists(atPath: frameworkPath)
    }

    /// Opens the framework.  Idempotent and thread-safe; returns whether it is usable.  `forGame`: with the small heap `prepareForGame` asked for; a build takes the runtime's own, twice as
    /// fast with its several threads.
    @discardableResult
    func load(forGame: Bool = false) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        if _loaded { return true }
        if !forGame { unsetenv(ShaderBridgeLogic.segmentVariable) }   // left by a game this process played (no build runs beside a game)
        guard Self.frameworkPresent else {
            _lastError = "RyujinxShaderBridge.framework absent du bundle"
            return false
        }
        // global: the core finds `hc_ryujinx_gc_collect` with RTLD_DEFAULT (`sys::mem::collect_shader_bridge_gc`), and never found it in a local image
        guard let h = dlopen(Self.frameworkPath, RTLD_NOW | RTLD_GLOBAL) else {
            _lastError = dlerror().map { String(cString: $0) } ?? "dlopen échoué"
            return false
        }
        handle = h

        guard let vsym = dlsym(h, "hyper_shader_bridge_version"),
              let tsym = dlsym(h, "hc_ryujinx_translate"),
              let fsym = dlsym(h, "hyper_shader_bridge_free")
        else {
            _lastError = "symboles hc_ryujinx_translate / hyper_shader_bridge_* manquants"
            return false
        }
        let versionFn = unsafeBitCast(vsym, to: VersionFn.self)
        translateFn = unsafeBitCast(tsym, to: TranslateFn.self)
        rawTranslate = tsym
        freeFn = unsafeBitCast(fsym, to: FreeFn.self)
        if let msym = dlsym(h, "hc_ryujinx_translate_mem"),
           let bsym = dlsym(h, "hc_ryujinx_free_blob") {
            Self.translateMemFn = unsafeBitCast(msym, to: TranslateMemRawFn.self)
            Self.freeBlobFn = unsafeBitCast(bsym, to: FreeBlobFn.self)
        }
        _version = versionFn().map { String(cString: $0) }   // the runtime starts here
        var action = sigaction()
        if sigaction(SIGSEGV, nil, &action) == 0 { faultAction = action }
        _loaded = true
        _lastError = nil
        return true
    }

    /// A game's engine puts the handlers it found back when the player quits, and those are older than a runtime opened while it ran.  Without its own handler a null reference in the translator,
    /// which is one refused shader, ends the app.  Called when a build asks for the translator: never while an engine runs.
    private func keepFaultHandler() {
        guard ibuilder_host_spent() != 0 else { return }
        lock.lock()
        defer { lock.unlock() }
        guard var mine = faultAction else { return }
        var now = sigaction()
        guard sigaction(SIGSEGV, nil, &now) == 0, Self.address(of: now) != Self.address(of: mine) else { return }
        _ = sigaction(SIGSEGV, &mine, nil)
    }

    private static func address(of action: sigaction) -> UInt { unsafeBitCast(action.__sigaction_u.__sa_sigaction, to: UInt.self) }

    struct Translation {
        let rc: Int32
        let stdout: String
        let stderr: String
    }

    /// Runs the engine's translator exactly as `dmsh_xlate <jobs.json> <out dir>` does.
    /// Nothing here is allowed to trap: a missing bridge is an error value, not a crash.
    func translate(arguments: [String]) -> Translation {
        guard load(), let fn = translateFn else {
            return Translation(rc: -3, stdout: "", stderr: lastError ?? "pont non chargé")
        }
        let cstrings: [UnsafeMutablePointer<CChar>?] = arguments.map { strdup($0) }
        defer { cstrings.forEach { free($0) } }
        var argv: [UnsafePointer<CChar>?] = cstrings.map { UnsafePointer($0) }
        var out: UnsafeMutablePointer<CChar>?
        var err: UnsafeMutablePointer<CChar>?
        let rc = argv.withUnsafeMutableBufferPointer { buf in
            fn(Int32(buf.count), buf.baseAddress, &out, &err)
        }
        defer {
            if let out { freeFn?(out) }
            if let err { freeFn?(err) }
        }
        return Translation(
            rc: rc,
            stdout: out.map { String(cString: $0) } ?? "",
            stderr: err.map { String(cString: $0) } ?? ""
        )
    }

    /// The same entry as an `ibuilder_tool_fn`, for `ibuilder_options.xlate`.  NULL until `load()`.
    var toolPointer: ibuilder_tool_fn? {
        guard load(), let rawTranslate else { return nil }
        keepFaultHandler()
        return unsafeBitCast(rawTranslate, to: ibuilder_tool_fn.self)
    }

    // MARK: - A game session

    static let shadersWaitNotification = Notification.Name("HyperCoreShadersWait")

    private static let sessionLock = NSLock()
    private nonisolated(unsafe) static var sessionMarker: URL?
    private nonisolated(unsafe) static var sessionRefusals = ShaderBridgeLogic.Refusals()

    /// Before the engine is loaded, on every start of a game: what a translator opened later finds.  The variable is set now because `setenv` is not safe beside the engine's threads; it is
    /// read only if the runtime starts.  The marker in the game's folder says that its last session had no room for the translator (`ShaderBridgeLogic.opening`).
    static func prepareForGame(gameDir: URL?) {
        if !shared.loaded { setenv(ShaderBridgeLogic.segmentVariable, ShaderBridgeLogic.gameSegment, 1) }
        sessionLock.lock()
        sessionMarker = gameDir?.appendingPathComponent("learned_shaders/translator_first.txt")
        sessionRefusals = .init()
        sessionLock.unlock()
    }

    /// The translator of a game session (`gameapp_set_xlate`): opens the bridge at the first shader the library lacks, also while the game runs (DEAD OR ALIVE compiles its menu text's
    /// shaders itself: no build can have them).  Opened after the engine it is safer than before it: the runtime's signal handler passes on what is not its own, the engine's does not.
    /// A refusal is rc 127, which the core takes for « later », never for a shader that cannot be translated.
    static let sessionTool: gameapp_tool_fn = { argc, argv, out, err in
        out?.pointee = nil
        err?.pointee = nil
        if let why = openForSession() {
            err?.pointee = strdup(why)
            return 127
        }
        guard let raw = shared.rawTranslate else { return 127 }
        return unsafeBitCast(raw, to: gameapp_tool_fn.self)(argc, argv, out, err)
    }

    /// nil once the translator is open, else why it is not.  One thread at a time: the core translates several shaders at once.
    private static func openForSession() -> String? {
        if shared.loaded { return nil }
        sessionLock.lock()
        defer { sessionLock.unlock() }
        if shared.loaded { return nil }
        let running = ibuilder_host_symbol("dm_host_probe_boot") != nil
        var space = ibuilder_address_space()
        let hole = ibuilder_address_space_info(&space) == 0 ? space.largest : 0
        let left = ibuilder_available_bytes()
        let refusedBefore = sessionMarker.map { FileManager.default.fileExists(atPath: $0.path) } ?? false
        let room = "\(hole >> 20) Mo d'adresses d'un bloc, \(left < 0 ? "mémoire sans limite" : "\(left >> 20) Mo de mémoire")"
        switch ShaderBridgeLogic.opening(engineLoaded: running, largestHole: hole, available: left < 0 ? nil : UInt64(left), refusedInGame: refusedBefore) {
        case .open:
            break
        case .onceTheGameRuns:
            return "opened once the game runs: this shader is translated when the game asks for it"
        case .noRoom:
            let refusal = sessionRefusals.note(at: ProcessInfo.processInfo.systemUptime)
            if refusal.isNew {
                RunJournal.app("shaders : pas de place pour le traducteur pendant le jeu (\(room))")
                if let sessionMarker {
                    try? FileManager.default.createDirectory(at: sessionMarker.deletingLastPathComponent(), withIntermediateDirectories: true)
                    try? "no room for the translator while the game ran\n".write(to: sessionMarker, atomically: true, encoding: .utf8)
                }
            }
            if refusal.tellsPlayer { DispatchQueue.main.async { NotificationCenter.default.post(name: shadersWaitNotification, object: nil) } }
            return "no room for the translator beside this game (\(room)): asked again, else translated at its next start"
        }
        let start = DispatchTime.now().uptimeNanoseconds
        guard shared.load(forGame: true) else { return shared.lastError ?? "the translator could not be opened" }
        if let sessionMarker { try? FileManager.default.removeItem(at: sessionMarker) }
        let after = ibuilder_address_space_info(&space) == 0 ? space.largest : 0
        RunJournal.app("shaders : traducteur démarré \(running ? "pendant" : "avant") le jeu en \((DispatchTime.now().uptimeNanoseconds - start) / 1_000_000) ms (\(room) ; après : \(after >> 20) Mo d'un bloc)")
        return nil
    }

    /// A library built with « Essentiels » (`pack.txt`, `partial 1`) lacks shaders the game may ask for: the translator is opened before the engine, so the first of them does not wait for it.
    /// Only where the address space is not short: in LiveContainer (6 GB) the block of the game and Metal's own come first, and `sessionTool` opens it when it is needed.
    static func openForPartialLibrary(packTexts: [URL]) {
        guard frameworkPresent, !shared.loaded,
              let text = packTexts.lazy.compactMap({ try? String(contentsOf: $0, encoding: .utf8) }).first,
              isPartial(packText: text), addressSpaceHasRoom(Int(ShaderBridgeLogic.holeWide)), shared.load(forGame: true) else { return }
        RunJournal.app("shaders : bibliothèque partielle, traducteur démarré avant le jeu")
    }

    static func isPartial(packText: String) -> Bool {
        packText.split(whereSeparator: \.isNewline).contains { $0.split(separator: "\t").map { $0.trimmingCharacters(in: .whitespaces) } == ["partial", "1"] }
    }

    /// Whether one free block of that size exists (reserved, then given back at once).
    private static func addressSpaceHasRoom(_ bytes: Int) -> Bool {
        guard let p = mmap(nil, bytes, PROT_NONE, MAP_PRIVATE | MAP_ANON, -1, 0), p != MAP_FAILED else { return false }
        munmap(p, bytes)
        return true
    }

    /// Zero-disk in-memory batch translator entry for `ibuilder_set_xlate_mem`.  `nil` if unavailable.
    var memToolPointer: ibuilder_xlate_mem_fn? {
        guard load(), Self.translateMemFn != nil, Self.freeBlobFn != nil else { return nil }
        return { jobsJson, jobsLen, count, keys, codes, lens, outBlob, outBlobLen, outFree, outErr in
            guard let t = ShaderBridge.translateMemFn, let fb = ShaderBridge.freeBlobFn else { return -3 }
            if let outFree { outFree.pointee = fb }
            return t(jobsJson, jobsLen, count, keys, codes, lens, outBlob, outBlobLen, outErr)
        }
    }

    /// What the Build screen shows: the framework is a Mach-O iOS dylib built by NativeAOT.
    var summary: String {
        let (isLoaded, ver, err): (Bool, String?, String?) = {
            lock.lock()
            defer { lock.unlock() }
            return (_loaded, _version, _lastError)
        }()
        if isLoaded { return ver ?? String(localized: "chargé") }
        if let err { return err }
        return Self.frameworkPresent ? String(localized: "présent, non chargé") : String(localized: "absent du bundle")
    }
}
