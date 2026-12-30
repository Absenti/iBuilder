//! The semantics `gameapp/test_resume.py` tests (what keeps a build going when the phone interferes, docs/DECISIONS.md traps 74-76), as Rust tests. `// py:` names the Python check.
//! Not carried over: the split's `JobMemo` / stand-in-engine checks (an interrupted split resumed is byte-identical): those test `shader_device.py`, i.e. the `ibuilder-shader` crate's
//! memo, and are listed in docs/chain/PIPELINE-RUST.md as that crate's; and the "markers the build script looks for" source grep.

mod common;

use common::*;
use ibuilder_pipeline::adapters::*;
use ibuilder_pipeline::gate::ShaderMemoryGate;
use ibuilder_pipeline::log::{MemLog, NullLog};
use ibuilder_pipeline::markers::*;
use ibuilder_pipeline::memory::{AddressSpace, FakeMem};
use ibuilder_pipeline::rewrite::{rewrite_cache_dir, rewrite_is_cached, rewrite_key};
use ibuilder_pipeline::shaders::*;
use ibuilder_pipeline::testutil::set_mtime;
use ibuilder_pipeline::thermal::*;
use ibuilder_pipeline::timings::*;
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

// ---- the thermal file ---------------------------------------------------------------------------------------------------------------------------------------

#[test]
fn the_thermal_file_reads() {
    // py: "no thermal file reads as "0 0"", ""2 1": serious, Low performance on", "a garbled file reads as "0 0"", "a line with the state only: low performance off", "a state out of range is clamped"
    let d = ibuilder_pipeline::testutil::TempDir::new("thermal");
    let path = d.join("gameapp.thermal");
    assert_eq!(read_thermal(&path), (0, false));
    write(&path, "2 1\n");
    assert_eq!(read_thermal(&path), (2, true));
    write(&path, "garbage");
    assert_eq!(read_thermal(&path), (0, false));
    write(&path, "3\n");
    assert_eq!(read_thermal(&path), (3, false));
    write(&path, "9 1");
    assert_eq!(read_thermal(&path), (3, true));
    write(&path, "-4 0");
    assert_eq!(
        read_thermal(&path),
        (0, false),
        "a negative state is clamped to nominal"
    );
    write(&path, "2 x");
    assert_eq!(
        read_thermal(&path),
        (0, false),
        "a garbled second field makes the whole read '0 0', as int() raising did"
    );
}

type SleepHook = Box<dyn Fn(usize) + Send + Sync>;

/// a clock and a sleep that agree: sleeping moves time, and calls a hook (the test changes the thermal file there)
struct FakeClock {
    t: Mutex<f64>,
    slept: AtomicUsize,
    hook: Mutex<Option<SleepHook>>,
}
impl FakeClock {
    fn new(hook: Option<SleepHook>) -> Arc<FakeClock> {
        Arc::new(FakeClock {
            t: Mutex::new(1000.0),
            slept: AtomicUsize::new(0),
            hook: Mutex::new(hook),
        })
    }
    fn advance(&self, s: f64) {
        *self.t.lock().unwrap() += s;
    }
}
impl Clock for FakeClock {
    fn now(&self) -> f64 {
        *self.t.lock().unwrap()
    }
    fn sleep(&self, s: f64) {
        *self.t.lock().unwrap() += s;
        let n = self.slept.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(h) = self.hook.lock().unwrap().as_ref() {
            h(n);
        }
    }
}

#[test]
fn the_gate_reads_cheaply_caps_low_performance_and_pauses_once_for_serious_heat() {
    // py: "50 asks within the poll interval read the file once", "and again once the interval has passed", "Low performance mode: at most 2 jobs", "off again: no cap"
    let d = ibuilder_pipeline::testutil::TempDir::new("gate");
    let path = d.join("gameapp.thermal");
    let lines = MemLog::new();
    let clock = FakeClock::new(None);
    let gate = ThermalGate::new(&path, lines.clone(), clock.clone());
    write(&path, "0 0\n");
    for _ in 0..50 {
        gate.wait(2, "stage 3");
        gate.parallel_cap();
    }
    assert_eq!(gate.file_reads(), 1);
    clock.advance(3.5);
    gate.parallel_cap();
    assert_eq!(gate.file_reads(), 2);
    write(&path, "1 1\n");
    clock.advance(3.5);
    assert_eq!(gate.parallel_cap(), Some(2));
    write(&path, "1 0\n");
    clock.advance(3.5);
    assert_eq!(gate.parallel_cap(), None);

    // py: "state serious: the job waits until the state is fair or nominal", "one "cooling down" line for the pause (not one per poll)", "and one line saying how long it lasted",
    //     "the seconds are totalled for the timings row", "state fair: nothing waits"
    let states = ["2 0\n", "3 0\n", "2 0\n", "1 0\n"];
    write(&path, states[0]);
    let p2 = path.clone();
    let clock2 = FakeClock::new(Some(Box::new(move |n| {
        write(&p2, states[n.min(states.len() - 1)])
    })));
    let lines = MemLog::new();
    let gate2 = ThermalGate::new(&path, lines.clone(), clock2.clone());
    let waited = gate2.wait(2, "stage 3");
    assert!(
        waited >= 3.0 * ThermalGate::POLL && gate2.read().0 == 1,
        "{waited} {:?}",
        gate2.read()
    );
    let cooling = lines
        .lines()
        .into_iter()
        .filter(|l| l.contains("cooling down"))
        .count();
    assert!(
        cooling == 1 && lines.lines().len() == 2,
        "{:?}",
        lines.lines()
    );
    assert!(lines.last().unwrap().contains("cooled down after"));
    assert!(gate2.paused_s() >= 3.0 * ThermalGate::POLL);
    lines.clear();
    assert!(gate2.wait(2, "stage 3") == 0.0 && lines.lines().is_empty());
}

#[test]
fn six_jobs_held_back_at_once_make_one_pause_and_one_line() {
    // py: "six jobs held back at once while it is hot", "all go on when it cools, with one "cooling down" line"
    let d = ibuilder_pipeline::testutil::TempDir::new("gate6");
    let path = d.join("gameapp.thermal");
    write(&path, "2 0\n");
    let lines = MemLog::new();
    let gate = Arc::new(ThermalGate::new(&path, lines.clone(), RealClock::new()));
    gate.set_poll(0.05);
    let done = Arc::new(AtomicUsize::new(0));
    let hs: Vec<_> = (0..6)
        .map(|_| {
            let (g, dn) = (gate.clone(), done.clone());
            std::thread::spawn(move || {
                g.wait(2, "stage 3");
                dn.fetch_add(1, Ordering::SeqCst);
            })
        })
        .collect();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        done.load(Ordering::SeqCst),
        0,
        "six jobs held back at once while it is hot"
    );
    write(&path, "1 0\n");
    for h in hs {
        h.join().unwrap();
    }
    assert_eq!(done.load(Ordering::SeqCst), 6);
    assert_eq!(
        lines
            .lines()
            .into_iter()
            .filter(|l| l.contains("cooling down"))
            .count(),
        1,
        "{:?}",
        lines.lines()
    );
}

#[test]
fn the_rewrite_waits_between_modules_only_at_critical() {
    // py: "the rewrite does not pause at serious (level 3 only)", "at critical it waits until the state is below 3"
    let d = ibuilder_pipeline::testutil::TempDir::new("gate-rw");
    let path = d.join("gameapp.thermal");
    write(&path, "2 0\n");
    let gate4 = ThermalGate::new(&path, Arc::new(NullLog), FakeClock::new(None));
    assert_eq!(gate4.wait(3, "stage 2 rewrite"), 0.0);
    let states4 = ["3 0\n", "2 0\n"];
    write(&path, states4[0]);
    let p2 = path.clone();
    let c4 = FakeClock::new(Some(Box::new(move |n| write(&p2, states4[n.min(1)]))));
    let gate5 = ThermalGate::new(&path, Arc::new(NullLog), c4);
    assert!(gate5.wait(3, "stage 2 rewrite") > 0.0 && gate5.read().0 == 2);
}

// ---- the memory gate asks the thermal gate ----------------------------------------------------------------------------------------------------------------------------

fn run_jobs(thermal: Arc<ThermalGate>, n: usize, hold: Duration) -> usize {
    let gate = Arc::new(ShaderMemoryGate::new(
        Arc::new(FakeMem::new(0)),
        Arc::new(NullLog),
        Some(thermal),
        RealClock::new(),
    ));
    let live = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let hs: Vec<_> = (0..n)
        .map(|_| {
            let (g, l, p) = (gate.clone(), live.clone(), peak.clone());
            std::thread::spawn(move || {
                g.run(|| {
                    let now = l.fetch_add(1, Ordering::SeqCst) + 1;
                    p.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(hold);
                    l.fetch_sub(1, Ordering::SeqCst);
                })
            })
        })
        .collect();
    for h in hs {
        h.join().unwrap();
    }
    peak.load(Ordering::SeqCst)
}

#[test]
fn the_memory_gate_asks_the_thermal_gate() {
    // "nothing hot: all six run together", "Low performance mode: no more than 2 at once, all still run", "serious heat: the job still starts
    // (the governor off is full speed)", "critical heat: no new job starts", "it starts once the phone is back to fair"
    let d = ibuilder_pipeline::testutil::TempDir::new("memgate");
    let path = d.join("gameapp.thermal");
    let mk = |poll: f64| {
        let t = Arc::new(ThermalGate::new(&path, Arc::new(NullLog), RealClock::new()));
        t.set_poll(poll);
        t
    };
    write(&path, "0 0\n");
    assert_eq!(run_jobs(mk(3.0), 6, Duration::from_millis(150)), 6);
    write(&path, "0 1\n");
    assert_eq!(run_jobs(mk(3.0), 6, Duration::from_millis(150)), 2);
    write(&path, "2 0\n");
    assert_eq!(
        run_jobs(mk(0.05), 1, Duration::from_millis(50)),
        1,
        "serious heat: the job starts (only critical heat stops new work)"
    );
    write(&path, "3 0\n");
    let th = mk(0.05);
    let gate = Arc::new(ShaderMemoryGate::new(
        Arc::new(FakeMem::new(0)),
        Arc::new(NullLog),
        Some(th),
        RealClock::new(),
    ));
    let started = Arc::new(AtomicUsize::new(0));
    let (g, s) = (gate.clone(), started.clone());
    let t = std::thread::spawn(move || g.run(|| s.fetch_add(1, Ordering::SeqCst)));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        started.load(Ordering::SeqCst),
        0,
        "critical heat: no new job starts"
    );
    write(&path, "1 0\n");
    t.join().unwrap();
    assert_eq!(started.load(Ordering::SeqCst), 1);
}

// ---- the work folder: same inputs resume, others start again ---------------------------------------------------------------------------------------------------------

#[test]
fn the_work_folder_same_inputs_resume_others_start_again() {
    // py: "no folder: a fresh start", "a split that was not finished has no result", "the same inputs: the folder is kept", "a half-written job file is gone", "other inputs: the folder is emptied",
    //     "a folder from before resume existed is emptied"
    let fx = Fx::new();
    let work = fx.p("shaders/T.work");
    let mut r = ShaderResume::new(&work, "sig-a");
    assert!(!r.open() && r.jobs_dir().is_dir());
    write(work.join("pkg/ps_a.bin"), "x");
    for t in ["shader_map.tsv", "shader_facts.tsv"] {
        write(work.join("tables").join(t), "x");
    }
    assert_eq!(
        r.split_done(),
        None,
        "a split that was not finished has no result"
    );
    r.mark_split(120);
    write(work.join("splitjobs/half.pkl.tmp-1-1"), "x");
    let mut r2 = ShaderResume::new(&work, "sig-a");
    assert!(r2.open() && r2.split_done() == Some(120));
    assert!(!work.join("splitjobs/half.pkl.tmp-1-1").exists());
    // the split's finished jobs go once the split is recorded as done, never before: a split that is not is made again from them
    write(work.join("splitjobs/done.job"), "x");
    fs::remove_file(work.join("split.ok")).unwrap();
    r2.drop_split_jobs();
    assert!(work.join("splitjobs/done.job").is_file());
    r2.mark_split(120);
    r2.drop_split_jobs();
    assert!(!work.join("splitjobs").exists() && r2.split_done() == Some(120));
    let mut r3 = ShaderResume::new(&work, "sig-b");
    assert!(!r3.open() && !work.join("pkg").exists() && r3.split_done().is_none());
    fs::remove_file(work.join("resume.json")).unwrap();
    write(work.join("pkg/leftover"), "x");
    assert!(!ShaderResume::new(&work, "sig-a").open() && !work.join("pkg").exists());
}

#[test]
fn the_signature_follows_the_inputs_not_their_times() {
    // py: "the signature ignores a file's time", "and changes with the DLC", "with the profile table", "with the translation chain", "with the game's files"
    let fx = Fx::new();
    let (a, b, d, m) = (
        fx.p("RomFS.img"),
        fx.p("main"),
        fx.p("derived"),
        fx.p("aoc.img"),
    );
    write(&a, "rom".repeat(100000));
    write(&b, "main");
    write(d.join("game.tsv"), "title_id\tT\n");
    write(&m, "dlc1");
    let sig = |chain: &str| {
        shader_work_signature(
            "split1",
            "T",
            chain,
            std::slice::from_ref(&m),
            &a,
            &b,
            Some(&d),
        )
    };
    let s1 = sig("chain");
    set_mtime(&a, 1);
    assert_eq!(
        sig("chain"),
        s1,
        "a new extraction of the same bytes still resumes"
    );
    write(&m, "dlc2");
    assert_ne!(sig("chain"), s1, "and changes with the DLC");
    write(&m, "dlc1");
    write(d.join("game.tsv"), "title_id\tT\nx\t1\n");
    assert_ne!(sig("chain"), s1, "with the profile table");
    write(d.join("game.tsv"), "title_id\tT\n");
    assert_ne!(sig("other"), s1, "with the translation chain");
    write(&a, format!("{}more", "rom".repeat(100000)));
    assert_ne!(sig("chain"), s1, "with the game's files");
    assert_eq!(s1.len(), 24);
}

#[test]
fn the_fingerprint_covers_the_first_and_last_four_mib_of_a_big_file() {
    let fx = Fx::new();
    let p = fx.p("big.img");
    let mut data = vec![7u8; 20 << 20];
    write(&p, &data);
    let f1 = file_fingerprint(&p);
    data[10 << 20] = 9; // in the middle: not read, so the same fingerprint (a RomFS.img is many GB)
    write(&p, &data);
    assert_eq!(file_fingerprint(&p), f1);
    data[(20 << 20) - 1] = 1; // in the last 4 MiB
    write(&p, &data);
    assert_ne!(file_fingerprint(&p), f1);
    assert_eq!(file_fingerprint(&fx.p("missing")), "-");
}

// ---- build_shaders_on_device resumes ------------------------------------------------------------------------------------------------------------------------------------------

/// The Python test's STUB `shader_device`: counts calls; `kill` makes the build die (the process is gone).
#[derive(Default)]
struct Stub {
    splits: AtomicUsize,
    builds: AtomicUsize,
    cas: Mutex<Vec<PathBuf>>,
    jobs: Mutex<Vec<usize>>,
    carve: Mutex<Vec<bool>>,
    /// the pipeline record each translation was given: its `.gz`, its `.tsv`
    lists: Mutex<Vec<(Option<String>, Option<String>)>>,
    kill: bool,
}
impl ShaderBackend for Stub {
    fn split_version(&self) -> String {
        "stubsplit".into()
    }
    fn split(
        &self,
        req: &SplitRequest<'_>,
        _log: &dyn ibuilder_pipeline::log::Log,
    ) -> ibuilder_pipeline::Result<SplitResult> {
        self.splits.fetch_add(1, Ordering::SeqCst);
        self.jobs.lock().unwrap().push(req.jobs);
        self.carve.lock().unwrap().push(req.carve);
        fs::create_dir_all(req.pkg_dir)?;
        fs::create_dir_all(req.tables_dir)?;
        fs::write(req.pkg_dir.join("ps_a.bin"), b"x")?;
        for t in [
            "shader_map.tsv",
            "shader_facts.tsv",
            "shader_pairs.tsv",
            "pso_pairs.tsv",
        ] {
            fs::write(req.tables_dir.join(t), "#\n")?;
        }
        fs::write(
            ibuilder_pipeline::adapters::split_record_path(req.tables_dir),
            "revs\tunity=4\nuses\tunity\n",
        )?;
        Ok(SplitResult {
            shaders: 42,
            jobs_reused: 0,
            jobs_ran: 1,
        })
    }
    fn build(
        &self,
        req: &BuildRequest<'_>,
        _p: &mut dyn FnMut(&str),
    ) -> ibuilder_pipeline::Result<PathBuf> {
        self.builds.fetch_add(1, Ordering::SeqCst);
        self.cas.lock().unwrap().push(req.cas.to_path_buf());
        if self.kill {
            panic!("the process was killed");
        }
        let record = |n: &str| fs::read_to_string(req.profile_dir.join(req.game_id).join(n)).ok();
        self.lists
            .lock()
            .unwrap()
            .push((record("pso_manifest.tsv.gz"), record("pso_manifest.tsv")));
        fs::create_dir_all(req.out_dir.join("_work/profile").join(req.game_id))?;
        let img = req.out_dir.join(format!("b-{}.img", req.chain));
        fs::write(&img, b"image")?;
        Ok(img)
    }
    fn live_translate(
        &self,
        _r: &LiveRequest<'_>,
        _l: &dyn ibuilder_pipeline::log::Log,
    ) -> ibuilder_pipeline::Result<LiveResult> {
        Ok(LiveResult::default())
    }
}

const STID: &str = "0100AAAA00000000";
const CHAIN: &str = "cc0f2129e1de";

fn with_stub(fx: &mut Fx, kill: bool) -> Arc<Stub> {
    let s = Arc::new(Stub {
        kill,
        ..Default::default()
    });
    fx.ctx.adapters.shaders = Some(s.clone());
    s
}

/// Speed-up B6 / B2: a backend that builds `library` with its digests table, and tells what it found of the previous library in `<out>/prev` (as the real build's store does)
struct PrevStub {
    split_ver: &'static str,
    library: &'static str,
    /// "ok", "kill" (the process dies), "fail", "stop" (a person cancelled: the build ends with "cancelled")
    mode: &'static str,
    saw_prev: Mutex<Option<String>>,
}

impl PrevStub {
    fn new(split_ver: &'static str, library: &'static str, mode: &'static str) -> Arc<PrevStub> {
        Arc::new(PrevStub {
            split_ver,
            library,
            mode,
            saw_prev: Mutex::new(None),
        })
    }
}

impl ShaderBackend for PrevStub {
    fn split_version(&self) -> String {
        self.split_ver.into()
    }
    fn split(
        &self,
        req: &SplitRequest<'_>,
        _log: &dyn ibuilder_pipeline::log::Log,
    ) -> ibuilder_pipeline::Result<SplitResult> {
        fs::create_dir_all(req.pkg_dir)?;
        fs::create_dir_all(req.tables_dir)?;
        fs::write(req.pkg_dir.join("ps_a.bin"), b"x")?;
        for t in SHADER_TABLES {
            fs::write(req.tables_dir.join(t), "#\n")?;
        }
        fs::write(req.tables_dir.join("shader_map.tsv"), rows(3))?;
        Ok(SplitResult {
            shaders: 42,
            jobs_reused: 0,
            jobs_ran: 1,
        })
    }
    fn build(
        &self,
        req: &BuildRequest<'_>,
        p: &mut dyn FnMut(&str),
    ) -> ibuilder_pipeline::Result<PathBuf> {
        let prev = req.out_dir.join(PREV_LIBRARY);
        let old = fs::read_to_string(prev.join(format!("b-{}.img", req.chain))).ok();
        if old.is_some() {
            assert!(prev.join(format!("b-{}.img.digests", req.chain)).is_file());
            fs::write(
                prev.join(PREV_REUSE),
                "state\tused\nentries\t41\nlooked\t42\nhits\t40\n",
            )?;
        }
        *self.saw_prev.lock().unwrap() = old;
        for _ in 0..2 {
            (req.tools.xlate)(&["jobs.json".to_string(), "out".to_string()]);
        }
        for _ in 0..3 {
            (req.tools.spirv_cross)(&["--version".to_string()]);
        }
        p("shader cache: hit 40, rebuilt 2");
        match self.mode {
            "kill" => panic!("the process was killed"),
            "stop" => {
                return Err(ibuilder_pipeline::error::PipelineError::failed("cancelled"));
            }
            "fail" => {
                return Err(ibuilder_pipeline::error::PipelineError::failed(
                    "a tool broke",
                ));
            }
            _ => {}
        }
        fs::create_dir_all(req.out_dir.join("_work/profile").join(req.game_id))?;
        let img = req.out_dir.join(format!("b-{}.img", req.chain));
        fs::write(&img, self.library)?;
        fs::write(
            req.out_dir.join(format!("b-{}.img.digests", req.chain)),
            format!("table of {}", self.library),
        )?;
        Ok(img)
    }
    fn live_translate(
        &self,
        _r: &LiveRequest<'_>,
        _l: &dyn ibuilder_pipeline::log::Log,
    ) -> ibuilder_pipeline::Result<LiveResult> {
        Ok(LiveResult::default())
    }
}

#[test]
fn a_stale_library_serves_its_rebuild_and_goes_once_the_new_one_is_in_place() {
    // speed-up B6: a re-split's build takes the unchanged shaders from the old library, which stays in place through a kill and a failure, and goes once the new one is installed
    let mut fx = Fx::stage3(STID, CHAIN);
    let pack = fx.p(&format!("shaders/{STID}"));
    let work = fx.p(&format!("shaders/{STID}.work"));
    let lib = format!("b-{CHAIN}.img");
    let first = PrevStub::new("split-1", "LIB-1", "ok");
    fx.ctx.adapters.shaders = Some(first.clone());
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert_eq!(
        *first.saw_prev.lock().unwrap(),
        None,
        "a first build has no previous library"
    );
    assert_eq!(
        fs::read_to_string(pack.join(format!("{lib}.digests"))).unwrap(),
        "table of LIB-1",
        "the digests table goes into the pack with the library"
    );
    // B2: the build's time split and the CPU it took
    assert!(
        fx.log.contains("stage 3 shaders: build ")
            && fx.log.contains("translator ")
            && fx.log.contains("in 2 calls, SPIRV-Cross ")
            && fx
                .log
                .contains("in 3 calls (summed over threads); shader cache hit 40, rebuilt 2"),
        "{:?}",
        fx.log.lines()
    );
    assert!(
        fx.log.contains("cores busy on average"),
        "{:?}",
        fx.log.lines()
    );

    // another split version: the pack is stale, and stays in place; this build is killed
    fx.log.clear();
    let killed = PrevStub::new("split-2", "LIB-2", "kill");
    fx.ctx.adapters.shaders = Some(killed.clone());
    assert!(catch_unwind(AssertUnwindSafe(|| build_shaders_on_device(&mut fx.ctx))).is_err());
    assert!(
        fx.log
            .contains("stays in place until the new library is installed"),
        "{:?}",
        fx.log.lines()
    );
    assert_eq!(killed.saw_prev.lock().unwrap().as_deref(), Some("LIB-1"));
    let in_place = || fs::read_to_string(pack.join(&lib)).unwrap();
    assert_eq!(in_place(), "LIB-1", "the game still has its library");
    assert!(
        !work.join(PREV_LIBRARY).exists(),
        "nothing of the game's is in the folder a cancel removes"
    );

    // the resumed run takes it again, and once the new library is in place it is gone with the work folder
    fx.log.clear();
    let resumed = PrevStub::new("split-2", "LIB-2", "ok");
    fx.ctx.adapters.shaders = Some(resumed.clone());
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert_eq!(resumed.saw_prev.lock().unwrap().as_deref(), Some("LIB-1"));
    assert!(
        fx.log.contains("half the usual"),
        "a kill is still a kill: {:?}",
        fx.log.lines()
    );
    assert!(
        fx.log
            .contains("stage 3 shaders: 40 of 42 shaders taken from the previous library"),
        "{:?}",
        fx.log.lines()
    );
    assert_eq!(fs::read_to_string(pack.join(&lib)).unwrap(), "LIB-2");
    assert_eq!(
        fs::read_to_string(pack.join(format!("{lib}.digests"))).unwrap(),
        "table of LIB-2"
    );
    assert!(!work.exists());

    // a re-split whose build fails: the work folder goes, the library stays, and serves the next build
    fx.log.clear();
    let failed = PrevStub::new("split-3", "LIB-3", "fail");
    fx.ctx.adapters.shaders = Some(failed.clone());
    assert!(build_shaders_on_device(&mut fx.ctx).is_none());
    assert_eq!(failed.saw_prev.lock().unwrap().as_deref(), Some("LIB-2"));
    assert!(!work.exists());
    assert_eq!(in_place(), "LIB-2");
    // a library with no digests table (built before B6, or imported): its rebuild has nothing to take
    let plain = PrevStub::new("split-3", "LIB-3", "ok");
    fx.ctx.adapters.shaders = Some(plain.clone());
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert_eq!(plain.saw_prev.lock().unwrap().as_deref(), Some("LIB-2"));
    fs::remove_file(pack.join(format!("{lib}.digests"))).unwrap();
    let after = PrevStub::new("split-4", "LIB-4", "ok");
    fx.ctx.adapters.shaders = Some(after.clone());
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert_eq!(*after.saw_prev.lock().unwrap(), None);
    assert_eq!(fs::read_to_string(pack.join(&lib)).unwrap(), "LIB-4");

    // an app from before 2026-12-23 moved the library out of its pack before the build, and that build was cancelled: the next one takes it from there
    fs::create_dir_all(work.join(PREV_LIBRARY)).unwrap();
    for f in [lib.clone(), format!("{lib}.digests")] {
        fs::rename(pack.join(&f), work.join(PREV_LIBRARY).join(&f)).unwrap();
    }
    fs::remove_dir_all(&pack).unwrap();
    let after = PrevStub::new("split-5", "LIB-5", "ok");
    fx.ctx.adapters.shaders = Some(after.clone());
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert_eq!(after.saw_prev.lock().unwrap().as_deref(), Some("LIB-4"));
    assert_eq!(fs::read_to_string(pack.join(&lib)).unwrap(), "LIB-5");
    assert!(!work.exists());
}

/// What « Jouer » finds after a build: the framework and the flat modules, the game's ExeFS gone (put back after the boot). The code of the boot, and how often the guest ran.
fn play(fx: &mut Fx) -> (i32, usize) {
    let fw = fx.p("DmGameProbe.framework/DmGameProbe");
    write(&fw, "fw");
    write(fx.p("extract/flat/main"), "flat");
    fx.set_cfg("framework_out", &fw.to_string_lossy());
    write(fx.p("gameapp.boot-only"), "boot\n");
    let boot = FakeBoot::new(fx.p("gameapp.boot-only"), "ok");
    fx.ctx.adapters.boot = Some(boot.clone());
    let (exefs, away) = (fx.p("extract/ExeFS"), fx.p("extract/away"));
    fs::rename(&exefs, &away).unwrap();
    let rc = ibuilder_pipeline::boot::boot_only(&mut fx.ctx);
    fs::rename(&away, &exefs).unwrap();
    (rc, boot.calls())
}

/// C2-C-2.12: a built game whose rebuild (an update, a DLC, a setting) is cancelled, killed, refused for lack of space or fails is played with the library it had. The app removes
/// `<id>.work` after a cancel (`PartialBuild.discardAfterCancel`): nothing of the game's is only there.
#[test]
fn a_rebuild_that_does_not_finish_leaves_the_game_playable() {
    for (mode, free_gib) in [
        ("stop", "0"),
        ("kill", "0"),
        ("fail", "0"),
        ("ok", "1000000"),
    ] {
        let mut fx = Fx::stage3(STID, CHAIN);
        let pack = fx.p(&format!("shaders/{STID}"));
        let work = fx.p(&format!("shaders/{STID}.work"));
        fx.ctx.adapters.shaders = Some(PrevStub::new("split-1", "LIB-1", "ok"));
        build_shaders_on_device(&mut fx.ctx).expect("a library");
        assert_eq!(play(&mut fx), (0, 1), "{:?}", fx.log.lines());
        if free_gib == "1000000" {
            // Simulate a huge library so C2-17-1's size-based bound keeps the 1,000,000 GiB refusal active.
            let ptxt = pack.join("pack.txt");
            let mut t = fs::read_to_string(&ptxt).unwrap();
            t.push_str("lib_plain_bytes\t1073741824000000\n");
            write(&ptxt, &t);
        }
        let before = ibuilder_pipeline::testutil::tree_listing(&pack);

        write(fx.p("extract/RomFS.img"), "the game's update");
        fx.set_cfg("shader_free_gib", free_gib);
        fx.ctx.adapters.shaders = Some(PrevStub::new("split-1", "LIB-2", mode));
        let r = catch_unwind(AssertUnwindSafe(|| build_shaders(&mut fx.ctx)));
        assert!(!matches!(r, Ok(Ok(_))), "{mode}: {r:?}");
        assert_eq!(
            ibuilder_pipeline::testutil::tree_listing(&pack),
            before,
            "{mode}: nothing of the pack changed"
        );
        let _ = fs::remove_dir_all(&work);
        assert_eq!(play(&mut fx), (0, 1), "{mode}: {:?}", fx.log.lines());

        // and the rebuild that finishes replaces it
        fx.set_cfg("shader_free_gib", "0");
        assert!(shaders_will_build(&fx.ctx), "{mode}: still to be rebuilt");
        let last = PrevStub::new("split-1", "LIB-2", "ok");
        fx.ctx.adapters.shaders = Some(last.clone());
        build_shaders_on_device(&mut fx.ctx).expect("a library");
        assert_eq!(last.saw_prev.lock().unwrap().as_deref(), Some("LIB-1"));
        assert_eq!(
            fs::read_to_string(pack.join(format!("b-{CHAIN}.img"))).unwrap(),
            "LIB-2"
        );
        assert!(!shaders_will_build(&fx.ctx));
    }
}

/// The same for « this game holds no shader »: the marker goes once a library is there, and a library goes once the marker says there is none
#[test]
fn a_marker_and_a_library_are_replaced_not_removed_first() {
    let mut fx = Fx::stage3(STID, CHAIN);
    let pack = fx.p(&format!("shaders/{STID}"));
    let marker = fx.p(&format!("shaders/{STID}.none"));
    let none = |fx: &mut Fx| {
        fx.ctx.adapters.shaders = Some(Arc::new(ibuilder_pipeline::mock::MockShaders::default()));
    };
    none(&mut fx);
    assert!(matches!(build_shaders(&mut fx.ctx), Ok(None)));
    let said = fs::read_to_string(&marker).unwrap();
    // an app whose split may read the game: its build is stopped, the marker stays and the game boots as before
    fx.ctx.adapters.shaders = Some(PrevStub::new("split-1", "LIB-1", "stop"));
    assert!(build_shaders(&mut fx.ctx).is_err());
    assert_eq!(fs::read_to_string(&marker).unwrap(), said);
    assert_eq!(play(&mut fx), (0, 1), "{:?}", fx.log.lines());
    // it finishes: the library, no marker
    fx.ctx.adapters.shaders = Some(PrevStub::new("split-1", "LIB-1", "ok"));
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert!(!marker.exists() && pack.join(format!("b-{CHAIN}.img")).is_file());
    // a marker out of date beside a library that is not: the library is the answer, and is not built again
    write(&marker, "the split found 0 shaders\ndlc -\nsplit older\n");
    let same = PrevStub::new("split-1", "LIB-X", "ok");
    fx.ctx.adapters.shaders = Some(same.clone());
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert!(same.saw_prev.lock().unwrap().is_none() && !marker.exists());
    // the other way: a split that finds nothing any more says so, then the library goes
    none(&mut fx);
    assert!(matches!(build_shaders(&mut fx.ctx), Ok(None)));
    assert!(marker.is_file() && !pack.exists());
}

/// A library of another chain (an app update moved it): this host refuses it, the game's own engine still boots with it (`previous_engine`). It goes with the pack the new one replaces.
#[test]
fn a_library_of_another_chain_stays_until_the_new_one_is_installed() {
    let mut fx = Fx::stage3(STID, CHAIN);
    let pack = fx.p(&format!("shaders/{STID}"));
    let old = pack.join("b-19d183a2b462.img");
    write(&old, "OLD");
    write(pack.join("shader_map.tsv"), rows(3));
    fx.ctx.adapters.shaders = Some(PrevStub::new("split-1", "LIB-1", "stop"));
    assert!(build_shaders(&mut fx.ctx).is_err());
    assert_eq!(fs::read_to_string(&old).unwrap(), "OLD");
    fx.ctx.adapters.shaders = Some(PrevStub::new("split-1", "LIB-1", "ok"));
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert!(!old.exists() && pack.join(format!("b-{CHAIN}.img")).is_file());
    assert!(
        fx.log
            .contains("b-19d183a2b462.img removed (chain 19d183a2b462"),
        "{:?}",
        fx.log.lines()
    );
}

#[test]
fn waiting_pack_over_another_chain_stages_until_commit_library() {
    for shader_build in ["1", "0"] {
        let mut fx = Fx::stage3(STID, CHAIN);
        fx.set_cfg("shader_build", shader_build);
        let pack = fx.p(&format!("shaders/{STID}"));
        let old = pack.join("b-19d183a2b462.img");
        write(&old, "OLD");
        write(pack.join("shader_map.tsv"), rows(3));

        // Build a waiting `<STID>.shaders.tar` with the current chain's library.
        let src = fx.p("incoming-pack");
        write(src.join(format!("b-{CHAIN}.img")), "NEW");
        write(src.join("shader_map.tsv"), rows(3));
        write(
            src.join("pack.txt"),
            format!(
                "game\t{STID}\nchain\t{CHAIN}\nmade\ton mac\nshaders\t3\nsplit\tsplit-1\ndlc\t-\n"
            ),
        );
        let tar = fx.p(&format!("{STID}.shaders.tar"));
        let opts = ibuilder_pipeline::packtar::WriteOpts {
            compress: false,
            cancelled: &|| false,
            progress: &mut |_, _| {},
        };
        ibuilder_pipeline::packtar::write_pack(&src, STID, &tar, &opts).unwrap();

        fx.ctx.adapters.shaders = Some(PrevStub::new("split-1", "LIB-1", "ok"));
        let got = ibuilder_pipeline::shaders::stage_shaders(&mut fx.ctx).unwrap();
        assert!(
            got.is_some(),
            "shader_build={shader_build}: {:?}",
            fx.log.lines()
        );
        assert_eq!(
            fs::read_to_string(&old).unwrap(),
            "OLD",
            "old engine library must stay intact before commit_library (shader_build={shader_build})"
        );
        let work = fx.p(&format!("shaders/{STID}.work"));
        assert!(
            work.join("staged").join(format!("b-{CHAIN}.img")).is_file(),
            "waiting pack must be staged (shader_build={shader_build})"
        );
        assert!(
            work.join("kept.split").is_file(),
            "kept.split must sit beside staged so it is not treated as paused (shader_build={shader_build})"
        );
        assert!(fx.ctx.staged_library, "shader_build={shader_build}");
        assert!(!tar.exists(), "tar should be removed once staged");

        ibuilder_pipeline::shaders::commit_library(&mut fx.ctx).unwrap();
        assert!(!old.exists(), "old library removed on commit");
        assert_eq!(
            fs::read_to_string(pack.join(format!("b-{CHAIN}.img"))).unwrap(),
            "NEW"
        );
    }
}

#[test]
fn same_chain_library_bounds_need_and_stays_for_prev_src() {
    let mut fx = Fx::stage3(STID, CHAIN);
    let pack = fx.p(&format!("shaders/{STID}"));
    let lib = pack.join(format!("b-{CHAIN}.img"));
    let digests = pack.join(format!("b-{CHAIN}.img.digests"));
    write(&lib, "");
    fs::File::options()
        .write(true)
        .open(&lib)
        .unwrap()
        .set_len(4 * G)
        .unwrap();
    write(&digests, "table");
    write(pack.join("shader_map.tsv"), rows(3));
    write(
        pack.join("pack.txt"),
        format!(
            "game\t{STID}\nchain\t{CHAIN}\nmade\ton this device, 2026\nshaders\t3\nsplit\tsplit-1\ndlc\t-\n"
        ),
    );
    let free_gib = ibuilder_pipeline::sys::free_bytes(fx.docs()) as u64 / G;
    assert!(free_gib >= 12, "test requires >= 12 GiB free");
    fx.set_cfg("shader_free_gib", &(free_gib + 2).to_string());
    let stub = PrevStub::new("split-2", "LIB-2", "ok");
    fx.ctx.adapters.shaders = Some(stub.clone());
    let got = build_shaders_on_device(&mut fx.ctx);
    assert!(
        got.is_some(),
        "expected bounded need to fit: {:?}",
        fx.log.lines()
    );
    assert!(
        stub.saw_prev.lock().unwrap().is_some(),
        "same-chain library must not be removed before prev_src"
    );
}

#[test]
fn nothing_to_build_clears_stale_resume_work_folder_in_build_mode_only() {
    let make_current = |fx: &mut Fx| {
        let pack = fx.p(&format!("shaders/{STID}"));
        write(pack.join(format!("b-{CHAIN}.img")), "CUR");
        write(pack.join("shader_map.tsv"), rows(3));
        write(
            pack.join("pack.txt"),
            format!(
                "game\t{STID}\nchain\t{CHAIN}\nmade\ton this device, 2026\nshaders\t3\nsplit\tsplit-1\ndlc\t-\nair_emit\t1\n"
            ),
        );
        fx.ctx.adapters.shaders = Some(PrevStub::new("split-1", "CUR", "ok"));
    };

    // BootOnly must keep <tid>.work/resume.json
    let mut fx = Fx::stage3(STID, CHAIN);
    make_current(&mut fx);
    let work = fx.p(&format!("shaders/{STID}.work"));
    write(work.join("resume.json"), "{}");
    assert!(
        ibuilder_pipeline::shaders::ensure_shaders_for_boot(&mut fx.ctx)
            .unwrap()
            .is_some()
    );
    assert!(
        work.join("resume.json").is_file(),
        "BootOnly must keep resume.json"
    );

    // Build without kept.split must clear <tid>.work
    let mut fx = Fx::stage3(STID, CHAIN);
    make_current(&mut fx);
    let work = fx.p(&format!("shaders/{STID}.work"));
    write(work.join("resume.json"), "{}");
    assert!(
        ibuilder_pipeline::shaders::stage_shaders(&mut fx.ctx)
            .unwrap()
            .is_some()
    );
    assert!(
        !work.exists(),
        "Build must drop stale resume.json work folder"
    );

    // Build with kept.split must preserve <tid>.work
    let mut fx = Fx::stage3(STID, CHAIN);
    make_current(&mut fx);
    let work = fx.p(&format!("shaders/{STID}.work"));
    write(work.join("resume.json"), "{}");
    write(work.join("kept.split"), "2026");
    assert!(
        ibuilder_pipeline::shaders::stage_shaders(&mut fx.ctx)
            .unwrap()
            .is_some()
    );
    assert!(
        work.join("resume.json").is_file(),
        "kept.split must preserve work folder"
    );
}

#[test]
fn fast_boot_is_ignored_when_a_full_current_pack_is_rebuilt() {
    struct CaptureFastBoot {
        inner: Arc<PrevStub>,
        seen: Arc<Mutex<Option<u8>>>,
    }
    impl ibuilder_pipeline::adapters::ShaderBackend for CaptureFastBoot {
        fn split_version(&self) -> String {
            self.inner.split_version()
        }
        fn shader_chain(&self) -> Option<String> {
            self.inner.shader_chain()
        }
        fn split(
            &self,
            req: &ibuilder_pipeline::adapters::SplitRequest<'_>,
            log: &dyn ibuilder_pipeline::log::Log,
        ) -> ibuilder_pipeline::Result<ibuilder_pipeline::adapters::SplitResult> {
            self.inner.split(req, log)
        }
        fn build(
            &self,
            req: &ibuilder_pipeline::adapters::BuildRequest<'_>,
            p: &mut dyn FnMut(&str),
        ) -> ibuilder_pipeline::Result<PathBuf> {
            *self.seen.lock().unwrap() = Some(ibuilder_pipeline::shaderpack::fast_boot_mode());
            self.inner.build(req, p)
        }
        fn live_translate(
            &self,
            r: &ibuilder_pipeline::adapters::LiveRequest<'_>,
            l: &dyn ibuilder_pipeline::log::Log,
        ) -> ibuilder_pipeline::Result<ibuilder_pipeline::adapters::LiveResult> {
            self.inner.live_translate(r, l)
        }
    }
    let mut fx = Fx::stage3(STID, CHAIN);
    let pack = fx.p(&format!("shaders/{STID}"));
    write(pack.join(format!("b-{CHAIN}.img")), "FULL");
    write(pack.join(format!("b-{CHAIN}.img.digests")), "table");
    write(pack.join("shader_map.tsv"), rows(3));
    write(
        pack.join("pack.txt"),
        format!(
            "game\t{STID}\nchain\t{CHAIN}\nmade\ton this device, 2026\nshaders\t3\nsplit\tsplit-1\ndlc\t-\nair_emit\t1\n"
        ),
    );
    write(fx.ctx.docs.app_settings(), "fast_boot_shaders\t1\n");
    let seen = Arc::new(Mutex::new(None));
    fx.ctx.adapters.shaders = Some(Arc::new(CaptureFastBoot {
        inner: PrevStub::new("split-2", "FULL-2", "ok"),
        seen: seen.clone(),
    }));
    assert!(build_shaders_on_device(&mut fx.ctx).is_some());
    assert!(
        !fx.log.contains("fast boot builds a partial library first"),
        "fast_boot must be ignored when rebuilding a full current pack: {:?}",
        fx.log.lines()
    );
    assert!(
        fx.log.contains("ignored") || *seen.lock().unwrap() == Some(0),
        "expected fast_boot=0: {:?}",
        fx.log.lines()
    );
}

#[test]
fn kept_single_file_cas_does_not_log_zero_files() {
    struct SingleFileCasStub {
        inner: Arc<PrevStub>,
        pack_path: PathBuf,
    }
    impl ibuilder_pipeline::adapters::ShaderBackend for SingleFileCasStub {
        fn split_version(&self) -> String {
            self.inner.split_version()
        }
        fn shader_chain(&self) -> Option<String> {
            self.inner.shader_chain()
        }
        fn split(
            &self,
            req: &ibuilder_pipeline::adapters::SplitRequest<'_>,
            log: &dyn ibuilder_pipeline::log::Log,
        ) -> ibuilder_pipeline::Result<ibuilder_pipeline::adapters::SplitResult> {
            self.inner.split(req, log)
        }
        fn build(
            &self,
            req: &ibuilder_pipeline::adapters::BuildRequest<'_>,
            p: &mut dyn FnMut(&str),
        ) -> ibuilder_pipeline::Result<PathBuf> {
            write(&self.pack_path, "single-file-cas-bytes");
            p("shader cache: single-file CAS holds 1234 entries, 0.50 GiB");
            self.inner.build(req, p)
        }
        fn live_translate(
            &self,
            r: &ibuilder_pipeline::adapters::LiveRequest<'_>,
            l: &dyn ibuilder_pipeline::log::Log,
        ) -> ibuilder_pipeline::Result<ibuilder_pipeline::adapters::LiveResult> {
            self.inner.live_translate(r, l)
        }
    }
    let mut fx = Fx::stage3(STID, CHAIN);
    fx.set_cfg("shader_cache_keep", "1");
    let pack_path = fx.p(&format!("shadercache/cas-{CHAIN}.pack"));
    fx.ctx.adapters.shaders = Some(Arc::new(SingleFileCasStub {
        inner: PrevStub::new("split-1", "LIB-1", "ok"),
        pack_path,
    }));
    assert!(build_shaders_on_device(&mut fx.ctx).is_some());
    assert!(
        !fx.log.contains("(0 files,"),
        "must not log 0 files for a non-empty single-file CAS: {:?}",
        fx.log.lines()
    );
    assert!(
        fx.log.contains("1234 entries"),
        "expected entry count in kept line: {:?}",
        fx.log.lines()
    );
}

/// The old library makes room only when the build fits thanks to it, and only once the game's shaders are read: a build stopped before that has cost the game nothing.
#[test]
fn an_old_library_makes_room_only_when_the_build_fits_without_it() {
    let mut fx = Fx::stage3(STID, CHAIN);
    let old = fx.p(&format!("shaders/{STID}/b-19d183a2b462.img"));
    write(fx.p(&format!("shaders/{STID}/shader_map.tsv")), rows(3));
    let free = ibuilder_pipeline::sys::free_bytes(fx.docs()) as u64 / G;
    // (its size in GiB: a sparse file, nothing is written; whether it is there after the build was refused or stopped)
    for (gib, stays) in [(1, true), (64, false)] {
        fs::File::create(&old).unwrap().set_len(gib * G).unwrap();
        fx.set_cfg("shader_free_gib", &(free + 32).to_string());
        fx.log.clear();
        let b = PrevStub::new("split-1", "LIB-1", "stop");
        fx.ctx.adapters.shaders = Some(b);
        let e = build_shaders(&mut fx.ctx).unwrap_err().to_string();
        assert_eq!(e.contains("GB free"), stays, "{e}");
        assert_eq!(old.exists(), stays, "{gib} GiB");
        assert_eq!(
            fx.log.contains("removed to make room"),
            !stays,
            "{:?}",
            fx.log.lines()
        );
    }
}

/// N211 / C27-1: a resumed build counts what its own `work/` already holds (and clears `work/out` before the gate),
/// without counting stale work that `resume.open()` will drop nor double-counting `work/prev` already in `old_libraries`.
#[test]
fn resumed_work_counts_toward_space_gate_without_stale_or_double_count() {
    let mut fx = Fx::stage3(STID, CHAIN);
    let work = fx.p(&format!("shaders/{STID}.work"));
    let free = ibuilder_pipeline::sys::free_bytes(fx.docs()) as u64 / G;

    // 1. Interrupted run leaves matching resume.json + split in `work/`
    fx.ctx.adapters.shaders = Some(PrevStub::new("split-1", "LIB-1", "stop"));
    assert!(build_shaders(&mut fx.ctx).is_err());
    let saved_resume = fs::read_to_string(work.join(ShaderResume::FILE)).unwrap();

    // Put a 64 GiB sparse file in `work/pkg/` and a leftover `work/out/stale.bin` from a killed build.
    let big_pkg = work.join("pkg/big.bin");
    fs::File::create(&big_pkg).unwrap().set_len(64 * G).unwrap();
    let stale_out = work.join("out/stale.bin");
    write(&stale_out, "killed-out");

    // 2. Resumed build with matching signature: `work/out` is cleared before the gate and `work/pkg` (64 GiB) counts.
    fx.set_cfg("shader_free_gib", &(free + 32).to_string());
    fx.log.clear();
    fx.ctx.adapters.shaders = Some(PrevStub::new("split-1", "LIB-1", "stop"));
    let e = build_shaders(&mut fx.ctx).unwrap_err().to_string();
    assert!(
        !e.contains("GB free"),
        "resumed work must pass space gate: {e}"
    );
    assert!(
        !stale_out.exists(),
        "work/out must be cleared before the space gate"
    );

    // 3. Stale `work/` (signature mismatch, will be dropped by `resume.open()`): must NOT count toward the space gate.
    write(
        work.join(ShaderResume::FILE),
        r#"{"sig":"stale-other-build"}"#,
    );
    write(&stale_out, "killed-out-2");
    fx.log.clear();
    fx.ctx.adapters.shaders = Some(PrevStub::new("split-1", "LIB-1", "stop"));
    let e = build_shaders(&mut fx.ctx).unwrap_err().to_string();
    assert!(
        e.contains("GB free"),
        "stale work must not count toward space gate: {e}"
    );
    assert!(
        !stale_out.exists(),
        "work/out is cleared even when the gate refuses"
    );

    // 4. `work/prev` is counted once via `old_libraries`, never double-counted in `resumed_work_bytes`.
    write(work.join(ShaderResume::FILE), &saved_resume);
    let _ = fs::remove_file(&big_pkg);
    let prev_img = work.join(PREV_LIBRARY).join(format!("b-{CHAIN}.img"));
    fs::create_dir_all(prev_img.parent().unwrap()).unwrap();
    fs::File::create(&prev_img)
        .unwrap()
        .set_len(20 * G)
        .unwrap();
    fx.log.clear();
    fx.ctx.adapters.shaders = Some(PrevStub::new("split-1", "LIB-1", "stop"));
    let e = build_shaders(&mut fx.ctx).unwrap_err().to_string();
    assert!(
        e.contains("GB free"),
        "20 GiB in work/prev must not double-count as 40 GiB against free+32: {e}"
    );
}

/// C2-C-2.15: `extract/ExeFS` left by another game's build that ended early. A launch that has to make this game's library must not read it.
#[test]
fn a_launch_does_not_make_its_library_from_another_games_exefs() {
    let mut npdm = b"META".to_vec();
    npdm.resize(0x98, 0);
    npdm[0x70..0x74].copy_from_slice(&0x80u32.to_le_bytes());
    npdm[0x80..0x84].copy_from_slice(b"ACI0");
    for (program, ours) in [
        (0x0100_AAAA_0000_0000u64, true),
        (0x0100_AAAA_0000_0001, true),
        (0x0100_BBBB_0000_0000, false),
    ] {
        let mut fx = Fx::stage3(STID, CHAIN);
        npdm[0x90..0x98].copy_from_slice(&program.to_le_bytes());
        write(fx.p("extract/ExeFS/main.npdm"), &npdm);
        let stub = with_stub(&mut fx, false);
        let r = ensure_shaders_for_boot(&mut fx.ctx);
        assert_eq!(r.is_ok(), ours, "{r:?}");
        assert_eq!(stub.splits.load(Ordering::SeqCst), usize::from(ours));
        assert_eq!(fx.p(&format!("shaders/{STID}")).exists(), ours);
        if !ours {
            assert!(r.unwrap_err().to_string().contains("0100BBBB00000000"));
        }
    }
}

/// C2-C-3.21: « Recherche générique de shaders » looks for shaders the split did not find: a game « without shaders » and a split kept from before are read again with it.
#[test]
fn the_generic_search_reads_the_game_again() {
    let mut fx = Fx::stage3(STID, CHAIN);
    let s = Arc::new(ibuilder_pipeline::mock::MockShaders::default());
    fx.ctx.adapters.shaders = Some(s.clone());
    let splits = |fx: &mut Fx| {
        let will = shaders_will_build(&fx.ctx);
        let before = s.splits.load(Ordering::SeqCst);
        build_shaders_on_device(&mut fx.ctx);
        let n = s.splits.load(Ordering::SeqCst) - before;
        assert_eq!(will, n == 1);
        n
    };
    let set = |fx: &Fx, on: u8| write(fx.ctx.docs.app_settings(), format!("shader_carve\t{on}\n"));
    assert_eq!(splits(&mut fx), 1);
    assert_eq!(splits(&mut fx), 0);
    set(&fx, 1);
    assert_eq!((splits(&mut fx), splits(&mut fx)), (1, 0), "once");
    set(&fx, 0);
    assert_eq!(splits(&mut fx), 0, "nothing with it is nothing without");

    let mut fx = Fx::stage3(STID, CHAIN);
    fx.set_cfg("shader_cache_keep", "1");
    let first = with_stub(&mut fx, false);
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert_eq!(*first.carve.lock().unwrap(), [false]);
    set(&fx, 1);
    let again = with_stub(&mut fx, false);
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert_eq!(*again.carve.lock().unwrap(), [true]);

    // turned on while a build runs (here from the translator's call): the pack says what it was made with, and the next build makes it again
    let mut fx = Fx::stage3(STID, CHAIN);
    let settings = fx.ctx.docs.app_settings();
    let mut tools = ibuilder_pipeline::mock::mock_tools();
    tools.xlate = Arc::new(move |_: &[String]| {
        write(&settings, "shader_carve\t1\n");
        ToolOutput::default()
    });
    fx.ctx.adapters.tools = Some(tools);
    fx.ctx.adapters.shaders = Some(PrevStub::new("split-1", "LIB-1", "ok"));
    let pack = build_shaders_on_device(&mut fx.ctx).expect("a library");
    let said = fs::read_to_string(pack.join("pack.txt")).unwrap();
    assert!(!said.contains("shader_carve"), "{said}");
    assert!(shaders_will_build(&fx.ctx));
}

#[test]
fn stage_3_ended_twice_in_a_row_resumes_on_one_thread() {
    // speed-up B1: the first resume keeps half its threads; when it is ended too, the next one is on 1 thread, as before B1
    let mut fx = Fx::stage3(STID, CHAIN);
    with_stub(&mut fx, true);
    assert!(catch_unwind(AssertUnwindSafe(|| build_shaders_on_device(&mut fx.ctx))).is_err());
    fx.log.clear();
    with_stub(&mut fx, true);
    assert!(catch_unwind(AssertUnwindSafe(|| build_shaders_on_device(&mut fx.ctx))).is_err());
    assert!(fx.log.contains("half the usual"), "{:?}", fx.log.lines());
    fx.log.clear();
    with_stub(&mut fx, false);
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert!(
        fx.log.contains("2 times in a row") && fx.log.contains("on 1 thread"),
        "{:?}",
        fx.log.lines()
    );
    assert!(!fx.p(&format!("shaders/{STID}.work")).exists());
}

#[test]
fn stage_3_ended_by_a_kill_resumes_without_reading_the_shaders_again() {
    // py: "stage 3 ended by a kill leaves its work folder, with the finished split", "and no library", "the next build does not read the game's shaders again", "it translates on 1 thread",
    //     "and builds the library", "the finished work folder is removed", "the translation cache is kept for a resume", "its numbers are recorded for the timings"
    let mut fx = Fx::stage3(STID, CHAIN);
    let killed = with_stub(&mut fx, true);
    let died = catch_unwind(AssertUnwindSafe(|| build_shaders_on_device(&mut fx.ctx))).is_err();
    let work = fx.p(&format!("shaders/{STID}.work"));
    assert!(
        died && work.is_dir() && work.join("split.ok").is_file(),
        "died={died}"
    );
    assert!(!fx.p(&format!("shaders/{STID}")).is_dir(), "no library");
    assert_eq!(killed.splits.load(Ordering::SeqCst), 1);
    // the next run (a new process: the stub is new, its counters start at zero)
    fx.log.clear();
    let stub = with_stub(&mut fx, false);
    let pack = build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert_eq!(
        stub.splits.load(Ordering::SeqCst),
        0,
        "{:?}",
        fx.log.lines()
    );
    assert!(fx.log.contains("not read again"));
    assert!(
        fx.log.contains("half the usual") && !fx.log.contains("on 1 thread"),
        "one kill: the resume keeps half its threads (speed-up B1), {:?}",
        fx.log.lines()
    );
    assert!(
        pack.join(format!("b-{CHAIN}.img")).is_file() && stub.builds.load(Ordering::SeqCst) == 1
    );
    assert!(!work.exists(), "the finished work folder is removed");
    assert_eq!(
        stub.cas.lock().unwrap()[0],
        fx.p("shadercache"),
        "the shared cache is the resume's cache"
    );
    assert!(
        fx.ctx.stats.get_int("shaders") == Some(42)
            && fx.ctx.stats.contains("split_s")
            && fx.ctx.stats.contains("translate_s")
            && fx.ctx.stats.get_int("split_reused") == Some(1),
        "{:?}",
        fx.ctx.stats
    );
    let pt = fs::read_to_string(pack.join("pack.txt")).unwrap();
    assert!(
        pt.contains(&format!(
            "game\t{STID}\nchain\t{CHAIN}\nmade\ton this device, "
        )) && pt.contains("shaders\t42\nsplit\tstubsplit\ndlc\t-\n"),
        "{pt}"
    );

    // py: "a changed game is not resumed: its shaders are read again"
    fs::remove_dir_all(&pack).unwrap();
    with_stub(&mut fx, true);
    let _ = catch_unwind(AssertUnwindSafe(|| build_shaders_on_device(&mut fx.ctx)));
    write(fx.p("extract/RomFS.img"), "a different game dump");
    fx.log.clear();
    let stub = with_stub(&mut fx, false);
    build_shaders_on_device(&mut fx.ctx);
    assert_eq!(
        stub.splits.load(Ordering::SeqCst),
        1,
        "{:?}",
        fx.log.lines()
    );
    assert!(fx.log.contains("is dropped"));

    // py: "shader_cache=0: the cache still lives in the work folder (so a kill is resumable)"
    let _ = fs::remove_dir_all(fx.p(&format!("shaders/{STID}")));
    fx.set_cfg("shader_cache", "0");
    let stub = with_stub(&mut fx, false);
    build_shaders_on_device(&mut fx.ctx);
    assert!(
        stub.cas
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .ends_with(format!("{STID}.work/cas")),
        "{:?}",
        stub.cas.lock().unwrap()
    );
    fx.ctx.cfg.remove("shader_cache");

    // py: "Low performance mode: the split reads with 2 jobs at most"
    let _ = fs::remove_dir_all(fx.p(&format!("shaders/{STID}")));
    write(fx.p("gameapp.thermal"), "0 1\n");
    fx.ctx.thermal.invalidate();
    let stub = with_stub(&mut fx, false);
    build_shaders_on_device(&mut fx.ctx);
    assert!(
        stub.jobs.lock().unwrap().iter().all(|j| *j <= 2),
        "{:?}",
        stub.jobs.lock().unwrap()
    );
}

/// The game's list is downloaded, not in the app any more: a build paused by an app that carried it goes on (the same list says it is the same build), a list that arrives
/// between a pause and the resume changes nothing, and stage 3 translates with the list, or with its mesh pairs alone when it is not on this device.
#[test]
fn a_paused_build_goes_on_when_its_list_is_downloaded() {
    use ibuilder_pipeline::seedlist::{SEED_GZ, SEED_TSV};
    let list = "S\taa_b\t0\nG\tv\tg\n";
    for (at_pause, at_resume) in [
        ("bundle", "downloaded"),
        ("nothing", "downloaded"),
        ("nothing", "nothing"),
        ("downloaded", "nothing"),
    ] {
        let mut fx = Fx::stage3(STID, CHAIN);
        fx.ctx.bundle = fx.p("Bundle.app");
        fs::remove_dir_all(fx.p("profile-derived")).unwrap();
        let games = fx.ctx.bundle.join("dm/games");
        let (bundled, downloaded) = (
            games.join(STID).join(SEED_GZ),
            fx.p(&format!("seed-lists/{STID}/{SEED_GZ}")),
        );
        write(
            games.join(STID).join("game.tsv"),
            format!("title_id\t{STID}\n"),
        );
        let put = |what: &str| {
            let _ = fs::remove_file(&bundled);
            let _ = fs::remove_file(&downloaded);
            let _ = fs::remove_file(games.join("pso_lists.tsv"));
            match what {
                "bundle" => write(&bundled, list),
                _ => {
                    write(games.join("pso_lists.tsv"), format!("G\t{STID}\tv\tg\n"));
                    if what == "downloaded" {
                        write(&downloaded, list);
                    }
                }
            }
        };
        put(at_pause);
        let killed = with_stub(&mut fx, true);
        assert!(catch_unwind(AssertUnwindSafe(|| build_shaders_on_device(&mut fx.ctx))).is_err());
        assert_eq!(killed.splits.load(Ordering::SeqCst), 1);
        put(at_resume);
        fx.log.clear();
        let stub = with_stub(&mut fx, false);
        let pack = build_shaders_on_device(&mut fx.ctx).expect("a library");
        assert_eq!(
            stub.splits.load(Ordering::SeqCst),
            0,
            "{at_pause} then {at_resume}: read again, {:?}",
            fx.log.lines()
        );
        let read = stub.lists.lock().unwrap().clone();
        let (gz, tsv) = &read[0];
        if at_resume == "downloaded" {
            assert_eq!((gz.as_deref(), tsv.as_deref()), (Some(list), None));
            assert_eq!(fs::read_to_string(pack.join(SEED_GZ)).unwrap(), list);
        } else {
            assert_eq!((gz.as_deref(), tsv.as_deref()), (None, Some("G\tv\tg\n")));
            assert!(pack.join(SEED_TSV).is_file() && !pack.join(SEED_GZ).exists());
        }
    }
}

/// A boot whose heap did not fit corrects the game's table: `profile-derived` then holds a copy of game.tsv alone, and is the game's table folder. A new build still gets what the BUILD
/// reads of the app's own (without the mesh pairs the library has no mesh library at all, and deleting it to build again gave the same one).
#[test]
fn a_table_corrected_on_this_device_is_built_with_the_apps_other_tables() {
    use ibuilder_pipeline::seedlist::SEED_GZ;
    let list = "S\taa_b\t0\nG\tv\tg\n";
    for downloaded in [true, false] {
        let mut fx = Fx::stage3(STID, CHAIN);
        fx.ctx.bundle = fx.p("Bundle.app");
        let games = fx.ctx.bundle.join("dm/games");
        write(
            games.join(STID).join("game.tsv"),
            format!("title_id\t{STID}\n"),
        );
        write(games.join(STID).join("geo_mesh.tsv"), "v2\tg2\n");
        write(games.join("pso_lists.tsv"), format!("G\t{STID}\tv\tg\n"));
        if downloaded {
            write(fx.p(&format!("seed-lists/{STID}/{SEED_GZ}")), list);
        }
        assert!(fx.p(&format!("profile-derived/{STID}/game.tsv")).is_file());
        let stub = with_stub(&mut fx, false);
        let pack = build_shaders_on_device(&mut fx.ctx).expect("a library");
        let read = stub.lists.lock().unwrap().clone();
        let (gz, tsv) = &read[0];
        if downloaded {
            assert_eq!((gz.as_deref(), tsv.as_deref()), (Some(list), None));
        } else {
            assert_eq!((gz.as_deref(), tsv.as_deref()), (None, Some("G\tv\tg\n")));
        }
        assert_eq!(
            fs::read_to_string(pack.join("geo_mesh.tsv")).unwrap(),
            "v2\tg2\n"
        );
        assert!(
            !fx.log.contains("[ORANGE]"),
            "nothing is said to be missing from the library: {:?}",
            fx.log.lines()
        );
    }
}

#[test]
fn a_failing_translation_removes_its_work_folder() {
    // trap 74: "A split or translation that FAILS (an exception) still removes its folder, as before: only an end without a trace is resumed"
    let mut fx = Fx::stage3(STID, CHAIN);
    let s = Arc::new(ibuilder_pipeline::mock::MockShaders {
        shaders: 3,
        fail_build: true,
        ..Default::default()
    });
    fx.ctx.adapters.shaders = Some(s);
    assert!(build_shaders_on_device(&mut fx.ctx).is_none());
    assert!(fx.log.contains("[RED] the translation failed"));
    assert!(!fx.p(&format!("shaders/{STID}.work")).exists());
    assert!(!fx.p(&format!("shadercache/failed-{STID}")).exists());
}

struct FailWithMessage {
    inner: ibuilder_pipeline::mock::MockShaders,
    msg: &'static str,
}

impl ibuilder_pipeline::adapters::ShaderBackend for FailWithMessage {
    fn split_version(&self) -> String {
        self.inner.split_version()
    }
    fn shader_chain(&self) -> Option<String> {
        self.inner.shader_chain()
    }
    fn split(
        &self,
        req: &ibuilder_pipeline::adapters::SplitRequest<'_>,
        log: &dyn ibuilder_pipeline::log::Log,
    ) -> ibuilder_pipeline::Result<ibuilder_pipeline::adapters::SplitResult> {
        self.inner.split(req, log)
    }
    fn build(
        &self,
        _req: &ibuilder_pipeline::adapters::BuildRequest<'_>,
        _progress: &mut dyn FnMut(&str),
    ) -> ibuilder_pipeline::Result<std::path::PathBuf> {
        Err(ibuilder_pipeline::PipelineError::failed(self.msg))
    }
    fn live_translate(
        &self,
        req: &ibuilder_pipeline::adapters::LiveRequest<'_>,
        log: &dyn ibuilder_pipeline::log::Log,
    ) -> ibuilder_pipeline::Result<ibuilder_pipeline::adapters::LiveResult> {
        self.inner.live_translate(req, log)
    }
}

#[test]
fn a_disk_full_translation_marks_failed_and_preserves_cache_over_limit() {
    for msg in [
        "could not write b-x.img: No space left on device (os error 28)",
        "could not write b-x.img: Disk quota exceeded (os error 69)",
        "could not write b-x.img: StorageFull",
    ] {
        let mut fx = Fx::stage3(STID, CHAIN);
        fx.ctx.cfg.set("shader_cache_gib", "0");
        fx.ctx.adapters.shaders = Some(Arc::new(FailWithMessage {
            inner: ibuilder_pipeline::mock::MockShaders {
                shaders: 3,
                ..Default::default()
            },
            msg,
        }));
        assert!(build_shaders_on_device(&mut fx.ctx).is_none());
        assert!(!fx.p(&format!("shaders/{STID}.work")).exists(), "{msg}");
        let marker = fx.p(&format!("shadercache/failed-{STID}"));
        assert!(marker.is_file(), "marker missing for: {msg}");

        // Over-limit cache file must survive the next build, and marker must be cleared on success.
        let cached = fx.p(&format!("shadercache/cas-{CHAIN}.dmsb/keep.bin"));
        write(&cached, "translated");
        fx.log.clear();
        fx.ctx.adapters.shaders = Some(Arc::new(ibuilder_pipeline::mock::MockShaders {
            shaders: 3,
            ..Default::default()
        }));
        assert!(build_shaders_on_device(&mut fx.ctx).is_some(), "{msg}");
        assert!(
            fx.log.contains("kept for now"),
            "expected kept-for-now log for {msg}: {:?}",
            fx.log.lines()
        );
        assert!(
            !fx.log.contains("started again"),
            "cache must not be wiped before build for {msg}: {:?}",
            fx.log.lines()
        );
        assert!(!marker.exists(), "marker not cleared on success for: {msg}");
    }
}

#[test]
fn a_game_with_no_shader_the_split_reads_is_marked_and_not_tried_again() {
    let mut fx = Fx::stage3(STID, CHAIN);
    let s = Arc::new(ibuilder_pipeline::mock::MockShaders {
        shaders: 0,
        ..Default::default()
    });
    fx.ctx.adapters.shaders = Some(s.clone());
    assert!(build_shaders_on_device(&mut fx.ctx).is_none());
    assert!(fx.p(&format!("shaders/{STID}.none")).is_file());
    assert_eq!(s.splits.load(Ordering::SeqCst), 1);
    fx.log.clear();
    assert!(build_shaders_on_device(&mut fx.ctx).is_none());
    assert_eq!(s.splits.load(Ordering::SeqCst), 1, "not tried again");
    assert!(fx.log.contains("not tried again"));
    // a DLC installed later makes it worth a new try
    write(fx.p(&format!("games/{STID}/aoc/1.img")), "dlc");
    fx.log.clear();
    build_shaders_on_device(&mut fx.ctx);
    assert!(
        fx.log.contains("held no shader without its DLC") && s.splits.load(Ordering::SeqCst) == 2
    );
}

#[test]
fn a_no_shader_marker_of_another_split_version_is_not_believed() {
    // Beach Buggy Racing 2: an older split found 0 shaders (it could not read Vector Unit's .apf archive) and wrote the marker; the app's newer split reads it,
    // so a marker written by another split version (or one without a version, written before it was recorded) is dropped and the game is split again
    let mut fx = Fx::stage3(STID, CHAIN);
    let s = Arc::new(ibuilder_pipeline::mock::MockShaders {
        shaders: 0,
        ..Default::default()
    });
    fx.ctx.adapters.shaders = Some(s.clone());
    for old in [
        "the split found 0 shaders in RomFS.img and main\ndlc -\n",
        "the split found 0 shaders in RomFS.img and main\ndlc -\nsplit rs0000000000\n",
    ] {
        write(fx.p(&format!("shaders/{STID}.none")), old);
        fx.log.clear();
        let before = s.splits.load(Ordering::SeqCst);
        build_shaders_on_device(&mut fx.ctx);
        assert_eq!(s.splits.load(Ordering::SeqCst), before + 1, "split again");
        assert!(fx.log.contains("for another version of the shader split"));
        // the new marker carries this split's version and is believed
        let t = std::fs::read_to_string(fx.p(&format!("shaders/{STID}.none"))).unwrap();
        assert!(t.contains("split mocksplit001\n"));
        fx.log.clear();
        build_shaders_on_device(&mut fx.ctx);
        assert_eq!(
            s.splits.load(Ordering::SeqCst),
            before + 1,
            "then not tried again"
        );
        assert!(fx.log.contains("not tried again"));
    }
}

// ---- the kill, said; a build that continues another --------------------------------------------------------------------------------------------------------------------

#[test]
fn the_kill_is_said_and_a_build_can_continue_another() {
    // py: "no note: nothing said", "the killed build's last stage and last memory line go into the new log", "and the note is taken away", "a build the app continues says what it continues",
    //     "and the request is used once"
    let fx = Fx::new();
    assert!(note_killed_run(&fx.ctx).is_empty() && fx.log.lines().is_empty());
    write(
        fx.p("gameapp.killed"),
        "game=Grizzy.nsp\nstage=stage 3/5: shaders: translating for this iPhone (938/21990 shaders)\nmem=  [mem:shaders 938/21990] resident 2926 MiB\n",
    );
    let note = note_killed_run(&fx.ctx);
    assert_eq!(note.get("game").map(String::as_str), Some("Grizzy.nsp"));
    assert!(
        fx.log.contains("938/21990")
            && fx.log.contains("[mem:shaders 938/21990]")
            && fx.log.contains("ended by iOS"),
        "{:?}",
        fx.log.lines()
    );
    assert!(!fx.p("gameapp.killed").exists(), "it is said once");
    write(
        fx.p("gameapp.continue.run"),
        "game=Grizzy.nsp\nstage=3\nwhy=killed\n",
    );
    fx.log.clear();
    let cont = take_continue(&fx.ctx);
    assert_eq!(cont.get("stage").map(String::as_str), Some("3"));
    assert!(fx.log.contains("continues one that stopped at stage 3"));
    assert!(!fx.p("gameapp.continue.run").exists() && take_continue(&fx.ctx).is_empty());
}

#[test]
fn a_continue_note_of_another_game_is_ignored() {
    // game A stopped for its shaders (gameapp.continue), then game B was started: B reads its own container, never A's extract/
    let mut fx = Fx::new();
    fx.set_cfg("game", "B.nsp");
    write(
        fx.p("gameapp.continue"),
        "game=A.nsp\nstage=3\nwhy=memory between the rewrite and the shaders\n",
    );
    assert!(take_continue(&fx.ctx).is_empty());
    assert!(fx.log.contains("another game (A.nsp) is ignored"));
    assert!(!fx.p("gameapp.continue").exists(), "used once");
    write(fx.p("gameapp.continue"), "game=B.nsp\nstage=3\n");
    assert_eq!(
        take_continue(&fx.ctx).get("stage").map(String::as_str),
        Some("3")
    );
}

// ---- the restart between the rewrite and the shaders --------------------------------------------------------------------------------------------------------------------

#[test]
fn the_chain_restarts_before_stage_3_only_when_stage_3_would_not_fit() {
    // py: the restart block
    let mut fx = Fx::stage3(STID, CHAIN);
    fx.set_cfg("game", "Grizzy.nsp");
    fx.set_cfg("app_build", "b1");
    fx.set_cfg("modules", "main");
    let cache_rewrite = |fx: &Fx| {
        let key = rewrite_key(&fx.ctx, &fx.p("extract/ExeFS/main"), "")
            .unwrap()
            .unwrap();
        let c = rewrite_cache_dir(&fx.ctx, "main").unwrap();
        write(c.join("key"), format!("{key}\n"));
        write(c.join("files/main.patched.bin"), "x");
    };
    assert!(
        !rewrite_is_cached(&fx.ctx),
        "no rewrite cache: not 'cached'"
    );
    cache_rewrite(&fx);
    assert!(
        rewrite_is_cached(&fx.ctx),
        "the rewrite cache for this build and these inputs counts"
    );
    fx.set_cfg("app_build", "b2");
    assert!(!rewrite_is_cached(&fx.ctx), "another app build does not");
    fx.set_cfg("app_build", "b1");
    assert!(
        shaders_will_build(&fx.ctx),
        "the game still needs its shaders"
    );

    fx.mem.set_available(600 * MIB);
    assert!(
        restart_for_shaders(&fx.ctx, true, 3200 * MIB),
        "{:?}",
        fx.log.lines()
    );
    assert!(
        fx.p("gameapp.continue").is_file(),
        "600 MiB left after the rewrite, a new launch has 3200: the chain asks for a restart"
    );
    let req = ibuilder_pipeline::timings::read_kv(&fx.p("gameapp.continue"));
    assert!(
        req.get("game").map(String::as_str) == Some("Grizzy.nsp")
            && req.get("stage").map(String::as_str) == Some("3"),
        "{req:?}"
    );
    fs::remove_file(fx.p("gameapp.continue")).unwrap();
    assert!(
        !restart_for_shaders(&fx.ctx, false, 3200 * MIB),
        "only when the rewrite ran in this process (a continued run took it from the cache)"
    );
    fx.mem.set_available(3000 * MIB);
    fx.log.clear();
    assert!(
        !restart_for_shaders(&fx.ctx, true, 3200 * MIB)
            && !fx.p("gameapp.continue").exists()
            && fx.log.contains("no restart"),
        "3000 MiB left: stage 3 fits"
    );
    fx.mem.set_available(0);
    assert!(
        !restart_for_shaders(&fx.ctx, true, 0),
        "no ceiling (a simulator): no restart"
    );
    fx.mem.set_available(600 * MIB);
    fx.log.clear();
    assert!(
        !restart_for_shaders(&fx.ctx, true, 1000 * MIB) && fx.log.contains("would not have more"),
        "a new launch would not have more room either"
    );
    let mut c = fx.ctx.cfg.clone();
    c.set("rewrite_cache", "0");
    let saved = std::mem::replace(&mut fx.ctx.cfg, c);
    assert!(
        !restart_for_shaders(&fx.ctx, true, 3200 * MIB),
        "the rewrite not in the cache (a loop otherwise): no restart"
    );
    fx.ctx.cfg = saved;
    fx.set_cfg("shader_restart", "0");
    assert!(
        !restart_for_shaders(&fx.ctx, true, 3200 * MIB),
        "shader_restart=0 turns it off"
    );
    fx.ctx.cfg.remove("shader_restart");
    fx.set_cfg("game", "");
    assert!(
        !restart_for_shaders(&fx.ctx, true, 3200 * MIB),
        "no game name (a chain-only run): no restart, the app could not continue it"
    );
    fx.set_cfg("game", "Grizzy.nsp");
    let pack = fx.p(&format!("shaders/{STID}"));
    write(pack.join(format!("b-{CHAIN}.img")), "img");
    write(
        pack.join("shader_map.tsv"),
        "package\tindex\tstage\tdm_ctl_sha16\tsource\np\t0\tv\tabc\ts\n",
    );
    assert!(
        !restart_for_shaders(&fx.ctx, true, 3200 * MIB) && !shaders_will_build(&fx.ctx),
        "the game already has its library: stage 3 builds nothing, so no restart"
    );
}

// ---- the timings ----------------------------------------------------------------------------------------------------------------------------------------------------------------------

#[test]
fn a_build_is_one_row_the_last_50_are_kept_and_the_summary_line_reads() {
    // py: "a build is one row under a header", "the game, the app build, RAM and EVA flags, and stage 3's split and translation", "one summary line at the end of the log", "the file keeps the last 50 builds"
    let fx = Fx::new();
    fx.mem.set_address_space(Some(AddressSpace {
        free: 1 << 40,
        largest: 1 << 40,
        extended: true,
        increased_memory: 1,
    }));
    let cfg = ibuilder_pipeline::config::Config::parse("app_build=build-77");
    let lines = MemLog::new();
    let (path, partial) = (fx.p("build_times.tsv"), fx.p("p.partial"));
    let mut t = Timings::new(&path, &partial, "iPhone16,1");
    t.game = STID.into();
    t.launch_available = 6000 * MIB;
    t.timed("profile", || {});
    t.secs.insert("rewrite".into(), 125.0);
    t.secs.insert("shaders".into(), 840.0);
    t.secs.insert("assemble".into(), 1.5);
    let mut stats = BuildStats::new();
    stats.set_float("split_s", 90.0);
    stats.set_float("translate_s", 750.0);
    stats.set_int("shaders", 21990);
    stats.set_int("read_jobs", 4);
    stats.set_int("jobs", 4);
    stats.set_int("peak_mib", 3400);
    stats.set_float("cooldown_s", 12.0);
    t.finish(&cfg, "ok", &stats, &*fx.mem, &*lines);
    let text: Vec<String> = fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    assert!(
        text.len() == 2
            && text[0].split('\t').take(3).collect::<Vec<_>>() == ["date", "game", "app_build"]
            && text[1].split('\t').count() == BUILD_TIMES_COLUMNS.len(),
        "{text:?}"
    );
    let d: std::collections::BTreeMap<&str, &str> = BUILD_TIMES_COLUMNS
        .iter()
        .copied()
        .zip(text[1].split('\t'))
        .collect();
    assert!(
        d["game"] == STID
            && d["app_build"] == "build-77"
            && d["ram_unlocked"] == "1"
            && d["eva"] == "1"
            && d["split_s"] == "90.0"
            && d["translate_s"] == "750.0"
            && d["shaders"] == "21990"
            && d["jobs"] == "4"
            && d["peak_mib"] == "3400"
            && d["rewrite_s"] == "125.0"
            && d["device"] == "iPhone16,1",
        "{d:?}"
    );
    let l = lines.lines();
    assert!(
        l.len() == 1
            && l[0].starts_with("build times:")
            && l[0].contains("reading 90.0s, translation 750.0s")
            && l[0].contains("21990 shaders")
            && l[0].contains("RAM unlocked"),
        "{l:?}"
    );
    for i in 0..60 {
        let mut t2 = Timings::new(&path, &partial, "iPhone16,1");
        t2.game = format!("G{i:02}");
        t2.finish(&cfg, "ok", &BuildStats::new(), &*fx.mem, &NullLog);
    }
    let rows: Vec<String> = fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    assert!(
        rows.len() == 51
            && rows.last().unwrap().split('\t').nth(1) == Some("G59")
            && rows[1].split('\t').nth(1) == Some("G10"),
        "{} rows",
        rows.len()
    );
}

#[test]
fn a_paused_build_writes_no_row_and_the_next_one_adds_to_it() {
    // py: "a paused build writes no row, only its partial", "the continuing build adds to it: one row for the whole build", "a partial of another game is dropped"
    let fx = Fx::new();
    let cfg = ibuilder_pipeline::config::Config::parse("app_build=build-77");
    let (b2, p2) = (fx.p("b2.tsv"), fx.p("p2.partial"));
    let mut p1 = Timings::new(&b2, &p2, "iPhone16,1");
    p1.game = "GAME".into();
    p1.secs.insert("profile".into(), 0.1);
    p1.secs.insert("rewrite".into(), 120.0);
    p1.finish(
        &cfg,
        "paused: restart",
        &BuildStats::new(),
        &*fx.mem,
        &NullLog,
    );
    assert!(!b2.exists() && p2.is_file());
    let mut t2 = Timings::new(&b2, &p2, "iPhone16,1");
    t2.game = "GAME".into();
    t2.merge_partial("GAME", true);
    t2.secs.insert("shaders".into(), 300.0);
    t2.finish(&cfg, "ok", &BuildStats::new(), &*fx.mem, &NullLog);
    let line = fs::read_to_string(&b2)
        .unwrap()
        .lines()
        .nth(1)
        .unwrap()
        .to_string();
    let d: std::collections::BTreeMap<&str, &str> = BUILD_TIMES_COLUMNS
        .iter()
        .copied()
        .zip(line.split('\t'))
        .collect();
    assert!(
        d["rewrite_s"] == "120.0"
            && d["shaders_s"] == "300.0"
            && d["resumed"] == "1"
            && d["total_s"] == "420.1",
        "{d:?}"
    );
    let (b3, p3) = (fx.p("b3.tsv"), fx.p("p3.partial"));
    let mut t3 = Timings::new(&b3, &p3, "x");
    write(&p3, "game=OTHER\nrewrite_s=99.0\n");
    t3.merge_partial("GAME", true);
    assert!(!t3.secs.contains_key("rewrite") && !p3.exists());
}

#[test]
fn the_device_model_of_a_row() {
    // py: "the simulator names the model it imitates", "a device model is never empty"
    let env = ibuilder_pipeline::env::MapEnv::with(&[("SIMULATOR_MODEL_IDENTIFIER", "iPhone18,1")]);
    assert_eq!(device_model(&env), "iPhone18,1 (simulator)");
    assert!(!device_model(&ibuilder_pipeline::env::MapEnv::new()).is_empty());
}

#[test]
fn a_finished_build_with_a_kept_cache_keeps_its_split_and_the_next_build_reads_nothing() {
    // shader_cache_keep=1: the work folder of a FINISHED build holds the split only (and says so), the cache is kept, and the next build of the same inputs reads no shader, at full speed
    let mut fx = Fx::stage3(STID, CHAIN);
    fx.set_cfg("shader_cache_keep", "1");
    let work = fx.p(&format!("shaders/{STID}.work"));
    let first = with_stub(&mut fx, false);
    let pack = build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert_eq!(first.splits.load(Ordering::SeqCst), 1);
    assert!(
        work.join("pkg/ps_a.bin").is_file()
            && work.join("tables/shader_map.tsv").is_file()
            && work.join("split.ok").is_file()
            && work.join("resume.json").is_file()
            && work.join("kept.split").is_file(),
        "{:?}",
        fx.log.lines()
    );
    for gone in ["out", "profile", "splitjobs", "cas", "killed.runs"] {
        assert!(!work.join(gone).exists(), "{gone} goes with the build");
    }
    assert!(fx.log.contains("shader split: ") && fx.log.contains("kept after the build"));
    assert!(pack.join(format!("b-{CHAIN}.img")).is_file());
    // the next build: no split, no "the system ended the last one" (no half-speed line), the marker is spent, and the split is kept again
    fx.log.clear();
    let second = with_stub(&mut fx, false);
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert_eq!(
        second.splits.load(Ordering::SeqCst),
        0,
        "{:?}",
        fx.log.lines()
    );
    assert!(
        fx.log.contains("the earlier build kept its split")
            && fx.log.contains("not read again")
            && !fx.log.contains("half the usual")
            && !fx.log.contains("never finished"),
        "{:?}",
        fx.log.lines()
    );
    assert!(
        work.join("kept.split").is_file(),
        "kept again after this build"
    );
    let txt = fs::read_to_string(pack.join("pack.txt")).unwrap();
    assert!(
        txt.contains("split-uses\tunity"),
        "a library made from the kept split still says which readers it used: {txt}"
    );
    // shaders the game compiled while it was played (glslc_capture/): only the split reads them, so the kept one is dropped
    write(
        fx.p(&format!("games/{STID}/glslc_capture/a.glslc")),
        "captured",
    );
    fx.log.clear();
    let captured = with_stub(&mut fx, false);
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert_eq!(
        captured.splits.load(Ordering::SeqCst),
        1,
        "{:?}",
        fx.log.lines()
    );
    // another split version: the kept folder is dropped, the shaders are read
    fx.log.clear();
    struct Other(Arc<Stub>);
    impl ShaderBackend for Other {
        fn split_version(&self) -> String {
            "another-split".into()
        }
        fn split(
            &self,
            r: &SplitRequest<'_>,
            l: &dyn ibuilder_pipeline::log::Log,
        ) -> ibuilder_pipeline::Result<SplitResult> {
            self.0.split(r, l)
        }
        fn build(
            &self,
            r: &BuildRequest<'_>,
            p: &mut dyn FnMut(&str),
        ) -> ibuilder_pipeline::Result<PathBuf> {
            self.0.build(r, p)
        }
        fn live_translate(
            &self,
            r: &LiveRequest<'_>,
            l: &dyn ibuilder_pipeline::log::Log,
        ) -> ibuilder_pipeline::Result<LiveResult> {
            self.0.live_translate(r, l)
        }
    }
    let third = Arc::new(Stub::default());
    fx.ctx.adapters.shaders = Some(Arc::new(Other(third.clone())));
    build_shaders_on_device(&mut fx.ctx).expect("a library");
    assert_eq!(
        third.splits.load(Ordering::SeqCst),
        1,
        "{:?}",
        fx.log.lines()
    );
    // without the setting the finished work folder is removed, as it always was
    let mut fx2 = Fx::stage3(STID, CHAIN);
    with_stub(&mut fx2, false);
    build_shaders_on_device(&mut fx2.ctx).expect("a library");
    assert!(!fx2.p(&format!("shaders/{STID}.work")).exists());
}

#[test]
fn continuation_is_refused_when_extract_belongs_to_another_game() {
    let d = ibuilder_pipeline::testutil::TempDir::new("cont-owner");
    let extract = d.join("extract");
    fs::create_dir_all(&extract).unwrap();
    // extract/ currently holds game B (0100BBBB00000000)
    write(
        extract.join("RomFS.img.id"),
        r#"{"title":"0100BBBB00000000"}"#,
    );

    let mut ctx_a = ibuilder_pipeline::Ctx::builder(d.path()).build();
    ctx_a.cfg.set("game", "GameA [0100AAAA00000000].nsp");
    assert!(!ibuilder_pipeline::chain::continue_matches_extract(
        &ctx_a, &extract
    ));

    let mut ctx_b = ibuilder_pipeline::Ctx::builder(d.path()).build();
    ctx_b.cfg.set("game", "GameB [0100BBBB00000000].nsp");
    assert!(ibuilder_pipeline::chain::continue_matches_extract(
        &ctx_b, &extract
    ));
}

/// C-5.21: a game file replaced under the same name between the stop and the resume is read again: its extraction is the old file's.
#[test]
fn continuation_is_refused_when_the_games_file_changed_under_its_name() {
    let d = ibuilder_pipeline::testutil::TempDir::new("cont-changed");
    let extract = d.join("extract");
    fs::create_dir_all(&extract).unwrap();
    let nup = d.join("Game [0400486024DEC000].nup");
    write(&nup, "version one");
    let mut ctx = ibuilder_pipeline::Ctx::builder(d.path()).build();
    ctx.cfg.set("nup", nup.to_string_lossy());
    ctx.cfg.set("nup_version", "0");
    assert!(
        container_unchanged(&ctx, &extract),
        "an extraction from before the stamp continues as it did"
    );
    note_container(&ctx, &extract);
    assert!(container_unchanged(&ctx, &extract));
    ctx.cfg.set("nup_version", "65536");
    assert!(
        !container_unchanged(&ctx, &extract),
        "another version asked of the same package"
    );
    ctx.cfg.set("nup_version", "0");
    write(&nup, "version two, longer");
    assert!(!container_unchanged(&ctx, &extract));
    // « Optimiser le stockage » empties the file once it is read: nothing to compare with
    write(&nup, "");
    assert!(container_unchanged(&ctx, &extract));
}

/// The DLC attached beside an unpacked dump, and the player's own DLC images, are read by stage 1 too: one replaced under the same name is read again.
#[test]
fn continuation_is_refused_when_an_attached_dlc_or_an_own_image_changed_under_its_name() {
    let d = ibuilder_pipeline::testutil::TempDir::new("cont-dlc");
    let extract = d.join("extract");
    fs::create_dir_all(&extract).unwrap();
    let dump = d.join("games/My Dump");
    write(dump.join("exefs/main"), "code");
    let dlc = d.join("DLC [0100000000001001].nsp");
    write(&dlc, "version one");
    let images = d.join(".aoc-user");
    write(images.join("1.img"), "image one");
    let nup = d.join("Game.nup");
    write(&nup, "game");
    for (key, game) in [("dump", &dump), ("nup", &nup)] {
        write(&dlc, "version one");
        write(images.join("1.img"), "image one");
        let mut ctx = ibuilder_pipeline::Ctx::builder(d.path()).build();
        ctx.cfg.set(key, game.to_string_lossy());
        ctx.cfg.set("nsp_dlc", dlc.to_string_lossy());
        ctx.cfg.set("aoc_dir", images.to_string_lossy());
        note_container(&ctx, &extract);
        assert!(container_unchanged(&ctx, &extract), "{key}");
        write(&dlc, "version two, longer");
        assert!(!container_unchanged(&ctx, &extract), "{key}: the DLC");
        note_container(&ctx, &extract);
        write(images.join("1.img"), "image two, longer");
        assert!(!container_unchanged(&ctx, &extract), "{key}: the image");
        note_container(&ctx, &extract);
        write(images.join(".stage-1.tmp"), "a copy under way");
        assert!(
            container_unchanged(&ctx, &extract),
            "{key}: not an image of the game"
        );
    }
}

/// The same for an unpacked dump folder: an update put in it between the stop and the resume is part of the game.
#[test]
fn continuation_of_a_dump_folder_is_refused_when_a_file_was_added_to_it() {
    let d = ibuilder_pipeline::testutil::TempDir::new("cont-dump");
    let extract = d.join("extract");
    fs::create_dir_all(&extract).unwrap();
    let dump = d.join("games/My Dump");
    write(dump.join("exefs/main"), "code");
    write(dump.join("romfs/data.bin"), "data");
    let mut ctx = ibuilder_pipeline::Ctx::builder(d.path()).build();
    ctx.cfg.set("dump", dump.to_string_lossy());
    assert!(container_unchanged(&ctx, &extract), "no stamp yet");
    note_container(&ctx, &extract);
    assert!(container_unchanged(&ctx, &extract));
    write(dump.join(".DS_Store"), "x");
    assert!(
        container_unchanged(&ctx, &extract),
        "not a file of the game"
    );
    write(dump.join("updates/v2.nsp"), "update");
    assert!(!container_unchanged(&ctx, &extract));
    note_container(&ctx, &extract);
    assert!(container_unchanged(&ctx, &extract));
    fs::remove_dir_all(&dump).unwrap();
    assert!(
        container_unchanged(&ctx, &extract),
        "a folder taken away once read: nothing to compare"
    );
}
