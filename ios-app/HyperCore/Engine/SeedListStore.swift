import Foundation

/// The downloaded seed lists on the disk, and the one request that brings them.  No app state here: `SeedLists` decides when, the tests drive this against a local server.
struct SeedListStore: @unchecked Sendable {
    typealias L = SeedListsLogic

    let documents: URL
    let index: L.Index
    /// the tests' local server, which the redirect rule would refuse
    var testHost: String?

    private var root: URL { documents.appendingPathComponent(L.folder, isDirectory: true) }

    func url(of id: String) -> URL { root.appendingPathComponent(id, isDirectory: true).appendingPathComponent(L.file) }

    /// Whether the list is here as the index names it.  `content: false` compares the size only (a count over all of them).
    func has(_ e: L.Entry, content: Bool = true) -> Bool {
        let u = url(of: e.id)
        guard let size = try? FileManager.default.attributesOfItem(atPath: u.path)[.size] as? NSNumber, size.int64Value == e.size else { return false }
        guard content else { return true }
        return (try? Data(contentsOf: u)).map(L.sha256) == e.sha256
    }

    func missing(_ entries: [L.Entry], content: Bool = true) -> [L.Entry] { entries.filter { !has($0, content: content) } }

    /// Whole or not at all: written beside and renamed, so a kill or a full disk leaves the list that was there (or none).
    private func install(_ bytes: Data, of e: L.Entry) throws {
        let to = url(of: e.id)
        try FileManager.default.createDirectory(at: to.deletingLastPathComponent(), withIntermediateDirectories: true)
        try bytes.write(to: to, options: .atomic)
    }

    /// Brings `entries`, a request at a time; what one request brought is kept whatever the next one does.  `progress`: the bytes received so far.  Cancelling the task stops it.
    func download(_ entries: [L.Entry], progress: @escaping @Sendable (Int64) -> Void = { _ in }) async -> L.Failure? {
        var done: Int64 = 0
        for span in L.spans(entries) {
            let before = done
            switch await SeedListRequest.get(span, index: index, testHost: testHost, progress: { progress(before + $0) }) {
            case .failure(let why): return Task.isCancelled ? .stopped : why
            case .success(let data):
                guard let lists = L.lists(in: data, of: span) else { return .damaged }
                do {
                    for l in lists { try install(l.bytes, of: l.entry) }
                } catch {
                    return .noRoom
                }
                done += span.size
                progress(done)
            }
        }
        // they are downloaded again when they are lost: not the backup's to carry
        var folder = root
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try? folder.setResourceValues(values)
        return nil
    }
}

/// One GET of a part of the published file.  The URL is the file's, the same for every game: neither a title ID nor a name leaves the device.  An ephemeral session: no cookie, no
/// cache, no credential.
private final class SeedListRequest: NSObject, URLSessionDataDelegate {
    typealias L = SeedListsLogic
    private let span: L.Span
    private let total: Int64
    private let testHost: String?
    private let progress: @Sendable (Int64) -> Void
    // written on the session's own serial queue only
    private var data = Data()
    private var failure: L.Failure?
    /// The end, and who waits for it, whichever comes first: a request whose task is cancelled already (« Arrêter » between two parts) can end before anybody waits.
    private let lock = NSLock()
    private var ended: Result<Data, L.Failure>?
    private var waiter: CheckedContinuation<Result<Data, L.Failure>, Never>?

    private init(span: L.Span, total: Int64, testHost: String?, progress: @escaping @Sendable (Int64) -> Void) {
        self.span = span
        self.total = total
        self.testHost = testHost
        self.progress = progress
    }

    static func get(_ span: L.Span, index: L.Index, testHost: String?, progress: @escaping @Sendable (Int64) -> Void) async -> Result<Data, L.Failure> {
        guard L.mayFollow(index.url, testHost: testHost) else { return .failure(.wrongPart) }
        let c = URLSessionConfiguration.ephemeral
        c.httpCookieStorage = nil
        c.httpShouldSetCookies = false
        c.urlCache = nil
        c.requestCachePolicy = .reloadIgnoringLocalCacheData
        c.urlCredentialStorage = nil
        c.timeoutIntervalForRequest = 20
        c.timeoutIntervalForResource = 120
        c.waitsForConnectivity = false
        let me = SeedListRequest(span: span, total: index.size, testHost: testHost, progress: progress)
        let session = URLSession(configuration: c, delegate: me, delegateQueue: nil)
        defer { session.finishTasksAndInvalidate() }
        let task = session.dataTask(with: me.request(index.url))
        return await withTaskCancellationHandler {
            await withCheckedContinuation { cont in
                me.wait(cont)
                task.resume()
            }
        } onCancel: {
            task.cancel()
        }
    }

    private func wait(_ cont: CheckedContinuation<Result<Data, L.Failure>, Never>) {
        let result = lock.withLock { () -> Result<Data, L.Failure>? in
            if ended == nil { waiter = cont }
            return ended
        }
        if let result { cont.resume(returning: result) }
    }

    private func end(_ result: Result<Data, L.Failure>) {
        let cont = lock.withLock { () -> CheckedContinuation<Result<Data, L.Failure>, Never>? in
            guard ended == nil else { return nil }
            ended = result
            return waiter
        }
        cont?.resume(returning: result)
    }

    private func request(_ url: URL) -> URLRequest {
        var r = URLRequest(url: url)
        r.setValue(span.range, forHTTPHeaderField: "Range")
        r.setValue("identity", forHTTPHeaderField: "Accept-Encoding")   // the bytes as they are published
        return r
    }

    private func give(_ why: L.Failure, _ task: URLSessionTask) {
        if failure == nil { failure = why }
        task.cancel()
    }

    /// GitHub answers a release's file with a redirect to where it is stored: the part asked for is asked there too.
    func urlSession(_ s: URLSession, task: URLSessionTask, willPerformHTTPRedirection _: HTTPURLResponse, newRequest: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        guard let url = newRequest.url, L.mayFollow(url, testHost: testHost) else {
            give(.wrongPart, task)
            return completionHandler(nil)
        }
        completionHandler(request(url))
    }

    func urlSession(_ s: URLSession, dataTask: URLSessionDataTask, didReceive response: URLResponse, completionHandler: @escaping (URLSession.ResponseDisposition) -> Void) {
        let http = response as? HTTPURLResponse
        if let why = L.refusal(status: http?.statusCode ?? 0, contentRange: http?.value(forHTTPHeaderField: "Content-Range"), length: response.expectedContentLength, span: span, total: total) {
            if failure == nil { failure = why }
            return completionHandler(.cancel)
        }
        completionHandler(.allow)
    }

    func urlSession(_ s: URLSession, dataTask: URLSessionDataTask, didReceive chunk: Data) {
        guard Int64(data.count + chunk.count) <= span.size else { return give(.wrongPart, dataTask) }
        data.append(chunk)
        progress(Int64(data.count))
    }

    func urlSession(_ s: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        let result: Result<Data, L.Failure>
        if let failure {
            result = .failure(failure)
        } else if error != nil {
            result = .failure(.offline)
        } else if Int64(data.count) == span.size {
            result = .success(data)
        } else {
            result = .failure(.wrongPart)   // an answer cut short
        }
        end(result)
    }
}
