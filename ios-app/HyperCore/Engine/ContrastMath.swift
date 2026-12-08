import Foundation

/// Pure sRGB contrast maths (WCAG 2): relative luminance, contrast ratio and the text colour a background wants.  Foundation only, so the
/// native logic tests check it (`scripts/gate-swift-tests.sh`); `CoverPalette` feeds it the components of its SwiftUI colours.
enum ContrastMath {
    /// `Theme.onAccent` (0x14100A), the dark text colour of the app.
    static let darkText: (r: Double, g: Double, b: Double) = (0x14 / 255.0, 0x10 / 255.0, 0x0A / 255.0)

    static func linear(_ c: Double) -> Double {
        let v = max(0, min(1, c))
        return v <= 0.04045 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4)
    }

    /// Relative luminance in `0...1` of sRGB components in `0...1`.
    static func luminance(r: Double, g: Double, b: Double) -> Double {
        0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
    }

    /// WCAG contrast ratio of two luminances (`1...21`).
    static func ratio(_ a: Double, _ b: Double) -> Double {
        (max(a, b) + 0.05) / (min(a, b) + 0.05)
    }

    static var darkTextLuminance: Double { luminance(r: darkText.r, g: darkText.g, b: darkText.b) }

    /// Whether white text reads better than `darkText` on a background of this luminance.
    static func prefersWhiteText(onLuminance bg: Double) -> Bool {
        ratio(1.0, bg) >= ratio(bg, darkTextLuminance)
    }

    /// The contrast the chosen text colour gets on a background of this luminance.
    static func bestTextRatio(onLuminance bg: Double) -> Double {
        max(ratio(1.0, bg), ratio(bg, darkTextLuminance))
    }

    /// HSB (all in `0...1`) to sRGB, as SwiftUI's `Color(hue:saturation:brightness:)` does.
    static func rgb(hue: Double, saturation: Double, brightness: Double) -> (r: Double, g: Double, b: Double) {
        let h = (hue - floor(hue)) * 6
        let s = max(0, min(1, saturation)), v = max(0, min(1, brightness))
        let i = Int(h) % 6
        let f = h - floor(h)
        let p = v * (1 - s), q = v * (1 - s * f), t = v * (1 - s * (1 - f))
        switch i {
        case 0: return (v, t, p)
        case 1: return (q, v, p)
        case 2: return (p, v, t)
        case 3: return (p, q, v)
        case 4: return (t, p, v)
        default: return (v, p, q)
        }
    }

    /// The HSB recipe of `CoverPalette.extract` for the two text backgrounds (kept in one place so the test checks what the app draws).
    static func primaryHSB(hue: Double, saturation s: Double) -> (h: Double, s: Double, b: Double) { (hue, min(s, 0.6) * 0.9, 0.82) }
    static func brightHSB(hue: Double, saturation s: Double) -> (h: Double, s: Double, b: Double) { (hue, min(s, 0.55) * 0.85, 0.98) }
}
