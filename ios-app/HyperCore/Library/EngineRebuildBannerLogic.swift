import Foundation

/// The banner at the top of the game page when the game was built by an older engine than this app's.  Pure: in the logic tests.
///
/// WHY.  After an app update that changes the engine (v1.5.4, 2026-12-08), a game built before only said so in the library's state word
/// (« À reconstruire ») or in the « Moteur du build » row at the bottom of the « Mods & Fichiers » tab: on the game page itself nothing said
/// why « Jouer » had become « Build », nor that a game still playable with its own engine would get the new fixes only once rebuilt.
/// The banner sits above the tabs (every tab shows it) with its one action, « Reconstruire ».
enum EngineRebuildBannerLogic {
    enum Kind: Equatable {
        /// the boot refuses this build (`ShelfItem.staleReason`): a rebuild is the only way to play
        case mustRebuild
        /// built by an earlier engine that still boots it (`ShelfItem.previousEngineNote`): it plays, a rebuild brings the new engine
        case olderEngine
    }

    struct Banner: Equatable {
        var kind: Kind
        var title: String
        var detail: String
        /// the technical reason, shown small under the detail (the stale reason or the previous-engine note), nil when there is none
        var reason: String?
    }

    static var refusedText: String { String(localized: "Ce jeu a été construit avec un moteur plus ancien que celui de l'app. Reconstruis-le pour pouvoir y jouer.") }

    /// The banner for a game, or nil.  `busy`: the game is being built or its build is paused (the build CTA already says so).
    /// `isPlayer`: an exported single-game app, which cannot rebuild.
    /// `launch`: what the next « Jouer » does with the engine the game holds (`OldFrameworkLogic`).
    static func banner(staleReason: String?, previousEngineNote: String?, launch: OldFrameworkLogic.Step = .play, busy: Bool, isPlayer: Bool) -> Banner? {
        guard !busy, !isPlayer else { return nil }
        if let reason = clean(staleReason) {
            return Banner(kind: .mustRebuild,
                          title: String(localized: "Ancien moteur : à reconstruire"),
                          detail: refusedText,
                          reason: reason)
        }
        if let note = clean(previousEngineNote) {
            return Banner(kind: .olderEngine,
                          title: String(localized: "Ancien moteur"),
                          detail: launch == .reassemble ? String(localized: "Sous iOS 26, ce jeu peut planter au lancement avec son moteur d'origine : iBuilderNX le passera au nouveau moteur quand tu toucheras « Jouer ».")
                              : launch == .atRisk ? String(localized: "Sous iOS 26, ce jeu peut planter au lancement avec son moteur d'origine : reconstruis-le.")
                              : String(localized: "Ce jeu se lance encore avec son moteur d'origine. Reconstruis-le pour profiter des corrections du nouveau moteur."),
                          reason: note)
        }
        return nil
    }

    /// Why « Build » / « Reconstruire » cannot start: the game's file (.xci, .nsp…) is neither imported nor on a NAS source any more.  nil when it is there.
    /// WHY.  Without it the buttons were only greyed (or, for « Build », did nothing at all) and nothing on screen said why.
    static func sourceMissing(hasSource: Bool) -> String? {
        hasSource ? nil : String(localized: "Le fichier du jeu (.xci, .nsp…) n'est plus dans l'app ni sur la NAS : impossible de le reconstruire. Réimporte-le pour pouvoir le reconstruire ; tes sauvegardes ne sont pas touchées.")
    }

    /// Why « Build » / « Reconstruire » is greyed, shown under the button; nil when it can start.  `keysNeeded`: false for a .nup (no prod.keys
    /// needed); `deviceBlockReason`: `DeviceCompat.blockReason`.  The device first (nothing else helps then), then the file, then the keys.
    /// WHY.  The button was greyed for missing keys or an unsupported device and nothing on the game page said so (only the library's banners).
    static func buildBlockedReason(hasSource: Bool, keysNeeded: Bool, keysPresent: Bool, deviceBlockReason: String?) -> String? {
        if let device = clean(deviceBlockReason) { return device }
        if let missing = sourceMissing(hasSource: hasSource) { return missing }
        if keysNeeded && !keysPresent { return String(localized: "prod.keys manquant — importe-le") }
        return nil
    }

    /// Why « Réassembler le moteur » is not offered: the game's shaders are of another shader chain than this app's, which the engine refuses;
    /// re-assembling keeps the shaders, so only a full rebuild (which needs the game's file) moves this game.
    static func reassembleRefused(otherChain: Bool) -> String? {
        otherChain ? String(localized: "Impossible ici : les shaders de ce jeu viennent d'une ancienne chaîne, que le moteur actif refuse. Seule une reconstruction complète (avec le fichier du jeu) le met à jour.") : nil
    }

    /// The title read by VoiceOver, with the detail: one element, then the button.
    static func accessibilityText(_ b: Banner) -> String { b.title + ". " + b.detail }

    private static func clean(_ s: String?) -> String? {
        guard let t = s?.trimmingCharacters(in: .whitespacesAndNewlines), !t.isEmpty else { return nil }
        return t
    }
}

/// A game built before December 24, 2026 on iOS 26.  Pure: in the logic tests.
///
/// WHY.  The dyld of iOS 26 reads a field of the game's framework before it maps it, at an address that is past the end of the file in every framework assembled until then: the launch dies inside
/// `dlopen`, or not, according to what lies there (Pokémon Legends: Arceus, Sonic Mania, Kirby, Super Mario RPG, Windjammers 2; `crates/ibuilder-macho`, IMAGE_INFO_SEGMENT).  A new build has the
/// fix, but a game of an earlier engine starts as it is (`FrameworkCheck.previousEngine`).  So its engine is assembled again first, by itself: a second or two, nothing else is redone.
enum OldFrameworkLogic {
    enum Step { case play, reassemble, atRisk }

    /// The chain the build wrote in the framework's stamp ("": a stamp from before the line existed).
    static func stampedChain(_ stamp: String) -> String {
        stamp.split(separator: "\n").first { $0.hasPrefix("shader_chain=") }.map { String($0.dropFirst("shader_chain=".count)).trimmingCharacters(in: .whitespaces) } ?? ""
    }

    /// `loads`: `ibuilder_framework_loads_on_ios26`; only a certain 0 changes anything.  `sameChain`: the game was built for this app's shader chain (0.2.7: the engine asks for it, and the game's
    /// rewritten code is what this app would write; 0.2.6 and before had another chain and another rewriter, and their games are rebuilt instead).  `canSign`: a framework
    /// signed now starts here; without it (the certificate was removed since the build) the re-assembly would leave the game for export only.
    static func step(osMajor: Int, loads: Int32, sameChain: Bool, canSign: Bool) -> Step {
        guard osMajor < 27, loads == 0 else { return .play }
        return sameChain && canSign ? .reassemble : .atRisk
    }

    /// Whether the game's library is stored compressed on this device: its image is smaller than the plain one it stands for (`lib_plain_bytes` in `pack.txt`; not `lib_pack`, which a pack that
    /// came from another device keeps with a plain image).  `size`: the bytes of a file of the pack, by its name.
    static func isPacked(_ packText: String?, size: (String) -> Int64?) -> Bool {
        func row(_ key: String) -> String? { (packText ?? "").split(separator: "\n").first { $0.hasPrefix(key + "\t") }.map { String($0.dropFirst(key.count + 1)) } }
        guard let chain = row("chain"), let plain = row("lib_plain_bytes").flatMap({ Int64($0) }), let here = size("b-\(chain).img") else { return false }
        return here < plain
    }

    /// What an engine that reads a compressed library exports (engine-patches-next/0790).
    static let packReader = "_dm_lib_pack_version"

    /// Whether the Mach-O file at `url` exports `symbol`; nil when it cannot be told.  A game's framework is hundreds of MB: only its load commands and its export trie are read.
    static func exports(_ symbol: String, fileAt url: URL) -> Bool? {
        guard let f = try? FileHandle(forReadingFrom: url) else { return nil }
        defer { try? f.close() }
        func read(_ at: UInt64, _ n: Int) -> [UInt8]? {
            guard n > 0, (try? f.seek(toOffset: at)) != nil, let d = try? f.read(upToCount: n), d.count == n else { return nil }
            return [UInt8](d)
        }
        func u32(_ b: [UInt8], _ at: Int) -> Int? {
            at >= 0 && at + 4 <= b.count ? Int(b[at]) | Int(b[at + 1]) << 8 | Int(b[at + 2]) << 16 | Int(b[at + 3]) << 24 : nil
        }
        guard let head = read(0, 32), u32(head, 0) == 0xFEED_FACF, let count = u32(head, 16), let size = u32(head, 20), size <= 1 << 20, let cmds = read(32, size) else { return nil }
        var at = 0
        for _ in 0..<count {
            guard let cmd = u32(cmds, at), let n = u32(cmds, at + 4), n >= 8 else { return nil }
            // LC_DYLD_EXPORTS_TRIE, else the trie of LC_DYLD_INFO(_ONLY)
            let field = cmd == 0x8000_0033 ? 8 : cmd == 0x22 || cmd == 0x8000_0022 ? 40 : nil
            if let field, let from = u32(cmds, at + field), let length = u32(cmds, at + field + 4), length > 0 {
                guard length <= 64 << 20, let trie = read(UInt64(from), length) else { return nil }
                return holds(trie, Array(symbol.utf8))
            }
            at += n
        }
        return nil
    }

    /// dyld's export trie: each node says how long its own data is (0: no symbol ends here), then its edges, a piece of name and the node it leads to.
    private static func holds(_ trie: [UInt8], _ name: [UInt8]) -> Bool? {
        func uleb(_ at: inout Int) -> Int? {
            var out = 0, shift = 0
            while at < trie.count, shift < 56 {
                let b = trie[at]
                at += 1
                out |= Int(b & 0x7F) << shift
                if b & 0x80 == 0 { return out }
                shift += 7
            }
            return nil
        }
        var node = 0, rest = name[...]
        for _ in 0...name.count {
            var at = node
            guard let own = uleb(&at) else { return nil }
            if rest.isEmpty { return own > 0 }
            guard own <= trie.count - at else { return nil }
            at += own
            guard at < trie.count else { return nil }
            let edges = Int(trie[at])
            at += 1
            var next: Int?
            for _ in 0..<edges {
                guard let end = trie[at...].firstIndex(of: 0) else { return nil }
                let piece = trie[at..<end]
                at = end + 1
                guard let to = uleb(&at), at <= trie.count else { return nil }
                if !piece.isEmpty, rest.starts(with: piece) { rest = rest.dropFirst(piece.count); next = to; break }
            }
            guard let next else { return false }
            guard next < trie.count else { return nil }
            node = next
        }
        return nil
    }
}

/// « Il manque des shaders »: what the build wrote in the library's `pack.txt` when it found far fewer shaders than the game is known to use (`too_few_shaders`, ibuilder-pipeline shaders.rs).
/// Pure: in the logic tests.  Said after the build, before the game starts and before an export (System/DrawNothing.swift): Alan Wake Remastered, built by 0.2.6 with 23 shaders for 444 known,
/// ran with a black screen and nothing had said why.
struct TooFewShaders: Equatable {
    var found: Int
    var known: Int

    init?(packText: String) {
        guard let row = packText.split(separator: "\n").first(where: { $0.hasPrefix("too_few_shaders\t") }) else { return nil }
        let n = row.dropFirst("too_few_shaders\t".count).split(separator: " ").compactMap { Int($0) }
        guard n.count == 2, n[0] > 0, n[1] > n[0] else { return nil }
        (found, known) = (n[0], n[1])
    }

    var shortText: String { String(localized: "Seulement \(found.formatted()) shaders trouvés, alors que ce jeu en utilise au moins \(known.formatted()) : une grande partie de l'image risque de manquer.") }
    static var title: String { String(localized: "Il manque des shaders à ce jeu") }
    var text: String { shortText + " " + String(localized: "iBuilderNX ne sait pas encore lire tous les fichiers de ce jeu. Les logs aideront à l'ajouter.") }
}

/// The game page's « Deux lancements » note for an NVN game that also draws through OpenGL (Naruto Storm 4: its menus, logo and button prompts).  Pure but
/// for `probe`, which reads the files; both in the logic tests.
///
/// WHY.  Such a game compiles its OpenGL shaders while it runs.  Stage 3 now makes the shader pack's `gl/` from the GLSL text of the game's `main` before
/// the first boot (crates/ibuilder-pipeline/src/glcapture.rs `from_game`), so the note stays hidden.  It shows only when that did not happen (a pack built
/// before, a `main` without the sources): then the first session captures them (`Documents/glcapture/<id>`) and the next boot translates them.  Until then
/// the game can stay on its first images or show its menus incomplete (Naruto Storm 4 EU, 2026-12-11: « bloqué aux premières images »).
enum GLCaptureNoticeLogic {
    enum Stage: Equatable {
        /// nothing captured yet: the next session is the one that records the shaders
        case firstLaunch
        /// shaders recorded, not translated yet: the next launch translates them
        case relaunch
    }

    struct Notice: Equatable {
        var stage: Stage
        var title: String
        var detail: String
    }

    /// `usesGLCapture`: the game's profile has `gl_capture.tsv`; `hasGLLibrary`: a shader pack of the game has `gl/gl_shaders.tsv`; `captured`: the
    /// recorded sources in `Documents/glcapture/<id>`.  nil for any other game, and once the library is there.
    static func notice(usesGLCapture: Bool, hasGLLibrary: Bool, captured: Int) -> Notice? {
        guard usesGLCapture, !hasGLLibrary else { return nil }
        if captured > 0 {
            return Notice(stage: .relaunch,
                          title: String(localized: "Relance le jeu une fois"),
                          detail: String(localized: "Les shaders OpenGL de ce jeu (menus, logo, invites de boutons) sont enregistrés. Au prochain lancement, ils sont traduits et l'interface s'affiche en entier."))
        }
        return Notice(stage: .firstLaunch,
                      title: String(localized: "Deux lancements nécessaires"),
                      detail: String(localized: "Au premier lancement, ce jeu enregistre ses shaders OpenGL (menus, logo, invites de boutons) : il peut rester sur les premières images ou afficher une interface incomplète. Quitte-le puis relance-le une fois : l'interface s'affiche ensuite normalement."))
    }

    /// The three facts of `notice` from the files: the profile in the places the pipeline looks (`tsv::game_table_sources`, plus `Documents/games/<id>`),
    /// the packs under `Documents/shaders/<profile>/<id>` (and the legacy `Documents/shaders/<id>`), the captures as `glcapture::captures` counts them.
    static func probe(titleID: String, documentsDir: URL, bundleDir: URL?) -> (usesGLCapture: Bool, hasGLLibrary: Bool, captured: Int) {
        let tid = titleID.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard !tid.isEmpty else { return (false, false, 0) }
        let fm = FileManager.default
        var tables = [documentsDir.appendingPathComponent("games/\(tid)"), documentsDir.appendingPathComponent("profile-derived/\(tid)")]
        if let bundleDir { tables.append(bundleDir.appendingPathComponent("dm/games/\(tid)")) }
        tables.append(documentsDir.appendingPathComponent("profiles-cache/\(tid)"))
        let uses = tables.contains { fm.fileExists(atPath: $0.appendingPathComponent("gl_capture.tsv").path) }
        guard uses else { return (false, false, 0) }
        let shaders = documentsDir.appendingPathComponent("shaders", isDirectory: true)
        var packs = [shaders.appendingPathComponent(tid)]
        for p in (try? fm.contentsOfDirectory(atPath: shaders.path)) ?? [] where !p.hasPrefix(".") {
            packs.append(shaders.appendingPathComponent(p).appendingPathComponent(tid))
        }
        let library = packs.contains { fm.fileExists(atPath: $0.appendingPathComponent("gl/gl_shaders.tsv").path) }
        let names = (try? fm.contentsOfDirectory(atPath: documentsDir.appendingPathComponent("glcapture/\(tid)").path)) ?? []
        let captured = names.filter { n in
            guard let dot = n.firstIndex(of: "."), dot != n.startIndex else { return false }
            let ext = n[n.index(after: dot)...]
            return (ext == "vert" || ext == "frag") && n[..<dot].allSatisfy(\.isHexDigit)
        }.count
        return (true, library, captured)
    }
}
