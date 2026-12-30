import Foundation

/// The engine host's over-the-air update, as the app sees it (docs/HOST-OTA.md).  Everything that matters is in the Rust core
/// (`hc-ota`, reached through `ibuilder_host_*`): the pack's signature and compatibility gate, the slots under
/// `Documents/engine/hosts/<sha>/`, the history, the pins, the crash-marker state machine.  This file only builds the app's side of the
/// contract (the shader chain its stage 3 produces, its build, its platform) and the list of trusted publishers (`TrustedPublishers`, Keychain), calls
/// the core and decodes its JSON.  No key is pinned anywhere: a pack carries its publisher's key and the user decides whom to trust (first use).
///
/// The bundled host (`host-prebuilt.dylib` of the .app) is never a slot and is always the way back.
enum HostStore {
    struct Entry: Decodable, Identifiable {
        let id: String
        let bundled: Bool
        let title: String
        let label: String
        let engineBase: String
        let engineSeries: String
        let chain: String
        let platform: String
        let version: Int
        let created: String
        let installedAt: UInt64
        let size: Int64
        /// `active`, `confirmed`, `pending` or `rolled_back`
        let status: String
        let statusReason: String
        let pinned: Bool
        let abnormal: Int
        /// The publisher's full fingerprint (empty for the bundled host), the name the user gave it (empty once it is no longer trusted) and whether it still is.
        let publisher: String
        let publisherName: String
        let publisherTrusted: Bool
        let usable: Bool
        let disabledReason: String?
        let deletable: Bool

        var short: String { bundled ? "intégré" : String(id.prefix(8)) }
        var publisherShort: String {
            let h = publisher.replacingOccurrences(of: "ed25519:", with: "")
            return h.count >= 20 ? "ed25519:\(h.prefix(8))…\(h.suffix(8))" : publisher
        }
    }

    /// What a pack is, before anything is written (`ibuilder_host_assess`): the data of the question « Faire confiance à cet éditeur ? ».
    struct Assessment: Decodable {
        let publisher: String
        let publisherShort: String
        /// The full fingerprint in 8 groups of 8 hex, to compare by eye.
        let publisherGroups: String
        /// The publisher's public key (hex): what is added to the list on a yes.
        let publisherKey: String
        let trusted: Bool
        let trustedName: String
        /// How many OTHER publishers are already trusted (a stronger warning when > 0).
        let othersTrusted: Int
        /// The name of a trusted publisher whose fingerprint looks like this one without being it.
        let lookalike: String
        let sha: String
        let title: String
        let version: Int
        let created: String
        let label: String
        let engineBase: String
        let engineSeries: String
        let chain: String
        let platform: String
        let size: Int64
    }

    struct Rollback: Decodable {
        let at: UInt64
        let from: String
        let to: String
        /// `crash`, `incompatible`, `corrupt` or `untrusted`
        let kind: String
        let reason: String
    }

    struct Event: Decodable, Identifiable {
        let at: UInt64
        let text: String
        var id: String { "\(at)-\(text)" }
    }

    struct State: Decodable {
        let active: String
        let maxKept: Int
        let diskBytes: Int64
        /// How many publishers are trusted (the list itself is `TrustedPublishers`).
        let trustedCount: Int
        let appChain: String
        let lastRollback: Rollback?
        let entries: [Entry]
        let events: [Event]
    }

    // MARK: - The app's side of the contract

    private static var buildNumber: UInt64 {
        UInt64(Bundle.main.infoDictionary?["CFBundleVersion"] as? String ?? "") ?? 0
    }

    private static var bundledHost: String { "\(Bundle.main.bundlePath)/host-prebuilt.dylib" }

    private static func withApp<R>(_ body: (UnsafePointer<ibuilder_host_app>) -> R) -> R {
        FrameworkCheck.appShaderChain.withCString { chain in
            #if targetEnvironment(simulator)
            let platform: UInt32 = 1
            #else
            let platform: UInt32 = 0
            #endif
            var app = ibuilder_host_app(struct_size: UInt32(MemoryLayout<ibuilder_host_app>.size), platform: platform, build: buildNumber, chain: chain)
            return withUnsafePointer(to: &app) { body($0) }
        }
    }

    /// The trusted publishers' JSON as the Keychain holds it, or NULL (nobody is trusted: fail closed), passed to every core call that needs it.
    private static func withTrusted<R>(_ body: (UnsafePointer<CChar>?) -> R) -> R {
        if let json = TrustedPublishers.rawJSON { return json.withCString { body($0) } }
        return body(nil)
    }

    /// `ibuilder_host_install` / `_activate` answer this when the publisher is not (or no longer) trusted: nothing was written.
    static let untrustedCode: Int32 = -9

    private static func text(_ call: (UnsafeMutablePointer<CChar>, Int32) -> Int32) -> (rc: Int32, text: String) {
        var buf = [CChar](repeating: 0, count: 64 * 1024)
        let rc = call(&buf, Int32(buf.count))
        return (rc, String(cString: buf))
    }

    private static var docs: String { Engine.documents.path }

    // MARK: - What a build and the shelf ask

    /// The host a build grafts the game onto (`host_dylib=` of the config).  The core re-checks the active OTA host (still compatible with
    /// this app, file present, hash unchanged) and falls back by itself, recording why; the bundled host otherwise.
    static func resolveHostPath() -> String {
        let r = withApp { app in
            withTrusted { t in bundledHost.withCString { b in docs.withCString { d in text { ibuilder_host_resolve(d, app, t, b, $0, $1) } } } }
        }
        guard r.rc >= 0, !r.text.isEmpty else { return bundledHost }
        if r.text != bundledHost { RunJournal.app("moteur : \(r.text)") }
        return r.text
    }

    /// The framework identity: the app's own (`HyperBuild.plist`) with the active host folded in, so that built games are re-assembled when the
    /// host changes (a rollback must reach the games too: each one carries the host it was built with).
    static func frameworkId(base: String) -> String {
        let r = base.withCString { b in docs.withCString { d in text { ibuilder_host_framework_id(d, b, $0, $1) } } }
        return r.rc >= 0 && !r.text.isEmpty ? r.text : base
    }

    /// Whether the framework stamped `frameworkId` by the app `base` holds an engine the automatic rollback set aside.
    static func isRolledBack(frameworkId: String, base: String) -> Bool {
        ibuilder_host_is_rolled_back(docs, base, frameworkId) != 0
    }

    // MARK: - The card

    static func state() -> State? {
        let r = withApp { app in withTrusted { t in docs.withCString { d in text { ibuilder_host_state(d, app, t, $0, $1) } } } }
        guard r.rc >= 0, let data = r.text.data(using: .utf8) else { return nil }
        let dec = JSONDecoder()
        dec.keyDecodingStrategy = .convertFromSnakeCase
        return try? dec.decode(State.self, from: data)
    }

    /// What a pack is, WITHOUT writing anything: authentic (signed by the key it carries), compatible with this app, not already kept, and whose publisher
    /// (trusted or not).  A refused pack (bad signature, the old key-less IBHOST01 format, a chain that needs an app update...) gives its reason.  Reads the whole
    /// pack: not on the main thread.
    static func assess(pack: URL) -> (assessment: Assessment?, message: String) {
        let r = withApp { app in
            withTrusted { t in docs.withCString { d in pack.path.withCString { p in text { ibuilder_host_assess(d, app, t, p, $0, $1) } } } }
        }
        guard r.rc == 0 else {
            RunJournal.app("moteur : examen de \(pack.lastPathComponent) → refusé · \(r.text)")
            return (nil, r.text)
        }
        let dec = JSONDecoder()
        dec.keyDecodingStrategy = .convertFromSnakeCase
        guard let a = try? dec.decode(Assessment.self, from: Data(r.text.utf8)) else { return (nil, String(localized: "Le moteur n'a pas pu être examiné (réponse illisible).")) }
        return (a, "")
    }

    /// Verify, check against this app, require a trusted publisher, sign with the user's certificate (zsign, in process) and keep a `.ibhost`.  Slow (a signature):
    /// not on the main thread.  `untrusted`: the publisher is not trusted (ask first with `assess`); nothing was written.
    static func install(pack: URL, activate: Bool = true) -> (ok: Bool, untrusted: Bool, message: String) {
        let r = withApp { app in
            withTrusted { t in
                docs.withCString { d in pack.path.withCString { p in text { ibuilder_host_install(d, app, t, p, gameapp_sign, nil, activate ? 1 : 0, $0, $1) } } }
            }
        }
        RunJournal.app("moteur : installation de \(pack.lastPathComponent) → \(r.rc == 0 ? "ok" : "refusée") · \(r.text)")
        return (r.rc == 0, r.rc == untrustedCode, r.text)
    }

    static func activate(_ id: String) -> (ok: Bool, message: String) {
        let r = withApp { app in withTrusted { t in docs.withCString { d in id.withCString { i in text { ibuilder_host_activate(d, app, t, i, $0, $1) } } } } }
        RunJournal.app("moteur : \(id.prefix(8)) → \(r.rc == 0 ? "actif" : "refusé") · \(r.text)")
        return (r.rc == 0, r.text)
    }

    static func pin(_ id: String, _ on: Bool) -> Bool {
        docs.withCString { d in id.withCString { ibuilder_host_pin(d, $0, on ? 1 : 0) } } == 0
    }

    static func delete(_ id: String) -> (ok: Bool, message: String) {
        let r = docs.withCString { d in id.withCString { i in text { ibuilder_host_delete(d, i, $0, $1) } } }
        RunJournal.app("moteur : suppression de \(id.prefix(8)) → \(r.rc == 0 ? "ok" : "refusée") · \(r.text)")
        return (r.rc == 0, r.text)
    }

    static func setMaxKept(_ n: Int) {
        _ = docs.withCString { ibuilder_host_set_max_kept($0, Int32(n)) }
    }

    // MARK: - At launch

    /// Judges the boot the previous launch started (`Documents/engine/boot.marker`, written by the boot before the dlopen) with the verdict of
    /// `ibuilder_classify_previous_run_exit` (-1: none), then re-checks the active host.  Two abnormal ends in a row on a host that has never
    /// finished a game normally send the app back to the last confirmed host (or the bundled one): the card shows why.
    static func reconcileAtLaunch(code: Int32) {
        let r = withApp { app in withTrusted { t in docs.withCString { d in text { ibuilder_host_reconcile(d, app, t, code, $0, $1) } } } }
        switch r.rc {
        case 1: RunJournal.app("moteur : retour arrière automatique · \(r.text)")
        case 2: RunJournal.app("moteur : \(r.text)")
        default: break
        }
        _ = resolveHostPath()
    }
}
