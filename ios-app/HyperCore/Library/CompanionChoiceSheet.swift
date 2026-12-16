import SwiftUI

/// « Mises à jour et DLC »: presented once at the root (every layout: iPhone, landscape console, iPad: the modifier is on the root's content)
/// whenever `SourceStore.companionChoice` is set: a base game asked for while its source holds updates / DLCs not on this device yet
/// (whichever view called `download`), or « Ajouter mise à jour ou DLC… › Depuis le NAS ».  Observes the store itself, like `TransferFailureAlert`.
struct CompanionChoicePresenter: ViewModifier {
    @ObservedObject private var sources = SourceStore.shared

    func body(content: Content) -> some View {
        content.sheet(item: Binding(
            get: { sources.deferCompanionChoice ? nil : sources.companionChoice },
            set: { if $0 == nil, !sources.deferCompanionChoice { sources.cancelCompanionChoice() } }
        ), onDismiss: { sources.companionSheetUp = false }) { choice in
            CompanionChoiceSheet(choice: choice).id(choice.id)
                .onAppear { sources.companionSheetUp = true }
        }
    }
}

/// The updates and DLCs of a game that the sources hold, a toggle each, grouped, with their size and source and the total: the newest update
/// and every DLC checked when it opens (`CompanionChoiceLogic.defaultSelection`).  « Jeu seul » only when a base game is being downloaded.
struct CompanionChoiceSheet: View {
    let choice: SourceStore.CompanionChoice
    @Environment(\.dismiss) private var dismiss
    @State private var selected: Set<String>
    private let updates: [CompanionChoiceLogic.Entry]
    private let dlcs: [CompanionChoiceLogic.Entry]

    init(choice: SourceStore.CompanionChoice) {
        self.choice = choice
        let ordered = CompanionChoiceLogic.ordered(choice.entries)
        updates = ordered.updates
        dlcs = ordered.dlcs
        _selected = State(initialValue: CompanionChoiceLogic.defaultSelection(choice.entries))
    }

    private var total: Int64 {
        CompanionChoiceLogic.totalBytes(base: choice.base?.size ?? 0, entries: choice.entries, selected: selected)
    }

    private var chosen: [RemoteFile] { choice.companions.filter { selected.contains($0.id) } }

    var body: some View {
        ZStack(alignment: .bottom) {
            Theme.sheet.ignoresSafeArea()
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    HStack(alignment: .top) {
                        VStack(alignment: .leading, spacing: 3) {
                            Text("Mises à jour et DLC").font(Theme.display(22, .bold)).foregroundStyle(Theme.text)
                            Text(verbatim: Shelf.clean(choice.title)).font(Theme.body(13)).foregroundStyle(Theme.dim).lineLimit(2)
                        }
                        Spacer()
                        RoundIconButton(symbol: "xmark", size: 36, label: "Annuler") { cancel() }
                    }
                    (choice.base != nil
                        ? Text("Choisis ce qui est téléchargé avec le jeu. Le reste reste sur le NAS : « Ajouter mise à jour ou DLC… » le propose plus tard.")
                        : Text("Choisis ce qui est téléchargé pour ce jeu depuis le NAS."))
                        .font(Theme.body(13)).foregroundStyle(Theme.muted)

                    if !updates.isEmpty {
                        SectionLabel(title: "Mises à jour")
                        GroupCard {
                            ForEach(Array(updates.enumerated()), id: \.element.id) { i, e in
                                if i > 0 { Hairline() }
                                row(e)
                            }
                        }
                    }
                    if !dlcs.isEmpty {
                        SectionLabel(title: "DLC")
                        GroupCard {
                            ForEach(Array(dlcs.enumerated()), id: \.element.id) { i, e in
                                if i > 0 { Hairline() }
                                row(e)
                            }
                        }
                    }
                    HStack {
                        Text("Total à télécharger").font(Theme.body(14, .semibold)).foregroundStyle(Theme.text)
                        Spacer()
                        Text(verbatim: byteText(total)).font(Theme.body(14, .semibold)).foregroundStyle(Theme.text)
                    }
                    .padding(.horizontal, 4)
                    .accessibilityElement(children: .combine)
                }
                .padding(.horizontal, 20)
                .padding(.top, 16)
                .padding(.bottom, 150)
            }
            .scrollIndicators(.hidden)

            VStack(spacing: 8) {
                CapsuleButton(title: "Télécharger", symbol: "icloud.and.arrow.down", height: 50,
                              enabled: choice.base != nil || !selected.isEmpty) {
                    if let base = choice.base {
                        SourceStore.shared.download(base, companions: chosen)
                    } else {
                        SourceStore.shared.downloadCompanions(chosen, titleId: choice.titleId)
                    }
                    dismiss()
                }
                HStack(spacing: 8) {
                    if let base = choice.base {
                        CapsuleButton(title: "Jeu seul", kind: .secondary, height: 40, font: 14) {
                            SourceStore.shared.download(base, companions: [])
                            dismiss()
                        }
                    }
                    CapsuleButton(title: "Annuler", kind: .secondary, height: 40, font: 14) { cancel() }
                }
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 10)
            .background(.ultraThinMaterial)
        }
        .preferredColorScheme(.dark)
    }

    /// Nothing downloaded; the store's choice (when it is this one) is cleared and the journal says so.
    private func cancel() {
        if SourceStore.shared.companionChoice?.id == choice.id { SourceStore.shared.cancelCompanionChoice() }
        dismiss()
    }

    private func row(_ e: CompanionChoiceLogic.Entry) -> some View {
        let sourceName = SourceStore.shared.source(e.sourceId)?.name ?? ""
        let detail = sourceName.isEmpty ? byteText(e.size) : byteText(e.size) + " · " + sourceName
        return Toggle(isOn: Binding(get: { selected.contains(e.id) },
                                    set: { on in if on { selected.insert(e.id) } else { selected.remove(e.id) } })) {
            VStack(alignment: .leading, spacing: 3) {
                Text(verbatim: e.display.isEmpty ? e.name : e.display).font(Theme.body(14)).foregroundStyle(Theme.text).lineLimit(2)
                Text(verbatim: detail).font(.system(size: 11, design: .monospaced)).foregroundStyle(Theme.dim).lineLimit(1)
            }
        }
        .tint(Theme.accent)
        .padding(.horizontal, 14).padding(.vertical, 11)
        .accessibilityIdentifier("companion-" + e.id)
    }
}
