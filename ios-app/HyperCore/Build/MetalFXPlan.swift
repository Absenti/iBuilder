import CoreGraphics
import Foundation
import Metal
#if canImport(MetalFX)
import MetalFX
#endif

/// Which of the three present paths a run uses, and the one property that changes with it.
///
/// The 2026-11-28 decision kept MetalFX as an explicit option and the 19.5:9 framing question
/// settled the geometry: the game keeps its 16:9 picture, the scaler writes a
/// private texture of exactly that rectangle (`mfxOutTex`), and a final 1:1 pass draws it centred
/// in the drawable with black bars — never a stretch.  `A2 direct` is the alternative where the
/// scaler writes the drawable itself; it is only legal on a surface whose picture already fills it,
/// and it is the only mode that needs a readable layer.
enum MetalFXMode: String, CaseIterable {
    case off
    case a1Pillarbox
    case a2Direct

    var label: String {
        switch self {
        case .off: "off"
        case .a1Pillarbox: "A1 pillarbox"
        case .a2Direct: "A2 direct"
        }
    }

    /// A1 reads back nothing: the scaler writes `mfxOutTex` and the final pass samples that texture,
    /// so the drawable is a pure render target and `CAMetalLayer.framebufferOnly` stays `YES`
    /// (cheaper, and nothing can sample the frame behind the engine's back).  A2 has the scaler
    /// write the drawable, which needs `shaderWrite` — a framebuffer-only layer cannot carry it.
    var framebufferOnly: Bool { self != .a2Direct }

    var usesScaler: Bool { self != .off }

    /// `-mfxMode a1|a2|off`, else `IBUILDER_MFX_MODE`, else A1: the recommended mode is the default.
    static func fromProcess() -> MetalFXMode {
        let args = ProcessInfo.processInfo.arguments
        if let i = args.firstIndex(of: "-mfxMode"), i + 1 < args.count,
           let mode = MetalFXMode(argument: args[i + 1]) {
            return mode
        }
        if let raw = ProcessInfo.processInfo.environment["IBUILDER_MFX_MODE"],
           let mode = MetalFXMode(argument: raw) {
            return mode
        }
        return .a1Pillarbox
    }

    init?(argument: String) {
        switch argument.lowercased() {
        case "a1", "pillarbox", "indirect": self = .a1Pillarbox
        case "a2", "direct": self = .a2Direct
        case "off", "0": self = .off
        default: return nil
        }
    }
}

/// The 16:9 picture rectangle inside a drawable, in whole pixels, with the two bars on each axis
/// equal **by construction**.
///
/// A1's rule, from the brief: `rectH = drawableHeight`, `rectW = round(rectH * 16 / 9)`, centred,
/// `x = (drawableW - rectW) / 2`.  Two things the arithmetic has to say out loud:
///
///   * when the drawable is narrower than 16:9 (4:3 iPad, portrait), that formula asks for more
///     pixels than the drawable has (`rectW > drawableW`); the same rule is then applied on the
///     other axis — `rectW = drawableW`, `rectH = round(drawableW * 9 / 16)` — so the picture is
///     letterboxed instead of cropped.  `literalPillarbox` exposes the raw formula so the selftest
///     can show the overflow rather than hide it;
///   * `round(rectH * 16 / 9)` can leave an odd remainder on an axis, and `(odd) / 2` would make the
///     left bar one pixel wider than the right (an asymmetric rounding).  The rounded dimension is
///     therefore moved to the nearest value that leaves an even remainder, which keeps both bars
///     equal; the aspect error this introduces is ≤ 2 / min(w, h) (0.30 % on a 664-pixel side).
struct MetalFXGeometry: Equatable {
    static let aspectNumerator = 16
    static let aspectDenominator = 9
    static let aspect = Double(aspectNumerator) / Double(aspectDenominator)

    let drawableW: Int
    let drawableH: Int
    let x: Int
    let y: Int
    let width: Int
    let height: Int

    var barsLeft: Int { x }
    var barsRight: Int { drawableW - width - x }
    var barsTop: Int { y }
    var barsBottom: Int { drawableH - height - y }
    var fillsDrawable: Bool { x == 0 && y == 0 && width == drawableW && height == drawableH }
    var isPillarboxed: Bool { barsLeft > 0 || barsRight > 0 }
    var isLetterboxed: Bool { barsTop > 0 || barsBottom > 0 }

    /// Both bars of both axes are equal: no asymmetric rounding, no half-pixel shift.
    var isSymmetric: Bool {
        barsLeft == barsRight && barsTop == barsBottom && x * 2 + width == drawableW
            && y * 2 + height == drawableH
    }

    /// Relative error of the produced rectangle against 16:9 (0 = exact).
    var aspectError: Double {
        guard height > 0 else { return .infinity }
        return abs(Double(width) / Double(height) - Self.aspect) / Self.aspect
    }

    /// The literal `rectH = drawableHeight; rectW = round(rectH * 16 / 9)` of the brief, before the
    /// fit guard and the parity fix.  Named separately so the selftest prints why a 4:3 or portrait
    /// drawable cannot use it.
    static func literalPillarbox(drawableW: Int, drawableH: Int) -> (x: Int, width: Int, height: Int, overflows: Bool) {
        let h = max(drawableH, 1)
        let w = Int((Double(h) * Double(aspectNumerator) / Double(aspectDenominator)).rounded())
        return ((drawableW - w) / 2, w, h, w > drawableW)
    }

    /// The nearest integer to `ideal` inside `[1, limit]` for which `limit - value` is even, so
    /// centring is exact (both bars equal) at the smallest aspect cost.
    private static func fitDimension(_ ideal: Double, limit: Int) -> Int {
        var v = max(1, min(Int(ideal.rounded()), limit))
        if (limit - v) % 2 != 0 {
            let down = v - 1, up = v + 1
            let canDown = down >= 1, canUp = up <= limit
            if canDown && (!canUp || abs(Double(down) - ideal) <= abs(Double(up) - ideal)) {
                v = down
            } else if canUp {
                v = up
            }
        }
        return max(1, v)
    }

    /// The rectangle used by A1 for this drawable.
    static func fit(drawableW: Int, drawableH: Int) -> MetalFXGeometry {
        let dw = max(drawableW, 1)
        let dh = max(drawableH, 1)
        let w: Int
        let h: Int
        if Double(dw) + 0.5 >= Double(dh) * aspect {
            // Wider than (or exactly) 16:9: pillarbox by height, the brief's formula.
            h = fitDimension(Double(dh), limit: dh)
            w = fitDimension(Double(dh) * aspect, limit: dw)
        } else {
            // Narrower than 16:9: the same rule on the other axis, letterbox by width.
            w = fitDimension(Double(dw), limit: dw)
            h = fitDimension(Double(dw) / aspect, limit: dh)
        }
        return MetalFXGeometry(drawableW: dw, drawableH: dh,
                               x: (dw - w) / 2, y: (dh - h) / 2,
                               width: w, height: h)
    }
}

extension MTLPixelFormat {
    /// Whether the format applies the sRGB transfer function on read/write.  Mixing one of these
    /// with a plain Unorm format on the other side of the scaler is the bug this file forbids.
    var isSRGB: Bool {
        switch self {
        case .bgra8Unorm_srgb, .rgba8Unorm_srgb: true
        default: false
        }
    }

    var shortName: String {
        switch self {
        case .bgra8Unorm: "bgra8Unorm"
        case .bgra8Unorm_srgb: "bgra8Unorm_srgb"
        case .rgba8Unorm: "rgba8Unorm"
        case .rgba8Unorm_srgb: "rgba8Unorm_srgb"
        case .rgba16Float: "rgba16Float"
        default: "format \(rawValue)"
        }
    }
}

/// One gamma decision for both sides of the scaler: the texture formats **and** the processing mode
/// are chosen together, never one by one.
///
/// The invariant of the brief: never bind an Unorm input with an `_sRGB` output.  MetalFX's
/// perceptual mode expects gamma-encoded bytes, which is a non-sRGB format on both sides; the engine
/// makes the same choice in `fx_encode` (`colorProcessingMode = Perceptual`, `present_raw_src`
/// supplies the gamma bytes).  `violation` is what the code calls before creating a scaler or a
/// descriptor, and the selftest shows a mixed pipeline being refused.
struct MetalFXColorPipeline: Equatable {
    /// The transfer function MetalFX is told about.  Our own enum rather than
    /// `MTLFXSpatialScalerColorProcessingMode` so this file compiles where MetalFX does not exist
    /// (the iOS simulator has no MetalFX module); the MetalFX value is derived in one place, below.
    enum Space: String {
        case perceptual
        case linear
    }

    let name: String
    let inputFormat: MTLPixelFormat
    let outputFormat: MTLPixelFormat
    let space: Space

    /// The shipped choice: gamma bytes on both sides, MetalFX in perceptual mode.
    static let perceptual = MetalFXColorPipeline(
        name: "perceptual",
        inputFormat: .bgra8Unorm,
        outputFormat: .bgra8Unorm,
        space: .perceptual)

    /// Linear values on both sides.  Kept for completeness, never selected by the layer: the app's
    /// drawable is `bgra8Unorm` and the engine's present path is perceptual.
    static let linear = MetalFXColorPipeline(
        name: "linear",
        inputFormat: .rgba16Float,
        outputFormat: .rgba16Float,
        space: .linear)

    #if canImport(MetalFX)
    /// The exact value to assign to `MTLFXSpatialScalerDescriptor.colorProcessingMode`.
    var processingMode: MTLFXSpatialScalerColorProcessingMode {
        switch space {
        case .perceptual: .perceptual
        case .linear: .linear
        }
    }
    #endif

    /// `nil` when the pair is coherent; the sentence to log otherwise.
    var violation: String? {
        if inputFormat.isSRGB != outputFormat.isSRGB {
            return "entrée \(inputFormat.shortName) et sortie \(outputFormat.shortName) : un seul côté porte la courbe sRGB"
        }
        if space == .perceptual && (inputFormat.isSRGB || outputFormat.isSRGB) {
            return "mode perceptual avec un format sRGB : la courbe serait appliquée deux fois"
        }
        if space == .linear && (inputFormat.isSRGB || outputFormat.isSRGB) {
            return "mode linear avec un format sRGB : les valeurs ne sont pas linéaires"
        }
        return nil
    }

    /// The pipeline for a drawable format, or `nil` when no coherent pair exists (the honest answer
    /// is then to run without the scaler rather than to mix formats).
    static func resolve(for drawable: MTLPixelFormat) -> MetalFXColorPipeline? {
        switch drawable {
        case .bgra8Unorm, .rgba8Unorm:
            let base = MetalFXColorPipeline(
                name: "perceptual",
                inputFormat: drawable,
                outputFormat: drawable,
                space: .perceptual)
            return base.violation == nil ? base : nil
        default:
            return nil
        }
    }
}

/// Everything a run needs to know before it boots: which mode was asked for, which one is legal on
/// this surface, where the 16:9 rectangle sits, and the gamma pair.
struct MetalFXPlan: Equatable {
    let requested: MetalFXMode
    let mode: MetalFXMode
    let geometry: MetalFXGeometry
    let color: MetalFXColorPipeline?
    let drawableFormat: MTLPixelFormat
    /// One sentence for the run journal: why this mode, or why the request was demoted.
    let reason: String

    var framebufferOnly: Bool { mode.framebufferOnly }

    /// The switches this run sets, on top of whatever the flag drives.  A1 adds `DM_FX_DIRECT=0`
    /// (the scaler writes its own texture and the present pass draws it 1:1); A2 adds `DM_FX_DIRECT=1`
    /// (the scaler writes the drawable).  `DM_NVN_MFX_DIRECT` stays 1: it is the *input* format
    /// switch and is independent of the output geometry.
    var engineEnv: [(String, String)] {
        switch mode {
        case .off:
            return []
        case .a1Pillarbox:
            return [("DM_PRESENT_UPSCALE", "metalfx"), ("DM_NVN_MFX_DIRECT", "1"), ("DM_FX_DIRECT", "0")]
        case .a2Direct:
            return [("DM_PRESENT_UPSCALE", "metalfx"), ("DM_NVN_MFX_DIRECT", "1"), ("DM_FX_DIRECT", "1")]
        }
    }

    static func make(requested: MetalFXMode,
                     drawableW: Int,
                     drawableH: Int,
                     drawableFormat: MTLPixelFormat) -> MetalFXPlan {
        let geometry = MetalFXGeometry.fit(drawableW: drawableW, drawableH: drawableH)
        guard requested.usesScaler else {
            return MetalFXPlan(requested: requested, mode: .off, geometry: geometry, color: nil,
                               drawableFormat: drawableFormat,
                               reason: "drapeau MetalFX inactif : rendu direct du jeu")
        }
        guard let color = MetalFXColorPipeline.resolve(for: drawableFormat) else {
            return MetalFXPlan(requested: requested, mode: .off, geometry: geometry, color: nil,
                               drawableFormat: drawableFormat,
                               reason: "format \(drawableFormat.shortName) : aucun couple entrée/sortie cohérent en gamma, scaler refusé")
        }
        if requested == .a2Direct && !geometry.fillsDrawable {
            return MetalFXPlan(requested: requested, mode: .a1Pillarbox, geometry: geometry, color: color,
                               drawableFormat: drawableFormat,
                               reason: "A2 exige que l'image remplisse le drawable (bandes \(geometry.barsLeft)/\(geometry.barsRight)/\(geometry.barsTop)/\(geometry.barsBottom)) : A1 retenu")
        }
        let reason = requested == .a2Direct
            ? "A2 : le scaler écrit le drawable, framebufferOnly = NON"
            : "A1 : image \(geometry.width)×\(geometry.height) dans mfxOutTex, passe finale 1:1, framebufferOnly = OUI"
        return MetalFXPlan(requested: requested, mode: requested, geometry: geometry, color: color,
                           drawableFormat: drawableFormat, reason: reason)
    }

    private var barsText: String { "\(geometry.barsLeft)/\(geometry.barsRight)/\(geometry.barsTop)/\(geometry.barsBottom)" }

    /// The line the HUD and the logs print (French, like every log line).
    var summary: String { summaryLine(bars: "bandes \(barsText)", framebufferOnly: framebufferOnly ? "OUI" : "NON") }

    /// The same line for Réglages, in the app's language.
    var displaySummary: String {
        summaryLine(bars: String(localized: "bandes \(barsText)"), framebufferOnly: framebufferOnly ? "YES" : "NO")
    }

    /// `reason` for Réglages, in the app's language (the card only asks A2: accepted, or demoted to A1).
    var displayReason: String {
        guard requested == .a2Direct else { return reason }
        switch mode {
        case .a1Pillarbox: return String(localized: "A2 exige que l'image remplisse le drawable (bandes \(barsText)) : A1 retenu")
        case .a2Direct: return String(localized: "le scaler écrit le drawable")
        case .off: return reason
        }
    }

    private func summaryLine(bars: String, framebufferOnly: String) -> String {
        let g = geometry
        if mode == .off {
            return "MetalFX off · drawable \(g.drawableW)×\(g.drawableH)"
        }
        return "MetalFX \(mode.label) · drawable \(g.drawableW)×\(g.drawableH)"
            + " · image \(g.width)×\(g.height)+\(g.x)+\(g.y) · mfxOutTex \(g.width)×\(g.height)"
            + " · \(bars) · framebufferOnly \(framebufferOnly)"
    }
}

/// The A1 final pass, encoded for real: a full-screen triangle covering exactly the 16:9 rectangle
/// of the drawable, sampling `mfxOutTex` 1:1 with a nearest sampler, over a black-clear pass.
///
/// This is the app-side shape of what the engine's present pass does (`present_encode` in
/// `nvn_mtl.m`): `loadAction = Clear` in black, viewport = the rectangle, one draw.  It is used by
/// the geometry selftest to prove on a GPU that the bars are black, that the content is not
/// stretched and that nothing shifts by a pixel.  The app never encodes it over a real game frame —
/// the engine owns that pass — so it exists as a verifiable model, not as a second presenter.
enum MetalFXPresenter {
    enum PresentError: Error, CustomStringConvertible {
        case noDevice
        case shader(String)
        case sourceSize(expected: String, got: String)
        case formatMismatch(source: MTLPixelFormat, destination: MTLPixelFormat)

        var description: String {
            switch self {
            case .noDevice: "aucun GPU Metal"
            case .shader(let why): "shader : \(why)"
            case .sourceSize(let expected, let got): "mfxOutTex \(got) ≠ rectangle \(expected)"
            case .formatMismatch(let s, let d): "formats incohérents : \(s.shortName) → \(d.shortName)"
            }
        }
    }

    private static let shaderSource = """
    #include <metal_stdlib>
    using namespace metal;
    struct VOut { float4 pos [[position]]; float2 uv; };
    vertex VOut mfx_vs(uint vid [[vertex_id]]) {
        float2 p[3] = { float2(-1, 1), float2(3, 1), float2(-1, -3) };
        float2 t[3] = { float2(0, 0), float2(2, 0), float2(0, 2) };
        VOut o; o.pos = float4(p[vid], 0, 1); o.uv = t[vid]; return o;
    }
    fragment float4 mfx_fs(VOut in [[stage_in]], texture2d<float> src [[texture(0)]], sampler s [[sampler(0)]]) {
        return src.sample(s, in.uv);
    }
    """

    /// The private texture the scaler writes in A1: exactly the 16:9 rectangle, never the drawable.
    static func makeOutputTexture(device: MTLDevice, geometry: MetalFXGeometry,
                                  format: MTLPixelFormat) -> MTLTexture? {
        let d = MTLTextureDescriptor.texture2DDescriptor(
            pixelFormat: format, width: geometry.width, height: geometry.height, mipmapped: false)
        d.storageMode = .private
        d.usage = [.renderTarget, .shaderRead]
        let t = device.makeTexture(descriptor: d)
        t?.label = "mfxOutTex \(geometry.width)x\(geometry.height)"
        return t
    }

    /// Encode the final 1:1 pass: black clear over the whole drawable, then one triangle whose
    /// viewport is exactly `geometry` (integer origin and size, source size == viewport size, so a
    /// nearest sample is a copy — no stretch, no resample).
    static func encodeFinalPass(into buffer: MTLCommandBuffer,
                                source: MTLTexture,
                                destination: MTLTexture,
                                geometry: MetalFXGeometry,
                                color: MetalFXColorPipeline) throws {
        if source.pixelFormat != destination.pixelFormat {
            throw PresentError.formatMismatch(source: source.pixelFormat, destination: destination.pixelFormat)
        }
        if let violation = color.violation {
            throw PresentError.shader(violation)
        }
        guard source.width == geometry.width, source.height == geometry.height else {
            throw PresentError.sourceSize(expected: "\(geometry.width)x\(geometry.height)",
                                          got: "\(source.width)x\(source.height)")
        }
        let pipeline = try makePipeline(device: destination.device, format: destination.pixelFormat)
        let samplerDescriptor = MTLSamplerDescriptor()
        samplerDescriptor.minFilter = .nearest
        samplerDescriptor.magFilter = .nearest
        samplerDescriptor.sAddressMode = .clampToEdge
        samplerDescriptor.tAddressMode = .clampToEdge
        guard let sampler = destination.device.makeSamplerState(descriptor: samplerDescriptor) else {
            throw PresentError.shader("sampler")
        }

        let rp = MTLRenderPassDescriptor()
        rp.colorAttachments[0].texture = destination
        rp.colorAttachments[0].loadAction = .clear      // the bars are this clear, never drawn
        rp.colorAttachments[0].clearColor = MTLClearColor(red: 0, green: 0, blue: 0, alpha: 1)
        rp.colorAttachments[0].storeAction = .store
        guard let encoder = buffer.makeRenderCommandEncoder(descriptor: rp) else {
            throw PresentError.shader("render encoder")
        }
        encoder.setViewport(MTLViewport(
            originX: Double(geometry.x), originY: Double(geometry.y),
            width: Double(geometry.width), height: Double(geometry.height),
            znear: 0, zfar: 1))
        encoder.setRenderPipelineState(pipeline)
        encoder.setFragmentTexture(source, index: 0)
        encoder.setFragmentSamplerState(sampler, index: 0)
        encoder.drawPrimitives(type: .triangle, vertexStart: 0, vertexCount: 3)
        encoder.endEncoding()
    }

    private static func makePipeline(device: MTLDevice, format: MTLPixelFormat) throws -> MTLRenderPipelineState {
        let library = try device.makeLibrary(source: shaderSource, options: nil)
        let descriptor = MTLRenderPipelineDescriptor()
        descriptor.vertexFunction = library.makeFunction(name: "mfx_vs")
        descriptor.fragmentFunction = library.makeFunction(name: "mfx_fs")
        descriptor.colorAttachments[0].pixelFormat = format
        return try device.makeRenderPipelineState(descriptor: descriptor)
    }
}
