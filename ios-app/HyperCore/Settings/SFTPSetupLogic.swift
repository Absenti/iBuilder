import Foundation

/// « Source SFTP » sheet: whether the pinned server key still belongs to the host and port in the fields.  Pure: in the Swift gate.
enum SFTPSetupLogic {
    /// `host:port`, the host trimmed and lower-cased (a host name is not case-sensitive)
    static func endpoint(host: String, port: Int) -> String {
        host.trimmingCharacters(in: .whitespaces).lowercased() + ":" + String(port)
    }

    /// A key is pinned for the fields only when it was trusted for the same host and port: editing either used to keep the old server's key, so the
    /// connection failed on a key mismatch with no way to trust the new server short of recreating the source.
    static func keyStillPinned(hostKey: String, pinnedEndpoint: String, endpoint: String) -> Bool {
        !hostKey.isEmpty && pinnedEndpoint == endpoint
    }
}
