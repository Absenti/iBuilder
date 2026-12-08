import SwiftUI
import UIKit

// MARK: - Sharing

/// The system share sheet, presented the UIKit way: on the top-most view controller, not as the
/// content of a SwiftUI `.sheet`.  A `UIActivityViewController` hosted inside a sheet comes up with
/// no size (measured: a black screen), and presenting it from the window's root is what the
/// documentation assumes.  iPad needs a popover anchor, hence the source rect.
@MainActor
final class SharePresenter {
    static let shared = SharePresenter()
    private var presenting = false

    func present(_ url: URL) {
        guard !presenting, let host = Self.topViewController() else { return }
        let controller = UIActivityViewController(activityItems: [url], applicationActivities: nil)
        if let popover = controller.popoverPresentationController {
            popover.sourceView = host.view
            popover.sourceRect = CGRect(x: host.view.bounds.midX, y: host.view.bounds.maxY, width: 0, height: 0)
            popover.permittedArrowDirections = []
        }
        presenting = true
        controller.completionWithItemsHandler = { [weak self] _, _, _, _ in
            Task { @MainActor in self?.presenting = false }
        }
        host.present(controller, animated: true)
    }

    private static func topViewController() -> UIViewController? {
        let scene = UIApplication.shared.connectedScenes
            .compactMap { $0 as? UIWindowScene }
            .first { $0.activationState == .foregroundActive }
        var vc = scene?.windows.first { $0.isKeyWindow }?.rootViewController
        while let presented = vc?.presentedViewController { vc = presented }
        return vc
    }
}

// MARK: - Mode « validation memoryless » (dans la carte Accélérateurs)

/// The switch that is not a switch: `Documents/env.txt`.  Three things are said here, in this order,
/// because they are what a reader needs before believing the button: what the four lines are, which
/// engine patches read them (0543 / 0544, verified on a Mac only), and what the file currently holds.
struct MemorylessModeBlock: View {
    @State private var protocolPresent = false
    @State private var keyCount = 0
    @State private var exists = false
    @State private var content: String?
    @State private var note = ""
    @State private var captureFrame: Int?

    /// The B frame as `env.txt` holds it, else the protocol's own.
    private var captureFrameText: String {
        String(captureFrame ?? Int(EnvFile.memorylessProtocol.last?.value ?? "600") ?? 600)
    }

    /// Whether the MetalFX accelerator owns `DM_NVN_MFX_DIRECT` today, read from the Rust core's
    /// catalogue rather than assumed: if it is wired, it re-sets the key to 1 at each run start.
    private var metalFXWired: Bool {
        Engine.flagsCatalogue.contains {
            $0.name == "HYPER_EXP_METALFX_UPSCALER" && $0.state == .wired
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 9) {
            Divider().overlay(Color.white.opacity(0.08)).padding(.vertical, 4)
            SectionHeader(title: Text("Validation memoryless"), caption: Text(verbatim: "Documents/env.txt"))

            Text("Le moteur lit ces clés depuis les patchs 0543 (DM_NVN_MEMLESS : une cible de profondeur que rien ne relit devient memoryless après 3 frames propres) et 0544 (\(EnvFile.memorylessCaptureKey) : la capture A/B). Avec \(EnvFile.memorylessCaptureKey)=\(captureFrameText) : la frame \(captureFrameText) est B (memoryless), les trois suivantes A1-A3 (privées), et à la frame suivante le moteur écrit ab_shot_<frame>.png et log.txt dans Documents/. Un hôte construit sans 0543/0544 ignore les lignes : la carte Preuves dit alors 0 ligne [memless-ab]. Vérifié sur Mac (tests moteur, validation Metal) ; jamais encore sur iPhone.")
                .font(.hyper(11)).foregroundStyle(Theme.warn)
                .fixedSize(horizontal: false, vertical: true)

            InfoRow(label: Text(verbatim: "env.txt"),
                    value: exists
                        ? (protocolPresent ? String(localized: "protocole posé · 4 clés") : (keyCount == 1 ? String(localized: "1 clé") : String(localized: "\(keyCount) clés")))
                        : String(localized: "absent"),
                    tint: protocolPresent ? Theme.ok : (exists ? Theme.warn : Theme.dim))

            if let content, !content.isEmpty {
                Text(content.hasSuffix("\n") ? String(content.dropLast()) : content)
                    .font(.system(size: 10, design: .monospaced))
                    .foregroundStyle(Theme.text)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(8)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(RoundedRectangle(cornerRadius: 10).fill(Color.white.opacity(0.04)))
                    .overlay(RoundedRectangle(cornerRadius: 10)
                        .strokeBorder(Color.white.opacity(0.06)))
                    .textSelection(.enabled)
            }

            HStack(spacing: 8) {
                Button { writeProtocol() } label: { pill("Écrire le protocole") }
                    .buttonStyle(.plain)
                Button { clear() } label: { pill("Effacer env.txt", tint: Theme.error) }
                    .buttonStyle(.plain)
                Spacer(minLength: 0)
            }

            if !note.isEmpty {
                Text(note).font(.hyper(10)).foregroundStyle(Theme.ok)
                    .fixedSize(horizontal: false, vertical: true)
            }

            Text("Les quatre lignes sont écrites telles quelles, sans commentaire ni autre clé : DM_NVN_MFX_DIRECT=0, DM_NVN_GPU_TS=submission, DM_NVN_MEMLESS=1, DM_NVN_MEMLESS_AB=600. Le fichier est lu à chaque lancement, avant l'init du moteur — un changement ne vaut donc qu'au lancement suivant. 600 compte les frames du jeu depuis son lancement : la scène doit être immobile (menu ou pause) de la frame 600 à 603 ; sinon changer ce nombre dans env.txt.")
                .font(.hyper(10)).foregroundStyle(Theme.dim)
                .fixedSize(horizontal: false, vertical: true)

            if metalFXWired {
                // Measured: HYPER_EXP_METALFX_UPSCALER's switch is DM_NVN_MFX_DIRECT=1, re-set at the
                // start of every run (ChainRunner.setAccelerators).  The protocol's 0 then loses for
                // that one key, and the A/B is not the one §3 describes.
                Text("MetalFX spatial est câblé : une partie qui l'a activé repose DM_NVN_MFX_DIRECT=1 au démarrage, par-dessus cette ligne. Pour l'A/B du protocole, jouer avec MetalFX laissé éteint.")
                    .font(.hyper(10)).foregroundStyle(Theme.warn)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .task { reload() }
    }

    private func reload() {
        let assignments = EnvFile.read()
        exists = FileManager.default.fileExists(atPath: EnvFile.url.path)
        keyCount = assignments.count
        protocolPresent = EnvFile.memorylessProtocolPresent()
        content = EnvFile.rawText()
        captureFrame = EnvFile.memorylessCaptureFrame()
    }

    private func writeProtocol() {
        let ok = EnvFile.writeMemorylessProtocol()
        reload()
        note = ok
            ? String(localized: "Protocole écrit dans Documents/env.txt · \(EnvFile.memorylessProtocol.count) clé(s), appliquées au prochain lancement de l'app.")
            : String(localized: "Écriture impossible : voir le log.")
    }

    private func clear() {
        let ok = EnvFile.clear()
        reload()
        note = ok ? String(localized: "Documents/env.txt effacé · les clés cessent d'agir au prochain lancement de l'app.")
                   : String(localized: "Suppression impossible : voir le log.")
    }

    private func pill(_ text: LocalizedStringKey, tint: Color = Theme.text) -> some View {
        Text(text)
            .font(.hyper(11, .semibold))
            .padding(.horizontal, 10).padding(.vertical, 7)
            .background(Capsule().fill(Theme.panel))
            .overlay(Capsule().strokeBorder(Color.white.opacity(0.09)))
            .foregroundStyle(tint)
    }
}

// MARK: - Les preuves laissées dans Documents

/// `ab_shot_*.png` and `log.txt` as they are, with the two things one does with a proof on a phone:
/// share it, or copy its path so the command on the Mac can point at it.
struct MemorylessEvidenceCard: View {
    @State private var items: [MemorylessProof.Item] = []
    @State private var memlessCount = 0
    @State private var memlessLine: String?
    @State private var copied: String?

    var body: some View {
        Theme.card(
            VStack(alignment: .leading, spacing: 10) {
                SectionHeader(title: Text("Preuves memoryless"), caption: Text(verbatim: "Documents/"))
                Text("Ce qu'une passe A/B dépose (patch moteur 0544) : ab_shot_<frame>.png pour B (frame N, memoryless) et A1-A3 (N+1 à N+3, privées), et log.txt avec une ligne [memless-ab] par capture puis une ligne done. Ce sont ces cinq fichiers qu'il faut renvoyer. Cette carte ne lit que ce qui existe — rien n'est créé ni renommé ici.")
                    .font(.hyper(11)).foregroundStyle(Theme.dim)
                    .fixedSize(horizontal: false, vertical: true)

                if items.isEmpty {
                    Text("Aucun fichier ab_shot_*.png ni log.txt dans Documents.")
                        .font(.hyper(11)).foregroundStyle(Theme.dim)
                } else {
                    ForEach(items) { item in
                        row(item)
                    }
                }

                if memlessCount == 0 {
                    Text("0 ligne [memless-ab] dans log.txt : la passe n'a pas encore atteint la frame N+4 (604 avec le protocole), DM_NVN_MEMLESS_AB n'était pas posé au lancement, ou l'hôte embarqué ne contient pas le patch 0544.")
                        .font(.hyper(10)).foregroundStyle(Theme.warn)
                        .fixedSize(horizontal: false, vertical: true)
                } else {
                    VStack(alignment: .leading, spacing: 3) {
                        Text(verbatim: memlessCount == 1 ? String(localized: "1 ligne [memless-ab] · dernière :") : String(localized: "\(memlessCount) lignes [memless-ab] · dernière :"))
                            .font(.hyper(10)).foregroundStyle(Theme.dim)
                        if let memlessLine {
                            Text(memlessLine)
                                .font(.system(size: 9, design: .monospaced))
                                .foregroundStyle(Theme.ok)
                                .fixedSize(horizontal: false, vertical: true)
                                .textSelection(.enabled)
                        }
                    }
                }

                HStack(spacing: 8) {
                    Button { reload() } label: { pill("Relire Documents") }
                        .buttonStyle(.plain)
                    Button { Engine.openDocumentsInFiles() } label: { pill("Ouvrir dans Fichiers") }
                        .buttonStyle(.plain)
                    Spacer(minLength: 0)
                }

                if let copied {
                    Text("chemin copié : \(copied)")
                        .font(.system(size: 9, design: .monospaced))
                        .foregroundStyle(Theme.ok)
                        .fixedSize(horizontal: false, vertical: true)
                        .textSelection(.enabled)
                }
            })
        .task { reload() }
    }

    private func row(_ item: MemorylessProof.Item) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Text(item.name).font(.hyper(12, .medium)).foregroundStyle(Theme.text)
                Spacer(minLength: 4)
                Text(ByteCountFormatter.string(fromByteCount: item.bytes, countStyle: .file))
                    .font(.hyper(9)).foregroundStyle(Theme.dim)
            }
            if let date = item.date {
                Text(MemorylessProof.dateText(date))
                    .font(.hyper(9)).foregroundStyle(Theme.dim)
            }
            HStack(spacing: 6) {
                Button { SharePresenter.shared.present(item.url) } label: { smallPill("Partager") }
                Button { copy(item) } label: { smallPill("Copier le chemin") }
                Spacer(minLength: 0)
            }
            .buttonStyle(.plain)
        }
        .padding(8)
        .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Color.white.opacity(0.035)))
    }

    private func copy(_ item: MemorylessProof.Item) {
        UIPasteboard.general.string = item.url.path
        copied = item.url.path
    }

    private func reload() {
        items = MemorylessProof.all
        memlessCount = MemorylessProof.memorylessLineCount
        memlessLine = MemorylessProof.lastMemorylessLine()
    }

    private func smallPill(_ text: LocalizedStringKey) -> some View {
        Text(text)
            .font(.hyper(10, .semibold))
            .padding(.horizontal, 9).padding(.vertical, 5)
            .background(Capsule().fill(Theme.panel))
            .overlay(Capsule().strokeBorder(Color.white.opacity(0.09)))
            .foregroundStyle(Theme.text)
    }

    private func pill(_ text: LocalizedStringKey) -> some View {
        Text(text)
            .font(.hyper(11, .semibold))
            .padding(.horizontal, 10).padding(.vertical, 7)
            .background(Capsule().fill(Theme.panel))
            .overlay(Capsule().strokeBorder(Color.white.opacity(0.09)))
            .foregroundStyle(Theme.text)
    }
}

// MARK: - hc-validate, depuis l'app

/// `hc-validate` is a Rust crate with its own binary; it is **not** in the FFI (`crates/ibuilder-ffi`
/// exports no validate symbol and the crates were left untouched), and this app never spawns a
/// process (`scripts/check-no-spawn.sh`).  So the screen does the only honest thing: it prints the
/// commands the binary actually accepts — copied from `crates/hc-validate/src/bin/ab_check.rs` — with
/// the app's own Documents paths filled in, and a button to copy them.
struct HCValidateCard: View {
    @State private var copied = false

    /// Written as one block so the copy button yields exactly what is on screen.
    private var commands: String {
        let step1 = String(localized: """
        # 1. sur le Mac : un dossier avec les cinq fichiers de Documents/ de l'\(DeviceCompat.deviceWord)
        #    (ab_shot_*.png et log.txt, partagés depuis la carte Preuves ou via Fichiers)
        #    \(DeviceCompat.deviceWord) : \(Engine.documents.path)
        """)
        let step2 = String(localized: """
        # 2. le verdict : ab-check lit les PNG et log.txt du moteur (patch 0544) lui-même —
        #    la dernière passe complète, B = frame N, A1/A2 = N+1/N+2, la couverture de B et A1
        """)
        return """
        \(step1)
        mkdir -p ~/memless-ab   # \(String(localized: "y copier ab_shot_600..603.png et log.txt"))

        \(step2)
        \(MemorylessProof.abCheckCommand(folder: "~/memless-ab"))
        """
    }

    var body: some View {
        Theme.card(
            VStack(alignment: .leading, spacing: 10) {
                SectionHeader(title: Text(verbatim: "hc-validate"), caption: Text("commandes à copier"))

                Text("L'app n'exécute pas hc-validate : ses symboles ne sont pas exposés par l'FFI et l'app ne lance aucun process. La commande ci-dessous est celle du binaire réel (crates/hc-validate/src/bin/ab_check.rs, option --memless-ab) : il lit lui-même les PNG et les lignes [memless-ab] — aucune conversion, aucun chiffre à recopier. La forme positionnelle (B A1 A2 --passes-b … --saved-bytes … --passes-a1 …) reste pour des images d'une autre source.")
                    .font(.hyper(11)).foregroundStyle(Theme.dim)
                    .fixedSize(horizontal: false, vertical: true)

                ScrollView(.horizontal, showsIndicators: false) {
                    Text(commands)
                        .font(.system(size: 9, design: .monospaced))
                        .foregroundStyle(Theme.text)
                        .fixedSize(horizontal: true, vertical: true)
                        .textSelection(.enabled)
                        .padding(8)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(RoundedRectangle(cornerRadius: 10).fill(Color.white.opacity(0.04)))
                .overlay(RoundedRectangle(cornerRadius: 10)
                    .strokeBorder(Color.white.opacity(0.06)))

                HStack(spacing: 8) {
                    Button {
                        UIPasteboard.general.string = commands
                        copied = true
                        DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) { copied = false }
                    } label: {
                        Label(copied ? "Copié" : "Copier les commandes",
                              systemImage: copied ? "checkmark.circle.fill" : "doc.on.doc")
                            .font(.hyper(11, .semibold))
                            .padding(.horizontal, 10).padding(.vertical, 7)
                            .background(Capsule().fill(copied ? Theme.ok.opacity(0.3) : Theme.panel))
                            .overlay(Capsule().strokeBorder(Color.white.opacity(0.09)))
                            .foregroundStyle(Theme.text)
                    }
                    .buttonStyle(.plain)
                    Spacer(minLength: 0)
                }

                Text("Lecture du verdict : VALIDATED = les cinq portes passent ; INCONCLUSIVE_MOVING_SCENE = A1 et A2 diffèrent (P0) : la scène bougeait, recommencer sur une scène immobile ; NOT_EXERCISED = aucune passe memoryless en B, rien d'économisé, ou une en A1 (P1) ; FAILED_* = B diffère de A1 (P2 fidélité, P3 dérive, P4 amas nommé par sa tuile 16x16).")
                    .font(.hyper(10)).foregroundStyle(Theme.dim)
                    .fixedSize(horizontal: false, vertical: true)
            })
    }
}

extension MemorylessProof {
    static func dateText(_ date: Date) -> String {
        let f = DateFormatter()
        f.locale = Locale.current
        f.setLocalizedDateFormatFromTemplate("d MMM yyyy HH:mm:ss")
        return f.string(from: date)
    }
}
