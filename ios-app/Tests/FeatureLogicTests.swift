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
    testDiskRoom()
    testPipelinePrebuild()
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
    testBugSearchFixes()
    testSecondBugSearchFixes()
    testOneFreeSpaceFigure()
    testNightSearchFixes()
    testReviewFixesOfTheScreens()
    testReviewFixesOfSavesAndImports()
    testShelfRowsCoversAndPausedQuestion()
    testShelfWiring()
    testImportsExportsAndAuto()
    testExportedFilesAndAccountRow()
    testPausedBuildsAndLibrary()
    testSavesReviewLeftovers()
    testCampagne2GeminiFixes()
    testWave1LotB2Fixes()
    testWave1LotB3Fixes()
    testWave1LotB4Fixes()
    testWave2LotB5Fixes()
    testWave2LotB6Fixes()
    testWave2LotB7Fixes()
    testWave2LotB8Fixes()
    testWave3Reprises()
    testWave3LotB9Fixes()
    testWave3LotB10Fixes()
    testWave3LotB11Fixes()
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
    fcheck(UnrealGameDetector.scaleIsIgnored(honoured: false, scale: 0.59), "3D size: a MetalFX mode on a game that keeps its size is told")
    fcheck(!UnrealGameDetector.scaleIsIgnored(honoured: true, scale: 0.59), "3D size: nothing to tell where the build takes it")
    fcheck(!UnrealGameDetector.scaleIsIgnored(honoured: nil, scale: 0.59), "3D size: nothing is known before the build")
    fcheck(!UnrealGameDetector.scaleIsIgnored(honoured: false, scale: nil) && !UnrealGameDetector.scaleIsIgnored(honoured: false, scale: 1), "3D size: nothing asked, nothing to tell")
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

    // Multi-launch gameapp.guest.log excerpt: keeps the last 2 launches instead of letting an old boot fill the head.
    do {
        typealias L = LogExcerptLogic
        // Pure budget split: 3 boots -> drops boot 0, allocates 1/3 + 2/3 across boots 1 and 2 when both are large.
        let s1 = L.sessionRanges(bannerOffsets: [0, 500_000, 1_500_000], size: 3_000_000, budget: 300_000)
        fcheckEqual(s1.omittedPrefixBytes, 500_000, "omits older launch before last 2")
        fcheckEqual(s1.runs, [
            L.RunBudget(range: 500_000..<1_500_000, budget: 100_000),
            L.RunBudget(range: 1_500_000..<3_000_000, budget: 200_000),
        ], "splits budget 1/3 prev + 2/3 latest when both exceed their share")

        // Unused share from a short previous launch is handed to the latest launch.
        let s2 = L.sessionRanges(bannerOffsets: [0, 400_000, 420_000], size: 1_000_000, budget: 300_000)
        fcheckEqual(s2.runs, [
            L.RunBudget(range: 400_000..<420_000, budget: 20_000),
            L.RunBudget(range: 420_000..<1_000_000, budget: 280_000),
        ], "short prev launch fits whole and hands leftover budget to latest")

        // Unused share from a short latest launch is handed to the previous launch.
        let s3 = L.sessionRanges(bannerOffsets: [0, 400_000, 950_000], size: 1_000_000, budget: 300_000)
        fcheckEqual(s3.runs, [
            L.RunBudget(range: 400_000..<950_000, budget: 250_000),
            L.RunBudget(range: 950_000..<1_000_000, budget: 50_000),
        ], "short latest launch fits whole and hands leftover budget to prev")

        // End-to-end file excerpt: Witcher 3 (old) + MKW (prev, >64 KB so banner crosses chunk boundary) + Odyssey (latest)
        let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("guest-excerpt-\(UUID().uuidString).log")
        defer { try? FileManager.default.removeItem(at: tmp) }
        // Pad old run so the 2nd banner straddles a 64 KB chunk boundary (65536 - 8).
        let oldHead = "==== guest output, pid 8662 ====\n[dm] game profile: The Witcher 3\n"
        let padLine = String(repeating: "w", count: 99) + "\n"
        var oldRun = oldHead
        while oldRun.utf8.count + padLine.utf8.count < 65_528 { oldRun += padLine }
        let rem = 65_528 - oldRun.utf8.count
        if rem > 1 { oldRun += String(repeating: "x", count: rem - 1) + "\n" }
        let mkwBody = String(repeating: "[dm] mkw frame line padding 0123456789\n", count: 600)
        let mkwRun = "==== guest output, pid 11476 ====\n[dm] game profile: Mario Kart World\n"
            + mkwBody + "[dm] [RED] mkw critical middle event\n" + mkwBody + "[dm] mkw clean teardown\n"
        let smoBody = String(repeating: "[dm] smo frame line padding 0123456789\n", count: 800)
        let smoRun = "==== guest output, pid 11524 ====\n[dm] game profile: Super Mario Odyssey\n"
            + smoBody + "[dm] [RED] smo critical middle event\n" + smoBody + "[dm] smo clean teardown\n"
        let full = oldRun + mkwRun + smoRun
        try! Data(full.utf8).write(to: tmp)

        let excerptData = L.excerptFile(at: tmp, budget: 12_000, sessionBanner: L.guestRunBanner)!
        let excerpt = String(decoding: excerptData, as: UTF8.self)
        fcheck(excerpt.contains("earlier session(s) omitted before the last 2 launch(es)"), "omitted prefix marker present")
        fcheck(!excerpt.contains("The Witcher 3"), "old Witcher 3 boot is omitted instead of occupying head")
        fcheck(excerpt.contains("Mario Kart World"), "previous launch (MKW) boot head kept")
        fcheck(excerpt.contains("mkw critical middle event"), "previous launch (MKW) critical middle line kept")
        fcheck(excerpt.contains("mkw clean teardown"), "previous launch (MKW) tail kept")
        fcheck(excerpt.contains("Super Mario Odyssey"), "latest launch (Odyssey) boot head kept")
        fcheck(excerpt.contains("smo critical middle event"), "latest launch (Odyssey) critical middle line kept")
        fcheck(excerpt.contains("smo clean teardown"), "latest launch (Odyssey) tail kept")

        // File without session banners still falls back to head + tail from offset 0.
        let plainTmp = FileManager.default.temporaryDirectory.appendingPathComponent("plain-excerpt-\(UUID().uuidString).log")
        defer { try? FileManager.default.removeItem(at: plainTmp) }
        let plain = "plain boot header\n" + String(repeating: "plain middle line 1234567890\n", count: 500) + "plain end\n"
        try! Data(plain.utf8).write(to: plainTmp)
        let plainOut = String(decoding: L.excerptFile(at: plainTmp, budget: 2_000, sessionBanner: L.guestRunBanner)!, as: UTF8.self)
        fcheck(plainOut.hasPrefix("plain boot header\n") && plainOut.hasSuffix("plain end\n"), "no-banner log keeps head and tail")
    }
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

    // Prefs JSON round-trip
    let prefs = AccessibilityLogic.Prefs(oneHandedMode: .rightHand, holdToToggle: [.l1, .r2], reduceOverlayMotion: true)
    if let data = prefs.encode(), let decoded = AccessibilityLogic.Prefs.decode(data) {
        fcheckEqual(decoded, prefs, "AccessibilityLogic.Prefs round-trips through JSON")
    } else {
        fcheck(false, "AccessibilityLogic.Prefs encode/decode succeeded")
    }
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

    // The shaders Metal refused on this device: the engine's list, one key a line, a line cut short left out
    fcheckEqual(AirReportLogic.refusedRow("00000000000000B2\n00000000000000a1\n00000000000000b2\n0123\n"),
                AirReportLogic.AirFallbackRow(kind: "device", reason: "metal:refused", count: 2, exampleKey: "00000000000000a1"), "refused shaders counted once each")
    fcheckEqual(AirReportLogic.refusedRow("\n"), nil, "no refused shader, no row")
    fcheckEqual(AirReportLogic.refusedListName(compilerFP: "5eaa59834b0695a1"), "air_refused-5eaa59834b0695a1.txt", "the list of the pack's AIR compiler")
    fcheckEqual(AirReportLogic.refusedListName(compilerFP: nil), nil, "a pack that names no compiler has no list")
    fcheckEqual(AirReportLogic.refusedListName(compilerFP: " -"), nil, "nor one with an empty name")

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

        // FlareStore XML manifest safety: `&` and `< > # %` sanitized in default/resolved export name & companion folder
        fcheck(L.hasInstallerUnsafeChars("Astérix & Obélix - Mission Babylone"), "detects & as installer-unsafe")
        fcheck(!L.hasInstallerUnsafeChars("Astérix et Obélix - Mission Babylone"), "clean name is installer-safe")
        fcheckEqual(L.defaultExportName("Astérix & Obélix - Mission Babylone", conjunction: "et"),
                    "Astérix et Obélix - Mission Babylone", "replaces & with localized conjunction")
        fcheckEqual(L.defaultExportName("A&B <C> #1 100%", conjunction: "and"),
                    "A and B C 1 100", "replaces compact & and strips XML/URL-unsafe chars")
        fcheckEqual(L.resolvedExportName(custom: "  Mon Astérix & Co  ", gameName: "Astérix & Obélix", conjunction: "et"),
                    "Mon Astérix et Co", "sanitizes custom name too")
        fcheckEqual(L.resolvedExportName(custom: "   ", gameName: "Astérix & Obélix", conjunction: "et"),
                    "Astérix et Obélix", "blank custom name falls back to sanitized game name")
        fcheck(!L.folderName(name: "Astérix & Obélix #1%", titleId: "01008590226EE000").contains("&"),
               "companion folder name strips &")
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
    fcheck(boot.contains("titleID: lastRunGameID)"), "C-3.15 / C-3.16: the boot applies this game's own iCloud choice")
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
    fcheck(sheet.contains("Button { deleteCandidate = s }") && sheet.contains("SaveProfilesLogic.deleteQuestion(profile: deleteCandidate?.profileName"), "G-2.7: the exported app asks before it deletes a copy")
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

/// What the night of 26/12/2026 corrected in files the tests do not compile.
private func testNightSearchFixes() {
    let dir = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("HyperCore", isDirectory: true)
    func src(_ rel: String) -> String { (try? String(contentsOf: dir.appendingPathComponent(rel), encoding: .utf8)) ?? "" }
    fcheck(src("Library/Shelf.swift").contains("!startingPlay && FlagDoctor.shared.playAsked()"), "a second tap while a test starts does not withdraw it")
    let storage = src("System/Storage.swift")
    fcheck(storage.contains("bytes: extractUnshared,") && storage.contains("trashAndRemove(Engine.documents.appendingPathComponent(\"extract\"), bytes: bytes)"),
           "what the kept build shares with extract/ is taken off once, not twice: « Libéré » said 0 octet")
    fcheck(src("Settings/SettingsView.swift").contains("if saveUser == 1 { SaveSyncCheck.shared.clear(titleID: saveID) }"), "an import into account 2 keeps the NAS notice of account 1's save")
    fcheck(src("External/GameScreen.swift").contains("$0.extendedGamepad != nil || $0.productCategory.hasPrefix(\"Nintendo Switch Joy-Con (\")"), "a lone Joy-Con puts the TV cover on the phone too")
    fcheck(src("Player/PlayerSheets.swift").contains("AccessibilityCard()"), "C04-2: exported app exposes AccessibilityCard in PlayerSettingsSheet")
    // C04-1: render_scale / MetalFX gains apply only when the game honours render scale
    let stdImpact = PerfImpactEstimator.estimate(preset: "standard", rows: [:], honoursRenderScale: false)
    let mfxNoScale = PerfImpactEstimator.estimate(preset: "standard", rows: ["upscaler": "metalfx_performance", "render_scale": "0.5"], honoursRenderScale: false)
    fcheck(mfxNoScale == stdImpact, "C04-1: MetalFX/render_scale claims no FPS/heat/RAM gain when honoursRenderScale is false")
    let mfxWithScale = PerfImpactEstimator.estimate(preset: "standard", rows: ["upscaler": "metalfx_performance"], honoursRenderScale: true)
    fcheck(mfxWithScale.fps.label != stdImpact.fps.label && mfxWithScale.heat.label != stdImpact.heat.label, "C04-1: MetalFX still credits gains when honoursRenderScale is true")
    let cap30NoScale = PerfImpactEstimator.estimate(preset: "standard", rows: ["fps": "30", "upscaler": "metalfx_performance"], honoursRenderScale: false)
    fcheck(cap30NoScale.heat.label != stdImpact.heat.label && cap30NoScale.fps.label == stdImpact.fps.label, "C04-1: 30 fps cap still lowers heat without claiming MetalFX FPS gain")
    let qaSrc = src("Engine/QualityAdvisor.swift")
    fcheck(qaSrc.contains("GameSettingsFile.honoursRenderScale(gameID) == true") && qaSrc.contains("Limiter ce jeu à 30 images par seconde."),
           "C04-1: QualityAdvisor checks honoursRenderScale before suggesting MetalFX Performance")
    fcheck(src("Library/GameSheet.swift").contains("honoursRenderScale: perfSupports?.id == id"),
           "C04-1: GameSheet passes honoursRenderScale to PerfImpactEstimator")
}

/// Réglages said 25,14 Go free and Stockage 36,27 Go five seconds later (29/12/2026): each screen kept the figure it had measured at its own moment,
/// while the disk moved.  One figure, `LibraryStore.freeBytes`, that whoever measures publishes; and the reload it triggers does not measure.
private func testOneFreeSpaceFigure() {
    let dir = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("HyperCore", isDirectory: true)
    func src(_ rel: String) -> String { (try? String(contentsOf: dir.appendingPathComponent(rel), encoding: .utf8)) ?? "" }
    let settings = src("Settings/SettingsHome.swift"), storage = src("Settings/ObsidianStorageView.swift"), store = src("Engine/LibraryStore.swift")

    fcheck(!settings.contains("Engine.freeBytes") && !settings.contains("storage.free"), "Réglages keeps no figure of its own, card and legend")
    fcheck(!storage.contains("Engine.freeBytes") && !storage.contains("@State private var freeBytes") && storage.contains("library.freeBytes"),
           "nor does Stockage")
    fcheck(settings.contains("library.measureFreeBytes()") && storage.contains("library.measureFreeBytes()"), "what they measure, every screen gets")
    fcheck(store.contains("func measureFreeBytes()") && store.contains("Task.detached(priority: .userInitiated) { [weak self] in\n            let free = Engine.freeBytes"),
           "measured off the main thread")
    fcheckEqual(store.components(separatedBy: "freeStamp == stamp").count - 1, 2, "an older figure that lands late, a scan's too, does not come back")
    // one walk of the folders per opening: the figure Réglages has just measured does not set off a second one (no loop either)
    fcheck(!settings.contains(".onChange(of: library.freeBytes)"), "a published figure does not walk the folders again")
    // the card still follows an import, a delete or any `library.refresh()`, without measuring again
    fcheck(settings.contains(".onChange(of: library.refreshCount) { _, _ in if isActive { reload(measureFree: false) } }"), "a refreshed library does")
    fcheck(store.components(separatedBy: "self.refreshCount &+= 1").count == 2
               && store.contains("self.externals = scannedExternals\n                self.hasLoaded = true\n                self.refreshCount &+= 1"),
           "moved by a refresh that lands, after its lists, and by nothing else")
    fcheck(settings.contains("if measureFree { library.measureFreeBytes() }")
               && settings.components(separatedBy: "library.measureFreeBytes()").count == 2, "and that is the only place Réglages asks")

    // « Vider les exports » names what the delete gives back (the exclusive bytes, as Stockage), measured off the main thread
    let advanced = src("Settings/SettingsView.swift")
    fcheck(advanced.contains("await Task.detached(priority: .userInitiated) { Storage.exclusiveExportsBytes() }.value"),
           "the confirmation announces the exclusive bytes")
    fcheck(!advanced.contains("Storage.size(of: Saves.exportsDir)"), "not the hard-linked ones too")
}

/// What the second search for bugs found (24/12/2026), each with the case that failed.
private func testSecondBugSearchFixes() {
    let here = URL(fileURLWithPath: #filePath)
    let dir = here.deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("HyperCore", isDirectory: true)
    func src(_ rel: String) -> String { (try? String(contentsOf: dir.appendingPathComponent(rel), encoding: .utf8)) ?? "" }

    // « Réassembler tous les jeux » leaves a game whose shaders are of another version alone: put on this app's engine, it would not start any more
    typealias Batch = BatchReassemblePlanner
    fcheck(Batch.otherChainOnly(names: ["b-aaaa.img", "pso.bin"], chain: "bbbb"), "a library of another version only")
    fcheck(Batch.otherChainOnly(names: ["b-aaaa"], chain: "bbbb"), "the same, in a folder")
    fcheck(!Batch.otherChainOnly(names: ["b-aaaa.img", "b-bbbb.img"], chain: "bbbb"), "this version's is there")
    fcheck(!Batch.otherChainOnly(names: ["b-bbbb.img.part"], chain: "bbbb") && !Batch.otherChainOnly(names: [], chain: "bbbb"), "no library: nothing to say")
    fcheck(!Batch.otherChainOnly(names: ["b-aaaa.img"], chain: ""), "nor of an unknown version")
    fcheck(src("Settings/EngineHostCard.swift").contains("built: $0.built && !otherChain.contains("), "the card leaves them out")
    let check = src("Engine/FrameworkCheck.swift")
    fcheck(check.contains("[\"adhoc-export\", \"adhoc-relaxed:jit\"].contains(") && src("Engine/ChainRunner.swift").contains("FrameworkCheck.removingAdHocSignature(stamp), updated != stamp"),
           "a game built under JIT, then signed, is one the player signed")
    fcheck(StorageLeftoverLogic.documentsStaging.contains(".resign"), "what a stopped « Re-signer le jeu » left goes with « Optimiser le stockage »")

    // a file picked inside the app's own folder
    for path in ["games/a.zip", "Games/dump", "a.xci", "imports/a.NSP", "a.nup"] { fcheck(PickedFileLogic.isAdopted(relativePath: path, isFolder: false), "\(path) is in the library already") }
    fcheck(PickedFileLogic.isAdopted(relativePath: "dump", isFolder: true), "and a dump folder at the top")
    for path in ["a.zip", "imports/a.rar", "Jeux/a.nsp", "games/lot/a.nsp"] { fcheck(!PickedFileLogic.isAdopted(relativePath: path, isFolder: false), "\(path) is taken in, not passed over") }
    fcheck(src("System/PickerPresenter.swift").contains("TemporaryImportCleanup.discard("), "a file no game reads is refused aloud and its copy goes")

    // « Ajouter un fichier de jeu » where the picker copies the whole game: the welcome screen and ⌘I ask first, as the « + » menus do
    let root = src("App/RootView.swift")
    fcheck(root.contains("if ImportMode.copyOnly { adding = .copyChoice } else { Self.pickFile(library: library) }"), "an install that opens nothing in place asks first")
    fcheck(root.contains("case .addFile:\n                guard !chain.running else { return }\n                shelf.addFile(library: library)") && root.contains("Button { shelf.addFile(library: library) }")
               && ["App/RootView.swift", "Library/LibraryView.swift", "Build/BuildView.swift"].map { src($0).components(separatedBy: "PickerPresenter.shared.present").count - 1 } == [1, 0, 0],
           "and nothing opens that picker beside it")

    // « Pause » while the pause iOS had asked for was still ending
    var bg = BackgroundBuildState()
    func iosPause() { _ = bg.beginForBuild(); _ = bg.backgroundAssertionExpired(inForeground: false, stopAlreadyRequested: false) }
    iosPause()
    fcheckEqual(bg.cameBack(), .deferResumeUntilEnd, "back in the app, a build iOS paused goes on once its pause is over")
    iosPause(); bg.playerStopped()
    fcheckEqual(bg.cameBack(), .none, "a build the player paused does not start again by itself")
    fcheck(src("Engine/ChainRunner.swift").contains("BackgroundBuild.shared.playerStopped()"), "and the pause says it")

    // the queue
    let queue = src("Engine/BuildQueue.swift")
    fcheck(queue.contains("line.hasPrefix(\"# autostart \")") && !queue.contains("line.hasPrefix(\"#\")"), "a game whose file name starts with « # » stays in the queue")
    fcheck(queue.contains("items[idx].state == .failed || items[idx].state == .paused"), "« Construire » takes a paused game too")
    fcheck(queue.contains("HeatGate.shared.forget(id)"), "a stopped queue does not start when the phone has cooled down")
    let screen = src("Build/BuildScreen.swift"), heat = src("Engine/Heat.swift")
    fcheck(screen.contains(".modifier(HeatAlert(inCover: true))") && screen.contains("coverUp = false") && heat.contains("gate.ask != nil && gate.coverUp == inCover"),
           "« Reprendre » on a hot phone asks over the build screen, once")
    fcheck(src("System/ResumeBuild.swift").contains("resumeIfPaused("), "« Reprendre » after iOS ended the app puts the queue's line right")

    // an update the game's own file holds
    typealias Sel = UpdateSelectionLogic
    func file(_ name: String, _ version: UInt32?) -> Sel.Candidate { .init(path: "/g/" + name, name: name, metaVersion: version, size: 1, modifiedAt: nil) }
    let whole = file("Game.xci", 0x60000), old = file("Game [0100ABCD00000800][v131072].nsp", 0x20000), new = file("Game [0100ABCD00000800][v524288].nsp", 0x80000)
    fcheckEqual(Sel.withEmbedded(separate: old, container: whole), whole, "the file's own update is newer than the one beside it")
    fcheckEqual(Sel.withEmbedded(separate: new, container: whole), new, "the newest wins")
    fcheckEqual(Sel.withEmbedded(separate: old, container: nil), old, "the file holds none")
    fcheckEqual(Sel.withEmbedded(separate: nil, container: whole), nil, "no separate update: the build finds the file's by itself, as before")
    let unknown = file("Update.nsp", nil)
    fcheckEqual(Sel.withEmbedded(separate: unknown, container: whole), unknown, "an update of unknown version, which the player added, is used")
    let stamp = Sel.BuiltUpdateStamp.encode(whole)
    fcheck(!Sel.BuiltUpdateStamp.needsRebuild(stampText: stamp, stampModifiedAt: Date(), currentUpdate: old), "built with the newer one: the older file beside it is no update")
    fcheck(Sel.BuiltUpdateStamp.needsRebuild(stampText: stamp, stampModifiedAt: Date(), currentUpdate: new), "a newer one is")

    // « Accessibilité »: the choices reach the engine
    typealias Acc = AccessibilityLogic
    func env(_ p: Acc.Prefs) -> [String] { Acc.engineEnv(p).map { "\($0.0)=\($0.1)" } }
    fcheckEqual(env(.init()), [], "nothing chosen: nothing is said")
    fcheckEqual(env(.init(oneHandedMode: .leftHand)), ["DM_PAD_ONE_HAND=left"], "left hand")
    fcheckEqual(env(.init(oneHandedMode: .rightHand, holdToToggle: [.a, .l1])), ["DM_PAD_ONE_HAND=right", "DM_PAD_HOLD_TOGGLE=A,L"], "right hand, two buttons kept")
    fcheckEqual(env(.init(holdToToggle: [.r2, .l2, .r1, .x])), ["DM_PAD_HOLD_TOGGLE=R,X,ZL,ZR"], "the engine's names")
    fcheckEqual(env(.init(oneHandedMode: .leftHand, holdToToggle: [.l2])), ["DM_PAD_ONE_HAND=left", "DM_PAD_HOLD_TOGGLE=R"], "a moved button is kept by what it sends")
    fcheck(src("Engine/ChainRunner.swift").contains("AccessibilityLogic.engineEnv(AccessibilityCard.loadPrefs())"), "at a game's launch")

    // the rest: said, or put back
    fcheck(src("Settings/SFTPSetup.swift").contains("ne s'ouvre pas : il a peut-être été renommé"), "a renamed folder of the NAS is not a failed connection")
    fcheck(src("Library/ModsSheet.swift").contains("codeLocked"), "an exported game's code patches are not offered as if they could change")
    fcheck(src("Build/PlayerView.swift").contains("OverlayGamepadMonitor.released") && src("Library/ConsoleLandscapeLibraryView.swift").contains("OverlayGamepadMonitor.released"),
           "the controller drives the library again after a game")
    let export = src("System/IPAExport.swift")
    fcheck(export.contains("if !ShaderPackTransfer.hasRoomToExport(") && export.contains("written.contains(where: { before.contains("), "a canceled export leaves the one before it")
    fcheck(src("Engine/BootRefill.swift").contains("ibuilder_prepare_source("), "a compressed shader is unpacked before the next launch prepares it")
}

/// The bug search of 24 December: copies dated while the device's clock was ahead, a restored save against iCloud, the packs' two other options, a game known only by what was added to it, the
/// game file a built game reads.
private func testBugSearchFixes() {
    let fm = FileManager.default
    let here = URL(fileURLWithPath: #filePath)
    let dir = here.deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("HyperCore", isDirectory: true)
    func src(_ rel: String) -> String { (try? String(contentsOf: dir.appendingPathComponent(rel), encoding: .utf8)) ?? "" }
    let now = Date(timeIntervalSince1970: 1_790_000_000)
    let ahead = now.addingTimeInterval(30 * 86_400), before = now.addingTimeInterval(-600)

    // the copy just made is the profile's state, whatever the dates say
    let items = [SaveProfilesLogic.Item(folder: "ahead", date: ahead, origin: "profil", label: "Île", pinned: true),
                 .init(folder: "made", date: now, origin: "profil", label: "île", pinned: true)]
    fcheckEqual(SaveProfilesLogic.superseded(items, name: "Île", keeping: "made"), ["ahead"], "the state just saved stays the profile's, the one dated ahead goes")
    fcheckEqual(SaveProfilesLogic.superseded(items, name: "Île", keeping: "gone"), ["made"], "a copy that is not there keeps the rule by date")
    fcheckEqual(SaveProfilesLogic.superseded(items, name: "Île"), ["made"], "without it, the newest date")
    // the copy that goes to the NAS
    fcheckEqual(SaveVault.newestIndex([ahead, now, before], now: now), 1, "a copy dated ahead is not the newest")
    fcheckEqual(SaveVault.newestIndex([now.addingTimeInterval(60), before], now: now), 0, "a minute ahead is a clock that was set, not a wrong date")
    fcheckEqual(SaveVault.newestIndex([ahead], now: now), 0, "all of them ahead: the first")
    fcheckEqual(SaveVault.newestIndex([], now: now), nil, "no copy")
    fcheck(AutoSaveSyncLogic.needsSync(titleID: "01001234", latestSnapDate: now, lastSyncedStamp: ahead.timeIntervalSince1970, now: now), "a stamp in the future holds nothing back")
    fcheck(!AutoSaveSyncLogic.needsSync(titleID: "01001234", latestSnapDate: ahead, lastSyncedStamp: ahead.timeIntervalSince1970, now: now), "the copy that was sent is not sent again")
    fcheck(!AutoSaveSyncLogic.needsSync(titleID: "01001234", latestSnapDate: before, lastSyncedStamp: now.timeIntervalSince1970, now: now), "an older copy stays unsent")

    // a snapshot made after one dated ahead is compared with the newest real one, and a restored save is dated from now
    do {
        let root = fm.temporaryDirectory.appendingPathComponent("feature-clock-\(UUID().uuidString)", isDirectory: true)
        defer { try? fm.removeItem(at: root) }
        let store = SaveVault.Store(root: root.appendingPathComponent("vault", isDirectory: true))
        let gameDir = root.appendingPathComponent("game", isDirectory: true), live = gameDir.appendingPathComponent("save", isDirectory: true)
        try? fm.createDirectory(at: live, withIntermediateDirectories: true)
        let a = live.appendingPathComponent("a.dat"), b = live.appendingPathComponent("b.dat")
        func write(_ text: String, _ at: Date) {
            try? Data(text.utf8).write(to: a); try? Data("b".utf8).write(to: b)
            try? fm.setAttributes([.modificationDate: at], ofItemAtPath: a.path)
            try? fm.setAttributes([.modificationDate: at.addingTimeInterval(-100)], ofItemAtPath: b.path)
        }
        func take(_ at: Date) -> SaveVault.TakeResult? {
            try? SaveVault.takeSnapshot(live: live, store: store, titleID: "0100152000022000", origin: "auto", label: nil, skipIfUnchanged: true, now: at, app: "test")
        }
        write("v1", before.addingTimeInterval(-86_400)); _ = take(ahead)
        write("v2", before)
        guard case .created(let second, _)? = take(now) else { fcheck(false, "clock: the second copy is made"); return }
        if case .unchanged(let f)? = take(now.addingTimeInterval(1)) { fcheckEqual(f, second, "the same save again is no new copy") } else { fcheck(false, "clock: nothing changed since the last copy") }
        let started = Date()
        let out = SaveVault.restore(snapshotDir: store.root.appendingPathComponent(second, isDirectory: true), store: store, live: live, stagingParent: gameDir)
        fcheckEqual(out, .swap(.swapped), "clock: restored")
        func date(_ u: URL) -> Date { ((try? fm.attributesOfItem(atPath: u.path))?[.modificationDate] as? Date) ?? .distantPast }
        fcheckEqual((try? String(contentsOf: a, encoding: .utf8)) ?? "", "v2", "the restored bytes")
        fcheck(date(a) >= started.addingTimeInterval(-2), "a restored save is the newer one for the iCloud sync")
        fcheck(abs(date(a).timeIntervalSince(date(b)) - 100) < 2, "its files keep their order")
    }

    // the two other options of a library
    fcheckEqual(ShaderPackSyncLogic.optionSettings["xlate_optimized"], "xlate_optimized", "the optimized translator is compared before a fetch")
    fcheckEqual(ShaderPackSyncLogic.optionSettings["shader_carve"], "shader_carve", "and the wide shader search")

    // what the player added to a game that is not built is not a game
    fcheck(BuiltStateLogic.holdsOnlyCompanions(["cover.jpg"]), "a cover alone is no game")
    fcheck(BuiltStateLogic.holdsOnlyCompanions(["dlc.list", "mods", "hyperflags.tsv", "settings.tsv", ".DS_Store"]), "nor a DLC list, mods and options")
    fcheck(BuiltStateLogic.holdsOnlyCompanions([]), "nor an empty folder (the cover was removed)")
    fcheck(!BuiltStateLogic.holdsOnlyCompanions(["cover.jpg", "save"]), "a save makes it one")
    fcheck(!BuiltStateLogic.holdsOnlyCompanions(["cover.jpg", "name.txt"]) && !BuiltStateLogic.holdsOnlyCompanions(["source.txt"]), "and a build's own files")
    let shelf = src("Library/Shelf.swift")
    fcheck(shelf.contains("if g.companionsOnly, entry == nil, inPlace == nil") && shelf.contains("chosenCovers[$0]"), "its line in the source shows, with the cover the player chose")
    fcheck(src("Engine/LibraryStore.swift").contains("companionsOnly = BuiltStateLogic.holdsOnlyCompanions(entries)"), "the scan says it")

    // a game page opened before a build acts on what the game is now; its place in the queue goes with it
    for f in ["App/RootView.swift", "Pad/PadShell.swift"] { fcheck(src(f).contains("GameSheet(item: shelf.current(item, in: shelf.items("), "\(f): the page follows its game") }
    fcheck(shelf.contains("queue: BuildQueue) {\n        let item = current(item)") && shelf.contains("queue.remove(file)"), "a delete takes the game as it is now, and its queue entry")
    fcheck(shelf.contains("currentUpdate: ext.candidate)") && shelf.contains("Self.isThere(ext.bookmark)"), "an update opened in place shows « Mise à jour », while its file is there")
    fcheck(src("System/IncomingFileRouter.swift").contains("ibuilder_shader_pack_refused(part.path"), "a pack of another version is refused at once, not at the next launch")

    // the file a built game reads while it runs
    fcheck(shelf.contains("GameSourceFiles.missing(for: g.id)") && shelf.contains("GameSourceFiles.readers(of: URL(fileURLWithPath: e.id))"), "said before a launch and before its removal")
    fcheck(src("Settings/ObsidianStorageView.swift").contains("GameSourceFiles.warning(readers: deletingReaders)"), "and on the storage page")
    fcheck(src("Library/ExportedAppsSection.swift").contains("Storage.exportsChanged"), "a deleted IPA leaves the list")
    fcheck(src("Engine/SourceTransfers.swift").contains("reprise de l'export : \\(link.config.host)"), "the NAS user is not written in the journal")
}

/// A paused build is not replaced without a word, a « delete then move » is one step, the landscape line opens the log, the seed-list caption says what GitHub sees, a capture asks before it goes.
private func testReviewFixesOfTheScreens() {
    let dir = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("HyperCore", isDirectory: true)
    func src(_ rel: String) -> String { (try? String(contentsOf: dir.appendingPathComponent(rel), encoding: .utf8)) ?? "" }
    func slice(_ rel: String, _ start: String, _ end: String) -> String {
        let s = src(rel)
        guard let a = s.range(of: start), let b = s.range(of: end, range: a.upperBound..<s.endIndex) else { return "" }
        return String(s[a.lowerBound..<b.lowerBound])
    }

    fcheck(PausedBuildLogic.asks(paused: "A.nsp", asked: "B.nsp"), "another game while A is paused: asked")
    fcheck(!PausedBuildLogic.asks(paused: "A.nsp", asked: "a.NSP"), "the paused build itself goes on, no question")
    fcheck(!PausedBuildLogic.asks(paused: nil, asked: "B.nsp"), "nothing paused, no question")
    fcheck(!PausedBuildLogic.asks(paused: "A.nsp", asked: nil), "nothing to build from, no question")
    let tap = slice("Library/Shelf.swift", "private func start(_ item: ShelfItem", "private func startNow(_ item: ShelfItem")
    fcheck(tap.contains("PausedBuildAsk.guardStart(of: asked, title: item.titleId") && src("Engine/BuildQueue.swift").contains("diskOwner: { BuildSlots.pausedOwner() }"),
           "« Construire », « Reconstruire » and « Reprendre » ask before they take a paused build's place")
    fcheck(slice("Engine/BuildQueue.swift", "func start(library:", "private func runStart(").contains("PausedBuildAsk.guardStart(of: next.name"), "« Démarrer la file » asks too")
    fcheck(!slice("Engine/BuildQueue.swift", "func startNext(", "func start(library:").contains("PausedBuildAsk"), "the queue's own start never asks")

    let exported = slice("System/ExportedGame.swift", "private static func rebuildSparse(piece:", "say(ok ?")
    fcheck(exported.contains("rename(part.path, image.path) == 0") && !exported.contains("removeItem(at: image)"), "the rebuilt image replaces the old one in one step")
    let imported = slice("Player/PlayerShaderPack.swift", "func importPack(from url: URL)", "func installWaiting()")
    fcheck(imported.contains("rename(part.path, dest.path) == 0") && !imported.contains("removeItem(at: dest)"), "so does the imported shader pack")

    let land = src("Library/ConsoleLandscapeLibraryView.swift")
    fcheck(land.contains("shelf.lastRunNotice = v.notice") && land.contains("if notice == shelf.lastRunNotice { showLastRunLog = true }")
           && land.contains(".sheet(isPresented: $showLastRunLog) { BuildLogSheet()"), "in landscape a tap on the last run's line opens the log")

    fcheck(src("Settings/SeedListsRow.swift").contains("la partie du fichier demandée correspond à ce jeu"), "the caption says that the part asked for tells the game")

    let capture = slice("Library/GameSheet.swift", "struct CapturePreviewSheet: View {", "// MARK: - Cover chooser")
    fcheck(capture.contains("confirmDelete = true") && capture.contains("if GameCaptures.delete(url) { onDeleted() } else { deleteFailed = true }"),
           "the trash asks, and a delete that failed keeps the picture and says so")
    fcheck(!src("Player/PlayerSheets.swift").contains("GameCaptures.delete") && !src("Library/GameSheet.swift").contains("_ = GameCaptures.delete"), "both users go through the sheet's question")
}

/// Exports whole or not at all, a profile's name after a refused restore, a nickname that cannot be written, and the app-side contracts around them.
private func testReviewFixesOfSavesAndImports() {
    let fm = FileManager.default
    let tmp = fm.temporaryDirectory.appendingPathComponent("review-saves-\(UUID().uuidString)", isDirectory: true)
    try? fm.createDirectory(at: tmp, withIntermediateDirectories: true)
    defer { try? fm.removeItem(at: tmp) }
    func names(_ d: URL) -> [String] { ((try? fm.contentsOfDirectory(atPath: d.path)) ?? []).sorted() }
    func put(_ name: String, in d: URL) throws { try Data(name.utf8).write(to: d.appendingPathComponent(name)) }

    // the export folder
    struct Full: Error {}
    let exports = tmp.appendingPathComponent("Exports", isDirectory: true)
    let dest = exports.appendingPathComponent("save", isDirectory: true)
    fcheck(SaveVault.exportFolder(dest) { try put("old.bin", in: $0) }, "export: every copy worked")
    fcheckEqual(names(dest), ["old.bin"], "export: its files are in place")
    fcheck(SaveVault.exportFolder(dest) { try put("new.bin", in: $0) }, "export: over an earlier one")
    fcheckEqual(names(dest), ["new.bin"], "export: none of the old files stay")
    fcheck(!SaveVault.exportFolder(dest) { try put("half.bin", in: $0); throw Full() }, "export: a copy that fails fails it")
    fcheckEqual(names(dest), ["new.bin"], "export: the earlier one is left as it was")
    fcheck(!SaveVault.exportFolder(exports.appendingPathComponent("other", isDirectory: true)) { _ in throw Full() }, "export: a first one that fails")
    fcheckEqual(names(exports), ["save"], "export: nothing half made is left")

    // the active profile after a restore that did not happen
    fcheck(SaveVault.RestoreOutcome.unreadable("x").leftLiveAsItWas, "profile: an unreadable snapshot leaves the live save")
    fcheck(SaveVault.RestoreOutcome.swap(.liveIntact).leftLiveAsItWas, "profile: a refused swap leaves the live save")
    fcheck(!SaveVault.RestoreOutcome.swap(.liveAside(tmp)).leftLiveAsItWas, "profile: a save set aside is not the live one any more")

    // a registry that cannot be written
    let game = tmp.appendingPathComponent("game", isDirectory: true)
    try? fm.createDirectory(at: game, withIntermediateDirectories: true)
    let users = AccountUsersLogic.registryURL(gameDir: game)
    try? "nxnative-users-1 01\n".write(to: users, atomically: true, encoding: .utf8)
    try? fm.setAttributes([.immutable: true], ofItemAtPath: users.path)
    fcheck(!AccountUsersLogic.setNickname("Alice", for: 2, in: game), "nickname: a save.users that cannot be written says so")
    fcheck(!fm.fileExists(atPath: game.appendingPathComponent("save_user2").path), "nickname: no folder for an account that was not written")
    try? fm.setAttributes([.immutable: false], ofItemAtPath: users.path)
    fcheck(AccountUsersLogic.setNickname("Alice", for: 2, in: game) && fm.fileExists(atPath: game.appendingPathComponent("save_user2").path),
           "nickname: written, the account has its folder")

    // the app side (SwiftUI and the files the tests do not compile)
    let dir = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("HyperCore", isDirectory: true)
    func src(_ rel: String) -> String { (try? String(contentsOf: dir.appendingPathComponent(rel), encoding: .utf8)) ?? "" }
    let storage = src("System/Storage.swift")
    fcheckEqual(storage.components(separatedBy: "SaveVault.exportFolder(dest)").count, 3, "both folder exports are whole or nothing")
    fcheck(storage.contains("if r.liveKept { setActiveProfile(titleID, previous, user: slot) }") && storage.contains("liveKept: outcome.leftLiveAsItWas"),
           "a profile switch that replaced nothing puts the old name back")
    let card = src("Library/GameSettingsCard.swift")
    fcheck(card.contains("unsaved = true") && !card.contains("_ = AccountUsersLogic.setNickname"), "a refused nickname is said under the field")
    fcheck(card.contains(".alert(\"Supprimer les archives Metal 4 ?\"") && !card.contains("try? fm.removeItem(at: psoDir)"),
           "the Metal 4 archives are asked before they go, and a failure is said")
    fcheck(["playList(url, to: playURL)", "vkCapture(folder, into: capDir)", "psoBundle(folder, into: psoDir)"].allSatisfy {
        card.contains("await Task.detached(priority: .userInitiated) { GameShaderImports.\($0) }.value")
    } && !card.contains("Data(contentsOf: url)") && !card.contains("Data(contentsOf: src)"), "the three imports copy off the main thread")
    fcheck(card.contains("guard self.loadedID == id else { return }"), "a late detection does not overwrite another game's")
    let files = src("System/GameSourceFiles.swift")
    fcheck(files.contains("static func missingExtras(for titleID: String)") && files.contains("guard fm.fileExists(atPath: src.path) else {"),
           "the DLC and the other programs are looked at, and a missing description is named")
    let sources = src("Engine/Sources.swift")
    let removal = sources.components(separatedBy: "    func remove(_ id: String) {").dropFirst().first?.components(separatedBy: "queuedCompanions.removeAll").first ?? ""
    fcheck(removal.contains("removeLANParts(of: id)") && sources.contains("Set(mine).subtracting(others)"),
           "a removed computer's partial downloads go before its lists, another source's stay")
    fcheck(src("Library/DLCSheet.swift").contains("items.filter { isImageName($0.lastPathComponent) }"), "the DLC images counted are those stage 1 takes")
    let shelf = src("Library/Shelf.swift")
    fcheck(shelf.contains("GameSourceFiles.missingExtras(for: g.id).first") && shelf.contains("self.askMissingExtra(g, file: extra"), "a DLC whose file is gone is told before the game starts")
}

/// A paused build is asked about after a relaunch too; the shelf's kept rows take a build's and a download's progress; a game without a cover reads an index.
private func testShelfRowsCoversAndPausedQuestion() {
    typealias P = PausedBuildLogic
    var diskReads = 0
    func disk(_ owner: String?) -> () -> String? { { diskReads += 1; return owner } }
    let a = "0100AAAA00000000", b = "0100BBBB00000000"
    fcheckEqual(P.question(paused: "A.nsp", asked: "B.nsp", title: b, running: false, diskOwner: disk(nil)), .init(paused: "A.nsp", fromDisk: false), "another game while A is paused: asked")
    fcheckEqual(P.question(paused: "A.nsp", asked: "a.NSP", title: b, running: false, diskOwner: disk(a)), nil, "the paused build itself goes on")
    fcheckEqual(diskReads, 0, "the pause known in memory: the disk is not read")
    fcheckEqual(P.question(paused: nil, asked: "B.nsp", title: b, running: false, diskOwner: disk(a.lowercased())), .init(paused: a, fromDisk: true), "after a relaunch the disk says A is paused: B asks")
    fcheckEqual(P.question(paused: nil, asked: "A.nsp", title: a.lowercased(), running: false, diskOwner: disk(a)), nil, "A itself, by its title: no question")
    fcheckEqual(P.question(paused: nil, asked: "B.nsp", title: b, running: false, diskOwner: disk(nil)), nil, "nothing paused on disk")
    diskReads = 0
    fcheckEqual(P.question(paused: nil, asked: "B.nsp", title: nil, running: false, diskOwner: disk(a)), nil, "no title known: no question")
    fcheckEqual(P.question(paused: nil, asked: "B.nsp", title: b, running: true, diskOwner: disk(a)), nil, "a running build's files are no pause")
    fcheckEqual(diskReads, 0, "neither reads the disk")

    struct Row: ShelfLiveRow, Equatable {
        var isBuildingRow = false, isDownloadingRow = false
        var downloadKey: String?
        var progress = 0.0
        var progressText: String?
        var downloadState: Int?
    }
    // built, building, a source's row downloading, a built game whose source file is downloading, a row of the cloud
    var rows = [Row(), Row(isBuildingRow: true, progress: 0.1), Row(isDownloadingRow: true, downloadKey: "s|x", progress: 0.2, progressText: "20", downloadState: 20),
                Row(downloadKey: "s|y", downloadState: 5), Row(downloadKey: "s|z")]
    ShelfLiveLogic.overlay(&rows, buildFraction: 0.5, downloads: ["s|x": 40, "s|y": 7], fraction: { Double($0) / 100 }, line: { "\($0)" })
    fcheckEqual(rows, [Row(), Row(isBuildingRow: true, progress: 0.5), Row(isDownloadingRow: true, downloadKey: "s|x", progress: 0.4, progressText: "40", downloadState: 40),
                       Row(downloadKey: "s|y", downloadState: 7), Row(downloadKey: "s|z")], "the building and downloading rows move, the others stay")

    // G2-33-1: when a titleId is requested, prioritize title matches first, then same-name entries without a conflicting known titleId
    let files: [(name: String, titleId: String?)] = [("Game.nsp", nil), ("Other [0100BBBB00000000].xci", nil), ("GAME.NSP", a), ("Straße.nsp", nil),
                                                      ("e\u{301}te\u{301}.nsp", nil), ("x.nsp", b.lowercased()), ("game.nsp", b), ("ΟΔΟΣ.nsp", nil)]
    let index = RemoteCoverIndex(files)
    for name in ["game.nsp", "Game.NSP", "STRASSE.nsp", "\u{E9}t\u{E9}.NSP", "οδος.nsp", "οδοσ.nsp", "other [0100bbbb00000000].XCI", "missing.nsp"] {
        for tid in [nil, "", a, b.lowercased(), "0100CCCC00000000"] as [String?] {
            let t = (tid?.isEmpty == false) ? tid?.uppercased() : nil
            let knownOf: (Int) -> String? = { i in
                let raw = (files[i].titleId?.isEmpty == false ? files[i].titleId : GameTitleFormatter.titleId(in: files[i].name))?.uppercased()
                return (raw?.isEmpty == false) ? raw : nil
            }
            let walked: [Int]
            if let t {
                let titled = files.indices.filter { knownOf($0) == t }
                let named = files.indices.filter { i in
                    files[i].name.caseInsensitiveCompare(name) == .orderedSame
                        && !titled.contains(i)
                        && (knownOf(i) == nil || knownOf(i) == t)
                }
                walked = titled + named
            } else {
                walked = files.indices.filter { files[$0].name.caseInsensitiveCompare(name) == .orderedSame }
            }
            fcheckEqual(index.matches(name: name, titleId: tid), walked, "cover candidates of \(name) / \(tid ?? "nil")")
        }
    }
}

/// The wiring of the above, where only the source can say it.
private func testShelfWiring() {
    let dir = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("HyperCore", isDirectory: true)
    func src(_ rel: String) -> String { (try? String(contentsOf: dir.appendingPathComponent(rel), encoding: .utf8)) ?? "" }
    func slice(_ rel: String, _ start: String, _ end: String) -> String {
        let s = src(rel)
        guard let a = s.range(of: start), let b = s.range(of: end, range: a.upperBound..<s.endIndex) else { return "" }
        return String(s[a.lowerBound..<b.lowerBound])
    }
    let queue = src("Engine/BuildQueue.swift")
    fcheck(queue.contains("diskOwner: { BuildSlots.pausedOwner() }") && queue.contains("title: Self.titleId(ofFile: next.name, library: library)"),
           "« Démarrer la file » asks the disk too, by the queued game's title")
    fcheck(slice("Engine/BuildQueue.swift", "private func runStart(", "func stop()").contains("startHeat()") && !src("Build/BuildView.swift").contains("queue.startHeat()"),
           "the heat watch starts with the queue, not when the question is cancelled")
    let items = slice("Library/Shelf.swift", "func items(library:", "static func downloadLine(")
    fcheck(items.contains("library: library.listsStamp") && items.contains("remotes: sources.filesStamp") && items.contains("downloads: Set(sources.downloads.keys)")
           && !items.contains("chainFractionMilli") && items.contains("ShelfLiveLogic.overlay(&cachedItems"),
           "a build's or a download's step does not make the shelf again")
    let store = src("Engine/LibraryStore.swift")
    for list in ["games", "imports", "externals"] {
        fcheck(store.contains("didSet { if \(list) != oldValue { listsStamp &+= 1 } }"), "a change of \(list) makes a new shelf")
    }
    fcheck(src("Engine/Sources.swift").contains("didSet { if files != oldValue { filesStamp &+= 1 } }"), "so does a change of a source's files")
    fcheck(src("Engine/RemoteCovers.swift").contains("coverIndex.matches(name: name, titleId: effectiveTid)"), "a game without a cover reads the index, not every file")
    let cert = src("System/CertProfileCheck.swift")
    fcheck(cert.contains("known = (certificate, answer)") && !cert.contains("answer >= 0") && cert.contains("identityDidChange") && cert.contains("willEnterForegroundNotification")
           && src("Library/Shelf.swift").contains("CertProfileCheck.watch()"), "« not known » is remembered too, until an import or the app's return")
    let perf = slice("Library/GameSheet.swift", "private func perfTab(", "private func loadPerfMeta()")
    fcheck(!perf.contains("GameSettingsFile.supportsUnreal(") && !perf.contains("GameSettingsFile.supports120("), "the Perf tab reads no game file to match a profile")
}

private func testImportsExportsAndAuto() {
    let here = URL(fileURLWithPath: #filePath)
    let dir = here.deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("HyperCore", isDirectory: true)
    func src(_ rel: String) -> String { (try? String(contentsOf: dir.appendingPathComponent(rel), encoding: .utf8)) ?? "" }
    let fm = FileManager.default

    // swift-system-build-1: a JKSV folder's files keep their old dates, the import dates them from now
    let tmp = fm.temporaryDirectory.appendingPathComponent("lote-\(UUID().uuidString)", isDirectory: true)
    defer { try? fm.removeItem(at: tmp) }
    let account = tmp.appendingPathComponent("account", isDirectory: true), device = tmp.appendingPathComponent("device", isDirectory: true)
    try? fm.createDirectory(at: account.appendingPathComponent("slot"), withIntermediateDirectories: true)
    try? fm.createDirectory(at: device, withIntermediateDirectories: true)
    let old = Date(timeIntervalSince1970: 1_600_000_000), now = Date(timeIntervalSince1970: 1_750_000_000)
    func put(_ url: URL, _ date: Date) {
        try? Data("x".utf8).write(to: url)
        try? fm.setAttributes([.modificationDate: date], ofItemAtPath: url.path)
    }
    func age(_ url: URL) -> TimeInterval {
        now.timeIntervalSince(((try? fm.attributesOfItem(atPath: url.path))?[.modificationDate] as? Date) ?? .distantPast)
    }
    put(account.appendingPathComponent("slot/newest"), old)
    put(account.appendingPathComponent("earlier"), old.addingTimeInterval(-60))
    put(device.appendingPathComponent("console"), old)
    SaveVault.dateStagingsFromNow([account, device, nil], now: now)
    fcheck(abs(age(account.appendingPathComponent("slot/newest"))) < 1, "import: the newest file of the save is of now")
    fcheck(abs(age(account.appendingPathComponent("earlier")) - 60) < 1, "import: the others keep their distance to it")
    fcheck(abs(age(device.appendingPathComponent("console"))) < 1, "import: the console's save is dated too")
    let jksv = src("System/JKSV.swift")
    fcheck(jksv.contains("AccountUsersLogic.registerSlot(effectiveUser, in: gameDir)"), "a save imported to account 2 to 8 gives the game that account (N186)")
    fcheck(src("System/Storage.swift").contains("AccountUsersLogic.registerSlot(owner, in: gameDir)"), "so does a copy put back")
    if let dated = jksv.range(of: "SaveVault.dateStagingsFromNow([staging, deviceStaging])"), let swap = jksv.range(of: "SaveVault.swapIn(staging: staging") {
        fcheck(dated.lowerBound < swap.lowerBound, "a JKSV import dates its files before they take the save's place")
    } else {
        fcheck(false, "a JKSV import dates its account and console stagings from now")
    }

    // swift-engine-2: « Auto » learns nothing from a launch that drew nothing
    typealias A = AutoTuneLogic
    fcheck(!A.ranLongEnoughToScale(playedSeconds: 0, presentedSeconds: 0), "auto: a cancelled launch changes no size")
    fcheck(!A.ranLongEnoughToScale(playedSeconds: 59, presentedSeconds: 12), "auto: under a minute of pictures, no change")
    fcheck(A.ranLongEnoughToScale(playedSeconds: 60, presentedSeconds: 0), "auto: a minute of frames counts")
    fcheck(A.ranLongEnoughToScale(playedSeconds: 0, presentedSeconds: 60), "auto: an OpenGL / Vulkan game has only its presents")
    fcheck(src("Engine/PerfLog.swift").contains("AutoTuneLogic.ranLongEnoughToScale("), "PerfMeter.stop asks before it writes the size")

    // swift-ui-4
    fcheck(src("Player/PlayerSheets.swift").contains("await Task.detached(priority: .userInitiated) { PlayerLogs.zip(name: name) }.value"),
           "the diagnostics sheet zips the logs off the main thread")

    // swift-system-build-2: a failed pack export removes nothing, the early removal only takes a pack an export wrote
    let ipa = src("System/IPAExport.swift")
    fcheck(!ipa.contains("discardCompanion(packDest) }\n                notes.append") && !ipa.contains("if !cancel.isSet { discardCompanion(packDest) }"),
           "a failed pack export leaves the pack that was there")
    fcheck(ipa.contains("flags: game.flags), writtenByExport(packDest) { discardCompanion(packDest) }") && !ipa.contains("try? fm.removeItem(at: packDest)"),
           "a pack the player saved there is not removed to make room")

    // swift-ui-2
    let attach = src("App/RootView.swift")
    fcheck(!attach.contains("if let base { DLCStore.add(base, file: dest) }") && attach.contains("DLCStore.cannotCheck(staged, for: base)"),
           "a DLC named for the game is checked before it takes its place, unless the keys cannot say")

    // head-regressions-3
    let sources = src("System/GameSourceFiles.swift")
    fcheck(sources.contains("appendingPathComponent(\"program\"") && sources.components(separatedBy: "programImages(in:").count >= 3,
           "the other programs of a .nsp / .xci collection are looked at, before a launch and before a delete")

    // swift-ui-1
    fcheck(src("Player/PlayerHome.swift").contains("ExportedGame.importContainer(readURL, as: rel)"), "an exported app checks a game file before it takes it")
}

private func testExportedFilesAndAccountRow() {
    // swift-ui-5
    let rows = [("DM_USER", "3"), ("user", "5")]
    fcheckEqual(SettingsRowLogic.value(rows, key: "user", older: "DM_USER"), "3", "the account: the first row, whichever name")
    fcheckEqual(SettingsRowLogic.value([("DM_USER", "0"), ("user", "5")], key: "user", older: "DM_USER"), "5", "the account: a row naming no slot is passed over")
    fcheckEqual(SettingsRowLogic.value([("user", "9")], key: "user", older: "DM_USER"), nil, "the account: no valid row, the default")
    fcheckEqual(SettingsRowLogic.value([("live_shaders", "0"), ("DM_LIVE_SHADERS", "1")], key: "DM_LIVE_SHADERS", older: "live_shaders"), "0", "the older name first wins, as in the core")
    fcheckEqual(SettingsRowLogic.value([("fps", "30"), ("fps", "60")], key: "fps", older: nil), "30", "a key with one name: its first row")

    // swift-ui-1
    typealias C = ExportContainerLogic
    let g: UInt64 = 0x0100_0000_0001_0000
    func meta(_ id: UInt64, _ kind: PackageMeta.Kind, _ app: UInt64) -> PackageMeta {
        PackageMeta(titleId: id, kind: kind, version: 0, application: app, applicationFromMeta: true)
    }
    let base = [meta(g, .application, g)], upd = [meta(g | 0x800, .patch, g)], other = [meta(g + 0x10000, .application, g + 0x10000)]
    fcheck(C.refusal(metas: base, title: g, needs: [.application], opens: true, partner: nil) == nil, "export: the file that opens the image is taken")
    fcheck(C.refusal(metas: base, title: g, needs: [.application], opens: nil, partner: nil) == nil, "export: the game, while its update is missing")
    fcheck(C.refusal(metas: upd, title: g, needs: [.patch], opens: nil, partner: nil) == nil, "export: the update in its own place")
    fcheck(C.refusal(metas: other, title: g, needs: [.application], opens: false, partner: nil) == .otherGame, "export: another game's file")
    fcheck(C.refusal(metas: upd, title: g, needs: [.application], opens: false, partner: nil) == .wrongKind, "export: the update as the game")
    fcheck(C.refusal(metas: base, title: g, needs: [.addOn], opens: nil, partner: nil) == .wrongKind, "export: the game as a DLC")
    fcheck(C.refusal(metas: base, title: g, needs: [.application], opens: false, partner: nil) == .notThisBuild(partner: nil), "export: another version")
    fcheck(C.refusal(metas: nil, title: g, needs: [], opens: nil, partner: nil) == .unreadable, "export: not a game file")
    fcheck(C.refusal(metas: [], title: g, needs: [.application], opens: nil, partner: nil) == nil, "export: keys that read nothing refuse nothing alone")
    fcheck(C.refusal(metas: [], title: g, needs: [.application], opens: false, partner: nil) == .notThisBuild(partner: nil), "export: unless the image does not open")
    fcheck(C.deletesAccepted(.otherGame, metas: other), "export, keys late: a file of another game is deleted")
    fcheck(C.deletesAccepted(.notThisBuild(partner: nil), metas: base), "export, keys late: another version, read by the keys, is deleted")
    fcheck(!C.deletesAccepted(.notThisBuild(partner: "games/u.nsp"), metas: base), "export, keys late: of two files that disagree none is deleted")
    fcheck(!C.deletesAccepted(.notThisBuild(partner: nil), metas: []), "export, keys late: keys that cannot read delete nothing")
    fcheck(!C.deletesAccepted(.unreadable, metas: nil), "export, keys late: an unreadable file is kept")
}

/// A paused or killed build keeps its buttons after a relaunch and goes with what the player discards or deletes; what the library and its questions say.
private func testPausedBuildsAndLibrary() {
    typealias S = BuildSlotsLogic
    let a = "0100000000000A00", b = "0100000000000B00"

    // the card of the build paused on disk
    func card(_ t: String?, _ f: String?, local: Bool = true) -> S.Card { S.Card(titleId: t, file: f, local: local) }
    let pauseA = S.DiskPause(titleId: a, configGame: "A v2.nsp")
    fcheckEqual(S.pausedCard(pauseA, cards: [card(b, "B.nsp"), card(a, "A v1.nsp"), card(a, "a V2.NSP")]), 2, "paused: the card of the file it was started from")
    fcheckEqual(S.pausedCard(pauseA, cards: [card(b, "B.nsp"), card(a, "A v1.nsp")]), 1, "paused: else a card of its title")
    fcheckEqual(S.pausedCard(pauseA, cards: [card(a, nil, local: false), card(a, nil)]), 1, "paused: the game on the device before the one only in a source")
    fcheckEqual(S.pausedCard(pauseA, cards: [card(a, nil, local: false)]), 0, "paused: with nothing left on the device, its line keeps the buttons")
    fcheckEqual(S.pausedCard(S.DiskPause(titleId: a, configGame: "B.nsp"), cards: [card(b, "B.nsp"), card(a, "A v1.nsp")]), 1,
                "paused: a config another game's run wrote does not move the pause to it")
    fcheckEqual(S.pausedCard(pauseA, cards: [card(b, "B.nsp"), card(nil, "A v2.nsp")]), 1, "paused: a file with no title id in its name is known by the config")
    fcheckEqual(S.pausedCard(pauseA, cards: [card(b, "B.nsp")]), nil, "paused: no card of it, none taken")
    fcheckEqual(S.pausedCard(S.DiskPause(titleId: a, configGame: "x.nsp"), cards: [card(nil, "x.nsp"), card(a, "A v1.nsp")]), 1,
                "paused: a file with no title id whose run ended while it was read does not take the pause of a game that has its file")

    // the killed build whose files are the paused ones (« Écarter » of its question takes them, its card is left to the banner)
    fcheck(S.killedOwnsPause(noted: "A.nsp", stage: 3, noteTitles: [a], configGame: nil, owner: a), "killed: the paused files are its own")
    fcheck(!S.killedOwnsPause(noted: "A.nsp", stage: 1, noteTitles: [a], configGame: "A.nsp", owner: b),
           "killed: ended while reading, the pause on disk is the game's before it: kept")
    fcheck(S.killedOwnsPause(noted: "A.nsp", stage: 3, noteTitles: [], configGame: "A.nsp", owner: a), "killed: a file with no title id, by its own config")
    fcheck(!S.killedOwnsPause(noted: "A.nsp", stage: 1, noteTitles: [], configGame: "A.nsp", owner: b), "killed: not before it wrote its profile")
    fcheck(!S.killedOwnsPause(noted: "A.nsp", stage: 3, noteTitles: [], configGame: "C.nsp", owner: a), "killed: nothing says it is its")

    // « Stockage » deleting a game file
    let titles: (String) -> Set<String> = { f in f.hasPrefix("A") ? [a] : f.hasPrefix("B") ? [b] : [] }
    func input(_ file: String, inSession: String? = nil, owner: String?, config: String?, hasFile: Bool = false) -> Bool {
        S.isPausedInput(file, inSession: inSession, owner: owner, configGame: config, ownerHasFile: hasFile, titles: titles)
    }
    fcheck(input("A.nsp", owner: a, config: "A.nsp"), "delete: the paused build's file")
    fcheck(!input("A old.nsp", owner: a, config: "A.nsp"), "delete: another file of the same game is not")
    fcheck(input("A.nsp", owner: a, config: "B.nsp"), "delete: a later run of another game wrote the config, the title says it")
    fcheck(!input("B.nsp", owner: a, config: "B.nsp"), "delete: and that run's file is not the paused one")
    fcheck(input("A.nsp", inSession: "a.NSP", owner: nil, config: nil), "delete: the build paused since the app opened")
    fcheck(!input("A.nsp", owner: nil, config: "A.nsp"), "delete: nothing is paused: a finished build keeps its files")
    fcheck(input("x.nsp", owner: a, config: "x.nsp"), "delete: a file with no title id, by the config")
    fcheck(!input("x.nsp", owner: a, config: "x.nsp", hasFile: true), "delete: not when the paused game has a file of its own")
    fcheck(input("A.nsp", owner: a, config: "x.nsp", hasFile: true), "delete: that file is the paused build's")

    // a DLC added after the build
    typealias D = UpdateSelectionLogic.BuiltDLCStamp
    let given = D.names(inConfig: "game=A.nsp\nnsp_dlc=/x/games/DLC 1.nsp|/y/DLC2.nsp\nkeys=/k\n")
    fcheckEqual(given, ["DLC 1.nsp", "DLC2.nsp"], "dlc: what the build was given")
    fcheckEqual(D.names(inConfig: "game=A.nsp\n"), [], "dlc: none")
    let dir = FileManager.default.temporaryDirectory.appendingPathComponent("feature-dlc-\(UUID().uuidString)", isDirectory: true)
    defer { try? FileManager.default.removeItem(at: dir) }
    D.record(gameDir: dir, names: given + ["DLC2.nsp"])
    let note = (try? String(contentsOf: D.url(gameDir: dir), encoding: .utf8)) ?? "?"
    fcheck(!D.hasNew(note, offered: ["dlc 1.NSP", "DLC2.nsp"]), "dlc: all of them are in the game")
    fcheck(!D.hasNew(note, offered: []), "dlc: one taken off is nothing to add")
    fcheck(D.hasNew(note, offered: ["DLC2.nsp", "DLC3.nsp"]), "dlc: one more than the build had")
    D.record(gameDir: dir, names: [])
    fcheck(D.hasNew((try? String(contentsOf: D.url(gameDir: dir), encoding: .utf8)) ?? "?", offered: ["DLC3.nsp"]), "dlc: built with none, one arrives")

    // the pre-flight room of a game opened in place
    let size: Int64 = 14 << 30
    fcheckEqual(BuildScreenLogic.gameBytes(kind: "NSP", size: size, openedInPlace: false), 512 << 20, "preflight: mounted in place")
    fcheck(BuildScreenLogic.gameBytes(kind: "NSP", size: size, openedInPlace: true) > size, "preflight: outside Documents it is extracted in full")
    fcheckEqual(BuildScreenLogic.gameBytes(kind: "NUP", size: size, openedInPlace: false), 512 << 20, "preflight: a .nup is read in place")
    fcheck(BuildScreenLogic.gameBytes(kind: "DUMP", size: size, openedInPlace: false) > size, "preflight: a dump folder is packed")
    fcheckEqual(BuildScreenLogic.gameBytes(kind: "NUP", size: size, openedInPlace: false, measured: 400_000), 512 << 20, "preflight: a .nup whose index is all the build writes")
    fcheckEqual(BuildScreenLogic.gameBytes(kind: "NUP", size: size, openedInPlace: false, measured: 2 * size), 2 * size, "preflight: a .nup that is extracted wherever it is")
    fcheckEqual(BuildScreenLogic.gameBytes(kind: "NUP", size: size, openedInPlace: true, measured: 2 * size), 2 * size, "preflight: its files are bigger than the .nup")
    fcheck(BuildScreenLogic.gameBytes(kind: "NUP", size: size, openedInPlace: true, measured: 400_000) > size, "preflight: its update is outside Documents")
    fcheck(BuildScreenLogic.movingSparesExtraction(kind: "NUP", openedInPlace: true) && BuildScreenLogic.movingSparesExtraction(kind: "XCI", openedInPlace: true)
           && !BuildScreenLogic.movingSparesExtraction(kind: "NUP", openedInPlace: false) && !BuildScreenLogic.movingSparesExtraction(kind: "DUMP", openedInPlace: true),
           "preflight: « games » spares the extraction, but for a dump folder")

    // a solid .nsz is not read in place: EA SPORTS FC 24, base and update (8.7 and 24.6 GB decompressed): the image, and the streams decoded on disk beside it
    typealias N = BuildScreenLogic.NcaBytes
    let fcBase = N(all: 8_700_000_000, solid: 8_700_000_000), fcUpdate = N(all: 24_600_000_000, solid: 24_600_000_000)
    let fc = BuildScreenLogic.solidBytes(base: fcBase, update: fcUpdate, dlcs: [])
    fcheckEqual(fc.program, 66_600_000_000, "preflight: solid base and update, 62 GiB")
    fcheckEqual(BuildScreenLogic.gameBytes(kind: "NSZ", size: 7_800_000_000, openedInPlace: false, measured: fc.program), 66_600_000_000, "preflight: announced")
    fcheckEqual(BuildScreenLogic.solidBytes(base: fcBase, update: nil, dlcs: []).program, 8_700_000_000, "preflight: a solid base alone is written in the stream's order")
    let plain = N(all: 8_000_000_000, solid: 0)
    fcheck(BuildScreenLogic.solidBytes(base: plain, update: plain, dlcs: [plain]).program == nil, "preflight: a block .nsz is read in place")
    fcheckEqual(BuildScreenLogic.solidBytes(base: plain, update: plain, dlcs: [plain]).dlc, 0, "preflight: and so is its DLC")
    fcheckEqual(BuildScreenLogic.solidBytes(base: plain, update: fcUpdate, dlcs: []).program, 8_000_000_000 + 24_600_000_000 + 24_600_000_000,
                "preflight: a solid update makes the whole image be written")
    let dlc = BuildScreenLogic.solidBytes(base: plain, update: nil, dlcs: [N(all: 1_300_000_000, solid: 1_300_000_000), plain])
    fcheck(dlc.program == nil && dlc.dlc == 1_300_000_000, "preflight: a solid DLC is written out, the others are not")
    fcheck(!BuildScreenLogic.movingSparesExtraction(kind: "NSZ", openedInPlace: true, solid: true), "preflight: « games » spares nothing to a solid .nsz")

    // signed under JIT, opened without it
    let jit = "app_build=1\nsignature=adhoc-relaxed:jit\n"
    fcheck(BuiltStateLogic.refusedWithoutJIT(stamp: jit, relaxedEnv: ""), "jit: said before « Jouer »")
    fcheck(!BuiltStateLogic.refusedWithoutJIT(stamp: jit, relaxedEnv: "jit"), "jit: active, it plays")
    fcheck(!BuiltStateLogic.refusedWithoutJIT(stamp: "app_build=1\n", relaxedEnv: ""), "jit: a signed game asks nothing")
    fcheck(!BuiltStateLogic.refusedWithoutJIT(stamp: nil, relaxedEnv: ""), "jit: no stamp, the boot says the rest")

    // the wiring
    let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("HyperCore", isDirectory: true)
    func src(_ rel: String) -> String { (try? String(contentsOf: root.appendingPathComponent(rel), encoding: .utf8)) ?? "" }
    let shelf = src("Library/Shelf.swift"), chain = src("Engine/ChainRunner.swift"), resume = src("System/ResumeBuild.swift")
    fcheck(shelf.contains("BuildSlotsLogic.pausedCard(pause, cards: cards)") && shelf.contains("out[open[i]].state = .paused"),
           "a build paused before a relaunch is a « En pause » card")
    fcheck(shelf.contains("if !running, !PartialBuild.isDiscarding, let tid = BuildSlots.pausedOwner() {") && shelf.contains("disk.pauseKey == pauseKey"),
           "read off the main thread, and dropped once a run or a discard made it stale")
    fcheck(chain.contains("if rc == 130, let gid = self.lastRunGameID, BuildSlots.pausedOwner() == gid {"), "a resume cancelled before the chain discards")
    // « Reprendre » already cleared the note in memory, and a build killed while the game was read left nothing paused: the two files go by what they say, outside that test
    if let early = chain.range(of: "PartialBuild.discardAfterCancel(titleId: gid)"), let forget = chain.range(of: "if rc == 130 { ResumeBuild.shared.cancelledBeforeStart(self.currentContainer) }"),
       let told = chain.range(of: "self.finishCount += 1", range: early.upperBound..<chain.endIndex) {
        fcheck(early.upperBound < forget.lowerBound && forget.upperBound < told.lowerBound, "the note of a cancelled resume goes before the Library reads it again")
    } else { fcheck(false, "a resume cancelled before the chain forgets gameapp.killed") }
    fcheck(resume.contains("for url in [Self.killedURL, Self.continueRunURL] {") && resume.contains("ChainRunner.sameContainer(Self.value(\"game\", in: text), container) else { continue }"),
           "only the cancelled build's own note and continuation")
    fcheck(resume.contains("self?.discard(note, library: library, chain: chain, queue: queue)") && resume.contains("PartialBuild.discardAfterCancel(titleId: owned"),
           "« Écarter » of the killed build's question takes its files")
    let storage = src("Settings/ObsidianStorageView.swift")
    fcheck(storage.contains("PartialBuild.drop(held, chain: chain, queue: queue)") && storage.contains("deletingHeld?.takesFiles == true"),
           "« Stockage » deleting a paused build's file says so and takes its files")
    fcheck(storage.contains(".onReceive(NotificationCenter.default.publisher(for: PartialBuild.discarded))") && storage.contains("prep.clearing || PartialBuild.isDiscarding || RunJournal.running"),
           "« Stockage » reads the sizes again once those files are gone, and empties nothing meanwhile")
    fcheck(storage.contains("ExportedAppsModel.deletePlan(at: url).beside") && storage.contains("écrits pour lui dans Exports/"),
           "a deleted IPA's RomFS.img and pack are named first")
    fcheck(src("App/RootView.swift").contains("ses mods et ses captures d'écran."), "a deleted game's captures are named")
    fcheck(shelf.contains("FlagDoctor.shared.gameDeleted(g.id)"), "a deleted game's doctor session is closed")
    fcheck(src("System/FlagDoctor.swift").contains("if let s = session, !Self.gameIsThere(s.titleID) { gameDeleted(s.titleID) }"),
           "a session left by a game already gone blocks no other")
    fcheck(chain.contains("UpdateSelectionLogic.BuiltDLCStamp.record(gameDir: Engine.gameDir(gid), names: takenDLC)")
           && shelf.contains("UpdateSelectionLogic.BuiltDLCStamp.hasNew(note"), "the DLCs of a build are noted, and a new one badges the card")
    fcheck(chain.contains("case 4: return String(localized: \"La bibliothèque de shaders de ce jeu manque : reconstruis le jeu"),
           "a missing shader library says to rebuild")
    fcheck(shelf.contains("FrameworkCheck.needsJIT(titleID: g.id)") && chain.contains("FrameworkCheck.needsJIT(titleID: tid)"), "asked before a launch")
    fcheck(src("Build/PreFlightCard.swift").contains("BuildScreenLogic.gameBytes(kind: kind, size: item.size, openedInPlace: openedInPlace, measured: nupBytes ?? solid.program) + solid.dlc"),
           "the pre-flight card counts a game opened in place, and what the core says of a .nup")
    fcheck(src("System/ExportedGame.swift").contains("ibuilder_nup_fits(d, $0)"), "a .nup given to an exported game is the one it was made with")
}


// MARK: - Wave 1-2 Lot B2

private func testWave1LotB2Fixes() {
    // G2-09-1: legacy pre-lot-2 companion folder names (&, #, %) are still cleaned up when not shared
    do {
        let tid = "0100512005AD2000"
        let name = "Atelier Lydie & Suelle"
        let s1 = ExportCompanionLogic.Stamp(size: 1000, mtimeMs: 42)
        let s2 = ExportCompanionLogic.Stamp(size: 2000, mtimeMs: 99)
        let pack = ExportCompanionLogic.packName(titleId: tid)
        let oldDir = "Atelier Lydie & Suelle"
        let files: [String: ExportCompanionLogic.Stamp] = [
            "\(oldDir)/RomFS.img": s1,
            "\(oldDir)/\(pack)": s2,
        ]
        fcheckEqual(
            ExportCompanionLogic.companions(
                of: ["title_id": tid, "name": name, "romfs": "absent", "shaders": "absent"],
                others: [],
                stamp: { files[$0] },
                recorded: { $0 == oldDir ? [pack: s2] : [:] }
            ),
            ["\(oldDir)/RomFS.img", "\(oldDir)/\(pack)"],
            "G2-09-1 legacy folder companions found"
        )
        fcheckEqual(
            ExportCompanionLogic.companions(
                of: ["title_id": tid, "name": name, "romfs": "absent", "shaders": "absent"],
                others: [["title_id": tid, "name": name, "romfs": "absent", "shaders": "absent"]],
                stamp: { files[$0] },
                recorded: { $0 == oldDir ? [pack: s2] : [:] }
            ),
            [],
            "G2-09-1 legacy folder companions kept when shared"
        )
    }

    // G2-12-3: RomFS.img sharing check compares title_id case-insensitively
    do {
        let tid1 = "01002D601ADBA000"
        let tid2 = "04003FB022F4E000"
        let name = "RAIDOU Remastered: The Mystery of the Soulless Army"
        let folder = ExportCompanionLogic.folderName(name: name, titleId: tid1)
        let s1 = ExportCompanionLogic.Stamp(size: 5000, mtimeMs: 1)
        let files = ["\(folder)/RomFS.img": s1]
        fcheckEqual(
            ExportCompanionLogic.companions(
                of: ["title_id": tid1, "name": name, "romfs": "absent"],
                others: [["title_id": tid2, "name": name, "romfs": "absent"]],
                stamp: { files[$0] },
                recorded: { _ in [:] }
            ),
            ["\(folder)/RomFS.img"],
            "G2-12-3 different title_id does not block RomFS cleanup"
        )
        fcheckEqual(
            ExportCompanionLogic.companions(
                of: ["title_id": tid1, "name": name, "romfs": "absent"],
                others: [["title_id": tid1.lowercased(), "name": name, "romfs": "absent"]],
                stamp: { files[$0] },
                recorded: { _ in [:] }
            ),
            [],
            "G2-12-3 same title_id keeps RomFS"
        )
    }

    // C2-09-1: space needed without shaders replaces shaderDelta with min(packBytes, packRoom)
    do {
        let gib: Int64 = 1 << 30
        let room = Int64(15 * gib / 3 + (512 << 20))
        fcheckEqual(
            ExportCompanionLogic.spaceNeededWithoutShaders(needed: 20 * gib, shaderDelta: 15 * gib, packRoom: room),
            5 * gib + room,
            "C2-09-1 15 GiB shaders reduced to packRoom"
        )
        let tiny: Int64 = 100 << 20
        fcheckEqual(
            ExportCompanionLogic.spaceNeededWithoutShaders(needed: 2 * gib, shaderDelta: tiny, packRoom: tiny / 3 + (512 << 20)),
            2 * gib,
            "C2-09-1 tiny shader library capped at shaderDelta"
        )
        fcheckEqual(
            ExportCompanionLogic.spaceNeededWithoutShaders(needed: 21 * gib, shaderDelta: 16 * gib, pipelineArchive: 1 * gib, packRoom: room),
            5 * gib + room,
            "C2-09-1 pipeline archive excluded without counting toward pack"
        )
    }
}


// MARK: - Wave 1-2 Lot B3

// Ready to integrate into ios-app/Tests/FeatureLogicTests.swift (call testWave1LotB3Fixes()).

private func testWave1LotB3Fixes() {
    let fp = "0123456789abcdef"
    let otherFP = "fedcba9876543210"
    let tid = "0100ABCDEF012000"
    let sha = String(repeating: "a", count: 64)

    // G2-07-1: apple10_only isolation and refusal on pre-Apple10
    fcheck(!ShaderPackSyncLogic.parseApple10Only("air_fp\t\(fp)\nair_emit\t1\n"), "G2-07-1: missing apple10_only is false")
    fcheck(ShaderPackSyncLogic.parseApple10Only("air_fp\t\(fp)\nair_emit\t1\napple10_only\t1\n"), "G2-07-1: apple10_only=1 is true")
    fcheck(!ShaderPackSyncLogic.parseApple10Only("air_fp\t\(fp)\nair_emit\t1\napple10_only\t0\n"), "G2-07-1: apple10_only=0 is false")
    let preKey = ShaderPackSyncLogic.key(titleID: tid, chain: "da51882ee408", profile: "classic_v1", compilerFP: fp, airEmit: true)!
    let a10Key = ShaderPackSyncLogic.key(titleID: tid, chain: "da51882ee408", profile: "classic_v1", compilerFP: fp, airEmit: true, apple10Only: true)!
    fcheckEqual(ShaderPackSyncLogic.modeFolder(preKey), "air-\(fp)", "G2-07-1: pre-Apple10 folder unchanged")
    fcheckEqual(ShaderPackSyncLogic.modeFolder(a10Key), "air-\(fp)-a10", "G2-07-1: Apple10 folder isolated with -a10")
    let a10Pack = ShaderPackSyncLogic.summary(
        packTxt: "chain\tda51882ee408\nmade\ton this device, 2026-12-28T00:00:00Z\nshaders\t10\nair_emit\t1\nair_emit_fp\t\(fp)\napple10_only\t1\n",
        entries: [("shader_map.tsv", 100)]
    )!
    fcheck(a10Pack.apple10Only, "G2-07-1: summary marks apple10Only")
    fcheckEqual(a10Pack.rows["apple10_only"], "1", "G2-07-1: stageRows keeps apple10_only=1")
    fcheck(ShaderPackSyncLogic.localMatches(a10Pack, key: a10Key), "G2-07-1: Apple10 accepts apple10_only local pack")
    fcheck(!ShaderPackSyncLogic.localMatches(a10Pack, key: preKey), "G2-07-1: pre-Apple10 rejects apple10_only local pack")
    let a10Meta = ShaderPackSyncLogic.meta(for: a10Key, summary: a10Pack, tarSize: 500, sha256: sha)
    fcheckEqual(a10Meta.apple10Only, true, "G2-07-1: meta encodes apple10Only")
    fcheck(ShaderPackSyncLogic.metaMatches(a10Meta, key: a10Key), "G2-07-1: Apple10 accepts apple10_only meta")
    fcheck(!ShaderPackSyncLogic.metaMatches(a10Meta, key: preKey), "G2-07-1: pre-Apple10 rejects apple10_only meta")
    fcheckEqual(ShaderPackSyncLogic.pullDecision(key: preKey, local: nil, remote: a10Meta, remoteTarSize: 500), .incompatible, "G2-07-1: pre-Apple10 refuses pull")
    var rowOnlyMeta = a10Meta
    rowOnlyMeta.apple10Only = nil
    fcheck(!ShaderPackSyncLogic.metaMatches(rowOnlyMeta, key: preKey), "G2-07-1: rows apple10_only=1 also refused on pre-Apple10")
    let univPack = ShaderPackSyncLogic.summary(
        packTxt: "chain\tda51882ee408\nmade\ton this device, 2026-12-28T00:00:00Z\nshaders\t10\nair_emit\t1\nair_emit_fp\t\(fp)\n",
        entries: [("shader_map.tsv", 100)]
    )!
    let univMeta = ShaderPackSyncLogic.meta(for: preKey, summary: univPack, tarSize: 500, sha256: sha)
    fcheck(univMeta.apple10Only == nil, "G2-07-1: universal meta omits apple10Only")
    fcheck(ShaderPackSyncLogic.metaMatches(univMeta, key: preKey), "G2-07-1: pre-Apple10 accepts universal meta")
    fcheck(ShaderPackSyncLogic.metaMatches(univMeta, key: a10Key), "G2-07-1: Apple10 accepts universal meta")

    // G2-35-2: .metal packs drop compilerFP from folder and metaMatches with legacy fallback
    let msl = ShaderPackSyncLogic.key(titleID: tid, chain: "da51882ee408", profile: "classic_v1", compilerFP: fp, airEmit: false)!
    let mslOther = ShaderPackSyncLogic.key(titleID: tid, chain: "da51882ee408", profile: "classic_v1", compilerFP: otherFP, airEmit: false)!
    let airOther = ShaderPackSyncLogic.key(titleID: tid, chain: "da51882ee408", profile: "classic_v1", compilerFP: otherFP, airEmit: true)!
    fcheckEqual(ShaderPackSyncLogic.modeFolder(msl), "msl", "G2-35-2: msl folder omits compilerFP")
    fcheckEqual(ShaderPackSyncLogic.legacyModeFolder(msl), "msl-\(fp)", "G2-35-2: legacy msl folder preserved")
    fcheckEqual(ShaderPackSyncLogic.modeFolder(preKey), "air-\(fp)", "G2-35-2: air folder keeps compilerFP")
    fcheckEqual(ShaderPackSyncLogic.remoteDirCandidates(msl), [
        ["ShaderPacks", "msl", "classic_v1", "da51882ee408"],
        ["ShaderPacks", "msl-\(fp)", "classic_v1", "da51882ee408"],
    ], "G2-35-2: msl pulls new folder then legacy folder")
    let mslSum = ShaderPackSyncLogic.summary(
        packTxt: "chain\tda51882ee408\nmade\ton this device, 2026-12-28T00:00:00Z\nshaders\t10\nair_emit\t0\n",
        entries: [("shader_map.tsv", 100)]
    )!
    let mslMetaOther = ShaderPackSyncLogic.meta(for: mslOther, summary: mslSum, tarSize: 500, sha256: sha)
    fcheck(ShaderPackSyncLogic.metaMatches(mslMetaOther, key: msl), "G2-35-2: msl metaMatches ignores compilerFP")
    let airSumOther = ShaderPackSyncLogic.summary(
        packTxt: "chain\tda51882ee408\nmade\ton this device, 2026-12-28T00:00:00Z\nshaders\t10\nair_emit\t1\nair_emit_fp\t\(otherFP)\n",
        entries: [("shader_map.tsv", 100)]
    )!
    let airMetaOther = ShaderPackSyncLogic.meta(for: airOther, summary: airSumOther, tarSize: 500, sha256: sha)
    fcheck(!ShaderPackSyncLogic.metaMatches(airMetaOther, key: preKey), "G2-35-2: air metaMatches still checks compilerFP")

    // C2-03-3: hasRoom(meta:free:) checks archive + max(bytes, size) + freeMargin
    let bigMeta = ShaderPackSyncLogic.Meta(
        format: ShaderPackSyncLogic.metaFormat, titleID: tid, chain: "da51882ee408", profile: "classic_v1",
        compilerFP: fp, airEmit: true, made: "2026-12-28T00:00:00Z", shaders: 100, files: 10,
        bytes: 12 << 30, stamp: "abc", size: 4 << 30, sha256: sha, rows: nil
    )
    let need = (4 << 30) + (12 << 30) + ShaderPackSyncLogic.freeMargin
    fcheck(!ShaderPackSyncLogic.hasRoom(meta: bigMeta, free: 10 << 30), "C2-03-3: refuses 4 GiB tar + 12 GiB plain with 10 GiB free")
    fcheck(!ShaderPackSyncLogic.hasRoom(meta: bigMeta, free: need - 1), "C2-03-3: 1 byte short refused")
    fcheck(ShaderPackSyncLogic.hasRoom(meta: bigMeta, free: need), "C2-03-3: exact room accepted")
    var zeroBytes = bigMeta
    zeroBytes.bytes = 0
    fcheck(!ShaderPackSyncLogic.hasRoom(meta: zeroBytes, free: (8 << 30) + ShaderPackSyncLogic.freeMargin - 1), "C2-03-3: bytes=0 falls back to max(bytes, size)")
    fcheck(ShaderPackSyncLogic.hasRoom(packBytes: 4 << 30, free: 10 << 30), "C2-03-3: CAS delta overload unchanged")

    // C2-04-3: vk/gl manifests and stageRows layer preservation
    fcheckEqual(ShaderPackSyncLogic.mapFiles, ["shader_map.tsv", "vk/vk_shaders.tsv", "gl/gl_shaders.tsv"], "C2-04-3: mapFiles covers NVN, VK, GL")
    let vkRows = ShaderPackSyncLogic.stageRows(["made": "on this device, 2026-12-28T00:00:00Z", "layer": "vk-1.2"])
    fcheckEqual(vkRows["layer"], "vk-1.2", "C2-04-3: stageRows preserves layer")
    let vkLocal = ShaderPackSyncLogic.summary(packTxt: "chain\tda51882ee408\nmade\ton this device, 2026-12-28T00:00:00Z\nshaders\t5\nlayer\tvk-1.2\n", entries: [("vk", 100)])!
    let vkRemote = ShaderPackSyncLogic.summary(packTxt: "chain\tda51882ee408\nmade\ton this device, 2026-12-29T00:00:00Z\nshaders\t5\nlayer\tvk-1.3\n", entries: [("vk", 100)])!
    let vkMeta = ShaderPackSyncLogic.meta(for: preKey, summary: vkRemote, tarSize: 200, sha256: sha)
    fcheckEqual(ShaderPackSyncLogic.differingRow(vkLocal, vkMeta), "layer", "C2-04-3: differingRow detects layer version change")

    // C2-15-1: CAS delta v1 and v2 accepted, other versions rejected
    fcheck(ShaderDeltaSyncLogic.isSupportedPackVersion(1), "C2-15-1: v1 supported")
    fcheck(ShaderDeltaSyncLogic.isSupportedPackVersion(2), "C2-15-1: v2 supported")
    fcheck(!ShaderDeltaSyncLogic.isSupportedPackVersion(0), "C2-15-1: v0 rejected")
    fcheck(!ShaderDeltaSyncLogic.isSupportedPackVersion(3), "C2-15-1: v3 rejected")
    func makeCasRecord(version: UInt32, digest: String, payload: Data) -> Data {
        var d = Data(ShaderDeltaSyncLogic.packMagic)
        var v = version.littleEndian
        withUnsafeBytes(of: &v) { d.append(contentsOf: $0) }
        let db = Data(digest.utf8)
        var dl = UInt16(db.count).littleEndian
        withUnsafeBytes(of: &dl) { d.append(contentsOf: $0) }
        d.append(db)
        var cl = UInt64(payload.count).littleEndian
        withUnsafeBytes(of: &cl) { d.append(contentsOf: $0) }
        d.append(payload)
        return d
    }
    let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("test-b3-c2151-\(UUID().uuidString)", isDirectory: true)
    try? FileManager.default.createDirectory(at: tmp, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: tmp) }
    let deltaURL = tmp.appendingPathComponent("delta.pack")
    let badURL = tmp.appendingPathComponent("bad.pack")
    let packURL = tmp.appendingPathComponent("cas.pack")
    let idxURL = tmp.appendingPathComponent("cas.idx")
    var mixed = makeCasRecord(version: 1, digest: "aa11", payload: Data([1, 2]))
    mixed.append(makeCasRecord(version: 2, digest: "bb22", payload: Data([3, 4, 5])))
    try? mixed.write(to: deltaURL)
    let scanned = ShaderDeltaSyncLogic.scanPackRecords(packURL: deltaURL)
    fcheck(scanned.count == 2 && scanned["aa11"] != nil && scanned["bb22"] != nil, "C2-15-1: scanPackRecords accepts v1 and v2")
    let imp = try? ShaderDeltaSyncLogic.importCasDelta(deltaURL: deltaURL, packURL: packURL, idxURL: idxURL)
    fcheckEqual(imp?.imported, 2, "C2-15-1: importCasDelta imports v1 and v2")
    try? makeCasRecord(version: 3, digest: "cc33", payload: Data([6])).write(to: badURL)
    fcheck(ShaderDeltaSyncLogic.scanPackRecords(packURL: badURL).isEmpty, "C2-15-1: scanPackRecords stops on v3")
    fcheck((try? ShaderDeltaSyncLogic.importCasDelta(deltaURL: badURL, packURL: packURL, idxURL: idxURL)) == nil, "C2-15-1: importCasDelta rejects v3")
}


// MARK: - Wave 1-2 Lot B4

private func testWave1LotB4Fixes() {
    // G2-18-1: staged/ or prev/ shader libraries protect <TID>.work even alongside kept.split
    fcheck(
        !StorageLeftoverLogic.workIsDeletable(
            keptSplit: true,
            hasResume: false,
            isExtractionOwner: false,
            killedBuildNoted: false,
            hasPendingLibrary: true
        ),
        "G2-18-1: work folder with pending library must not be deletable even with kept.split"
    )
    fcheck(
        StorageLeftoverLogic.workIsDeletable(
            keptSplit: true,
            hasResume: false,
            isExtractionOwner: false,
            killedBuildNoted: false
        ),
        "G2-18-1: clean kept.split work folder remains deletable"
    )
    do {
        let fm = FileManager.default
        let base = fm.temporaryDirectory.appendingPathComponent("b4-g2-18-1-\(UUID().uuidString)", isDirectory: true)
        defer { try? fm.removeItem(at: base) }
        let staged = base.appendingPathComponent("staged-work", isDirectory: true)
        let prev = base.appendingPathComponent("prev-work", isDirectory: true)
        let clean = base.appendingPathComponent("clean-work", isDirectory: true)
        try? fm.createDirectory(at: staged.appendingPathComponent("staged", isDirectory: true), withIntermediateDirectories: true)
        try? fm.createDirectory(at: prev.appendingPathComponent("prev", isDirectory: true), withIntermediateDirectories: true)
        try? fm.createDirectory(at: clean, withIntermediateDirectories: true)
        try? Data().write(to: clean.appendingPathComponent("kept.split"))
        fcheck(StorageLeftoverLogic.hasPendingLibrary(in: staged), "G2-18-1: detects staged/")
        fcheck(StorageLeftoverLogic.hasPendingLibrary(in: prev), "G2-18-1: detects prev/")
        fcheck(!StorageLeftoverLogic.hasPendingLibrary(in: clean), "G2-18-1: ignores clean kept.split")
        try? Data().write(to: clean.appendingPathComponent("staged"))
        fcheck(!StorageLeftoverLogic.hasPendingLibrary(in: clean), "G2-18-1: plain file named staged is ignored")
    }

    // C2-21-2: background conflict probe wait budget and teardown guard
    fcheckEqual(GameLifecycleLogic.backgroundConflictWaitMs, Int32(800), "C2-21-2: background probe budget is 800 ms")
    fcheck(
        GameLifecycleLogic.shouldRecordConflictAfterBackgroundFlush(tornDown: false, hasTitleToProbe: true),
        "C2-21-2: probe runs when host is alive and a title is active"
    )
    fcheck(
        !GameLifecycleLogic.shouldRecordConflictAfterBackgroundFlush(tornDown: true, hasTitleToProbe: true),
        "C2-21-2: probe skips after teardown"
    )
    fcheck(
        !GameLifecycleLogic.shouldRecordConflictAfterBackgroundFlush(tornDown: false, hasTitleToProbe: false),
        "C2-21-2: probe skips when no title needs probing"
    )

    // C2-05-3: JKSV top-level directory unwrap / rejection logic
    let tid = "0100ABCDEF123456"
    fcheckEqual(
        JKSVUnwrapLogic.decision(dirName: "0100abcdef123456", zipStem: "backup", titleID: tid),
        .unwrap,
        "C2-05-3: matching TitleID unwraps case-insensitively"
    )
    fcheckEqual(
        JKSVUnwrapLogic.decision(dirName: "0100111122223333", zipStem: "backup", titleID: tid),
        .rejectOtherGame("0100111122223333"),
        "C2-05-3: different 16-hex TitleID is rejected"
    )
    fcheckEqual(
        JKSVUnwrapLogic.decision(dirName: "0100111122223333", zipStem: "0100111122223333", titleID: tid),
        .rejectOtherGame("0100111122223333"),
        "C2-05-3: different 16-hex TitleID is rejected even when matching zipStem"
    )
    fcheckEqual(
        JKSVUnwrapLogic.decision(dirName: "Jeu", zipStem: "Jeu (1)", titleID: tid),
        .unwrap,
        "C2-05-3: Jeu (1).zip containing Jeu/ unwraps"
    )
    fcheckEqual(
        JKSVUnwrapLogic.decision(dirName: "Jeu", zipStem: "Jeu (1) (2)", titleID: tid),
        .unwrap,
        "C2-05-3: repeated numeric duplicate suffix unwraps"
    )
    fcheckEqual(
        JKSVUnwrapLogic.decision(dirName: "Jeu", zipStem: "Jeu (Deluxe)", titleID: tid),
        .keep,
        "C2-05-3: non-numeric parenthetical tag is not stripped"
    )
    fcheckEqual(
        JKSVUnwrapLogic.decision(dirName: "system", zipStem: "backup", titleID: tid),
        .keep,
        "C2-05-3: legitimate game subfolder is kept"
    )
    fcheckEqual(
        JKSVUnwrapLogic.decision(dirName: "save", zipStem: "save", titleID: tid),
        .keep,
        "C2-05-3: save/ stays for step 2"
    )
    fcheckEqual(JKSVUnwrapLogic.baseZipStem("Jeu (12)"), "Jeu", "C2-05-3: strips numeric duplicate suffix")
    fcheckEqual(JKSVUnwrapLogic.baseZipStem("(1)"), "(1)", "C2-05-3: does not strip bare (1)")
}


// MARK: - Wave 1-2 Lot B5

private func testWave2LotB5Fixes() {
    // G2-03-3: nvnOnly hides GL/Vulkan rows explicitly set to "auto"
    let glJSON = Data(#"{"gfxapi":"gl","settings":[]}"#.utf8)
    let vkJSON = Data(#"{"gfxapi":"vulkan","settings":[]}"#.utf8)
    fcheckEqual(LauncherRowLogic.nvnOnly(launcherJSON: glJSON, chosen: "auto"), .hidden, "G2-03-3: gl + auto is hidden")
    fcheckEqual(LauncherRowLogic.nvnOnly(launcherJSON: vkJSON, chosen: "auto"), .hidden, "G2-03-3: vulkan + auto is hidden")
    fcheckEqual(LauncherRowLogic.nvnOnly(launcherJSON: glJSON, chosen: "1"), .inert, "G2-03-3: gl + 1 stays inert")
    fcheckEqual(LauncherRowLogic.nvnOnly(launcherJSON: nil, chosen: "auto"), .offered, "G2-03-3: no launcher.json stays offered")

    // G2-11-1: writing .auto over a profile that forces mip_skip or prewarm writes an explicit override
    let tqAutoForced = MergedSettings.TextureQualityMode.write(.auto, isUnreal: false, profileForcesMipSkip: true)
    fcheck(tqAutoForced.set.contains { $0.0 == "mip_skip" && $0.1 == "off" }, "G2-11-1: texture .auto writes mip_skip=off when profile forces mip_skip")
    let tqAutoPlain = MergedSettings.TextureQualityMode.write(.auto, isUnreal: false, profileForcesMipSkip: false)
    fcheck(tqAutoPlain.set.isEmpty && Set(tqAutoPlain.remove) == ["mip_skip", "lod_bias", "lod_bias_auto", "ue_lod_bias"], "G2-11-1: texture .auto without profile override only removes")
    let spAutoForced = MergedSettings.ShaderPrepMode.write(.auto, profileForcesPrewarm: true)
    fcheck(spAutoForced.set.contains { $0.0 == "prewarm" && $0.1 == "auto" }, "G2-11-1: shaderPrep .auto writes prewarm=auto when profile forces prewarm")
    let spAutoPlain = MergedSettings.ShaderPrepMode.write(.auto, profileForcesPrewarm: false)
    fcheck(spAutoPlain.set.isEmpty && spAutoPlain.remove.contains("prewarm"), "G2-11-1: shaderPrep .auto without profile override only removes")

    // G2-11-2: virtual_nmouse=0 emits DM_VIRTUAL_NMOUSE=0 even when sw2_controllers=0
    let envSw2Off = GlobalPlayPrefsLogic.engineEnv(
        global: { key in
            switch key {
            case GlobalPlayPrefsLogic.sw2ControllersKey: return "0"
            case GlobalPlayPrefsLogic.virtualNmouseKey: return "0"
            default: return nil
            }
        },
        perGame: { _ in nil }
    )
    fcheck(envSw2Off.contains { $0.0 == "DM_VIRTUAL_NMOUSE" && $0.1 == "0" }, "G2-11-2: DM_VIRTUAL_NMOUSE=0 emitted when sw2_controllers=0")
    let envSw2PerGame = GlobalPlayPrefsLogic.engineEnv(
        global: { key in key == GlobalPlayPrefsLogic.virtualNmouseKey ? "0" : nil },
        perGame: { key in key == "virtual_nmouse" ? "1" : nil }
    )
    fcheck(!envSw2PerGame.contains { $0.0 == "DM_VIRTUAL_NMOUSE" }, "G2-11-2: per-game virtual_nmouse overrides global")

    // G2-11-3 & C2-14-1: retired preset/key migration + merging basePresetRows with 3 safeguards
    let accepted: [String: [String]] = [
        "fps": ["auto", "30", "40", "60", "120"],
        "coolboost": ["off", "balanced"],
        "mip_skip": ["off", "0", "1", "2"],
        "prewarm": ["auto", "low", "fast"],
        "render_scale": ["auto", "0.5", "0.75", "1.0"],
        "upscaler": ["off", "metalfx_quality", "metalfx_performance"],
        "ue_tex_pool": ["auto", "512"],
    ]
    let oldProfile = CustomProfile(name: "Old8GB", basePreset: "performance_8gb", rows: ["coolboost": "balanced", "fps": "60"])
    let applicable = CustomProfilesStore.applicableRows(
        for: oldProfile,
        supports40: false, supportsSwitch2: false, supportsUnreal: false, supportsDynRes: false,
        accepted: accepted
    )
    fcheck(applicable["coolboost"] == nil, "G2-11-3: applicableRows drops retired key coolboost")
    fcheckEqual(applicable["fps"], "60", "G2-11-3: applicableRows keeps live key fps")
    fcheck(
        CustomProfilesStore.matches(
            profile: oldProfile,
            basePreset: "memory",
            basePresetRows: ["fps": "30", "mip_skip": "2", "prewarm": "low"],
            effectiveRows: ["fps": "60", "mip_skip": "2", "prewarm": "low"],
            supports40: false, supportsSwitch2: false, supportsUnreal: false, supportsDynRes: false,
            accepted: accepted
        ),
        "G2-11-3: pre-1d348911 performance_8gb profile matches migrated memory base"
    )
    let onlyRetiredProfile = CustomProfile(name: "OnlyRetired", basePreset: "standard", rows: ["coolboost": "balanced"])
    fcheck(
        !CustomProfilesStore.matches(
            profile: onlyRetiredProfile,
            basePreset: "standard",
            basePresetRows: [:],
            effectiveRows: [:],
            supports40: false, supportsSwitch2: false, supportsUnreal: false, supportsDynRes: false,
            accepted: accepted
        ),
        "G2-11-3: profile with only retired rows does not match bare standard"
    )

    let memRows = ["fps": "30", "mip_skip": "2", "prewarm": "low", "render_scale": "0.5"]
    let memFps60 = CustomProfile(name: "Mem60", basePreset: "memory", rows: ["fps": "60"])
    fcheck(
        CustomProfilesStore.matches(
            profile: memFps60,
            basePreset: "memory",
            basePresetRows: memRows,
            effectiveRows: ["fps": "60", "mip_skip": "2", "prewarm": "low", "render_scale": "0.5"],
            supports40: false, supportsSwitch2: false, supportsUnreal: false, supportsDynRes: false,
            accepted: accepted
        ),
        "C2-14-1: memory-based profile with explicit fps=60 matches allEffectiveRows"
    )
    // Safeguard 1: profile whose rows are all filtered (Unreal key on non-Unreal game) must not match bare base preset
    let unrealOnlyProfile = CustomProfile(name: "UEOnly", basePreset: "memory", rows: ["ue_tex_pool": "512"])
    fcheck(
        !CustomProfilesStore.matches(
            profile: unrealOnlyProfile,
            basePreset: "memory",
            basePresetRows: memRows,
            effectiveRows: memRows,
            supports40: false, supportsSwitch2: false, supportsUnreal: false, supportsDynRes: false,
            accepted: accepted
        ),
        "C2-14-1 safeguard 1: filtered-out profile does not match bare memory preset"
    )
    // Safeguard 2: explicit upscaler drops base render_scale; explicit default mip_skip=off matches effective without mip_skip
    let memResetMip = CustomProfile(name: "MemResetMip", basePreset: "memory", rows: ["mip_skip": "off"])
    fcheck(
        CustomProfilesStore.matches(
            profile: memResetMip,
            basePreset: "memory",
            basePresetRows: memRows,
            effectiveRows: ["fps": "30", "prewarm": "low", "render_scale": "0.5"],
            supports40: false, supportsSwitch2: false, supportsUnreal: false, supportsDynRes: false,
            accepted: accepted
        ),
        "C2-14-1 safeguard 2a: explicit mip_skip=off cancels base preset mip_skip=2"
    )
    let memUpscaler = CustomProfile(name: "MemUpscaler", basePreset: "memory", rows: ["upscaler": "metalfx_quality"])
    fcheck(
        CustomProfilesStore.matches(
            profile: memUpscaler,
            basePreset: "memory",
            basePresetRows: memRows,
            effectiveRows: ["fps": "30", "mip_skip": "2", "prewarm": "low", "upscaler": "metalfx_quality"],
            supports40: false, supportsSwitch2: false, supportsUnreal: false, supportsDynRes: false,
            accepted: accepted
        ),
        "C2-14-1 safeguard 2b: explicit upscaler drops base render_scale before comparison"
    )

    // G2-34-1: effectiveMaxHz respects Low Power Mode and external display Hz
    fcheckEqual(DynamicScaleGovernor.effectiveMaxHz(deviceMaxHz: 120, externalMaxHz: nil, lowPowerMode: false), 120, "G2-34-1: ProMotion normal is 120 Hz")
    fcheckEqual(DynamicScaleGovernor.effectiveMaxHz(deviceMaxHz: 120, externalMaxHz: nil, lowPowerMode: true), 60, "G2-34-1: Low Power Mode caps 120 Hz to 60 Hz")
    fcheckEqual(DynamicScaleGovernor.effectiveMaxHz(deviceMaxHz: 120, externalMaxHz: 60, lowPowerMode: false), 60, "G2-34-1: 60 Hz external display caps to 60 Hz")
    fcheckEqual(DynamicScaleGovernor.effectiveMaxHz(deviceMaxHz: 60, externalMaxHz: 120, lowPowerMode: false), 120, "G2-34-1: 120 Hz external display reports 120 Hz")
    fcheckEqual(DynamicScaleGovernor.effectiveMaxHz(deviceMaxHz: 60, externalMaxHz: 120, lowPowerMode: true), 60, "G2-34-1: Low Power Mode caps even 120 Hz external display to 60 Hz")
    let samples18 = Array(repeating: 18.0, count: AutoTuneLogic.windowSeconds)
    fcheckEqual(
        AutoTuneLogic.capDecision(p95Samples: samples18, screenMaxHz: DynamicScaleGovernor.effectiveMaxHz(deviceMaxHz: 120, externalMaxHz: nil, lowPowerMode: true), allows40: true),
        30,
        "G2-34-1: AutoTune never selects 40 fps under Low Power Mode"
    )
    fcheckEqual(
        AutoTuneLogic.capDecision(p95Samples: samples18, screenMaxHz: DynamicScaleGovernor.effectiveMaxHz(deviceMaxHz: 120, externalMaxHz: 60, lowPowerMode: false), allows40: true),
        30,
        "G2-34-1: AutoTune never selects 40 fps on a 60 Hz external display"
    )

    // C2-06-2: stretched widescreen detection helper
    fcheck(ScreenShapeLogic.widescreenIsStretched(chosen: "19.5:9", build: .stretched), "C2-06-2: stretched build with active ratio returns true")
    fcheck(!ScreenShapeLogic.widescreenIsStretched(chosen: "off", build: .stretched), "C2-06-2: off returns false")
    fcheck(!ScreenShapeLogic.widescreenIsStretched(chosen: "19.5:9", build: .drawn(2556)), "C2-06-2: drawn build returns false")
}


// MARK: - Wave 1-2 Lot B6

// Wave 2 Lot B6 tests (ready to integrate into ios-app/Tests/FeatureLogicTests.swift).
// Calls `fcheck` / `fcheckEqual` as defined in FeatureLogicTests.swift.

private func testWave2LotB6Fixes() {
    let root = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()
        .deletingLastPathComponent()
        .appendingPathComponent("HyperCore", isDirectory: true)
    func src(_ rel: String) -> String {
        (try? String(contentsOf: root.appendingPathComponent(rel), encoding: .utf8)) ?? ""
    }

    // G2-15-1: gameapp.continue alone (no <TID>.work yet) counts as paused owner when matching configGame (or no config)
    fcheck(BuildSlotsLogic.continueNoteMatches(noteText: "game=Game.nsp\nstage=2\n", configGame: "Game.nsp"),
           "G2-15-1: matching game= in gameapp.continue")
    fcheck(BuildSlotsLogic.continueNoteMatches(noteText: "game=GAME.NSP\nstage=2\n", configGame: "game.nsp"),
           "G2-15-1: case-insensitive match")
    fcheck(BuildSlotsLogic.continueNoteMatches(noteText: "game=Game.nsp\nstage=2\n", configGame: nil),
           "G2-15-1: no configGame falls back to note alone")
    fcheck(!BuildSlotsLogic.continueNoteMatches(noteText: "game=Other.nsp\nstage=2\n", configGame: "Game.nsp"),
           "G2-15-1: mismatched game= does not match")
    fcheck(!BuildSlotsLogic.continueNoteMatches(noteText: "stage=2\n", configGame: "Game.nsp"),
           "G2-15-1: note without game= does not match")
    let slotsSrc = src("System/BuildSlots.swift")
    fcheck(slotsSrc.contains("gameapp.continue") && slotsSrc.contains("BuildSlotsLogic.continueNoteMatches("),
           "G2-15-1: BuildSlots.pausedOwner checks gameapp.continue")

    // C2-18-1: HeatGate.watch acquires ScreenAwake and unwatch releases it; HeatWaitCard warns about screen awake
    let heatSrc = src("Engine/Heat.swift")
    fcheck(heatSrc.contains("ScreenAwake.hold(\"heat-wait\")") && heatSrc.contains("ScreenAwake.release(\"heat-wait\")"),
           "C2-18-1: HeatGate holds and releases ScreenAwake during watch/unwatch")
    fcheck(heatSrc.contains("Garde l'écran allumé pendant l'attente : si l'iPhone se verrouille, la file reprendra au déverrouillage."),
           "C2-18-1: HeatWaitCard uses exact French caption")

    // C2-25-2: BackgroundBuild retries on failure and resubmits on willResignActive
    var bgState = BackgroundBuildState()
    fcheck(!bgState.shouldResubmitOnResign, "C2-25-2: no resubmit when no build runs")
    _ = bgState.beginForBuild()
    fcheck(bgState.shouldResubmitOnResign, "C2-25-2: resubmit when build runs before any task")
    bgState.submitted(id: "dev.ibuilder.app.build.1", now: 10)
    fcheck(!bgState.shouldResubmitOnResign, "C2-25-2: no resubmit while task request is pending")
    bgState.submitFailed(id: "dev.ibuilder.app.build.1", keepRetrying: true, now: 12)
    fcheck(bgState.shouldResubmitOnResign && bgState.needsForegroundResubmit,
           "C2-25-2: resubmit on resign and foreground retry after submit failure")
    bgState.submitted(id: "dev.ibuilder.app.build.2", now: 20)
    _ = bgState.started(id: "dev.ibuilder.app.build.2")
    fcheck(!bgState.shouldResubmitOnResign, "C2-25-2: no resubmit while task is active")
    _ = bgState.expired(id: "dev.ibuilder.app.build.2", inForeground: true, inShaders: true, stopAlreadyRequested: false, now: 30)
    fcheck(bgState.shouldResubmitOnResign, "C2-25-2: resubmit on resign after foreground expiry")
    _ = bgState.end(success: true, inForeground: true)
    fcheck(!bgState.shouldResubmitOnResign, "C2-25-2: no resubmit after build ended")
    let bgBuildSrc = src("Build/BackgroundBuild.swift")
    fcheck(bgBuildSrc.contains("retryOnFailure: true") && bgBuildSrc.contains("willResignActiveNotification"),
           "C2-25-2: BackgroundBuild passes retryOnFailure: true and observes willResignActive")

    // G2-03-4: .nup whose measured size is close to file size (e.g. > 16 MB zstd) is not helped by moving to games/
    fcheck(!BuildScreenLogic.movingSparesExtraction(kind: "NUP", openedInPlace: true, measured: 3_600_000_000, size: 3_800_000_000),
           "G2-03-4: external .nup with large measured extraction does not advise moving to games")
    fcheck(BuildScreenLogic.movingSparesExtraction(kind: "NUP", openedInPlace: true, measured: 400_000, size: 3_800_000_000),
           "G2-03-4: external .nup with tiny index keeps moving advice")
    fcheck(BuildScreenLogic.movingSparesExtraction(kind: "NUP", openedInPlace: true),
           "G2-03-4: backward-compatible default keeps moving advice when unmeasured")
    fcheck(BuildScreenLogic.movingSparesExtraction(kind: "XCI", openedInPlace: true, measured: 3_600_000_000, size: 3_800_000_000),
           "G2-03-4: non-NUP keeps moving advice")
    fcheck(!BuildScreenLogic.movingSparesExtraction(kind: "DUMP", openedInPlace: true),
           "G2-03-4: DUMP never spares extraction")
    let preflightSrc = src("Build/PreFlightCard.swift")
    fcheck(preflightSrc.contains("movingSparesExtraction(kind: kind, openedInPlace: openedInPlace, measured: nupBytes, size: item.size, solid: solid.program != nil)"),
           "G2-03-4: PreFlightCard passes measured and size")

    // C2-03-4: PreFlightCard says "shaders au moins" when shaderBytes == 0
    fcheck(preflightSrc.contains("Estimation : jeu extrait \\(byteText(est.game)) · shaders au moins \\(byteText(est.shaders)) · cache de traduction \\(byteText(est.cache)). Libre : \\(byteText(free))."),
           "C2-03-4: PreFlightCard uses 'shaders au moins' when shaderBytes == 0")

    // G2-06-2 (Swift): ResumeBuild records non-SIGKILL signals and adapts alert/banner/log texts
    let resumeSrc = src("System/ResumeBuild.swift")
    let journalSrc = src("Engine/RunJournal.swift")
    fcheck(resumeSrc.contains("Le build s'est interrompu (\\($0)) à \\(note.stageText).")
           && resumeSrc.contains("Dernier build interrompu (\\($0)) : \\(note.display) · Reprendre")
           && resumeSrc.contains("sig="),
           "G2-06-2: ResumeBuild handles signal key and non-memory alert/banner copy")
    fcheck(journalSrc.contains("ResumeBuild.signalName(from: chainLast)"),
           "G2-06-2: RunJournal forwards extracted signal to ResumeBuild.record")

    // G2-15-3: cancelText mentions 2 Go limit without "Garder le cache"
    fcheckEqual(
        BuildScreenLogic.cancelText(stage: 2),
        "Le build s'arrête après le module en cours (parfois une ou deux minutes). Les shaders déjà faits restent dans le cache (jusqu'à 2 Go sans « Garder le cache ») ; tes réglages, sauvegardes et couvertures ne sont pas touchés.",
        "G2-15-3: stage 2 cancelText exact copy"
    )
    fcheckEqual(
        BuildScreenLogic.cancelText(stage: 3),
        "Le build s'arrête après le shader en cours. Les shaders déjà faits restent dans le cache (jusqu'à 2 Go sans « Garder le cache ») ; tes réglages, sauvegardes et couvertures ne sont pas touchés.",
        "G2-15-3: stage 3 cancelText exact copy"
    )

    // G2-15-4: hide Pause and Cancel during reassembly/resign in BuildView and BuildScreen
    let buildViewSrc = src("Build/BuildView.swift")
    let buildScreenSrc = src("Build/BuildScreen.swift")
    fcheck(buildViewSrc.contains("if !chain.lastRunWasReassembly {\n                            smallButton(Text(\"Pause\")")
           && buildViewSrc.contains("smallButton(Text(\"Annuler\")")
           && buildScreenSrc.contains("if !chain.lastRunWasReassembly {\n                        barButton(chain.stopRequest == 1"),
           "G2-15-4: BuildView and BuildScreen hide Pause/Cancel during reassembly")

    // G2-15-5: PartialBuild.keeps(hasSlot: true) preserves already built version
    let partialSrc = src("System/PartialBuild.swift")
    fcheck(partialSrc.contains("static func keeps(hasSlot: Bool) -> String")
           && partialSrc.contains("Les shaders terminés restent dans le cache (jusqu'à 2 Go) ; réglages, sauvegardes et mods ne sont pas touchés. La version déjà construite du jeu est gardée."),
           "G2-15-5: PartialBuild.keeps(hasSlot: true) exact copy")

    // V2-2: with the finished build's stamp in Documents (rebuild paused before the chain), the discard takes nothing that build plays from
    fcheck(partialSrc.contains("if finished, extractIsThis { return Plan(folders: [], files: [], extractIsThis: false) }"),
           "V2-2: PartialBuild.plan leaves a finished build whole")
    fcheck(partialSrc.contains("BuildSlots.hasSlot($0) || BuildSlots.ownsFinishedBuild($0)"), "V2-2: the question says the built version is kept")

    // V2-10: the add-on cache answers for one prod.keys only
    let dlcSheetSrc = src("Library/DLCSheet.swift")
    fcheck(dlcSheetSrc.contains("size: Int64(size), mtime: mtime, keys: Engine.keysStamp())"), "V2-10: DLCStore.cachedInspect is keyed by prod.keys' stamp")

    // G2-15-6: failed auto-resume after rc 131 pauses queue item
    let chainSrc = src("Engine/ChainRunner.swift")
    let queueSrc = src("Engine/BuildQueue.swift")
    fcheck(chainSrc.contains("onAutoResumeFailed?") && queueSrc.contains("func pauseAfterAutoResumeFailure("),
           "G2-15-6: auto-resume failure moves queue item back to .paused")

    // C2-18-2 (Heat + PartialBuild): whenCool accepts titleId/file and forget(titleId:)/forget(file:) cancel matching waiter/ask
    fcheck(heatSrc.contains("func whenCool(_ what: String, titleId: String? = nil, file: String? = nil, cancelled: (() -> Void)? = nil, dropped: (() -> Void)? = nil, _ action: @escaping () -> Void)")
           && heatSrc.contains("func forget(titleId: String)")
           && heatSrc.contains("func forget(file: String)"),
           "C2-18-2: HeatGate exposes titleId/file matching API")
    fcheck(partialSrc.contains("HeatGate.shared.forget(titleId:") && partialSrc.contains("HeatGate.shared.forget(file:"),
           "C2-18-2: PartialBuild calls HeatGate.forget")
    fcheck(heatSrc.components(separatedBy: "        drop { ").count == 3 && queueSrc.contains("dropped: { [weak self] in"),
           "C2-18-2: the queue goes on when the game that waited for the cool-down is deleted")

    // C2-18-3: launch clears all progress notifications and paused-by-system notification
    let appSrc = src("App/HyperCoreApp.swift")
    let notifSrc = src("Engine/ProgressNotification.swift")
    fcheck(notifSrc.contains("func clearAllProgressNotifications()")
           && appSrc.contains("ProgressNotification.shared.clearAllProgressNotifications()")
           && appSrc.contains("BuildQueue.clearPausedBySystem()"),
           "C2-18-3: launch clears stale notifications before ShaderPrep.launch")

    // C2-20-4: BuildQueue.start passes through CertProfileCheck.guardBuild
    fcheck(queueSrc.contains("CertProfileCheck.guardBuild("),
           "C2-20-4: BuildQueue.start guards with CertProfileCheck.guardBuild")

    // C2-25-1: runStart calls retryWhenFree when chain.running is true
    fcheck(queueSrc.contains("if chain.running {\n            retryWhenFree(library: library, chain: chain)"),
           "C2-25-1: BuildQueue.runStart retries when chain is busy")
}


// MARK: - Wave 1-2 Lot B7

private func testWave2LotB7Fixes() {
    // G2-03-1: Rust SplitError::Io emits "(os error N)" without the "OSError:" prefix.
    for line in [
        "stage 3 FAILED: the split failed: Input/output error (os error 5)",
        "stage 3 FAILED: the split failed: No such file or directory (os error 2)",
        "stage 3 FAILED: the split failed: Permission denied (os error 13)",
        "stage 3 FAILED: the split failed: Operation timed out (os error 60)",
    ] {
        fcheckEqual(CrashDoctorLogic.buildCause(line, lastRun: ""), .shaders(kept: false),
                    "G2-03-1: split OS error is retryable: \(line)")
    }
    fcheckEqual(
        CrashDoctorLogic.buildCause("stage 3 FAILED: the split failed: PAK version 4, features 0x8", lastRun: ""),
        .unreadShaders,
        "G2-03-1: unknown shader format remains unreadShaders"
    )
    fcheckEqual(
        CrashDoctorLogic.buildCause("stage 3 FAILED: the split failed: OSError: Input/output error (os error 5)", lastRun: ""),
        .shaders(kept: false),
        "G2-03-1: prefixed OSError remains retryable"
    )

    // G2-15-2: play refusals before entering the chain must not fall through to stale logs.
    fcheck(!CrashDoctorLogic.playReachedTheChain("[app] démarrage refusé : rien à lancer"),
           "G2-15-2: playReachedTheChain rejects pre-chain play refusal")
    fcheck(CrashDoctorLogic.playReachedTheChain("chain run start\nbooting\n"),
           "G2-15-2: playReachedTheChain accepts normal launch log")

    // C2-04-2: [vk] and [gl] shader errors never suggest DM_LIVE_SHADERS.
    fcheck(!CrashDoctorLogic.offersLiveShadersSkip(errors: ["[vk] [RED] shader 0x123 failed"]),
           "C2-04-2: Vulkan shader line does not suggest DM_LIVE_SHADERS")
    fcheck(!CrashDoctorLogic.offersLiveShadersSkip(errors: ["[gl] error: shader compile failed"]),
           "C2-04-2: OpenGL shader line does not suggest DM_LIVE_SHADERS")
    fcheck(CrashDoctorLogic.offersLiveShadersSkip(errors: [
        "[vk] [RED] shader 0x123 failed",
        "nvn: metal shader translation error",
    ]), "C2-04-2: NVN/Metal shader error alongside [vk] still suggests DM_LIVE_SHADERS")
    fcheck(!CrashDoctorLogic.offersLiveShadersSkip(errors: ["general network timeout error"]),
           "C2-04-2: unrelated error does not suggest DM_LIVE_SHADERS")

    // G2-33-2: dedicated disk-full identity write codes map to the disk-full French message.
    fcheck(SideStoreCertImport.isDiskFullStoreError(-100028), "G2-33-2: ENOSPC (-100028) is disk full")
    fcheck(SideStoreCertImport.isDiskFullStoreError(-100069), "G2-33-2: EDQUOT (-100069) is disk full")
    fcheck(!SideStoreCertImport.isDiskFullStoreError(-34018), "G2-33-2: -34018 is not disk full")
    fcheckEqual(
        SideStoreCertImport.diskFullStoreMessage,
        "Pas assez de place pour enregistrer le certificat (.p12) sur cet appareil.",
        "G2-33-2: disk-full message wording"
    )

    // C2-28-1: previously used local update/DLC missing detection (ignoring SuperXCI covered versions).
    fcheckEqual(
        BuiltStateLogic.missingUsedAddOns(
            usedUpdateFile: "Game_v2.nsp", usedUpdateVersion: 131072, hasSeparateUpdate: false,
            baseContainerName: "Game.nsp", baseContainerVersion: nil,
            usedDLCNames: [], availableDLCNames: []
        ),
        ["Game_v2.nsp"],
        "C2-28-1: deleted local update is reported"
    )
    fcheckEqual(
        BuiltStateLogic.missingUsedAddOns(
            usedUpdateFile: nil, usedUpdateVersion: 0, hasSeparateUpdate: false,
            baseContainerName: "Game.nsp", baseContainerVersion: nil,
            usedDLCNames: ["Costume.nsp", "Island.nsp"], availableDLCNames: [], removedDLCNames: ["costume.nsp"]
        ),
        ["Island.nsp"],
        "C2-28-1: a DLC the player took out is not reported, a lost one is"
    )
    fcheckEqual(
        BuiltStateLogic.missingUsedAddOns(
            usedUpdateFile: "Game_v2.nsp", usedUpdateVersion: 131072, hasSeparateUpdate: false,
            baseContainerName: "SuperGame.xci", baseContainerVersion: 131072,
            usedDLCNames: [], availableDLCNames: []
        ),
        [],
        "C2-28-1: SuperXCI with equal embedded version suppresses update alert"
    )
    fcheckEqual(
        BuiltStateLogic.missingUsedAddOns(
            usedUpdateFile: "Game_v2.nsp", usedUpdateVersion: 131072, hasSeparateUpdate: false,
            baseContainerName: "SuperGame.xci", baseContainerVersion: 196608,
            usedDLCNames: [], availableDLCNames: []
        ),
        [],
        "C2-28-1: SuperXCI with newer embedded version suppresses update alert"
    )
    fcheckEqual(
        BuiltStateLogic.missingUsedAddOns(
            usedUpdateFile: "Game_v2.nsp", usedUpdateVersion: 131072, hasSeparateUpdate: false,
            baseContainerName: "SuperGame.xci", baseContainerVersion: 65536,
            usedDLCNames: [], availableDLCNames: []
        ),
        ["Game_v2.nsp"],
        "C2-28-1: SuperXCI with older embedded version still alerts"
    )
    fcheckEqual(
        BuiltStateLogic.missingUsedAddOns(
            usedUpdateFile: "SuperGame.xci", usedUpdateVersion: 0, hasSeparateUpdate: false,
            baseContainerName: "supergame.xci", baseContainerVersion: nil,
            usedDLCNames: [], availableDLCNames: []
        ),
        [],
        "C2-28-1: embedded update recorded as same container does not alert"
    )
    fcheckEqual(
        BuiltStateLogic.missingUsedAddOns(
            usedUpdateFile: "Game_v2.nsp", usedUpdateVersion: 131072, hasSeparateUpdate: true,
            baseContainerName: "Game.nsp", baseContainerVersion: nil,
            usedDLCNames: [], availableDLCNames: []
        ),
        [],
        "C2-28-1: present separate update does not alert"
    )
    fcheckEqual(
        BuiltStateLogic.missingUsedAddOns(
            usedUpdateFile: nil, usedUpdateVersion: 0, hasSeparateUpdate: false,
            baseContainerName: "Game.nsp", baseContainerVersion: nil,
            usedDLCNames: ["DLC_A.nsp", "DLC_B.nsp", ""], availableDLCNames: ["dlc_a.nsp"]
        ),
        ["DLC_B.nsp"],
        "C2-28-1: missing DLC detected case-insensitively"
    )
    fcheckEqual(
        BuiltStateLogic.missingUsedAddOns(
            usedUpdateFile: nil, usedUpdateVersion: 0, hasSeparateUpdate: false,
            baseContainerName: "Game.nsp", baseContainerVersion: nil,
            usedDLCNames: [], availableDLCNames: []
        ),
        [],
        "C2-28-1: empty dlc.used alerts nothing"
    )
    fcheckEqual(
        BuiltStateLogic.missingUsedAddOns(
            usedUpdateFile: nil, usedUpdateVersion: 0, hasSeparateUpdate: false,
            baseContainerName: "Super.xci", baseContainerVersion: 131072,
            usedDLCNames: ["DLC_A.nsp"], availableDLCNames: [], embeddedDLCNames: ["dlc_a.nsp"]
        ),
        [],
        "C2-28-1: embedded DLC suppresses alert"
    )
}


// MARK: - Wave 1-2 Lot B8

private func testWave2LotB8Fixes() {
    // C2-22-1: parseFileConflicts maps winner -> wins: true, loser -> wins: false
    do {
        let tsv = "30FPS\t60FPS\t3\tromfs/speed.bin\nAlpha\tBeta\t1\taoc/1/item.dat\n"
        let parsed = ModsReportLogic.parseFileConflicts(tsv: tsv)
        fcheckEqual(
            parsed["30FPS"],
            [ModsReportLogic.FileConflict(other: "60FPS", wins: true, count: 3, sample: "romfs/speed.bin")],
            "C2-22-1: first mod wins file conflicts"
        )
        fcheckEqual(
            parsed["60FPS"],
            [ModsReportLogic.FileConflict(other: "30FPS", wins: false, count: 3, sample: "romfs/speed.bin")],
            "C2-22-1: second mod loses file conflicts"
        )
        fcheckEqual(
            parsed["Alpha"],
            [ModsReportLogic.FileConflict(other: "Beta", wins: true, count: 1, sample: "aoc/1/item.dat")],
            "C2-22-1: aoc conflict parsed for winner"
        )
        fcheckEqual(
            parsed["Beta"],
            [ModsReportLogic.FileConflict(other: "Alpha", wins: false, count: 1, sample: "aoc/1/item.dat")],
            "C2-22-1: aoc conflict parsed for loser"
        )
        let bad = "\n\tB\t1\tx\nA\tA\t2\ty\nA\tB\t0\tz\nA\tB\tnotanint\tw\nshort\trow\n"
        fcheckEqual(ModsReportLogic.parseFileConflicts(tsv: bad), [:], "C2-22-1: invalid rows ignored")
        let dup = "A\tB\t2\tromfs/1\nB\tA\t1\tromfs/2\n"
        let dupParsed = ModsReportLogic.parseFileConflicts(tsv: dup)
        fcheckEqual(
            dupParsed["A"],
            [ModsReportLogic.FileConflict(other: "B", wins: false, count: 3, sample: "romfs/1")],
            "C2-22-1: conflicting duplicate row counts as lost and sums count"
        )
        fcheckEqual(
            dupParsed["B"],
            [ModsReportLogic.FileConflict(other: "A", wins: false, count: 3, sample: "romfs/1")],
            "C2-22-1: duplicate reverse row sums count and keeps loss"
        )
    }

    // C2-14-2: deleteDisabled blocks deleting code mods in exported player apps only
    do {
        fcheckEqual(ModsReportLogic.deleteDisabled(exportedPlayer: true, hasCode: true), true,
                    "C2-14-2: exported player cannot delete a mod with code")
        fcheckEqual(ModsReportLogic.deleteDisabled(exportedPlayer: true, hasCode: false), false,
                    "C2-14-2: exported player can delete a RomFS/cheat-only mod")
        fcheckEqual(ModsReportLogic.deleteDisabled(exportedPlayer: false, hasCode: true), false,
                    "C2-14-2: main app can delete a mod with code")
        fcheckEqual(ModsReportLogic.deleteDisabled(exportedPlayer: false, hasCode: false), false,
                    "C2-14-2: main app can delete a RomFS/cheat-only mod")
    }

    // C2-13-2: UpdateSelectionLogic.recommendation compares displayed dotted versions numerically before raw version
    do {
        typealias U = UpdateSelectionLogic
        let ocarina = """
        build\tv131072\t1.1.1\tmain=e0f3ccfaf50065ae4ea01eb5aeb13b1a\tsubsdk0=b011\tsdk=1643
        build\tv0\t1.1.3\tmain=b28817987aebb30dd74f48b5868d0847\tsubsdk0=b011\tsdk=1643
        package\tv131072
        """
        fcheckEqual(
            U.recommendation(gameTsv: ocarina, buildIds: ["b28817987aebb30dd74f48b5868d0847"],
                             hasUpdate: false, fileHasUpdate: nil, sourceHasUpdate: false),
            nil,
            "C2-13-2: Ocarina 1.1.3 (v0) does not recommend downgrading to 1.1.1 (v131072)"
        )
        fcheckEqual(
            U.recommendation(gameTsv: ocarina, buildIds: ["b28817987aebb30dd74f48b5868d0847"],
                             hasUpdate: false, fileHasUpdate: false, sourceHasUpdate: false),
            nil,
            "C2-13-2: Ocarina 1.1.3 (v0) with base file present does not recommend downgrading"
        )
        fcheckEqual(
            U.recommendation(gameTsv: ocarina, buildIds: ["e0f3ccfaf50065ae4ea01eb5aeb13b1a"],
                             hasUpdate: false, fileHasUpdate: nil, sourceHasUpdate: false),
            nil,
            "C2-13-2: Ocarina 1.1.1 (v131072) stays quiet like any known updated build"
        )
        fcheckEqual(
            U.recommendation(gameTsv: ocarina, buildIds: [],
                             hasUpdate: false, fileHasUpdate: false, sourceHasUpdate: false),
            U.Recommendation(version: "1.1.3"),
            "C2-13-2: Ocarina 1.0.0 recommends 1.1.3 rather than 1.1.1"
        )
        let ocarinaRev = """
        build\tv0\t1.1.3\tmain=b28817987aebb30dd74f48b5868d0847
        build\tv131072\t1.1.1\tmain=e0f3ccfaf50065ae4ea01eb5aeb13b1a
        """
        fcheckEqual(
            U.recommendation(gameTsv: ocarinaRev, buildIds: [],
                             hasUpdate: false, fileHasUpdate: false, sourceHasUpdate: false),
            U.Recommendation(version: "1.1.3"),
            "C2-13-2: reversed table still recommends 1.1.3"
        )
        let numeric = """
        build\tv65536\t1.10.0\tmain=aaaa
        build\tv131072\t1.2.0\tmain=bbbb
        """
        fcheckEqual(
            U.recommendation(gameTsv: numeric, buildIds: [],
                             hasUpdate: false, fileHasUpdate: false, sourceHasUpdate: false),
            U.Recommendation(version: "1.10.0"),
            "C2-13-2: 1.10.0 beats 1.2.0 numerically"
        )
        let base = "b674eae1de612966e022bca01e300026", upd = "c32b29cb5fba96d9cbae5927951d3589"
        let both = "arch\t32\nbuild\tv131072\t1.0.2\tmain=\(upd)\tsdk=df8e\nbuild\tv0\t1.0.0\tmain=\(base) sdk=8c5b # base\npackage\tv131072\n"
        fcheckEqual(U.recommendation(gameTsv: both, buildIds: [], hasUpdate: false, fileHasUpdate: false, sourceHasUpdate: false),
                    U.Recommendation(version: "1.0.2"), "regression: base recommends 1.0.2")
        fcheckEqual(U.recommendation(gameTsv: both, buildIds: [base.uppercased()], hasUpdate: false, fileHasUpdate: nil, sourceHasUpdate: false),
                    U.Recommendation(version: "1.0.2"), "regression: built base recommends 1.0.2")
        fcheckEqual(U.recommendation(gameTsv: both, buildIds: [upd], hasUpdate: false, fileHasUpdate: false, sourceHasUpdate: false),
                    nil, "regression: updated build recommends nothing")
        fcheckEqual(U.recommendation(gameTsv: "build\tv0\t1.0.0\tmain=\(base)\n", buildIds: [], hasUpdate: false, fileHasUpdate: false, sourceHasUpdate: false),
                    nil, "regression: base-only table recommends nothing")
        fcheckEqual(U.recommendation(gameTsv: "build\tv0\t1.0.0\tmain=\(base)\n", buildIds: [], hasUpdate: false, fileHasUpdate: false, sourceHasUpdate: true),
                    U.Recommendation(version: nil), "regression: base-only table with NAS update recommends unnamed")
        fcheckEqual(U.recommendation(gameTsv: "build\tv65536\tv65536\tmain=11\n", buildIds: [], hasUpdate: false, fileHasUpdate: false, sourceHasUpdate: false),
                    U.Recommendation(version: nil), "regression: raw label stays unnamed")
        fcheckEqual(U.recommendation(gameTsv: "build\tv327680\t1.1.3\tmain=d467f5ad\n", buildIds: ["aa11"], hasUpdate: false, fileHasUpdate: nil, sourceHasUpdate: false),
                    nil, "regression: unlisted build with unknown file makes no guess")
    }
}


// MARK: - Wave 3 Reprises & C2-27-1

private func makeSyntheticTar(entries: [(path: String, body: Data)]) -> Data {
    var out = Data()
    for entry in entries {
        var hdr = Data(count: 512)
        let nameBytes = Array(entry.path.utf8.prefix(100))
        hdr.replaceSubrange(0..<nameBytes.count, with: nameBytes)
        let sizeStr = String(format: "%011o", entry.body.count) + "\0"
        let sizeBytes = Array(sizeStr.utf8)
        hdr.replaceSubrange(124..<(124 + sizeBytes.count), with: sizeBytes)
        hdr[156] = 0x30 // '0' regular file
        let ustar = Array("ustar\0".utf8)
        hdr.replaceSubrange(257..<(257 + ustar.count), with: ustar)
        hdr[263] = 0x30; hdr[264] = 0x30
        out.append(hdr)
        out.append(entry.body)
        let rem = entry.body.count % 512
        if rem != 0 { out.append(Data(count: 512 - rem)) }
    }
    out.append(Data(count: 1024))
    return out
}

private func testWave3Reprises() {
    // C2-28-1: DLC matching compares bracketed TitleID ([0100...] / [0400...], 16 hex, case-insensitive) before filename.
    fcheckEqual(
        BuiltStateLogic.missingUsedAddOns(
            usedUpdateFile: nil, usedUpdateVersion: 0, hasSeparateUpdate: false,
            baseContainerName: "Game.nsp", baseContainerVersion: nil,
            usedDLCNames: ["My DLC [0100AABBCCDDEEFF][v0].nsp"],
            availableDLCNames: ["My DLC [0100AABBCCDDEEFF][v65536].nsp"]
        ),
        [],
        "C2-28-1: updated DLC [0100...][v65536] satisfies [0100...][v0]"
    )
    fcheckEqual(
        BuiltStateLogic.missingUsedAddOns(
            usedUpdateFile: nil, usedUpdateVersion: 0, hasSeparateUpdate: false,
            baseContainerName: "Game.nsp", baseContainerVersion: nil,
            usedDLCNames: ["DLC [0400AABBCCDDEEFF][v0].nsp"],
            availableDLCNames: ["Renamed [0400aabbccddeeff][v131072].nsp"]
        ),
        [],
        "C2-28-1: [0400...] TitleID match is case-insensitive across rename"
    )
    fcheckEqual(
        BuiltStateLogic.missingUsedAddOns(
            usedUpdateFile: nil, usedUpdateVersion: 0, hasSeparateUpdate: false,
            baseContainerName: "Game.nsp", baseContainerVersion: nil,
            usedDLCNames: ["DLC [0100AABBCCDDEEFF][v0].nsp"],
            availableDLCNames: ["DLC [0100112233445566][v0].nsp"]
        ),
        ["DLC [0100AABBCCDDEEFF][v0].nsp"],
        "C2-28-1: different TitleID still alerts"
    )
    fcheckEqual(
        BuiltStateLogic.missingUsedAddOns(
            usedUpdateFile: nil, usedUpdateVersion: 0, hasSeparateUpdate: false,
            baseContainerName: "Game.nsp", baseContainerVersion: nil,
            usedDLCNames: ["DLC [0100AABBCCDDEEFF][v0].nsp"],
            availableDLCNames: ["Other.nsp"]
        ),
        ["DLC [0100AABBCCDDEEFF][v0].nsp"],
        "C2-28-1: bracketed used DLC with unbracketed available alerts"
    )
    fcheckEqual(
        BuiltStateLogic.missingUsedAddOns(
            usedUpdateFile: nil, usedUpdateVersion: 0, hasSeparateUpdate: false,
            baseContainerName: "Game.nsp", baseContainerVersion: nil,
            usedDLCNames: ["DLC_A.nsp", "DLC_B.nsp", ""],
            availableDLCNames: ["dlc_a.nsp"]
        ),
        ["DLC_B.nsp"],
        "C2-28-1: names without TitleID fall back to filename"
    )

    // G2-07-1: rejected SHA-256 list prevents re-download loops for legacy apple10_only packs without sidecar flag.
    let fp = "0123456789abcdef"
    let tid = "0100AABBCCDDEEFF"
    let sha = String(repeating: "a", count: 64)
    let sha2 = String(repeating: "b", count: 64)
    let preKey = ShaderPackSyncLogic.key(titleID: tid, chain: "da51882ee408", profile: "classic_v1", compilerFP: fp, airEmit: true, apple10Only: false)!
    let legacySummary = ShaderPackSyncLogic.summary(
        packTxt: "chain\tda51882ee408\nmade\ton this device, 2026-12-28T00:00:00Z\nshaders\t10\nair_emit\t1\nair_emit_fp\t\(fp)\n",
        entries: [("pack.txt", 100), ("shader_map.tsv", 400)]
    )!
    let legacyMeta = ShaderPackSyncLogic.meta(for: preKey, summary: legacySummary, tarSize: 500, sha256: sha)
    fcheckEqual(
        ShaderPackSyncLogic.pullDecision(key: preKey, local: nil, remote: legacyMeta, remoteTarSize: 500, rejectedHashes: []),
        .pull,
        "G2-07-1: legacy meta without apple10_only flag pulls before rejection"
    )
    fcheckEqual(
        ShaderPackSyncLogic.pullDecision(key: preKey, local: nil, remote: legacyMeta, remoteTarSize: 500, rejectedHashes: [sha]),
        .rejected,
        "G2-07-1: rejected SHA-256 skips re-download"
    )
    var hashes: [String] = []
    hashes = ShaderPackSyncLogic.recordRejectedHash(sha.uppercased(), in: hashes)
    hashes = ShaderPackSyncLogic.recordRejectedHash("not-a-sha", in: hashes)
    hashes = ShaderPackSyncLogic.recordRejectedHash(sha2, in: hashes)
    hashes = ShaderPackSyncLogic.recordRejectedHash(sha, in: hashes)
    fcheckEqual(hashes, [sha2, sha], "G2-07-1: recordRejectedHash normalizes, ignores invalid, and deduplicates")
    fcheckEqual(
        ShaderPackSyncLogic.parseRejectedHashes(ShaderPackSyncLogic.formatRejectedHashes(hashes) + "invalid\n"),
        [sha2, sha],
        "G2-07-1: parse/format roundtrip preserves valid hashes"
    )
    let manyHashes = (0..<(ShaderPackSyncLogic.maxRejectedHashes + 10)).map { String(format: "%064x", $0) }
    fcheckEqual(
        ShaderPackSyncLogic.parseRejectedHashes(manyHashes.joined(separator: "\n")).count,
        ShaderPackSyncLogic.maxRejectedHashes,
        "G2-07-1: rejected hash list is bounded"
    )

    // G2-07-1: tarPackIsApple10Only inspects <TID>/pack.txt inside an uncompressed tar without full load.
    let tmpDir = FileManager.default.temporaryDirectory.appendingPathComponent("reprises-g2071-\(UUID().uuidString)", isDirectory: true)
    try? FileManager.default.createDirectory(at: tmpDir, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: tmpDir) }
    let a10Tar = tmpDir.appendingPathComponent("a10.shaders.tar")
    try? makeSyntheticTar(entries: [
        ("\(tid)/shader_map.tsv", Data(repeating: 0x41, count: 700)),
        ("\(tid)/pack.txt", Data("chain\tda51882ee408\napple10_only\t1\n".utf8)),
    ]).write(to: a10Tar)
    fcheck(ShaderPackSyncLogic.tarPackIsApple10Only(at: a10Tar), "G2-07-1: tar with apple10_only=1 detected")
    let univTar = tmpDir.appendingPathComponent("univ.shaders.tar")
    try? makeSyntheticTar(entries: [
        ("\(tid)/pack.txt", Data("chain\tda51882ee408\napple10_only\t0\n".utf8)),
    ]).write(to: univTar)
    fcheck(!ShaderPackSyncLogic.tarPackIsApple10Only(at: univTar), "G2-07-1: tar with apple10_only=0 allowed")

    // C2-27-1: Apple9TableLogic parsing, missing file tolerance, and device gating.
    let tableText = """
    # games requiring Apple9 (A17 Pro / M3)
    0100dead00001234 # inline comment

    0400BEEF00005678
    invalid-id
    """
    let table = Apple9TableLogic.parse(tableText)
    fcheckEqual(table, ["0100DEAD00001234", "0400BEEF00005678"], "C2-27-1: parse tolerates comments, whitespace, case, and skips invalid lines")
    fcheck(Apple9TableLogic.needsNotice(titleID: "0100dead00001234", table: table, supportsApple9: false), "C2-27-1: listed game on pre-Apple9 shows notice")
    fcheck(!Apple9TableLogic.needsNotice(titleID: "0100DEAD00001234", table: table, supportsApple9: true), "C2-27-1: listed game on Apple9+ hides notice")
    fcheck(!Apple9TableLogic.needsNotice(titleID: "0100DEAD00001234", table: table, supportsApple9: nil), "C2-27-1: unknown GPU hides notice")
    fcheck(!Apple9TableLogic.needsNotice(titleID: "0100000000000001", table: table, supportsApple9: false), "C2-27-1: unlisted game hides notice")
    fcheckEqual(Apple9TableLogic.load(bundleURL: tmpDir), [], "C2-27-1: missing dm/games/apple9.txt returns empty set")
    let gamesDir = tmpDir.appendingPathComponent("dm/games", isDirectory: true)
    try? FileManager.default.createDirectory(at: gamesDir, withIntermediateDirectories: true)
    try? Data("0100DEAD00001234 # test\n".utf8).write(to: gamesDir.appendingPathComponent("apple9.txt"))
    fcheckEqual(Apple9TableLogic.load(bundleURL: tmpDir), ["0100DEAD00001234"], "C2-27-1: load reads dm/games/apple9.txt")
}

// MARK: - Wave 3 Lot B9

private func testWave3LotB9Fixes() {
    let here = URL(fileURLWithPath: #filePath)
    let dir = here.deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("HyperCore", isDirectory: true)
    func readSrc(_ rel: String) -> String {
        (try? String(contentsOf: dir.appendingPathComponent(rel), encoding: .utf8)) ?? ""
    }

    let bridge = readSrc("Engine/InGameLiveBridge.swift")
    let prefsCard = readSrc("Settings/GlobalPlayPrefsCard.swift")
    let settingsHome = readSrc("Settings/SettingsHome.swift")
    let storageView = readSrc("Settings/ObsidianStorageView.swift")

    // G2-09-2: DM_SHOW_FPS="1" must override play_show_fps=0 (not only "0").
    fcheck(
        bridge.contains("if envVal == \"0\" { return .off }") && bridge.contains("if envVal == \"1\" { return .fps }"),
        "G2-09-2: InGameLiveBridge.resolveCounterMode handles both DM_SHOW_FPS=0 and DM_SHOW_FPS=1"
    )
    fcheck(
        bridge.contains("return resolveCounterMode("),
        "G2-09-2: currentCounterMode delegates to resolveCounterMode"
    )

    // G2-09-3: Single shared reader for global show FPS across SettingsHome, GlobalPlayPrefsCard, and InGameLiveBridge.
    fcheck(
        bridge.contains("static func effectiveGlobalShowFps(globalVal: Bool?, legacyUserDefault: Bool?) -> Bool")
            && bridge.contains("globalVal ?? legacyUserDefault ?? true"),
        "G2-09-3: InGameLiveBridge defines shared effectiveGlobalShowFps fallback"
    )
    fcheck(
        prefsCard.contains("@State private var showFps = InGameLiveBridge.effectiveGlobalShowFps()")
            && prefsCard.contains("showFps = InGameLiveBridge.effectiveGlobalShowFps()"),
        "G2-09-3: GlobalPlayPrefsCard uses InGameLiveBridge.effectiveGlobalShowFps()"
    )
    fcheck(
        settingsHome.contains("@State private var playShowFps = InGameLiveBridge.effectiveGlobalShowFps()")
            && settingsHome.contains("playShowFps = InGameLiveBridge.effectiveGlobalShowFps()"),
        "G2-09-3: SettingsHome uses InGameLiveBridge.effectiveGlobalShowFps()"
    )

    // G2-11-2 (UI): virtual Switch 2 mouse toggle stays outside sw2Controllers group.
    func blockBody(in text: String, startingAt marker: String) -> Substring? {
        guard let start = text.range(of: marker),
              let open = text[start.lowerBound...].firstIndex(of: "{") else { return nil }
        var depth = 0
        var idx = open
        while idx < text.endIndex {
            let ch = text[idx]
            if ch == "{" { depth += 1 }
            else if ch == "}" {
                depth -= 1
                if depth == 0 { return text[open...idx] }
            }
            idx = text.index(after: idx)
        }
        return nil
    }
    if let gBlock = blockBody(in: prefsCard, startingAt: "if sw2Controllers {") {
        fcheck(!gBlock.contains("GlobalPlayPrefsLogic.virtualNmouseKey"),
               "G2-11-2: GlobalPlayPrefsCard keeps virtualNmouse outside if sw2Controllers")
        fcheck(prefsCard.contains("GlobalPlayPrefsLogic.virtualNmouseKey"),
               "G2-11-2: GlobalPlayPrefsCard still renders virtualNmouse")
    } else {
        fcheck(false, "G2-11-2: GlobalPlayPrefsCard missing if sw2Controllers block")
    }
    if let sBlock = blockBody(in: settingsHome, startingAt: "if playSw2Controllers || searching {") {
        fcheck(!sBlock.contains("GlobalPlayPrefsLogic.virtualNmouseKey"),
               "G2-11-2: SettingsHome keeps virtualNmouse outside if playSw2Controllers")
        fcheck(settingsHome.contains("switchRow(\"Souris virtuelle Switch 2\""),
               "G2-11-2: SettingsHome still renders Souris virtuelle Switch 2")
    } else {
        fcheck(false, "G2-11-2: SettingsHome missing if playSw2Controllers block")
    }

    // C2-03-7: shader cache clear confirmation warns when a build is paused in both SettingsHome and ObsidianStorageView.
    fcheck(
        settingsHome.contains("message: { Text(clearCacheMessage) }")
            && settingsHome.contains("Storage.shaderCachePausedWarning"),
        "C2-03-7: SettingsHome appends Storage.shaderCachePausedWarning to shader cache alert"
    )
    fcheck(
        storageView.contains("if cat?.kind == .shaders, let warning = Storage.shaderCachePausedWarning")
            && storageView.contains("if deletingEntry?.id == \"shader:cache\", let warning = Storage.shaderCachePausedWarning"),
        "C2-03-7: ObsidianStorageView warns on both category clear and shader:cache delete"
    )

    // G2-31-3: TurboToggleLogic saves and restores prior shader_minify and pipelined_metal_prep.
    fcheck(
        settingsHome.contains("enum TurboToggleLogic {")
            && settingsHome.contains("TurboToggleLogic.toggle(")
            && settingsHome.contains("TurboToggleLogic.savePrev(")
            && settingsHome.contains("TurboToggleLogic.clearPrev()"),
        "G2-31-3: SettingsHome uses TurboToggleLogic to save, restore, and clear prior state"
    )
}

// MARK: - Wave 3 Lot B10

private func testWave3LotB10Fixes() {
    let root = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()
        .deletingLastPathComponent()
        .appendingPathComponent("HyperCore", isDirectory: true)
    func readSrc(_ rel: String) -> String {
        (try? String(contentsOf: root.appendingPathComponent(rel), encoding: .utf8)) ?? ""
    }

    // G2-33-1: RemoteCoverIndex.matches prioritizes byTitle and excludes homonyms with another known titleId
    do {
        let a = "0100AAAA00000000"
        let b = "0100BBBB00000000"
        let c = "0100CCCC00000000"
        let files: [(name: String, titleId: String?)] = [
            ("Game.nsp", nil),
            ("GAME.NSP", b),
            ("Other [0100AAAA00000000].xci", nil),
            ("game.nsp", a),
            ("game.nsp", "0100dddd00000000"),
            ("Other [0100CCCC00000000].nsp", "")
        ]
        let idx = RemoteCoverIndex(files)
        fcheckEqual(idx.matches(name: "Game.nsp", titleId: a), [2, 3, 0], "G2-33-1: titleId A prefers byTitle then untitled homonym, excludes B/D")
        fcheckEqual(idx.matches(name: "game.nsp", titleId: c), [5, 0], "G2-33-1: titleId C prefers filename-parsed match then untitled homonym")
        fcheckEqual(idx.matches(name: "game.nsp", titleId: "0100EEEE00000000"), [0], "G2-33-1: unknown requested titleId keeps untitled homonym only")
        fcheckEqual(idx.matches(name: "game.nsp", titleId: nil), [0, 1, 3, 4], "G2-33-1: nil titleId keeps all homonyms in list order")
        fcheckEqual(idx.matches(name: "game.nsp", titleId: ""), [0, 1, 3, 4], "G2-33-1: empty titleId keeps all homonyms in list order")
    }

    // G2-32-2: LibraryStore uses bounded LRU + scan pruning
    do {
        let store = readSrc("Engine/LibraryStore.swift")
        fcheck(!store.contains("removeAll(keepingCapacity: true)"), "G2-32-2: LibraryStore has no full-cache removeAll wipes")
        fcheck(store.contains("BoundedScanCache<NupHeadCacheKey, Engine.NupHead>(countLimit: 1024, costLimit: 64 << 20)"), "G2-32-2: nupHeadCache uses bounded count and byte limits")
        fcheck(store.contains("BoundedScanCache<MetaCacheKey, PackageMeta?>(countLimit: 2048)"), "G2-32-2: metaCache uses bounded LRU cache")
        fcheck(store.contains("BoundedScanCache<FileIdCacheKey, String?>(countLimit: 2048)"), "G2-32-2: fileIdCache uses bounded LRU cache")
        fcheck(store.contains("BoundedScanCache<DumpCacheKey, (titleId: String?, size: Int64)>(countLimit: 512)"), "G2-32-2: dumpCache uses bounded LRU cache")
        fcheck(store.contains("Self.pruneScanCaches(presentPaths: presentPaths, inRoots: scannedRoots, currentKeys: keysStamp)"), "G2-32-2: scanImportsOffMain prunes missing files after scan")
    }

    // G2-32-3: IncomingFileRouter.handle applies PickedFileLogic.isAdopted before openInPlace bookmarking
    do {
        let router = readSrc("System/IncomingFileRouter.swift")
        fcheck(router.contains("PickedFileLogic.isAdopted(relativePath: String(stdPath.dropFirst(docsPrefix.count)), isFolder: isDumpDir)"), "G2-32-3: IncomingFileRouter.handle checks PickedFileLogic.isAdopted")
    }

    // G2-32-4: scanPendingInbox re-stages normalization items with in-flight deduplication
    do {
        let router = readSrc("System/IncomingFileRouter.swift")
        fcheck(!router.contains("guard !Self.needsNormalization(url) else { return false }"), "G2-32-4: scanPendingInbox does not silently skip needsNormalization entries")
        fcheck(router.contains("activeStagingSources") && router.contains("Self.beginStagingSource(url)") && router.contains("Self.endStagingSource(url)"), "G2-32-4: stageForNormalization tracks active staging sources under lock with defer cleanup")
        fcheck(router.contains("self.stageForNormalization(url: url, inInbox: true)"), "G2-32-4: scanPendingInbox re-stages stranded Inbox normalization entries")
    }

    // G2-32-5: VoiceOver labels and button traits on landscape covers and GridView cards
    do {
        let land = readSrc("Library/ConsoleLandscapeLibraryView.swift")
        fcheck(land.contains(".accessibilityElement(children: .combine)")
               && land.contains(".accessibilityLabel(item.name)")
               && land.contains(".accessibilityAddTraits(sel ? [.isButton, .isSelected] : .isButton)"),
               "G2-32-5: ConsoleLandscapeLibraryView exposes combine, label, and button/selected traits")
        let lib = readSrc("Library/LibraryView.swift")
        fcheck(lib.contains("Button { shelf.sheet = item } label:")
               && lib.contains(".accessibilityValue(meta)")
               && lib.contains(".accessibilityAddTraits(.isButton)"),
               "G2-32-5: GridView wraps card header in an accessible button separate from gridButtons")
    }

    // G2-32-6: Empty library buttons invoke shelf.addFile(library: library) (N149 flow)
    do {
        let lib = readSrc("Library/LibraryView.swift")
        let land = readSrc("Library/ConsoleLandscapeLibraryView.swift")
        fcheck(lib.contains("CapsuleButton(title: \"Ajouter un jeu\", symbol: \"plus\", height: 48) { shelf.addFile(library: library) }"), "G2-32-6: portrait empty library opens addFile directly")
        fcheck(land.contains("shelf.addFile(library: library)"), "G2-32-6: landscape empty library opens addFile directly")
    }

    // G2-35-3 + R15-M08: RemoteCovers.localKey incorporates valid titleId, migrates legacy filename-only cache files
    do {
        let rc = readSrc("Engine/RemoteCovers.swift")
        fcheck(rc.contains("nonisolated static func localKey(forFileName name: String, titleId: String? = nil) -> String"), "G2-35-3: localKey accepts optional titleId")
        fcheck(rc.contains("persistCover(remoteIcon, forFileName: name, titleId: effectiveTid, notify: false)"), "G2-35-3: icon persists fallback remote cover using effectiveTid")
        fcheck(rc.contains("let k = Self.localKey(forFileName: fileName, titleId: tid)"), "G2-35-3: scanLocalImports computes titleId-aware cache key")
        fcheck(rc.contains("LocalCoverMigrationLogic.migrateLegacyCover(in: Self.dir, from: legacy, to: k)"), "R15-M08: RemoteCovers migrates legacy local covers")

        let fm = FileManager.default
        let dir = fm.temporaryDirectory.appendingPathComponent("cover-migrate-\(UUID().uuidString)", isDirectory: true)
        try! fm.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: dir) }

        // 1. Missing legacy file -> nil
        fcheck(LocalCoverMigrationLogic.migrateLegacyCover(in: dir, from: "local-old", to: "local-new") == nil, "R15-M08: nil when no legacy cover exists")
        // 2. Legacy exists -> moved to new key, legacy removed
        let jpg = Data([0xFF, 0xD8, 0xFF, 0xE0, 0x01, 0x02])
        try! jpg.write(to: dir.appendingPathComponent("local-old.jpg"))
        let moved = LocalCoverMigrationLogic.migrateLegacyCover(in: dir, from: "local-old", to: "local-new")
        fcheckEqual(moved?.lastPathComponent, "local-new.jpg", "R15-M08: migrates legacy cover to new key")
        fcheck(!fm.fileExists(atPath: dir.appendingPathComponent("local-old.jpg").path), "R15-M08: legacy cover file removed after migration")
        fcheckEqual(try? Data(contentsOf: dir.appendingPathComponent("local-new.jpg")), jpg, "R15-M08: migrated bytes intact")
        // 3. Both exist -> preserves new cover, deletes orphan legacy file
        let newer = Data([0xFF, 0xD8, 0xFF, 0xE1, 0x09])
        try! newer.write(to: dir.appendingPathComponent("local-new.jpg"))
        try! jpg.write(to: dir.appendingPathComponent("local-old.jpg"))
        let kept = LocalCoverMigrationLogic.migrateLegacyCover(in: dir, from: "local-old", to: "local-new")
        fcheckEqual(kept?.lastPathComponent, "local-new.jpg", "R15-M08: keeps existing new cover when both exist")
        fcheck(!fm.fileExists(atPath: dir.appendingPathComponent("local-old.jpg").path), "R15-M08: cleans up orphan legacy file")
        fcheckEqual(try? Data(contentsOf: dir.appendingPathComponent("local-new.jpg")), newer, "R15-M08: existing new cover bytes untouched")
        // 4. Same key -> no-op
        fcheck(LocalCoverMigrationLogic.migrateLegacyCover(in: dir, from: "local-new", to: "local-new") == nil, "R15-M08: same key is a no-op")
    }
}

// MARK: - Wave 3 Lot B11

private func testWave3LotB11Fixes() {
    let root = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()
        .deletingLastPathComponent()
        .appendingPathComponent("HyperCore", isDirectory: true)
    func readSrc(_ rel: String) -> String {
        (try? String(contentsOf: root.appendingPathComponent(rel), encoding: .utf8)) ?? ""
    }

    // C2-09-2: live tests on SessionHistory.batteryByFps (compiled by gate-swift-tests.sh)
    do {
        func s(_ t: Double, dur: Int, bat: (Double, Double), fps: String = "30", charging: Bool = false, paused: Bool? = nil) -> SessionSummary {
            SessionSummary(startedAt: Date(timeIntervalSince1970: t), durationSec: dur, avgFps: 30, avgGpuMs: nil, peakThermalRaw: 0, peakMemMB: 0,
                           batteryStart: bat.0, batteryEnd: bat.1, charging: charging, settings: ["fps": fps], build: "b", mods: "m", trial: nil,
                           fpsEffective: fps, paused: paused)
        }
        let under10 = SessionHistory.batteryByFps([
            s(0, dur: 1800, bat: (0.80, 0.75)),
            s(1, dur: 1800, bat: (0.75, 0.75)),
        ])
        fcheckEqual(under10.isEmpty, true, "C2-09-2: under 10% total loss is hidden")

        let mixed = SessionHistory.batteryByFps([
            s(0, dur: 1800, bat: (0.80, 0.75)),
            s(1, dur: 1800, bat: (0.75, 0.75)),
            s(2, dur: 1800, bat: (0.75, 0.70)),
            s(3, dur: 1800, bat: (0.70, 0.70)),
        ])
        fcheckEqual(mixed.count, 1, "C2-09-2: one cap group returned")
        fcheckEqual(mixed[0].sessions, 4, "C2-09-2: 0%-loss sessions are counted")
        fcheck(abs(mixed[0].perHour - 5.0) < 0.001, "C2-09-2: 10% over 2h = 5 %/h")

        let exact10 = SessionHistory.batteryByFps([s(0, dur: 3600, bat: (0.9, 0.8))])
        fcheck(exact10.count == 1 && abs(exact10[0].perHour - 10.0) < 0.001, "C2-09-2: 0.9 -> 0.8 (10%) passes IEEE 754 threshold")

        let filtered = SessionHistory.batteryByFps([
            s(0, dur: 3600, bat: (0.9, 0.8)),
            s(1, dur: 3600, bat: (0.5, 0.7)),
            s(2, dur: 3600, bat: (0.9, 0.6), charging: true),
            s(3, dur: 3600, bat: (0.9, 0.6), paused: true),
            s(4, dur: 600, bat: (0.9, 0.6)),
        ])
        fcheck(filtered.count == 1 && filtered[0].sessions == 1 && abs(filtered[0].perHour - 10.0) < 0.001,
               "C2-09-2: end > start, charging, paused and short sessions are ignored")

        let perf = readSrc("Engine/PerfLog.swift")
        fcheck(perf.contains("Self.capturedBatteryStart(existing: existingStart, fps: fps, level: level)"),
               "C2-09-2: PerfLog captures batteryStart on first fps > 0 sample")
    }

    // G2-29-2 & C2-27-2: BootOverlay foreground clock and scrollable body with pinned action buttons
    do {
        let boot = readSrc("App/BootOverlay.swift")
        fcheck(boot.contains("struct BootActiveClock {") && boot.contains("clock.pause()") && boot.contains("clock.advance("),
               "G2-29-2: BootOverlay uses BootActiveClock with bounded foreground ticks")
        fcheck(boot.contains("ScrollView(.vertical") && boot.contains("GeometryReader") && boot.contains(".layoutPriority(1)"),
               "C2-27-2: BootOverlay bounds body in ScrollView while keeping Fermer/Passer pinned")
    }

    // G2-34-2: BootRefill stops second worker on serious/critical thermal state
    do {
        let refill = readSrc("Engine/BootRefill.swift")
        fcheck(refill.contains("shouldSecondWorkerStop(workerIndex:") && refill.contains("ProcessInfo.processInfo.thermalState"),
               "G2-34-2: BootRefill re-checks thermalState and stops secondary worker")
    }

    // C2-07-1: GameAudioSession mixes when muted as well as when mix is enabled
    do {
        let audio = readSrc("App/GameAudioSession.swift")
        fcheck(audio.contains("|| Self.muteWanted(") && audio.contains("[.mixWithOthers]") && audio.contains("DM_AUDIO_MUTE"),
               "C2-07-1: GameAudioSession mixes when game audio is muted")
    }
}

/// The room on the storage: the engine's stop line, the question before playing, the window's one time and its texts in every language.
private func testDiskRoom() {
    typealias L = DiskRoomLogic
    // the lines of an iPhone 15 Pro (Mario Kart World, three stops)
    func line(_ free: String, _ shown: String) -> String {
        "[dm] [RED] [mem] guest file: \(free) GB free on its disk (\(shown) with what the system can purge), 1.2 GB of it still to be taken by dirty pages: under 2.0 GB left, stopping the game"
    }
    let goingOn = "[dm] [mem] guest file: 2.9 GB free on its disk, less 1.3 GB for dirty pages, is under 2.0 GB, but 21.8 GB with what the system can purge: going on (stopping under 1.0 GB of f_bavail)"
    fcheckEqual(L.stopFigures(guestLog: goingOn + "\n" + line("2.2", "19.7") + "\n"), L.StopFigures(free: 2.2, shown: 19.7), "disk: the figures of the stop line")
    fcheckEqual(L.stopFigures(guestLog: line("1.4", "19.0") + "\n" + line("1.8", "19.3") + "\n[dm] after"), L.StopFigures(free: 1.8, shown: 19.3), "disk: the last stop line")
    fcheckEqual(L.stopFigures(guestLog: line("1.0", "2.9")), L.StopFigures(free: 1.0, shown: nil), "disk: no word about iOS without a clear gap")
    fcheckEqual(L.stopFigures(guestLog: line("1.0", "3.0"))?.shown, 3.0, "disk: the clear gap starts at 2 GB")
    fcheckEqual(L.stopFigures(guestLog: line("0.9", "-0.0")), L.StopFigures(free: 0.9, shown: nil), "disk: the purgeable space could not be read")
    fcheck(L.stopFigures(guestLog: goingOn) == nil && L.stopFigures(guestLog: "") == nil, "disk: no stop line, no figures")

    fcheck(L.bytes(engineGB: 2.2) == 2_362_232_013 && L.bytes(engineGB: 19.7) == 21_152_713_933, "disk: the log's GB are 2^30 bytes")

    let gib: UInt64 = 1 << 30
    let free = { (g: Double) in Int64(g * Double(1 << 30)) }
    fcheckEqual(L.shortfall(files: true, pool: 9 * gib, free: free(4.3)), Int64(11 * gib) - free(4.3), "disk: a 9 GB pool with 4.3 GB free asks, for the whole pool")
    fcheck(L.shortfall(files: true, pool: 9 * gib, free: free(7)) == nil, "disk: 7 GB free, over the minimum and half the pool: no question")
    fcheck(L.shortfall(files: true, pool: 9 * gib, free: free(6.5)) == nil, "disk: the minimum and half the pool exactly")
    fcheckEqual(L.shortfall(files: true, pool: 9 * gib, free: free(6.5) - 1), Int64(11 * gib) - free(6.5) + 1, "disk: one byte under asks")
    // recu1: a 3.21 GB pool that stays anonymous memory
    fcheck(L.shortfall(files: false, pool: 3 * gib, free: 0) == nil && L.shortfall(files: nil, pool: 9 * gib, free: 0) == nil, "disk: memory not in files: never a question")
    fcheck(L.shortfall(files: true, pool: 9 * gib, free: -1) == nil && L.shortfall(files: true, pool: 0, free: 0) == nil, "disk: an unread figure asks nothing")

    fcheck(L.shouldTell(diskFull: true, told: false), "disk: the window after the engine's stop")
    fcheck(!L.shouldTell(diskFull: true, told: true) && !L.shouldTell(diskFull: false, told: false), "disk: once, and only for that stop")

    // the wiring: the text of a source file from `from` to `to`
    let app = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("HyperCore")
    func slice(_ rel: String, from: String, to: String) -> String {
        let src = (try? String(contentsOf: app.appendingPathComponent(rel), encoding: .utf8)) ?? ""
        guard let a = src.range(of: from), let b = src.range(of: to, range: a.upperBound..<src.endIndex) else { return "" }
        return String(src[a.lowerBound..<b.lowerBound])
    }
    let shelf = slice("Library/Shelf.swift", from: "private func goPlay(", to: "func hide(_ item: ShelfItem)")
    fcheck(shelf.contains("DiskRoom.guardPlay(g, cancelled:"), "disk: « Jouer » goes through the question")
    let relaunch = slice("App/RootView.swift", from: "private func consumePendingRelaunchIfReady()", to: "private func checkNasSaves()")
    fcheck(relaunch.contains("shelf.playing = game") && !relaunch.contains("DiskRoom") && !relaunch.contains("shelf.play("), "disk: a direct relaunch is not held by the question")
    let launch = slice("Library/LibraryView.swift", from: "enum LaunchRecovery", to: "struct LibraryView: View")
    fcheck(launch.contains("DiskRoom.tellStop(verdict)") && launch.contains("return nil\n        }\n        return verdict.flatMap"), "disk: the library's line does not double the window")
    let room = slice("System/DiskRoom.swift", from: "enum DiskRoom", to: "static func guardPlay(")
    fcheck(room.contains("fs.f_bavail") && !room.contains("= Engine.freeBytes"), "disk: the space really free, not what iOS can purge")

    // Point 2 (reunion32): multi-MB guest log (> 64 KiB) keeps the stop figures for this PID and never takes another run's.
    let tmpDir = FileManager.default.temporaryDirectory.appendingPathComponent("ibnx-diskroom-\(UUID().uuidString)")
    try? FileManager.default.createDirectory(at: tmpDir, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: tmpDir) }
    func writeTemp(_ name: String, _ text: String) -> URL {
        let u = tmpDir.appendingPathComponent(name)
        try? text.write(to: u, atomically: true, encoding: .utf8)
        return u
    }
    let filler = String(repeating: "[dm] frame tick 16.6 ms — normal play log line padding for multi-megabyte guest log test\n", count: 1500) // ~135 KiB > 64 KiB
    let bigLog = writeTemp("big.log", "==== guest output, pid 4242 ====\n" + filler + line("1.4", "19.0") + "\n")
    fcheckEqual(L.stopFigures(guestLogURL: bigLog, pid: 4242), L.StopFigures(free: 1.4, shown: 19.0), "disk: multi-MB (> 64 KiB) guest log still finds stop figures for matching PID")
    fcheck(L.stopFigures(guestLogURL: bigLog, pid: 9999) == nil, "disk: multi-MB guest log never attributes figures to another PID")
    let bigTailOnly = String(decoding: (try? Data(contentsOf: bigLog))?.suffix(64 * 1024) ?? Data(), as: UTF8.self)
    fcheck(CrashSignature.guestSection(bigTailOnly, pid: 4242) == nil, "disk: CrashSignature.guestSection stays unchanged on 64 KiB tail without banner")

    let otherBefore = writeTemp("other-before.log", "==== guest output, pid 1111 ====\n" + line("1.1", "18.0") + "\n==== guest output, pid 2222 ====\n[dm] clean play\n")
    fcheck(L.stopFigures(guestLogURL: otherBefore, pid: 2222) == nil, "disk: never reads figures from an earlier run's section")
    fcheck(L.stopFigures(guestLogURL: otherBefore, pid: 1111) == nil, "disk: never reads figures once another PID ran afterwards")

    // Banner straddling the 64 KiB chunk boundary
    let padBefore = String(repeating: "x", count: 65520)
    let splitLog = writeTemp("split.log", padBefore + "\n==== guest output, pid 7777 ====\n" + filler + line("1.7", "15.2") + "\n")
    fcheckEqual(L.stopFigures(guestLogURL: splitLog, pid: 7777), L.StopFigures(free: 1.7, shown: 15.2), "disk: banner straddling a chunk boundary is still matched")

    let noBannerLog = writeTemp("nobanner.log", filler + line("1.2", "12.0") + "\n")
    fcheck(L.stopFigures(guestLogURL: noBannerLog, pid: 4242) == nil, "disk: log without banner never returns figures for a PID")

    let runJournal = slice("Engine/RunJournal.swift", from: "case .diskFull:", to: "case nil: break")
    fcheck(runJournal.contains("DiskRoomLogic.stopFigures(guestLogURL: guestLog, pid: pid)"), "disk: RunJournal reads stop figures via multi-chunk guestLogURL scan")

    // Point 6 (reunion32): exported app PlayerRoot double-tap guard during DiskRoom.guardPlay, released on every outcome.
    var gate = L.PlayStartGate()
    fcheck(!gate.begin(canStart: false) && !gate.active, "player gate: refused when cannot start leaves lock released")
    fcheck(gate.begin(canStart: true) && gate.active, "player gate: first tap acquires lock")
    fcheck(!gate.begin(canStart: true) && gate.active, "player gate: second tap while active is ignored")
    gate.finish()
    fcheck(!gate.active && gate.begin(canStart: true), "player gate: cancelled/launched finish releases lock for next tap")
    gate.finish()

    let playerStart = slice("Player/PlayerHome.swift", from: "private func start(_ game: GameEntry)", to: "/// The game an exported app carries")
    fcheck(playerStart.contains("playGate.begin(") && playerStart.contains("cancelled: { playGate.finish() }") && playerStart.contains("playGate.finish()\n            HeatGate.shared.gate"), "player gate: PlayerRoot.start guards double-tap and releases on cancel and proceed")

    let localization = app.appendingPathComponent("Localization")
    func strings(_ lang: String) -> [String: String] {
        NSDictionary(contentsOf: localization.appendingPathComponent("\(lang).lproj/Localizable.strings")) as? [String: String] ?? [:]
    }
    let head = "Ce n'est pas un plantage. Le jeu écrit une partie de sa mémoire sur le stockage, "
    let tail = " Supprime un jeu ou des fichiers, puis relance ce jeu : pas besoin de reconstruire."
    let name = "Mario Kart World", two = "2,36 Go", shown = "21,15 Go"
    let keys: [(key: String, values: [String])] = [
        ("%@ s'est arrêté : pas assez de place", [name]),
        (head + "et il ne restait que %@ vraiment libres. iOS affiche %@, mais une partie est encore occupée par des fichiers qu'il n'a pas effacés." + tail, [two, shown]),
        (head + "et il ne restait que %@ vraiment libres." + tail, [two]),
        (head + "et la place vraiment libre est devenue trop faible." + tail, []),
        ("Peu de place libre", []),
        ("Il ne reste que %@ vraiment libres. %@ risque de s'arrêter en cours de partie. Libère environ %@.", [two, name, shown]),
    ]
    let english = strings("en")
    for lang in ["fr", "en", "es", "de", "it", "pt-BR", "ja", "ko", "zh-Hans"] {
        let table = strings(lang)
        for (key, values) in keys {
            guard let text = table[key] else { fcheck(false, "disk l10n \(lang): missing « \(key) »"); continue }
            if lang == "fr" { fcheckEqual(text, key, "disk l10n fr: the source itself") }
            else { fcheck(text != key && (lang == "en" || text != english[key]), "disk l10n \(lang): translated « \(key) »") }
            fcheckEqual(text.components(separatedBy: "%@").count - 1, values.count, "disk l10n \(lang): the same parameters « \(key) »")
            let out = String(format: text, arguments: values.map { $0 as NSString })
            fcheck(values.allSatisfy(out.contains) && !out.contains("%"), "disk l10n \(lang): rendered « \(out) »")
            // the name comes between the two figures of the question, in that order
            if values == [two, name, shown], let a = out.range(of: two), let b = out.range(of: name), let c = out.range(of: shown) {
                fcheck(a.lowerBound < b.lowerBound && b.lowerBound < c.lowerBound, "disk l10n \(lang): the figures in their places")
            }
        }
    }
}

/// Post-build pipeline prebuild & app-wide pipeline preparation mode (Rien / Base / Tout):
/// defaults, 0.2.8 upgrade, reset, neighbor switch with Rien, wiring, and 9-language l10n.
private func testPipelinePrebuild() {
    typealias L = PipelinePrebuildLogic
    fcheckEqual(L.defaultEnabled, false, "prebuild: post-build toggle is off by default")
    fcheckEqual(L.defaultPrepareMode, .base, "prepareMode: defaults to .base")
    fcheckEqual(L.prepareMode(raw: nil), .base, "prepareMode: 0.2.8 upgrade (absent key) defaults to .base")
    fcheckEqual(L.prepareMode(raw: ""), .base, "prepareMode: empty raw defaults to .base")
    fcheckEqual(L.prepareMode(raw: "invalid"), .base, "prepareMode: unknown value defaults to .base")
    fcheckEqual(L.prepareMode(raw: "none"), .none, "prepareMode: none parses to .none")
    fcheckEqual(L.prepareMode(raw: "base"), .base, "prepareMode: base parses to .base")
    fcheckEqual(L.prepareMode(raw: "all"), .all, "prepareMode: all parses to .all")
    fcheckEqual(L.effectivePostBuildEnabled(settingEnabled: true, prepareMode: .none), false, "prebuild: neighbor toggle shows OFF when prepareMode is .none")
    fcheckEqual(L.effectivePostBuildEnabled(settingEnabled: true, prepareMode: .base), true, "prebuild: neighbor toggle active for .base")
    fcheckEqual(L.effectivePostBuildEnabled(settingEnabled: true, prepareMode: .all), true, "prebuild: neighbor toggle active for .all")
    fcheckEqual(L.effectivePostBuildEnabled(settingEnabled: false, prepareMode: .all), false, "prebuild: neighbor toggle stays OFF when disabled")

    fcheck(!L.shouldRunAfterBuild(settingEnabled: false, engineSpent: false, alreadyRunning: false, buildRC: 0, isExportedPlayer: false, titleID: "0100E1400BA96000"), "prebuild: skipped when setting is off")
    fcheck(L.shouldRunAfterBuild(settingEnabled: true, engineSpent: false, alreadyRunning: false, buildRC: 0, isExportedPlayer: false, titleID: "0100E1400BA96000"), "prebuild: runs after successful build when setting is on and host is fresh")
    fcheck(!L.shouldRunAfterBuild(settingEnabled: true, prepareMode: .none, engineSpent: false, alreadyRunning: false, buildRC: 0, isExportedPlayer: false, titleID: "0100E1400BA96000"), "prebuild: skipped when prepareMode is .none")
    fcheck(L.shouldRunAfterBuild(settingEnabled: true, prepareMode: .base, engineSpent: false, alreadyRunning: false, buildRC: 0, isExportedPlayer: false, titleID: "0100E1400BA96000"), "prebuild: runs for .base")
    fcheck(L.shouldRunAfterBuild(settingEnabled: true, prepareMode: .all, engineSpent: false, alreadyRunning: false, buildRC: 0, isExportedPlayer: false, titleID: "0100E1400BA96000"), "prebuild: runs for .all")
    fcheck(!L.shouldRunAfterBuild(settingEnabled: true, engineSpent: true, alreadyRunning: false, buildRC: 0, isExportedPlayer: false, titleID: "0100E1400BA96000"), "prebuild: skipped on 2nd build in same app open (host spent)")
    fcheck(!L.shouldRunAfterBuild(settingEnabled: true, engineSpent: false, alreadyRunning: true, buildRC: 0, isExportedPlayer: false, titleID: "0100E1400BA96000"), "prebuild: skipped if already running")
    fcheck(!L.shouldRunAfterBuild(settingEnabled: true, engineSpent: false, alreadyRunning: false, buildRC: 1, isExportedPlayer: false, titleID: "0100E1400BA96000"), "prebuild: skipped on failed build")
    fcheck(!L.shouldRunAfterBuild(settingEnabled: true, engineSpent: false, alreadyRunning: false, buildRC: 0, isExportedPlayer: true, titleID: "0100E1400BA96000"), "prebuild: never runs in exported Player app")
    fcheck(!L.shouldRunAfterBuild(settingEnabled: true, engineSpent: false, alreadyRunning: false, buildRC: 0, isExportedPlayer: false, titleID: ""), "prebuild: skipped without titleID")

    fcheckEqual(L.Outcome(ffiCode: 0), .done, "prebuild: code 0 is done")
    fcheckEqual(L.Outcome(ffiCode: 1), .stopped, "prebuild: code 1 is stopped")
    fcheckEqual(L.Outcome(ffiCode: 2), .skippedSpent, "prebuild: code 2 is skippedSpent")
    fcheckEqual(L.Outcome(ffiCode: 3), .skippedDepth, "prebuild: code 3 is skippedDepth")
    fcheckEqual(L.Outcome(ffiCode: 4), .skippedNoInputs, "prebuild: code 4 is skippedNoInputs")
    fcheckEqual(L.Outcome(ffiCode: 5), .skippedUnloadable, "prebuild: code 5 is skippedUnloadable")
    fcheckEqual(L.Outcome(ffiCode: 6), .stoppedBeforeLoad, "prebuild: code 6 is stoppedBeforeLoad")
    fcheckEqual(L.Outcome(ffiCode: -1), .failed, "prebuild: code -1 is failed")
    fcheck(L.Outcome.done.requiresAppReopen && L.Outcome.stopped.requiresAppReopen, "prebuild: done and stopped require app reopen")
    fcheck(!L.Outcome.stoppedBeforeLoad.requiresAppReopen && !L.Outcome.skippedDepth.requiresAppReopen && !L.Outcome.skippedSpent.requiresAppReopen && !L.Outcome.skippedNoInputs.requiresAppReopen && !L.Outcome.failed.requiresAppReopen, "prebuild: early stop before load, skips, and failure do not claim reopen")
    fcheck(L.shouldDeferShaderPrep(willRunPrebuild: true) && !L.shouldDeferShaderPrep(willRunPrebuild: false), "prebuild: defers auto_shader_prep while prebuild runs")
    fcheck(L.blocksPlayWhileRunning(prebuildRunning: true) && !L.blocksPlayWhileRunning(prebuildRunning: false), "prebuild: blocks play while active")
    fcheck(L.shouldProceedAfterQuiesce(quiesced: true, stopRequested: false), "prebuild: proceeds when quiesced and not stopped")
    fcheck(!L.shouldProceedAfterQuiesce(quiesced: true, stopRequested: true), "prebuild: early stop during ShaderPrep quiesce aborts before FFI")
    fcheck(!L.shouldProceedAfterQuiesce(quiesced: false, stopRequested: false), "prebuild: failed quiesce skips FFI")
    fcheckEqual(L.initialSuspendFlag(isBackground: true), 1, "prebuild: background app state seeds suspend=1")
    fcheckEqual(L.initialSuspendFlag(isBackground: false), 0, "prebuild: foreground app state seeds suspend=0")

    // Progress bar logic: spinner until total > 0, monotonic bar once total > 0, ends at y / y.
    fcheck(!L.Progress.unknown.showsBar && L.Progress.unknown.fraction == nil, "prebuild progress: unknown total shows spinner")
    let p0 = L.nextProgress(current: .unknown, rawDone: 0, rawTotal: 0)
    fcheckEqual(p0, .unknown, "prebuild progress: 0/0 (or missing symbol) stays on spinner")
    let p1 = L.nextProgress(current: p0, rawDone: 25, rawTotal: 100)
    fcheck(p1.showsBar && p1.done == 25 && p1.total == 100 && p1.fraction == 0.25, "prebuild progress: switches to bar once total is known")
    let p2 = L.nextProgress(current: p1, rawDone: 20, rawTotal: 100)
    fcheckEqual(p2, p1, "prebuild progress: count never regresses")
    let p3 = L.nextProgress(current: p2, rawDone: 0, rawTotal: 0)
    fcheckEqual(p3, p1, "prebuild progress: transient 0/0 does not regress known progress")
    let p4 = L.nextProgress(current: p3, rawDone: 105, rawTotal: 100)
    fcheck(p4.done == 100 && p4.total == 100 && p4.fraction == 1.0, "prebuild progress: clamps at y / y")

    let app = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("HyperCore")
    func readApp(_ rel: String) -> String { (try? String(contentsOf: app.appendingPathComponent(rel), encoding: .utf8)) ?? "" }
    let prebuildSrc = readApp("Engine/PipelinePrebuild.swift")
    fcheck(prebuildSrc.contains("LongJob(\"pipeline-prebuild\")"), "prebuild: holds screen awake and background grace via LongJob")
    fcheck(!prebuildSrc.contains("beginBackgroundTask("), "prebuild: does not install custom background-expiration stop handler")
    fcheck(prebuildSrc.contains("UIApplication.shared.applicationState == .background"), "prebuild: seeds initial background state before FFI")
    fcheck(prebuildSrc.contains("queue.async { ibuilder_prebuild_pipelines_suspend(1) }") && prebuildSrc.contains("queue.async { ibuilder_prebuild_pipelines_suspend(0) }"), "prebuild: background and foreground go through one serial queue, in order")
    fcheck(!prebuildSrc.contains("Task.detached(priority: .userInitiated) { ibuilder_prebuild_pipelines_suspend"), "prebuild: no unordered task sends the suspend state")
    fcheck(prebuildSrc.contains("shouldProceedAfterQuiesce("), "prebuild: honors early stop during ShaderPrep quiesce")
    fcheck(prebuildSrc.contains("ibuilder_prebuild_pipelines_progress(") && prebuildSrc.contains("ProgressBar(value:"), "prebuild: polls progress and shows ProgressBar")
    fcheck(prebuildSrc.contains("PipelinePrebuildLogic.prepareModeKey"), "prebuild: reads pipeline_prepare_mode")
    let runner = readApp("Engine/ChainRunner.swift")
    if let runFalse = runner.range(of: "self.running = false"), let preStart = runner.range(of: "PipelinePrebuild.shared.startAfterBuild(") {
        fcheck(runFalse.upperBound < preStart.lowerBound, "prebuild: build is closed (running = false) BEFORE PipelinePrebuild starts")
    } else {
        fcheck(false, "prebuild: ChainRunner must close build before starting PipelinePrebuild")
    }
    let root = readApp("App/RootView.swift")
    fcheck(root.contains("pipelinePrebuild.running"), "prebuild: RootView keeps ShaderPrep busy while PipelinePrebuild runs")
    let settings = readApp("Settings/SettingsHome.swift")
    fcheck(settings.contains("PipelinePrebuildLogic.settingKey") && settings.contains("Préparer les pipelines à la fin du build"), "prebuild: SettingsHome exposes the toggle")
    fcheck(settings.contains("PipelinePrebuildLogic.prepareModeKey") && settings.contains("Préparation des pipelines"), "prepareMode: SettingsHome exposes the segmented picker")
    fcheck(settings.contains("effectivePostBuildEnabled(settingEnabled: buildPrebuildPipelines, prepareMode: pipelinePrepareMode)") && settings.contains(".disabled(pipelinePrepareMode == .none)"), "prepareMode: neighbor toggle displays OFF and is disabled when prepareMode is .none")
    fcheck(settings.contains("pipelinePrepareMode = PipelinePrebuildLogic.defaultPrepareMode"), "prepareMode: reset restores default (.base)")
    let card = readApp("Library/GameSettingsCard.swift")
    fcheck(card.contains("« Auto » : pipelines Metal 4 en mode « Bases » si les shaders hybrides sont en texte (évite les gels), sinon « Complet »."), "pso_mtl4: GameSettingsCard caption explains Auto = Bases on text _bp")
    let exported = readApp("System/ExportedGame.swift")
    fcheck(exported.contains("m[\"pipeline_prepare\"]") && exported.contains("PipelinePrebuildLogic.prepareModeKey"), "prepareMode: ExportedGame seeds pipeline_prepare_mode from manifest")

    let localization = app.appendingPathComponent("Localization")
    func strings(_ lang: String) -> [String: String] {
        NSDictionary(contentsOf: localization.appendingPathComponent("\(lang).lproj/Localizable.strings")) as? [String: String] ?? [:]
    }
    let keys: [(key: String, values: [String])] = [
        ("Préparer les pipelines à la fin du build", []),
        ("Prépare les pipelines selon le choix « Préparation des pipelines » juste après la traduction des shaders, au lieu du premier lancement. Désactivé quand « Préparation des pipelines » est sur « Rien ». Il faut fermer puis rouvrir l'app avant de jouer. Une seule préparation par ouverture de l'app : les autres builds se préparent au premier lancement.", []),
        ("Préparation des pipelines", []),
        ("Rien", []),
        ("Base", []),
        ("« Base » prépare le début du jeu : démarre vite, avec de possibles saccades dans un endroit nouveau. « Rien » lance tout de suite et prépare en jeu. « Tout » prépare toutes les listes : long la première fois (plusieurs minutes sur un gros jeu), puis plus fluide.", []),
        ("« Auto » : pipelines Metal 4 en mode « Bases » si les shaders hybrides sont en texte (évite les gels), sinon « Complet ». « Bases » : sans les hybrides. « Complet » : force les hybrides anti-stutter. « Non » : l'ancien système. Empreinte RAM plus élevée avec Metal 4 : risque d'arrêt Jetsam sur les gros jeux.", []),
        ("Arrêt en cours…", []),
        ("%@ / %@ pipelines préparés", ["42", "100"]),
        ("Pipelines prêts pour %@ : ferme puis rouvre iBuilderNX pour jouer.", ["Darksiders"]),
        ("Préparation des pipelines arrêtée pour %@ : ce qui est fait est gardé. Ferme puis rouvre iBuilderNX pour jouer.", ["Darksiders"]),
        ("Mode de profondeur inconnu pour %@ : les pipelines seront préparés au premier lancement.", ["Darksiders"]),
        ("Préparation des pipelines en cours : attends sa fin ou arrête-la avant de lancer un build.", []),
        ("Préparation des pipelines en cours : attends sa fin ou arrête-la avant de lancer un jeu.", []),
        ("lit l'avancement de la préparation des pipelines en fin de build", []),
    ]
    let english = strings("en")
    for lang in ["fr", "en", "es", "de", "it", "pt-BR", "ja", "ko", "zh-Hans"] {
        let table = strings(lang)
        for (key, values) in keys {
            guard let text = table[key] else { fcheck(false, "prebuild l10n \(lang): missing « \(key) »"); continue }
            if lang == "fr" { fcheckEqual(text, key, "prebuild l10n fr: source matches key") }
            else if key != "Base" { fcheck(text != key && (lang == "en" || text != english[key]), "prebuild l10n \(lang): translated « \(key) »") }
            fcheckEqual(text.components(separatedBy: "%@").count - 1, values.count, "prebuild l10n \(lang): placeholder count « \(key) »")
            let out = String(format: text, arguments: values.map { $0 as NSString })
            fcheck(values.allSatisfy(out.contains) && !out.contains("%"), "prebuild l10n \(lang): rendered « \(out) »")
        }
        let launchKey = "Démarrage du jeu  %lld:%@"
        guard let launchText = table[launchKey] else { fcheck(false, "prebuild l10n \(lang): missing « \(launchKey) »"); continue }
        if lang == "fr" { fcheckEqual(launchText, launchKey, "prebuild l10n fr: launch title matches key") }
        else { fcheck(launchText != launchKey && (lang == "en" || launchText != english[launchKey]), "prebuild l10n \(lang): translated launch title") }
        let hasLld = launchText.contains("%lld") || launchText.contains("%1$lld")
        let hasStr = launchText.contains("%@") || launchText.contains("%2$@")
        fcheck(hasLld && hasStr, "prebuild l10n \(lang): launch title keeps %lld and %@")
    }
}
