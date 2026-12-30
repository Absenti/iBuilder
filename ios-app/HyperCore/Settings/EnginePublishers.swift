import SwiftUI

/// « Faire confiance à cet éditeur ? »: the question asked the first time a pack from an unknown publisher is installed (docs/HOST-OTA.md).
///
/// Nothing has been written when this appears: the pack was only examined (authentic, compatible with this app).  « Faire confiance et installer »
/// adds the publisher to the Keychain list under the name typed here and then installs; « Annuler » (or a swipe down) writes nothing and trusts nobody.
/// The fingerprint is shown whole, in groups, to be compared by eye with the one the publisher gave through another channel; when other publishers are
/// already trusted the warning says this key is a different one, and a fingerprint that looks like a trusted one is called out.
struct TrustPublisherSheet: View {
    let assessment: any PublisherQuestion
    /// Adds the publisher under that name and installs; returns the reason when the publisher could not be added, nil on success.
    let onTrust: (String) -> String?
    let onCancel: () -> Void

    @State private var name: String
    @State private var error: String?

    init(assessment: any PublisherQuestion, onTrust: @escaping (String) -> String?, onCancel: @escaping () -> Void) {
        self.assessment = assessment
        self.onTrust = onTrust
        self.onCancel = onCancel
        let hex = assessment.publisher.replacingOccurrences(of: "ed25519:", with: "")
        _name = State(initialValue: String(localized: "Éditeur \(String(hex.prefix(8)))"))
    }

    private var nameOK: Bool { !name.trimmingCharacters(in: .whitespaces).isEmpty }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                Text("Faire confiance à cet éditeur ?").font(Theme.display(22, .bold)).foregroundStyle(Theme.text)
                    .accessibilityIdentifier("engine-trust-title")

                if let assessment = assessment as? HostStore.Assessment { box {
                    Text("Moteur proposé").font(.hyper(11, .semibold)).foregroundStyle(Theme.muted)
                    Text(assessment.title).font(.hyper(14, .semibold)).foregroundStyle(Theme.text)
                    Text("révision \(assessment.version) · \(assessment.label) · chaîne \(assessment.chain) · \(fileByteText(assessment.size))")
                        .font(.system(size: 10, design: .monospaced)).foregroundStyle(Theme.dim)
                    if !assessment.engineBase.isEmpty {
                        Text("base : \(assessment.engineSeries.isEmpty ? assessment.engineBase : "\(assessment.engineBase) · \(assessment.engineSeries)")")
                            .font(.hyper(11)).foregroundStyle(Theme.dim).fixedSize(horizontal: false, vertical: true)
                    }
                } }
                if let readers = assessment as? FormatReadersLogic.Pack { box {
                    Text("Lecteurs de formats proposés").font(.hyper(11, .semibold)).foregroundStyle(Theme.muted)
                    Text(readers.title).font(.hyper(14, .semibold)).foregroundStyle(Theme.text)
                    Text(verbatim: "v\(readers.version) · \(readers.created) · \(readers.readers.map(\.name).joined(separator: ", "))")
                        .font(.system(size: 10, design: .monospaced)).foregroundStyle(Theme.dim).lineLimit(4)
                    Text("Un lecteur n'est pas du code natif : l'app l'interprète, et il ne fait que lire les fichiers du jeu. Mais la liste des éditeurs est la même que pour le moteur : faire confiance à celui-ci l'autorise aussi à fournir des moteurs.")
                        .font(.hyper(11)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                } }

                box {
                    Text("Empreinte de la clé de l'éditeur").font(.hyper(11, .semibold)).foregroundStyle(Theme.muted)
                    Text(assessment.publisherGroups)
                        .font(.system(size: 13, design: .monospaced)).foregroundStyle(Theme.accent)
                        .textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                        .accessibilityIdentifier("engine-trust-fingerprint")
                    Text("Compare-la, en entier, avec celle que l'éditeur t'a donnée par un autre canal (`hc-ota-host fingerprint`). Une signature valide prouve seulement que le pack vient du détenteur de cette clé, pas que cette clé est honnête.")
                        .font(.hyper(11)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                }

                if assessment is HostStore.Assessment {
                    Text("Un moteur est du code natif : une fois installé, il s'exécute dans cette app, avec ses droits (tes jeux, tes fichiers, le réseau). Lui faire confiance autorise cet éditeur à fournir du code natif à cette app, pour ce moteur et pour tous les suivants signés par la même clé, sans te reposer la question. Tu peux le retirer de la liste à tout moment (Réglages › Avancé › Moteur).")
                        .font(.hyper(12)).foregroundStyle(Theme.text).fixedSize(horizontal: false, vertical: true)
                } else {
                    Text("Tu peux le retirer de la liste à tout moment (Réglages › Avancé › Moteur).")
                        .font(.hyper(12)).foregroundStyle(Theme.text).fixedSize(horizontal: false, vertical: true)
                }

                if !assessment.lookalike.isEmpty {
                    warning(Text("Cette empreinte commence ou finit comme celle de « \(assessment.lookalike) » sans être la même. C'est typique d'une clé fabriquée pour ressembler à une autre quand on ne regarde que les extrémités : compare l'empreinte ENTIÈRE."))
                }
                if assessment.othersTrusted > 0 {
                    warning(Text(verbatim: assessment.othersTrusted == 1
                                 ? String(localized: "Tu fais déjà confiance à 1 autre éditeur. Cette clé est DIFFÉRENTE : si tu attendais un pack d'un éditeur déjà approuvé (la CI officielle, ta propre clé), ce pack n'en vient pas. N'accepte que si tu connais cette clé.")
                                 : String(localized: "Tu fais déjà confiance à \(assessment.othersTrusted) autres éditeurs. Cette clé est DIFFÉRENTE : si tu attendais un pack d'un éditeur déjà approuvé (la CI officielle, ta propre clé), ce pack n'en vient pas. N'accepte que si tu connais cette clé.")))
                }

                VStack(alignment: .leading, spacing: 6) {
                    Text("Nom de cet éditeur").font(.hyper(11, .semibold)).foregroundStyle(Theme.muted)
                    TextField("Nom", text: $name)
                        .textInputAutocapitalization(.words).autocorrectionDisabled()
                        .padding(12).background(RoundedRectangle(cornerRadius: 10).fill(Theme.ground)).foregroundStyle(Theme.text)
                        .accessibilityIdentifier("engine-trust-name")
                }

                if let error {
                    Text(error).font(.hyper(12)).foregroundStyle(Theme.error).fixedSize(horizontal: false, vertical: true)
                }

                CapsuleButton(title: "Faire confiance et installer", symbol: "checkmark.shield", height: 48, font: 15, enabled: nameOK) {
                    error = onTrust(name)
                }
                .accessibilityIdentifier("engine-trust-yes")
                CapsuleButton(title: "Annuler", kind: .secondary, height: 48, font: 15) { onCancel() }
                    .accessibilityIdentifier("engine-trust-no")
                Text("Annuler n'écrit rien et n'approuve personne.").font(.hyper(10)).foregroundStyle(Theme.dim)
            }
            .padding(Theme.inset)
        }
        .background(Theme.ground.ignoresSafeArea())
    }

    private func warning(_ text: Text) -> some View {
        HStack(alignment: .top, spacing: 8) {
            Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(Theme.warn)
            text.font(.hyper(12)).foregroundStyle(Theme.text).fixedSize(horizontal: false, vertical: true)
        }
        .padding(12).frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 12).fill(Theme.warn.opacity(0.12)))
    }
}

/// What the question says of the publisher: of an engine pack, or of format readers (`FormatReadersCard`)
protocol PublisherQuestion {
    var publisher: String { get }
    var publisherGroups: String { get }
    var othersTrusted: Int { get }
    var lookalike: String { get }
}
extension HostStore.Assessment: PublisherQuestion {}

/// « Ajouter une clé… »: trusts a publisher in advance, from its public key (64 hex) or its FULL fingerprint (`ed25519:` + 64 hex, as
/// `hc-ota-host fingerprint` prints it; an abbreviated one is refused: it does not designate a key).
struct AddPublisherSheet: View {
    @Environment(\.dismiss) private var dismiss
    @State private var name = ""
    @State private var key = ""
    @State private var error: String?

    private var ready: Bool { !name.trimmingCharacters(in: .whitespaces).isEmpty && !key.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    Text("Ajouter une clé").font(Theme.display(22, .bold)).foregroundStyle(Theme.text)
                    Spacer()
                    RoundIconButton(symbol: "xmark", size: 40, label: "Fermer") { dismiss() }
                }
                Text("Colle la clé publique de l'éditeur (64 caractères hexadécimaux) ou son empreinte entière (`ed25519:` suivi de 64 caractères). Les moteurs signés par cette clé s'installeront ensuite sans question. Ne l'ajoute que si tu la tiens de l'éditeur lui-même.")
                    .font(.hyper(12)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)

                TextField("Nom (par exemple « Ma clé », « CI officielle »)", text: $name)
                    .textInputAutocapitalization(.words).autocorrectionDisabled()
                    .padding(12).background(RoundedRectangle(cornerRadius: 10).fill(Theme.surface)).foregroundStyle(Theme.text)
                    .accessibilityIdentifier("engine-addkey-name")
                TextField("Clé publique ou empreinte entière", text: $key, axis: .vertical)
                    .lineLimit(2...5)
                    .font(.system(size: 13, design: .monospaced))
                    .textInputAutocapitalization(.never).autocorrectionDisabled()
                    .padding(12).background(RoundedRectangle(cornerRadius: 10).fill(Theme.surface)).foregroundStyle(Theme.text)
                    .accessibilityIdentifier("engine-addkey-key")
                CapsuleButton(title: "Coller", symbol: "doc.on.clipboard", kind: .secondary, height: 44, font: 14) {
                    if let s = UIPasteboard.general.string { key = s.trimmingCharacters(in: .whitespacesAndNewlines) }
                }
                .accessibilityIdentifier("engine-addkey-paste")

                if let error {
                    Text(error).font(.hyper(12)).foregroundStyle(Theme.error).fixedSize(horizontal: false, vertical: true)
                }
                CapsuleButton(title: "Ajouter cet éditeur", symbol: "checkmark.shield", height: 48, font: 15, enabled: ready) {
                    let r = TrustedPublishers.add(name: name, keyOrFingerprint: key)
                    if r.ok { dismiss() } else { error = r.message }
                }
                .accessibilityIdentifier("engine-addkey-add")
            }
            .padding(Theme.inset)
        }
        .background(Theme.ground.ignoresSafeArea())
    }
}
