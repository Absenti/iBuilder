import SwiftUI
import UniformTypeIdentifiers

/// « Ajouter une NAS (SFTP) » (and « Modifier » for one already added) with direct connection
/// and a visual remote folder browser.
struct SFTPSetupSheet: View {
    /// the source being edited, nil for a new one
    var editing: GameSource?
    @EnvironmentObject private var sources: SourceStore
    @Environment(\.dismiss) private var dismiss

    enum Step {
        case credentials
        case browse
    }

    @State private var step: Step = .credentials
    @State private var name = ""
    @State private var host = ""
    @State private var port = "22"
    @State private var user = ""
    @State private var folder = ""
    @State private var auth = "password"
    @State private var password = ""
    @State private var keyText = ""
    @State private var keyName = ""
    @State private var passphrase = ""
    @State private var hostKey = ""
    @State private var hostKeyAlgorithm = ""
    /// `host:port` the pinned key was trusted for: once the host or the port is edited, the key is the old server's and is asked again
    @State private var pinnedEndpoint = ""
    @State private var pendingKey: SFTP.HostKey?
    @State private var busy = false
    @State private var message: (text: String, ok: Bool)?
    @State private var pickingKey = false

    @State private var currentPath = ""
    @State private var dirs: [String] = []
    @State private var manualPath = false

    private var portNumber: Int { Int(port.trimmingCharacters(in: .whitespaces)) ?? 0 }
    private var endpoint: String { SFTPSetupLogic.endpoint(host: host, port: portNumber) }
    /// a key pinned for the host and port in the fields (not the one of the server the source pointed at before an edit)
    private var keyPinned: Bool { SFTPSetupLogic.keyStillPinned(hostKey: hostKey, pinnedEndpoint: pinnedEndpoint, endpoint: endpoint) }
    private var config: SFTPConfig {
        SFTPConfig(
            host: host.trimmingCharacters(in: .whitespaces),
            port: portNumber,
            user: user.trimmingCharacters(in: .whitespaces),
            folder: folder.trimmingCharacters(in: .whitespaces),
            auth: auth,
            hostKey: keyPinned ? hostKey : "",
            hostKeyAlgorithm: keyPinned ? hostKeyAlgorithm : ""
        )
    }
    private var secretInHand: String { auth == "password" ? password : keyText }
    /// The Keychain's secret is the password or the key of the identification the source was saved with: once `auth` changes, a new one is required
    /// (a password is not a private key).
    private var hasStoredSecret: Bool {
        guard let e = editing, e.sftp?.auth == auth else { return false }
        return SFTPSecrets.hasSecret(source: e.id)
    }
    private var canConnect: Bool {
        !busy && config.isComplete && (!secretInHand.isEmpty || hasStoredSecret)
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                HStack {
                    Text(editing == nil ? "Ajouter une NAS" : "Modifier la NAS")
                        .font(Theme.display(22, .bold))
                        .foregroundStyle(Theme.text)
                    InfoHintButton(
                        title: "NAS (SFTP)",
                        message: "Connexion chiffrée SSH/SFTP avec clé serveur épinglée. Le mot de passe ou la clé privée reste uniquement dans le Trousseau de cet \(DeviceCompat.deviceWord)."
                    )
                    Spacer()
                    RoundIconButton(symbol: "xmark", size: 40, label: "Fermer") { dismiss() }
                }

                if step == .credentials {
                    credentialsView
                } else {
                    browseView
                }

                if let message {
                    Text(message.text)
                        .font(Theme.body(13))
                        .foregroundStyle(message.ok ? Theme.ok : Theme.error)
                        .fixedSize(horizontal: false, vertical: true)
                        .accessibilityIdentifier("sftp-message")
                }
            }
            .padding(.horizontal, 20).padding(.top, 14).padding(.bottom, 30)
        }
        .scrollDismissesKeyboard(.immediately)
        .background(Theme.sheet.ignoresSafeArea())
        .preferredColorScheme(.dark)
        .onAppear(perform: load)
        .safeFileImporter(isPresented: $pickingKey, allowedContentTypes: [.item]) { result in
            guard case .success(let url) = result else { return }
            let scoped = url.startAccessingSecurityScopedResource()
            defer {
                if scoped { url.stopAccessingSecurityScopedResource() }
                if url.standardizedFileURL.path.hasPrefix(FileManager.default.temporaryDirectory.standardizedFileURL.path) {
                    try? FileManager.default.removeItem(at: url)
                }
            }
            if let text = try? String(contentsOf: url, encoding: .utf8), text.contains("PRIVATE KEY") || text.hasPrefix("PuTTY-User-Key-File") {
                keyText = text; keyName = url.lastPathComponent; message = nil
            } else {
                message = (String(localized: "« \(url.lastPathComponent) » n'est pas une clé privée lisible (OpenSSH, PEM ou PuTTY)."), false)
            }
        }
    }

    @ViewBuilder
    private var credentialsView: some View {
        card {
            field("Nom (facultatif)", text: $name, id: "sftp-name")
            field("Hôte (192.168.1.20 ou nas.local)", text: $host, id: "sftp-host", keyboard: .URL)
            field("Port", text: $port, id: "sftp-port", keyboard: .numberPad)
            field("Utilisateur", text: $user, id: "sftp-user")
            Picker("Identification", selection: $auth) {
                Text("Mot de passe").tag("password")
                Text("Clé privée").tag("key")
            }
            .pickerStyle(.segmented)
            if auth == "password" {
                SecureField(hasStoredSecret ? "Mot de passe (enregistré : laisser vide pour le garder)" : "Mot de passe", text: $password)
                    .textFieldStyle(.plain)
                    .padding(12)
                    .background(RoundedRectangle(cornerRadius: 10).fill(Theme.ground))
                    .foregroundStyle(Theme.text)
                    .accessibilityIdentifier("sftp-password")
            } else {
                Button { pickingKey = true } label: {
                    ListRow(title: keyName.isEmpty ? Text(hasStoredSecret ? "Clé enregistrée (en choisir une autre)" : "Choisir la clé privée…") : Text(verbatim: keyName),
                            symbol: "key", chevron: false)
                }
                .buttonStyle(.plain)
                .background(RoundedRectangle(cornerRadius: 10).fill(Theme.ground))
                .accessibilityIdentifier("sftp-key")
                SecureField("Phrase secrète de la clé (si elle en a une)", text: $passphrase)
                    .textFieldStyle(.plain)
                    .padding(12)
                    .background(RoundedRectangle(cornerRadius: 10).fill(Theme.ground))
                    .foregroundStyle(Theme.text)
            }
        }

        if let pendingKey, !keyPinned || pendingKey.fingerprint != hostKey {
            card {
                Text("Empreinte du serveur (\(pendingKey.algorithm)) :")
                    .font(Theme.body(13, .semibold))
                    .foregroundStyle(Theme.text)
                Text(pendingKey.fingerprint)
                    .font(.system(size: 12, design: .monospaced))
                    .foregroundStyle(Theme.accent)
                    .textSelection(.enabled)
                    .accessibilityIdentifier("sftp-fingerprint")
                CapsuleButton(title: busy ? "Connexion…" : "Faire confiance et se connecter", symbol: "checkmark.shield", height: 46, font: 14, enabled: !busy) {
                    hostKey = pendingKey.fingerprint
                    hostKeyAlgorithm = pendingKey.algorithm
                    pinnedEndpoint = endpoint
                    self.pendingKey = nil
                    connectAndBrowse(path: folder)
                }
                .accessibilityIdentifier("sftp-trust")
            }
        } else if keyPinned {
            HStack(spacing: 8) {
                Image(systemName: "checkmark.shield.fill").foregroundStyle(Theme.ok)
                Text("Clé serveur épinglée (\(hostKeyAlgorithm))")
                    .font(Theme.body(12))
                    .foregroundStyle(Theme.muted)
            }
            .accessibilityIdentifier("sftp-pinned")
        }

        CapsuleButton(
            title: busy ? "Connexion…" : "Se connecter",
            symbol: "arrow.right.circle.fill",
            height: 52,
            enabled: canConnect
        ) {
            connectDirect()
        }
        .accessibilityIdentifier("sftp-connect")

        if editing != nil && keyPinned {
            CapsuleButton(
                title: "Enregistrer sans parcourir",
                symbol: "checkmark",
                kind: .secondary,
                height: 44,
                font: 14,
                enabled: canConnect
            ) {
                save()
            }
            .accessibilityIdentifier("sftp-save")
        }
    }

    @ViewBuilder
    private var browseView: some View {
        card {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text(config.label)
                        .font(Theme.body(13, .semibold))
                        .foregroundStyle(Theme.text)
                    Text(currentPath.isEmpty ? "/" : currentPath)
                        .font(.system(size: 12, design: .monospaced))
                        .foregroundStyle(Theme.accent)
                        .lineLimit(2)
                }
                Spacer()
                if busy {
                    ProgressView().tint(Theme.accent)
                } else {
                    Button { manualPath.toggle() } label: {
                        Image(systemName: "pencil")
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(Theme.muted)
                            .frame(width: 32, height: 32)
                            .background(Circle().fill(Theme.ground))
                    }
                    .buttonStyle(.plain)
                }
            }

            if manualPath {
                HStack(spacing: 8) {
                    field("Chemin (ex. /volume1/Jeux)", text: $folder, id: "sftp-folder")
                    Button("Aller") { connectAndBrowse(path: folder) }
                        .font(Theme.display(13, .bold))
                        .foregroundStyle(Theme.onAccent)
                        .padding(.horizontal, 12).frame(height: 40)
                        .background(RoundedRectangle(cornerRadius: 10).fill(Theme.accent))
                        .buttonStyle(.plain)
                }
            }

            Divider().overlay(Theme.line)

            if currentPath != "/" && !currentPath.isEmpty {
                Button {
                    let parent = (currentPath as NSString).deletingLastPathComponent
                    connectAndBrowse(path: parent.isEmpty ? "/" : parent)
                } label: {
                    HStack(spacing: 10) {
                        Image(systemName: "arrow.up.left.square")
                            .foregroundStyle(Theme.muted)
                        Text("Dossier parent (..)")
                            .font(Theme.body(14, .medium))
                            .foregroundStyle(Theme.text)
                        Spacer()
                    }
                    .padding(.vertical, 6)
                }
                .buttonStyle(.plain)
                .disabled(busy)
            }

            if dirs.isEmpty && !busy {
                Text("Aucun sous-dossier ici.")
                    .font(Theme.body(12))
                    .foregroundStyle(Theme.dim)
                    .padding(.vertical, 6)
            } else {
                ForEach(dirs, id: \.self) { dir in
                    Button {
                        let next = currentPath.hasSuffix("/") ? "\(currentPath)\(dir)" : "\(currentPath)/\(dir)"
                        connectAndBrowse(path: next)
                    } label: {
                        HStack(spacing: 10) {
                            Image(systemName: "folder.fill")
                                .foregroundStyle(Theme.accent)
                            Text(verbatim: dir)
                                .font(Theme.body(14))
                                .foregroundStyle(Theme.text)
                                .lineLimit(1)
                            Spacer()
                            Image(systemName: "chevron.right")
                                .font(.system(size: 11, weight: .semibold))
                                .foregroundStyle(Theme.dim)
                        }
                        .padding(.vertical, 6)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .disabled(busy)
                }
            }
        }

        HStack(spacing: 10) {
            CapsuleButton(title: "Retour", symbol: "chevron.left", kind: .secondary, height: 50, font: 15, expand: false) {
                step = .credentials
                message = nil
            }
            CapsuleButton(title: "Choisir ce dossier", symbol: "checkmark", height: 50, enabled: !busy) {
                folder = currentPath
                save()
            }
            .accessibilityIdentifier("sftp-save")
        }
    }

    // MARK: Pieces

    private func card<C: View>(@ViewBuilder _ content: () -> C) -> some View {
        VStack(alignment: .leading, spacing: 12) { content() }
            .padding(14).frame(maxWidth: .infinity, alignment: .leading)
            .background(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).fill(Theme.surface))
    }

    private func field(_ title: LocalizedStringKey, text: Binding<String>, id: String, keyboard: UIKeyboardType = .default) -> some View {
        TextField(title, text: text).keyboardType(keyboard).textInputAutocapitalization(.never).autocorrectionDisabled()
            .padding(12).background(RoundedRectangle(cornerRadius: 10).fill(Theme.ground)).foregroundStyle(Theme.text)
            .accessibilityIdentifier(id)
    }

    // MARK: Actions

    private func load() {
        let args = ProcessInfo.processInfo.arguments
        if let i = args.firstIndex(of: "-sftpKeyFile"), i + 1 < args.count,
           let text = try? String(contentsOf: URL(fileURLWithPath: args[i + 1], relativeTo: Engine.documents), encoding: .utf8) {
            keyText = text; keyName = (args[i + 1] as NSString).lastPathComponent; auth = "key"
        }
        guard let e = editing, let c = e.sftp else { return }
        name = e.name; host = c.host; port = String(c.port); user = c.user; folder = c.folder; auth = c.auth
        hostKey = c.hostKey; hostKeyAlgorithm = c.hostKeyAlgorithm
        pinnedEndpoint = SFTPSetupLogic.endpoint(host: c.host, port: c.port)
    }

    private func connectDirect() {
        // the port's number pad has no return key and covers the answer, the server's fingerprint and its button
        UIApplication.shared.sendAction(#selector(UIResponder.resignFirstResponder), to: nil, from: nil, for: nil)
        message = nil
        if keyPinned {
            connectAndBrowse(path: folder)
            return
        }
        busy = true
        let (h, p) = (host.trimmingCharacters(in: .whitespaces), portNumber)
        Task.detached {
            let r = SFTP.hostKey(host: h, port: p)
            await MainActor.run {
                busy = false
                switch r {
                case .success(let k):
                    pendingKey = k
                case .failure(let e):
                    pendingKey = nil
                    message = (e.text, false)
                }
            }
        }
    }

    private func connectAndBrowse(path: String) {
        busy = true
        message = nil
        let cfg = config
        let stored = secretInHand.isEmpty && hasStoredSecret
        let secret = stored ? (editing.flatMap { SFTPSecrets.get(source: $0.id, field: "secret") } ?? "") : secretInHand
        // a passphrase typed alone (the stored key re-encrypted) is the one tried, not the stored one
        let pass = stored && passphrase.isEmpty ? editing.flatMap { SFTPSecrets.get(source: $0.id, field: "passphrase") } : passphrase
        Task.detached {
            var r = SFTP.listDirs(cfg, secret: secret, passphrase: pass, folder: path)
            // the games' folder was renamed or removed on the NAS: only this step lets another one be picked, and it opened on that folder alone.  From the login folder instead, and said
            var gone = false
            if case .failure = r, !path.isEmpty, case .success(let home) = SFTP.listDirs(cfg, secret: secret, passphrase: pass, folder: "") {
                r = .success(home)
                gone = true
            }
            await MainActor.run {
                busy = false
                switch r {
                case .success(let res):
                    currentPath = res.root
                    folder = res.root
                    dirs = res.dirs
                    step = .browse
                    if gone { message = (String(localized: "Le dossier « \(path) » ne s'ouvre pas : il a peut-être été renommé. Choisis le dossier des jeux."), false) }
                case .failure(let e):
                    message = (e.text, false)
                }
            }
        }
    }

    private func save() {
        let cfg = config
        guard !secretInHand.isEmpty || editing == nil || hasStoredSecret else {
            message = (auth == "password" ? String(localized: "Saisis le mot de passe : l'identification a changé.")
                                          : String(localized: "Choisis la clé privée : l'identification a changé."), false)
            return
        }
        if let e = editing { sources.updateSFTP(e.id, cfg, secret: secretInHand, passphrase: passphrase, name: name.trimmingCharacters(in: .whitespaces)) }
        else { sources.addSFTP(cfg, secret: secretInHand, passphrase: passphrase, name: name.trimmingCharacters(in: .whitespaces)) }
        password = ""; keyText = ""; passphrase = ""
        dismiss()
    }
}
