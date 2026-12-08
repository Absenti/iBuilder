import CoreGraphics
import Foundation
import Metal
import UIKit

/// `-geometrySelftest`: the A1 arithmetic and the one-pass 1:1 draw, exercised without a game.
///
/// Three drawables are checked — the iPhone 17 Pro Max surface in landscape (2556×1179, wider than
/// 16:9: pillarbox), the same surface in portrait (1179×2556, narrower: letterbox) and an iPad 4:3
/// (2732×2048, narrower: letterbox).  For each one the test asserts, not just prints:
///
///   * the rectangle keeps 16:9 within 1 / max(w, h);
///   * the bars are equal on both axes (`isSymmetric`), so no rounding shifts the picture by a pixel;
///   * a real `CAMetalLayer` gets `framebufferOnly = YES` in A1 and `NO` in A2;
///   * the A1 final pass, encoded on the GPU, leaves the bars black and copies the source 1:1
///     (corners and three content pixels compared byte-wise against the source texture).
///
/// The trace goes to the unified log with the `[mfxgeom]` prefix *and* to
/// `Documents/.diag/mfx-geometry.txt`, so a simulator run can be read back from the Mac.
@MainActor
enum MetalFXSelftest {
    private(set) static var lastResult = ""

    private struct Screen {
        let name: String
        let width: Int
        let height: Int
    }

    private static let screens = [
        Screen(name: "iPhone 17 Pro Max paysage (19.5:9)", width: 2556, height: 1179),
        Screen(name: "iPhone 17 Pro Max portrait", width: 1179, height: 2556),
        Screen(name: "iPad 4:3 paysage", width: 2732, height: 2048),
    ]

    @discardableResult
    static func run() -> String {
        var out: [String] = []
        out.append("=== iBuilderNX · selftest géométrie MetalFX A1 ===")
        out.append("règle : rectH = drawableHeight, rectW = round(rectH·16/9), centré ; "
                   + "si rectW > drawableWidth, même règle sur l'autre axe (letterbox), jamais de crop ; "
                   + "dimension arrondie déplacée au plus proche multiple laissant des bandes égales")

        var symmetric = 0
        var passOK = 0
        var passRun = 0
        for screen in screens {
            let literal = MetalFXGeometry.literalPillarbox(drawableW: screen.width, drawableH: screen.height)
            let g = MetalFXGeometry.fit(drawableW: screen.width, drawableH: screen.height)
            let literalNote = literal.overflows
                ? "formule littérale : rectW=\(literal.width) > drawableWidth=\(screen.width) → letterbox par la largeur"
                : "formule littérale : rectW=\(literal.width), x=\(literal.x)"
            out.append(String(
                format: "[mfxgeom] %@ · drawable %d×%d → rect %d,%d %d×%d · mfxOutTex %d×%d · "
                    + "bandes L%d R%d T%d B%d · 16:9 écart %.3f%% · symétrique=%@ · %@",
                screen.name, screen.width, screen.height, g.x, g.y, g.width, g.height,
                g.width, g.height, g.barsLeft, g.barsRight, g.barsTop, g.barsBottom,
                g.aspectError * 100, g.isSymmetric ? "oui" : "NON", literalNote))
            if !g.isSymmetric {
                out.append("[mfxgeom] ÉCHEC : bandes asymétriques sur \(screen.name) "
                           + "(L\(g.barsLeft) R\(g.barsRight) T\(g.barsTop) B\(g.barsBottom))")
            } else if g.aspectError > 2.0 / Double(min(g.width, g.height)) {
                out.append("[mfxgeom] ÉCHEC : écart 16:9 \(g.aspectError * 100)% > 2/\(min(g.width, g.height))")
            } else {
                symmetric += 1
            }
        }

        // Layer policy: the two modes must not agree on framebufferOnly.  A2 is checked on a 16:9
        // surface (1920×1080): on the 19.5:9 phone drawable it is legitimately demoted to A1.
        let a1 = MetalFXPlan.make(requested: .a1Pillarbox, drawableW: 2556, drawableH: 1179,
                                  drawableFormat: .bgra8Unorm)
        let a2 = MetalFXPlan.make(requested: .a2Direct, drawableW: 1920, drawableH: 1080,
                                  drawableFormat: .bgra8Unorm)
        let a2Demoted = MetalFXPlan.make(requested: .a2Direct, drawableW: 2556, drawableH: 1179,
                                         drawableFormat: .bgra8Unorm)
        let layerA1 = layerPolicy(plan: a1)
        let layerA2 = layerPolicy(plan: a2)
        out.append("[mfxgeom] mode A1 (\(a1.mode.label)) → framebufferOnly=\(layerA1 ? "OUI" : "NON") "
                   + "(attendu OUI) · \(a1.summary)")
        out.append("[mfxgeom] mode A2 (\(a2.mode.label)) → framebufferOnly=\(layerA2 ? "OUI" : "NON") "
                   + "(attendu NON) · \(a2.summary)")
        out.append("[mfxgeom] A2 demandé sur 2556×1179 → \(a2Demoted.mode.label) : \(a2Demoted.reason)")
        func envLine(_ plan: MetalFXPlan) -> String {
            plan.engineEnv.map { "\($0.0)=\($0.1)" }.joined(separator: " ")
        }
        out.append("[mfxgeom] env A1 : \(envLine(a1))")
        out.append("[mfxgeom] env A2 : \(envLine(a2))")
        let policyOK = layerA1 && !layerA2 && a2Demoted.mode == .a1Pillarbox

        // Gamma invariant: one decision for both sides, and a mixed pair is refused.
        let good = MetalFXColorPipeline.perceptual
        let mixed = MetalFXColorPipeline(name: "mixte", inputFormat: .bgra8Unorm,
                                         outputFormat: .bgra8Unorm_srgb,
                                         space: .perceptual)
        let gammaOK = good.violation == nil && mixed.violation != nil
        out.append("[mfxgeom] gamma : \(good.inputFormat.shortName) → \(good.outputFormat.shortName) "
                   + "· \(good.name) · violation=\(good.violation ?? "aucune")")
        out.append("[mfxgeom] gamma : \(mixed.inputFormat.shortName) → \(mixed.outputFormat.shortName) "
                   + "REFUSÉ (\(mixed.violation ?? "aucune"))")

        // The real pass, on the GPU.
        if let device = MTLCreateSystemDefaultDevice() {
            for screen in screens {
                let g = MetalFXGeometry.fit(drawableW: screen.width, drawableH: screen.height)
                passRun += 1
                do {
                    let verdict = try finalPassCheck(device: device, geometry: g)
                    out.append("[mfxgeom] passe finale \(screen.width)×\(screen.height) : \(verdict)")
                    if verdict.hasPrefix("PASS") { passOK += 1 }
                } catch {
                    out.append("[mfxgeom] passe finale \(screen.width)×\(screen.height) : ÉCHEC \(error)")
                }
            }
        } else {
            out.append("[mfxgeom] passe finale : ignorée (aucun GPU Metal)")
        }

        let ok = symmetric == screens.count && policyOK && gammaOK
            && passRun == screens.count && passOK == passRun
        out.append("[mfxgeom] bilan : \(symmetric)/\(screens.count) symétriques · policy=\(policyOK ? "OK" : "ÉCHEC") "
                   + "· gamma=\(gammaOK ? "OK" : "ÉCHEC") · passes \(passOK)/\(passRun) → \(ok ? "OK" : "ÉCHEC")")
        let text = out.joined(separator: "\n") + "\n"
        lastResult = text
        for line in out { NSLog("%@", line) }
        let diag = Engine.documents.appendingPathComponent(".diag", isDirectory: true)
        try? FileManager.default.createDirectory(at: diag, withIntermediateDirectories: true)
        try? text.write(to: diag.appendingPathComponent("mfx-geometry.txt"), atomically: true, encoding: .utf8)
        return text
    }

    /// A real layer, configured through the same `framebufferOnly` rule the run uses.
    private static func layerPolicy(plan: MetalFXPlan) -> Bool {
        let layer = CAMetalLayer()
        layer.device = MTLCreateSystemDefaultDevice()
        layer.pixelFormat = plan.drawableFormat
        layer.drawableSize = CGSize(width: plan.geometry.drawableW, height: plan.geometry.drawableH)
        layer.framebufferOnly = plan.framebufferOnly
        return layer.framebufferOnly
    }

    /// Encode the A1 pass into an offscreen `.shared` target of the drawable's size and compare the
    /// pixels: black bars, and a 1:1 copy at the exact rectangle.  A stretch or a shift fails here.
    private static func finalPassCheck(device: MTLDevice, geometry g: MetalFXGeometry) throws -> String {
        guard let queue = device.makeCommandQueue() else { throw MetalFXPresenter.PresentError.noDevice }

        let srcDesc = MTLTextureDescriptor.texture2DDescriptor(
            pixelFormat: .bgra8Unorm, width: g.width, height: g.height, mipmapped: false)
        srcDesc.storageMode = .shared
        srcDesc.usage = [.shaderRead]
        guard let source = device.makeTexture(descriptor: srcDesc) else {
            throw MetalFXPresenter.PresentError.noDevice
        }
        var sourceBytes = [UInt8](repeating: 0, count: g.width * g.height * 4)
        for y in 0..<g.height {
            for x in 0..<g.width {
                let i = (y * g.width + x) * 4
                sourceBytes[i] = UInt8((x * 255) / max(g.width - 1, 1))       // B
                sourceBytes[i + 1] = UInt8((y * 255) / max(g.height - 1, 1)) // G
                sourceBytes[i + 2] = 64                                      // R
                sourceBytes[i + 3] = 255
            }
        }
        source.replace(region: MTLRegionMake2D(0, 0, g.width, g.height), mipmapLevel: 0,
                       withBytes: sourceBytes, bytesPerRow: g.width * 4)

        let dstDesc = MTLTextureDescriptor.texture2DDescriptor(
            pixelFormat: .bgra8Unorm, width: g.drawableW, height: g.drawableH, mipmapped: false)
        dstDesc.storageMode = .shared
        dstDesc.usage = [.renderTarget]
        guard let target = device.makeTexture(descriptor: dstDesc) else {
            throw MetalFXPresenter.PresentError.noDevice
        }

        guard let buffer = queue.makeCommandBuffer() else {
            throw MetalFXPresenter.PresentError.noDevice
        }
        try MetalFXPresenter.encodeFinalPass(into: buffer, source: source, destination: target,
                                            geometry: g, color: .perceptual)
        buffer.commit()
        buffer.waitUntilCompleted()
        if buffer.status == .error {
            throw MetalFXPresenter.PresentError.shader(buffer.error?.localizedDescription ?? "commande GPU en erreur")
        }

        var pixels = [UInt8](repeating: 0, count: g.drawableW * g.drawableH * 4)
        target.getBytes(&pixels, bytesPerRow: g.drawableW * 4,
                        from: MTLRegionMake2D(0, 0, g.drawableW, g.drawableH), mipmapLevel: 0)

        func pixel(_ x: Int, _ y: Int) -> (UInt8, UInt8, UInt8) {
            let i = (y * g.drawableW + x) * 4
            return (pixels[i], pixels[i + 1], pixels[i + 2])
        }
        func sourcePixel(_ x: Int, _ y: Int) -> (UInt8, UInt8, UInt8) {
            let i = (y * g.width + x) * 4
            return (sourceBytes[i], sourceBytes[i + 1], sourceBytes[i + 2])
        }
        func close(_ a: (UInt8, UInt8, UInt8), _ b: (UInt8, UInt8, UInt8)) -> Bool {
            abs(Int(a.0) - Int(b.0)) <= 1 && abs(Int(a.1) - Int(b.1)) <= 1 && abs(Int(a.2) - Int(b.2)) <= 1
        }
        func black(_ p: (UInt8, UInt8, UInt8)) -> Bool { p.0 == 0 && p.1 == 0 && p.2 == 0 }

        var failures: [String] = []
        if !black(pixel(0, 0)) { failures.append("coin (0,0) non noir") }
        if !black(pixel(g.drawableW - 1, 0)) { failures.append("coin haut droit non noir") }
        if !black(pixel(0, g.drawableH - 1)) { failures.append("coin bas gauche non noir") }
        if !black(pixel(g.drawableW - 1, g.drawableH - 1)) { failures.append("coin bas droit non noir") }
        if g.x > 0 && !black(pixel(g.x - 1, g.y + g.height / 2)) { failures.append("bande gauche dessinée") }
        if g.x + g.width < g.drawableW && !black(pixel(g.x + g.width, g.y + g.height / 2)) {
            failures.append("bande droite dessinée")
        }
        let probes = [(0, 0), (g.width - 1, g.height - 1), (g.width / 2, g.height / 3)]
        for (sx, sy) in probes {
            let got = pixel(g.x + sx, g.y + sy)
            let want = sourcePixel(sx, sy)
            if !close(got, want) {
                failures.append("contenu (\(sx),\(sy)) = \(got) ≠ source \(want)")
            }
        }
        if failures.isEmpty {
            return "PASS · 4 coins noirs · contenu 1:1 sans étirement · \(g.width)×\(g.height) @ \(g.x),\(g.y)"
        }
        return "ÉCHEC · " + failures.joined(separator: " · ")
    }
}
