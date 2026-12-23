import Foundation

enum AmiiboScanOutcome: Equatable {
    case scanned(String)
    case invalidDump
    case readerBusy
    case hostUnavailable
    case ioFailed(String)
}

/// Bridges the iOS player overlay to the loaded host dylib's virtual NTAG215 Amiibo reader
/// (`dm_amiibo_scan`, `dm_amiibo_remove`, `dm_amiibo_name`) and manages `Documents/amiibo/`.
enum AmiiboBridge {
    private typealias ScanFn = @convention(c) (UnsafePointer<CChar>) -> Int32
    private typealias RemoveFn = @convention(c) () -> Void
    private typealias NameFn = @convention(c) (UnsafeMutablePointer<CChar>, Int) -> Int32

    private static var cachedScan: ScanFn?
    private static var cachedRemove: RemoveFn?
    private static var cachedName: NameFn?

    private static func resolve<T>(_ name: String, cache: inout T?, as type: T.Type) -> T? {
        // the host torn down by an in-process quit: its cached pointers are not called any more
        guard ibuilder_host_torn_down() == 0 else { return nil }
        if let hit = cache { return hit }
        guard let sym = name.withCString({ ibuilder_host_symbol($0) }) else { return nil }
        let fn = unsafeBitCast(sym, to: type)
        cache = fn
        return fn
    }

    static var directoryOverride: URL?

    static var directoryURL: URL {
        if let override = directoryOverride { return override }
        let docs = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask).first!
        return docs.appendingPathComponent("amiibo", isDirectory: true)
    }

    static func savedTags() -> [URL] {
        let fm = FileManager.default
        let dir = directoryURL
        guard let items = try? fm.contentsOfDirectory(
            at: dir,
            includingPropertiesForKeys: nil,
            options: [.skipsHiddenFiles]
        ) else {
            return []
        }
        return items
            .filter { $0.pathExtension.lowercased() == "bin" }
            .sorted { $0.lastPathComponent.localizedStandardCompare($1.lastPathComponent) == .orderedAscending }
    }

    static func activeName() -> String? {
        guard let fn = resolve("dm_amiibo_name", cache: &cachedName, as: NameFn.self) else { return nil }
        var buf = [CChar](repeating: 0, count: 128)
        let ok = buf.withUnsafeMutableBufferPointer { ptr -> Int32 in
            guard let base = ptr.baseAddress else { return 0 }
            return fn(base, ptr.count)
        }
        guard ok == 1 else { return nil }
        let name = String(cString: buf)
        return name.isEmpty ? nil : name
    }

    static func remove() {
        guard let fn = resolve("dm_amiibo_remove", cache: &cachedRemove, as: RemoveFn.self) else { return }
        fn()
    }

    static func scan(path: String) -> AmiiboScanOutcome {
        guard let fn = resolve("dm_amiibo_scan", cache: &cachedScan, as: ScanFn.self) else { return .hostUnavailable }
        let rc = path.withCString { fn($0) }
        switch rc {
        case 1:
            let fallback = URL(fileURLWithPath: path).deletingPathExtension().lastPathComponent
            return .scanned(activeName() ?? fallback)
        case 0:
            return .invalidDump
        case -1:
            return .readerBusy
        default:
            return .invalidDump
        }
    }

    private static func isValidNTAG215(_ data: Data) -> Bool {
        guard (520...4096).contains(data.count) else { return false }
        // Matches hle_sdk16.c raw NTAG215 dump check: lock/CC bytes 0x0C..0x0F (F1 10 FF EE) and 0x5B == 0x02
        return data[0x0C] == 0xF1 && data[0x0D] == 0x10 && data[0x0E] == 0xFF && data[0x0F] == 0xEE && data[0x5B] == 0x02
    }

    enum ReadError: LocalizedError {
        case invalidSize(Int)
        case unreadable

        var errorDescription: String? {
            switch self {
            case .invalidSize:
                return String(localized: "Ce fichier n'est pas une image Amiibo brute (.bin de 520 à 572 octets).")
            case .unreadable:
                return String(localized: "Le fichier choisi n'a pas pu être lu depuis Fichiers.")
            }
        }
    }

    /// Reads a picked Amiibo `.bin` file off the main thread through `NSFileCoordinator`,
    /// holding its security-scoped resource open for the full coordinated read (C2-G-5.5).
    static func readTagAsync(from url: URL) async -> Result<Data, Error> {
        await Task.detached(priority: .userInitiated) { () -> Result<Data, Error> in
            let accessed = url.startAccessingSecurityScopedResource()
            defer {
                if accessed { url.stopAccessingSecurityScopedResource() }
                if TempSweepLogic.isInTemp(url) { try? FileManager.default.removeItem(at: url) }
            }
            var coordError: NSError?
            var result: Result<Data, Error> = .failure(ReadError.unreadable)
            NSFileCoordinator().coordinate(readingItemAt: url, options: [], error: &coordError) { readURL in
                do {
                    if let size = try? readURL.resourceValues(forKeys: [.fileSizeKey]).fileSize, !(520...4096).contains(size) {
                        result = .failure(ReadError.invalidSize(size))
                        return
                    }
                    let fh = try FileHandle(forReadingFrom: readURL)
                    defer { try? fh.close() }
                    let data = try fh.read(upToCount: 4097) ?? Data()
                    result = .success(data)
                } catch {
                    result = .failure(error)
                }
            }
            if let coordError { return .failure(coordError) }
            return result
        }.value
    }

    static func importAndScan(data: Data, suggestedName: String, replaceActive: Bool = false) -> AmiiboScanOutcome {
        guard isValidNTAG215(data) else {
            return .invalidDump
        }
        let fm = FileManager.default
        do {
            try fm.createDirectory(at: directoryURL, withIntermediateDirectories: true)
            let clean = suggestedName
                .replacingOccurrences(of: "/", with: "_")
                .replacingOccurrences(of: ":", with: "_")
                .trimmingCharacters(in: CharacterSet(charactersIn: ". \t\r\n"))
            let stem = clean.isEmpty ? "amiibo" : clean
            let dest = directoryURL.appendingPathComponent("\(stem).bin")
            try data.write(to: dest, options: .atomic)
            if replaceActive && activeName() != nil {
                remove()
            }
            return scan(path: dest.path)
        } catch {
            return .ioFailed(error.localizedDescription)
        }
    }

    static func importAndScan(url: URL, replaceActive: Bool = false) -> AmiiboScanOutcome {
        let accessed = url.startAccessingSecurityScopedResource()
        defer {
            if accessed { url.stopAccessingSecurityScopedResource() }
            if TempSweepLogic.isInTemp(url) { try? FileManager.default.removeItem(at: url) }
        }
        do {
            if let size = try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize, !(520...4096).contains(size) {
                return .invalidDump
            }
            let fh = try FileHandle(forReadingFrom: url)
            defer { try? fh.close() }
            let data = try fh.read(upToCount: 4097) ?? Data()
            return importAndScan(data: data, suggestedName: url.deletingPathExtension().lastPathComponent, replaceActive: replaceActive)
        } catch {
            return .ioFailed(error.localizedDescription)
        }
    }

    static func deleteSaved(url: URL) {
        try? FileManager.default.removeItem(at: url)
    }

    @discardableResult
    static func scanLocalFolder() -> [URL] {
        try? FileManager.default.createDirectory(at: directoryURL, withIntermediateDirectories: true)
        return savedTags()
    }
}

/// The texts the host shows in the game, in the app's language.  The two JSON payloads are those of NX2Apple's own front end (its Amiibo picker and its cheats
/// submenu, patches 0075 & 0083): the host this app loads does not carry it, so they are not sent.
enum InGameMenuLocalization {
    static func amiiboMenuJSON() -> String? {
        let dict: [String: String] = [
            "menuTitle": String(localized: "Amiibo"),
            "scanAction": String(localized: "Scanner un Amiibo…"),
            "removeAction": String(localized: "Retirer %@"),
            "noneOnReader": String(localized: "Aucun Amiibo sur le lecteur"),
            "alreadyActiveTitle": String(localized: "Amiibo déjà sur le lecteur"),
            "alreadyActiveMessage": String(localized: "Retire l'Amiibo actuel ou attends la fin de la lecture avant d'en scanner un autre."),
            "invalidFileTitle": String(localized: "Fichier Amiibo invalide"),
            "invalidFileMessage": String(localized: "Ce fichier n'est pas une image Amiibo brute (.bin de 520 à 572 octets)."),
            "unreadableTitle": String(localized: "Impossible d'ouvrir le fichier"),
            "unreadableMessage": String(localized: "Le fichier choisi n'a pas pu être lu depuis Fichiers."),
            "ok": String(localized: "OK"),
        ]
        guard let data = try? JSONSerialization.data(withJSONObject: dict, options: [.sortedKeys]) else { return nil }
        return String(data: data, encoding: .utf8)
    }

    static func cheatsMenuJSON() -> String? {
        let dict: [String: String] = [
            "cheatsTitle": String(localized: "Codes de triche"),
            "memoryScannerMenu": String(localized: "Scanner mémoire…"),
            "masterSwitch": String(localized: "Activer tous les codes"),
            "masterSubtitle": String(localized: "Toujours actif"),
            "needsBuilderBake": String(localized: "Rebuild requis"),
            "unavailable": String(localized: "Indisponible"),
            "scannerTitle": String(localized: "Scanner mémoire"),
            "hideButton": String(localized: "Masquer"),
            "resetButton": String(localized: "Réinitialiser"),
            "valuePlaceholder": String(localized: "Entrer une valeur"),
            "firstScanButton": String(localized: "Premier scan"),
            "equalsButton": String(localized: "Égal"),
            "increasedButton": String(localized: "Augmenté"),
            "decreasedButton": String(localized: "Diminué"),
            "changedButton": String(localized: "Modifié"),
            "unchangedButton": String(localized: "Inchangé"),
            "modifyAction": String(localized: "Modifier"),
            "saveAction": String(localized: "Enregistrer"),
            "cancelAction": String(localized: "Annuler"),
            "confirmAction": String(localized: "Appliquer"),
            "saveConfirmAction": String(localized: "Enregistrer"),
            "modifyTitle": String(localized: "Modifier la valeur"),
            "modifyMessage": String(localized: "Adresse : %@"),
            "saveTitle": String(localized: "Enregistrer comme code"),
            "saveMessage": String(localized: "Ajoute cette adresse à %@.txt et recharge les codes."),
            "cheatNamePlaceholder": String(localized: "Nom du code"),
            "defaultCheatName": String(localized: "Scan %@"),
            "hitsSummary": String(localized: "%@ résultats"),
            "hitsCappedNotice": String(localized: "Affichage des %@ premiers résultats sur %@. Affine la recherche."),
            "emptyPrompt": String(localized: "Lance un premier scan pour chercher une valeur en mémoire."),
            "noMatches": String(localized: "Aucun résultat."),
            "scanningStatus": String(localized: "Recherche en cours…"),
            "invalidValueError": String(localized: "Valeur invalide."),
            "writeSuccess": String(localized: "%@ mis à %@."),
            "writeFailed": String(localized: "Impossible d'écrire à %@."),
            "saveSuccess": String(localized: "Code enregistré."),
            "saveFailed": String(localized: "Impossible d'enregistrer le code."),
            "saveUnavailable": String(localized: "Enregistrement indisponible."),
        ]
        guard let data = try? JSONSerialization.data(withJSONObject: dict, options: [.sortedKeys]) else { return nil }
        return String(data: data, encoding: .utf8)
    }

    static func environmentPairs() -> [(String, String)] {
        // DmGamepad.m: shown over the right stick's area when a game starts, in English without this
        [("DM_TOUCH_HINT", String(localized: "Stick droit : glisse ici"))]
    }
}

#if canImport(UIKit)
import UIKit

extension AmiiboBridge {
    @MainActor
    static func openInFiles() {
        try? FileManager.default.createDirectory(at: directoryURL, withIntermediateDirectories: true)
        var components = URLComponents(url: directoryURL, resolvingAgainstBaseURL: false)
        components?.scheme = "shareddocuments"
        guard let url = components?.url else { return }
        UIApplication.shared.open(url)
    }
}
#endif
