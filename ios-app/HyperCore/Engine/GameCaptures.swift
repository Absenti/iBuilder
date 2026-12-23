import Foundation
import UIKit

/// Stores up to `maxPerGame` recent in-game JPEG screenshots under `Documents/games/<TID>/captures/`.
enum GameCaptures {
    static let maxPerGame = 8

    static func directory(for titleID: String) -> URL {
        let tid = titleID.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        return Engine.gameDir(tid).appendingPathComponent("captures", isDirectory: true)
    }

    static func list(for titleID: String) -> [URL] {
        let tid = titleID.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard !tid.isEmpty else { return [] }
        let dir = directory(for: tid)
        let files = (try? FileManager.default.contentsOfDirectory(
            at: dir,
            includingPropertiesForKeys: [.creationDateKey],
            options: [.skipsHiddenFiles]
        )) ?? []
        return files
            .filter { $0.pathExtension.lowercased() == "jpg" }
            .sorted { $0.lastPathComponent > $1.lastPathComponent }
    }

    @discardableResult
    static func save(_ image: UIImage, for titleID: String) -> URL? {
        let tid = titleID.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard !tid.isEmpty else { return nil }
        let dir = directory(for: tid)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)

        let maxWidth: CGFloat = 1280
        let scaled: UIImage
        if image.size.width > maxWidth, image.size.width > 0 {
            let ratio = maxWidth / image.size.width
            let targetSize = CGSize(width: maxWidth, height: (image.size.height * ratio).rounded())
            let fmt = UIGraphicsImageRendererFormat()
            fmt.scale = 1
            scaled = UIGraphicsImageRenderer(size: targetSize, format: fmt).image { _ in
                image.draw(in: CGRect(origin: .zero, size: targetSize))
            }
        } else {
            scaled = image
        }

        guard let data = scaled.jpegData(compressionQuality: 0.85) else { return nil }
        let stamp = Int64((Date().timeIntervalSince1970 * 1000).rounded())
        let url = dir.appendingPathComponent("capture-\(stamp).jpg")
        do {
            try data.write(to: url, options: .atomic)
        } catch {
            return nil
        }

        let all = list(for: tid)
        if all.count > maxPerGame {
            for old in all.dropFirst(maxPerGame) {
                try? FileManager.default.removeItem(at: old)
            }
        }
        return url
    }

    /// Small pictures of `urls`, for a list. Reads the files: off the main thread.
    static func thumbnails(_ urls: [URL]) -> [URL: UIImage] {
        var out: [URL: UIImage] = [:]
        for u in urls {
            if let img = UIImage(contentsOfFile: u.path) {
                out[u] = img.preparingThumbnail(of: CGSize(width: 256, height: 144)) ?? img
            }
        }
        return out
    }

    @discardableResult
    static func delete(_ url: URL) -> Bool {
        (try? FileManager.default.removeItem(at: url)) != nil
    }
}
