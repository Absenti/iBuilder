import SwiftUI
import UniformTypeIdentifiers

/// Packs de profils (`.ibota`, `crates/hc-ota`): game profiles (`Documents/games/<TitleID>/game.tsv`) in a signed pack, imported from Files.
///
/// THE TRUST MODEL is the engine's (docs/HOST-OTA.md): a pack is accepted only when a publisher the user trusts signed it, from THE SAME Keychain list
/// (`TrustedPublishers`, « éditeurs de confiance »), passed to the core at every call.  An `IBOTA001` pack carries no publisher key of its own, so it is
/// recognised by the key of a trusted publisher that has one (a publisher added by its fingerprint alone cannot be), and the public development key that
/// `hc-ota` used to pin is NOT accepted (its seed is in the README).  Nothing is trusted by default; an unknown signer gets the reason and a way to add the key
/// (Réglages › Avancé › Moteur › Ajouter une clé), never a « trust and install » shortcut: without a key in the pack there is no fingerprint to compare.
/// A pack is verified in full before anything is written, installed all or nothing, never over a newer profile, and never while a build or a game runs.
struct ProfilePacksCard: View {
    @EnvironmentObject private var chain: ChainRunner
    @State private var picking = false
    @State private var assessing: PackAssessment?
    @State private var installed: [InstalledPack] = []
    @State private var trustedCount = 0
    @State private var notice: String?
    @State private var addingKey = false
    @State private var busy = false
    /// the temporary `.ibota` copy held while `PackSheet` is up; removed on dismiss if not installed
    @State private var parkedPack: URL?
    /// the file currently being inspected in `PackSheet`
    @State private var currentPicked: URL?
    /// set ONLY when the user taps « Ajouter une clé… » inside `PackSheet` so dismissing `AddPublisherSheet` re-checks that pack (C2-G-5.2)
    @State private var retryAfterAddKey: URL?

    var body: some View {
        Theme.card(
            VStack(alignment: .leading, spacing: 10) {
                SectionHeader(title: "Packs de profils", caption: "hors ligne · signés")
                Text("Un pack .ibota apporte des profils de jeu (les tables que le build lit). Il n'est accepté que s'il est signé par un éditeur de confiance : la même liste que pour le moteur (Avancé › Moteur), le même principe que pour SSH. Rien n'est installé avant que tu aies vu ce qu'il fait.")
                    .font(.hyper(11)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                InfoRow(label: "Éditeurs de confiance", value: trustedCount == 0 ? String(localized: "aucun") : String(trustedCount), tint: trustedCount == 0 ? Theme.warn : Theme.ok)
                if let notice {
                    Text(notice).font(.hyper(11)).foregroundStyle(Theme.ok).fixedSize(horizontal: false, vertical: true)
                        .accessibilityIdentifier("packs-notice")
                }
                if installed.isEmpty {
                    Text("Aucun pack installé.").font(.hyper(11)).foregroundStyle(Theme.dim)
                } else {
                    ForEach(installed) { p in installedRow(p) }
                }
                HStack(spacing: 8) {
                    Button { picking = true } label: { pill("Importer un pack…") }
                        .disabled(busy)
                        .accessibilityIdentifier("packs-import")
                    Button { addingKey = true } label: { pill("Ajouter une clé…") }
                }
                .buttonStyle(.plain)
            })
        .safeFileImporter(isPresented: $picking, allowedContentTypes: [UTType(filenameExtension: "ibota") ?? .data, .data], allowsMultipleSelection: false) { result in
            guard case .success(let urls) = result, let url = urls.first else { return }
            assess(url)
        }
        .sheet(item: $assessing, onDismiss: {
            abandonParkedPack()
            if !addingKey { currentPicked = nil }
        }) { a in
            PackSheet(assessment: a, canInstall: !chain.running, onInstall: { install(a) }, onAddKey: {
                retryAfterAddKey = currentPicked
                assessing = nil
                addingKey = true
            }, onClose: {
                currentPicked = nil
                assessing = nil
            })
        }
        .sheet(isPresented: $addingKey, onDismiss: {
            reload()
            if let url = retryAfterAddKey {
                retryAfterAddKey = nil
                if assessing == nil, !busy { assess(url) }
            }
        }) { AddPublisherSheet() }
        .task {
            reload()
            // `-packsImport <file.ibota>` (a launch argument, for simulators whose file picker cannot be driven): the same path as the picker's answer
            let args = ProcessInfo.processInfo.arguments
            if let i = args.firstIndex(of: "-packsImport"), i + 1 < args.count { assess(URL(fileURLWithPath: args[i + 1])) }
        }
    }

    // MARK: Work

    private func reload() {
        trustedCount = TrustedPublishers.list().count
        installed = ProfilePacks.installed()
    }

    private func assess(_ url: URL) {
        abandonParkedPack()
        currentPicked = url
        busy = true
        notice = nil
        Task {
            let r = await ProfilePacks.assess(url)
            busy = false
            parkedPack = r.source
            assessing = r
        }
    }

    private func install(_ a: PackAssessment) {
        guard !chain.running else {
            notice = String(localized: "Un build ou un jeu tourne : installe le pack quand il est fini.")
            assessing = nil
            return
        }
        guard let url = a.source else { return }
        currentPicked = nil
        retryAfterAddKey = nil
        parkedPack = nil   // `ProfilePacks.install` deletes `url` in every case
        busy = true
        Task {
            let r = await ProfilePacks.install(url)
            busy = false
            assessing = nil
            notice = r.message
            reload()
        }
    }

    private func abandonParkedPack() {
        guard let tmp = parkedPack else { return }
        parkedPack = nil
        try? FileManager.default.removeItem(at: tmp)
    }

    private func installedRow(_ p: InstalledPack) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack {
                Text(p.title).font(.hyper(12, .semibold)).foregroundStyle(Theme.text).lineLimit(1)
                Text("révision \(p.version)").font(.hyper(10)).foregroundStyle(Theme.dim)
                Spacer(minLength: 6)
                Text(Saves.humanStamp.string(from: Date(timeIntervalSince1970: TimeInterval(p.installed)))).font(.hyper(10)).foregroundStyle(Theme.dim)
            }
            Text(verbatim: p.profiles.count == 1 ? String(localized: "1 profil · signé par \(p.publisherName)") : String(localized: "\(p.profiles.count) profils · signé par \(p.publisherName)"))
                .font(.hyper(10)).foregroundStyle(Theme.dim)
        }
        .padding(8).frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Color.white.opacity(0.04)))
    }

    private func pill(_ text: LocalizedStringKey) -> some View {
        Text(text).font(.hyper(11, .semibold))
            .padding(.horizontal, 10).padding(.vertical, 7)
            .background(Capsule().fill(Theme.panel))
            .overlay(Capsule().strokeBorder(Color.white.opacity(0.09)))
            .foregroundStyle(Theme.text)
    }
}

// MARK: - The core's answers

struct InstalledPack: Identifiable, Decodable {
    struct Profile: Decodable { let titleId: String; let version: Int; let displayVersion: String; let action: String }
    let title: String
    let version: Int
    let publisherName: String
    let publisher: String
    let installed: UInt64
    let profiles: [Profile]
    var id: String { publisher + "/" + title }
}

struct PackAssessment: Identifiable {
    struct Profile: Decodable, Identifiable {
        let titleId: String
        let version: Int
        let displayVersion: String
        let size: Int64
        let action: String        // create | replace | unchanged | refused
        let why: String?
        var id: String { titleId }
    }
    enum Outcome {
        case ok(title: String, version: Int, publisherName: String, publisherShort: String, profiles: [Profile], installable: Bool)
        /// nobody the user trusts signed it (or nobody is trusted yet)
        case untrusted(String)
        case refused(String)
    }
    let id = UUID()
    let name: String
    let source: URL?
    let outcome: Outcome
}

enum ProfilePacks {
    private struct Doc: Decodable {
        let title: String
        let version: Int
        let publisherName: String
        let publisherShort: String
        let profiles: [PackAssessment.Profile]
        let installable: Bool
    }
    private struct Registry: Decodable { let packs: [InstalledPack] }

    private static func decoder() -> JSONDecoder {
        let d = JSONDecoder()
        d.keyDecodingStrategy = .convertFromSnakeCase
        return d
    }

    static func installed() -> [InstalledPack] {
        let r = Engine.documents.path.withCString { d in CoreTextLogic.read { ibuilder_profiles_installed(d, $0, $1) } }
        guard r.rc >= 0, let data = r.text.data(using: .utf8) else { return [] }
        return (try? decoder().decode(Registry.self, from: data))?.packs ?? []
    }

    /// Maximum profile pack size accepted before copying to tmp (`hc_ota::MAX_BYTES`, C2-G-3.1).
    static let maxPackBytes: Int64 = 64 << 20

    /// Reads the pack where it is (a coordinated security scope is held for the call), verifies it against the trusted publishers and says what installing would do.
    static func assess(_ url: URL) async -> PackAssessment {
        let trusted = TrustedPublishers.rawJSON
        let docs = Engine.documents.path
        let name = url.lastPathComponent
        enum CopyOutcome { case ok(URL), tooBig(Int64), unreadable }
        // checked for size BEFORE copying into the temporary folder (C2-G-3.1)
        let copied: CopyOutcome = await Task.detached { () -> CopyOutcome in
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            let dest = FileManager.default.temporaryDirectory.appendingPathComponent("pack-\(UUID().uuidString).ibota")
            var err: NSError?
            var out: CopyOutcome = .unreadable
            NSFileCoordinator().coordinate(readingItemAt: url, options: [], error: &err) { u in
                let vals = try? u.resourceValues(forKeys: [.fileSizeKey, .isRegularFileKey])
                if vals?.isRegularFile == false { out = .unreadable; return }
                if let size = vals?.fileSize, Int64(size) > Self.maxPackBytes {
                    out = .tooBig(Int64(size))
                    return
                }
                if (try? FileManager.default.copyItem(at: u, to: dest)) != nil {
                    out = .ok(dest)
                }
            }
            return out
        }.value
        let local: URL
        switch copied {
        case .ok(let u): local = u
        case .tooBig(let bytes):
            return PackAssessment(name: name, source: nil, outcome: .refused(String(localized: "Ce fichier est trop gros pour un pack de profils (\(fileByteText(bytes)), maximum 64 Mo).")))
        case .unreadable:
            return PackAssessment(name: name, source: nil, outcome: .refused(String(localized: "Le fichier n'a pas pu être lu.")))
        }
        if (try? FileHandle(forReadingFrom: local).read(upToCount: 8)) == Data("IBRDRS01".utf8) {   // « Lecteurs de formats » has a button of the same name
            try? FileManager.default.removeItem(at: local)
            return PackAssessment(name: name, source: nil, outcome: .refused(String(localized: "C'est un pack de lecteurs de formats : importe-le dans « Lecteurs de formats », sur cette page.")))
        }
        let r = await Task.detached { () -> (Int32, String) in
            let r = (trusted ?? "").withCString { t in docs.withCString { d in local.path.withCString { p in CoreTextLogic.read { ibuilder_profiles_assess(d, t, p, $0, $1) } } } }
            return (r.rc, r.text)
        }.value
        switch r.0 {
        case Int32(IBUILDER_E_PACK_UNTRUSTED):
            try? FileManager.default.removeItem(at: local)
            return PackAssessment(name: name, source: nil, outcome: .untrusted(r.1))
        case ..<0:
            try? FileManager.default.removeItem(at: local)
            return PackAssessment(name: name, source: nil, outcome: .refused(r.1))
        default:
            guard let data = r.1.data(using: .utf8), let d = try? decoder().decode(Doc.self, from: data) else {
                try? FileManager.default.removeItem(at: local)
                return PackAssessment(name: name, source: nil, outcome: .refused(String(localized: "Réponse illisible du noyau.")))
            }
            return PackAssessment(name: name, source: local,
                                  outcome: .ok(title: d.title, version: d.version, publisherName: d.publisherName, publisherShort: d.publisherShort,
                                               profiles: d.profiles, installable: d.installable))
        }
    }

    /// Verifies again and installs the file `assess` copied; the copy goes in any case.
    static func install(_ local: URL) async -> (ok: Bool, message: String) {
        let trusted = TrustedPublishers.rawJSON
        let docs = Engine.documents.path
        let r = await Task.detached { () -> (Int32, String) in
            // made once, so room at once: it answers 0, not the length of the record
            let r = (trusted ?? "").withCString { t in docs.withCString { d in local.path.withCString { p in CoreTextLogic.read(first: 4 << 20, again: false) { ibuilder_profiles_install(d, t, p, $0, $1) } } } }
            return (r.rc, r.text)
        }.value
        try? FileManager.default.removeItem(at: local)
        guard r.0 == 0 else { return (false, r.1) }
        let n = (try? decoder().decode(InstalledPack.self, from: Data(r.1.utf8)))?.profiles.count ?? 0
        RunJournal.app("packs de profils : installé (\(n) profil(s))")
        return (true, n == 1 ? String(localized: "Pack installé : 1 profil. Le prochain build d'un de ces jeux le lit.") : String(localized: "Pack installé : \(n) profils. Le prochain build d'un de ces jeux le lit."))
    }
}

// MARK: - What the pack is

struct PackSheet: View {
    let assessment: PackAssessment
    let canInstall: Bool
    let onInstall: () -> Void
    let onAddKey: () -> Void
    let onClose: () -> Void

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    Text("Pack de profils").font(Theme.display(22, .bold)).foregroundStyle(Theme.text)
                    Spacer()
                    RoundIconButton(symbol: "xmark", size: 40, label: "Fermer") { onClose() }
                }
                Text(assessment.name).font(.system(size: 11, design: .monospaced)).foregroundStyle(Theme.dim)
                switch assessment.outcome {
                case .ok(let title, let version, let publisher, let short, let profiles, let installable):
                    box {
                        Text(title).font(.hyper(15, .semibold)).foregroundStyle(Theme.text)
                        Text(verbatim: profiles.count == 1 ? String(localized: "révision \(version) · 1 profil") : String(localized: "révision \(version) · \(profiles.count) profils")).font(.hyper(11)).foregroundStyle(Theme.muted)
                    }
                    box {
                        Label("Signé par un éditeur de confiance", systemImage: "checkmark.shield.fill").font(.hyper(12, .semibold)).foregroundStyle(Theme.ok)
                        Text(verbatim: "\(publisher) · \(short)").font(.system(size: 11, design: .monospaced)).foregroundStyle(Theme.text)
                        Text("Signature, sommes de contrôle et chemins vérifiés en entier : rien n'a été écrit.").font(.hyper(11)).foregroundStyle(Theme.muted)
                    }
                    VStack(spacing: 6) {
                        ForEach(profiles) { p in profileRow(p) }
                    }
                    if !installable {
                        Text("Ce pack ne s'installe pas : un profil déjà installé est plus récent, ou de la même révision au contenu différent. Rien n'est écrit, tout ou rien.")
                            .font(.hyper(12)).foregroundStyle(Theme.warn).fixedSize(horizontal: false, vertical: true)
                    } else if !canInstall {
                        Text("Un build ou un jeu tourne : installe le pack quand il est fini.").font(.hyper(12)).foregroundStyle(Theme.warn)
                    }
                    CapsuleButton(title: "Installer", symbol: "square.and.arrow.down", height: 48, font: 15, enabled: installable && canInstall) { onInstall() }
                        .accessibilityIdentifier("pack-install")
                    CapsuleButton(title: "Annuler", kind: .secondary, height: 48, font: 15) { onClose() }
                case .untrusted(let why):
                    box {
                        Label("Éditeur inconnu", systemImage: "exclamationmark.triangle.fill").font(.hyper(13, .semibold)).foregroundStyle(Theme.warn)
                        Text(why).font(.hyper(12)).foregroundStyle(Theme.text).fixedSize(horizontal: false, vertical: true)
                            .accessibilityIdentifier("pack-untrusted")
                    }
                    Text("Un pack de profils ne porte pas la clé de son éditeur : il est reconnu par la clé d'un éditeur que tu as ajouté. Demande à l'éditeur sa clé publique entière (`hc-ota-pack --print-pubkey`), compare-la par un autre canal, ajoute-la, puis réessaie. Rien n'est installé et aucune clé n'est approuvée sans toi.")
                        .font(.hyper(11)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                    CapsuleButton(title: "Ajouter une clé…", symbol: "key", height: 48, font: 15) { onAddKey() }
                    CapsuleButton(title: "Fermer", kind: .secondary, height: 48, font: 15) { onClose() }
                case .refused(let why):
                    box {
                        Label("Pack refusé", systemImage: "xmark.octagon.fill").font(.hyper(13, .semibold)).foregroundStyle(Theme.error)
                        Text(why).font(.hyper(12)).foregroundStyle(Theme.text).fixedSize(horizontal: false, vertical: true)
                            .accessibilityIdentifier("pack-refused")
                    }
                    CapsuleButton(title: "Fermer", kind: .secondary, height: 48, font: 15) { onClose() }
                }
            }
            .padding(Theme.inset)
        }
        .background(Theme.ground.ignoresSafeArea())
    }

    private func profileRow(_ p: PackAssessment.Profile) -> some View {
        let (label, tint): (String, Color) = switch p.action {
        case "create": (String(localized: "créer"), Theme.ok)
        case "replace": (String(localized: "remplacer"), Theme.accent)
        case "unchanged": (String(localized: "inchangé"), Theme.dim)
        default: (String(localized: "refusé"), Theme.error)
        }
        return VStack(alignment: .leading, spacing: 2) {
            HStack {
                Text(p.titleId).font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.text)
                Text("révision \(p.version) · \(p.displayVersion)").font(.hyper(10)).foregroundStyle(Theme.dim)
                Spacer(minLength: 6)
                Text(verbatim: label).font(.hyper(10, .semibold)).padding(.horizontal, 7).padding(.vertical, 2)
                    .background(Capsule().fill(tint.opacity(0.16))).foregroundStyle(tint)
            }
            if let why = p.why { Text(why).font(.hyper(10)).foregroundStyle(Theme.error).fixedSize(horizontal: false, vertical: true) }
        }
        .padding(8).frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Color.white.opacity(0.04)))
    }
}

@MainActor func box<C: View>(@ViewBuilder _ content: () -> C) -> some View {
    VStack(alignment: .leading, spacing: 6) { content() }
        .padding(12).frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 12).fill(Theme.surface))
}
