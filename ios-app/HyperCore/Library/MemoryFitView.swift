import SwiftUI

/// The game page's memory row: does this game's memory fit THIS device, and why (`MemoryFitLogic`, from the core's `ibuilder_memory_fit`, which decides with the engine's own
/// rules and the limits it measures here: `os_proc_available_memory()`, the free address space, the extended-addressing entitlement).  Informational, like the other advisories:
/// it never disables « Jouer ».  Not shown where there is no verdict (the simulator and a Mac have no memory limit).
struct MemoryFitView: View {
    let fit: MemoryFit

    /// Off the main thread: the core reads the game's table and walks the address space.
    nonisolated static func load(titleID: String, documents: URL, bundle: URL) -> MemoryFit {
        let text = Engine.text { buf, cap in
            documents.path.withCString { d in bundle.path.withCString { b in titleID.uppercased().withCString { t in ibuilder_memory_fit(d, b, t, buf, cap) } } }
        }
        return MemoryFitLogic.parse(text)
    }

    private var tone: Color {
        switch fit.level {
        case .fits: Theme.ok
        case .tight: Theme.warn
        case .nofit: Theme.error
        default: Theme.muted
        }
    }

    private var symbol: String {
        switch fit.level {
        case .fits: "memorychip"
        case .tight: "exclamationmark.triangle.fill"
        default: "xmark.octagon.fill"
        }
    }

    var body: some View {
        let device = DeviceCompat.deviceWord
        if let title = MemoryFitLogic.headline(fit, device: device) {
            let lines = MemoryFitLogic.lines(fit, device: device)
            HStack(alignment: .top, spacing: 10) {
                Image(systemName: symbol)
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(tone)
                    .padding(.top, 1)
                VStack(alignment: .leading, spacing: 3) {
                    Text(title)
                        .font(Theme.display(13, .bold))
                        .foregroundStyle(fit.level == .fits ? Theme.text : tone)
                    ForEach(Array(lines.enumerated()), id: \.offset) { i, line in
                        Text(line)
                            .font(Theme.body(11))
                            .foregroundStyle(i == 0 ? Theme.muted : Theme.dim)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                RoundedRectangle(cornerRadius: 16, style: .continuous)
                    .fill(Theme.surface)
                    .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(Theme.line))
            )
            .accessibilityElement(children: .combine)
            .accessibilityIdentifier("game-memory-fit")
        }
    }
}
