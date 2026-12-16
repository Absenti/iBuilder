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

        var freshValue: String {
            !stampId.isEmpty && stampId == appId ? String(localized: "moteur à jour (\(short(appId)))") : String(localized: "à jour")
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

    /// `ok <chain>` / `ok` / `no <reason>`; anything else is a refusal that says what came back.
    /// The shader chain this app's stage 3 builds (`HyperBuild.plist` `shader_chain`; empty when it does not say).  A game of a previous engine whose library is of another
    /// chain cannot be re-assembled onto this engine (the library would not be this host's): only a rebuild moves it.
    static var appShaderChain: String {
        guard let url = Bundle.main.url(forResource: "HyperBuild", withExtension: "plist"),
              let d = NSDictionary(contentsOf: url) as? [String: String]
        else { return "" }
        return d["shader_chain"] ?? ""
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
    static func exportOnly(titleID: String) -> Bool {
        let tid = titleID.uppercased()
        let stamp: URL
        if BuildSlots.isActive(tid) {
            stamp = stampURL
        } else if BuildSlots.hasSlot(tid) {
            stamp = BuildSlots.slotDir(tid).appendingPathComponent("gameapp.framework")
        } else {
            return false
        }
        return isExportOnly(try? String(contentsOf: stamp, encoding: .utf8))
    }

    /// Strips `signature=adhoc-export` from a `gameapp.framework` stamp after a successful in-place
    /// re-sign, preserving every other line (`app_build`, `framework_id`, `shader_chain`, etc.) verbatim.
    static func removingExportOnlySignature(_ text: String) -> String {
        var kept: [Substring] = []
        for raw in text.split(separator: "\n", omittingEmptySubsequences: false) {
            let line = raw.trimmingCharacters(in: .whitespaces)
            if let eq = line.firstIndex(of: "="), eq != line.startIndex,
               line[..<eq].trimmingCharacters(in: .whitespaces) == "signature",
               line[line.index(after: eq)...].trimmingCharacters(in: .whitespaces) == "adhoc-export" {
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
            return String(localized: "Ce build est signé ad hoc (export seulement) : il ne peut pas se lancer ici tel quel. Touche « Re-signer avec le .p12 » ci-dessous pour le signer avec ton certificat sans tout reconstruire.")
        }
        return String(localized: "Ce build est signé ad hoc (aucun certificat .p12 importé) : il sert seulement à l'export et ne peut pas se lancer ici. Importe ton certificat .p12 ci-dessous, puis re-signe le jeu sans tout reconstruire.")
    }

    static func parsePreviousEngine(_ out: String) -> PreviousEngine {
        if out == "ok" { return PreviousEngine(bootable: true, chain: "", reason: "") }
        if out.hasPrefix("ok ") { return PreviousEngine(bootable: true, chain: String(out.dropFirst(3)), reason: "") }
        return PreviousEngine(bootable: false, chain: "", reason: out.hasPrefix("no ") ? String(out.dropFirst(3)) : out)
    }

    /// The identity `scripts/bundle-data.sh` wrote into the bundle (`HyperBuild.plist`), the one the chain is told too
    /// (`ChainRunner.writeConfig`): `dev` for both when there is none, so a development build matches its own stamps.
    static var appIdentity: (build: String, frameworkId: String) {
        guard let url = Bundle.main.url(forResource: "HyperBuild", withExtension: "plist"),
              let d = NSDictionary(contentsOf: url) as? [String: String]
        else { return ("dev", "dev") }
        // the active engine host is part of the identity (docs/HOST-OTA.md): the bundled one leaves the id as it is
        return (d["app_build"] ?? "dev", HostStore.frameworkId(base: d["framework_id"] ?? "dev"))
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
