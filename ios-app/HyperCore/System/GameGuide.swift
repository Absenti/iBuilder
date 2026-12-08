import Foundation
import ImageIO
import UIKit
import UniformTypeIdentifiers

/// « Guide et carte » of one game on disk: `games/<id>/guide/notes.txt` and `guide/1.jpg` ... `5.jpg` (names, limit and ordering in
/// `GameGuideLogic`). Images are re-encoded on import (ImageIO thumbnail, 2048 px at most, JPEG) and read back through an ImageIO thumbnail:
/// a huge picture is never decoded in full. Everything here is plain file work, usable from the editor, the in-game overlay and the player.
enum GameGuide {
    static func dir(_ titleId: String) -> URL {
        Engine.gameDir(titleId).appendingPathComponent(GameGuideLogic.folder, isDirectory: true)
    }

    private static func listing(_ titleId: String) -> [String] {
        (try? FileManager.default.contentsOfDirectory(atPath: dir(titleId).path)) ?? []
    }

    static func notes(_ titleId: String) -> String {
        guard let data = try? Data(contentsOf: dir(titleId).appendingPathComponent(GameGuideLogic.notesFile)),
              let s = String(data: data, encoding: .utf8) else { return "" }
        return GameGuideLogic.cleanNotes(s)
    }

    /// The images, in display order (slot order).
    static func images(_ titleId: String) -> [URL] {
        let d = dir(titleId)
        return GameGuideLogic.slots(inListing: listing(titleId)).map { d.appendingPathComponent(GameGuideLogic.imageName(slot: $0)) }
    }

    static func hasContent(_ titleId: String) -> Bool {
        GameGuideLogic.hasContent(notes: notes(titleId), imageCount: images(titleId).count)
    }

    @discardableResult
    static func saveNotes(_ text: String, titleId: String) -> Bool {
        let clean = GameGuideLogic.cleanNotes(text)
        let url = dir(titleId).appendingPathComponent(GameGuideLogic.notesFile)
        if clean.isEmpty {
            try? FileManager.default.removeItem(at: url)
            return true
        }
        do {
            try FileManager.default.createDirectory(at: dir(titleId), withIntermediateDirectories: true)
            try Data(clean.utf8).write(to: url, options: .atomic)
            return true
        } catch { return false }
    }

    /// Re-encodes an image (Photos data or a picked file) and stores it in the first free slot. False: the guide is full, or the image is unreadable.
    @discardableResult
    static func addImage(source: CGImageSource, titleId: String) -> Bool {
        let d = dir(titleId)
        guard let slot = GameGuideLogic.nextFreeSlot(GameGuideLogic.slots(inListing: listing(titleId))), let jpeg = reencode(source) else { return false }
        do {
            try FileManager.default.createDirectory(at: d, withIntermediateDirectories: true)
            try jpeg.write(to: d.appendingPathComponent(GameGuideLogic.imageName(slot: slot)), options: .atomic)
            return true
        } catch { return false }
    }

    @discardableResult
    static func addImage(data: Data, titleId: String) -> Bool {
        guard let src = CGImageSourceCreateWithData(data as CFData, [kCGImageSourceShouldCache: false] as CFDictionary) else { return false }
        return addImage(source: src, titleId: titleId)
    }

    /// A picked file: read through ImageIO from the URL, so the file is not loaded whole in memory.
    @discardableResult
    static func addImage(fileURL: URL, titleId: String) -> Bool {
        let scoped = fileURL.startAccessingSecurityScopedResource()
        defer { if scoped { fileURL.stopAccessingSecurityScopedResource() } }
        guard let src = CGImageSourceCreateWithURL(fileURL as CFURL, [kCGImageSourceShouldCache: false] as CFDictionary) else { return false }
        return addImage(source: src, titleId: titleId)
    }

    private static func reencode(_ src: CGImageSource) -> Data? {
        let opts: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceShouldCacheImmediately: true,
            kCGImageSourceThumbnailMaxPixelSize: GameGuideLogic.maxPixels,
        ]
        guard let cg = CGImageSourceCreateThumbnailAtIndex(src, 0, opts as CFDictionary) else { return nil }
        let out = NSMutableData()
        guard let dest = CGImageDestinationCreateWithData(out, UTType.jpeg.identifier as CFString, 1, nil) else { return nil }
        CGImageDestinationAddImage(dest, cg, [kCGImageDestinationLossyCompressionQuality: GameGuideLogic.jpegQuality] as CFDictionary)
        return CGImageDestinationFinalize(dest) ? out as Data : nil
    }

    /// Removes the image at `index` of the display order, then closes the gap.
    static func removeImage(at index: Int, titleId: String) {
        let urls = images(titleId)
        guard urls.indices.contains(index) else { return }
        try? FileManager.default.removeItem(at: urls[index])
        compact(titleId)
    }

    static func moveImage(from: Int, to: Int, titleId: String) {
        let slots = GameGuideLogic.slots(inListing: listing(titleId))
        apply(order: GameGuideLogic.moved(slots, from: from, to: to), titleId: titleId)
    }

    /// Closes the gaps and sweeps what a crashed reorder left behind.
    static func compact(_ titleId: String) {
        let d = dir(titleId)
        let names = listing(titleId)
        for n in names where GameGuideLogic.isTemporaryName(n) { try? FileManager.default.removeItem(at: d.appendingPathComponent(n)) }
        apply(order: GameGuideLogic.slots(inListing: names), titleId: titleId)
    }

    private static func apply(order: [Int], titleId: String) {
        let d = dir(titleId)
        for r in GameGuideLogic.renames(order: order) {
            try? FileManager.default.moveItem(at: d.appendingPathComponent(r.from), to: d.appendingPathComponent(r.to))
        }
    }
}

/// Guide pictures decoded through an ImageIO thumbnail, a few at a time (the overlay is shown over a running game: memory is tight).
enum GuideImageCache {
    private static let cache: NSCache<NSString, UIImage> = {
        let c = NSCache<NSString, UIImage>()
        c.totalCostLimit = 40 << 20
        c.countLimit = 8
        return c
    }()

    /// The picture at `url`, its longest side at most `maxPixels` (a zoomable page: 2048; a thumbnail in the editor: 240).
    static func image(at url: URL, maxPixels: Int) -> UIImage? {
        let stamp = (try? url.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate?.timeIntervalSince1970) ?? 0
        let key = "\(url.path)|\(maxPixels)|\(stamp)" as NSString
        if let hit = cache.object(forKey: key) { return hit }
        guard let src = CGImageSourceCreateWithURL(url as CFURL, [kCGImageSourceShouldCache: false] as CFDictionary) else { return nil }
        let opts: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceShouldCacheImmediately: true,
            kCGImageSourceThumbnailMaxPixelSize: maxPixels,
        ]
        guard let cg = CGImageSourceCreateThumbnailAtIndex(src, 0, opts as CFDictionary) else { return nil }
        let img = UIImage(cgImage: cg)
        cache.setObject(img, forKey: key, cost: cg.width * cg.height * 4)
        return img
    }

    static func removeAll() { cache.removeAllObjects() }
}
