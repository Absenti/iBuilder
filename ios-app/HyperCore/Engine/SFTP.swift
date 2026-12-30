import Foundation
import Security

/// A NAS reached over SFTP (the reference app's `GameAppNas.cs`: host, port, user, folder, the server's key pinned, the
/// password in the Keychain).  Everything runs in the Rust core (`ibuilder_sftp_*`, crates/ibuilder-sftp: russh, pure Rust);
/// this file is the settings record, the Keychain and the three calls.  Opt-in: nothing here is called until the user adds a
/// NAS, and it only ever talks to the one `host:port` of that record.
struct SFTPConfig: Codable, Hashable {
    var host: String
    var port: Int
    var user: String
    /// the folder that holds the games, as typed (empty: the login folder)
    var folder: String
    /// "password" or "key"
    var auth: String
    /// the pinned server key, `SHA256:<base64>` (empty until the user trusted it)
    var hostKey: String
    var hostKeyAlgorithm: String

    var isComplete: Bool { !host.trimmingCharacters(in: .whitespaces).isEmpty && !user.isEmpty && (1...65535).contains(port) }
    var label: String { "\(user)@\(host)" + (port == 22 ? "" : ":\(port)") }
}

/// The password, or the private key and its passphrase, in the Keychain: this device only, never in the sources file, never in a
/// log, never in a backup (`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`).
enum SFTPSecrets {
    private static let service = "dev.ibuildernx.sftp"

    private static func query(_ id: String, _ field: String) -> [String: Any] {
        [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service, kSecAttrAccount as String: "\(id).\(field)"]
    }

    /// When the Keychain refuses (an app signed with no application identifier, as the simulator build is: -34018), the secret is held
    /// in memory until the app quits and is never written anywhere else: the user types it again at the next launch.
    private static var memory: [String: String] = [:]
    /// What this process read or stored, for the files of a transfer that start once the phone is locked (the item cannot be read then).
    private static var seen: [String: String] = [:]
    private static let lock = NSLock()

    /// The Keychain's status (0 = stored there).
    @discardableResult
    static func set(_ value: String, source id: String, field: String) -> OSStatus {
        var q = query(id, field)
        SecItemDelete(q as CFDictionary)
        lock.lock(); memory["\(id).\(field)"] = nil; seen["\(id).\(field)"] = value.isEmpty ? nil : value; lock.unlock()
        guard !value.isEmpty else { return errSecSuccess }
        q[kSecValueData as String] = Data(value.utf8)
        q[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        let status = SecItemAdd(q as CFDictionary, nil)
        if status != errSecSuccess { lock.lock(); memory["\(id).\(field)"] = value; lock.unlock() }
        return status
    }

    static func get(source id: String, field: String) -> String? {
        lock.lock(); let held = memory["\(id).\(field)"]; lock.unlock()
        if let held { return held }
        var q = query(id, field)
        q[kSecReturnData as String] = true
        q[kSecMatchLimit as String] = kSecMatchLimitOne
        var out: AnyObject?
        let status = SecItemCopyMatching(q as CFDictionary, &out)
        if status == errSecInteractionNotAllowed {
            lock.lock(); defer { lock.unlock() }
            return seen["\(id).\(field)"]
        }
        let value = status == errSecSuccess ? (out as? Data).flatMap { String(data: $0, encoding: .utf8) } : nil
        lock.lock(); seen["\(id).\(field)"] = value; lock.unlock()
        return value
    }

    static func hasSecret(source id: String) -> Bool { get(source: id, field: "secret") != nil }

    static func delete(source id: String) {
        lock.lock()
        for f in ["secret", "passphrase"] { memory["\(id).\(f)"] = nil; seen["\(id).\(f)"] = nil }
        lock.unlock()
        for f in ["secret", "passphrase"] { SecItemDelete(query(id, f) as CFDictionary) }
    }
}

enum SFTP {
    struct HostKey: Equatable { let fingerprint: String; let algorithm: String }
    struct Listing { let root: String; let note: String?; let files: [Entry] }
    struct Entry { let rel: String; let size: Int64; let path: String }

    static let cancelled: Int32 = -6   // IBUILDER_E_CANCELLED: every cancellable core call (SFTP, LAN) stopped by its flag
    static let cutShort: Int32 = -4    // IBUILDER_E_IO: the only failure that trying again can end (not a refused/unreadable key, password, right, missing file, nor a full disk)

    /// The server's key, read without logging in.
    static func hostKey(host: String, port: Int) -> Result<HostKey, SourceError> {
        var buf = [CChar](repeating: 0, count: 512)
        let rc = host.withCString { ibuilder_sftp_hostkey($0, Int32(port), &buf, 512) }
        guard rc >= 0 else { return .failure(SourceError(text: Engine.lastError())) }
        let f = String(cString: buf).split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
        guard f.count >= 2 else { return .failure(SourceError(text: String(localized: "réponse illisible du serveur"))) }
        return .success(HostKey(fingerprint: f[0], algorithm: f[1]))
    }

    /// Lists the games folder (one level of subfolders).  `secret` is the password or the private key text.  `cancel` stops it at any step, the
    /// connection included (`SourceError.cancelledText`).
    static func list(_ cfg: SFTPConfig, secret: String, passphrase: String?, cancel: CancelFlag = CancelFlag()) -> Result<Listing, SourceError> {
        var cap = 64 * 1024
        for _ in 0..<2 {
            var buf = [CChar](repeating: 0, count: cap)
            let rc = cancel.bridgingToCore(partPath: nil, total: 0, progress: nil) { flag in
                call(cfg, secret: secret, passphrase: passphrase) { host, user, kind, sec, pass, pin in
                    cfg.folder.withCString { ibuilder_sftp_list_cancellable(host, Int32(cfg.port), user, kind, sec, pass, pin, $0, flag, &buf, Int32(cap)) }
                }
            }
            if rc == cancelled { return .failure(SourceError(text: SourceError.cancelledText)) }
            if rc < 0 { return .failure(SourceError(text: Engine.lastError())) }
            if Int(rc) >= cap { cap = Int(rc) + 1; continue }
            var root = "", note: String?
            var files: [Entry] = []
            for line in String(cString: buf).split(separator: "\n") {
                let f = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
                switch f.first {
                case "root" where f.count >= 2: root = f[1]
                case "note" where f.count >= 2: note = f[1]
                case "file" where f.count >= 4: files.append(Entry(rel: f[1], size: Int64(f[2]) ?? 0, path: f[3]))
                default: break
                }
            }
            return .success(Listing(root: root, note: note, files: files))
        }
        return .failure(SourceError(text: String(localized: "liste trop longue")))
    }

    /// Lists subdirectories of `folder` (used by the visual SFTP folder picker).
    static func listDirs(_ cfg: SFTPConfig, secret: String, passphrase: String?, folder: String? = nil) -> Result<(root: String, dirs: [String]), SourceError> {
        let target = folder ?? cfg.folder
        var cap = 16 * 1024
        for _ in 0..<2 {
            var buf = [CChar](repeating: 0, count: cap)
            let rc = call(cfg, secret: secret, passphrase: passphrase) { host, user, kind, sec, pass, pin in
                target.withCString { ibuilder_sftp_list_dirs(host, Int32(cfg.port), user, kind, sec, pass, pin, $0, &buf, Int32(cap)) }
            }
            if rc < 0 { return .failure(SourceError(text: Engine.lastError())) }
            if Int(rc) >= cap { cap = Int(rc) + 1; continue }
            var root = ""
            var dirs: [String] = []
            for line in String(cString: buf).split(separator: "\n") {
                let f = line.split(separator: "\t", maxSplits: 1, omittingEmptySubsequences: false).map(String.init)
                if f.first == "root", f.count >= 2 { root = f[1] }
                else if f.first == "dir", f.count >= 2 { dirs.append(f[1]) }
            }
            return .success((root: root, dirs: dirs))
        }
        return .failure(SourceError(text: String(localized: "liste trop longue")))
    }

    /// Copies `remote` into `part` (continued when it is already there).  Returns the core's code: 0, `cancelled`, or an error.
    static func download(_ cfg: SFTPConfig, secret: String, passphrase: String?, remote: String, part: String, cancel: UnsafeMutablePointer<Int32>) -> Int32 {
        call(cfg, secret: secret, passphrase: passphrase) { host, user, kind, sec, pass, pin in
            remote.withCString { r in part.withCString { p in
                ibuilder_sftp_download(host, Int32(cfg.port), user, kind, sec, pass, pin, r, p, cancel)
            } }
        }
    }

    /// What the download that just returned on this thread did (`ibuilder_sftp_download_stats`).
    static func lastDownloadStats() -> DownloadReport {
        DownloadReport(parsing: Engine.text { buf, cap in ibuilder_sftp_download_stats(buf, cap) })
    }

    /// Uploads `local` to `remote` atomically (`<remote>.<installation>.part`, then rename). Returns the core's code: 0, `cancelled`, or an error.
    static func upload(_ cfg: SFTPConfig, secret: String, passphrase: String?, local: String, remote: String, cancel: UnsafeMutablePointer<Int32>) -> Int32 {
        call(cfg, secret: secret, passphrase: passphrase) { host, user, kind, sec, pass, pin in
            local.withCString { l in remote.withCString { r in
                ibuilder_sftp_upload(host, Int32(cfg.port), user, kind, sec, pass, pin, l, r, SaveSidecar.installID, cancel, nil)
            } }
        }
    }

    private static func call(_ cfg: SFTPConfig, secret: String, passphrase: String?,
                             _ body: (UnsafePointer<CChar>, UnsafePointer<CChar>, UnsafePointer<CChar>, UnsafePointer<CChar>,
                                      UnsafePointer<CChar>?, UnsafePointer<CChar>) -> Int32) -> Int32 {
        cfg.host.withCString { h in cfg.user.withCString { u in cfg.auth.withCString { k in secret.withCString { s in cfg.hostKey.withCString { pin in
            if let passphrase, !passphrase.isEmpty { return passphrase.withCString { body(h, u, k, s, $0, pin) } }
            return body(h, u, k, s, nil, pin)
        } } } } }
    }
}
