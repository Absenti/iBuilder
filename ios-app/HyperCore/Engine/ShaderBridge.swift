import Foundation

/// The NativeAOT shader bridge, opened lazily and only while a build runs.
///
/// It is embedded in the app but NOT linked (project.yml: `link: false`), so dyld does not load
/// .NET at launch: in a game session the process carries no .NET runtime, no GC and no managed
/// signal handlers.  `dlclose` is not supported by NativeAOT, which is why the bridge is only
/// ever opened in a build session and never in a player session.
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

    /// Opens the framework.  Idempotent and thread-safe; returns whether it is usable.
    @discardableResult
    func load() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        if _loaded { return true }
        guard Self.frameworkPresent else {
            _lastError = "RyujinxShaderBridge.framework absent du bundle"
            return false
        }
        guard let h = dlopen(Self.frameworkPath, RTLD_NOW | RTLD_LOCAL) else {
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
        _version = versionFn().map { String(cString: $0) }
        _loaded = true
        _lastError = nil
        return true
    }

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
        return unsafeBitCast(rawTranslate, to: ibuilder_tool_fn.self)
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
