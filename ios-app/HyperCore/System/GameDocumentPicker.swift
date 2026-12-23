import SwiftUI
import UniformTypeIdentifiers

extension UTType {
    /// One type for every dump: `nsp`, `xci`, `nsz`, `ibz`, `nup`.  The picker is given this and
    /// `public.data`; `.item` is deliberately absent, it also offers folders and confuses "Open" on
    /// iOS 27.
    static let ibuilderSwitchArchive = UTType(importedAs: "dev.ibuildernx.switch-archive", conformingTo: .data)
}

/// A living record of what the picker did, shown in Réglages › Diagnostic: a picker that closes
/// without calling its delegate is exactly the failure this app has to make visible.
@MainActor
final class PickerLog: ObservableObject {
    static let shared = PickerLog()
    @Published private(set) var lines: [String] = []

    func add(_ text: String) {
        let stamp = Self.formatter.string(from: Date())
        lines.append("\(stamp) \(text)")
        if lines.count > 40 { lines.removeFirst(lines.count - 40) }
    }

    var text: String { lines.isEmpty ? String(localized: "rien encore") : lines.joined(separator: "\n") }

    private static let formatter: DateFormatter = {
        let f = DateFormatter()
        f.dateFormat = "HH:mm:ss"
        return f
    }()
}

/// The picker, with its lifecycle logged: when the delegate is never called, the only remaining
/// question is whether the picker was ever really presented, and whether it went away.  A subclass
/// answers both (`viewDidAppear` / `viewDidDisappear`) without touching private API.
final class LoggingDocumentPicker: UIDocumentPickerViewController {
    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        PickerLog.shared.add("sélecteur affiché")
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        PickerLog.shared.add("sélecteur fermé (délégué appelé ? voir les lignes ci-dessus)")
    }
}
