import CryptoKit
import Foundation

/// The games' seed lists (`pso_manifest.tsv.gz`: the pipelines a first start compiles ahead), which the app downloads instead of carrying them.  Pure rules, unit-tested:
/// the index of the bundle, what to ask of the server, and what is accepted of its answer.  scripts/seed-lists.py writes the index and the published file.
enum SeedListsLogic {
    /// `Documents/seed-lists/<title ID>/pso_manifest.tsv.gz` (crates/ibuilder-pipeline/src/seedstore.rs reads it there)
    static let folder = "seed-lists"
    static let file = "pso_manifest.tsv.gz"
    /// `dm/games/pso_lists.tsv` in the bundle
    static let index = "pso_lists.tsv"
    /// One list at most (the largest, Ocarina of Time's, is 3 MB): an index that says more is not believed.
    static let maxListBytes: Int64 = 16 << 20
    /// « Tout télécharger » asks for neighbouring lists together, this much at once: what an interruption loses, and what is held in memory.
    static let spanBytes: Int64 = 4 << 20
    /// How long a build waits for its list before it starts (the download goes on behind it).
    static let buildWait: TimeInterval = 10
    /// After a failure the server is not asked again by itself for this long (a queue of builds, a game started three times).
    static let retryAfter: TimeInterval = 600

    struct Entry: Equatable {
        let id: String
        let offset: Int64
        let size: Int64
        let sha256: String
        let rows: Int
        /// `geo`, `tess`: the stages its rows name (`GameGfxFeatureDetector` asks before the list is here)
        let stages: Set<String>
        /// the other programs of a collection: their lists are read with this one's
        let programs: [String]
        var end: Int64 { offset + size }
    }

    struct Index: Equatable {
        let url: URL
        let size: Int64
        let entries: [String: Entry]
        /// the collections whose first program has no list of its own, and the other programs that have one
        var withoutOwn: [String: [String]] = [:]

        /// nil: no index (an app that carries its lists), or one that is not whole.  A line out of the file's bounds, or over the size of a list, is not believed.
        static func parse(_ text: String) -> Index? {
            var url: URL?, size: Int64 = 0
            var entries: [String: Entry] = [:]
            var withoutOwn: [String: [String]] = [:]
            for line in text.split(whereSeparator: \.isNewline) where !line.hasPrefix("#") {
                let c = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
                if c[0] == "file", c.count == 4 {
                    size = Int64(c[2]) ?? 0
                } else if c[0] == "url", c.count == 2 {
                    url = URL(string: c[1])
                } else if c[0] == "P", c.count == 3, isTitleID(c[1]) {
                    withoutOwn[c[1]] = c[2].split(separator: ",").map(String.init).filter(isTitleID)
                } else if c.count >= 8, isTitleID(c[0]), let at = Int64(c[1]), let n = Int64(c[2]), let rows = Int(c[4]),
                          at >= 0, n > 0, n <= maxListBytes, at <= size - n, c[3].count == 64 {
                    entries[c[0]] = Entry(id: c[0], offset: at, size: n, sha256: c[3].lowercased(), rows: rows,
                                          stages: Set(c[6].split(separator: ",").map(String.init)).subtracting(["-"]),
                                          programs: c[7].split(separator: ",").map(String.init).filter(isTitleID))
                }
            }
            guard let url, !entries.isEmpty else { return nil }
            return Index(url: url, size: size, entries: entries, withoutOwn: withoutOwn)
        }

        /// The lists a start of `titleID` reads: its own, and those of the other programs of a collection (which may be all it has).
        func needed(by titleID: String) -> [Entry] {
            let id = titleID.uppercased()
            guard let own = entries[id] else { return (withoutOwn[id] ?? []).compactMap { entries[$0] } }
            return [own] + own.programs.compactMap { entries[$0] }
        }

        /// What all the lists weigh on the server, a list several games share once.
        var allBytes: Int64 { size }
    }

    static func isTitleID(_ s: String) -> Bool {
        s.utf8.count == 16 && s.utf8.allSatisfy { ($0 >= 48 && $0 <= 57) || ($0 >= 65 && $0 <= 70) }
    }

    /// One request: neighbouring lists, in the file's order.
    struct Span: Equatable {
        var offset: Int64
        var size: Int64
        var entries: [Entry]
        var range: String { "bytes=\(offset)-\(offset + size - 1)" }
    }

    /// The requests that bring `entries`: lists that touch (or are the same bytes) go together, up to `most` a request.
    static func spans(_ entries: [Entry], most: Int64 = spanBytes) -> [Span] {
        var out: [Span] = []
        for e in entries.sorted(by: { ($0.offset, $0.id) < ($1.offset, $1.id) }) {
            if var last = out.last {
                let inside = e.offset >= last.offset && e.end <= last.offset + last.size
                if inside || (e.offset == last.offset + last.size && last.size + e.size <= most) {
                    last.size = max(last.size, e.end - last.offset)
                    last.entries.append(e)
                    out[out.count - 1] = last
                    continue
                }
            }
            out.append(Span(offset: e.offset, size: e.size, entries: [e]))
        }
        return out
    }

    /// Why an answer is not the bytes asked for, before any of them is read; nil when it is.  A server that ignores `Range` answers 200 with the whole file: refused, 68 MB are not
    /// read for one list.
    static func refusal(status: Int, contentRange: String?, length: Int64, span: Span, total: Int64) -> Failure? {
        switch status {
        case 206: break
        case 404: return .notPublished
        default: return .server(status)
        }
        guard contentRange?.trimmingCharacters(in: .whitespaces).lowercased() == "bytes \(span.offset)-\(span.offset + span.size - 1)/\(total)" else { return .wrongPart }
        // -1: the answer does not say its length; the bytes are counted as they come
        return length < 0 || length == span.size ? nil : .wrongPart
    }

    enum Failure: Error, Equatable {
        case offline
        case notPublished
        case server(Int)
        case wrongPart
        case damaged
        case noRoom
        case stopped

        /// For the log (French, like every line of it).
        var log: String {
            switch self {
            case .offline: return "pas de réseau, ou le serveur ne répond pas"
            case .notPublished: return "pas encore publiée"
            case .server(let code): return "le serveur a répondu \(code)"
            case .wrongPart: return "le serveur n'a pas envoyé la partie demandée"
            case .damaged: return "reçue abîmée, rien n'est gardé"
            case .noRoom: return "impossible à écrire, sans doute plus de place"
            case .stopped: return "arrêtée"
            }
        }
    }

    /// The lists of an answer: each one's bytes, checked against the index.  All of them, or none: one that does not match says the file is not the one the index speaks of.
    static func lists(in data: Data, of span: Span) -> [(entry: Entry, bytes: Data)]? {
        guard Int64(data.count) == span.size else { return nil }
        var out: [(Entry, Data)] = []
        for e in span.entries {
            let from = data.startIndex + Int(e.offset - span.offset)
            let bytes = data.subdata(in: from ..< from + Int(e.size))
            guard sha256(bytes) == e.sha256 else { return nil }
            out.append((e, bytes))
        }
        return out
    }

    static func sha256(_ data: Data) -> String {
        SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }

    /// A redirect is followed over HTTPS only, and to the hosts GitHub serves its release files from.  `testHost`: the local server of the tests.
    static func mayFollow(_ url: URL?, testHost: String? = nil) -> Bool {
        guard let url, let host = url.host?.lowercased() else { return false }
        if let testHost, host == testHost { return true }
        return url.scheme?.lowercased() == "https" && (host == "github.com" || host.hasSuffix(".githubusercontent.com"))
    }

    static func mayRetry(after failure: Date?, now: Date) -> Bool {
        guard let failure else { return true }
        let past = now.timeIntervalSince(failure)
        return past < 0 || past >= retryAfter   // a clock set back does not hold it for ever
    }

    /// Whether a list has something a start compiles from: more than comments and mesh pairs (what a build without the list leaves in the pack: `seedlist::Rows::for_the_start`).
    static func hasStartRows(_ text: String) -> Bool {
        text.split(whereSeparator: \.isNewline).contains { !$0.hasPrefix("#") && !$0.hasPrefix("G\t") }
    }
}
