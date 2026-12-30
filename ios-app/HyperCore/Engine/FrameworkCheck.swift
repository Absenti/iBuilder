import Foundation

/// Can the framework on disk be played as it is, or does an app update ask for a rebuild?  The reference app's
/// `ClassifyFramework` (patch 0099), through the core's `ibuilder_classify_framework_id`: the chain stamps
/// `Documents/gameapp.framework` with the app build and the FRAMEWORK ID of the app that made the framework (a hash of
/// only what shapes a built framework: the host, the stage crates, the tables, the shader chain; `scripts/lib-hash.sh`).
/// Both sides name a framework id: equal means fresh, whatever the app build; a stamp from before framework ids falls
/// back to the build ids.  A fresh game is not rebuilt (the shelf offers « Jouer »); a stale one says why and offers the
/// build, unless it can boot with the engine it holds (`previousEngine`: « Jouer », with the note that says so).  The boot
/// applies the same rule (`boot_only`): a stale framework it refuses is never offered to play.
enum FrameworkCheck {
    enum State { case none, fresh, stale }

    struct Facts {
        var state: State
        var stampBuild = ""
        var stampId = ""
        var appBuild = ""
        var appId = ""

        private func short(_ s: String) -> String { String(s.prefix(8)) }

        /// Why a stale game must be rebuilt (the shelf shows it where « Pas construit » would be).
        var staleReason: String {
            if stampBuild.isEmpty && stampId.isEmpty { return String(localized: "construit avant le suivi des versions : à reconstruire") }
            if !stampId.isEmpty && !appId.isEmpty {
                return String(localized: "construit par un autre moteur (\(short(stampId)), cette version : \(short(appId))) : à reconstruire")
            }
            return String(localized: "construit par une version plus ancienne de l'app : à reconstruire")
        }

        /// Why a fresh game is not rebuilt (the game sheet shows it).
        var freshNote: String {
            if !stampId.isEmpty && stampId == appId {
                return String(localized: "Le moteur de ce build (\(short(appId))) est celui de cette version de l'app : une mise à jour de l'app qui ne le change pas ne demande pas de reconstruire.")
            }
            return String(localized: "Ce build a été fait par cette version de l'app : rien à reconstruire.")
        }

        /// Why a game built by an earlier engine still shows « Jouer » (`FrameworkCheck.previousEngine`): it boots with the engine it holds.
        var previousEngineNote: String {
            let built = short(stampId.isEmpty ? stampBuild : stampId)
            return String(localized: "Construit par un moteur précédent (\(built)) : il se lance tel quel avec ce moteur, sans reconstruction. « Reconstruire » le passe au moteur de cette version (\(short(appId))).")
        }
    }

    static var stampURL: URL { Engine.documents.appendingPathComponent("gameapp.framework") }

    /// « Lancer avec le moteur d'origine »: a STALE framework that can boot with the engine it holds (`ibuilder_framework_previous_engine`, the rule the boot itself applies:
    /// ibuilder-pipeline previous_engine.rs): its stamp names its engine, the app/host interface is this app's, and its game's shader library of that engine's chain is still there.
    struct PreviousEngine: Equatable {
        var bootable: Bool
        /// the chain of its library (empty: the game needs none)
        var chain: String
        /// why not, in French, when it is not bootable
        var reason: String
    }

    /// The verdict for the framework stamped at `stampFile`, of the game `titleID` whose flags are `flags` (they choose its shader pack folder).
    static func previousEngine(stampAt stampFile: URL, titleID: String, flags: UInt32) -> PreviousEngine {
        let text = try? String(contentsOf: stampFile, encoding: .utf8)
        // set aside because it crashed: a game that went on with it would crash at each « Jouer »
        if HostStore.isRolledBack(frameworkId: parse(text).id, base: bundleIdentity.frameworkId) {
            return PreviousEngine(bootable: false, chain: "", reason: "son moteur a été écarté par le retour arrière automatique")
        }
        let pack = Engine.documents.appendingPathComponent("shaders")
            .appendingPathComponent(Engine.cacheDir(word: flags))
            .appendingPathComponent(titleID.uppercased())
        let out = Engine.text { buf, cap in
            pack.path.withCString { p in
                guard let text else { return ibuilder_framework_previous_engine(nil, p, buf, cap) }
                return text.withCString { ibuilder_framework_previous_engine($0, p, buf, cap) }
            }
        }
        return parsePreviousEngine(out)
    }

    /// The shader chain this app's stage 3 builds (`HyperBuild.plist` `shader_chain`; empty when it does not say).  A game of a previous engine whose library is of another
    /// chain cannot be re-assembled onto this engine (the library would not be this host's): only a rebuild moves it.
    nonisolated static var appShaderChain: String {
        guard let url = Bundle.main.url(forResource: "HyperBuild", withExtension: "plist"),
              let d = NSDictionary(contentsOf: url) as? [String: String]
        else { return "" }
        return d["shader_chain"] ?? ""
    }

    /// The built game's library is of another shader chain only (built by an older app): this app's engine put into it would refuse that library, and with the game's code gone the start cannot
    /// make another.  Such a game goes on with its own engine until it is rebuilt.  The core refuses the re-assembly too (`shaderpack::library_of_another_chain`).
    nonisolated static func libraryOfAnotherChain(titleID: String, flags: UInt32, chain: String) -> Bool {
        let pack = Engine.documents.appendingPathComponent("shaders").appendingPathComponent(Engine.cacheDir(word: flags)).appendingPathComponent(titleID.uppercased())
        return BatchReassemblePlanner.otherChainOnly(names: (try? FileManager.default.contentsOfDirectory(atPath: pack.path)) ?? [], chain: chain)
    }

    /// The engine the built game `titleID` boots with, as the shader preparation must name it (its library's chain, the framework id its `prepare.tsv` is stamped with):
    /// this app's, or, for a game of a previous engine the boot accepts, the one its framework holds (review of 16f4fa1: the preparation named this app's, so it found
    /// no library of a game of another chain, and re-prepared one of the same chain whose engine had not changed).
    static func bootEngine(titleID: String, flags: UInt32) -> (chain: String, frameworkId: String) {
        let app = (chain: appShaderChain, frameworkId: appIdentity.frameworkId)
        let tid = titleID.uppercased()
        let stamp: URL
        if BuildSlots.isActive(tid) {
            stamp = stampURL
        } else if BuildSlots.hasSlot(tid) {
            stamp = BuildSlots.slotDir(tid).appendingPathComponent("gameapp.framework")
        } else {
            return app
        }
        let f = facts(stampAt: stamp, frameworkPresent: true)
        guard f.state == .stale else { return app }
        let prev = previousEngine(stampAt: stamp, titleID: tid, flags: flags)
        guard prev.bootable else { return app }
        let id = f.stampId.isEmpty ? f.stampBuild : f.stampId
        return (prev.chain.isEmpty ? app.chain : prev.chain, id.isEmpty ? app.frameworkId : id)
    }

    /// What « Jouer » does first with the framework of the built game `titleID` on this iOS (`OldFrameworkLogic`): the active one in Documents, else its slot's.
    @MainActor static func launchStep(titleID: String, flags: UInt32) -> OldFrameworkLogic.Step {
        let os = ProcessInfo.processInfo.operatingSystemVersion.majorVersion
        guard os < 27, !ExportedGame.isPlayer else { return .play }
        let tid = titleID.uppercased()
        let root = BuildSlots.isActive(tid) ? Engine.documents : BuildSlots.slotDir(tid)
        let loads = ibuilder_framework_loads_on_ios26(root.appendingPathComponent("DmGameProbe.framework/DmGameProbe").path)
        guard loads == 0 else { return .play }
        let stampFile = root.appendingPathComponent("gameapp.framework")
        let previous = previousEngine(stampAt: stampFile, titleID: tid, flags: flags)
        let chain = OldFrameworkLogic.stampedChain((try? String(contentsOf: stampFile, encoding: .utf8)) ?? "")
        #if targetEnvironment(simulator)
        let canSign = true   // it loads an ad hoc signature
        #else
        let canSign = CertTeamCheck.playInApp(health: CertProfileCheck.health, relaxedEnv: String(cString: gameapp_relaxed_signing_env())).can != false
        #endif
        return OldFrameworkLogic.step(osMajor: os, loads: loads, sameChain: previous.bootable && !chain.isEmpty && chain == appShaderChain, canSign: canSign)
    }

    /// The stamp says stage 4b signed the framework ad hoc, for export only (`signature=adhoc-export`: no .p12 imported at build time, ibuilder-pipeline
    /// markers.rs).  The boot refuses such a framework (boot.rs, `framework_is_export_only`), so « Jouer » says why instead of a launch that never starts.
    static func isExportOnly(_ text: String?) -> Bool {
        for raw in (text ?? "").split(separator: "\n") {
            let line = raw.trimmingCharacters(in: .whitespaces)
            guard let eq = line.firstIndex(of: "="), eq != line.startIndex else { continue }
            if line[..<eq].trimmingCharacters(in: .whitespaces) == "signature" {
                return line[line.index(after: eq)...].trimmingCharacters(in: .whitespaces) == "adhoc-export"
            }
        }
        return false
    }

    /// The framework of the built game `titleID` (the active one in Documents, else its slot) is signed ad hoc for export only.
    static func exportOnly(titleID: String) -> Bool { isExportOnly(stampText(of: titleID)) }

    private static func stampText(of titleID: String) -> String? {
        let tid = titleID.uppercased()
        let stamp: URL
        if BuildSlots.isActive(tid) {
            stamp = stampURL
        } else if BuildSlots.hasSlot(tid) {
            stamp = BuildSlots.slotDir(tid).appendingPathComponent("gameapp.framework")
        } else {
            return nil
        }
        return try? String(contentsOf: stamp, encoding: .utf8)
    }

    /// The game was signed under JIT and this launch has none: the boot refuses it (boot.rs, `jit_boot_refusal`), so « Jouer » says what it needs.
    static func needsJIT(titleID: String) -> Bool {
        #if targetEnvironment(simulator)
        return false   // it loads an ad hoc signature
        #else
        return BuiltStateLogic.refusedWithoutJIT(stamp: stampText(of: titleID), relaxedEnv: String(cString: gameapp_relaxed_signing_env()))
        #endif
    }

    static func needsJITReason(hasIdentity: Bool) -> String {
        if hasIdentity {
            return String(localized: "Ce jeu a été signé avec le JIT. Relance avec le JIT actif, ou touche « Re-signer le jeu » sur sa fiche pour le signer avec ton certificat .p12.")
        }
        return String(localized: "Ce jeu a été signé avec le JIT. Relance avec le JIT actif, ou importe ton .p12 puis touche « Re-signer le jeu (nouveau .p12) » sur sa fiche.")
    }

    /// Strips `signature=adhoc-export` and `signature=adhoc-relaxed:jit` from a `gameapp.framework` stamp after a successful in-place
    /// re-sign (with the player's certificate: the boot refused a game built under JIT for ever, whatever signed it since), preserving every other line (`app_build`, `framework_id`, `shader_chain`, etc.) verbatim.
    static func removingAdHocSignature(_ text: String) -> String {
        var kept: [Substring] = []
        for raw in text.split(separator: "\n", omittingEmptySubsequences: false) {
            let line = raw.trimmingCharacters(in: .whitespaces)
            if let eq = line.firstIndex(of: "="), eq != line.startIndex,
               line[..<eq].trimmingCharacters(in: .whitespaces) == "signature",
               ["adhoc-export", "adhoc-relaxed:jit"].contains(line[line.index(after: eq)...].trimmingCharacters(in: .whitespaces)) {
                continue
            }
            kept.append(raw)
        }
        return kept.joined(separator: "\n")
    }

    static var exportOnlyReason: String {
        exportOnlyReason(hasIdentity: false)
    }

    static func exportOnlyReason(hasIdentity: Bool) -> String {
        if hasIdentity {
            return String(localized: "Ce build est signé ad hoc (export seulement) : il ne peut pas se lancer ici tel quel. Ouvre sa fiche et touche « Re-signer avec le .p12 » pour le signer sans tout reconstruire.")
        }
        return String(localized: "Ce build est signé ad hoc (aucun .p12 importé) : il sert seulement à l'export. Ouvre sa fiche pour importer ton .p12, puis re-signe le jeu sans tout reconstruire.")
    }

    /// `ok <chain>` / `ok` / `no <reason>`; anything else is a refusal that says what came back.
    static func parsePreviousEngine(_ out: String) -> PreviousEngine {
        if out == "ok" { return PreviousEngine(bootable: true, chain: "", reason: "") }
        if out.hasPrefix("ok ") { return PreviousEngine(bootable: true, chain: String(out.dropFirst(3)), reason: "") }
        return PreviousEngine(bootable: false, chain: "", reason: out.hasPrefix("no ") ? String(out.dropFirst(3)) : out)
    }

    /// The identity `scripts/bundle-data.sh` wrote into the bundle (`HyperBuild.plist`), the one the chain is told too
    /// (`ChainRunner.writeConfig`): `dev` for both when there is none, so a development build matches its own stamps.
    private static var bundleIdentity: (build: String, frameworkId: String) {
        guard let url = Bundle.main.url(forResource: "HyperBuild", withExtension: "plist"),
              let d = NSDictionary(contentsOf: url) as? [String: String]
        else { return ("dev", "dev") }
        return (d["app_build"] ?? "dev", d["framework_id"] ?? "dev")
    }

    /// The same with the active engine host folded in (docs/HOST-OTA.md): the bundled one leaves the id as it is.
    static var appIdentity: (build: String, frameworkId: String) {
        let me = bundleIdentity
        return (me.build, HostStore.frameworkId(base: me.frameworkId))
    }

    static func parse(_ text: String?) -> (build: String, id: String) {
        var build = "", id = ""
        for raw in (text ?? "").split(separator: "\n") {
            let line = raw.trimmingCharacters(in: .whitespaces)
            guard let eq = line.firstIndex(of: "="), eq != line.startIndex else { continue }
            let key = line[..<eq].trimmingCharacters(in: .whitespaces), value = line[line.index(after: eq)...].trimmingCharacters(in: .whitespaces)
            if key == "app_build" { build = value } else if key == "framework_id" { id = value }
        }
        return (build, id)
    }

    /// The state of the framework in `Documents/DmGameProbe.framework`.
    static func current() -> Facts {
        facts(stampAt: stampURL, frameworkPresent: FileManager.default.fileExists(atPath: Engine.documents.appendingPathComponent("DmGameProbe.framework/DmGameProbe").path))
    }

    /// The same for a framework kept elsewhere (a game's slot): its stamp, and whether the framework is there.
    static func facts(stampAt stampFile: URL, frameworkPresent onDisk: Bool) -> Facts {
        let me = appIdentity
        let text = try? String(contentsOf: stampFile, encoding: .utf8)
        let stamp = parse(text)
        let rc: Int32 = (text ?? "").withCString { s in
            me.build.withCString { b in me.frameworkId.withCString { f in
                ibuilder_classify_framework_id(onDisk ? 1 : 0, text == nil ? nil : s, b, f)
            } }
        }
        let state: State = rc == 1 ? .fresh : rc == 2 ? .stale : .none
        return Facts(state: state, stampBuild: stamp.build, stampId: stamp.id, appBuild: me.build, appId: me.frameworkId)
    }
}
