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
    testOverlayGamepadNavigation()
    testRelaunchGuardAntiLoop()
    testShaderDeltaAndPsoMergeAndAirStats()
    testCasAccessSerializes()
    testAccessibilityLogicAndVoiceOver()
    testAirReportLogic()
    testLogExcerptKeepsTheBoot()
    testGLCaptureNotice()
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
        fcheckEqual(L.folderName(name: "A/B: C?", titleId: "0100aa"), "A-B- C-", "folder name made safe")
        fcheckEqual(L.folderName(name: " .. ", titleId: "0100aa"), "0100AA", "empty name falls back to the title id")
    }
}
