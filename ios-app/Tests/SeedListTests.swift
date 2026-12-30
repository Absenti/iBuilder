import Foundation
import Network

/// The downloaded seed lists (Engine/SeedListsLogic.swift, SeedListStore.swift) against a real HTTP server on this machine, and the licence list of the app.
func runSeedListTests(assertFn: @escaping (Bool, String) -> Void) {
    testSeedListIndex(assertFn)
    testSeedListRequests(assertFn)
    testSeedListDownloads(assertFn)
    testSeedListIndexTellsTheGameSwitches(assertFn)
    testLicences(assertFn)
}

private typealias L = SeedListsLogic
private let a = "0100000000010000", b = "0100000000020000", c = "0100000000030000", d = "0100000000040000"

/// Four lists as scripts/seed-lists.py lays them: `b` and `d` are the same bytes, once in the file; `a` is a collection whose other program is `c`.
private struct Published {
    let lists: [String: Data]
    let file: Data
    let index: String

    init(url: String = "https://github.com/x/y.bin") {
        let one = Data((0 ..< 5000).map { UInt8(truncatingIfNeeded: $0 &* 7) }), two = Data("shared by two games".utf8), three = Data(repeating: 9, count: 70_000)
        lists = [a: one, b: two, c: three, d: two]
        file = one + two + three
        func row(_ id: String, _ at: Int, _ bytes: Data, _ stages: String, _ programs: String) -> String {
            "\(id)\t\(at)\t\(bytes.count)\t\(L.sha256(bytes))\t12\tblob\t\(stages)\t\(programs)"
        }
        index = ["# comment", "file\tx.bin\t\(file.count)\t\(L.sha256(file))", "url\t\(url)",
                 row(a, 0, one, "-", c), row(b, one.count, two, "geo", "-"), row(c, one.count + two.count, three, "geo,tess", "-"), row(d, one.count, two, "-", "-"),
                 "G\t\(b)\tv\tg"].joined(separator: "\n") + "\n"
    }
}

private func testSeedListIndex(_ check: (Bool, String) -> Void) {
    let p = Published()
    guard let x = L.Index.parse(p.index) else { return check(false, "seed lists: the index is read") }
    check(x.entries.count == 4 && x.size == Int64(p.file.count), "seed lists: every row, and the file's size")
    check(x.needed(by: a.lowercased()).map(\.id) == [a, c], "seed lists: a collection needs its other program's list too")
    check(x.needed(by: b).map(\.id) == [b] && x.needed(by: "0100FFFFFFFFFFFF").isEmpty, "seed lists: a game alone, a game without one")
    check(x.entries[c]?.stages == ["geo", "tess"] && x.entries[a]?.stages.isEmpty == true, "seed lists: the stages")
    check(L.Index.parse("") == nil && L.Index.parse("file\tx\t9\taa\nurl\thttps://x/y\n") == nil, "seed lists: an app without lists has no index")
    // a collection whose first program has no list of its own: the other programs' are what it needs
    let e = "0100000000050000"
    let y = L.Index.parse(p.index + "P\t\(e)\t\(c),\(b),0100FFFFFFFFFFFF\n")
    check(y?.needed(by: e.lowercased()).map(\.id) == [c, b] && y?.entries.count == 4, "seed lists: a collection without a list of its own needs its programs'")
    // a row that points outside the file, or at more than a list, is not believed
    let sha = String(repeating: "a", count: 64)
    for (at, n) in [("0", "10"), ("-1", "5"), ("5", "5"), ("9223372036854775807", "5"), ("0", "0")] {
        check(L.Index.parse("file\tx\t9\taa\nurl\thttps://x/y\n\(a)\t\(at)\t\(n)\t\(sha)\t1\tb\t-\t-\n") == nil, "seed lists: \(at)+\(n) is outside a file of 9 bytes")
    }
    check(L.Index.parse("file\tx\t99999999999\taa\nurl\thttps://x/y\n\(a)\t0\t\(L.maxListBytes + 1)\t\(sha)\t1\tb\t-\t-\n") == nil, "seed lists: a list over the cap")
    check(!L.hasStartRows("# c\nG\tv\tg\n") && L.hasStartRows("G\tv\tg\nR\t00\n"), "seed lists: mesh pairs alone are nothing to start from")
}

private func testSeedListRequests(_ check: (Bool, String) -> Void) {
    let x = L.Index.parse(Published().index)!
    let all = Array(x.entries.values)
    let spans = L.spans(all, most: 6000)
    check(spans.map(\.range) == ["bytes=0-5018", "bytes=5019-75018"], "seed lists: neighbours go together up to the cap, got \(spans.map(\.range))")
    check(Set(spans.flatMap(\.entries).map(\.id)) == Set(all.map(\.id)) && spans.reduce(0) { $0 + $1.size } == x.size, "seed lists: every list once, and not a byte twice")
    check(L.spans([x.entries[a]!, x.entries[c]!]).count == 2, "seed lists: what lies between two lists is not asked for")
    check(L.spans([x.entries[d]!, x.entries[b]!]) == L.spans([x.entries[b]!, x.entries[d]!]) && L.spans([x.entries[b]!, x.entries[d]!]).count == 1, "seed lists: a shared list is asked for once")
    let s = spans[0]
    func said(_ status: Int, _ range: String?, _ n: Int64) -> L.Failure? { L.refusal(status: status, contentRange: range, length: n, span: s, total: x.size) }
    check(said(206, "bytes 0-5018/75019", 5019) == nil && said(206, "bytes 0-5018/75019", -1) == nil, "seed lists: the part asked for")
    check(said(200, nil, 75019) == .wrongPart || said(200, nil, 75019) == .server(200), "seed lists: a server that ignores Range is refused before its 68 MB")
    check(said(206, "bytes 0-5018/99999", 5019) == .wrongPart, "seed lists: another file under the same name")
    check(said(206, "bytes 0-5018/75019", 6000) == .wrongPart && said(206, nil, 5019) == .wrongPart, "seed lists: another length, no range said")
    check(said(404, nil, 9) == .notPublished && said(503, nil, 0) == .server(503), "seed lists: not published yet, a server down")
    check(L.mayFollow(URL(string: "https://release-assets.githubusercontent.com/a?b=c")) && L.mayFollow(URL(string: "https://github.com/x")), "seed lists: GitHub's own hosts")
    for u in ["http://github.com/x", "https://evil.example/x", "https://githubusercontent.com.evil.example/x", "https://notgithub.com/x"] {
        check(!L.mayFollow(URL(string: u)), "seed lists: \(u) is not followed")
    }
    let t = Date(timeIntervalSince1970: 1_000_000)
    check(L.mayRetry(after: nil, now: t) && !L.mayRetry(after: t, now: t.addingTimeInterval(60)) && L.mayRetry(after: t, now: t.addingTimeInterval(601))
          && L.mayRetry(after: t, now: t.addingTimeInterval(-5)), "seed lists: a server that failed is left alone for ten minutes")
}

/// What the local server does with a request.
private enum Mode: String, CaseIterable { case good, redirected, notFound, down, wholeFile, cut, wrongBytes, tooLong, otherFile, silent }

private final class LocalServer: @unchecked Sendable {
    let port: UInt16
    private let listener: NWListener
    private let queue = DispatchQueue(label: "seed-list-server")
    private let lock = NSLock()
    private var _asked: [String] = []
    private var _mode = Mode.good
    private let file: Data
    var mode: Mode { get { lock.lock(); defer { lock.unlock() }; return _mode } set { lock.lock(); _mode = newValue; _asked = []; lock.unlock() } }
    /// the request lines and their Range headers
    var asked: [String] { lock.lock(); defer { lock.unlock() }; return _asked }

    init?(file: Data) {
        self.file = file
        let params = NWParameters.tcp
        params.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: .any)
        guard let l = try? NWListener(using: params) else { return nil }
        listener = l
        let ready = DispatchSemaphore(value: 0)
        l.stateUpdateHandler = { if case .ready = $0 { ready.signal() } }
        l.newConnectionHandler = { _ in }
        l.start(queue: queue)
        guard ready.wait(timeout: .now() + 10) == .success, let p = l.port?.rawValue else { return nil }
        port = p
        l.newConnectionHandler = { [weak self] c in
            guard let self else { return }
            c.start(queue: self.queue)
            self.read(c, Data())
        }
    }

    func stop() { listener.cancel() }

    private func read(_ c: NWConnection, _ got: Data) {
        c.receive(minimumIncompleteLength: 1, maximumLength: 65536) { [weak self] data, _, done, _ in
            guard let self else { return }
            let all = got + (data ?? Data())
            if let text = String(data: all, encoding: .utf8), text.contains("\r\n\r\n") { self.answer(c, text) } else if !done { self.read(c, all) }
        }
    }

    private func answer(_ c: NWConnection, _ text: String) {
        let lines = text.components(separatedBy: "\r\n")
        let range = lines.first { $0.lowercased().hasPrefix("range:") }.map { $0.dropFirst(6).trimmingCharacters(in: .whitespaces) } ?? "-"
        lock.lock()
        _asked.append("\(lines[0]) \(range)")
        let mode = _mode
        lock.unlock()
        let ends = range.replacingOccurrences(of: "bytes=", with: "").split(separator: "-").compactMap { Int($0) }
        guard ends.count == 2, ends[1] < file.count, mode != .silent else { return mode == .silent ? () : c.cancel() }
        var body = file.subdata(in: ends[0] ..< ends[1] + 1)
        var status = "206 Partial Content", extra = "Content-Range: bytes \(ends[0])-\(ends[1])/\(file.count)\r\n", said = body.count
        switch mode {
        case .good, .silent: break
        case .redirected:
            if !lines[0].contains("/moved") { status = "302 Found"; extra = "Location: /moved\r\n"; body = Data(); said = 0 }
        case .notFound: status = "404 Not Found"; extra = ""; body = Data("no".utf8); said = 2
        case .down: status = "503 Service Unavailable"; extra = ""; body = Data(); said = 0
        case .wholeFile: status = "200 OK"; extra = ""; body = file; said = file.count
        case .cut: body = body.prefix(body.count / 2)
        case .wrongBytes: body[body.startIndex + body.count / 2] ^= 1
        case .tooLong: body += Data(repeating: 0, count: 4096); said = -1
        case .otherFile: extra = "Content-Range: bytes \(ends[0])-\(ends[1])/\(file.count + 1)\r\n"
        }
        let head = "HTTP/1.1 \(status)\r\n\(extra)" + (said >= 0 ? "Content-Length: \(said)\r\n" : "") + "Connection: close\r\n\r\n"
        c.send(content: Data(head.utf8) + body, isComplete: true, completion: .contentProcessed { _ in c.cancel() })
    }
}

/// `work` to its end, for the synchronous tests.
private func wait<T>(_ work: @escaping @Sendable () async -> T) -> T {
    let done = DispatchSemaphore(value: 0)
    nonisolated(unsafe) var out: T?
    Task.detached { out = await work(); done.signal() }
    done.wait()
    return out!
}

private func testSeedListDownloads(_ check: (Bool, String) -> Void) {
    let fm = FileManager.default
    let docs = fm.temporaryDirectory.appendingPathComponent("seed-lists-\(ProcessInfo.processInfo.processIdentifier)", isDirectory: true)
    try? fm.removeItem(at: docs)
    defer { try? fm.removeItem(at: docs) }
    let p = Published()
    guard let server = LocalServer(file: p.file) else { return check(false, "seed lists: the local server starts") }
    defer { server.stop() }
    let index = L.Index.parse(Published(url: "http://127.0.0.1:\(server.port)/lists.bin").index)!
    let store = SeedListStore(documents: docs, index: index, testHost: "127.0.0.1")
    func bytes(_ id: String) -> Data? { try? Data(contentsOf: store.url(of: id)) }
    func leftovers() -> [String] {
        (fm.enumerator(atPath: docs.path)?.allObjects as? [String] ?? []).filter { !$0.hasSuffix(L.file) && $0 != L.folder && !L.isTitleID(($0 as NSString).lastPathComponent) }
    }

    // each way a server can fail: nothing kept, the reason said, and the list that was there stays
    let one = [index.entries[a]!]
    let failures: [(Mode, L.Failure)] = [(.notFound, .notPublished), (.down, .server(503)), (.wholeFile, .server(200)), (.cut, .offline), (.wrongBytes, .damaged),
                                         (.tooLong, .wrongPart), (.otherFile, .wrongPart)]
    for (mode, why) in failures {
        server.mode = mode
        let got = wait { await store.download(one) }
        check(got == why || (mode == .cut && got == .wrongPart), "seed lists, \(mode.rawValue): \(String(describing: got)), expected \(why)")
        check(bytes(a) == nil && leftovers().isEmpty, "seed lists, \(mode.rawValue): nothing is kept")
    }

    // one game's list, by Range, under a path that says no game
    server.mode = .good
    check(wait { await store.download(one) } == nil && bytes(a) == p.lists[a], "seed lists: one list is downloaded and is the one published")
    check(server.asked == ["GET /lists.bin HTTP/1.1 bytes=0-4999"], "seed lists: only its part is asked for, and no title ID: \(server.asked)")
    check(store.has(one[0]) && store.missing(index.needed(by: a)).map(\.id) == [c], "seed lists: what is here is not asked for again")

    // GitHub redirects: the part is asked for there too
    server.mode = .redirected
    check(wait { await store.download([index.entries[c]!]) } == nil && bytes(c) == p.lists[c], "seed lists: a redirect is followed")
    check(server.asked == ["GET /lists.bin HTTP/1.1 bytes=5019-75018", "GET /moved HTTP/1.1 bytes=5019-75018"], "seed lists: with the same range: \(server.asked)")

    // a list damaged on the disk (or an older app's) is asked for again; a failure leaves it
    try! Data("old".utf8).write(to: store.url(of: a))
    check(!store.has(one[0]) && !store.has(one[0], content: false), "seed lists: another content is not the list")
    server.mode = .wrongBytes
    _ = wait { await store.download(one) }
    check(bytes(a) == Data("old".utf8), "seed lists: the list that was there stays when the new one does not arrive")

    // « Tout télécharger »: interrupted, it keeps what it had and goes on from there
    try? fm.removeItem(at: docs)
    let all = Array(index.entries.values)
    server.mode = .good
    nonisolated(unsafe) var seen: [Int64] = []
    let lock = NSLock()
    check(wait { await store.download(all) { n in lock.lock(); seen.append(n); lock.unlock() } } == nil, "seed lists: all of them")
    check(all.allSatisfy { bytes($0.id) == p.lists[$0.id] } && store.missing(all, content: false).isEmpty, "seed lists: each game has its own, a shared list twice")
    check(seen == seen.sorted() && seen.last == index.size, "seed lists: the progress goes up to the whole file")
    try? fm.removeItem(at: store.url(of: b))
    server.mode = .good
    check(wait { await store.download(store.missing(all)) } == nil && server.asked.count == 1, "seed lists: only what is missing is asked for")

    // « Arrêter », on a server that says nothing
    server.mode = .silent
    let began = Date()
    let stopped: L.Failure? = wait {
        let t = Task { await store.download(one) }
        try? await Task.sleep(nanoseconds: 200_000_000)
        t.cancel()
        return await t.value
    }
    check(stopped == .stopped && Date().timeIntervalSince(began) < 5, "seed lists: stopped at once, got \(String(describing: stopped))")

    // « Arrêter » between two parts: the next request is made by a task that is cancelled already, and may end before anybody waits for it.  Each one ends all the same
    let ends = DispatchSemaphore(value: 0)
    for _ in 0 ..< 400 {
        Task.detached {
            withUnsafeCurrentTask { $0?.cancel() }
            if await store.download(one) == .stopped { ends.signal() }
        }
    }
    check((0 ..< 400).allSatisfy { _ in ends.wait(timeout: .now() + 10) == .success }, "seed lists: a request made by a stopped task ends")

    // no server at all, a full disk (the folder cannot be made)
    let nowhere = SeedListStore(documents: docs, index: L.Index.parse(Published(url: "http://127.0.0.1:9/x").index)!, testHost: "127.0.0.1")
    check(wait { await nowhere.download(one) } == .offline, "seed lists: no server")
    let refused = SeedListStore(documents: docs, index: L.Index.parse(Published(url: "http://127.0.0.1:\(server.port)/x").index)!)
    check(wait { await refused.download(one) } == .wrongPart, "seed lists: a plain http address is refused")
    let file = docs.appendingPathComponent("a-file")
    try! Data().write(to: file)
    server.mode = .good
    check(wait { await SeedListStore(documents: file, index: index, testHost: "127.0.0.1").download(one) } == .noRoom, "seed lists: a list that cannot be written")
}

/// « Tessellation » and « Géométrie » of a game page, for a game not built yet whose list is not in the app any more.
private func testSeedListIndexTellsTheGameSwitches(_ check: (Bool, String) -> Void) {
    let fm = FileManager.default
    let root = fm.temporaryDirectory.appendingPathComponent("seed-stages-\(ProcessInfo.processInfo.processIdentifier)", isDirectory: true)
    defer { try? fm.removeItem(at: root) }
    let games = root.appendingPathComponent("app/dm/games", isDirectory: true)
    try! fm.createDirectory(at: games, withIntermediateDirectories: true)
    try! Published().index.write(to: games.appendingPathComponent(L.index), atomically: true, encoding: .utf8)
    func detect(_ id: String) -> GameGfxFeatures {
        GameGfxFeatureDetector.detect(titleID: id, documentsDir: root.appendingPathComponent("docs"), bundleDir: root.appendingPathComponent("app"))
    }
    check(detect(b).geo && !detect(b).tess && detect(c).tess && !detect(a).geo, "seed lists: the index says the stages of a list that is not here")
}

private func testLicences(_ check: (Bool, String) -> Void) {
    let repo = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
    let entries = LicensesLogic.parse((try? String(contentsOf: repo.appendingPathComponent("licenses/components.tsv"), encoding: .utf8)) ?? "")
    check(entries.count >= 30 && Set(entries.map(\.file)).count == entries.count, "licences: the list of the repository is read, got \(entries.count)")
    for e in entries {
        let text = (try? String(contentsOf: repo.appendingPathComponent("licenses/\(e.file)"), encoding: .utf8)) ?? ""
        check(text.count > 200, "licences: \(e.name) has its text")
    }
    check(LicensesLogic.parse("# c\nx.txt\tX\t\tMIT\n../../x\tY\t\tMIT\nbad\n") == [.init(file: "x.txt", name: "X", version: "", licence: "MIT")], "licences: a row of another shape is not shown")
    check(LicensesLogic.Entry(file: "x", name: "X", version: "1.2", licence: "MIT").detail == "1.2 · MIT", "licences: version and licence")

    let fm = FileManager.default
    let app = fm.temporaryDirectory.appendingPathComponent("licences-\(ProcessInfo.processInfo.processIdentifier)", isDirectory: true)
    defer { try? fm.removeItem(at: app) }
    for (path, text) in ["Licenses/components.tsv": "x.txt\tX\t\tMIT\ngone.txt\tGone\t\tMIT\n", "Licenses/x.txt": "the text", "Licenses/NOTICE.md": "n", "dm/font/LICENSE-FONTS.txt": "ofl"] {
        let u = app.appendingPathComponent(path)
        try! fm.createDirectory(at: u.deletingLastPathComponent(), withIntermediateDirectories: true)
        try! text.write(to: u, atomically: true, encoding: .utf8)
    }
    let shown = LicensesLogic.entries(bundle: app, fontsName: "F", noticeName: "N")
    check(shown.map(\.name) == ["X", "F", "N"], "licences: the texts that are there, the fonts of the bundle, the notice: \(shown.map(\.name))")
    check(shown.map { LicensesLogic.text(of: $0, bundle: app) } == ["the text", "ofl", "n"], "licences: each opens its own text")
}
