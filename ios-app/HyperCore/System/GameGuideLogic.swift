import Foundation

/// « Guide et carte » of one game: free notes and 1 to 5 images (a map, a guide page...) kept under the game's folder as
/// `guide/notes.txt` and `guide/1.jpg` ... `guide/5.jpg`. The images are a contiguous run of slots; their order is the slot order.
/// This file is the pure part (names, limit, ordering, sanitization): what the editor, the in-game overlay and the player share.
enum GameGuideLogic {
    static let folder = "guide"
    static let notesFile = "notes.txt"
    static let maxImages = 5
    /// the longest side an imported image is re-encoded at, in pixels
    static let maxPixels = 2048
    static let jpegQuality = 0.82
    /// the notes are a few pages at most: the cap keeps a pasted novel from being read at every game start
    static let maxNotesCharacters = 20_000

    static func imageName(slot: Int) -> String { "\(slot).jpg" }

    /// The slot of a file name inside `guide/` (`3.jpg` -> 3), nil for anything else (a leading zero, a temporary name, slot 0 or past the limit).
    static func slot(ofImageName name: String) -> Int? {
        guard name.hasSuffix(".jpg") else { return nil }
        let stem = String(name.dropLast(4))
        guard let first = stem.first, first != "0", stem.allSatisfy({ $0.isASCII && $0.isNumber }), let n = Int(stem) else { return nil }
        return (1...maxImages).contains(n) ? n : nil
    }

    /// The slots present in a folder listing, ascending, without duplicates.
    static func slots(inListing names: [String]) -> [Int] {
        Array(Set(names.compactMap(slot(ofImageName:)))).sorted()
    }

    static func canAddImage(count: Int) -> Bool { count < maxImages }

    /// How many of `incoming` images still fit when `count` are there.
    static func room(count: Int) -> Int { max(0, maxImages - count) }

    /// The slot a new image takes: the first free one.
    static func nextFreeSlot(_ present: [Int]) -> Int? {
        let used = Set(present)
        return (1...maxImages).first { !used.contains($0) }
    }

    /// Notes as stored: line breaks normalised to `\n`, control characters (but tab and newline) dropped, trailing blanks of every line and of
    /// the whole text removed, at most `maxNotesCharacters`. Empty after cleaning -> empty string (the file is then deleted).
    static func cleanNotes(_ raw: String) -> String {
        let unified = raw.replacingOccurrences(of: "\r\n", with: "\n").replacingOccurrences(of: "\r", with: "\n")
        let kept = unified.unicodeScalars.filter { s in
            s == "\n" || s == "\t" || !(s.value < 0x20 || s.value == 0x7F || (0x80...0x9F).contains(s.value) || s.value == 0x2028 || s.value == 0x2029)
        }
        var text = String(String.UnicodeScalarView(kept))
        text = text.split(separator: "\n", omittingEmptySubsequences: false)
            .map { line in
                var l = Substring(line)
                while let last = l.last, last == " " || last == "\t" { l = l.dropLast() }
                return String(l)
            }
            .joined(separator: "\n")
        if text.count > maxNotesCharacters { text = String(text.prefix(maxNotesCharacters)) }
        return text.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// Whether there is something to show in game.
    static func hasContent(notes: String, imageCount: Int) -> Bool {
        imageCount > 0 || !cleanNotes(notes).isEmpty
    }

    /// `order` with the element at `from` moved to `to` (both clamped); the same array when nothing moves.
    static func moved<T>(_ order: [T], from: Int, to: Int) -> [T] {
        guard order.indices.contains(from) else { return order }
        let dest = min(max(0, to), order.count - 1)
        guard dest != from else { return order }
        var out = order
        let item = out.remove(at: from)
        out.insert(item, at: dest)
        return out
    }

    struct Rename: Equatable {
        let from: String
        let to: String
    }

    /// The renames that turn the images at `order` (current slots, in the wanted display order) into the contiguous slots 1...n, in the wanted
    /// order. Two phases through temporary names (all the moves out of the way first), so no step overwrites a file still to be moved
    /// (a swap of 1 and 2 is 1 to tmp-2, 2 to tmp-1, then the two back). Empty when the slots already are 1...n in order. Slots past the limit or
    /// repeated are ignored.
    static func renames(order: [Int]) -> [Rename] {
        var seen = Set<Int>()
        let slots = order.filter { (1...maxImages).contains($0) && seen.insert($0).inserted }
        var moves: [(from: Int, to: Int)] = []
        for (i, s) in slots.enumerated() where s != i + 1 { moves.append((s, i + 1)) }
        let out = moves.map { Rename(from: imageName(slot: $0.from), to: "tmp-\($0.to).jpg") }
        return out + moves.map { Rename(from: "tmp-\($0.to).jpg", to: imageName(slot: $0.to)) }
    }

    /// The temporary names a crashed reorder may have left in the folder (swept at the next load).
    static func isTemporaryName(_ name: String) -> Bool {
        name.hasPrefix("tmp-") && name.hasSuffix(".jpg")
    }

    /// The line under « Guide et carte » on the game page: nil when empty. Counts only, localized by the caller.
    static func summary(notes: Bool, images: Int) -> (notes: Bool, images: Int)? {
        (notes || images > 0) ? (notes, min(images, maxImages)) : nil
    }
}
