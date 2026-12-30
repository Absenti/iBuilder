import Foundation

/// What the app leaves in its `tmp/` (NSTemporaryDirectory) and may remove: the files it writes there to hand to the share sheet or to read
/// back once (shader pack exports, log zips, engine and profile packs, NAS downloads waiting to be applied, upload zips, mod imports, save
/// snapshots made for an upload). iOS empties `tmp/` only when it decides to, so a share that was never finished kept hundreds of megabytes
/// there. Pure: in the logic tests.
enum TempSweepLogic {
    /// An item older than this at launch is not in use: nothing of the previous process is still running.
    static let minAge: TimeInterval = 600

    /// Our names, by the writer that makes them (keep in step with every `temporaryDirectory` writer of the app).
    static func isOurs(_ name: String) -> Bool {
        let n = name.lowercased()
        if n.hasSuffix(".shaders.tar") || n.hasSuffix(".shaders.tar.part") { return true }   // ShaderPackTransfer export / mirror download
        if n.hasSuffix("logs.zip") { return true }                                              // GameSheet / SettingsHome / PlayerHome log zips
        if n.hasSuffix("air-report.txt") { return true }                                        // AirReportStore email / share attachment
        if n.hasPrefix("logs-") || n.hasPrefix("ibuildernx-logs-") { return true }             // their staging folders, DrawNothing's
        if n.hasPrefix("engine-") && n.hasSuffix(".ibhost") { return true }                    // EngineHostCard export
        if n.hasPrefix("nas-host-") && n.hasSuffix(".ibhost") { return true }                  // EngineHostCard NAS download
        if n.hasPrefix("pack-") && n.hasSuffix(".ibota") { return true }                       // ProfilePacksCard export
        if n.hasPrefix("readers-") && (n.hasSuffix(".ibreaders") || n == "readers-etags") { return true } // FormatReadersCard import / download
        if n.hasPrefix("nas-save-") && n.hasSuffix(".zip") { return true }                     // GameSheet NAS save download
        if n.hasPrefix("upload-") && n.hasSuffix(".zip") { return true }                       // UploadStore zips
        if n.hasPrefix("mod-import-") { return true }                                           // ModsSheet
        if n.hasPrefix("snapshot-") { return true }                                             // SaveVault.materializedPayload for an upload
        if n.hasPrefix("save-export-") { return true }                                          // Saves.withLiveSaveArchiveFolder staging dir
        if n.hasPrefix("shader-sync-") { return true }                                          // ShaderPackSync: NAS pack download (.tar.part), listing, staging, PSO and CAS delta files
        if n.hasPrefix(".shader-sync-") { return true }                                         // ShaderDeltaSyncLogic.exportCasDelta's partial delta, next to ShaderPackSync's
        if n.hasSuffix(".p12") || n.hasSuffix(".pfx") || n == "prod.keys" || n.hasSuffix(".keys") { return true } // SafeFileImporter asCopy: true copies of signing/key secrets
        return false
    }

    static func shouldRemove(name: String, age: TimeInterval) -> Bool {
        age >= minAge && isOurs(name)
    }

    /// Returns `true` when `url` resides inside `tmpRoot` (e.g. a `UIDocumentPickerViewController(..., asCopy: true)` temporary copy).
    static func isInTemp(_ url: URL, tmpRoot: URL = FileManager.default.temporaryDirectory) -> Bool {
        let path = url.standardizedFileURL.path
        let root = tmpRoot.standardizedFileURL.path
        let prefix = root.hasSuffix("/") ? root : root + "/"
        return path.hasPrefix(prefix)
    }

    /// A file handed to the share sheet is removed once the sheet is closed, when it is one of these temporary files (a capture or an IPA in
    /// Documents is the user's and stays).
    static func removeAfterShare(_ url: URL, tmpRoot: URL) -> Bool {
        isInTemp(url, tmpRoot: tmpRoot) && isOurs(url.lastPathComponent)
    }

    /// The share or the mail is over: the temporary files go, with the staging folder made for them.
    static func shared(_ urls: [URL], tmpRoot: URL = FileManager.default.temporaryDirectory) {
        for url in urls.flatMap({ [$0, $0.deletingLastPathComponent()] }) where removeAfterShare(url, tmpRoot: tmpRoot) {
            try? FileManager.default.removeItem(at: url)
        }
    }
}
