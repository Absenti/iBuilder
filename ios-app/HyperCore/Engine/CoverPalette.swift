import SwiftUI
import ImageIO
import UIKit

/// Dynamic chromatic palette extracted from a game's cover art (`UIImage`) using circular hue-weighted
/// averaging (matching NXPocketApple's `ArtTheme`), with a deterministic hash fallback.
struct CoverPalette: Equatable {
    let primary: Color
    let secondary: Color
    let glow: Color
    let bright: Color
    let onAccent: Color
    let onPrimary: Color

    static let defaultFallback = CoverPalette(
        primary: Theme.deepAccent,
        secondary: Theme.accent,
        glow: Theme.accent,
        bright: Color(red: 0.96, green: 0.76, blue: 0.47),
        onAccent: Theme.onAccent,
        onPrimary: Theme.onAccent
    )

    private static func dataSampleHash(_ data: Data?) -> UInt64 {
        guard let data, !data.isEmpty else { return 0 }
        var h: UInt64 = 14695981039346656037
        let n = data.count
        let mid = max(0, n / 2 - 8)
        let tail = max(0, n - 16)
        for range in [0..<min(16, n), mid..<min(mid + 16, n), tail..<n] {
            for idx in range {
                h ^= UInt64(data[idx])
                h &*= 1099511628211
            }
        }
        return h
    }

    static func forItem(name: String, iconData: Data?) -> CoverPalette {
        let key = "\(name)|\(iconData?.count ?? 0)|\(dataSampleHash(iconData))"
        if let cached = cache.object(forKey: key as NSString) {
            return cached.palette
        }
        let palette: CoverPalette
        if let iconData, !iconData.isEmpty, let img = smallImage(iconData) {
            palette = extract(from: img, fallbackName: name)
        } else {
            palette = fallback(for: name)
        }
        cache.setObject(Box(palette), forKey: key as NSString)
        return palette
    }

    /// Relative sRGB luminance in `0...1`.
    static func luminance(of color: Color) -> Double {
        let ui = UIColor(color)
        var r: CGFloat = 0, g: CGFloat = 0, b: CGFloat = 0, a: CGFloat = 0
        guard ui.getRed(&r, green: &g, blue: &b, alpha: &a) else { return 0.5 }
        return ContrastMath.luminance(r: Double(r), g: Double(g), b: Double(b))
    }

    /// Computes accessible foreground color (`.white` or `Theme.onAccent`) from sRGB relative luminance.  Each text colour of a palette is computed
    /// against the background it is drawn on: `onAccent` on `bright`, `onPrimary` on `primary`.
    static func contrastText(for color: Color) -> Color {
        ContrastMath.prefersWhiteText(onLuminance: luminance(of: color)) ? .white : Theme.onAccent
    }

    static func fallback(for name: String) -> CoverPalette {
        let base = Theme.coverColour(for: name)
        let onBase = contrastText(for: base)
        return CoverPalette(
            primary: base,
            secondary: base.opacity(0.65),
            glow: base,
            bright: base,
            onAccent: onBase,
            onPrimary: onBase
        )
    }

    private final class Box: NSObject {
        let palette: CoverPalette
        init(_ palette: CoverPalette) { self.palette = palette }
    }
    private static let cache: NSCache<NSString, Box> = {
        let c = NSCache<NSString, Box>()
        c.countLimit = 128
        return c
    }()

    /// The cover decoded at 48 px through ImageIO (the palette reads a 24 px picture): a full decode of a large cover froze the carousel
    /// for each new cover slid to the centre.
    private static func smallImage(_ data: Data) -> UIImage? {
        guard let src = CGImageSourceCreateWithData(data as CFData, [kCGImageSourceShouldCache: false] as CFDictionary) else { return nil }
        let opts: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: 48,
        ]
        guard let cg = CGImageSourceCreateThumbnailAtIndex(src, 0, opts as CFDictionary) else { return UIImage(data: data) }
        return UIImage(cgImage: cg)
    }

    private static func extract(from image: UIImage, fallbackName: String) -> CoverPalette {
        guard let cg = image.cgImage else { return fallback(for: fallbackName) }
        let side = 24
        var pixels = [UInt8](repeating: 0, count: side * side * 4)
        let drawn = pixels.withUnsafeMutableBytes { buffer -> Bool in
            guard let space = CGColorSpace(name: CGColorSpace.sRGB),
                  let ctx = CGContext(
                      data: buffer.baseAddress,
                      width: side,
                      height: side,
                      bitsPerComponent: 8,
                      bytesPerRow: side * 4,
                      space: space,
                      bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
                  ) else { return false }
            ctx.interpolationQuality = .medium
            ctx.draw(cg, in: CGRect(x: 0, y: 0, width: side, height: side))
            return true
        }
        guard drawn else { return fallback(for: fallbackName) }

        var x = 0.0, y = 0.0, weight = 0.0, saturationSum = 0.0
        for index in stride(from: 0, to: pixels.count, by: 4) {
            let alpha = Double(pixels[index + 3]) / 255.0
            guard alpha > 0.5 else { continue }
            let color = UIColor(
                red: Double(pixels[index]) / 255.0 / alpha,
                green: Double(pixels[index + 1]) / 255.0 / alpha,
                blue: Double(pixels[index + 2]) / 255.0 / alpha,
                alpha: 1
            )
            var h: CGFloat = 0, s: CGFloat = 0, b: CGFloat = 0, a: CGFloat = 0
            guard color.getHue(&h, saturation: &s, brightness: &b, alpha: &a), b > 0.18, s > 0.20 else { continue }
            let w = Double(s * b)
            x += cos(Double(h) * 2 * .pi) * w
            y += sin(Double(h) * 2 * .pi) * w
            saturationSum += Double(s) * w
            weight += w
        }
        guard weight > 3 else { return fallback(for: fallbackName) }
        var hue = atan2(y, x) / (2 * .pi)
        if hue < 0 { hue += 1 }
        let s = min(max(saturationSum / weight, 0.35), 0.75)
        let glow = Color(hue: hue, saturation: s, brightness: 0.85)
        let p = ContrastMath.primaryHSB(hue: hue, saturation: s)
        let primary = Color(hue: p.h, saturation: p.s, brightness: p.b)
        let secondary = Color(hue: hue, saturation: min(s, 0.5) * 0.85, brightness: 0.72)
        let br = ContrastMath.brightHSB(hue: hue, saturation: s)
        let bright = Color(hue: br.h, saturation: br.s, brightness: br.b)
        return CoverPalette(
            primary: primary,
            secondary: secondary,
            glow: glow,
            bright: bright,
            onAccent: contrastText(for: bright),
            onPrimary: contrastText(for: primary)
        )
    }
}
