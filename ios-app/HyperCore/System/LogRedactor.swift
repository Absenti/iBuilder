import Foundation

/// What leaves the device in a shared diagnostic zip (`DiagnosticLogs`) is scrubbed first: the logs are written for the developer and keep
/// whatever a line needed when it was written. Removed: the user's name and the app's container ids in paths, key material written next to a
/// key's name (`prod.keys` and title keys), passwords and other secrets after their name, the user part of `user@host` and of URLs, e-mail
/// addresses, and public IPv4 addresses (the local network's stay: they are what a LAN problem is about). Kept: everything a diagnosis
/// reads (build ids, digests, sizes, the paths below the container). Pure: in the logic tests.
enum LogRedactor {
    private struct Rule {
        let re: NSRegularExpression
        let template: String
        init(_ pattern: String, _ template: String, _ options: NSRegularExpression.Options = []) {
            // the patterns are constants of this file: a bad one is a programming error the tests catch
            re = try! NSRegularExpression(pattern: pattern, options: options)
            self.template = template
        }
    }

    private static let uuid = "[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}"

    private static let rules: [Rule] = [
        // the app's containers on a device: /private/var/mobile/Containers/Data/Application/<UUID>, the bundle's, an app group's
        Rule("(?:/private)?/var/(?:mobile/Containers/(?:Data|Shared/AppGroup)|containers/Bundle)/(?:Application/|AppGroup/)?\(uuid)", "<container>"),
        // a simulator's: …/CoreSimulator/Devices/<UUID>/data/Containers/Data/Application/<UUID>
        Rule("/Containers/(?:Data|Bundle)/Application/\(uuid)", "/Containers/<container>"),
        Rule("/CoreSimulator/Devices/\(uuid)", "/CoreSimulator/Devices/<device>"),
        // a Mac's home folder (simulator runs, logs written by the Mac tools)
        Rule("/Users/(?!Shared/)[^/\\s\"']+", "/Users/<user>"),
        // key material after a key's name: master_key_00 = 0123…, titlekek_0a: …, header_key=…, a title key line
        Rule("\\b([A-Za-z0-9_]*(?:key|kek)[A-Za-z0-9_]*)(\\s*[=:]\\s*)[0-9A-Fa-f]{32,}", "$1$2<clé masquée>", [.caseInsensitive]),
        // a title key line: the key is the line's last 32-digit value (the rights id before it is not a secret)
        Rule("\\b(title ?key)([^\\n]*?)\\b[0-9A-Fa-f]{32}\\b(?![^\\n]*\\b[0-9A-Fa-f]{32}\\b)", "$1$2<clé masquée>", [.caseInsensitive]),
        // secrets after their name
        Rule("\\b(password|passwd|pwd|passphrase|pass|secret|token|api[_-]?key|authorization)(\\s*[=:]\\s*)(\"[^\"]*\"|'[^']*'|[^\\s,;&]+)", "$1$2<masqué>", [.caseInsensitive]),
        // the user part of a URL and of user@host
        Rule("([a-z][a-z0-9+.-]*://)[^/\\s:@]+(?::[^/\\s@]*)?@", "$1<user>@", [.caseInsensitive]),
        Rule("\\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\\.[A-Za-z]{2,}\\b", "<email>"),
        Rule("\\b[A-Za-z0-9._-]+@((?:\\d{1,3}\\.){3}\\d{1,3})\\b", "<user>@$1"),
    ]

    private static let ipv4 = try! NSRegularExpression(pattern: "\\b(\\d{1,3})\\.(\\d{1,3})\\.(\\d{1,3})\\.(\\d{1,3})\\b")

    static func redact(_ text: String) -> String {
        var s = text
        for r in rules {
            s = r.re.stringByReplacingMatches(in: s, range: NSRange(s.startIndex..., in: s), withTemplate: r.template)
        }
        return redactPublicIPv4(s)
    }

    /// A public IPv4 address becomes `<ip>`; private, loopback, link-local, CGNAT, multicast and broadcast ones stay, and so does a dotted
    /// number with an octet over 255.
    static func redactPublicIPv4(_ text: String) -> String {
        let ns = text as NSString
        var out = ""
        var last = 0
        for m in ipv4.matches(in: text, range: NSRange(location: 0, length: ns.length)) {
            let parts = (1...4).compactMap { Int(ns.substring(with: m.range(at: $0))) }
            out += ns.substring(with: NSRange(location: last, length: m.range.location - last))
            let whole = ns.substring(with: m.range)
            out += (parts.count == 4 && parts.allSatisfy { $0 <= 255 } && !isLocal(parts)) ? "<ip>" : whole
            last = m.range.location + m.range.length
        }
        out += ns.substring(from: last)
        return out
    }

    static func isLocal(_ p: [Int]) -> Bool {
        switch (p[0], p[1]) {
        case (10, _), (127, _), (0, _): return true
        case (172, 16...31), (192, 168), (169, 254), (100, 64...127): return true
        case (224...255, _): return true   // multicast and broadcast: not a host
        default: return false
        }
    }
}
