import Foundation

/// `SlotGames/` is the game (or the few games) an IPA can carry already built: the packaging script
/// copies a built `Documents/games/<TitleID>/` folder — its `game.tsv`, `name.txt`, `icon.jpg` and
/// the `DmGameProbe.framework` the chain produced — into the bundle, and this installer hands it to
/// the app at launch.
///
/// The rule that makes that safe across a reinstall: the app keeps the same bundle id, so
/// `Documents/` survives an update.  A title id that is already in `Documents/games/` — with its
/// `save/` — is therefore never touched, whatever the new IPA carries.  A slot game is installed
/// only where nothing exists yet, and every install leaves one line in the run journal.
enum SlotGames {
    /// The folder the packaging script writes into the .app, next to `host-prebuilt.dylib` and `dm/`.
    static var bundleRoot: URL {
        Bundle.main.bundleURL.appendingPathComponent("SlotGames", isDirectory: true)
    }

    struct Installed {
        let id: String
        let name: String
        let framework: String   // what happened to the slot's DmGameProbe.framework
    }

    /// Copies every `SlotGames/<TitleID>/` whose title id is absent from `Documents/games/`.
    /// Returns the games actually installed this launch (empty when the slots were already there).
    @discardableResult
    static func install() -> [Installed] {
        let fm = FileManager.default
        guard let entries = try? fm.contentsOfDirectory(
            at: bundleRoot, includingPropertiesForKeys: [.isDirectoryKey], options: [.skipsHiddenFiles]),
            !entries.isEmpty
        else { return [] }

        try? fm.createDirectory(at: Engine.gamesDir, withIntermediateDirectories: true)
        var installed: [Installed] = []
        var kept = 0

        for slot in entries where isDirectory(slot) {
            let id = slot.lastPathComponent
            guard !id.hasPrefix(".") else { continue }

            let dest = Engine.gamesDir.appendingPathComponent(id, isDirectory: true)
            // Never overwrite: an existing title id keeps its files and its saves.  The packaging
            // verifier checks this guard statically (verify-ipa.sh, "slot games do not overwrite").
            guard !fm.fileExists(atPath: dest.path) else { kept += 1; continue }

            do {
                try install(slot, at: dest)
            } catch {
                RunJournal.app("slot : \(id) non installé (\(error.localizedDescription))")
                continue
            }
            let framework = adoptFramework(in: dest)
            let name = displayName(of: dest, fallback: id)
            installed.append(Installed(id: id, name: name, framework: framework))
            RunJournal.app("slot : \(name) (\(id)) installé depuis le bundle · \(framework)")
        }

        if installed.isEmpty, kept > 0 {
            RunJournal.app("slot : \(kept) jeu\(kept > 1 ? "x" : "") déjà présent\(kept > 1 ? "s" : "") dans games, rien copié")
        }
        return installed
    }

    /// A game directory carried by the bundle.  Always a copy: on a device the .app is read-only,
    /// and on the simulator a rename would mutate the signed bundle (measured: the slot folder
    /// disappeared from the installed .app, and a second launch had nothing left to install).
    /// The copy also keeps the slot in the bundle for the next reinstall.
    private static func install(_ slot: URL, at dest: URL) throws {
        try FileManager.default.copyItem(at: slot, to: dest)
    }

    /// `Documents/DmGameProbe.framework` is the one framework the boot opens.  A slot game brings
    /// its own; it is moved there only when no framework is installed yet, so a build already on
    /// the device keeps its own.
    private static func adoptFramework(in gameDir: URL) -> String {
        let fm = FileManager.default
        let source = gameDir.appendingPathComponent("DmGameProbe.framework", isDirectory: true)
        guard fm.fileExists(atPath: source.path) else {
            return "sans framework (listé, pas encore jouable)"
        }
        let target = Engine.documents.appendingPathComponent("DmGameProbe.framework", isDirectory: true)
        guard !fm.fileExists(atPath: target.path) else {
            return "framework laissé dans le dossier (DmGameProbe.framework déjà installé)"
        }
        do {
            do {
                try fm.moveItem(at: source, to: target)
            } catch {
                try fm.copyItem(at: source, to: target)
            }
            return "framework installé"
        } catch {
            return "framework non installé (\(error.localizedDescription))"
        }
    }

    private static func displayName(of dir: URL, fallback id: String) -> String {
        let name = (try? String(contentsOf: dir.appendingPathComponent("name.txt"), encoding: .utf8))?
            .trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return name.isEmpty ? id.uppercased() : name
    }

    private static func isDirectory(_ url: URL) -> Bool {
        (try? url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) ?? false
    }
}
