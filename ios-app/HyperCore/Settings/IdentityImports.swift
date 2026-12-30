import SwiftUI

/// The two imports a player starts with, `prod.keys` and the signing certificate: one implementation for « Clés et certificat » (Réglages) and the first-launch assistant.
/// `message` says how the last one ended.
struct IdentityImports: ViewModifier {
    @Binding var pickingKeys: Bool
    @Binding var pickingP12: Bool
    @Binding var message: String

    func body(content: Content) -> some View {
        content
            .safeFileImporter(isPresented: $pickingKeys, allowedContentTypes: [.data, .plainText]) { result in
                guard case .success(let url) = result else { return }
                let scoped = url.startAccessingSecurityScopedResource()
                defer {
                    if scoped { url.stopAccessingSecurityScopedResource() }
                    if TempSweepLogic.isInTemp(url) { try? FileManager.default.removeItem(at: url) }
                }
                do {
                    guard let data = Engine.readCappedData(at: url, maxBytes: 262_144),
                          String(decoding: data, as: UTF8.self).contains("master_key") else {
                        message = String(localized: "Ce fichier ne ressemble pas à un prod.keys (aucune ligne master_key).")
                        return
                    }
                    // validated by the engine before it replaces the current prod.keys: a refused file leaves the old one and its keys
                    try Engine.installProdKeys(data, reason: "import")
                    NotificationCenter.default.post(name: Engine.prodKeysDidChange, object: nil)   // RootView refreshes the library (and the covers) on it
                    message = Engine.keyCount == 1 ? String(localized: "prod.keys importé : 1 clé.") : String(localized: "prod.keys importé : \(Engine.keyCount) clés.")
                } catch { message = String(localized: "Import impossible : \(error.localizedDescription)") }
            }
            .modifier(P12Import(isPresented: $pickingP12) { text, _ in message = text })
    }
}

/// A .p12 picked in Files: it goes into the Keychain at once when it has no passphrase, else the passphrase is asked.  `done` says how it ended.
struct P12Import: ViewModifier {
    @Binding var isPresented: Bool
    let done: (_ message: String, _ ok: Bool) -> Void
    @State private var pending: Data?
    @State private var passphrase = ""
    @State private var askingPassphrase = false

    func body(content: Content) -> some View {
        content
            // on a view of its own: a page may have another file importer
            .background(Color.clear.safeFileImporter(isPresented: $isPresented, allowedContentTypes: [.data], allowsMultipleSelection: false) { result in
                if case .failure(let error) = result, (error as? CocoaError)?.code != .userCancelled {
                    done(String(localized: "Le fichier .p12 n'a pas pu être ouvert : \(error.localizedDescription)"), false)
                }
                if case .success(let urls) = result, let url = urls.first {
                    Task { @MainActor in
                        let (data, _) = await SideStoreCertImport.readPickedP12(at: url)
                        guard let data else {
                            done(String(localized: "Le fichier .p12 n'a pas pu être lu."), false)
                            return
                        }
                        pending = data
                        passphrase = ""
                        if CertTeamCheck.opensWithEmptyPassphrase(data) { store() } else { askingPassphrase = true }
                    }
                }
            })
            .alert("Phrase du .p12", isPresented: $askingPassphrase) {
                SecureField("phrase", text: $passphrase)
                Button("Annuler", role: .cancel) { pending = nil; passphrase = "" }
                Button("Importer") { store() }
            }
    }

    private func store() {
        if let data = pending {
            let res = SideStoreCertImport.storeManualP12(data, passphrase: passphrase)
            done(res.message, res.ok)
        }
        pending = nil
        passphrase = ""
    }
}

/// « SideStore (1 tap) », « LiveContainer (1 tap) »: the certificate asked from the app that installed this one, when it is there; and what it answered.
struct OneTapCertificate: View {
    @ObservedObject private var sideStoreCert = SideStoreCertImport.shared

    var body: some View {
        HStack(spacing: 10) {
            ForEach(CertStore.offered) { store in
                CapsuleButton(title: "\(store.name) (1 tap)", symbol: "arrow.down.app", kind: .secondary, height: 44, font: 14) { sideStoreCert.openStore(store) }
            }
            if SideStoreCertImport.runsInLiveContainer {
                CapsuleButton(title: "LiveContainer (1 tap)", symbol: "shippingbox", kind: .secondary, height: 44, font: 14) { sideStoreCert.importFromLiveContainer(automatic: false) }
            }
        }
        if !sideStoreCert.lastMessage.isEmpty {
            Text(sideStoreCert.lastMessage).font(Theme.body(12))
                .foregroundStyle(sideStoreCert.lastSuccess ? Theme.ok : Theme.warn)
        }
    }
}
