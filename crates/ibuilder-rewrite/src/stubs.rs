//! Frame step stubs and build-specific stubs ("Frame step in whole vsyncs" and "Stubs" of `patch_nso.py`): code a fix
//! needs in the patch area, branched to from its sites, assembled by a per-build function of the engine's patch files
//! (FRAME_STEP / STUBS of `dm/games/<id>/patches.py`), or by the one placed by the function it patches (MATCH_FRAME_STEP /
//! MATCH_STUBS rules, `nso_match.locate_stub`).
//!
//! Those functions are code, not data, so they are ported by hand (`stubs_games/`, one file per game); the data around them
//! (build IDs, rules, fingerprints) is generated (`tables.rs`). A build whose patch file has such a function that is not
//! ported (or whose port is older than the tables) stops the rewrite with a message that names the game and the build and
//! asks for an app update, instead of rewriting without it.

use crate::matching::{Function, Image, MatchError};
use crate::patches::{self, MatchRule};
use crate::rewriter::Rw;
use crate::stubs_games;
use crate::tables;
use crate::{Fail, Res};

/// What a stub function may do (`ctx` of the Python): assemble into the patch area, assert and write sites
pub struct StubCtx<'a, 'o> {
    pub rw: &'a mut Rw<'o>,
    /// the frame step's state page (0 for plain stubs)
    pub state: i64,
    pub base: i64,
    pub render_scale: i64,
    pub step_max: i64,
    /// `ctx.no_step`: the frame step stubs only read the state page's settings (render scale, dynamic resolution) and step nothing (fixups NO_FRAME_STEP)
    pub no_step: bool,
    pub capabilities: Vec<String>,
    pub fps_ready: bool,
    /// `ctx.unity_qs` of plain stubs: Unity's QualitySettings as `unity_fps.py` found them (PTR, IDX, ARR, SIZE, VSYNC), or None
    pub unity_qs: Option<crate::detect::unity_fps::Vsync>,
    /// `ctx.unity_target` of plain stubs: Unity's Application.targetFrameRate field offset, or None
    pub unity_target: Option<i64>,
    /// `ctx.ue_cvars` of profile stubs: Unreal console variables found in main
    pub ue_cvars: Vec<(String, i64)>,
    /// `ctx.others` of a MATCH_FRAME_STEP rule: label -> start of that function, None (a red line) when it did not match
    pub others: Vec<(&'static str, Option<i64>)>,
    /// `ctx.found` of an anchored rule: what its `find` returned
    pub found: Option<Found>,
    /// `ctx.scratch`: the address of the zero-filled bytes the rule asked for (`MatchRule::scratch`), 0: none
    pub scratch: i64,
    /// `ctx.fps_mode`: the byte that says at run time whether the game is at 60 fps (the timing page), when this module has runtime-selectable 60 fps cuts; 0: it has none
    pub fps_mode: i64,
    /// plain stubs or frame step stubs: the reason suffix of `put` and the stat name
    pub(crate) suffix: &'static str,
    pub(crate) stat: &'static str,
}

impl StubCtx<'_, '_> {
    /// `ctx.others.get(label)`: the start of the other function, None when the rule names none or it did not match
    pub fn other(&self, label: &str) -> Option<i64> {
        self.others
            .iter()
            .find(|(l, _)| *l == label)
            .and_then(|(_, o)| *o)
    }
    /// `ctx.ue_cvars.get(name)`: the registered object offset of a recognized Unreal console variable, or None
    pub fn ue_cvar(&self, name: &str) -> Option<i64> {
        self.ue_cvars
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, o)| *o)
    }
    /// `ctx.found` of a find that returns one tuple (`found = find(fn)`, unpacked by the stub)
    pub fn found_tuple(&self) -> Res<&[i64]> {
        self.found
            .as_ref()
            .and_then(|f| f.get(""))
            .ok_or_else(|| Fail::new("TypeError: cannot unpack non-iterable NoneType object"))
    }
    /// `ctx.found[key]` of a find that returns a dict of tuples
    pub fn found_get(&self, key: &str) -> Res<&[i64]> {
        let f = self
            .found
            .as_ref()
            .ok_or_else(|| Fail::new("TypeError: 'NoneType' object is not subscriptable"))?;
        f.get(key)
            .ok_or_else(|| Fail::new(format!("KeyError: {}", crate::matching::py_repr(key))))
    }
    pub fn here(&self) -> i64 {
        self.rw.here()
    }
    pub fn emit(&mut self, w: u32) {
        self.rw.emit(w);
    }
    /// `ctx.capabilities.add(name)`
    pub fn add_capability(&mut self, name: &str) {
        if !self.capabilities.iter().any(|c| c == name) {
            self.capabilities.push(name.to_string());
        }
    }
    /// asserts a site's original bytes and that it is no rewrite site
    pub fn site(&mut self, off: i64, orig: &str) -> Res<()> {
        let what = if self.stat == "frame_step" {
            "frame step"
        } else {
            "stub"
        };
        let ob = crate::matching::unhex(orig);
        let cur = if off < 0 {
            None
        } else {
            self.rw.img.b.get(off as usize..off as usize + ob.len())
        };
        if cur != Some(&ob[..]) {
            return Err(Fail::new(format!(
                "{what} original bytes mismatch {off:#x}: {}",
                cur.map(crate::matching::hex).unwrap_or_default()
            )));
        }
        let mut o = off;
        while o < off + ob.len() as i64 {
            if self.rw.kind_at(o).is_some() || self.rw.in_window(o) {
                return Err(Fail::new(format!("{what} site is a rewrite site {o:#x}")));
            }
            o += 4;
        }
        Ok(())
    }
    /// writes words at a site (listed with the cuts)
    pub fn put(&mut self, off: i64, words: &[u32], why: &str) {
        let old =
            crate::matching::hex(&self.rw.img.b[off as usize..off as usize + 4 * words.len()]);
        for (i, w) in words.iter().enumerate() {
            self.rw.img.set(off + 4 * i as i64, *w);
        }
        let new =
            crate::matching::hex(&self.rw.img.b[off as usize..off as usize + 4 * words.len()]);
        self.rw.cuts.push(crate::rewriter::CutRow {
            off,
            old,
            new,
            why: format!("{why}{}", self.suffix),
        });
        self.rw.stat(self.stat);
    }
    /// the data address an adrp there and the add / load / store after it make, read from the original text
    pub fn address(&self, off: i64, lo_off: Option<i64>) -> Res<i64> {
        let what = if self.stat == "frame_step" {
            "frame step"
        } else {
            "stub"
        };
        let lo_off = lo_off.unwrap_or(off + 4);
        if !(lo_off > off && (off | lo_off) & 3 == 0) {
            return Err(Fail::new(format!(
                "{what}: invalid address instruction offsets"
            )));
        }
        let (a, b) = (self.rw.img.orig_word(off), self.rw.img.orig_word(lo_off));
        if a & 0x9f000000 != 0x90000000 {
            return Err(Fail::new(format!("{what}: no adrp at {off:#x}")));
        }
        let imm = ((((a >> 5) & 0x7ffff) << 2 | (a >> 29) & 3) as i64) << 12;
        let page = (off & !0xfff)
            + if imm & (1 << 32) != 0 {
                imm - (1 << 33)
            } else {
                imm
            };
        if (b >> 5) & 31 != a & 31 {
            return Err(Fail::new(format!(
                "{what}: the low instruction at {lo_off:#x} does not use the adrp register"
            )));
        }
        if b & 0xffc00000 == 0x91000000 {
            return Ok(page + ((b >> 10) & 0xfff) as i64);
        }
        if b & 0x3b000000 != 0x39000000 {
            return Err(Fail::new(format!(
                "{what}: no add, load or store after the adrp at {off:#x}"
            )));
        }
        let scale = 1i64 << (b >> 30);
        Ok(page
            + ((b >> 10) & 0xfff) as i64
                * scale
                * if b & 0x04800000 == 0x04800000 && b >> 30 == 0 {
                    16
                } else {
                    1
                })
    }
}

pub type StubFn = fn(&mut StubCtx) -> Res<()>;

/// What an anchored rule's `find` returned (`ctx.found`): its values by key, each a tuple of integers (a find that returns one tuple gives the key ""), and,
/// for a rule that names `others`, the start of each of them (`(found, {label: start})`, all or nothing)
#[derive(Clone, Debug, Default)]
pub struct Found {
    pub values: Vec<(&'static str, Vec<i64>)>,
    pub others: Vec<(&'static str, i64)>,
}

impl Found {
    /// a find that returns one tuple
    pub fn tuple(v: &[i64]) -> Found {
        Found {
            values: vec![("", v.to_vec())],
            others: Vec::new(),
        }
    }
    pub fn get(&self, key: &str) -> Option<&[i64]> {
        self.values
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.as_slice())
    }
}

/// `find(fn)` of an anchored or fingerprinted-with-find rule: reads the matched function (and the module) and returns what the stub needs, or a `MatchError`
pub type FindFn = fn(&mut Image, &Function) -> Result<Found, MatchError>;

/// `locate(module)` of an image-anchored rule: locates a target without an unwind entry and returns `(start, found)` (with `found.others` if the rule declares `others`), or a `MatchError`
pub type LocateFn = fn(&mut Image) -> Result<(i64, Found), MatchError>;

/// The code of one `MATCH_FRAME_STEP` / `MATCH_STUBS` rule (its data is the `MatchRule` of the tables at the same position)
pub struct RulePort {
    pub stub: StubFn,
    pub find: Option<FindFn>,
    pub locate: Option<LocateFn>,
}

/// What `locate_stub` found: the rule, its stub, the start of its function and of each of its others (None: no unique match), and what an anchored rule's `find` returned
pub struct FsMatch {
    pub rule: &'static MatchRule,
    pub stub: StubFn,
    pub start: i64,
    pub others: Vec<(&'static str, Option<i64>)>,
    pub found: Option<Found>,
}

/// the name of the selected game profile (`os.path.basename(DM_GAME)`)
fn profile_name(rw: &Rw) -> String {
    rw.opts
        .game
        .as_deref()
        .map(|g| {
            g.trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or("")
                .to_string()
        })
        .unwrap_or_default()
}

/// the refusal for a patch file's code that this build of the rewriter does not have: which game and build, and that it needs an app update
fn unported(rw: &Rw, profile: &str, table: &str) -> Fail {
    let game = tables::CODE_DIGESTS
        .iter()
        .find(|(p, _, _)| *p == profile)
        .map(|(_, g, _)| *g)
        .unwrap_or(profile);
    Fail::new(format!(
        "{game} ({profile}, {} build {}): its {table} patch is code that this version of the app does not include yet (not ported to Rust, or older than the engine's patch file), \
         so the module cannot be rewritten without it; update the app",
        rw.name, rw.build_id
    ))
}

/// the test hook of the differential tests (`stubs_games::difftest`): a registered fingerprint replaced by the one of a synthetic function (compiled in the unit tests only)
#[cfg(test)]
pub static TEST_FINGERPRINTS: std::sync::Mutex<Vec<(String, String)>> =
    std::sync::Mutex::new(Vec::new());

/// the test hook of the differential tests' `qs-*` cases: `ctx.unity_qs` of the stubs, which a synthetic module has no Unity QualitySettings for (compiled in the unit tests only)
#[cfg(test)]
pub static TEST_UNITY_QS: std::sync::Mutex<Option<crate::detect::unity_fps::Vsync>> =
    std::sync::Mutex::new(None);

/// `UNITY_FPS.get('qs')`: what the stubs get as `ctx.unity_qs`
fn stub_unity_qs(rw: &Rw) -> Option<crate::detect::unity_fps::Vsync> {
    #[cfg(test)]
    if let Some(qs) = *TEST_UNITY_QS.lock().unwrap() {
        return Some(qs);
    }
    rw.unity.qs
}

/// `UNITY_FPS.get('target')`: what the stubs get as `ctx.unity_target`
fn stub_unity_target(rw: &Rw) -> Option<i64> {
    rw.unity.target
}

/// the fingerprints a rule is looked up with (the registered ones; in unit tests `TEST_FINGERPRINTS` replaces them as the Python's text substitution does)
pub(crate) fn effective(fps: &[&str]) -> Vec<String> {
    #[allow(unused_mut)]
    let mut v: Vec<String> = fps.iter().map(|s| s.to_string()).collect();
    #[cfg(test)]
    for (from, to) in TEST_FINGERPRINTS.lock().unwrap().iter() {
        for f in v.iter_mut() {
            if f == from {
                *f = to.clone();
            }
        }
    }
    v
}

fn locate_fn(module: &mut Image, size: usize, fps: &[&str]) -> Result<i64, MatchError> {
    let v = effective(fps);
    let refs: Vec<&str> = v.iter().map(|s| s.as_str()).collect();
    module.locate(size, &refs)
}

/// The others an anchored rule's find located: (label, offset or None)
type Others = Vec<(&'static str, Option<i64>)>;
/// (file, rule, its port) of one rule of a group
type GroupRule = (&'static str, &'static MatchRule, Option<&'static RulePort>);

/// Validate `others` returned by a `find` or `locate` callback against `rule.others`.
/// When `require_unwind` is true (`find`), every offset must be a verified unwind function;
/// when false (`locate`), every offset must be 4-byte aligned within `[0, text_end)`.
fn check_found_others(
    module: &Image,
    rule: &MatchRule,
    res: &Found,
    require_unwind: bool,
) -> Result<Others, MatchError> {
    if rule.others.is_empty() {
        return Ok(Vec::new());
    }
    let want: Vec<&'static str> = rule.others.iter().map(|(l, _, _)| *l).collect();
    let mut got: Vec<&str> = res.others.iter().map(|(l, _)| *l).collect();
    let mut need = want.clone();
    got.sort();
    got.dedup();
    need.sort();
    if got != need {
        let list = |v: &[&str]| {
            format!(
                "[{}]",
                v.iter()
                    .map(|l| crate::matching::py_repr(l))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        return Err(MatchError(format!(
            "anchored others mismatch: got {}, need {}",
            list(&got),
            list(&need)
        )));
    }
    let mut others = Vec::new();
    for label in want {
        // the last one a find gave for a label (a dict keeps one value per key)
        let at = res
            .others
            .iter()
            .rev()
            .find(|(l, _)| *l == label)
            .map(|(_, a)| *a)
            .unwrap();
        if require_unwind {
            if !module.functions.contains_key(&at) {
                return Err(MatchError(format!(
                    "{label}: {at} is not a verified unwind function"
                )));
            }
        } else if at % 4 != 0 || !(0 <= at && at < module.text_end) {
            return Err(MatchError(format!("{label}: {at} is outside text")));
        }
        others.push((label, Some(at)));
    }
    Ok(others)
}

/// One rule's function (`nso_match._locate_stub_rule`): image-anchored (`locate`), call-anchored (`calls` + `find`),
/// fingerprinted with `find`, or plain fingerprinted (`size` + `fingerprints` [+ `called_by`]).
fn locate_one(
    module: &mut Image,
    rule: &MatchRule,
    port: Option<&RulePort>,
) -> Result<(i64, Option<Others>, Option<Found>), MatchError> {
    if rule.has_locate {
        let Some(locate) = port.and_then(|p| p.locate) else {
            return Err(MatchError(format!(
                "the image-anchored rule {} has no locate in this port",
                crate::matching::py_repr(rule.name)
            )));
        };
        let (start, res) = locate(module)?;
        if start % 4 != 0 || !(0 <= start && start < module.text_end) {
            return Err(MatchError(format!("located start {start} is outside text")));
        }
        let others = check_found_others(module, rule, &res, false)?;
        return Ok((start, Some(others), Some(res)));
    }
    let (start, sites) = if let Some(calls) = rule.calls {
        module.locate_callers(calls)?
    } else {
        let v = effective(rule.fingerprints);
        let refs: Vec<&str> = v.iter().map(|s| s.as_str()).collect();
        let cv = rule
            .called_by
            .map(|c| (c.size, effective(c.fingerprints), c.call));
        let crefs: Option<Vec<&str>> = cv
            .as_ref()
            .map(|(_, f, _)| f.iter().map(|s| s.as_str()).collect());
        let called_by = cv
            .as_ref()
            .zip(crefs.as_ref())
            .map(|((size, _, call), f)| (*size, f.as_slice(), *call));
        (module.locate_rule(rule.size, &refs, called_by)?, Vec::new())
    };
    if !rule.has_find {
        return Ok((start, None, None));
    }
    let Some(find) = port.and_then(|p| p.find) else {
        return Err(MatchError(format!(
            "the rule {} has no find in this port",
            crate::matching::py_repr(rule.name)
        )));
    };
    let f = module.function(start, sites);
    let res = find(module, &f)?;
    let others = check_found_others(module, rule, &res, true)?;
    Ok((start, Some(others), Some(res)))
}

/// The located function of one group of a rule list (rules of one name: exactly one must match), with the lines `nso_match.locate_stub` (`what` "frame step") or
/// `locate_stubs` (`what` "stub") prints; None when not exactly one matches. `red` marks a group that does not match (the shared rules' are plain lines).
fn locate_group(
    module: &mut Image,
    rules: &[(&'static MatchRule, Option<&'static RulePort>)],
    what: &str,
    red: bool,
    lines: &mut Vec<String>,
) -> Option<(usize, i64, Others, Option<Found>)> {
    let name = rules[0].0.name;
    let repr = crate::matching::py_repr(name);
    let (mut found, mut misses) = (Vec::new(), Vec::new());
    for (i, (rule, port)) in rules.iter().enumerate() {
        match locate_one(module, rule, *port) {
            Ok((start, others, got)) => found.push((i, start, others, got)),
            Err(e) => misses.push(e.0),
        }
    }
    if found.len() != 1 {
        lines.push(format!(
            "{}{what} {repr} skipped: {}",
            if red { "[RED] " } else { "" },
            if found.is_empty() {
                misses.join("; ")
            } else {
                format!("{} implementations match (need exactly one)", found.len())
            }
        ));
        return None;
    }
    let (i, start, anchored, got) = found.remove(0);
    let rule = rules[i].0;
    let how = if let Some(c) = rule.calls {
        format!(" (the one that calls {})", c.join(" and "))
    } else if let Some(a) = rule.anchor {
        format!(" ({a})")
    } else {
        String::new()
    };
    lines.push(format!(
        "{what} {repr}: matched the function at {start:#x}{how}{}",
        if rules.len() > 1 {
            format!(" (implementation {} of {})", i + 1, rules.len())
        } else {
            String::new()
        }
    ));
    if let Some(others) = anchored {
        for (label, at) in &others {
            lines.push(format!("{what} {repr}: {label} at {:#x}", at.unwrap()));
        }
        return Some((i, start, others, got));
    }
    let mut others = Vec::new();
    for (label, size, fps) in rule.others {
        match locate_fn(module, *size, fps) {
            Ok(o) => {
                lines.push(format!("{what} {repr}: {label} at {o:#x}"));
                others.push((*label, Some(o)));
            }
            Err(e) => {
                others.push((*label, None));
                lines.push(format!("[RED] {what} {repr}: {label} left out: {}", e.0));
            }
        }
    }
    Some((i, start, others, got))
}

/// `nso_match.locate_stub`: the one rule whose function matches (fingerprinted, directly or through `called_by`, or anchored on an imported symbol and checked by
/// its `find`), with the start of each of its other functions; None, with a red line, when the image does not parse or not exactly one rule matches. A rule's other
/// function that does not match is left out (a red line) and the rest still goes in; an anchored rule's others are located by its find, all or nothing.
fn locate_stub(
    rw: &mut Rw,
    rules: &'static [MatchRule],
    ports: &'static [RulePort],
) -> Res<Option<FsMatch>> {
    if rules.is_empty() {
        return Ok(None);
    }
    let mut lines: Vec<String> = Vec::new();
    let result = match Image::new(&rw.img.b, rw.text_end) {
        Err(e) => {
            lines.push(format!(
                "[RED] frame step {} skipped: {}",
                crate::matching::py_repr(rules[0].name),
                e.0
            ));
            None
        }
        Ok(mut module) => {
            let list: Vec<(&'static MatchRule, Option<&'static RulePort>)> =
                rules.iter().zip(ports).map(|(r, p)| (r, Some(p))).collect();
            locate_group(&mut module, &list, "frame step", true, &mut lines).map(
                |(i, start, others, found)| FsMatch {
                    rule: &rules[i],
                    stub: ports[i].stub,
                    start,
                    others,
                    found,
                },
            )
        }
    };
    for l in lines {
        rw.say(l);
    }
    Ok(result)
}

/// `nso_match.locate_stubs(..., red=False)` of the shared MATCH_STUBS (sdk_patches.py / engine_patches.py) of this module: every group of rules of one name
/// whose one implementation matches (most games ship other engines: a group that does not match is a plain line). A matched rule whose stub is not ported (or
/// older than the tables) stops the rewrite, as a game's own would.
fn locate_shared(rw: &mut Rw) -> Res<Vec<FsMatch>> {
    let key = patches::sdk_key(&rw.name, &rw.img.b);
    let shared = patches::shared_match_stub_rules(key);
    if shared.is_empty() {
        return Ok(Vec::new());
    }
    // the rules of all shared files in their order, each with its file and its port (None: the file's stubs are not ported)
    let mut all: Vec<(&'static str, &'static MatchRule, Option<&'static RulePort>)> = Vec::new();
    for (file, rules) in &shared {
        let ports = stubs_games::match_rules(file, key, true);
        for (i, r) in rules.iter().enumerate() {
            all.push((file, r, ports.map(|p| &p[i])));
        }
    }
    let mut groups: Vec<(&str, Vec<GroupRule>)> = Vec::new();
    for item in all {
        match groups.iter_mut().find(|(n, _)| *n == item.1.name) {
            Some((_, v)) => v.push(item),
            None => groups.push((item.1.name, vec![item])),
        }
    }
    let mut lines: Vec<String> = Vec::new();
    let mut out = Vec::new();
    let mut unported_file: Option<&'static str> = None;
    match Image::new(&rw.img.b, rw.text_end) {
        Err(e) => {
            for (name, _) in &groups {
                lines.push(format!(
                    "stub {} skipped: {}",
                    crate::matching::py_repr(name),
                    e.0
                ));
            }
        }
        Ok(mut module) => {
            for (_, alternatives) in &groups {
                let list: Vec<(&'static MatchRule, Option<&'static RulePort>)> =
                    alternatives.iter().map(|(_, r, p)| (*r, *p)).collect();
                if let Some((i, start, others, found)) =
                    locate_group(&mut module, &list, "stub", false, &mut lines)
                {
                    let (file, rule, port) = alternatives[i];
                    let Some(port) = port else {
                        unported_file.get_or_insert(file);
                        continue;
                    };
                    out.push(FsMatch {
                        rule,
                        stub: port.stub,
                        start,
                        others,
                        found,
                    });
                }
            }
        }
    }
    for l in lines {
        rw.say(l);
    }
    if let Some(file) = unported_file {
        return Err(unported(rw, file, "MATCH_STUBS"));
    }
    Ok(out)
}

/// `nso_match.locate_stubs(..., red=True)` for a profile's `MATCH_STUBS` rules (multiple independent named groups).
fn locate_profile_stubs(
    rw: &mut Rw,
    rules: &'static [MatchRule],
    ports: &'static [RulePort],
) -> Res<Vec<FsMatch>> {
    if rules.is_empty() {
        return Ok(Vec::new());
    }
    let mut groups: Vec<(&str, Vec<(&'static MatchRule, &'static RulePort)>)> = Vec::new();
    for (r, p) in rules.iter().zip(ports) {
        match groups.iter_mut().find(|(n, _)| *n == r.name) {
            Some((_, v)) => v.push((r, p)),
            None => groups.push((r.name, vec![(r, p)])),
        }
    }
    let mut lines: Vec<String> = Vec::new();
    let mut out = Vec::new();
    match Image::new(&rw.img.b, rw.text_end) {
        Err(e) => {
            for (name, _) in &groups {
                lines.push(format!(
                    "[RED] stub {} skipped: {}",
                    crate::matching::py_repr(name),
                    e.0
                ));
            }
        }
        Ok(mut module) => {
            for (_, alternatives) in &groups {
                let list: Vec<(&'static MatchRule, Option<&'static RulePort>)> =
                    alternatives.iter().map(|(r, p)| (*r, Some(*p))).collect();
                if let Some((i, start, others, found)) =
                    locate_group(&mut module, &list, "stub", true, &mut lines)
                {
                    let (rule, port) = alternatives[i];
                    out.push(FsMatch {
                        rule,
                        stub: port.stub,
                        start,
                        others,
                        found,
                    });
                }
            }
        }
    }
    for l in lines {
        rw.say(l);
    }
    Ok(out)
}

/// The frame step of a main with no FRAME_STEP of its build, placed by the function it patches (MATCH_FRAME_STEP),
/// found before any cut changes the image; and the matched stubs (MATCH_STUBS)
pub fn locate(rw: &mut Rw) -> Res<()> {
    let profile = profile_name(rw);
    if rw.name == "main" && patches::frame_step_profile(&rw.build_id).is_none() {
        let rules = patches::match_frame_step_rules(&profile, &rw.name);
        if !rules.is_empty() {
            let Some(ports) = stubs_games::match_rules(&profile, &rw.name, false) else {
                return Err(unported(rw, &profile, "MATCH_FRAME_STEP"));
            };
            rw.fs_match = locate_stub(rw, rules, ports)?;
        }
    }
    // Ordinary matched stubs do not declare a frame step. Keep their FPS dependency separate: finding the engine interval alone does not prove every consumer scales.
    let rules = patches::match_stub_rules(&profile, &rw.name);
    rw.native_fps_blocked = rules.iter().any(|r| r.fps_required);
    if !rules.is_empty() && patches::stubs_profile(&rw.build_id).is_none() {
        let Some(ports) = stubs_games::match_rules(&profile, &rw.name, true) else {
            return Err(unported(rw, &profile, "MATCH_STUBS"));
        };
        rw.stub_matches = locate_profile_stubs(rw, rules, ports)?;
    }
    // the shared (engine-wide) matched stubs of this module, located from the same image
    rw.shared_stub_matches = locate_shared(rw)?;
    Ok(())
}

/// whether the build gets the frame step state page (`BUILD_ID in FRAME_STEP or FS_MATCH`)
pub fn has_frame_step(rw: &Rw) -> bool {
    patches::frame_step_profile(&rw.build_id).is_some() || rw.fs_match.is_some()
}

/// A chosen stub set: (function, base, other labels, found, suffix).
type StubChoice = (
    StubFn,
    i64,
    Vec<(&'static str, Option<i64>)>,
    Option<Found>,
    &'static str,
);

/// Emit runtime-selectable 60 fps cut trampolines reading `TIMING_PAGE` (`patch_nso.py:1774-1807`).
fn emit_fps_cuts(rw: &mut Rw) -> Res<()> {
    if rw.fps_cuts.is_empty() {
        return Ok(());
    }
    let timing_page = rw.key_page_off + 0x4000;
    if timing_page % 0x1000 != 0 {
        return Err(Fail::new("fps_60 timing page must be page-aligned"));
    }
    let fps_cuts = rw.fps_cuts.clone();
    for c in &fps_cuts {
        let ob_b = crate::matching::unhex(&c.old);
        let nb_b = crate::matching::unhex(&c.new);
        let cur = if c.off < 0 {
            None
        } else {
            rw.img.b.get(c.off as usize..c.off as usize + ob_b.len())
        };
        if cur != Some(&ob_b[..]) {
            return Err(Fail::new(format!(
                "fps_60 cut original bytes mismatch {:#x}: {}",
                c.off,
                cur.map(crate::matching::hex).unwrap_or_default()
            )));
        }
        let mut o = c.off;
        while o < c.off + ob_b.len() as i64 {
            if rw.kind_at(o).is_some() || rw.in_window(o) {
                return Err(Fail::new(format!(
                    "fps_60 cut site is a rewrite site {o:#x}"
                )));
            }
            o += 4;
        }
        let orig_words: Vec<u32> = ob_b
            .as_chunks::<4>()
            .0
            .iter()
            .map(|ch| u32::from_le_bytes(*ch))
            .collect();
        let new_words: Vec<u32> = nb_b
            .as_chunks::<4>()
            .0
            .iter()
            .map(|ch| u32::from_le_bytes(*ch))
            .collect();
        for &w in orig_words.iter().chain(new_words.iter()) {
            let decoded = ibuilder_a64::cs::disasm(&w.to_le_bytes(), c.off);
            let Some(ins) = decoded.first() else {
                return Err(Fail::new(format!(
                    "fps_60 cut instruction cannot run in trampoline at {:#x}: {w:#010x}",
                    c.off
                )));
            };
            let mn = ins.mn();
            let op_str = ins.op_str.as_str();
            let bad = matches!(
                mn,
                "adr"
                    | "adrp"
                    | "b"
                    | "bl"
                    | "br"
                    | "blr"
                    | "ret"
                    | "cbz"
                    | "cbnz"
                    | "tbz"
                    | "tbnz"
                    | "svc"
                    | "mrs"
                    | "msr"
            ) || mn.starts_with("b.")
                || mn.starts_with("ldxr")
                || mn.starts_with("stxr")
                || mn.starts_with("ldaxr")
                || mn.starts_with("stlxr")
                || mn.starts_with("ldxp")
                || mn.starts_with("stxp")
                || mn.starts_with("ldaxp")
                || mn.starts_with("stlxp")
                || (mn.starts_with("ldr") && !op_str.contains('['))
                || crate::ins::has18(ins)
                || (mn == "sub" && op_str.starts_with("sp, sp, ") && !op_str.contains('#'));
            if bad {
                return Err(Fail::new(format!(
                    "fps_60 cut instruction cannot run in trampoline at {:#x}: {mn} {op_str}",
                    c.off
                )));
            }
        }
        rw.use_area(c.off);
        let entry = rw.here();
        let orig_pc = entry + (6 + new_words.len() as i64) * 4;
        // Preserve all registers and NZCV flags: spill x16 to a 16-byte stack slot, test the 1-byte mode on TIMING_PAGE, restore x16, then run new or original words.
        rw.emit(0xf81f0ff0); // str x16, [sp, #-16]!
        let w = ibuilder_a64::asm::adrp(16, rw.here(), timing_page)?;
        rw.emit(w);
        rw.emit(0x39400210); // ldrb w16, [x16]
        let w = ibuilder_a64::asm::cbnzw(16, rw.here(), orig_pc)? ^ 0x01000000; // cbz w16, orig_pc
        rw.emit(w);
        rw.emit(0xf84107f0); // ldr x16, [sp], #16
        for &w in &new_words {
            rw.emit(w);
        }
        let back = c.off + ob_b.len() as i64;
        let w = rw.bx(rw.here(), back)?;
        rw.emit(w);
        if rw.here() != orig_pc {
            return Err(Fail::new("fps_60 trampoline layout mismatch"));
        }
        rw.emit(0xf84107f0); // ldr x16, [sp], #16
        for &w in &orig_words {
            rw.emit(w);
        }
        let w = rw.bx(rw.here(), back)?;
        rw.emit(w);
        let mut patch_words = Vec::with_capacity(orig_words.len());
        patch_words.push(rw.bx(c.off, entry)?);
        patch_words.resize(orig_words.len(), ibuilder_a64::asm::NOP);
        let old =
            crate::matching::hex(&rw.img.b[c.off as usize..c.off as usize + 4 * patch_words.len()]);
        for (i, w) in patch_words.iter().enumerate() {
            rw.img.set(c.off + 4 * i as i64, *w);
        }
        let new =
            crate::matching::hex(&rw.img.b[c.off as usize..c.off as usize + 4 * patch_words.len()]);
        rw.cuts.push(crate::rewriter::CutRow {
            off: c.off,
            old,
            new,
            why: c.why.clone(),
        });
        rw.stat("fps_60_cut");
    }
    let name = rw.name.clone();
    rw.say(format!(
        "{name}: {} runtime-selectable 60 fps cut(s) via TIMING_PAGE {timing_page:#x}",
        fps_cuts.len()
    ));
    Ok(())
}

/// Emit Liquid Engine render-limit loads and Level-5 startup interval trampoline via `TIMING_PAGE`.
fn emit_timing_page_stubs(rw: &mut Rw) -> Res<()> {
    use ibuilder_a64::asm;
    if let Some(tls_calls) = rw.ue_malloc.as_ref().map(|f| f.tls_calls.clone()) {
        for (b_off, vslot) in tls_calls {
            let orig4 = rw.img.orig_word(b_off).to_le_bytes();
            if rw.img.b.get(b_off as usize..b_off as usize + 4) != Some(&orig4[..]) {
                return Err(Fail::new(format!(
                    "FMallocBinned3 devirtualized TLS callback original bytes mismatch {b_off:#x}"
                )));
            }
            if rw.kind_at(b_off).is_some() || rw.in_window(b_off) {
                return Err(Fail::new(format!(
                    "FMallocBinned3 devirtualized TLS callback site is a rewrite site {b_off:#x}"
                )));
            }
            rw.use_area(b_off);
            let entry = rw.here();
            rw.emit(asm::ldrx(16, 0, 0));
            rw.emit(asm::ldrx(16, 16, vslot as u32));
            rw.emit(asm::br(16));
            let old = crate::matching::hex(&orig4);
            let wb = rw.bx(b_off, entry)?; // through a hop when the patch area is past a b's reach
            rw.img.set(b_off, wb);
            let new = crate::matching::hex(&wb.to_le_bytes());
            rw.cuts.push(crate::rewriter::CutRow {
                off: b_off,
                old,
                new,
                why: format!(
                    "FMallocBinned3 devirtualized TLS callback → vtable slot {vslot} (ue_malloc.py)"
                ),
            });
            rw.stat("ue_malloc_tls");
            let name = rw.name.clone();
            rw.say(format!(
                "{name}: FMallocBinned3 devirtualized TLS callback at {name}+{b_off:#x} → vtable slot {vslot} (ue_malloc.py)"
            ));
        }
    }
    let timing_page = rw.key_page_off + 0x4000;
    if let Some((s0, s1)) = rw.liquid_sites {
        for (off, reg) in [(s0, 8u32), (s1, 9u32)] {
            let mut expect = [0u8; 8];
            expect[0..4].copy_from_slice(&(0x528a_aaa0u32 | reg).to_le_bytes());
            expect[4..8].copy_from_slice(&(0x72a8_40a0u32 | reg).to_le_bytes());
            if rw.img.b.get(off as usize..off as usize + 8) != Some(&expect[..]) {
                return Err(Fail::new(format!(
                    "Liquid Engine render limit original bytes mismatch {off:#x}"
                )));
            }
            if rw.kind_at(off).is_some()
                || rw.in_window(off)
                || rw.kind_at(off + 4).is_some()
                || rw.in_window(off + 4)
            {
                return Err(Fail::new(format!(
                    "Liquid Engine render limit conflicts with a rewrite site {off:#x}"
                )));
            }
            let old = crate::matching::hex(&expect);
            let w0 = asm::adrp(reg, off, timing_page)?;
            let w1 = 0xb940_0000 | (reg << 5) | reg;
            rw.img.set(off, w0);
            rw.img.set(off + 4, w1);
            let new = crate::matching::hex(&rw.img.b[off as usize..off as usize + 8]);
            rw.cuts.push(crate::rewriter::CutRow {
                off,
                old,
                new,
                why: "Liquid Engine: read the render period in milliseconds".into(),
            });
            rw.stat("liquid_render_limit");
        }
    }
    if let Some((off, interval)) = rw.level5_startup {
        let mut orig8 = [0u8; 8];
        orig8[0..4].copy_from_slice(&rw.img.orig_word(off).to_le_bytes());
        orig8[4..8].copy_from_slice(&rw.img.orig_word(off + 4).to_le_bytes());
        if rw.img.b.get(off as usize..off as usize + 8) != Some(&orig8[..]) {
            return Err(Fail::new(format!(
                "Level-5 startup interval original bytes mismatch {off:#x}"
            )));
        }
        if rw.kind_at(off).is_some()
            || rw.in_window(off)
            || rw.kind_at(off + 4).is_some()
            || rw.in_window(off + 4)
        {
            return Err(Fail::new(format!(
                "Level-5 startup interval conflicts with a rewrite site {off:#x}"
            )));
        }
        rw.use_area(off);
        let entry = rw.here();
        let w = asm::adrp(8, rw.here(), timing_page)?;
        rw.emit(w);
        rw.emit(0x3940_0114); // ldrb w20, [x8]
        let w = asm::cbnzw(20, rw.here(), entry + 20)?;
        rw.emit(w);
        let w = asm::adrp(8, rw.here(), interval)?;
        rw.emit(w);
        rw.emit(0x3940_0114 | (((interval & 0xfff) as u32) << 10));
        rw.emit_bx(off + 8)?;
        let old = crate::matching::hex(&orig8);
        let wb = rw.bx(off, entry)?;
        rw.img.set(off, wb);
        rw.img.set(off + 4, asm::NOP);
        let new = crate::matching::hex(&rw.img.b[off as usize..off as usize + 8]);
        rw.cuts.push(crate::rewriter::CutRow {
            off,
            old,
            new,
            why: "Level-5: select interval before the engine caches it".into(),
        });
        rw.stat("level5_startup_interval");
        let name = rw.name.clone();
        rw.say(format!(
            "{name}: Level-5 startup frame interval read at main+{off:#x} (fps_target.py)"
        ));
    }
    Ok(())
}

/// whether a matched stub keeps its state on the timing page, which must then be there (`HAS_STUB_SCRATCH`)
pub fn has_scratch(rw: &Rw) -> bool {
    rw.stub_matches
        .iter()
        .chain(&rw.shared_stub_matches)
        .any(|m| m.rule.scratch > 0)
}

/// `alloc_stub_scratch`: the next `size` bytes of the timing page (0: none asked for)
fn alloc_scratch(rw: &Rw, next: &mut i64, size: i64) -> Res<i64> {
    if size == 0 {
        return Ok(0);
    }
    let (page, off) = (rw.key_page_off + 0x4000, *next);
    *next += (size + 15) & !15;
    if *next > page + 0x4000 {
        return Err(Fail::new(format!(
            "{}: stub scratch overflow ({:#x} > 0x4000)",
            rw.name,
            *next - page
        )));
    }
    Ok(off)
}

/// The frame step stubs, the build's stubs and the shared matched stubs, in that order
pub fn emit(rw: &mut Rw) -> Res<()> {
    emit_timing_page_stubs(rw)?;
    emit_fps_cuts(rw)?;
    let fps_mode = if rw.fps_cuts.is_empty() {
        0
    } else {
        rw.key_page_off + 0x4000
    };
    if rw.name == "main" && has_frame_step(rw) {
        // the build's stubs (FRAME_STEP of its patches.py), or those placed by their function (MATCH_FRAME_STEP: ctx.base is its start)
        let (f, base, others, found, suffix): StubChoice = match &rw.fs_match {
            Some(m) => (
                m.stub,
                m.start,
                m.others.clone(),
                m.found.clone(),
                " [function match]",
            ),
            None => {
                let Some(f) = stubs_games::frame_step(&rw.build_id) else {
                    let profile = patches::frame_step_profile(&rw.build_id).unwrap_or("");
                    return Err(unported(rw, profile, "FRAME_STEP"));
                };
                (f, 0, Vec::new(), None, "")
            }
        };
        rw.fs_state_off = rw.key_page_off + 0x4000;
        if rw.far {
            // the loader supplies zero-filled BSS/key pages for a front patch area: reserve the frame state after the key page there too
            rw.image_size = rw.image_size.max(rw.fs_state_off + 0x4000);
        }
        let st = rw.fs_state_off;
        let tail_zero = rw
            .img
            .b
            .get(st as usize..)
            .map(|t| t.iter().all(|&x| x == 0))
            .unwrap_or(true);
        if !(st % 0x1000 == 0 && (rw.far || st + 0x40 <= rw.patch_off) && tail_zero) {
            return Err(Fail::new("frame step state page"));
        }
        // the area the patched function reaches: a main split in two has one on each side of its code (a build's own stubs have base 0)
        rw.use_area(base);
        let mut ctx = StubCtx {
            rw,
            state: st,
            base,
            render_scale: 0,
            step_max: 0,
            no_step: false,
            capabilities: Vec::new(),
            fps_ready: false,
            unity_qs: None,
            unity_target: None,
            ue_cvars: Vec::new(),
            others,
            found,
            scratch: 0,
            fps_mode,
            suffix,
            stat: "frame_step",
        };
        f(&mut ctx)?;
        let (rs, sm, ns, caps) = (
            ctx.render_scale,
            ctx.step_max,
            ctx.no_step,
            ctx.capabilities,
        );
        if rw.stats.iter().any(|(k, n)| *k == "frame_step" && *n > 0) {
            rw.render_scale = rs;
            rw.step_max = sm;
            rw.no_step = ns;
            rw.fs_capabilities = caps;
        } else {
            // an all-or-nothing matched stub left everything out (a missing other): publish no state page, or the host would present at fps_target without stubs
            rw.fs_state_off = 0;
        }
    }
    let mut scratch_next = rw.key_page_off + 0x4000 + 0x100; // `STUB_SCRATCH_CUR`: past the timing page's own data
    let registered = patches::stubs_profile(&rw.build_id);
    if let Some(profile) = registered {
        let Some(f) = stubs_games::stubs(&rw.build_id) else {
            return Err(unported(rw, profile, "STUBS"));
        };
        rw.use_area(0);
        let unity_qs = stub_unity_qs(rw);
        let unity_target = stub_unity_target(rw);
        let ue_cvars = rw.ue_cvars.clone();
        let state = rw.fs_state_off;
        let render_scale = rw.render_scale;
        let capabilities = rw.fs_capabilities.clone();
        let mut ctx = StubCtx {
            rw,
            state,
            base: 0,
            render_scale,
            step_max: 0,
            no_step: false,
            capabilities,
            fps_ready: false,
            unity_qs,
            unity_target,
            ue_cvars,
            others: Vec::new(),
            found: None,
            scratch: 0,
            fps_mode,
            suffix: "",
            stat: "stub",
        };
        f(&mut ctx)?;
        let (rs, caps, fps_ready) = (ctx.render_scale, ctx.capabilities, ctx.fps_ready);
        if state == 0 && (rs != 0 || !caps.is_empty()) {
            return Err(Fail::new("frame controls require an installed frame step"));
        }
        rw.render_scale = rs;
        rw.fs_capabilities = caps;
        if fps_ready {
            rw.native_fps_blocked = false;
        }
    } else if !rw.stub_matches.is_empty() {
        let profile = profile_name(rw);
        let required_names: Vec<&'static str> = patches::match_stub_rules(&profile, &rw.name)
            .iter()
            .filter(|r| r.fps_required)
            .map(|r| r.name)
            .collect();
        let matches = std::mem::take(&mut rw.stub_matches);
        let mut fps_ready_names: Vec<&'static str> = Vec::new();
        for m in matches {
            let scratch = alloc_scratch(rw, &mut scratch_next, m.rule.scratch)?;
            rw.use_area(m.start);
            let unity_qs = stub_unity_qs(rw);
            let unity_target = stub_unity_target(rw);
            let ue_cvars = rw.ue_cvars.clone();
            let state = rw.fs_state_off;
            let render_scale = rw.render_scale;
            let capabilities = rw.fs_capabilities.clone();
            let mut ctx = StubCtx {
                rw,
                state,
                base: m.start,
                render_scale,
                step_max: 0,
                no_step: false,
                capabilities,
                fps_ready: false,
                unity_qs,
                unity_target,
                ue_cvars,
                others: m.others,
                found: m.found,
                scratch,
                fps_mode,
                suffix: " [function match]",
                stat: "stub",
            };
            (m.stub)(&mut ctx)?;
            let (rs, caps, fps_ready) = (ctx.render_scale, ctx.capabilities, ctx.fps_ready);
            if state == 0 && (rs != 0 || !caps.is_empty()) {
                return Err(Fail::new("frame controls require an installed frame step"));
            }
            rw.render_scale = rs;
            rw.fs_capabilities = caps;
            if fps_ready {
                fps_ready_names.push(m.rule.name);
            }
        }
        if !required_names.is_empty() && required_names.iter().all(|n| fps_ready_names.contains(n))
        {
            rw.native_fps_blocked = false;
        }
    }
    // the shared (engine-wide) matched stubs: placed by their function, ctx.base its start
    let shared = std::mem::take(&mut rw.shared_stub_matches);
    for m in shared {
        let scratch = alloc_scratch(rw, &mut scratch_next, m.rule.scratch)?;
        rw.use_area(m.start);
        let unity_qs = stub_unity_qs(rw);
        let unity_target = stub_unity_target(rw);
        let mut ctx = StubCtx {
            rw,
            state: 0,
            base: m.start,
            render_scale: 0,
            step_max: 0,
            no_step: false,
            capabilities: Vec::new(),
            fps_ready: false,
            unity_qs,
            unity_target,
            ue_cvars: Vec::new(),
            others: m.others,
            found: m.found,
            scratch,
            fps_mode,
            suffix: " [function match]",
            stat: "stub",
        };
        (m.stub)(&mut ctx)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rewriter::{Img, Options};
    use crate::sites::tests::minimal_rw;
    use ibuilder_a64::asm;

    /// The timing page's trampolines with a patch area past a `b`'s reach (an Unreal text of more than 128 MiB): both ways go through padding words, instead of failing the whole module
    #[test]
    fn the_timing_page_stubs_reach_a_far_patch_area_through_hops() {
        let opts = Options::default();
        let mut rw = minimal_rw(&opts);
        let (level5, tls) = (0x100usize, 0x180usize);
        let mut img = vec![0u8; 0xC000];
        // a function that ends at 0x2fe0, padding up to the next one at 0x3000: the words a hop may take
        img[0x2fe0..0x2fe4].copy_from_slice(&0xD65F_03C0u32.to_le_bytes());
        img[level5..level5 + 8].copy_from_slice(&[0x11; 8]);
        img[tls..tls + 4].copy_from_slice(&[0x22; 4]);
        rw.img = Img::new(img, 0x4000);
        rw.starts = vec![0x3000];
        rw.patch_off = 0x0800_1000;
        rw.key_page_off = 0x0810_0000;
        rw.level5_startup = Some((level5 as i64, 0x9000));
        rw.ue_malloc = Some(crate::detect::ue_malloc::Found {
            calls: Vec::new(),
            vtable: 0,
            slot: 0,
            publish: None,
            tls_calls: vec![(tls as i64, 3)],
        });
        emit_timing_page_stubs(&mut rw).unwrap();
        let dest = |at: i64, w: u32| {
            assert_eq!(w >> 26, 5, "a b at {at:#x}: {w:#010x}");
            at + i64::from(((w << 6) as i32) >> 4)
        };
        // the TLS callback's three words are first in the patch area, Level-5's eight after them
        for (site, entry) in [
            (tls as i64, rw.patch_off),
            (level5 as i64, rw.patch_off + 12),
        ] {
            let hop = dest(site, rw.img.w(site));
            assert!((0x2fe4..0x3000).contains(&hop), "{hop:#x}");
            assert_eq!(dest(hop, rw.img.w(hop)), entry);
        }
        assert_eq!(rw.img.w(level5 as i64 + 4), asm::NOP);
        let back = rw.patch_front.len() as i64 - 4;
        let w = u32::from_le_bytes(rw.patch_front[back as usize..].try_into().unwrap());
        let hop = dest(rw.patch_off + back, w);
        assert_eq!(dest(hop, rw.img.w(hop)), level5 as i64 + 8);
    }
}
