import SwiftUI

/// "Exporter en IPA" (Design 2 "Studio Inspecteur" + Design 1 full-width sticky bottom CTA).
struct ExportSheet: View {
    let game: GameEntry
    @Environment(\.dismiss) private var dismiss
    @EnvironmentObject private var chain: ChainRunner
    @StateObject private var export = IPAExport()
    @ObservedObject private var uploads = UploadStore.shared
    @State private var signing = ExportSettings.signing
    @State private var embed = false
    /// « Sans les shaders »: leaves the shader library out (decided once from plan size in `reload`).
    @State private var withoutShaders = false
    /// « Sans RomFS.img »: leaves RomFS.img out of the IPA to dramatically reduce IPA size.
    @State private var withoutRomfs = false
    @State private var entitlements = ExportEntitlements()
    @State private var identity = ExportSettings.identityPresent
    /// the Miis and system archives of this app go in the IPA
    @State private var withSystem = false
    @State private var confirmBig = false
    @State private var confirmUnfinished = false
    @State private var didDefault = false
    @State private var didDefaultShaders = false
    @State private var didDefaultRomfs = false
    @State private var fileSaveFeedback: (text: String, ok: Bool)?
    /// « Sauvegarde NAS »: the NAS the exported app sends its saves to ("" none), and whether its password or key goes into the IPA
    @State private var nasSourceId = ""
    @State private var nasWithSecret = false

    private let embedDefaultLimit: Int64 = 4 << 30
    private let sideloadLimit: Int64 = 4 << 30

    var body: some View {
        let palette = CoverPalette.forItem(name: game.name, iconData: game.icon)
        ZStack(alignment: .bottom) {
            Theme.ground.ignoresSafeArea()
                .overlay(
                    LinearGradient(colors: [palette.glow.opacity(0.22), .clear], startPoint: .top, endPoint: .center)
                        .ignoresSafeArea()
                )

            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    header
                    if chain.running {
                        note(Text("Une construction est en cours : l'export attend qu'elle se termine (il lit le même dossier)."), Theme.warn)
                    }
                    if export.preparing {
                        HStack(spacing: 8) {
                            ProgressView().tint(palette.bright)
                            note(Text("Préparation du jeu… (ses fichiers sont remis en place pour l'export)"), Theme.muted)
                        }
                    }
                    if let plan = export.plan {
                        gaugeCard(plan)
                    } else if export.planError == nil {
                        loadingCard
                    }
                    signatureAndEntitlementsCard
                        .disabled(export.running)
                        .opacity(export.running ? 0.65 : 1)
                    if let plan = export.plan {
                        packageOptionsCard(plan)
                            .disabled(export.running)
                            .opacity(export.running ? 0.65 : 1)
                    }
                    if !nasTargets.isEmpty {
                        nasCard
                            .disabled(export.running)
                            .opacity(export.running ? 0.65 : 1)
                    }
                    if let err = export.planError {
                        note(Text(err), Theme.error)
                    }
                    if export.running || export.result != nil || export.failure != nil {
                        progressCard
                    }
                    if let plan = export.plan, !shownWarnings(plan).isEmpty {
                        warningsCard(shownWarnings(plan))
                    }
                }
                .padding(.horizontal, Theme.inset)
                .padding(.top, 12)
                .padding(.bottom, 96)
            }
            .scrollIndicators(.hidden)

            bottomCTA
        }
        .preferredColorScheme(.dark)
        .environment(\.gameAccent, palette.bright)
        .environment(\.gameOnAccent, palette.onAccent)
        .task {
            entitlements = .ofThisApp
            await reload()
        }
        .onChange(of: signing) { _, _ in
            guard !export.running else { return }
            Task { await reload() }
        }
        .onChange(of: chain.running) { _, running in
            if !running && export.plan == nil && export.planError != nil && !export.running && !export.preparing {
                Task { await reload() }
            }
        }
        .confirmationDialog("Cet export est volumineux", isPresented: $confirmBig, titleVisibility: .visible) {
            Button("Exporter (\(byteText(totals.total)))", role: .destructive) { go() }
            Button("Annuler", role: .cancel) { }
        } message: {
            Text(bigText)
        }
        .confirmationDialog("Bibliothèque de shaders incomplète", isPresented: $confirmUnfinished, titleVisibility: .visible) {
            Button("Exporter quand même", role: .destructive) { go() }
            Button("Annuler", role: .cancel) { }
        } message: {
            // the size question too, when it would be asked: one dialog, not two in a row
            Text([export.plan?.unfinishedShadersText, totals.total > askAbove ? bigText : nil].compactMap { $0 }.joined(separator: "\n\n"))
        }
        .interactiveDismissDisabled(export.running)
    }

    // MARK: - Header

    private var header: some View {
        HStack(spacing: 12) {
            CoverView(name: game.name, icon: game.icon, radius: 12, initialsSize: 18)
                .frame(width: 46, height: 46)
            VStack(alignment: .leading, spacing: 2) {
                Text("Exporter en IPA")
                    .font(Theme.display(20, .bold))
                    .foregroundStyle(Theme.text)
                Text(game.name)
                    .font(Theme.body(13, .medium))
                    .foregroundStyle(Theme.muted)
                    .lineLimit(1)
                if let host = IPAExport.activeHost() {
                    Text("Hôte OTA : \(host.label) (\(host.sha.prefix(8)))")
                        .font(Theme.body(11))
                        .foregroundStyle(Theme.dim)
                        .lineLimit(1)
                }
            }
            Spacer(minLength: 4)
            Button { dismiss() } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 14, weight: .bold))
                    .foregroundStyle(Theme.text)
                    .frame(width: 34, height: 34)
                    .background(Circle().fill(Theme.raised))
            }
            .buttonStyle(.plain)
            .disabled(export.running)
            .accessibilityLabel("Fermer")
        }
    }

    // MARK: - Gauge Card (Design 2)

    private var loadingCard: some View {
        let palette = CoverPalette.forItem(name: game.name, iconData: game.icon)
        return HStack(spacing: 10) {
            ProgressView().tint(palette.bright)
            Text("Calcul de la taille du paquet…")
                .font(Theme.body(13))
                .foregroundStyle(Theme.muted)
        }
        .padding(16)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).fill(Theme.surface))
    }

    private func gaugeCard(_ plan: ExportPlanInfo) -> some View {
        let palette = CoverPalette.forItem(name: game.name, iconData: game.icon)
        let t = totals
        let free = Engine.freeBytes
        let short = free < t.needed + (64 << 20)
        let overSideload = t.total > sideloadLimit

        let appBytes = max(0, plan.app)
        let romfsBytes = (withoutRomfs && plan.canOmitRomfs) ? 0 : (embed && plan.romfsKind == "descriptor2" ? plan.romfsImageLen : plan.romfs)
        let gameBytes = max(0, plan.game + romfsBytes + (withSystem ? plan.systemBytes : 0))
        let shadersBytes = withoutShaders ? 0 : max(0, plan.shaders)
        let sum = max(1, appBytes + gameBytes + shadersBytes)

        let statusText: String
        let statusTone: Color
        if short {
            statusText = String(localized: "Espace libre insuffisant")
            statusTone = Theme.error
        } else if overSideload {
            statusText = String(localized: "Au-delà de 4 Go")
            statusTone = Theme.warn
        } else {
            statusText = String(localized: "Compatible SideStore (< 4 Go)")
            statusTone = Theme.ok
        }

        return VStack(alignment: .leading, spacing: 12) {
            HStack(alignment: .center, spacing: 8) {
                Text(byteText(t.total))
                    .font(Theme.display(26, .bold))
                    .foregroundStyle(Theme.text)
                    .minimumScaleFactor(0.75)
                    .lineLimit(1)
                Spacer(minLength: 4)
                Text(statusText)
                    .font(Theme.display(11, .bold))
                    .foregroundStyle(statusTone)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 5)
                    .background(Capsule().fill(statusTone.opacity(0.16)))
            }

            GeometryReader { geo in
                let w = max(1, geo.size.width)
                let appW = w * CGFloat(appBytes) / CGFloat(sum) * 0.72
                let gameW = w * CGFloat(gameBytes) / CGFloat(sum) * 0.72
                let shW = w * CGFloat(shadersBytes) / CGFloat(sum) * 0.72
                ZStack(alignment: .leading) {
                    Capsule().fill(Theme.raised)
                    HStack(spacing: 2) {
                        if appBytes > 0 {
                            RoundedRectangle(cornerRadius: 4, style: .continuous)
                                .fill(palette.bright)
                                .frame(width: max(6, appW))
                        }
                        if gameBytes > 0 {
                            RoundedRectangle(cornerRadius: 4, style: .continuous)
                                .fill(Color(hex: 0x3B82F6))
                                .frame(width: max(6, gameW))
                        }
                        if shadersBytes > 0 {
                            RoundedRectangle(cornerRadius: 4, style: .continuous)
                                .fill(Color(hex: 0xA855F7))
                                .frame(width: max(6, shW))
                        }
                    }
                    .clipShape(Capsule())
                }
            }
            .frame(height: 12)

            HStack(spacing: 12) {
                legendDot(color: palette.bright, label: "Lecteur", value: byteText(appBytes))
                legendDot(color: Color(hex: 0x3B82F6), label: "Jeu", value: byteText(gameBytes))
                if shadersBytes > 0 {
                    legendDot(color: Color(hex: 0xA855F7), label: "Shaders", value: byteText(shadersBytes))
                }
                Spacer(minLength: 2)
                Text("Libre : \(byteText(free))")
                    .font(Theme.body(11, .semibold))
                    .foregroundStyle(short ? Theme.error : Theme.muted)
            }
            .lineLimit(1)
            .minimumScaleFactor(0.8)
        }
        .padding(16)
        .background(
            RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous)
                .fill(Theme.surface)
                .overlay(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).strokeBorder(Theme.line))
        )
    }

    private func legendDot(color: Color, label: LocalizedStringKey, value: String) -> some View {
        HStack(spacing: 5) {
            Circle().fill(color).frame(width: 7, height: 7)
            Text(label).font(Theme.body(11, .medium)).foregroundStyle(Theme.muted)
        }
        .accessibilityLabel(value)
    }

    // MARK: - Signature & Entitlements (Design 2)

    private var signatureAndEntitlementsCard: some View {
        let palette = CoverPalette.forItem(name: game.name, iconData: game.icon)
        return VStack(alignment: .leading, spacing: 12) {
            SectionLabel(title: "Signature & Entitlements")

            HStack(spacing: 8) {
                ForEach(ExportSettings.Signing.allCases) { mode in
                    let selected = signing == mode
                    let off = mode == .certificate && !identity
                    Button {
                        if !off { signing = mode }
                    } label: {
                        HStack(spacing: 8) {
                            Image(systemName: selected ? "largecircle.fill.circle" : "circle")
                                .font(.system(size: 15, weight: .semibold))
                                .foregroundStyle(off ? Theme.dim : (selected ? palette.bright : Theme.muted))
                            VStack(alignment: .leading, spacing: 1) {
                                Text(mode == .adhoc ? "Ad hoc" : "Certificat .p12")
                                    .font(Theme.body(13, .semibold))
                                    .foregroundStyle(off ? Theme.dim : Theme.text)
                                Text(mode == .adhoc ? "LiveContainer / SideStore" : (identity ? "Signé avec ton .p12" : "Aucun .p12 importé"))
                                    .font(Theme.body(10))
                                    .foregroundStyle(Theme.dim)
                                    .lineLimit(1)
                            }
                            Spacer(minLength: 0)
                        }
                        .padding(10)
                        .background(
                            RoundedRectangle(cornerRadius: 12, style: .continuous)
                                .fill(selected ? palette.bright.opacity(0.12) : Theme.raised)
                                .overlay(
                                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                                        .strokeBorder(selected ? palette.bright.opacity(0.65) : Theme.line, lineWidth: 1)
                                )
                        )
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("export-sheet-\(mode.rawValue)")
                }
            }

            if signing == .adhoc {
                VStack(alignment: .leading, spacing: 8) {
                    HStack(spacing: 6) {
                        Text("Entitlements mémoire inclus")
                            .font(Theme.body(12, .semibold))
                            .foregroundStyle(Theme.muted)
                        InfoHintButton(
                            title: "Entitlements de l'IPA",
                            message: "Ces droits permettent à iOS d'allouer davantage de mémoire RAM au jeu (Increased Memory Limit, Extended Virtual Addressing, Debugging Memory Limit). En signature ad hoc, ils sont écrits dans l'exécutable ; LiveContainer ou un certificat développeur compatible peut ensuite les conserver."
                        )
                    }

                    FlowLayout(spacing: 8) {
                        entitlementChip(
                            title: "Increased Memory",
                            on: $entitlements.increasedMemory
                        )
                        entitlementChip(
                            title: "Extended Virtual Addr",
                            on: $entitlements.extendedVirtualAddressing
                        )
                        entitlementChip(
                            title: "Debugging Memory",
                            on: $entitlements.debuggingMemory
                        )
                    }
                }

                HStack(alignment: .top, spacing: 8) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(Theme.warn)
                        .padding(.top, 1)
                    Text("Si ton certificat ou compte Apple (compte gratuit, SideStore, AltStore) n'est pas compatible avec ces entitlements, l'installation ou le lancement de l'IPA échouera. Désactive-les en cas de refus.")
                        .font(Theme.body(11))
                        .foregroundStyle(Theme.warn)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(
                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                        .fill(Theme.warn.opacity(0.12))
                        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.warn.opacity(0.32), lineWidth: 1))
                )
            } else {
                Text("En signature .p12, les entitlements appliqués sont ceux de ton profil de provisionnement.")
                    .font(Theme.body(11))
                    .foregroundStyle(Theme.muted)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(16)
        .background(
            RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous)
                .fill(Theme.surface)
                .overlay(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).strokeBorder(Theme.line))
        )
    }

    private func entitlementChip(title: String, on: Binding<Bool>) -> some View {
        let palette = CoverPalette.forItem(name: game.name, iconData: game.icon)
        return Button {
            withAnimation(.snappy(duration: 0.16)) { on.wrappedValue.toggle() }
        } label: {
            HStack(spacing: 6) {
                Image(systemName: on.wrappedValue ? "checkmark.circle.fill" : "circle")
                    .font(.system(size: 12, weight: .bold))
                Text(title)
                    .font(Theme.body(12, .semibold))
            }
            .foregroundStyle(on.wrappedValue ? palette.bright : Theme.muted)
            .padding(.horizontal, 11)
            .padding(.vertical, 7)
            .background(
                Capsule().fill(on.wrappedValue ? palette.bright.opacity(0.16) : Theme.raised)
                    .overlay(Capsule().strokeBorder(on.wrappedValue ? palette.bright.opacity(0.6) : Theme.line, lineWidth: 1))
            )
        }
        .buttonStyle(.plain)
    }

    // MARK: - Sauvegarde NAS

    /// The NAS a save can be sent to (key pinned, secret stored): the ones the exported app can take.
    private var nasTargets: [GameSource] { uploads.targets.filter { $0.kind == .sftp } }

    private var nasCard: some View {
        let palette = CoverPalette.forItem(name: game.name, iconData: game.icon)
        let chosen = nasTargets.first { $0.id == nasSourceId }
        return VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 6) {
                SectionLabel(title: "Sauvegarde NAS dans l'IPA")
                InfoHintButton(
                    title: "Sauvegarde NAS dans l'app exportée",
                    message: "L'app exportée envoie ses sauvegardes sur cette NAS (dossier SaveBackups) après chaque partie, sans la reconfigurer : son adresse et la clé du serveur déjà vérifiée vont dans l'IPA. Sans le mot de passe dans l'IPA, l'app exportée le demande une seule fois et le garde dans son Trousseau."
                )
                Spacer(minLength: 4)
                if chosen != nil {
                    badge(String(localized: "Inclus dans l'IPA"), tint: palette.bright)
                }
            }
            Text(chosen != nil
                 ? "L'adresse et la clé de cette NAS seront incluses dans l'IPA exporté pour synchroniser tes sauvegardes."
                 : "Optionnel : inclut ta NAS dans l'IPA exporté pour que l'app autonome envoie ses sauvegardes après chaque partie.")
                .font(Theme.body(12))
                .foregroundStyle(Theme.muted)
                .fixedSize(horizontal: false, vertical: true)
            HStack {
                Text("Inclure une NAS").font(Theme.body(14, .medium)).foregroundStyle(Theme.text)
                Spacer()
                Picker("Inclure une NAS", selection: $nasSourceId) {
                    Text("Ne pas inclure").tag("")
                    ForEach(nasTargets) { s in Text(verbatim: s.name).tag(s.id) }
                }
                .pickerStyle(.menu)
                .tint(palette.bright)
                .accessibilityIdentifier("export-nas-picker")
            }
            if let chosen {
                Text(verbatim: chosen.sftp?.label ?? chosen.location)
                    .font(.system(size: 11, design: .monospaced)).foregroundStyle(Theme.dim)
                Toggle(isOn: $nasWithSecret) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Inclure le mot de passe dans l'IPA").font(Theme.body(14, .medium)).foregroundStyle(Theme.text)
                        Text(nasWithSecret
                             ? "Le mot de passe (ou la clé) de la NAS est écrit dans l'IPA : ne partage jamais cet IPA."
                             : "L'app exportée demandera le mot de passe une fois.")
                            .font(Theme.body(11))
                            .foregroundStyle(nasWithSecret ? Theme.warn : Theme.dim)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                .toggleStyle(SwitchToggleStyle(tint: palette.bright))
                .accessibilityIdentifier("export-nas-secret-toggle")
            }
        }
        .padding(16)
        .background(
            RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous)
                .fill(Theme.surface)
                .overlay(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).strokeBorder(chosen != nil ? palette.bright.opacity(0.45) : Theme.line))
        )
    }

    // MARK: - Package Options (Design 2)

    private func packageOptionsCard(_ plan: ExportPlanInfo) -> some View {
        let palette = CoverPalette.forItem(name: game.name, iconData: game.icon)
        let with = plan.totals(embedding: embed, withoutShaders: false, withoutRomfs: withoutRomfs, withSystem: withSystem).total
        let without = plan.totals(embedding: embed, withoutShaders: true, withoutRomfs: withoutRomfs, withSystem: withSystem).total
        // a DirectArchive game's IPA only loses its small index: « sans » spares the image only when it would have been embedded
        let romfsSaved = plan.romfsKind == "descriptor2" ? (embed ? plan.romfsImageLen : 0) : plan.romfs

        return VStack(alignment: .leading, spacing: 12) {
            SectionLabel(title: "Options du paquet")

            if !(withoutRomfs && plan.canOmitRomfs) {
                switch plan.romfsKind {
                case "full":
                    HStack(spacing: 8) {
                        Text("Fichiers du jeu")
                            .font(Theme.body(14, .medium))
                            .foregroundStyle(Theme.text)
                        Spacer()
                        badge(byteText(plan.romfsImageLen), tint: palette.bright)
                    }
                case "descriptor2":
                    Toggle(isOn: $embed) {
                        VStack(alignment: .leading, spacing: 2) {
                            HStack(spacing: 6) {
                                Text("Fichiers du jeu")
                                    .font(Theme.body(14, .medium))
                                    .foregroundStyle(Theme.text)
                                badge(embed ? byteText(plan.romfsImageLen) : "DirectArchive", tint: Theme.muted)
                            }
                            Text(embed
                                 ? "Image complète autonome copiée dans l'IPA (sans prod.keys)."
                                 : "Index léger seul : place le jeu et prod.keys dans l'app exportée.")
                                .font(Theme.body(11))
                                .foregroundStyle(Theme.dim)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                    }
                    .toggleStyle(SwitchToggleStyle(tint: palette.bright))
                    .accessibilityIdentifier("export-embed-toggle")
                case "descriptor1":
                    VStack(alignment: .leading, spacing: 3) {
                        HStack {
                            Text("Fichiers du jeu")
                                .font(Theme.body(14, .medium))
                                .foregroundStyle(Theme.text)
                            Spacer()
                            badge("DirectArchive · .nup", tint: Theme.muted)
                        }
                        Text("Importe \(plan.containers.first ?? String(localized: "le .nup")) dans l'app exportée, avec son bouton d'import.")
                            .font(Theme.body(11))
                            .foregroundStyle(Theme.dim)
                    }
                default:
                    EmptyView()
                }
            }

            if plan.canOmitRomfs {
                if !withoutRomfs { Divider().overlay(Theme.line) }
                Toggle(isOn: $withoutRomfs) {
                    VStack(alignment: .leading, spacing: 2) {
                        HStack(spacing: 6) {
                            Text("Sans RomFS.img")
                                .font(Theme.body(14, .medium))
                                .foregroundStyle(Theme.text)
                            InfoHintButton(
                                title: "Exporter sans RomFS.img",
                                message: "Exclut l'image RomFS.img de l'IPA pour réduire fortement sa taille (utile pour les gros jeux comme Fast Fusion). L'app exportée te proposera d'importer RomFS.img au premier lancement."
                            )
                            if romfsSaved > 0 {
                                badge("−\(byteText(romfsSaved))", tint: Theme.ok)
                            }
                        }
                        Text(romfsToggleText(plan))
                            .font(Theme.body(11))
                            .foregroundStyle(Theme.dim)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                .toggleStyle(SwitchToggleStyle(tint: palette.bright))
                .disabled(plan.romfsKind == "descriptor2" && !Engine.keysPresent && !withoutRomfs)
                .accessibilityIdentifier("export-no-romfs-toggle")
                if withoutRomfs, plan.romfsKind == "descriptor2", !Engine.keysPresent {
                    Text("prod.keys absent : impossible d'écrire RomFS.img.")
                        .font(Theme.body(11))
                        .foregroundStyle(Theme.warn)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }

            if plan.systemBytes > 0 {
                Divider().overlay(Theme.line)
                Toggle(isOn: $withSystem) {
                    VStack(alignment: .leading, spacing: 2) {
                        HStack(spacing: 6) {
                            Text("Mii et archives système")
                                .font(Theme.body(14, .medium))
                                .foregroundStyle(Theme.text)
                            badge("+\(byteText(plan.systemBytes))", tint: Theme.muted)
                        }
                        Text("Ceux que tu as importés dans iBuilderNX : utiles aux jeux qui montrent des Mii ou lisent les polices de la console.")
                            .font(Theme.body(11))
                            .foregroundStyle(Theme.dim)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                .toggleStyle(SwitchToggleStyle(tint: palette.bright))
                .accessibilityIdentifier("export-system-toggle")
            }

            Divider().overlay(Theme.line)

            Toggle(isOn: $withoutShaders) {
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 6) {
                        Text("Sans les shaders")
                            .font(Theme.body(14, .medium))
                            .foregroundStyle(Theme.text)
                        InfoHintButton(
                            title: "Exporter sans les shaders",
                            message: "Exclut la bibliothèque de shaders précompilés de l'IPA pour passer sous la limite des 4 Go. Le pack « \(game.id.uppercased()).shaders.tar » est écrit à côté de l'IPA, dans Fichiers › iBuilderNX › Exports › \(ExportedGame.companionFolderName(name: game.name, titleId: game.id)) : importe-le dans l'app exportée avant de jouer."
                        )
                        if plan.shadersSaved > 0 {
                            badge("−\(byteText(plan.shadersSaved))", tint: Theme.ok)
                        }
                    }
                    Text(withoutShaders
                         ? "IPA allégé (\(byteText(without)) au lieu de \(byteText(with))) : le pack .shaders.tar est écrit dans Exports/\(ExportedGame.companionFolderName(name: game.name, titleId: game.id))/, à importer dans l'app exportée."
                         : "Shaders inclus (\(byteText(plan.shadersSaved))) : le jeu se lance immédiatement.")
                        .font(Theme.body(11))
                        .foregroundStyle(Theme.dim)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .toggleStyle(SwitchToggleStyle(tint: palette.bright))
            .accessibilityIdentifier("export-no-shaders-toggle")

            if withoutShaders, !ShaderPackTransfer.hasInstalledPack(titleID: game.id, flags: game.flags) {
                Text("Aucun pack de shaders à exporter pour ce jeu : construis ou prépare les shaders d'abord.")
                    .font(Theme.body(11))
                    .foregroundStyle(Theme.warn)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(16)
        .background(
            RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous)
                .fill(Theme.surface)
                .overlay(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).strokeBorder(Theme.line))
        )
    }

    /// The plan is asked as a reference export: with the game's image in the IPA, or written beside it (« Sans RomFS.img » for a .nsp/.xci game: the exported app then asks
    /// only for RomFS.img), its « importe le jeu » warning does not apply.
    private func shownWarnings(_ plan: ExportPlanInfo) -> [String] {
        let unfinished = plan.unfinishedShadersText.map { [$0] } ?? []
        let gameGoes = plan.romfsKind == "descriptor2" && (withoutRomfs || embed)
        return unfinished + plan.otherWarnings.filter { !(gameGoes && ExportPlanInfo.saysGameStaysOut($0)) }.map(ExportPlanInfo.shown)
    }

    private func romfsToggleText(_ plan: ExportPlanInfo) -> String {
        let folder = ExportedGame.companionFolderName(name: game.name, titleId: game.id)
        switch (withoutRomfs, plan.romfsKind == "descriptor2") {
        case (true, true):
            return String(localized: "RomFS.img complet écrit dans Exports/\(folder)/ : importe-le dans l'app exportée, sans le jeu ni prod.keys.")
        case (true, false):
            return String(localized: "RomFS.img exclu de l'IPA et placé dans Exports/\(folder)/ : importe-le dans l'app exportée avant de jouer.")
        case (false, true) where !embed:
            return String(localized: "Index léger seul : place le jeu et prod.keys dans l'app exportée.")
        default:
            return String(localized: "RomFS.img inclus dans l'IPA.")
        }
    }

    /// Saves a file of the export folder elsewhere (Fichiers, a drive) for the exported app to import.
    private func companionSaveButton(_ url: URL, title: LocalizedStringKey, icon: String, tint: Color) -> some View {
        Button {
            ExportDocumentPresenter.shared.present(url: url) { ok, msg in
                if let msg { fileSaveFeedback = (msg, ok) }
            }
        } label: {
            HStack(spacing: 6) {
                Image(systemName: icon).font(.system(size: 13, weight: .semibold))
                Text(title).font(Theme.body(13, .semibold))
            }
            .foregroundStyle(tint)
            .frame(maxWidth: .infinity)
            .frame(height: 40)
            .background(Capsule().fill(tint.opacity(0.14)))
            .overlay(Capsule().strokeBorder(tint.opacity(0.5)))
        }
        .buttonStyle(.plain)
    }

    private func badge(_ text: String, tint: Color) -> some View {
        Text(text)
            .font(Theme.display(10, .bold))
            .foregroundStyle(tint)
            .padding(.horizontal, 8)
            .padding(.vertical, 3)
            .background(Capsule().fill(tint.opacity(0.14)))
    }

    // MARK: - Progress & Warnings

    private var progressCard: some View {
        let palette = CoverPalette.forItem(name: game.name, iconData: game.icon)
        return VStack(alignment: .leading, spacing: 8) {
            SectionHeader(title: export.result != nil ? "Terminé" : (export.failure != nil ? "Échec" : "Export"), caption: export.phase)
            if export.running {
                ProgressView(value: export.fraction).tint(palette.bright)
            }
            if let url = export.result {
                InfoRow(label: "Fichier", value: url.lastPathComponent, mono: true)
                InfoRow(label: "Taille", value: byteText(export.resultSize), mono: true, tint: Theme.ok)
                ForEach(export.resultNotes, id: \.self) { n in
                    Text(n).font(.hyper(11)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                }
                if let folder = export.resultFolder {
                    InfoRow(label: "Dossier", value: "Exports/\(folder.lastPathComponent)/", mono: true)
                    Text("À importer dans l'app exportée (Fichiers › Sur mon \(DeviceCompat.deviceWord) › iBuilderNX › Exports › \(folder.lastPathComponent)) : avec ses boutons d'import.")
                        .font(.hyper(11)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                }
                if export.resultOmittedRomfs, let romfsURL = export.resultRomfs, FileManager.default.fileExists(atPath: romfsURL.path) {
                    companionSaveButton(romfsURL, title: "Enregistrer RomFS.img", icon: "externaldrive.badge.plus", tint: palette.bright)
                }
                if let pack = export.resultShaderPack, FileManager.default.fileExists(atPath: pack.path) {
                    companionSaveButton(pack, title: "Enregistrer le pack de shaders", icon: "cpu", tint: palette.bright)
                }
                if let fileSaveFeedback {
                    Text(fileSaveFeedback.text)
                        .font(Theme.body(12, .medium))
                        .foregroundStyle(fileSaveFeedback.ok ? Theme.ok : Theme.error)
                        .fixedSize(horizontal: false, vertical: true)
                }
                let runningUploads = uploads.running(UploadStore.key(file: url, kind: .export))
                if let job = runningUploads.first {
                    HStack(spacing: 8) {
                        ProgressView(value: job.state.fraction).tint(palette.bright)
                        Text("\(Int((job.state.fraction * 100).rounded())) %")
                            .font(Theme.body(11, .semibold))
                            .foregroundStyle(palette.bright)
                            .monospacedDigit()
                    }
                    .padding(.top, 2)
                } else if let res = uploads.last,
                          res.key == UploadStore.key(file: url, kind: .export),
                          let completedAt = export.resultCompletedAt,
                          res.date >= completedAt {
                    Text(res.text)
                        .font(Theme.body(12, .medium))
                        .foregroundStyle(res.ok ? Theme.ok : Theme.error)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            if let f = export.failure {
                Text(f).font(.hyper(12)).foregroundStyle(Theme.error).fixedSize(horizontal: false, vertical: true)
            }
            if !export.lines.isEmpty && export.result == nil {
                LogPane(title: "Log", source: .text(export.lines.joined(separator: "\n")), maxLines: 8)
            }
        }
        .padding(16)
        .background(
            RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous)
                .fill(Theme.surface)
                .overlay(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).strokeBorder(Theme.line))
        )
    }

    private func warningsCard(_ warnings: [String]) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            ForEach(warnings, id: \.self) { w in
                Text(w)
                    .font(Theme.body(11))
                    .foregroundStyle(Theme.warn)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 14, style: .continuous).fill(Theme.warn.opacity(0.10)))
    }

    // MARK: - Sticky Bottom CTA (Design 1)

    private var bottomCTA: some View {
        let palette = CoverPalette.forItem(name: game.name, iconData: game.icon)
        return VStack(spacing: 0) {
            if export.running {
                CapsuleButton(title: "Annuler l'export", symbol: "xmark", kind: .destructive, height: 52, font: 15) {
                    export.cancel()
                }
            } else if let url = export.result {
                let isUploading = uploads.isRunning(file: url, kind: .export)
                HStack(spacing: 8) {
                    Button {
                        ExportDocumentPresenter.shared.present(url: url) { ok, msg in
                            if let msg { fileSaveFeedback = (msg, ok) }
                        }
                    } label: {
                        HStack(spacing: 6) {
                            Image(systemName: "folder.badge.plus").font(.system(size: 13, weight: .semibold))
                            Text("Enregistrer").font(Theme.body(13, .semibold)).lineLimit(1).minimumScaleFactor(0.75)
                        }
                        .foregroundStyle(palette.onAccent)
                        .frame(maxWidth: .infinity)
                        .frame(height: 50)
                        .background(Capsule().fill(palette.bright))
                    }
                    .buttonStyle(.plain)

                    if uploads.targets.count == 1, let target = uploads.targets.first {
                        Button {
                            uploads.upload(file: url, kind: .export, title: url.lastPathComponent, to: target.id)
                        } label: {
                            HStack(spacing: 6) {
                                Image(systemName: "icloud.and.arrow.up").font(.system(size: 13, weight: .semibold))
                                Text("NAS").font(Theme.body(13, .semibold)).lineLimit(1).minimumScaleFactor(0.75)
                            }
                            .foregroundStyle(Theme.text)
                            .frame(maxWidth: .infinity)
                            .frame(height: 50)
                            .background(Capsule().fill(Theme.raised))
                            .overlay(Capsule().strokeBorder(Theme.edge))
                            .opacity(isUploading ? 0.5 : 1)
                        }
                        .buttonStyle(.plain)
                        .disabled(isUploading)
                    } else if uploads.targets.count > 1 {
                        Menu {
                            ForEach(uploads.targets) { target in
                                Button(target.name) {
                                    uploads.upload(file: url, kind: .export, title: url.lastPathComponent, to: target.id)
                                }
                            }
                        } label: {
                            HStack(spacing: 6) {
                                Image(systemName: "icloud.and.arrow.up").font(.system(size: 13, weight: .semibold))
                                Text("NAS").font(Theme.body(13, .semibold)).lineLimit(1).minimumScaleFactor(0.75)
                            }
                            .foregroundStyle(Theme.text)
                            .frame(maxWidth: .infinity)
                            .frame(height: 50)
                            .background(Capsule().fill(Theme.raised))
                            .overlay(Capsule().strokeBorder(Theme.edge))
                            .opacity(isUploading ? 0.5 : 1)
                        }
                        .disabled(isUploading)
                    }

                    Button { ask() } label: {
                        HStack(spacing: 6) {
                            Image(systemName: "arrow.clockwise").font(.system(size: 13, weight: .semibold))
                            Text("Ré-exporter").font(Theme.body(13, .semibold)).lineLimit(1).minimumScaleFactor(0.75)
                        }
                        .foregroundStyle(Theme.text)
                        .frame(maxWidth: .infinity)
                        .frame(height: 50)
                        .background(Capsule().fill(Theme.raised))
                        .overlay(Capsule().strokeBorder(Theme.edge))
                        .opacity(canExport ? 1 : 0.45)
                    }
                    .buttonStyle(.plain)
                    .disabled(!canExport)
                }
            } else {
                let label = export.plan == nil
                    ? String(localized: "Exporter l'IPA")
                    : String(localized: "Exporter l'IPA (\(byteText(totals.total)))")
                Button { ask() } label: {
                    HStack(spacing: 7) {
                        Image(systemName: "square.and.arrow.down").font(.system(size: 14, weight: .semibold))
                        Text(label).font(Theme.body(15, .semibold)).lineLimit(1).minimumScaleFactor(0.75)
                    }
                    .foregroundStyle(palette.onAccent)
                    .padding(.horizontal, 18)
                    .frame(maxWidth: .infinity)
                    .frame(height: 52)
                    .background(Capsule().fill(palette.bright))
                    .opacity(canExport ? 1 : 0.45)
                }
                .buttonStyle(.plain)
                .disabled(!canExport)
                .accessibilityIdentifier("export-go")
            }
        }
        .padding(.horizontal, Theme.inset)
        .padding(.vertical, 10)
        .background(.ultraThinMaterial)
    }

    // MARK: - Logic

    private var totals: (total: Int64, needed: Int64) {
        export.plan?.totals(embedding: embed, withoutShaders: withoutShaders, withoutRomfs: withoutRomfs, withSystem: withSystem) ?? (0, 0)
    }

    /// Above it, the export asks first.
    private let askAbove: Int64 = 2 << 30

    private var bigText: String {
        String(localized: "L'IPA fera environ \(byteText(totals.total)) et l'export en écrit jusqu'à \(byteText(totals.needed)) en comptant les fichiers temporaires.")
    }

    /// The export, after what it has to ask: an unfinished shader library no translator completes, a big IPA.
    private func ask() {
        if let plan = export.plan, !plan.translates, plan.unfinishedShadersText != nil { confirmUnfinished = true } else if totals.total > askAbove { confirmBig = true } else { go() }
    }

    private var canExport: Bool {
        export.plan != nil && !export.running && !export.preparing && !chain.running
            && (signing == .adhoc || identity)
            && Engine.freeBytes >= totals.needed + (64 << 20)
            && !(withoutRomfs && export.plan?.romfsKind == "descriptor2" && !Engine.keysPresent)
    }

    private func go() {
        fileSaveFeedback = nil
        export.start(
            game: game,
            signing: signing,
            embed: embed,
            withoutShaders: withoutShaders,
            withoutRomfs: (export.plan?.canOmitRomfs ?? false) && withoutRomfs,
            withSystem: withSystem && (export.plan?.systemBytes ?? 0) > 0,
            entitlements: entitlements,
            nasLink: nasSourceId.isEmpty ? nil : NASLink.make(sourceId: nasSourceId, withSecret: nasWithSecret)
        )
    }

    private func reload() async {
        identity = ExportSettings.identityPresent
        if signing == .certificate && !identity { signing = .adhoc }
        await export.loadPlan(game: game, signing: signing)
        if !(export.plan?.canOmitRomfs ?? false) {
            withoutRomfs = false
        }
        if let p = export.plan, !didDefault {
            didDefault = true
            if p.romfsKind == "descriptor2", !embed, p.romfsImageLen <= embedDefaultLimit {
                embed = p.romfsImageLen <= embedDefaultLimit && Engine.keysPresent
            }
        }
        // RomFS first: leaving the game's files out may be enough to fit, and the shaders then stay in the IPA
        if let p = export.plan, !didDefaultRomfs {
            didDefaultRomfs = true
            if p.romfsKind == "full" && p.totals(embedding: embed, withoutShaders: false, withoutRomfs: false).total > sideloadLimit {
                withoutRomfs = true
            }
            // a DirectArchive game not embedded would otherwise ship as a reference (the .nsp/.xci and prod.keys in the exported app):
            // with the keys here, write its RomFS.img beside the IPA instead, the only file the exported app then asks for
            if p.romfsKind == "descriptor2" && !embed && Engine.keysPresent {
                withoutRomfs = true
            }
        }
        if let p = export.plan, !didDefaultShaders {
            didDefaultShaders = true
            withoutShaders = p.totals(embedding: embed, withoutShaders: false, withoutRomfs: withoutRomfs).total > sideloadLimit
        }
    }

    private func note(_ text: Text, _ tint: Color) -> some View {
        text.font(.hyper(12)).foregroundStyle(tint).fixedSize(horizontal: false, vertical: true)
    }
}

/// Simple wrapping horizontal layout for entitlement chips.
private struct FlowLayout: Layout {
    var spacing: CGFloat = 8

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let maxW = proposal.width ?? .infinity
        var x: CGFloat = 0
        var y: CGFloat = 0
        var rowH: CGFloat = 0
        for s in subviews {
            let sz = s.sizeThatFits(.unspecified)
            if x > 0 && x + sz.width > maxW {
                x = 0
                y += rowH + spacing
                rowH = 0
            }
            x += sz.width + spacing
            rowH = max(rowH, sz.height)
        }
        return CGSize(width: maxW.isFinite ? maxW : x, height: y + rowH)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var x = bounds.minX
        var y = bounds.minY
        var rowH: CGFloat = 0
        for s in subviews {
            let sz = s.sizeThatFits(.unspecified)
            if x > bounds.minX && x + sz.width > bounds.maxX {
                x = bounds.minX
                y += rowH + spacing
                rowH = 0
            }
            s.place(at: CGPoint(x: x, y: y), proposal: ProposedViewSize(sz))
            x += sz.width + spacing
            rowH = max(rowH, sz.height)
        }
    }
}

/// Presents `UIDocumentPickerViewController(forExporting:asCopy:)` directly from the top UIViewController
/// (embedding a document picker inside a SwiftUI `.sheet` prevents `viewDidAppear` on real devices).
@MainActor
private final class ExportDocumentPresenter: NSObject, UIDocumentPickerDelegate, UIAdaptivePresentationControllerDelegate {
    static let shared = ExportDocumentPresenter()
    private var completion: ((Bool, String?) -> Void)?
    private weak var presented: UIDocumentPickerViewController?

    func present(url: URL, completion: @escaping (Bool, String?) -> Void) {
        if let p = presented, p.presentingViewController == nil {
            self.completion = nil
            self.presented = nil
        }
        guard presented == nil else { return }
        guard let host = TopPresenter.topViewController(), !host.isBeingDismissed else {   // the top of the stack: it presents nothing
            completion(false, String(localized: "Impossible d'ouvrir le sélecteur Fichiers."))
            return
        }
        let picker = UIDocumentPickerViewController(forExporting: [url], asCopy: true)
        picker.delegate = self
        picker.presentationController?.delegate = self
        self.completion = completion
        self.presented = picker
        host.present(picker, animated: true)
    }

    func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) {
        let cb = completion
        completion = nil
        presented = nil
        cb?(true, String(localized: "Fichier enregistré dans Fichiers."))
    }

    func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) {
        completion = nil
        presented = nil
    }

    func presentationControllerDidDismiss(_ presentationController: UIPresentationController) {
        completion = nil
        presented = nil
    }
}

/// The small export button laid over a built game's card (Library).
struct ExportBadge: View {
    let action: () -> Void
    var body: some View {
        Button(action: action) {
            Image(systemName: "square.and.arrow.up.circle.fill")
                .font(.system(size: 26))
                .foregroundStyle(.white, Theme.tint)
                .padding(6)
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Exporter en IPA")
        .accessibilityIdentifier("export-badge")
    }
}
