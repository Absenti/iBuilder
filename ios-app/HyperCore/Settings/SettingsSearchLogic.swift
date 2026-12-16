import Foundation

/// The matching rule of the settings' search fields (pure, unit-tested): every word typed must be found somewhere in the setting's texts,
/// in any order, whatever the case and the accents.
enum SettingsSearchLogic {
    static func fold(_ s: String) -> String {
        s.folding(options: [.caseInsensitive, .diacriticInsensitive, .widthInsensitive], locale: nil)
            .replacingOccurrences(of: "’", with: "'")
    }

    /// The words of a query; none: the field is empty, the screen is shown as usual.
    static func words(_ query: String) -> [String] {
        fold(query).split(whereSeparator: \.isWhitespace).map(String.init)
    }

    static func matches(_ query: String, texts: [String]) -> Bool {
        let wanted = words(query)
        guard !wanted.isEmpty else { return true }
        let haystack = fold(texts.joined(separator: "\n"))
        return wanted.allSatisfy { haystack.contains($0) }
    }
}
