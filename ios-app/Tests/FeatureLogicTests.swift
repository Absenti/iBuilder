import Foundation

private var featureCheckHook: ((Bool, String) -> Void)?

private func fcheck(_ cond: @autoclosure () -> Bool, _ msg: String) {
    featureCheckHook?(cond(), msg)
}

private func fcheckEqual<T: Equatable>(_ a: T, _ b: T, _ msg: String) {
    featureCheckHook?(a == b, "\(msg) (got \(a), expected \(b))")
}

/// Unit tests for 3a (gamepad Overlay C + relaunch anti-loop guard),
/// 6a (CAS delta sync + pso_user.tsv multi-device merge + device-local AIR stats),
/// and 9 (VoiceOver helpers + physical controller one-handed & hold-to-toggle accessibility).
func runFeatureLogicTests(assertFn: @escaping (Bool, String) -> Void) {
    featureCheckHook = assertFn
    defer { featureCheckHook = nil }
    testHeatGearNotices()
    testOverlayGamepadNavigation()
    testRelaunchGuardAntiLoop()
    testShaderDeltaAndPsoMergeAndAirStats()
    testCasAccessSerializes()
    testAccessibilityLogicAndVoiceOver()
    testAirReportLogic()
    testLogExcerptKeepsTheBoot()
    testGLCaptureNotice()
    testAutoTuneLogic()
    testProfileFixRules()
    testCompatRecord()
    testGraphicsModsCatalogue()
    testRenderScaleAndDisplayRateDetection()
    testCustomProfilesDropSupersampleElsewhere()
    testPreLaunchMemoryPurgeAndInGameMenuL10n()
    testCompanionsSkipWholeGames()
    testSavedTransfersAtLaunch()
    testResumedUploadSpeed()
    testCasDeltaInParts()
    testPackMadeOtherwiseIsNotPulled()
    testGeminiNightBatchFixes()
    testSavesReviewFixes()
    testSavesReviewLeftovers()
    testCampagne2GeminiFixes()
}

/// A paused game's updates / DLCs outlive the app, and nothing of them starts at launch.
private func testSavedTransfersAtLaunch() {
    typealias S = CompanionDownloadScheduler
    let base = S.SavedEntry(id: "game", baseId: "game", done: 500, hasPart: true)
    let r = S.atLaunch(paused: [base, .init(id: "dlc9", baseId: "old")], queued: [.init(id: "upd", baseId: "game"), .init(id: "dlc1", baseId: "game")])
    fcheckEqual(r.paused, ["game", "dlc9"], "launch: a pause that had received nothing has no part, and is kept")
    fcheckEqual(r.waiting, ["upd", "dlc1"], "launch: the companions of a paused game go on waiting behind it, in order")
    fcheckEqual(r.parked, [], "launch: nothing else is paused")
    // the queue as `drainNextCompanion` sees it: nothing may start
    let queue = r.waiting.map { S.QueueEntry(id: $0, baseId: "game") }
    fcheckEqual(S.nextIndicesToStart(queue: queue, activeCount: 0, pausedBaseIds: Set(r.paused)), [], "launch: nothing starts by itself")
    fcheckEqual(S.nextIndicesToStart(queue: queue, activeCount: 1, pausedBaseIds: ["dlc9"]), [0, 1], "launch: resuming the game starts them")
    // the game was running (or had ended) when the app was killed
    let running = S.atLaunch(paused: [], queued: [.init(id: "upd", baseId: "game"), .init(id: "dlc1", baseId: "game", onDevice: true), .init(id: "x", baseId: "g2", hasSource: false)])
    fcheckEqual(running.parked, ["upd"], "launch: companions with no paused game are paused, but the ones here or whose source is gone")
    fcheck(running.waiting.isEmpty && running.paused.isEmpty, "launch: none is left in the queue, where the next download would start it")
    // the sweep removed the game's part
    let swept = S.atLaunch(paused: [.init(id: "game", baseId: "game", done: 500)], queued: [.init(id: "upd", baseId: "game")])
    fcheck(swept.paused.isEmpty && swept.parked == ["upd"], "launch: a pause whose part is gone is dropped, not its companions")
}

/// A resumed upload reports 0 while it connects, then all an earlier attempt had sent: that is not the line's speed.
private func testResumedUploadSpeed() {
    var t = DownloadSpeedTracker()
    let gib: Int64 = 1 << 30
    fcheckEqual(t.record(bytes: 0, total: 0, at: 100).speedBytesPerSec, 0, "resumed upload: connecting")
    fcheckEqual(t.record(bytes: 3 * gib, total: 4 * gib, at: 102).speedBytesPerSec, 0, "resumed upload: the bytes already there are not speed")
    let s = t.record(bytes: 3 * gib + 10_000_000, total: 4 * gib, at: 103).speedBytesPerSec
    fcheck(abs(s - 10_000_000) < 1, "resumed upload: 10 MB in a second (got \(s))")
}

/// Translations too big for one delta file go in several, each one a device fetches.
private func testCasDeltaInParts() {
    typealias D = ShaderDeltaSyncLogic
    let dir = FileManager.default.temporaryDirectory.appendingPathComponent("cas-parts-\(UUID().uuidString)", isDirectory: true)
    try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: dir) }
    func le<T: FixedWidthInteger>(_ v: T) -> Data { withUnsafeBytes(of: v.littleEndian) { Data($0) } }
    let digests = ["aa01", "aa02", "aa03", "aa04", "aa05"]
    var pack = Data(), idx = D.idxMagic
    for (i, d) in digests.enumerated() {
        // the last one alone is larger than a part may be
        let payload = Data(repeating: UInt8(i), count: i == 4 ? 900 : 100)
        let rec = D.packMagic + le(D.packVersion) + le(UInt16(d.utf8.count)) + Data(d.utf8) + le(UInt64(payload.count)) + payload
        idx.append(D.encodeIndexRecord(.init(digest: d, offset: UInt64(pack.count), totalLen: UInt64(rec.count), lastTouch: 1)))
        pack.append(rec)
    }
    let (packURL, idxURL) = (dir.appendingPathComponent("a.pack"), dir.appendingPathComponent("a.idx"))
    try? pack.write(to: packURL)
    try? idx.write(to: idxURL)
    let (outPack, outIdx) = (dir.appendingPathComponent("b.pack"), dir.appendingPathComponent("b.idx"))
    var sent = Set<String>()
    var parts = 0, more = true
    while more, parts < 10 {
        let part = dir.appendingPathComponent("p\(parts).pack")
        guard let e = try? D.exportCasDelta(packURL: packURL, idxURL: idxURL, excludeDigests: sent, deltaOutURL: part, maxBytes: 300), e.exported > 0 else {
            fcheck(false, "part \(parts) is written"); return
        }
        fcheck(e.bytes <= 300 && sent.isDisjoint(with: e.digests), "part \(parts): under the limit, nothing sent twice")
        fcheckEqual((try? D.importCasDelta(deltaURL: part, packURL: outPack, idxURL: outIdx))?.imported, e.exported, "part \(parts) is a delta of its own")
        sent.formUnion(e.digests)
        more = e.more
        parts += 1
    }
    fcheckEqual(parts, 2, "four records of 128 bytes under 300: two parts")
    fcheckEqual(sent, Set(digests.dropLast()), "a record no part can hold is not announced")
    fcheckEqual((try? D.exportCasDelta(packURL: packURL, idxURL: idxURL, excludeDigests: [], deltaOutURL: dir.appendingPathComponent("all.pack")))?.more, false, "under the limit: one file")
}

/// The NAS's pack is newer but stage 3 may refuse it here: the pack of this device stays.
private func testPackMadeOtherwiseIsNotPulled() {
    typealias L = ShaderPackSyncLogic
    let fp = "0123456789abcdef"
    let k = L.key(titleID: "0100ABCDEF012000", chain: "da51882ee408", profile: "classic_v1", compilerFP: fp, airEmit: true)!
    func pack(_ day: String, _ more: String = "", made: String = "on this device, ", inputs: String = "split\t7\ndlc\t1:42\nromfs_fp\t9:aa\nmain_fp\t3:bb\n") -> L.PackSummary {
        L.summary(packTxt: "chain\tda51882ee408\nmade\t\(made)2026-12-\(day)T10:00:00Z\nshaders\t10\nair_emit\t1\nair_emit_fp\t\(fp)\n\(inputs)\(more)",
                  entries: [("pack.txt", 1)])!
    }
    func decision(_ local: L.PackSummary, _ remote: L.PackSummary, old: Bool = false, gameChanged: Bool = false) -> L.PullDecision {
        var m = L.meta(for: k, summary: remote, tarSize: 10, sha256: String(repeating: "a", count: 64))
        if old { m.rows = nil }
        return L.pullDecision(key: k, local: local, remote: L.decode(L.encode(m)), remoteTarSize: 10, gameChanged: gameChanged)
    }
    let here = pack("01")
    fcheckEqual(decision(here, pack("02")), .pull, "a newer pack of the same inputs is fetched")
    fcheckEqual(decision(here, pack("02", "lib_dedup\t1\n")), .pull, "how the library is stored makes no pack unusable")
    for (row, other) in [
        ("msl_minify", pack("02", "msl_minify\t1\n")), ("fp16_relax", pack("02", "fp16_relax\t1\n")), ("struct_dedup", pack("02", "struct_dedup\t1\n")),
        ("captures_fp", pack("02", "captures_fp\tvk:1\n")), ("siblings_fp", pack("02", "siblings_fp\t1:cc\n")),
        ("dlc", pack("02", inputs: "split\t7\nromfs_fp\t9:aa\nmain_fp\t3:bb\n")), ("split", pack("02", inputs: "split\t8\ndlc\t1:42\nromfs_fp\t9:aa\nmain_fp\t3:bb\n")),
        ("romfs_fp", pack("02", inputs: "split\t7\ndlc\t1:42\nromfs_fp\t9:ff\nmain_fp\t3:bb\n")), ("main_fp", pack("02", inputs: "split\t7\ndlc\t1:42\nromfs_fp\t9:aa\nmain_fp\t3:ff\n")),
    ] {
        fcheckEqual(decision(here, other), .madeOtherwise(row), "another \(row): the local pack stays")
        fcheckEqual(decision(here, other, gameChanged: true), L.gameRows.contains(row) ? .pull : .madeOtherwise(row), "after a game update only the game's files may differ (\(row))")
        fcheckEqual(decision(here, other, old: true), .pull, "a sidecar without the rows is judged as before (\(row))")
    }
    fcheckEqual(decision(pack("03"), pack("02", "msl_minify\t1\n")), .keepLocal, "an older pack is not fetched, whatever it is")
    fcheckEqual(decision(here, pack("02", inputs: "split\t7\ndlc\t1:42\n")), .pull, "a pack from before the file fingerprints is not compared on them")
    fcheckEqual(decision(here, pack("02", made: "Mac, ", inputs: "romfs_fp\t9:aa\n")), .pull, "stage 3 never second-guesses a pack from a Mac on its split, DLC or options")
    let many = "dlc\t" + (1...2000).map { "\($0):1048576" }.joined(separator: ",") + "\n"
    fcheckEqual(decision(pack("01", inputs: many), pack("02", inputs: many)), .pull, "a game with 2000 DLC: the sidecar stays readable")
    fcheckEqual(decision(pack("01", inputs: many), pack("02")), .madeOtherwise("dlc"), "... and its DLC are still compared")
    fcheck(L.hasWantedOptions(here, wanted: ["msl_minify": false]) && !L.hasWantedOptions(here, wanted: ["msl_minify": true]),
           "a pack the settings make stage 3 build again does not hold a fetch back")
}

private func testAutoTuneLogic() {
    let A = AutoTuneLogic.self
    let few = Array(repeating: 10.0, count: A.windowSeconds - 1)
    fcheck(A.capDecision(p95Samples: few, screenMaxHz: 120, allows40: true) == nil, "auto: no cap before 60 s of samples")
    let fast = Array(repeating: 12.0, count: A.windowSeconds)
    fcheckEqual(A.capDecision(p95Samples: fast, screenMaxHz: 60, allows40: false), 60, "auto: p95 < 15 ms -> 60")
    let mid = Array(repeating: 18.0, count: A.windowSeconds)
    fcheckEqual(A.capDecision(p95Samples: mid, screenMaxHz: 120, allows40: true), 40, "auto: 120 Hz, p95 < 22 ms, 40 allowed -> 40")
    fcheckEqual(A.capDecision(p95Samples: mid, screenMaxHz: 120, allows40: false), 30, "auto: 40 not allowed -> 30")
    fcheckEqual(A.capDecision(p95Samples: mid, screenMaxHz: 60, allows40: true), 30, "auto: 60 Hz screen -> 30")
    let slow = Array(repeating: 25.0, count: A.windowSeconds)
    fcheckEqual(A.capDecision(p95Samples: slow, screenMaxHz: 120, allows40: true), 30, "auto: p95 >= 22 ms -> 30")
    // the 95th percentile, not the mean: a few slow seconds decide
    let spiky = Array(repeating: 10.0, count: 54) + Array(repeating: 30.0, count: 6)
    fcheckEqual(A.capDecision(p95Samples: spiky, screenMaxHz: 120, allows40: true), 30, "auto: 10 % of slow seconds weigh in the p95")
    fcheckEqual(A.p95([]), nil, "auto: empty p95")

    fcheckEqual(A.scaleDecision(current: nil, thermalPeak: 1, nominalSeconds: 0, honoured: true), 0.75, "auto: fair steps 100 % -> 75 %")
    fcheckEqual(A.scaleDecision(current: 0.75, thermalPeak: 2, nominalSeconds: 0, honoured: true), 0.67, "auto: serious steps 75 % -> 67 %")
    fcheckEqual(A.scaleDecision(current: 0.5, thermalPeak: 2, nominalSeconds: 0, honoured: true), nil, "auto: 50 % is the floor")
    fcheckEqual(A.scaleDecision(current: 0.67, thermalPeak: 0, nominalSeconds: 400, honoured: true), 0.75, "auto: a cool session steps back up")
    fcheckEqual(A.scaleDecision(current: 0.67, thermalPeak: 0, nominalSeconds: 100, honoured: true), nil, "auto: a short cool session changes nothing")
    fcheckEqual(A.scaleDecision(current: nil, thermalPeak: 0, nominalSeconds: 999, honoured: true), nil, "auto: the game's size is the ceiling")
    for own in [0.4, 0.33] {
        fcheckEqual(A.scaleDecision(current: own, thermalPeak: 0, nominalSeconds: 999, honoured: true), nil, "auto: \(own), chosen by the player under the ladder, is never raised")
        fcheckEqual(A.scaleDecision(current: own, thermalPeak: 2, nominalSeconds: 0, honoured: true), nil, "auto: \(own) has no notch below it")
    }
    fcheckEqual(A.scaleDecision(current: nil, thermalPeak: 3, nominalSeconds: 0, honoured: false), nil, "auto: no render-scale stub, no size change")
    fcheckEqual(A.scaleRowValue(1.0), "auto", "auto: 100 % is the auto row")
    fcheckEqual(A.scaleRowValue(0.67), "0.67", "auto: 67 % row")

    var session = AutoTuneLogic.Session()
    for _ in 0..<A.windowSeconds { session.tick(p95Ms: 12, thermal: 0) }
    fcheckEqual(session.takeCap(screenMaxHz: 120, allows40: true), 60, "auto: the session hands the cap once")
    fcheckEqual(session.takeCap(screenMaxHz: 120, allows40: true), nil, "auto: and only once")
    session.tick(p95Ms: nil, thermal: 1)
    fcheckEqual(session.thermalPeak, 1, "auto: the session keeps the thermal peak")
    fcheckEqual(session.nominalSeconds, A.windowSeconds, "auto: nominal seconds counted")
}

private func testProfileFixRules() {
    let R = ProfileFixRules.self
    fcheckEqual(R.match(logText: "boot ok\n[gl] draw with no usable program (vs 3 fs 9)\n"), .glCapture, "fix rule: no usable program -> OpenGL capture")
    fcheckEqual(R.match(logText: "exit: killed by jetsam (per-process-limit)\n"), .memoryPreset, "fix rule: jetsam -> Memory profile")
    fcheckEqual(R.match(logText: "guest: OOM while mapping heap\n"), .memoryPreset, "fix rule: OOM word -> Memory profile")
    fcheckEqual(R.match(logText: "zoom level 2\nroom 4 loaded\n"), nil, "fix rule: « oom » inside a word is not a match")
    fcheckEqual(R.match(logText: "loader: subsdk1 not found in exefs\n"), .rebuild, "fix rule: missing subsdk -> rebuild")
    fcheckEqual(R.match(logText: "loader: subsdk1 loaded\n"), nil, "fix rule: a subsdk that loaded is fine")
    fcheckEqual(R.match(logText: "draw with no usable program\nlater: out of memory\n"), .memoryPreset, "fix rule: the newest line decides")
    fcheckEqual(R.match(logText: ""), nil, "fix rule: empty log")

    let u = ProfileFixRules.Undo(action: .glCapture, glCaptureCreated: true, settingsText: "fps\t30\nDM_PRESET\tstandard\n")
    fcheckEqual(ProfileFixRules.Undo.decode(u.encode()), u, "fix undo: round trip with settings")
    let none = ProfileFixRules.Undo(action: .memoryPreset, glCaptureCreated: false, settingsText: nil)
    fcheckEqual(ProfileFixRules.Undo.decode(none.encode()), none, "fix undo: round trip without settings.tsv")
    fcheck(ProfileFixRules.Undo.decode("fps\t30\n") == nil, "fix undo: a settings file is not an undo record")
    // « Mémoire » first, then the OpenGL capture: the first original stays and the new marker is noted
    let first = ProfileFixRules.Undo.record(existing: nil, action: .memoryPreset, settingsText: "fps\t30\n", markerExisted: false)
    fcheckEqual(first, ProfileFixRules.Undo(action: .memoryPreset, glCaptureCreated: false, settingsText: "fps\t30\n"), "fix undo: first fix keeps the original")
    let second = ProfileFixRules.Undo.record(existing: first, action: .glCapture, settingsText: "DM_PRESET\tmemory\n", markerExisted: false)
    fcheckEqual(second, ProfileFixRules.Undo(action: .memoryPreset, glCaptureCreated: true, settingsText: "fps\t30\n"), "fix undo: a later capture fix notes its marker")
    let kept = ProfileFixRules.Undo.record(existing: first, action: .glCapture, settingsText: nil, markerExisted: true)
    fcheckEqual(kept, first, "fix undo: a marker that was already there is not removed by undo")
    // only the fix's rows come back, and only while they hold the fix's value (review C-4: the whole file came back, undoing later changes)
    let withRows = ProfileFixRules.Undo.record(existing: nil, action: .memoryPreset, settingsText: "fps\t30\n", markerExisted: false, rows: ["DM_PRESET": "memory"])
    fcheckEqual(ProfileFixRules.Undo.decode(withRows.encode()), withRows, "fix undo: round trip with the fix's rows")
    let now = ["DM_PRESET": "memory", "fps": "60"]
    let plan = withRows.restoreRows(current: { now[$0] })
    fcheck(plan.count == 1 && plan[0].key == "DM_PRESET" && plan[0].value == nil, "fix undo: the fix's row is removed, the later fps change stays")
    let changed = withRows.restoreRows(current: { ["DM_PRESET": "standard"][$0] })
    fcheck(changed.isEmpty, "fix undo: a row the player changed after the fix is left")
    let merged = ProfileFixRules.Undo.record(existing: withRows, action: .glCapture, settingsText: nil, markerExisted: false, rows: ["x": "1"])
    fcheckEqual(merged.fixRows, ["DM_PRESET": "memory", "x": "1"], "fix undo: a later fix adds its rows")
}

private func testCompatRecord() {
    func played(_ drawn: Int, frozen: Int = 0) -> [SessionPoint] {
        (0..<(drawn + frozen)).map { SessionPoint(tSec: $0, fps: $0 < drawn ? 30 : 0, gpuMs: 10, thermalRaw: 0, memMB: 1) }
    }
    fcheckEqual(CompatRecord.state(points: played(30)), .menus, "compat: a short session is menus")
    fcheckEqual(CompatRecord.state(points: played(90)), .plays, "compat: 90 s plays")
    fcheckEqual(CompatRecord.state(points: played(0, frozen: 105)), .menus, "compat: a game frozen from the start does not play")
    fcheckEqual(CompatRecord.state(points: played(20, frozen: 600)), .menus, "compat: 20 s then a long freeze does not play")
    fcheckEqual(CompatRecord.state(points: played(90, frozen: 10)), .plays, "compat: loadings do not cancel 90 s of images")
    let at = Date(timeIntervalSince1970: 1_800_000_000)
    let r = CompatRecord(titleID: "0100F2C0115B6000", state: .plays, appVersion: "2.1 (40)", gameVersion: 327_680, recordedAt: at,
                         settings: ["fps": "30", "upscaler": "metalfx_quality", "odd": "a\tb"])
    let back = CompatRecord.decode(r.encode())
    fcheckEqual(back?.state, .plays, "compat: state round-trips")
    fcheckEqual(back?.gameVersion, 327_680, "compat: game version round-trips")
    fcheckEqual(back?.settings["fps"], "30", "compat: settings round-trip")
    fcheckEqual(back?.settings["odd"], "a b", "compat: a tab in a value is flattened")
    fcheckEqual(back?.recordedAt, at, "compat: date round-trips")
    fcheck(CompatRecord.decode("state\tplays\n") == nil, "compat: a record without a title id is rejected")
    let crash = CompatRecord(titleID: "X", state: .crashes, appVersion: "1", gameVersion: 0, recordedAt: at, settings: [:])
    let menus = CompatRecord(titleID: "X", state: .menus, appVersion: "1", gameVersion: 0, recordedAt: at, settings: [:])
    let plays = CompatRecord(titleID: "X", state: .plays, appVersion: "1", gameVersion: 0, recordedAt: at, settings: [:])
    fcheckEqual(CompatRecord.merged(previous: crash, next: menus).state, .crashes, "compat: a short session does not hide a crash")
    fcheckEqual(CompatRecord.merged(previous: crash, next: plays).state, .plays, "compat: a session that plays replaces a crash")
    let newer = CompatRecord(titleID: "X", state: .menus, appVersion: "2", gameVersion: 0, recordedAt: at, settings: [:])
    fcheckEqual(CompatRecord.merged(previous: crash, next: newer).state, .menus, "compat: a new app version starts over")
}

private func testGraphicsModsCatalogue() {
    fcheckEqual(GraphicsModsCatalogue.parse(Data("[]".utf8)), [], "mods catalogue: shipped empty")
    fcheckEqual(GraphicsModsCatalogue.parse(Data("not json".utf8)), [], "mods catalogue: bad JSON is empty")
    let json = """
    [{"name":"Sharper shadows","title_id":"0100F2C0115B6000","game_version":"*","source_url":"https://example.org/a","licence":"MIT"},
     {"name":"60 fps","title_id":"0100f2c0115b6000","game_version":"327680","source_url":"https://example.org/b","licence":"CC-BY-4.0"},
     {"name":"No licence","title_id":"0100F2C0115B6000","game_version":"*","source_url":"https://example.org/c","licence":""},
     {"name":"Bad url","title_id":"0100F2C0115B6000","game_version":"*","source_url":"file:///x","licence":"MIT"},
     {"name":"Other game","title_id":"01007EF00011E000","game_version":"*","source_url":"https://example.org/d","licence":"MIT"}]
    """
    let all = GraphicsModsCatalogue.parse(Data(json.utf8))
    fcheckEqual(all.count, 3, "mods catalogue: entries without licence or http(s) source dropped")
    fcheckEqual(GraphicsModsCatalogue.matches(all, titleID: "0100F2C0115B6000", gameVersion: "327680").map(\.name), ["Sharper shadows", "60 fps"],
                "mods catalogue: any-version and same-version entries match")
    fcheckEqual(GraphicsModsCatalogue.matches(all, titleID: "0100F2C0115B6000", gameVersion: "0").map(\.name), ["Sharper shadows"],
                "mods catalogue: another version keeps only « * »")
    fcheckEqual(GraphicsModsCatalogue.matches(all, titleID: "0100F2C0115B6000", gameVersion: nil).map(\.name), ["Sharper shadows"],
                "mods catalogue: unknown version keeps only « * »")
    fcheckEqual(GraphicsModsCatalogue.matches(all, titleID: "0100000000000000", gameVersion: "0"), [], "mods catalogue: another game, nothing")
}

private func testRenderScaleAndDisplayRateDetection() {
    fcheckEqual(UnrealGameDetector.fixupsRenderScaleMax("# DYNAMIC_RESOLUTION\t1\n# RENDER_SCALE\t1\n"), 1, "fixups: RENDER_SCALE 1")
    fcheckEqual(UnrealGameDetector.fixupsRenderScaleMax("# RENDER_SCALE\t0x2\n"), 2, "fixups: RENDER_SCALE hex")
    fcheckEqual(UnrealGameDetector.fixupsRenderScaleMax("# module\tmain\n"), nil, "fixups: no render-scale stub")
    fcheck(UnrealGameDetector.gameTsvPresentsAtDisplayRate("title\tX\npresent_interval\tdisplay\n"), "game.tsv: present_interval display")
    fcheck(!UnrealGameDetector.gameTsvPresentsAtDisplayRate("# present_interval\tdisplay\nfps_target\t60\n"), "game.tsv: a comment is not the row")
}

private func testCustomProfilesDropSupersampleElsewhere() {
    let p = CustomProfile(name: "Fine", basePreset: "standard", rows: ["render_scale": "1.5", "present_aa": "1"])
    let accepted: [String: [String]] = ["render_scale": ["auto", "1.0", "1.5"], "present_aa": ["0", "1"]]
    let elsewhere = CustomProfilesStore.applicableRows(for: p, supports40: false, supportsSwitch2: false, supportsUnreal: false, supportsDynRes: false, accepted: accepted)
    fcheckEqual(elsewhere, ["present_aa": "1"], "custom profile: 150 % dropped on a game without the supersampling stub")
    let there = CustomProfilesStore.applicableRows(for: p, supports40: false, supportsSwitch2: false, supportsUnreal: false, supportsDynRes: false,
                                                   supportsSupersample: true, accepted: accepted)
    fcheckEqual(there["render_scale"], "1.5", "custom profile: 150 % kept on a supersampling game")
}

private func testPreLaunchMemoryPurgeAndInGameMenuL10n() {
    let mb: UInt64 = 1024 * 1024
    fcheckEqual(PreLaunchMemoryPurge.plannedChunks(capMB: 0, availableBytes: 6000 * mb), 0, "purge: disabled when cap is 0")
    fcheckEqual(PreLaunchMemoryPurge.plannedChunks(capMB: 2048, availableBytes: 1200 * mb), 0, "purge: stops at 1200 MiB headroom")
    fcheckEqual(PreLaunchMemoryPurge.plannedChunks(capMB: 2048, availableBytes: 2000 * mb), 50, "purge: 800 MiB above floor -> 50 x 16 MiB chunks")
    fcheckEqual(PreLaunchMemoryPurge.plannedChunks(capMB: 2048, availableBytes: 6000 * mb), 128, "purge: capped at 2048 MiB (128 chunks)")
    fcheckEqual(PreLaunchMemoryPurge.plannedChunks(capMB: 9999, availableBytes: 8000 * mb), 256, "purge: hard-capped at 4096 MiB (256 chunks)")

    let envPairs = InGameMenuLocalization.environmentPairs()
    fcheck(envPairs.contains { $0.0 == "DM_TOUCH_HINT" && !$0.1.isEmpty }, "l10n: DM_TOUCH_HINT present")
}

private func testGLCaptureNotice() {
    fcheck(GLCaptureNoticeLogic.notice(usesGLCapture: false, hasGLLibrary: false, captured: 0) == nil, "no note for a game without gl_capture.tsv")
    fcheckEqual(GLCaptureNoticeLogic.notice(usesGLCapture: true, hasGLLibrary: false, captured: 0)?.stage, .firstLaunch, "nothing captured: two launches")
    fcheckEqual(GLCaptureNoticeLogic.notice(usesGLCapture: true, hasGLLibrary: false, captured: 12)?.stage, .relaunch, "captured, not translated: one relaunch")
    fcheck(GLCaptureNoticeLogic.notice(usesGLCapture: true, hasGLLibrary: true, captured: 12) == nil, "the GL library is there: no note")

    let fm = FileManager.default
    let docs = fm.temporaryDirectory.appendingPathComponent("glcap-\(UUID().uuidString)")
    defer { try? fm.removeItem(at: docs) }
    let tid = "01006CF00CF60000"
    func touch(_ rel: String) {
        let u = docs.appendingPathComponent(rel)
        try? fm.createDirectory(at: u.deletingLastPathComponent(), withIntermediateDirectories: true)
        fm.createFile(atPath: u.path, contents: Data("x".utf8))
    }
    touch("profile-derived/\(tid)/game.tsv")
    var p = GLCaptureNoticeLogic.probe(titleID: tid, documentsDir: docs, bundleDir: nil)
    fcheck(!p.usesGLCapture, "a profile without gl_capture.tsv is not a GL-capture game")
    touch("profile-derived/\(tid)/gl_capture.tsv")
    touch("glcapture/\(tid)/0123abcd.vert")
    touch("glcapture/\(tid)/0123abcd.frag")
    touch("glcapture/\(tid)/notes.txt")
    touch("glcapture/\(tid)/zz.frag")
    p = GLCaptureNoticeLogic.probe(titleID: tid.lowercased(), documentsDir: docs, bundleDir: nil)
    fcheck(p.usesGLCapture && !p.hasGLLibrary, "gl_capture.tsv in profile-derived is found")
    fcheckEqual(p.captured, 2, "only hex-named .vert/.frag count as captures")
    touch("shaders/cache-main/\(tid)/gl/gl_shaders.tsv")
    p = GLCaptureNoticeLogic.probe(titleID: tid, documentsDir: docs, bundleDir: nil)
    fcheck(p.hasGLLibrary, "the GL library under a cache profile is found")
}

private func testLogExcerptKeepsTheBoot() {
    fcheck(LogExcerptLogic.plan(size: 100, budget: 100).whole, "a log within the budget is shared whole")
    let p = LogExcerptLogic.plan(size: 1000, budget: 400)
    fcheckEqual(p, LogExcerptLogic.Plan(head: 100, tailFrom: 700), "a quarter of the budget from the head, the rest from the tail")
    let boot = "profile source: registered\nboot line 2\npart"
    let end = "ial\n[slowframe]\t9\nlast line\n"
    let out = String(decoding: LogExcerptLogic.join(head: Data(boot.utf8), tail: Data(end.utf8), size: 1000), as: UTF8.self)
    fcheck(out.hasPrefix("profile source: registered\nboot line 2\n"), "the boot is kept, cut after its last full line")
    fcheck(!out.contains("part") && !out.contains("ial\n["), "neither partial line is shared")
    fcheck(out.hasSuffix("[slowframe]\t9\nlast line\n"), "the tail is kept from its first full line")
    fcheck(out.contains("KB of the log skipped here"), "a marker says where bytes were skipped")

    // Concurrent log growth between seekToEnd() and read() can produce head+tail > size: must not underflow UInt64.
    let grown = String(decoding: LogExcerptLogic.join(head: Data(boot.utf8), tail: Data(end.utf8), size: 10), as: UTF8.self)
    fcheck(grown.contains("… 0 KB of the log skipped here"), "growing log saturates skipped bytes to 0 instead of trapping")
    fcheck(grown.hasPrefix("profile source: registered\nboot line 2\n"), "growing log still keeps the boot")
    fcheck(grown.hasSuffix("[slowframe]\t9\nlast line\n"), "growing log still keeps the tail")

    // Logs email subject/body when attaching the full logs zip vs standalone AIR report.
    let env = AirReportLogic.EnvironmentInfo(appVersion: "1.0", deviceModel: "iPhone16,1", osVersion: "iOS 18.0")
    fcheck(AirReportLogic.mailSubject(env: env, packCount: 2, includesLogs: true).contains("iBuilderNX Logs"), "logs email subject names Logs")
    fcheck(AirReportLogic.mailBody(env: env, games: [], attachmentName: "iBuilderNX logs.zip", includesLogs: true).contains("iBuilderNX logs.zip"), "logs email body names the zip attachment")
}

private func testHeatGearNotices() {
    typealias L = HeatGearLogic
    fcheck(L.notice(from: nil, to: 0) == nil, "heat: a game that starts cool is told nothing")
    fcheckEqual(L.notice(from: nil, to: 1), .lighterPicture, "heat: first reading already in handheld picture")
    fcheckEqual(L.notice(from: 0, to: 1), .lighterPicture, "heat: 0 to 1, the lighter picture")
    fcheckEqual(L.notice(from: 1, to: 2), .rateHeld, "heat: 1 to 2, the frame rate")
    fcheckEqual(L.notice(from: 0, to: 2), .rateHeld, "heat: straight to the frame rate (a game that cannot change)")
    fcheckEqual(L.notice(from: 2, to: 1), .rateBack, "heat: 2 to 1, the frame rate is back")
    fcheckEqual(L.notice(from: 1, to: 0), .normal, "heat: 1 to 0, normal")
    fcheckEqual(L.notice(from: 2, to: 0), .normal, "heat: 2 to 0, normal")
    fcheck(L.notice(from: 1, to: 0, hot: true) == nil && L.notice(from: 2, to: 0, hot: true) == nil, "heat: turned off while hot, nothing has cooled")
    fcheckEqual(L.notice(from: 0, to: 1, hot: true), .lighterPicture, "heat: the other notices come while hot")
    for g in 0...2 { fcheck(L.notice(from: g, to: g) == nil, "heat: no change, no notice") }
    fcheck(L.notice(from: 0, to: 7) == nil && L.notice(from: 1, to: -1) == nil, "heat: an unknown gear says nothing")

    // the in-game menu: the switch is between the console mode and the framing, and only with an engine that has it
    var st = OverlayGamepadState(); _ = st.updateChord(leftDown: true, rightDown: true)
    let with = OverlayGamepadCapabilities(hasHeatGears: true), without = OverlayGamepadCapabilities()
    fcheckEqual(Array(st.items(caps: with).prefix(4)), [.counterMode, .consoleMode, .heatGears, .pictureFill], "heat: the switch in the in-game menu")
    fcheck(!st.items(caps: without).contains(.heatGears), "heat: no switch without the engine's")
    fcheck(without.hasLiveShaders && st.items(caps: without).contains(.liveShaders), "in-game menu: the missing shaders' choice in the app")
    fcheck(!st.items(caps: OverlayGamepadCapabilities(hasLiveShaders: false)).contains(.liveShaders), "in-game menu: not in an exported app, which translates none")
    _ = st.handle(.down, caps: with); _ = st.handle(.down, caps: with)
    fcheckEqual(st.handle(.right, caps: with), .toggleHeatGears, "heat: right toggles it")
    fcheckEqual(st.handle(.confirm, caps: with), .toggleHeatGears, "heat: A toggles it")
}

private func testOverlayGamepadNavigation() {
    var st = OverlayGamepadState()
    let caps = OverlayGamepadCapabilities(
        hasLowLatency: true,
        hasSharpness: true,
        hasPadLayouts: true,
        hasGameID: true,
        presetCount: 4,
        showApplyAndQuit: true
    )

    // Single buttons do nothing while overlay is closed.
    fcheck(st.handle(.down, caps: caps) == nil, "dpad ignored when Overlay C is closed")
    fcheck(st.handle(.confirm, caps: caps) == nil, "buttonA ignored when Overlay C is closed")

    // Rising-edge L3+R3 chord opens overlay once; holding it does not re-toggle.
    fcheckEqual(st.updateChord(leftDown: true, rightDown: false), nil, "L3 alone does not toggle overlay")
    fcheckEqual(st.updateChord(leftDown: true, rightDown: true), .setOpen(true), "L3+R3 opens Overlay C")
    fcheck(st.isOpen, "overlay state is open after chord")
    fcheckEqual(st.updateChord(leftDown: true, rightDown: true), nil, "holding L3+R3 does not repeat toggle")
    fcheckEqual(st.updateChord(leftDown: false, rightDown: true), nil, "releasing L3 unlatches chord")

    // Navigate Image tab with D-pad and adjust settings.
    fcheckEqual(st.focusedItem(caps: caps), .counterMode, "first focus is counterMode")
    fcheckEqual(st.handle(.right, caps: caps), .cycleCounter(1), "right cycles counter mode")
    _ = st.handle(.down, caps: caps)
    fcheckEqual(st.focusedItem(caps: caps), .consoleMode, "down moves to consoleMode")
    fcheckEqual(st.handle(.confirm, caps: caps), .toggleConsoleMode, "A toggles console mode")

    // Tab switching with L1 / R1.
    fcheckEqual(st.handle(.tabNext, caps: caps), .setTab(.controller), "R1 moves to Controller tab")
    fcheckEqual(st.focusedItem(caps: caps), .padLayout, "Controller tab starts on padLayout")
    fcheckEqual(st.handle(.tabNext, caps: caps), .setTab(.profile), "R1 moves to Profile tab")
    fcheckEqual(st.focusedItem(caps: caps), .saveCheckpoint, "Profile tab starts on saveCheckpoint")
    fcheckEqual(st.handle(.confirm, caps: caps), .saveCheckpoint, "A triggers save checkpoint")

    // Navigate to Apply & Quit.
    for _ in 0..<5 { _ = st.handle(.down, caps: caps) }
    fcheckEqual(st.focusedItem(caps: caps), .applyAndQuit, "down reaches applyAndQuit")
    fcheckEqual(st.handle(.confirm, caps: caps), .applyAndQuit, "A triggers applyAndQuit")

    // Button B closes overlay cleanly.
    fcheckEqual(st.handle(.back, caps: caps), .setOpen(false), "B closes Overlay C")
    fcheck(!st.isOpen, "overlay is closed after B")
}

private func testRelaunchGuardAntiLoop() {
    let tid = "0100CAFE00001000"
    let now: TimeInterval = 1_700_000_100
    let validMarker = RelaunchGuardLogic.Marker(titleID: tid, armedAt: now - 15, reason: "reglages", attempts: 1)
    let validData = RelaunchGuardLogic.encode(validMarker)

    // Happy path: valid recent marker, clean previous run, playable game.
    fcheckEqual(
        RelaunchGuardLogic.evaluate(markerData: validData, now: now, previousRunAbnormal: false, buildRunning: false, isPlayable: true),
        .launch(titleID: tid),
        "valid one-shot relaunch marker triggers direct relaunch"
    )

    // Anti-loop: abnormal previous run refuses relaunch.
    if case .refusedLoop = RelaunchGuardLogic.evaluate(markerData: validData, now: now, previousRunAbnormal: true, buildRunning: false, isPlayable: true) {
        fcheck(true, "abnormal previous run trips anti-loop guard")
    } else {
        fcheck(false, "abnormal previous run must trip anti-loop guard")
    }

    // Anti-loop: attempts > 1 refused.
    let multi = RelaunchGuardLogic.encode(RelaunchGuardLogic.Marker(titleID: tid, armedAt: now - 5, reason: "reglages", attempts: 2))
    if case .refusedLoop = RelaunchGuardLogic.evaluate(markerData: multi, now: now, previousRunAbnormal: false, buildRunning: false, isPlayable: true) {
        fcheck(true, "attempts > 1 trips anti-loop guard")
    } else {
        fcheck(false, "attempts > 1 must trip anti-loop guard")
    }

    // Expired marker (> 10 min) ignored.
    let stale = RelaunchGuardLogic.encode(RelaunchGuardLogic.Marker(titleID: tid, armedAt: now - 601, reason: "reglages", attempts: 1))
    fcheckEqual(
        RelaunchGuardLogic.evaluate(markerData: stale, now: now, previousRunAbnormal: false, buildRunning: false, isPlayable: true),
        .expired,
        "expired relaunch marker is ignored"
    )

    // Store single-use guarantee: consume deletes marker file so second call returns nil.
    let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("relaunch-test-\(UUID().uuidString)", isDirectory: true)
    try? FileManager.default.createDirectory(at: tmp, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: tmp) }
    fcheck(RelaunchGuardStore.arm(titleID: tid, documentsDir: tmp, now: Date(timeIntervalSince1970: now - 10)), "arm writes marker")
    fcheck(RelaunchGuardStore.hasPendingMarker(documentsDir: tmp), "hasPendingMarker is true after arm")
    let first = RelaunchGuardStore.consume(documentsDir: tmp, now: Date(timeIntervalSince1970: now), previousRunAbnormal: false, buildRunning: false, isPlayable: { _ in true })
    fcheckEqual(first, .launch(titleID: tid), "first consume launches once")
    fcheck(!RelaunchGuardStore.hasPendingMarker(documentsDir: tmp), "hasPendingMarker is false after consume")
    let second = RelaunchGuardStore.consume(documentsDir: tmp, now: Date(timeIntervalSince1970: now), previousRunAbnormal: false, buildRunning: false, isPlayable: { _ in true })
    fcheck(second == nil, "second consume sees marker already deleted (never loops)")
    // Clear removes an armed marker (e.g., on failed launch).
    fcheck(RelaunchGuardStore.arm(titleID: tid, documentsDir: tmp, now: Date(timeIntervalSince1970: now - 5)), "re-arm writes marker")
    RelaunchGuardStore.clear(documentsDir: tmp)
    fcheck(!RelaunchGuardStore.hasPendingMarker(documentsDir: tmp), "clear deletes pending marker")
}

private func testShaderDeltaAndPsoMergeAndAirStats() {
    // 1. Digest manifest diffing
    let local = ShaderDeltaSyncLogic.parseDigestManifest("aaaa1111\nbbbb2222\ncccc3333\n")
    let remote = ShaderDeltaSyncLogic.parseDigestManifest("# comment\naaaa1111\ndddd4444\n")
    fcheckEqual(ShaderDeltaSyncLogic.missingOnRemote(local: local, remote: remote), Set(["bbbb2222", "cccc3333"]), "missingOnRemote finds only new local digests")
    fcheckEqual(ShaderDeltaSyncLogic.missingLocally(local: local, remote: remote), Set(["dddd4444"]), "missingLocally finds only new remote digests")

    // 2. CAS delta export/import round-trip on real DMSBCASP / DMSBIDX2 framing
    let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("cas-delta-swift-\(UUID().uuidString)", isDirectory: true)
    try? FileManager.default.createDirectory(at: tmp, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: tmp) }

    func makePackRecord(digest: String, payload: Data) -> Data {
        var d = Data("DMSBCASP".utf8)
        d.append(contentsOf: [1, 0, 0, 0]) // version = 1
        let db = Data(digest.utf8)
        d.append(UInt8(db.count & 0xFF))
        d.append(UInt8((db.count >> 8) & 0xFF))
        d.append(db)
        let len = UInt64(payload.count)
        for b in 0..<8 { d.append(UInt8((len >> (UInt64(b) * 8)) & 0xFF)) }
        d.append(payload)
        return d
    }

    let r1 = makePackRecord(digest: "1111aaaa", payload: Data("shader-1".utf8))
    let r2 = makePackRecord(digest: "2222bbbb", payload: Data("shader-2".utf8))
    let packA = tmp.appendingPathComponent("cas-c1.pack")
    let idxA = tmp.appendingPathComponent("cas-c1.idx")
    var packData = Data()
    packData.append(r1)
    packData.append(r2)
    try? packData.write(to: packA)
    var idxData = Data("DMSBIDX2".utf8)
    idxData.append(ShaderDeltaSyncLogic.encodeIndexRecord(.init(digest: "1111aaaa", offset: 0, totalLen: UInt64(r1.count), lastTouch: 100)))
    idxData.append(ShaderDeltaSyncLogic.encodeIndexRecord(.init(digest: "2222bbbb", offset: UInt64(r1.count), totalLen: UInt64(r2.count), lastTouch: 101)))
    try? idxData.write(to: idxA)

    let deltaURL = tmp.appendingPathComponent("delta.pack")
    if let exp = try? ShaderDeltaSyncLogic.exportCasDelta(packURL: packA, idxURL: idxA, excludeDigests: ["1111aaaa"], deltaOutURL: deltaURL) {
        fcheckEqual(exp.exported, 1, "delta export emits only missing digest")
        fcheckEqual(exp.skipped, 1, "delta export skips existing digest")
        fcheckEqual(exp.bytes, Int64(r2.count), "delta file size equals single new record")
        fcheckEqual(exp.digests, Set(["2222bbbb"]), "delta export reports the digests it wrote")
    } else {
        fcheck(false, "exportCasDelta succeeded")
    }

    // an index entry whose record cannot be read is left out of the delta and of the digests announced as sent (C-2.4)
    let idxBroken = tmp.appendingPathComponent("cas-broken.idx")
    var brokenIdx = idxData
    brokenIdx.append(ShaderDeltaSyncLogic.encodeIndexRecord(.init(digest: "3333dddd", offset: UInt64(packData.count + 4096), totalLen: UInt64(r2.count), lastTouch: 102)))
    try? brokenIdx.write(to: idxBroken)
    if let expBroken = try? ShaderDeltaSyncLogic.exportCasDelta(packURL: packA, idxURL: idxBroken, excludeDigests: ["1111aaaa"],
                                                               deltaOutURL: tmp.appendingPathComponent("delta-broken.pack")) {
        fcheckEqual(expBroken.exported, 1, "an unreadable index entry is not exported")
        fcheckEqual(expBroken.digests, Set(["2222bbbb"]), "an unreadable index entry is not reported as sent")
    } else {
        fcheck(false, "exportCasDelta with an unreadable entry succeeded")
    }

    let packB = tmp.appendingPathComponent("cas-b.pack")
    let idxB = tmp.appendingPathComponent("cas-b.idx")
    if let imp = try? ShaderDeltaSyncLogic.importCasDelta(deltaURL: deltaURL, packURL: packB, idxURL: idxB, nowUnix: 200) {
        fcheckEqual(imp.imported, 1, "delta import adds new record on target device")
        fcheckEqual(imp.skippedExisting, 0, "first import skips 0")
    } else {
        fcheck(false, "importCasDelta succeeded")
    }
    if let imp2 = try? ShaderDeltaSyncLogic.importCasDelta(deltaURL: deltaURL, packURL: packB, idxURL: idxB, nowUnix: 201) {
        fcheckEqual(imp2.imported, 0, "re-importing same delta is idempotent")
        fcheckEqual(imp2.skippedExisting, 1, "re-importing skips existing digest")
    } else {
        fcheck(false, "second importCasDelta succeeded")
    }

    // 2b. Overflow-safe rejection of damaged delta (clen = UInt64.max must throw, never trap)
    var badDelta = Data("DMSBCASP".utf8)
    badDelta.append(contentsOf: [1, 0, 0, 0])
    badDelta.append(contentsOf: [4, 0])
    badDelta.append(contentsOf: "abcd".utf8)
    badDelta.append(contentsOf: [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF])
    let badDeltaURL = tmp.appendingPathComponent("bad-overflow.pack")
    try? badDelta.write(to: badDeltaURL)
    do {
        _ = try ShaderDeltaSyncLogic.importCasDelta(deltaURL: badDeltaURL, packURL: packB, idxURL: idxB, nowUnix: 202)
        fcheck(false, "overflow delta must be rejected")
    } catch {
        fcheck(true, "overflow delta rejected without crash")
    }

    // 2c. Missing/corrupt `.idx` on a non-empty pack must preserve pre-existing records during import
    let packRecover = tmp.appendingPathComponent("cas-recover.pack")
    let idxRecover = tmp.appendingPathComponent("cas-recover.idx")
    try? r1.write(to: packRecover)
    // Intentionally omit `idxRecover`, then import `deltaURL` containing `r2`.
    if let recImp = try? ShaderDeltaSyncLogic.importCasDelta(deltaURL: deltaURL, packURL: packRecover, idxURL: idxRecover, nowUnix: 203),
       let recoveredIdxData = try? Data(contentsOf: idxRecover),
       let recoveredMap = ShaderDeltaSyncLogic.parseIndexLog(recoveredIdxData) {
        fcheckEqual(recImp.imported, 1, "import adds r2 while preserving r1")
        fcheck(recoveredMap["1111aaaa"] != nil, "pre-existing r1 digest preserved when .idx was missing")
        fcheck(recoveredMap["2222bbbb"] != nil, "newly imported r2 digest indexed")
    } else {
        fcheck(false, "missing-index recovery succeeded")
    }

    // 2c-bis. Gemini's bug 9: a `.idx` whose last record is torn (an interrupted write) is cut before the import appends, or the new records sit behind
    // the torn one and no reader ever sees them
    let packTorn = tmp.appendingPathComponent("cas-torn.pack")
    let idxTorn = tmp.appendingPathComponent("cas-torn.idx")
    try? r1.write(to: packTorn)
    var tornIdx = Data("DMSBIDX2".utf8)
    tornIdx.append(ShaderDeltaSyncLogic.encodeIndexRecord(.init(digest: "1111aaaa", offset: 0, totalLen: UInt64(r1.count), lastTouch: 100)))
    let goodLen = tornIdx.count
    tornIdx.append(contentsOf: [8, 0, 0x39, 0x39])   // a record cut after its digest's first bytes
    try? tornIdx.write(to: idxTorn)
    fcheckEqual(ShaderDeltaSyncLogic.parseIndexLogPrefix(tornIdx)?.validLength, goodLen, "the readable part of a torn index ends before the torn record")
    if let tornImp = try? ShaderDeltaSyncLogic.importCasDelta(deltaURL: deltaURL, packURL: packTorn, idxURL: idxTorn, nowUnix: 204),
       let after = try? Data(contentsOf: idxTorn),
       let afterMap = ShaderDeltaSyncLogic.parseIndexLog(after) {
        fcheckEqual(tornImp.imported, 1, "torn index: the delta's record is imported")
        fcheck(afterMap["1111aaaa"] != nil, "torn index: the record before the torn one is kept")
        fcheck(afterMap["2222bbbb"] != nil, "torn index: the imported record is visible to a reader")
        fcheckEqual(ShaderDeltaSyncLogic.parseIndexLogPrefix(after)?.validLength, after.count, "torn index: nothing unreadable is left")
    } else {
        fcheck(false, "import over a torn index succeeded")
    }

    // 2d. Streaming export/import handles records larger than streamChunkSize (256 KiB)
    let bigPayload = Data(repeating: 0x5A, count: ShaderDeltaSyncLogic.streamChunkSize + 13_337)
    let bigRec = makePackRecord(digest: "3333cccc", payload: bigPayload)
    let bigPack = tmp.appendingPathComponent("cas-big.pack")
    let bigIdx = tmp.appendingPathComponent("cas-big.idx")
    let bigDelta = tmp.appendingPathComponent("delta-big.pack")
    try? bigRec.write(to: bigPack)
    var bigIdxData = Data("DMSBIDX2".utf8)
    bigIdxData.append(ShaderDeltaSyncLogic.encodeIndexRecord(.init(digest: "3333cccc", offset: 0, totalLen: UInt64(bigRec.count), lastTouch: 300)))
    try? bigIdxData.write(to: bigIdx)
    if let expBig = try? ShaderDeltaSyncLogic.exportCasDelta(packURL: bigPack, idxURL: bigIdx, excludeDigests: [], deltaOutURL: bigDelta) {
        fcheckEqual(expBig.exported, 1, "streaming export emits multi-chunk record")
        fcheckEqual(expBig.bytes, Int64(bigRec.count), "streaming export byte count matches")
    } else {
        fcheck(false, "streaming export of multi-chunk record succeeded")
    }

    // 2e. Applied delta journal round-trip
    let sig1 = ShaderDeltaSyncLogic.deltaSignature(name: "delta-100.pack", size: 4096)
    let sig2 = ShaderDeltaSyncLogic.deltaSignature(name: "delta-200.pack", size: 8192)
    let formattedApplied = ShaderDeltaSyncLogic.formatAppliedDeltas([sig1, sig2])
    fcheckEqual(ShaderDeltaSyncLogic.parseAppliedDeltas(formattedApplied), Set([sig1, sig2]), "applied deltas manifest round-trips")

    // 3. pso_user.tsv multi-device merge
    let merged = ShaderDeltaSyncLogic.mergePsoUser(
        localText: "# pso_user v1\nS\taaaa_b\nC\tcomp1_b\n",
        remoteText: "# pso_user v1\nS\taaaa_b\nS\tipad_new_b\n"
    )
    fcheckEqual(merged.localRows, 2, "local has 2 rows")
    fcheckEqual(merged.remoteRows, 2, "remote has 2 rows")
    fcheckEqual(merged.addedFromRemote, 1, "merge adds 1 new pipeline from iPad")
    fcheckEqual(merged.totalRows, 3, "merged has 3 unique pipelines")
    fcheck(merged.changedLocal, "local changed after pulling iPad row")
    fcheck(merged.remoteMissingLocalRows, "remote needs local compute row pushed back")
    fcheck(merged.mergedText.contains("S\tipad_new_b"), "merged pso_user includes iPad pipeline for BootRefill")

    // 4. Device-local AIR pack stats (never fabricates Mac percentages)
    let noPack = ShaderDeltaSyncLogic.parseAirStats(packTxt: nil)
    fcheckEqual(noPack.state, .noPack, "missing pack reports noPack")
    fcheck(noPack.metallibSharePercent == nil, "missing pack has no percentage")

    let mslOnly = ShaderDeltaSyncLogic.parseAirStats(packTxt: "shaders\t450\nmade\tdevice\n")
    fcheckEqual(mslOnly.state, .mslOnly(totalShaders: 450), "msl-only pack detected")
    fcheck(mslOnly.metallibSharePercent == nil, "msl-only pack has no AIR percentage")

    let measured = ShaderDeltaSyncLogic.parseAirStats(
        packTxt: "shaders\t1000\nair_emit\t1\nair_emit_fp\tdeadbeef01234567\nair_emitted\t910\nair_fallback\t90\nair_fallback_top\tBI_Layer=60\n"
    )
    fcheckEqual(
        measured.state,
        .airMeasured(metallib: 910, metalFallback: 90, compilerFP: "deadbeef01234567", topFallbackReasons: "BI_Layer=60"),
        "device-local AIR counts parsed accurately"
    )
    if let pct = measured.metallibSharePercent {
        fcheck(abs(pct - 91.0) < 0.01, "metallib percentage is 91.0%")
    } else {
        fcheck(false, "metallib percentage computed")
    }
}

/// G-2.8: the push's export, the pull's import and stage 3 take the CAS one at a time; the next waiter gets it on release.
private func testCasAccessSerializes() {
    let lock = ShaderDeltaSyncLogic.CasAccess()
    let firstIn = DispatchSemaphore(value: 0), secondIn = DispatchSemaphore(value: 0), released = DispatchSemaphore(value: 0)
    Task.detached { await lock.acquire(); firstIn.signal() }
    fcheck(firstIn.wait(timeout: .now() + 5) == .success, "CasAccess: a free cache is taken at once")
    Task.detached { await lock.acquire(); secondIn.signal() }
    fcheck(secondIn.wait(timeout: .now() + 0.3) == .timedOut, "CasAccess: a second user waits while the cache is held")
    Task.detached { await lock.release(); released.signal() }
    _ = released.wait(timeout: .now() + 5)
    fcheck(secondIn.wait(timeout: .now() + 5) == .success, "CasAccess: the waiter gets the cache on release")
    let thirdIn = DispatchSemaphore(value: 0)
    Task.detached { await lock.release(); await lock.acquire(); thirdIn.signal() }
    fcheck(thirdIn.wait(timeout: .now() + 5) == .success, "CasAccess: a released cache is free again")
}

private func testAccessibilityLogicAndVoiceOver() {
    // One-handed physical controller remapping (active hand's trigger reaches opposite shoulder)
    fcheckEqual(AccessibilityLogic.remapPhysicalButton(.l2, mode: .leftHand), .r1, "left-hand mode maps L2 -> R1 so left hand reaches both shoulders")
    fcheckEqual(AccessibilityLogic.remapPhysicalButton(.l1, mode: .leftHand), .l1, "left-hand mode keeps L1")
    fcheckEqual(AccessibilityLogic.remapPhysicalButton(.r2, mode: .rightHand), .l1, "right-hand mode maps R2 -> L1 so right hand reaches both shoulders")
    fcheckEqual(AccessibilityLogic.remapPhysicalButton(.r1, mode: .rightHand), .r1, "right-hand mode keeps R1")
    fcheckEqual(AccessibilityLogic.remapPhysicalButton(.a, mode: .leftHand), .a, "face button preserved")
    fcheckEqual(AccessibilityLogic.remapPhysicalButton(.l2, mode: .off), .l2, "off mode leaves buttons unchanged")
    fcheckEqual(OverlayGamepadState.mapPhysicalButton(.l2, mode: .leftHand), .tabNext, "left-hand L2 switches to next Overlay C tab")
    fcheckEqual(OverlayGamepadState.mapPhysicalButton(.r2, mode: .rightHand), .tabPrev, "right-hand R2 switches to previous Overlay C tab")
    fcheckEqual(OverlayGamepadState.mapPhysicalButton(.l2, mode: .off), nil, "off mode ignores L2 for Overlay C tabs")

    // Hold-to-toggle state machine
    var toggle = AccessibilityLogic.HoldToToggleState()
    let cfg: Set<AccessibilityLogic.PhysicalButton> = [.r2]
    fcheck(toggle.update(button: .r2, physicalPressed: true, configured: cfg), "first press latches R2 on")
    fcheck(toggle.update(button: .r2, physicalPressed: false, configured: cfg), "releasing R2 keeps it latched on")
    fcheck(!toggle.update(button: .r2, physicalPressed: true, configured: cfg), "second press latches R2 off")
    fcheck(!toggle.update(button: .r2, physicalPressed: false, configured: cfg), "releasing stays off")
    // Unconfigured button passes through raw state.
    fcheck(toggle.update(button: .a, physicalPressed: true, configured: cfg), "unconfigured button pressed -> true")
    fcheck(!toggle.update(button: .a, physicalPressed: false, configured: cfg), "unconfigured button released -> false")

    // Prefs JSON round-trip
    let prefs = AccessibilityLogic.Prefs(oneHandedMode: .rightHand, holdToToggle: [.l1, .r2], reduceOverlayMotion: true)
    if let data = prefs.encode(), let decoded = AccessibilityLogic.Prefs.decode(data) {
        fcheckEqual(decoded, prefs, "AccessibilityLogic.Prefs round-trips through JSON")
    } else {
        fcheck(false, "AccessibilityLogic.Prefs encode/decode succeeded")
    }

    // VoiceOver label helpers & host pad boundary documentation
    fcheckEqual(
        AccessibilityLogic.libraryGameAccessibilityLabel(name: "Zelda", status: "Prêt", detail: "3,2 Go"),
        "Zelda, Prêt, 3,2 Go",
        "VoiceOver game label joins name, status, detail"
    )
    fcheckEqual(
        AccessibilityLogic.buildProgressAccessibilityValue(fraction: 0.42, stageText: "Shaders"),
        "42 %, Shaders",
        "VoiceOver build progress formats percentage and stage"
    )
    fcheck(AccessibilityLogic.hostTouchPadBoundary.contains("dm_front_pad_"), "host touch pad dependency is explicitly documented")
}

private func testAirReportLogic() {
    // 1. Parsing air_fallback.tsv v1 contract
    let tsv = """
    # air_fallback v1
    # comment line
    core\tstage:gs\t10\t0123456789abcdef_gs
    side\t_bf_plain_outputs\t4415\tdeadbeef_bf
    core\tstage:mesh_vs\t11\tabcdef0123456789_vs
    bad_line_without_tabs
    core\tzero_count\t0\tignored
    """
    let parsed = AirReportLogic.parseAirFallbackTsv(tsv)
    fcheckEqual(parsed?.count, 3, "parseAirFallbackTsv parses 3 valid rows and ignores comments/bad/zero lines")
    fcheckEqual(parsed?[0], AirReportLogic.AirFallbackRow(kind: "core", reason: "stage:gs", count: 10, exampleKey: "0123456789abcdef_gs"), "first row parsed")
    fcheckEqual(parsed?[1], AirReportLogic.AirFallbackRow(kind: "side", reason: "_bf_plain_outputs", count: 4415, exampleKey: "deadbeef_bf"), "side row parsed")

    // Empty valid header returns [] (present, 0 rows); missing/wrong header returns nil
    fcheckEqual(AirReportLogic.parseAirFallbackTsv("# air_fallback v1\n"), [], "header-only air_fallback.tsv returns empty array")
    fcheckEqual(AirReportLogic.parseAirFallbackTsv("core\tstage:gs\t1\tk\n"), nil, "missing v1 header returns nil")
    fcheckEqual(AirReportLogic.parseAirFallbackTsv("# air_fallback v2\n"), nil, "unknown version header returns nil")

    // 2. Parsing pack.txt air_* rows + forward compatibility with extra air_* keys
    let packTxt = """
    shaders\t2400
    made\t2026-12-06T12:00:00Z, host-1
    air_emit\t1
    air_emit_fp\taabbccdd11223344
    air_emitted\t2379
    air_fallback\t21
    air_side_emitted\t120
    air_side_fallback\t4415
    air_fallback_top\tstage:mesh_vs=11, stage:gs=10
    air_future_metric\t42
    unrelated_key\tignored
    """
    let summary = AirReportLogic.parsePackAirSummary(packTxt)
    fcheckEqual(summary.shaders, 2400, "pack.txt shaders count")
    fcheckEqual(summary.airEmit, true, "pack.txt air_emit")
    fcheckEqual(summary.airEmitted, 2379, "pack.txt air_emitted")
    fcheckEqual(summary.airFallback, 21, "pack.txt air_fallback")
    fcheckEqual(summary.airSideEmitted, 120, "pack.txt air_side_emitted")
    fcheckEqual(summary.airSideFallback, 4415, "pack.txt air_side_fallback")
    fcheckEqual(summary.airCompilerFP, "aabbccdd11223344", "pack.txt air_emit_fp")
    fcheck(summary.rawRows.contains(AirReportLogic.KeyValueRow(key: "air_future_metric", value: "42")), "future air_* row preserved")
    fcheck(!summary.rawRows.contains(where: { $0.key == "unrelated_key" }), "unrelated pack.txt keys excluded")

    // 3. Aggregation + graceful fallback when air_fallback.tsv is absent on one game
    let gameA = AirReportLogic.GameAirReport(
        title: "Kirby",
        titleID: "01004D300C5AE000",
        profile: "s0",
        pack: summary,
        fallbacks: parsed ?? [],
        hasFallbackTsv: true
    )
    let packB = AirReportLogic.parsePackAirSummary("shaders\t1000\nair_emit\t1\nair_emitted\t999\nair_fallback\t1\nair_fallback_top\tstage:gs=1\n")
    let gameB = AirReportLogic.GameAirReport(
        title: "MK8D",
        titleID: "0100152000022000",
        profile: "s0",
        pack: packB,
        fallbacks: [AirReportLogic.AirFallbackRow(kind: "core", reason: "stage:gs", count: 1, exampleKey: "mk8d_gs")],
        hasFallbackTsv: true
    )
    let gameC = AirReportLogic.GameAirReport(
        title: "LegacyGame",
        titleID: "0100000000010000",
        profile: "legacy",
        pack: packB,
        fallbacks: [],
        hasFallbackTsv: false
    )

    let agg = AirReportLogic.aggregateFallbacks([gameA, gameB, gameC])
    fcheckEqual(agg.count, 3, "aggregated into 3 unique (kind, reason) buckets")
    fcheckEqual(agg[0].kind, "core", "core sorted before side")
    fcheckEqual(agg[0].reason, "stage:gs", "stage:gs ties at 11 and sorts alphabetically before stage:mesh_vs")
    fcheckEqual(agg[0].totalCount, 11, "stage:gs summed across Kirby (10) + MK8D (1)")
    fcheckEqual(agg[0].gameCount, 2, "stage:gs tracks 2 games")
    fcheckEqual(agg[0].exampleKey, "0123456789abcdef_gs", "highest-count example key kept")
    fcheckEqual(agg[2].kind, "side", "side bucket follows core buckets")
    fcheckEqual(agg[2].totalCount, 4415, "side bucket count preserved")

    // 4. Report formatting (with and without air_fallback.tsv)
    let env = AirReportLogic.EnvironmentInfo(appVersion: "1.0 (42)", deviceModel: "iPhone16,2", osVersion: "iOS 18.4.0")
    let reportWithTsv = AirReportLogic.formatReport(env: env, games: [gameA, gameB, gameC], generatedAt: Date(timeIntervalSince1970: 1_700_000_000))
    fcheck(reportWithTsv.contains("# iBuilderNX AIR Report v1"), "report header present")
    fcheck(reportWithTsv.contains("device: iPhone16,2"), "device model present")
    fcheck(reportWithTsv.contains("air_emitted_total: 4377"), "global air_emitted_total summed")
    fcheck(reportWithTsv.contains("air_fallback_total: 23"), "global air_fallback_total summed")
    fcheck(reportWithTsv.contains("fallback_tsv: absent (pack.txt only)"), "missing air_fallback.tsv noted gracefully")

    let reportPackOnly = AirReportLogic.formatReport(env: env, games: [gameC], generatedAt: Date(timeIntervalSince1970: 1_700_000_000))
    fcheck(reportPackOnly.contains("air_fallback.tsv absent; pack.txt air_fallback_top summary:"), "pack.txt-only report falls back to air_fallback_top")
    fcheck(reportPackOnly.contains("0100000000010000 [legacy]: stage:gs=1"), "pack.txt-only top reason shown")

    // 5. Recipient email sanitization (empty Info.plist default -> nil, no hardcoded email)
    fcheckEqual(AirReportLogic.sanitizeRecipientEmail(nil), nil, "nil recipient -> nil")
    fcheckEqual(AirReportLogic.sanitizeRecipientEmail(""), nil, "empty recipient -> nil")
    fcheckEqual(AirReportLogic.sanitizeRecipientEmail("   \n "), nil, "whitespace recipient -> nil")
    fcheckEqual(AirReportLogic.sanitizeRecipientEmail("bad email@example.com"), nil, "whitespace inside email rejected")
    fcheckEqual(AirReportLogic.sanitizeRecipientEmail("no-domain@"), nil, "missing domain rejected")
    fcheckEqual(AirReportLogic.sanitizeRecipientEmail("  reports@example.org \n"), "reports@example.org", "valid configured email trimmed and accepted")

    // 6. Path redaction + TempSweepLogic cleanup
    let rawPath = "Error at /var/mobile/Containers/Data/Application/11111111-2222-3333-4444-555555555555/Documents/shaders/s0/pack.txt"
    let redacted = LogRedactor.redact(AirReportLogic.redactPaths(rawPath, containerPaths: ["/var/mobile/Containers/Data/Application/11111111-2222-3333-4444-555555555555/Documents"]))
    fcheck(redacted.contains("<container>/shaders/s0/pack.txt"), "container/Documents path replaced with <container>")
    fcheck(!redacted.contains("11111111-2222-3333-4444-555555555555"), "container UUID removed")
    fcheck(TempSweepLogic.isOurs(AirReportLogic.reportFileName), "TempSweepLogic cleans up iBuilderNX-air-report.txt after share")

    // Exported IPA deleted: RomFS.img and the shader pack its export left in Exports/<game>/ go with it; a pack shared from the game page stays
    do {
        typealias L = ExportCompanionLogic
        let stamp = L.Stamp(size: 4096, mtimeMs: 1_700_000_000_123)
        let mk = { (romfs: String, shaders: String) -> [String: String] in
            ["title_id": "0100152000022000", "name": "Mario Kart 8 Deluxe", "romfs": romfs, "shaders": shaders]
        }
        let folder = "Mario Kart 8 Deluxe"
        let pack = "\(folder)/0100152000022000.shaders.tar", romfs = "\(folder)/RomFS.img"
        let both: (String) -> L.Stamp? = { [pack, romfs].contains($0) ? stamp : nil }
        let written: (String) -> [String: L.Stamp] = { $0 == folder ? ["0100152000022000.shaders.tar": stamp] : [:] }
        let none: (String) -> [String: L.Stamp] = { _ in [:] }

        fcheckEqual(L.companions(of: mk("absent", "absent"), others: [], stamp: both, recorded: written), [romfs, pack],
                    "IPA export sans RomFS ni shaders: both files go")
        fcheckEqual(L.companions(of: mk("absent", "absent"), others: [], stamp: both, recorded: none), [romfs],
                    "pack not written by the IPA export (direct shader share) stays")
        let replaced: (String) -> L.Stamp? = { $0 == pack ? L.Stamp(size: 4096, mtimeMs: 1_700_000_999_000) : ($0 == romfs ? stamp : nil) }
        fcheckEqual(L.companions(of: mk("absent", "absent"), others: [], stamp: replaced, recorded: written), [romfs],
                    "pack replaced since the export (same name) stays")
        fcheckEqual(L.companions(of: mk("full", "present"), others: [], stamp: both, recorded: written), [],
                    "an IPA that carried RomFS and shaders takes nothing")
        fcheckEqual(L.companions(of: mk("absent", "absent"), others: [mk("absent", "present")], stamp: both, recorded: written), [pack],
                    "another IPA of the folder still needs RomFS.img: it stays")
        fcheckEqual(L.companions(of: mk("absent", "absent"), others: [mk("full", "absent")], stamp: both, recorded: written), [romfs],
                    "another IPA of the game still needs the pack: it stays")
        fcheckEqual(L.companions(of: ["name": "x"], others: [], stamp: both, recorded: written), [], "IPA not written by this app: nothing")
        fcheckEqual(L.companions(of: mk("absent", "absent"), others: [], stamp: { _ in nil }, recorded: written), [], "files already gone: nothing")

        let rec = ["A.shaders.tar": stamp, "RomFS.img": L.Stamp(size: 1, mtimeMs: 2)]
        fcheckEqual(L.parseRecord(L.formatRecord(rec)), rec, ".ipa-export.tsv round-trips")
        fcheckEqual(L.parseRecord("bad\n../x\t1\t2\nok\tz\t3\n"), [:], "malformed / path rows of .ipa-export.tsv skipped")
        fcheckEqual([".export-romfs-0100.img", ".export-romfs-0100.img.part", ".export-93-1", ".aoc-93-2", "Jeu.ipa.part", "Jeu.ipa", "Jeu", ".x"]
            .filter { L.isKilledExportLeftover($0, inGameFolder: false) }.count, 5, "what a killed export was writing in Exports/, never an IPA nor a folder")
        fcheckEqual([".RomFS.img.new", ".RomFS.img.new.part", "0400A3A01EE4C000.shaders.tar.part", "RomFS.img", "0400A3A01EE4C000.shaders.tar", ".ipa-export.tsv"]
            .filter { L.isKilledExportLeftover($0, inGameFolder: true) }.count, 3, "the same in the game's folder, never a whole file")
        fcheckEqual(L.folderName(name: "A/B: C?", titleId: "0100aa"), "A-B- C-", "folder name made safe")
        fcheckEqual(L.folderName(name: " .. ", titleId: "0100aa"), "0100AA", "empty name falls back to the title id")
    }
}

/// « Dead or Alive [01009CC00C97C800].xci » (10.6 Go, the game with its update and DLCs) and « [01009CC00C97C800].nsp » (the game, 4.75 Go): named
/// with the update's id, they were offered, and downloaded, as updates of the game.
private func testCompanionsSkipWholeGames() {
    typealias L = CompanionChoiceLogic
    func c(_ id: String, _ name: String, size: Int64) -> L.Candidate {
        L.Candidate(id: id, sourceId: "nas", name: name, display: (name as NSString).deletingPathExtension, titleId: nil, size: size)
    }
    let files = [
        c("base", "DOA [01009CC00C97C000][v0].nsp", size: 4_750),
        c("xci", "DOA [01009CC00C97C800].xci", size: 10_590),
        c("copy", "DOA [01009CC00C97C800].nsp", size: 4_750),
        c("u6", "DOA [01009CC00C97C800][v393216].nsp", size: 128),
        c("small", "DOA [01009CC00C97C800].nsp.part2.nsp", size: 100),
        c("d1", "DOA DLC [01009CC00C97D001].nsp", size: 30),
        c("dx", "DOA DLC [01009CC00C97D002].xcz", size: 30),
    ]
    let got = L.offerable(baseTitleId: "01009CC00C97C000", candidates: files, localNames: [], busyIds: [], sourceId: "nas")
    fcheckEqual(got.map(\.id), ["u6", "small", "d1"], "a cartridge image and a game-sized update without version are not offered")
    let noBase = L.offerable(baseTitleId: "01009CC00C97C000", candidates: Array(files.dropFirst()), localNames: [], busyIds: [], sourceId: "nas")
    fcheckEqual(noBase.map(\.id), ["copy", "u6", "small", "d1"], "without the game beside it, sizes say nothing: only the cartridge is left out")
}

/// Regression tests for Gemini's night bug-hunt batch:
/// C-1.1 (ShaderPackSyncLogic wanted options & GL/Vulkan layer),
/// C-1.9 (LogExcerptLogic critical crash lines preserved from skipped middle),
/// G-3.9 (SaveSyncLogic multi-source reachedSourceIDs),
/// C-4.3 (SaveVault save_device + .size snapshot, GC, rollback, backward-compat, device-only),
/// C-4.8 (CustomProfilesStore accepts closure for dynamic iPad widescreen aspect).
private func testGeminiNightBatchFixes() {
    // 1. C-1.1: ShaderPackSyncLogic
    do {
        typealias L = ShaderPackSyncLogic
        let key = L.Key(titleID: "010049900F546000", chain: "bfe61e92d46e", profile: "classic_v1",
                        compilerFP: "62347dce23b76cdd", airEmit: true)
        let vkPack = ["made": "on this device, 2026-12-21", "layer": "vk 1"]
        let vkRows = L.stageRows(vkPack)
        fcheck(vkRows["msl_minify"] == nil && vkRows["fp16_relax"] == nil && vkRows["struct_dedup"] == nil,
               "C-1.1: GL/Vulkan layer pack does not synthesize 0 for NVN option rows")

        let nvnLocal = L.PackSummary(
            chain: key.chain, made: "2026-12-21T10:00:00Z", shaders: 1000, files: 10, bytes: 10_000,
            partial: false, airEmit: true, airFP: key.compilerFP, stamp: "same-stamp",
            rows: ["msl_minify": "0", "fp16_relax": "0", "struct_dedup": "0"]
        )
        let nvnRemoteOld = L.meta(for: key, summary: nvnLocal, tarSize: 10_000, sha256: String(repeating: "a", count: 64))
        fcheckEqual(L.pullDecision(key: key, local: nvnLocal, remote: nvnRemoteOld, remoteTarSize: 10_000,
                                   wanted: ["msl_minify": "1"]),
                    .upToDate,
                    "C-1.1: changing local option never re-pulls an identical remote stamp")

        var wrongSummary = nvnLocal
        wrongSummary.shaders = 1200
        wrongSummary.stamp = "other-stamp"
        let nvnRemoteWrongOpt = L.meta(for: key, summary: wrongSummary, tarSize: 10_000, sha256: String(repeating: "b", count: 64))
        fcheckEqual(L.pullDecision(key: key, local: nvnLocal, remote: nvnRemoteWrongOpt, remoteTarSize: 10_000,
                                   wanted: ["msl_minify": "1"]),
                    .madeOtherwise("msl_minify"),
                    "C-1.1: remote pack with wrong option is rejected instead of pulled")

        var matchSummary = nvnLocal
        matchSummary.shaders = 1200
        matchSummary.stamp = "newer-stamp"
        matchSummary.rows["msl_minify"] = "1"
        let nvnRemoteMatchingOpt = L.meta(for: key, summary: matchSummary, tarSize: 10_000, sha256: String(repeating: "c", count: 64))
        fcheckEqual(L.pullDecision(key: key, local: nvnLocal, remote: nvnRemoteMatchingOpt, remoteTarSize: 10_000,
                                   wanted: ["msl_minify": "1"]),
                    .pull,
                    "C-1.1: remote pack matching wanted option is pulled")
    }

    // 2. C-1.9: LogExcerptLogic critical middle lines
    do {
        typealias L = LogExcerptLogic
        let filler = String(repeating: "[dm] fs open not found: rom:/Config/Default.ini\n", count: 500)
        let middle = filler + "[dm] FATAL jit::CreateJitEnvironment: iOS runs no code\n[dm] CRASH sig=6\n" + filler
        var scanner = L.CriticalLineScanner()
        scanner.feed(Data(middle.utf8))
        scanner.finish()
        fcheckEqual(scanner.lines.count, 2, "C-1.9: scanner keeps FATAL and CRASH lines from skipped middle")
        let joined = L.join(head: Data("head\n".utf8), tail: Data("tail\n".utf8), size: 900_000,
                            criticalLines: scanner.lines, omittedCritical: scanner.omittedCount)
        let joinedStr = String(decoding: joined, as: UTF8.self)
        fcheck(joinedStr.contains("FATAL jit::CreateJitEnvironment") && joinedStr.contains("CRASH sig=6"),
               "C-1.9: joined log preserves critical crash lines")
    }

    // 3. G-3.9: SaveSyncLogic multi-source reachedSourceIDs
    do {
        struct Entry: Equatable { let src: String; let ts: Int }
        let tid = "0100152000022000"
        let now = Date(timeIntervalSince1970: 1_700_000_000)
        var found: [String: Entry] = [tid: Entry(src: "nas-b", ts: 200)]
        var lastCheck: [String: Date] = [:]
        SaveSyncLogic.applyCheckResult(
            due: [tid], now: now,
            queriedSourceIDs: ["nas-a", "nas-b"],
            reachedSourceIDs: ["nas-a"],
            results: [:],
            sourceIDOf: { $0.src },
            isNewer: { $0.ts > $1.ts },
            found: &found, lastCheck: &lastCheck
        )
        fcheckEqual(found[tid], Entry(src: "nas-b", ts: 200),
                    "G-3.9: reaching nas-a does not erase a pending newer save found on offline nas-b")
        fcheck(lastCheck[tid] == nil,
               "G-3.9: lastCheck is not throttled when one queried NAS was unreachable")

        SaveSyncLogic.applyCheckResult(
            due: [tid], now: now,
            queriedSourceIDs: ["nas-a", "nas-b"],
            reachedSourceIDs: ["nas-a", "nas-b"],
            results: [:],
            sourceIDOf: { $0.src },
            isNewer: { $0.ts > $1.ts },
            found: &found, lastCheck: &lastCheck
        )
        fcheck(found[tid] == nil && lastCheck[tid] == now,
               "G-3.9: once nas-b is reached with no newer save, found clears and lastCheck updates")
    }

    // 4. C-4.3: SaveVault save_device + .size support
    do {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("feature-save-device-\(UUID().uuidString)", isDirectory: true)
        defer { try? fm.removeItem(at: root) }
        try? fm.createDirectory(at: root, withIntermediateDirectories: true)

        let store = SaveVault.Store(root: root.appendingPathComponent("vault", isDirectory: true))
        let gameDir = root.appendingPathComponent("game", isDirectory: true)
        let live = gameDir.appendingPathComponent("save", isDirectory: true)
        let device = gameDir.appendingPathComponent("save_device", isDirectory: true)
        try? fm.createDirectory(at: live, withIntermediateDirectories: true)
        try? fm.createDirectory(at: device.appendingPathComponent("sub", isDirectory: true), withIntermediateDirectories: true)
        try? Data("acct-v1".utf8).write(to: live.appendingPathComponent("slot.dat"))
        try? Data("dev-v1".utf8).write(to: device.appendingPathComponent("sub/course.dat"))
        try? Data("4096\n".utf8).write(to: gameDir.appendingPathComponent("save.size"))
        try? Data("8192\n".utf8).write(to: gameDir.appendingPathComponent("save_device.size"))

        let res1 = try? SaveVault.takeSnapshot(live: live, store: store, titleID: "0100152000022000",
                                               origin: "manuelle", label: "v1", skipIfUnchanged: true,
                                               app: "test", deviceLive: device, sizeFilesDir: gameDir)
        guard case .created(let folder1, let m1) = res1 else {
            fcheck(false, "C-4.3: initial snapshot with save_device created")
            return
        }
        fcheck(m1.hasDeviceSave && (m1.deviceEntries?.count == 1) && (m1.sizeFiles?.count == 2),
               "C-4.3: manifest records save_device entries and .size files")

        let resSame = try? SaveVault.takeSnapshot(live: live, store: store, titleID: "0100152000022000",
                                                  origin: "auto", label: nil, skipIfUnchanged: true,
                                                  app: "test", deviceLive: device, sizeFilesDir: gameDir)
        if case .unchanged = resSame { fcheck(true, "C-4.3: unchanged skips duplicate") } else {
            fcheck(false, "C-4.3: unchanged snapshot should skip")
        }

        // Modifying ONLY save_device triggers a new snapshot
        try? Data("dev-v2".utf8).write(to: device.appendingPathComponent("sub/course.dat"))
        let res2 = try? SaveVault.takeSnapshot(live: live, store: store, titleID: "0100152000022000",
                                               origin: "auto", label: nil, skipIfUnchanged: true,
                                               app: "test", deviceLive: device, sizeFilesDir: gameDir)
        if case .created = res2 { fcheck(true, "C-4.3: save_device change triggers new snapshot") } else {
            fcheck(false, "C-4.3: save_device change must create new snapshot")
        }

        // GC preserves device & size blobs
        _ = SaveVault.gc(store)
        try? Data("acct-corrupt".utf8).write(to: live.appendingPathComponent("slot.dat"))
        try? Data("dev-corrupt".utf8).write(to: device.appendingPathComponent("sub/course.dat"))
        try? Data("9999\n".utf8).write(to: gameDir.appendingPathComponent("save_device.size"))

        let snapDir1 = store.root.appendingPathComponent(folder1, isDirectory: true)
        let restoreRes = SaveVault.restore(snapshotDir: snapDir1, store: store, live: live,
                                           stagingParent: gameDir, deviceLive: device, sizeFilesDir: gameDir)
        if case .swap(.swapped) = restoreRes {
            let acctGot = (try? String(contentsOf: live.appendingPathComponent("slot.dat"), encoding: .utf8)) ?? ""
            let devGot = (try? String(contentsOf: device.appendingPathComponent("sub/course.dat"), encoding: .utf8)) ?? ""
            let szGot = (try? String(contentsOf: gameDir.appendingPathComponent("save_device.size"), encoding: .utf8)) ?? ""
            fcheckEqual(acctGot, "acct-v1", "C-4.3: restore recovers account save")
            fcheckEqual(devGot, "dev-v1", "C-4.3: restore recovers save_device")
            fcheckEqual(szGot, "8192\n", "C-4.3: restore recovers save_device.size")
        } else {
            fcheck(false, "C-4.3: restore after GC succeeds (got \(restoreRes))")
        }

        // Device-save-only game (no live save/ folder)
        let devOnlyDir = root.appendingPathComponent("devonly", isDirectory: true)
        let devOnlyLive = devOnlyDir.appendingPathComponent("save", isDirectory: true)
        let devOnlyDevice = devOnlyDir.appendingPathComponent("save_device", isDirectory: true)
        let devOnlyStore = SaveVault.Store(root: root.appendingPathComponent("vault-devonly", isDirectory: true))
        try? fm.createDirectory(at: devOnlyDevice, withIntermediateDirectories: true)
        try? Data("only-device".utf8).write(to: devOnlyDevice.appendingPathComponent("cfg.bin"))
        let devOnlyRes = try? SaveVault.takeSnapshot(live: devOnlyLive, store: devOnlyStore, titleID: "0100152000022000",
                                                     origin: "manuelle", label: nil, skipIfUnchanged: false,
                                                     app: "test", deviceLive: devOnlyDevice, sizeFilesDir: devOnlyDir)
        if case .created(let devFolder, let mDev) = devOnlyRes {
            fcheck(!mDev.includesAccountSave && mDev.hasDeviceSave,
                   "C-4.3: device-only snapshot records hasAccountSave=false")
            try? fm.removeItem(at: devOnlyDevice)
            let devSnapDir = devOnlyStore.root.appendingPathComponent(devFolder, isDirectory: true)
            if case .swap(.swapped) = SaveVault.restore(snapshotDir: devSnapDir, store: devOnlyStore, live: devOnlyLive,
                                                        stagingParent: devOnlyDir, deviceLive: devOnlyDevice, sizeFilesDir: devOnlyDir) {
                fcheck(!fm.fileExists(atPath: devOnlyLive.path) && fm.fileExists(atPath: devOnlyDevice.appendingPathComponent("cfg.bin").path),
                       "C-4.3: device-only restore restores save_device without creating empty save/")
            } else {
                fcheck(false, "C-4.3: device-only restore succeeds")
            }
        } else {
            fcheck(false, "C-4.3: device-only snapshot succeeds")
        }
    }

    // 5. C-4.8: CustomProfilesStore accepts closure
    do {
        let p = CustomProfile(id: "ipad-wide", name: "iPad Wide", basePreset: "standard",
                              rows: ["widescreen_aspect": "2752:2064", "fps_target": "60"])
        let accepted = ["widescreen_aspect": ["off", "16:10", "19.5:9", "21:9"], "fps_target": ["30", "60"]]
        let acceptsFn: (String, String) -> Bool = { k, v in
            if k == "widescreen_aspect" { return v == "2752:2064" || accepted[k]?.contains(v) == true }
            return accepted[k]?.contains(v) == true
        }
        let rows = CustomProfilesStore.applicableRows(
            for: p, supports40: false, supportsSwitch2: false, supportsUnreal: false, supportsDynRes: false,
            accepted: accepted, accepts: acceptsFn
        )
        fcheckEqual(rows["widescreen_aspect"], "2752:2064", "C-4.8: dynamic iPad aspect preserved when accepts closure allows it")
        fcheck(CustomProfilesStore.matches(
            profile: p, basePreset: "standard", effectiveRows: rows,
            supports40: false, supportsSwitch2: false, supportsUnreal: false, supportsDynRes: false,
            accepted: accepted, accepts: acceptsFn
        ), "C-4.8: CustomProfilesStore.matches honors accepts closure")
    }

    // 6. C-5.28, C-5.30, C-5.31: UpstreamRefresh deferred reporting & GameAudioSession deactivation / route notification
    let hyperCoreDir = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()
        .deletingLastPathComponent()
        .appendingPathComponent("HyperCore", isDirectory: true)
    func sourceSlice(_ rel: String, from start: String, to end: String? = nil) -> String {
        let src = (try? String(contentsOf: hyperCoreDir.appendingPathComponent(rel), encoding: .utf8)) ?? ""
        guard let a = src.range(of: start) else { return "" }
        if let end, let b = src.range(of: end, range: a.upperBound..<src.endIndex) {
            return String(src[a.lowerBound..<b.lowerBound])
        }
        return String(src[a.lowerBound...])
    }

    // C-5.28: UpstreamRefresh counts deferred games and never claims "Tout est à jour" when deferred > 0
    do {
        let passResult = sourceSlice("Engine/UpstreamRefresh.swift", from: "struct PassResult {", to: "@Published private(set) var status")
        fcheck(passResult.contains("var deferred = 0"), "C-5.28: PassResult tracks deferred game count")

        let passFn = sourceSlice("Engine/UpstreamRefresh.swift", from: "nonisolated static func pass(", to: "nonisolated static func summaryMessage(")
        fcheck(passFn.contains("case \"deferred\": r.deferred += 1"), "C-5.28: pass() counts deferred status entries")

        let summaryFn = sourceSlice("Engine/UpstreamRefresh.swift", from: "nonisolated static func summaryMessage(for r: PassResult, indexOnly: Bool) -> (text: String, isError: Bool)", to: "private func report(")
        fcheck(!summaryFn.isEmpty, "C-5.28: pure summaryMessage helper exists")
        fcheck(!summaryFn.contains("jeu(x)"), "C-5.28: summaryMessage uses distinct singular/plural keys instead of jeu(x)")

        let updDef = summaryFn.range(of: "r.updated > 0 && r.deferred > 0")
        let updOne = summaryFn.range(of: "r.updated == 1 {")
        let failDef = summaryFn.range(of: "r.failed > 0 && r.deferred > 0")
        let failAny = summaryFn.range(of: "else if r.failed > 0 {")
        let defOnly = summaryFn.range(of: "else if r.deferred > 0 {")
        let allUpToDate = summaryFn.range(of: "Tout est à jour")
        if let updDef, let updOne, let failDef, let failAny, let defOnly, let allUpToDate {
            fcheck(updDef.lowerBound < updOne.lowerBound, "C-5.28: updated+deferred branch precedes plain updated branch")
            fcheck(failDef.lowerBound < failAny.lowerBound, "C-5.28: failed+deferred branch precedes plain failed branch")
            fcheck(defOnly.lowerBound < allUpToDate.lowerBound, "C-5.28: deferred-only branch precedes 'Tout est à jour'")
        } else {
            fcheck(false, "C-5.28: all deferred summary branches present")
        }
        fcheck(summaryFn.contains("mais 1 jeu reste à vérifier") && summaryFn.contains("jeux restent à vérifier"),
               "C-5.28: deferred-only branch distinguishes singular and plural")

        let reportFn = sourceSlice("Engine/UpstreamRefresh.swift", from: "private func report(", to: "private func say(")
        fcheck(reportFn.contains("Self.summaryMessage(for: r, indexOnly: indexOnly)"), "C-5.28: report() delegates to summaryMessage()")

        let startFn = sourceSlice("Engine/UpstreamRefresh.swift", from: "private func start(", to: "nonisolated static func pass(")
        fcheck(startFn.contains("if !automatic || r.updated > 0 || r.error != nil { self.report(r, indexOnly: indexOnly) }"),
               "C-5.28: automatic mode stays quiet when only deferred > 0")
    }

    // C-5.30: GameAudioSession.deactivate() deactivates cleanly with bounded isBusy retry guarded against re-activation
    do {
        let configureFn = sourceSlice("App/GameAudioSession.swift", from: "static func configure(gameID: String? = nil)", to: "private(set) static var active")
        fcheck(configureFn.contains("generation &+= 1"), "C-5.30: configure() bumps generation to invalidate stale deactivate retries")
        fcheck(configureFn.contains("lastRouteSnapshot = currentRouteSnapshot(session: session)"), "C-5.31: configure() records initial route snapshot")

        let deactivateSection = sourceSlice("App/GameAudioSession.swift", from: "static func deactivate()", to: "private static func applyChannels(")
        if let guardActive = deactivateSection.range(of: "guard active else { return }"),
           let clearActive = deactivateSection.range(of: "active = false"),
           let callSetActive = deactivateSection.range(of: "session.setActive(false, options: .notifyOthersOnDeactivation)") {
            fcheck(guardActive.lowerBound < clearActive.lowerBound && clearActive.lowerBound < callSetActive.lowerBound,
                   "C-5.30: deactivate() guards active, clears active immediately, then calls setActive(false, .notifyOthersOnDeactivation)")
        } else {
            fcheck(false, "C-5.30: deactivate() core sequence present")
        }
        fcheck(deactivateSection.contains("lastRouteSnapshot = nil"), "C-5.30: deactivate() clears lastRouteSnapshot")
        fcheck(deactivateSection.contains("nextDeactivateRetryDelay(attempt: attempt, isBusy: isSessionBusyError(error))"),
               "C-5.30: deactivate() retries on AVAudioSession.ErrorCode.isBusy")
        fcheck(deactivateSection.contains("DispatchQueue.main.asyncAfter") && deactivateSection.contains("guard !Self.active, Self.generation == token else { return }"),
               "C-5.30: async retry guards against re-activated session")
        fcheck(deactivateSection.contains("NSLog(") && deactivateSection.contains("RunJournal.app(") && deactivateSection.contains("lastLine = line"),
               "C-5.30: deactivate() logs via NSLog + RunJournal.app and updates lastLine")

        let busyHelper = sourceSlice("App/GameAudioSession.swift", from: "static let deactivateRetryDelays", to: "private(set) static var lastLine")
        fcheck(busyHelper.contains("[0.15, 0.50]"), "C-5.30: bounded 2-step retry delays configured (0.15s, 0.50s)")
        fcheck(busyHelper.contains("AVAudioSession.ErrorCode.isBusy.rawValue") && busyHelper.contains("NSOSStatusErrorDomain"),
               "C-5.30: isSessionBusyError checks NSOSStatusErrorDomain + AVAudioSession.ErrorCode.isBusy")
    }

    // C-5.31: GameAudioSession.routeChanged() notifies host dm_audio_route_changed() even when plan.setPreferred == false
    do {
        let routeSection = sourceSlice("App/GameAudioSession.swift", from: "static func routeChanged(gameID: String?)", to: "private static func mixWanted(")
        if let applyCall = routeSection.range(of: "applyChannels(session: session, gameID: gameID)"),
           let notifyCall = routeSection.range(of: "let notifiedHost = notifyHostRouteChanged()"),
           let logGuard = routeSection.range(of: "guard shouldLog else { return }") {
            fcheck(applyCall.lowerBound < notifyCall.lowerBound && notifyCall.lowerBound < logGuard.lowerBound,
                   "C-5.31: routeChanged() applies channels, notifies host unconditionally, then filters duplicate logs")
        } else {
            fcheck(false, "C-5.31: routeChanged() applies channels, notifies host, and checks shouldLog")
        }
        fcheck(!routeSection.contains("guard plan.setPreferred || !problem.isEmpty else { return }"),
               "C-5.31: early return on !plan.setPreferred removed so 5.1->2ch unplug notifies host and logs")
        fcheck(routeSection.contains("ibuilder_host_torn_down() == 0")
               && routeSection.contains("sym(\"dm_audio_route_changed\")")
               && routeSection.contains("ibuilder_host_symbol($0)"),
               "C-5.31: notifyHostRouteChanged guards torn-down host and resolves dm_audio_route_changed via ibuilder_host_symbol")
        fcheck(routeSection.contains("lastLine = line") && routeSection.contains("NSLog(") && routeSection.contains("RunJournal.app("),
               "C-5.31: routeChanged() updates lastLine and logs via NSLog + RunJournal.app")
    }
}

/// Review of the night batch, the saves: a half replaced save is said, one replacement at a time, the iCloud choices reach the boot, a JKSV zip holds the
/// account's save alone, a deletion copies the saves off the main thread.
private func testSavesReviewFixes() {
    let fm = FileManager.default
    // the device save refuses to be replaced after the account's was: not « nothing was replaced »
    do {
        let root = fm.temporaryDirectory.appendingPathComponent("feature-half-restore-\(UUID().uuidString)", isDirectory: true)
        defer { try? fm.removeItem(at: root) }
        let store = SaveVault.Store(root: root.appendingPathComponent("vault", isDirectory: true))
        let gameDir = root.appendingPathComponent("game", isDirectory: true)
        let live = gameDir.appendingPathComponent("save", isDirectory: true)
        let device = gameDir.appendingPathComponent("save_device", isDirectory: true)
        for d in [live, device] { try? fm.createDirectory(at: d, withIntermediateDirectories: true) }
        try? Data("a1".utf8).write(to: live.appendingPathComponent("a.dat"))
        try? Data("d1".utf8).write(to: device.appendingPathComponent("d.dat"))
        guard case .created(let folder, _)? = try? SaveVault.takeSnapshot(live: live, store: store, titleID: "0100152000022000", origin: "manuelle", label: nil,
                                                                         skipIfUnchanged: false, app: "test", deviceLive: device, sizeFilesDir: gameDir) else {
            fcheck(false, "half restore: snapshot made"); return
        }
        try? Data("a2".utf8).write(to: live.appendingPathComponent("a.dat"))
        try? Data("d2".utf8).write(to: device.appendingPathComponent("d.dat"))
        struct Refused: Error {}
        let real = SaveVault.SwapOps.real
        let ops = SaveVault.SwapOps(
            replace: { l, s in if l.lastPathComponent == "save_device" { throw Refused() }; try real.replace(l, s) },
            move: { a, b in if a.lastPathComponent == "save_device" { throw Refused() }; try real.move(a, b) },
            remove: real.remove)
        let out = SaveVault.restore(snapshotDir: store.root.appendingPathComponent(folder, isDirectory: true), store: store, live: live, stagingParent: gameDir,
                                    ops: ops, deviceLive: device, sizeFilesDir: gameDir)
        fcheckEqual(out, .swap(.liveAside(device)), "a restore that replaced one half only sends the player to the copy made before it")
        fcheckEqual((try? String(contentsOf: device.appendingPathComponent("d.dat"), encoding: .utf8)) ?? "", "d2", "the device save that refused is intact")
        fcheck(((try? fm.contentsOfDirectory(atPath: gameDir.path)) ?? []).allSatisfy { !$0.hasPrefix(".restauration") }, "no staging folder is left")
    }
    // one replacement at a time, and « Jouer » can see it
    do {
        let gate = SaveVault.LiveSaveGate()
        fcheck(!gate.isBusy, "no replacement: the game may start")
        let order = NSMutableArray(), entered = DispatchSemaphore(value: 0), go = DispatchSemaphore(value: 0), done = DispatchGroup()
        DispatchQueue.global().async(group: done) {
            gate.replace {
                entered.signal(); go.wait()
                gate.replace { order.add("first") }   // a change of profile restores
            }
        }
        entered.wait()
        fcheck(gate.isBusy, "a replacement under way holds the game back")
        DispatchQueue.global().async(group: done) { gate.replace { order.add("second") } }
        go.signal()
        fcheck(done.wait(timeout: .now() + 10) == .success, "a nested replacement does not wait for itself")
        fcheckEqual((order as? [String]) ?? [], ["first", "second"], "two screens replace one after the other")
        fcheck(!gate.isBusy, "over: the game may start")
    }
    fcheck(SaveSyncLogic.isBlankSave(entries: []) && SaveSyncLogic.isBlankSave(entries: [".DS_Store"]) && !SaveSyncLogic.isBlankSave(entries: ["slot.dat"]),
           "a blank start stays offline until the game has written its own save")

    // the wiring, in files this target cannot compile
    let dir = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("HyperCore", isDirectory: true)
    func slice(_ rel: String, _ start: String, _ end: String) -> String {
        let src = (try? String(contentsOf: dir.appendingPathComponent(rel), encoding: .utf8)) ?? ""
        guard let a = src.range(of: start), let b = src.range(of: end, range: a.upperBound..<src.endIndex) else { return "" }
        return String(src[a.lowerBound..<b.lowerBound])
    }
    func order(_ s: String, _ a: String, _ b: String, _ what: String) {
        if let x = s.range(of: a), s.range(of: b, range: x.upperBound..<s.endIndex) != nil { fcheck(true, what) } else { fcheck(false, what) }
    }
    let boot = slice("Engine/ChainRunner.swift", "private func bootNow() async {", "let rc = gameapp_run_chain()")
    order(boot, "Saves.liveSaveGate.isBusy", "CloudSavesBookmark.launchEnvironment(", "a boot waits for the save being restored or imported")
    fcheck(boot.contains("titleID: lastRunGameID, consumeOneShot: false)"), "C-3.15 / C-3.16: the boot applies this game's own iCloud choice")
    order(boot, "gameapp.boot-only", "CloudSavesBookmark.consumeChoice(for: lastRunGameID)", "a refused launch keeps the player's iCloud choice")
    let env = slice("Engine/CloudSaves.swift", "static func launchEnvironment(", "static func consumeChoice(")
    order(env, "if stillBlank {", "perTitleChoice = \"offline\"", "C-3.15: offline as long as the new save is empty")
    let clear = slice("Engine/CloudSaves.swift", "static func clearBlankStart(", "// MARK:")
    fcheck(clear.contains("hasPrefix(\"cloud:\")"), "a save put back after « Garder iCloud » is not replaced at the next launch")
    let probe = slice("Library/GameSheet.swift", "private func refreshCloudConflict()", "private var glCaptureBanner")
    fcheck(probe.contains("saveDir: Saves.liveSave(tid, user: slot).path") && !probe.contains("Engine.gameDir("), "C-3.16: the engine compares the save folder, not the game's")
    let quit = slice("Engine/Engine.swift", "static func quitGame(", "static func stopHostCapture(")
    order(quit, "LiveSaveCopy.flushHostSaves(", "CloudSavesBookmark.recordConflictBeforeTeardown(", "C-3.16: the conflict is read after the last send")
    order(quit, "CloudSavesBookmark.recordConflictBeforeTeardown(", "ibuilder_quit_game_in_process(", "…and before the host goes")
    let card = slice("Library/GameSettingsCard.swift", "static func applyCustomProfile(", "static func applyBuiltInPreset(")
    let match = slice("Library/GameSettingsCard.swift", "private var activeCustomID", "var body: some View")
    fcheck(card.contains("accepts: accepts(key:value:)") && match.contains("accepts: GameSettingsFile.accepts(key:value:)"), "C-4.8: the sheet passes its own check")
    let jksv = slice("System/Storage.swift", "static func exportJKSVOffMain(", "// MARK: - Snapshot internals")
    fcheck(jksv.contains("ibuilder_jksv_export(folder.path") && !jksv.contains("withLiveSaveArchiveFolder"), "a JKSV zip holds the account's save alone")
    fcheck(slice("Settings/SettingsView.swift", "private func exportJKSV(game: String, snapshot", "private func exportJKSV(game: String, folder").contains("includeCompanions: false"),
           "…a snapshot's too")
    let delete = slice("Library/Shelf.swift", "func delete(_ item: ShelfItem", "private func deleteNow(")
    order(delete, "Task.detached(", "Saves.snapshot(", "G-2.2: a deletion copies the saves off the main thread")
    order(delete, "guard kept else {", "if let why = deleteBlocker(item, chain: chain) { notice = why; return }", "…deletes nothing when a copy failed, and asks again what runs")
    let resign = slice("Engine/BackgroundTransfer.swift", "private func appWillResign()", "static var prefix")
    fcheck(resign.contains("if currentID == nil, task == nil, heartbeat != nil"), "G-2.11: a refused background task is asked for again when the app is left")
}

/// The leftovers of the saves' review: a checkpoint made while playing holds the console's save, the exported app's sheet asks and works off the main thread,
/// the last critical lines of a log are kept.
private func testSavesReviewLeftovers() {
    let fm = FileManager.default
    do {
        let root = fm.temporaryDirectory.appendingPathComponent("feature-checkpoint-\(UUID().uuidString)", isDirectory: true)
        defer { try? fm.removeItem(at: root) }
        let store = SaveVault.Store(root: root.appendingPathComponent("vault", isDirectory: true))
        let gameDir = root.appendingPathComponent("game", isDirectory: true)
        let live = gameDir.appendingPathComponent("save", isDirectory: true), device = gameDir.appendingPathComponent("save_device", isDirectory: true)
        // as `LiveSaveCopy` leaves it: `save`, `save_device` and a capacity record side by side, a format-1 manifest
        let snap = store.root.appendingPathComponent("2026-12-22_02-00-00-pendant-la-partie", isDirectory: true)
        for d in [live, device, snap.appendingPathComponent("save"), snap.appendingPathComponent("save_device/sub")] {
            try? fm.createDirectory(at: d, withIntermediateDirectories: true)
        }
        func put(_ t: String, _ u: URL) { try? Data(t.utf8).write(to: u) }
        func get(_ u: URL) -> String { (try? String(contentsOf: u, encoding: .utf8)) ?? "" }
        put("a1", snap.appendingPathComponent("save/a.dat")); put("d1", snap.appendingPathComponent("save_device/sub/d.dat")); put("8192", snap.appendingPathComponent("save_device.size"))
        put(#"{"titleID":"0100152000022000","date":"2026-12-22T02:00:00Z","origin":"manuelle","bytes":8,"method":"clonefile"}"#, snap.appendingPathComponent("manifest.json"))
        put("a2", live.appendingPathComponent("a.dat")); put("d2", device.appendingPathComponent("d.dat")); put("1", gameDir.appendingPathComponent("save_device.size"))

        fcheckEqual(SaveVault.migrateAll(store).migrated, 1, "the checkpoint is migrated")
        let m = SaveVault.readManifest(snap).manifest
        fcheck(m?.deviceEntries?.map(\.path) == ["sub/d.dat"] && m?.sizeFiles?.map(\.path) == ["save_device.size"] && m?.files == 3, "…with the console's save and its capacity record")
        fcheckEqual(((try? fm.contentsOfDirectory(atPath: snap.path)) ?? []).sorted(), ["manifest.json"], "nothing of the full copy is left")
        _ = SaveVault.gc(store)
        fcheckEqual(SaveVault.restore(snapshotDir: snap, store: store, live: live, stagingParent: gameDir, deviceLive: device, sizeFilesDir: gameDir), .swap(.swapped), "…and restored")
        fcheckEqual([get(live.appendingPathComponent("a.dat")), get(device.appendingPathComponent("sub/d.dat")), get(gameDir.appendingPathComponent("save_device.size"))],
                    ["a1", "d1", "8192"], "both saves and the record are the checkpoint's")
    }
    do {
        var scanner = LogExcerptLogic.CriticalLineScanner()
        for i in 0..<500 { scanner.feed(Data("[RED] line \(i)\n".utf8)) }
        scanner.feed(Data("[dm] CRASH sig=11\n".utf8))
        scanner.finish()
        fcheckEqual(scanner.lines.first, "[RED] line 0", "the first critical line is kept")
        fcheckEqual(scanner.lines.last, "[dm] CRASH sig=11", "a crash after a flood of [RED] lines is kept")
        fcheck(scanner.lines.count == LogExcerptLogic.maxCriticalLines && scanner.omittedCount == 501 - LogExcerptLogic.maxCriticalLines, "the rest is counted")
        var big = LogExcerptLogic.CriticalLineScanner()
        for _ in 0..<100 { big.feed(Data(("[RED] " + String(repeating: "x", count: 1000) + "\n").utf8)) }
        big.feed(Data("[dm] FATAL end\n".utf8))
        big.finish()
        fcheck(big.lines.last == "[dm] FATAL end" && big.lines.reduce(0) { $0 + $1.utf8.count + 1 } <= LogExcerptLogic.maxCriticalBytes, "long lines stay within the byte limit, the last one kept")
    }
    let dir = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("HyperCore", isDirectory: true)
    func slice(_ rel: String, _ start: String, _ end: String) -> String {
        let src = (try? String(contentsOf: dir.appendingPathComponent(rel), encoding: .utf8)) ?? ""
        guard let a = src.range(of: start), let b = src.range(of: end, range: a.upperBound..<src.endIndex) else { return "" }
        return String(src[a.lowerBound..<b.lowerBound])
    }
    let sheet = slice("Player/PlayerSheets.swift", "struct PlayerSavesSheet: View {", "// MARK: - Réglages")
    fcheck(sheet.contains("Button { deleteCandidate = s }") && sheet.contains("Supprimer cette copie ?"), "G-2.7: the exported app asks before it deletes a copy")
    fcheck(sheet.contains("await Task.detached(priority: .userInitiated) { work() }.value") && sheet.components(separatedBy: "Saves.restoreChosen(").count == 2
           && sheet.contains("run({ Saves.restoreChosen(snap) })"), "G-2.2: …and works off the main thread")
    let copy = slice("System/LiveSaveCopy.swift", "nonisolated static func snapshot(", "RunJournal.app(")
    fcheck(copy.contains("[SaveVault.deviceSaveDirName] + SaveVault.sizeFileNames"), "C-4.3: a checkpoint made while playing copies the console's save too")
    let close = slice("Engine/Engine.swift", "static func quitGameGracefully()", "private static func endProcess()")
    fcheck(close.contains("probe.wait(timeout: .now() + 1)") && close.contains("else { endProcess(); return }"), "C-3.16: closing the app waits a second at most for the conflict, and only when the sync asks")
    // 120 fps governor, impact estimator, custom profile gating, and SaveVault empty-restore guard
    do {
        let prevTarget = getenv("DM_FPS_TARGET").map { String(cString: $0) }
        let prevLink = getenv("DM_PRESENT_LINK").map { String(cString: $0) }
        let prevHz = DynamicScaleGovernor.testMaxScreenHz
        defer {
            DynamicScaleGovernor.testMaxScreenHz = prevHz
            if let prevTarget { setenv("DM_FPS_TARGET", prevTarget, 1) } else { unsetenv("DM_FPS_TARGET") }
            if let prevLink { setenv("DM_PRESENT_LINK", prevLink, 1) } else { unsetenv("DM_PRESENT_LINK") }
        }
        unsetenv("DM_PRESENT_LINK")
        DynamicScaleGovernor.testMaxScreenHz = 120
        setenv("DM_FPS_TARGET", "120", 1)
        fcheck(DynamicScaleGovernor.wants120Hz(), "120 fps target enables 120 Hz ProMotion policy")
        fcheckEqual(DynamicScaleGovernor.nominalFpsCap(), 120, "120 fps nominal cap reaches 120 Hz")
        let p120 = CustomProfile(name: "120", basePreset: "standard", rows: ["fps": "120"])
        let accepted = ["fps": ["auto", "30", "40", "60", "120"]]
        let downgraded = CustomProfilesStore.applicableRows(
            for: p120, supports40: false, supportsSwitch2: false, supportsUnreal: false, supportsDynRes: false, supports120: false, accepted: accepted
        )
        fcheckEqual(downgraded["fps"], "60", "custom profile 120 fps falls back to 60 on non-120 games")
        let kept120 = CustomProfilesStore.applicableRows(
            for: p120, supports40: false, supportsSwitch2: false, supportsUnreal: false, supportsDynRes: false, supports120: true, accepted: accepted
        )
        fcheckEqual(kept120["fps"], "120", "custom profile 120 fps stays 120 when supported")
        // SaveVault.restore must not return .swapped when neither account nor device save is materialized.
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("ibnx-empty-restore-\(UUID().uuidString)", isDirectory: true)
        defer { try? fm.removeItem(at: root) }
        let store = SaveVault.Store(root: root.appendingPathComponent("vault", isDirectory: true))
        let gameDir = root.appendingPathComponent("game", isDirectory: true)
        let dev = gameDir.appendingPathComponent("save_device", isDirectory: true)
        try? fm.createDirectory(at: dev, withIntermediateDirectories: true)
        try? Data("d".utf8).write(to: dev.appendingPathComponent("d.dat"))
        let snap = try? SaveVault.takeSnapshot(
            live: gameDir.appendingPathComponent("save", isDirectory: true),
            store: store, titleID: "0100152000022000", origin: "manuelle", label: nil, skipIfUnchanged: false, app: nil, deviceLive: dev
        )
        if case .created(let folder, _) = snap {
            let out = SaveVault.restore(
                snapshotDir: store.root.appendingPathComponent(folder, isDirectory: true),
                store: store,
                live: gameDir.appendingPathComponent("save_user2", isDirectory: true),
                stagingParent: gameDir,
                deviceLive: nil
            )
            if case .unreadable = out {
                fcheck(true, "device-only snapshot restored without deviceLive returns unreadable instead of no-op swapped")
            } else {
                fcheck(false, "expected unreadable for no-op restore, got \(out)")
            }
        } else {
            fcheck(false, "failed to create device-only snapshot for empty-restore test")
        }
    }
    // Cross-review polish guards: save-export temp sweep, AppSettings writeLock, Inbox dedup, BG subtitle reset, GameSheet & SettingsView races
    fcheck(TempSweepLogic.isOurs("save-export-12345678"), "TempSweepLogic cleans up abandoned save-export-* staging folders")
    fcheck(slice("Engine/AppSettings.swift", "private static let cacheLock", "private static func fileStamp").contains("writeLock"), "AppSettings.set serializes concurrent writes with writeLock")
    fcheck(slice("System/IncomingFileRouter.swift", "guard openInPlace && !inInbox else {", "if isDumpDir {").contains("waitingInbox.removeAll(where: same)"), "IncomingFileRouter removes promoted Inbox URL from waitingInbox")
    fcheck(slice("System/IncomingFileRouter.swift", "private func offerWaiting()", "func discardInbox()").contains("fileExists(atPath: next.path)"), "IncomingFileRouter skips vanished waitingInbox URLs")
    fcheck(slice("Engine/BackgroundTransfer.swift", "task = continued", "private func tick()").contains("lastSubtitle = \"\""), "BackgroundTransfer resets lastSubtitle when a resubmitted task starts")
    fcheck(slice("Settings/SettingsView.swift", "private var exportsBusy: Bool {", "private static var exportsBusyText").contains("saveBusy"), "SettingsView exportsBusy blocks clearing Exports during an async save/JKSV export")
    let gsReload = slice("Library/GameSheet.swift", "private func reload() {", "nonisolated private static func shaderBytes")
    fcheck(gsReload.contains("snapsGen &+= 1") && gsReload.contains("self.snapsGen == sGen"), "GameSheet reload coordinates snaps updates through snapsGen")
    fcheck(slice("Library/GameSheet.swift", "private var cloudConflictBanner", "private var updateAdviceBanner").contains("cloudProbeGen &+= 1"), "GameSheet bumps cloudProbeGen when resolving an iCloud conflict")
    fcheck(slice("Library/GameSheet.swift", "Button(\"Restaurer\") { confirmNasSave = found }", "Button(\"Ignorer\")").contains("savesActionBusy"), "GameSheet NAS Restore button disables on savesActionBusy")
}

/// Regression tests for Gemini's Campagne 2 Swift fixes.
private func testCampagne2GeminiFixes() {
    let fm = FileManager.default
    // C2-G-4.1: AutoSaveSyncLogic.account(ofFolder:) extracts user 2..8 only strictly after `[<ID>]`
    fcheckEqual(AutoSaveSyncLogic.account(ofFolder: "Hades [0100535012974000]"), 1, "C2-G-4.1: no suffix -> user 1")
    fcheckEqual(AutoSaveSyncLogic.account(ofFolder: "Hades [0100535012974000] (user2)"), 2, "C2-G-4.1: (user2) -> 2")
    fcheckEqual(AutoSaveSyncLogic.account(ofFolder: "Hades [0100535012974000] (user8)"), 8, "C2-G-4.1: (user8) -> 8")
    fcheckEqual(AutoSaveSyncLogic.account(ofFolder: "Hades [0100535012974000] (user1)"), 1, "C2-G-4.1: (user1) -> 1")
    fcheckEqual(AutoSaveSyncLogic.account(ofFolder: "Hades [0100535012974000] (user9)"), 1, "C2-G-4.1: out-of-range (user9) -> 1")
    fcheckEqual(AutoSaveSyncLogic.account(ofFolder: "Hades (user3) [0100535012974000]"), 1, "C2-G-4.1: (user3) before [ID] ignored -> 1")
    fcheckEqual(AutoSaveSyncLogic.account(ofFolder: "Hades [0100535012974000] (user3) copy"), 1, "C2-G-4.1: trailing text after (user3) -> 1")

    // C2-C-3.17: stampKey separates accounts 1..8
    let sk1 = AutoSaveSyncLogic.stampKey(targetId: "nas1", titleID: "0100535012974000", user: 1)
    let sk2 = AutoSaveSyncLogic.stampKey(targetId: "nas1", titleID: "0100535012974000", user: 2)
    fcheck(sk1 != sk2, "C2-C-3.17: stampKey differs between user 1 and user 2")
    fcheckEqual(AutoSaveSyncLogic.stampKey(targetId: "nas1", titleID: "0100535012974000"), sk1, "C2-C-3.17: default user 1 keeps backward-compatible key")

    // C2-G-1.24: profile-packs/<TID>/game.tsv takes precedence ahead of profile-derived, bundle, and profiles-cache
    do {
        let root = fm.temporaryDirectory.appendingPathComponent("ibnx-c2-g124-\(UUID().uuidString)", isDirectory: true)
        defer { try? fm.removeItem(at: root) }
        let tid = "0100AAAA00001000"
        let packDir = root.appendingPathComponent("profile-packs/\(tid)", isDirectory: true)
        let derivedDir = root.appendingPathComponent("profile-derived/\(tid)", isDirectory: true)
        let cacheDir = root.appendingPathComponent("profiles-cache/\(tid)", isDirectory: true)
        try? fm.createDirectory(at: packDir, withIntermediateDirectories: true)
        try? fm.createDirectory(at: derivedDir, withIntermediateDirectories: true)
        try? fm.createDirectory(at: cacheDir, withIntermediateDirectories: true)
        try? "present_interval\tdisplay\nfps_target\t60\n".write(to: packDir.appendingPathComponent("game.tsv"), atomically: true, encoding: .utf8)
        try? "fps_target\t30\n".write(to: derivedDir.appendingPathComponent("game.tsv"), atomically: true, encoding: .utf8)
        try? "fps_target\t30\n".write(to: cacheDir.appendingPathComponent("game.tsv"), atomically: true, encoding: .utf8)
        let text = UnrealGameDetector.gameTsvText(titleID: tid, documentsDir: root, bundleDir: nil)
        fcheck(text?.contains("present_interval\tdisplay") == true, "C2-G-1.24: profile-packs wins ahead of profile-derived")
        fcheckEqual(text.flatMap(UnrealGameDetector.gameTsvFpsTarget), 60, "C2-C-4.4: gameTsvFpsTarget parses positive integer")
        fcheckEqual(UnrealGameDetector.gameTsvFpsTarget("# fps_target\t60\nfps_target\t0\n"), nil, "C2-C-4.4: comments and zero ignored")
    }

    // C2-C-3.20 & C2-C-4.5: PerfImpactEstimator pso_warm_max only when pso_mtl4=="off" (or "0"), and no false ue_tex_pool RAM delta
    do {
        let withMtl4Auto = PerfImpactEstimator.estimate(
            preset: "standard",
            rows: ["pso_warm_max": "3000", "pso_mtl4": "auto"]
        )
        let withMtl4Off = PerfImpactEstimator.estimate(
            preset: "standard",
            rows: ["pso_warm_max": "3000", "pso_mtl4": "off"]
        )
        fcheckEqual(withMtl4Auto.ram.tone, .neutral, "C2-C-3.20: pso_warm_max shows no RAM gain when Metal 4 is auto")
        fcheckEqual(withMtl4Off.ram.tone, .accent, "C2-C-3.20: pso_warm_max shows RAM gain when Metal 4 is off")
        let uePool = PerfImpactEstimator.estimate(
            preset: "standard",
            rows: ["ue_tex_pool": "512"]
        )
        fcheckEqual(uePool.ram.tone, .neutral, "C2-C-4.5: ue_tex_pool no longer claims a false RAM reduction")
    }

    // C2-K.4: settings.tsv alone in an unbuilt folder is treated as a sidecar leftover, not a game card
    fcheck(BuiltStateLogic.isPreparationLeftover(["settings.tsv"]), "C2-K.4: settings.tsv alone is not a standalone unbuilt game card")
    fcheck(BuiltStateLogic.isPreparationLeftover(["settings.tsv", ".DS_Store"]), "C2-K.4: settings.tsv + .DS_Store is not a standalone card")
    fcheck(!BuiltStateLogic.isPreparationLeftover(["settings.tsv", "name.txt"]), "C2-K.4: settings.tsv + name.txt stays a game")
    fcheck(!BuiltStateLogic.isPreparationLeftover(["settings.tsv", "save"]), "C2-K.4: settings.tsv + save stays a game")

    // C2-C-2.11: CertStore.offered returns [] when no store is installed
    fcheckEqual(CertStore.offered { _ in false }, [], "C2-C-2.11: no store found returns empty list instead of dead SideStore button")

    // C2-G-1.17: ModsReportLogic does not count relocatedFiles when kept == 0, still counts setAside
    do {
        let rep = ModsReportLogic.cheats(tsv: "m\ta.txt\tAAAA\trelocated\t0\t3\n")
        fcheckEqual(rep["m"], ModsReportLogic.Cheats(relocatedFiles: 0, setAside: 3), "C2-G-1.17: 0 kept / 3 set_aside shows warning without green relocated badge")
    }

    // C2-G-5.5: AmiiboBridge.readTagAsync reads off main thread and validates size
    do {
        let dir = fm.temporaryDirectory.appendingPathComponent("ibnx-c2-amiibo-\(UUID().uuidString)", isDirectory: true)
        try? fm.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: dir) }
        var good = Data(repeating: 0, count: 540)
        good[0x0C] = 0xF1; good[0x0D] = 0x10; good[0x0E] = 0xFF; good[0x0F] = 0xEE; good[0x5B] = 0x02
        let okURL = dir.appendingPathComponent("ok.bin")
        let badURL = dir.appendingPathComponent("bad.bin")
        try? good.write(to: okURL)
        try? Data(repeating: 1, count: 100).write(to: badURL)
        let sem = DispatchSemaphore(value: 0)
        var okRes: Result<Data, Error>?
        var badRes: Result<Data, Error>?
        Task.detached {
            okRes = await AmiiboBridge.readTagAsync(from: okURL)
            badRes = await AmiiboBridge.readTagAsync(from: badURL)
            sem.signal()
        }
        _ = sem.wait(timeout: .now() + 5)
        if case .success(let d) = okRes {
            fcheckEqual(d.count, 540, "C2-G-5.5: readTagAsync reads valid tag bytes")
        } else {
            fcheck(false, "C2-G-5.5: expected readTagAsync success on valid tag")
        }
        if case .failure = badRes {
            fcheck(true, "C2-G-5.5: readTagAsync rejects out-of-range size")
        } else {
            fcheck(false, "C2-G-5.5: expected readTagAsync failure on 100-byte file")
        }
    }

    // Source contracts for SwiftUI / app-side C2 Gemini fixes
    let here = URL(fileURLWithPath: #filePath)
    let dir = here.deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("HyperCore", isDirectory: true)
    func readSrc(_ rel: String) -> String {
        (try? String(contentsOf: dir.appendingPathComponent(rel), encoding: .utf8)) ?? ""
    }
    let sh = readSrc("Settings/SettingsHome.swift")
    fcheck(sh.contains("Storage.totalBuildsBytes(docs: docs)"), "C2-C-3.33: SettingsHome uses Storage.totalBuildsBytes")
    fcheck(!sh.contains("shaderPull") && !sh.contains("Shaders hybrides Metal 4 (_bp)"), "C2-C-3.15: obsolete shader_pull row removed")
    fcheck(sh.contains("reloadGen &+= 1") && sh.contains("if isActive { reload() }"), "C2-C-2.24: SettingsHome gates reload by isActive and reloadGen")
    fcheck(sh.contains("if let n = s.notice, !n.isEmpty"), "C2-C-2.23: SourcesPage displays per-source notice")
    let src = readSrc("Engine/Sources.swift")
    fcheck(src.contains("var notice: String?") && src.contains("skippedDuplicates"), "C2-C-2.23: Sources tracks SFTP duplicate filenames and per-source notice")
    let rc = readSrc("Engine/RemoteCovers.swift")
    fcheck(rc.contains("profile-packs/\\(id)/game.tsv") && rc.contains("ticketV2") && rc.contains("prev.status == \"icon\" || prev.status == \"none\""),
           "C2-G-1.24/K.1/C-1.18/G-1.8: RemoteCovers checks profile-packs, preserves prior outcomes, and re-probes legacy ticket rows")
    let qa = readSrc("Engine/QualityAdvisor.swift")
    fcheck(qa.contains("allows40Advice") && qa.contains("allowsGeneric40") && !qa.contains("PerfMeter.shared.p95"),
           "C2-C-2.22/4.4: QualityAdvisor uses full session p95 and checks fps_target <= 40 for generic 40")
    let ifr = readSrc("System/IncomingFileRouter.swift")
    fcheck(ifr.contains("private static let ioLock = NSLock()") && ifr.contains("prodKeysStamp") && ifr.contains("forgetAsked") && ifr.contains("LongJob(\"import-normalize\")"),
           "C2-G-1.25/C-1.7/K.2/G-2.6: ExternalLibrary locked, asked keyed by prod.keys stamp, LongJob on staging")
    fcheck(ifr.contains("Fichier non pris en charge"), "C2-C-1.12: unknown incoming file shows user message")
    let pp = readSrc("System/PickerPresenter.swift")
    fcheck(pp.contains(".shaders.tar") && pp.contains("IncomingFileRouter.shared.handle"), "C2-C-1.6: copy-mode picker routes .shaders.tar to shader pack import")
    let gf = readSrc("System/GamesFolder.swift")
    fcheck(gf.contains("adoptRootXcz") && gf.contains("hasSuffix(\"-Inbox\")") && gf.contains("LongJob(\"games-prepare\")"),
           "C2-G-1.27a/2.2/2.6: GamesFolder adopts root .xcz, sweeps tmp/*-Inbox, and wraps prepareNext in LongJob")
    let dlc = readSrc("Library/DLCSheet.swift")
    fcheck(dlc.contains("case .directArchive:") && dlc.contains("DMROMFS2") && dlc.contains("LongJob(\"dlc-import\")"),
           "C2-G-2.13/2.6: DLCSheet rejects DMROMFS2 images and wraps copies in LongJob")
    fcheck(readSrc("Library/AirStatusCard.swift").contains("locale: .current"), "C2-C-1.15: AirStatusCard formats percentage with current locale")
    fcheck(readSrc("Pad/PadShell.swift").contains("\\.padLibraryActive, tab == .library") && readSrc("Pad/PadLibrary.swift").contains(".disabled(!padLibraryActive"),
           "C2-G-2.5: PadLibrary keyboard shortcuts disabled when tab inactive or modal open")
    fcheck(readSrc("Library/ConsoleLandscapeLibraryView.swift").contains("AppActions.keysAreFree, shelf.preparing == nil"),
           "C2-G-2.7: ConsoleLandscapeLibraryView checks AppActions.keysAreFree && shelf.preparing == nil on gamepad press")
    let ppc = readSrc("Settings/ProfilePacksCard.swift")
    fcheck(ppc.contains("maxPackBytes: Int64 = 64 << 20") && ppc.contains("retryAfterAddKey"),
           "C2-G-3.1/5.2: ProfilePacksCard enforces 64 MiB before copy and uses retryAfterAddKey only from onAddKey")
    let tle = readSrc("Library/TouchLayoutEditor.swift")
    fcheck(tle.contains("canHide: Bool") && tle.contains("if canHide"), "C2-G-5.4: TouchLayoutEditor hides collapse button when not fullscreen")
    let st = readSrc("System/Storage.swift")
    fcheck(st.contains("nonisolated static func buildBytes(") && st.contains("nonisolated static func totalBuildsBytes(") && st.contains("exclusiveEntrySize(") && st.contains("clearExtractOutcome("),
           "C2-C-1.10/2.17/3.33: Storage exposes unified buildBytes/totalBuildsBytes and exclusive/unshared accounting")
}
