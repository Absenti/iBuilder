import SwiftUI

/// Réglages › Diagnostics › Licences: the licence texts of everything the app embeds, read from the bundle (no network).  An exported game carries the same
/// folder and shows the same list from its Diagnostics.
struct LicensesList: View {
    @State private var entries: [LicensesLogic.Entry] = []

    var body: some View {
        GroupCard {
            ForEach(Array(entries.enumerated()), id: \.element.id) { i, e in
                if i > 0 { Hairline() }
                NavigationLink { LicenseTextView(entry: e) } label: { ListRow(title: Text(verbatim: e.name), value: e.detail.isEmpty ? nil : Text(verbatim: e.detail)) }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("license-\(e.file)")
            }
        }
        .onAppear {
            guard entries.isEmpty else { return }
            entries = LicensesLogic.entries(bundle: Bundle.main.bundleURL, fontsName: String(localized: "Polices de la console (remplacement)"),
                                            noticeName: String(localized: "À quoi sert chaque composant"))
        }
    }
}

struct LicensesPage: View {
    /// What a search in Réglages also finds this screen by: the names people look for, the same in every language.
    static let searchNames = ["licenses", "GPL", "MIT", "Apache", "open source", "nxnative", "NX2Apple", "Ryujinx", "OpenSSL", "SPIRV-Cross"]

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                Text("Licences").font(Theme.display(28, .bold)).foregroundStyle(Theme.text).accessibilityAddTraits(.isHeader)
                Text("iBuilderNX est un logiciel libre (licence GPL-3.0). Il embarque les composants ci-dessous, chacun avec sa licence.")
                    .font(Theme.body(12)).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                LicensesList()
            }
            .padding(Theme.inset)
            .frame(maxWidth: 700).frame(maxWidth: .infinity)
        }
        .background(Theme.ground.ignoresSafeArea())
    }
}

/// The same list as a sheet of the exported game's player.
struct LicensesSheet: View {
    var tint: Color = Theme.accent
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            LicensesPage()
                .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Fermer") { dismiss() }.tint(tint) } }
        }
        .preferredColorScheme(.dark)
    }
}

private struct LicenseTextView: View {
    let entry: LicensesLogic.Entry
    @State private var text: String?

    var body: some View {
        LongText(text: text ?? "")
            .background(Theme.ground.ignoresSafeArea())
            .overlay { if text == nil { ProgressView() } }
            .navigationTitle(Text(verbatim: entry.name))
            .navigationBarTitleDisplayMode(.inline)
            .task {
                let e = entry
                text = await Task.detached(priority: .userInitiated) { LicensesLogic.text(of: e, bundle: Bundle.main.bundleURL) ?? "—" }.value
            }
    }
}

/// A long text (the crates' licences: 360 KB) laid out as it scrolls: a SwiftUI `Text` of that size draws nothing.
private struct LongText: UIViewRepresentable {
    let text: String

    func makeUIView(context: Context) -> UITextView {
        let v = UITextView()
        v.isEditable = false
        v.backgroundColor = .clear
        v.textColor = UIColor(Theme.text)
        v.font = UIFontMetrics(forTextStyle: .footnote).scaledFont(for: .monospacedSystemFont(ofSize: 11, weight: .regular))
        v.adjustsFontForContentSizeCategory = true
        v.textContainerInset = UIEdgeInsets(top: 12, left: 12, bottom: 24, right: 12)
        v.accessibilityIdentifier = "license-text"
        return v
    }

    func updateUIView(_ v: UITextView, context: Context) { if v.text != text { v.text = text } }
}
