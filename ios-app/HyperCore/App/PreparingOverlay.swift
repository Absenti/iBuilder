import SwiftUI

/// « Préparation du jeu… »: shown while a game's slot is swapped in before it plays or is exported (`BuildSlots`), a few seconds at most.
struct PreparingOverlay: View {
    let name: String

    var body: some View {
        ZStack {
            Color.black.opacity(0.45).ignoresSafeArea()
            VStack(spacing: 12) {
                ProgressView().tint(Theme.accent).controlSize(.large)
                Text("Préparation du jeu…").font(Theme.display(16, .semibold)).foregroundStyle(Theme.text)
                Text(name).font(Theme.body(13)).foregroundStyle(Theme.muted).lineLimit(2).multilineTextAlignment(.center)
            }
            .padding(.horizontal, 28).padding(.vertical, 22)
            .background(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).fill(Theme.surface)
                .overlay(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).strokeBorder(Theme.line)))
        }
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("preparing-overlay")
    }
}
