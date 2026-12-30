//! Live shaders: the queue between the host and the translation thread.
//!
//! The host (the engine's NVN layer, on the game's submit thread) asks `handler(key, ctl, code)` for a shader its library lacks. The
//! first ask queues it; in `pause` mode the submit thread then waits (up to `DM_LIVE_SHADERS_WAIT_MS`, default 8 s) for the answer, so
//! the object is drawn from its first frame; in `skip` mode it returns at once. The live thread (`live_next` / `live_done`) translates
//! the batch (`learn_shaders`) and answers. A "GameAppLiveShader" notification (busy 1, then 0) lets the game view say so: `set_notify`.

use crate::env::Env;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Atomic live-shader mode override values (`LiveQueue::mode_override`).
pub const LIVE_MODE_OFF: u8 = 0;
pub const LIVE_MODE_SKIP: u8 = 1;
pub const LIVE_MODE_PAUSE: u8 = 2;
pub const LIVE_MODE_ENV: u8 = 0xFF;

/// What the host writes in the answer's stage buffer to ask for the Metal text of a shader it has as a converted library that Metal refused (engine-patches-next/host/0017)
pub const TEXT_STAGE: &str = "text";
/// The queue's name for such a question: the shader's key, then this. The same shader may have been asked for before, when the library lacked it
pub const TEXT_ASK: &str = ".text";

/// The shader's key of a [`LiveQueue::handler_text`] question
pub fn text_ask(name: &str) -> Option<&str> {
    name.strip_suffix(TEXT_ASK)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Queued,
    Taken,
    /// Not translated because the app's translator could not be opened just now: the live thread keeps the shader and tries again, the game goes on meanwhile.
    Postponed,
    Translated,
    Refused,
}

struct Item {
    stage: String,
    ctl: Vec<u8>,
    code: Vec<u8>,
    state: State,
}

#[derive(Default)]
struct Inner {
    items: HashMap<String, Item>,
    pending: VecDeque<String>,
    stop: bool,
    queued: usize,
    waiting: usize,
}

/// A shader the host queued: key, control block, code.
pub type Queued = (String, Vec<u8>, Vec<u8>);

type NotifyFn = Arc<dyn Fn(bool) + Send + Sync>;
type ReadyFn = Arc<dyn Fn() + Send + Sync>;

pub struct LiveQueue {
    env: Arc<dyn Env>,
    mode_override: AtomicU8,
    inner: Mutex<Inner>,
    work: Condvar,
    answer: Condvar,
    notify: Mutex<Option<NotifyFn>>,
    ready: Mutex<Option<ReadyFn>>,
}

/// `live_mode`: 2 pause, 1 skip, 0 off.
pub fn live_mode(env: &dyn Env) -> u8 {
    match env.get("DM_LIVE_SHADERS") {
        None => 2,
        Some(m) if m.is_empty() || m == "pause" || m == "1" => 2,
        Some(m) if m == "skip" => 1,
        Some(_) => 0,
    }
}

impl LiveQueue {
    pub fn new(env: Arc<dyn Env>) -> Arc<LiveQueue> {
        Arc::new(LiveQueue {
            env,
            mode_override: AtomicU8::new(LIVE_MODE_ENV),
            inner: Mutex::new(Inner::default()),
            work: Condvar::new(),
            answer: Condvar::new(),
            notify: Mutex::new(None),
            ready: Mutex::new(None),
        })
    }

    /// Override `DM_LIVE_SHADERS` at runtime without mutating the process environment (`setenv` is UB with concurrent readers).
    /// `Some(0)` = off, `Some(1)` = skip, `Some(2)` = pause, `None` = follow `env.get("DM_LIVE_SHADERS")`.
    pub fn set_mode_override(&self, mode: Option<u8>) {
        let raw = match mode {
            Some(m) if m <= LIVE_MODE_PAUSE => m,
            _ => LIVE_MODE_ENV,
        };
        self.mode_override.store(raw, Ordering::SeqCst);
    }

    /// Effective mode (0 off, 1 skip, 2 pause): atomic runtime override wins over `env`.
    pub fn effective_mode(&self) -> u8 {
        let ov = self.mode_override.load(Ordering::SeqCst);
        if ov <= LIVE_MODE_PAUSE {
            ov
        } else {
            live_mode(&*self.env)
        }
    }

    /// Called with `true` when the first submit thread starts waiting, `false` when the last one stops.
    pub fn set_notify(&self, f: Arc<dyn Fn(bool) + Send + Sync>) {
        *self.notify.lock().unwrap() = Some(f);
    }

    /// The host's `nvn_live_ready`: called after every answer so the host asks again.
    pub fn set_ready(&self, f: Arc<dyn Fn() + Send + Sync>) {
        *self.ready.lock().unwrap() = Some(f);
    }

    fn do_notify(&self, busy: bool) {
        let f = self.notify.lock().unwrap().clone();
        if let Some(f) = f {
            f(busy);
        }
    }

    /// The host's callback (`live_handler`). Returns `(r, stage)`: -1 refused or off, 0 not translated yet (ask again), 1 translated by this
    /// ask, 2 translated by an earlier one; `stage` is set for 1 and 2.
    pub fn handler(&self, key: &str, ctl: &[u8], code: &[u8]) -> (i32, Option<String>) {
        if key.len() != 16 {
            return (-1, None);
        }
        self.ask(key, ctl, code, true)
    }

    /// The same for a shader whose converted library Metal refused: its Metal text is asked for. The game goes on meanwhile, in `pause` mode too: the picture was already drawn without it.
    pub fn handler_text(&self, key: &str, ctl: &[u8], code: &[u8]) -> (i32, Option<String>) {
        if key.len() != 16 {
            return (-1, None);
        }
        self.ask(&format!("{key}{TEXT_ASK}"), ctl, code, false)
    }

    fn ask(&self, key: &str, ctl: &[u8], code: &[u8], may_wait: bool) -> (i32, Option<String>) {
        let mut g = self.inner.lock().unwrap();
        let mut first = false;
        let mut mode = 0u8;
        if !g.items.contains_key(key) {
            mode = self.effective_mode(); // atomic override if set, else env once per new shader
            if mode == 0 || g.stop {
                return (-1, None);
            }
            let owned_key = key.to_string();
            g.items.insert(
                owned_key.clone(),
                Item {
                    stage: String::new(),
                    ctl: ctl.to_vec(),
                    code: code.to_vec(),
                    state: State::Queued,
                },
            );
            // Push at front so newest shaders are translated first (LIFO, matching the previous `insert(0, ...)`).
            g.pending.push_front(owned_key);
            g.queued += 1;
            self.work.notify_all();
            first = true;
        }
        let is_pending = g
            .items
            .get(key)
            .map(|it| matches!(it.state, State::Queued | State::Taken))
            .unwrap_or(false);
        if first && may_wait && mode == 2 && is_pending {
            let ms = self
                .env
                .get("DM_LIVE_SHADERS_WAIT_MS")
                .filter(|s| !s.is_empty())
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(8000);
            let until = Instant::now() + Duration::from_millis(ms);
            let was_idle = g.waiting == 0;
            g.waiting += 1;
            if was_idle {
                drop(g);
                self.do_notify(true);
                g = self.inner.lock().unwrap();
            }
            loop {
                let done = g
                    .items
                    .get(key)
                    .map(|it| !matches!(it.state, State::Queued | State::Taken))
                    .unwrap_or(true);
                if done || g.stop {
                    break;
                }
                let now = Instant::now();
                if now >= until {
                    break;
                }
                let (ng, res) = self.answer.wait_timeout(g, until - now).unwrap();
                g = ng;
                if res.timed_out() {
                    break;
                }
            }
            g.waiting -= 1;
            if g.waiting == 0 {
                drop(g);
                self.do_notify(false);
                g = self.inner.lock().unwrap();
            }
        }
        match g.items.get(key) {
            Some(it) if it.state == State::Translated => {
                (if first { 1 } else { 2 }, Some(it.stage.clone()))
            }
            Some(it) if it.state == State::Refused => (-1, None),
            _ => (0, None),
        }
    }

    /// `live_next(timeout_ms)`: every shader queued since the last call (marked taken); an empty vector when none came within the timeout;
    /// `None` once `stop` was called and nothing is left.
    pub fn next(&self, timeout_ms: u64) -> Option<Vec<Queued>> {
        let mut g = self.inner.lock().unwrap();
        let until = Instant::now() + Duration::from_millis(timeout_ms);
        while !g.stop && g.queued == 0 {
            let now = Instant::now();
            if now >= until {
                break;
            }
            let (ng, res) = self.work.wait_timeout(g, until - now).unwrap();
            g = ng;
            if res.timed_out() {
                break;
            }
        }
        let mut got = Vec::new();
        let mut taken = 0;
        while got.len() < 64 {
            let Some(k) = g.pending.pop_front() else {
                break;
            };
            if let Some(it) = g.items.get_mut(&k)
                && it.state == State::Queued
            {
                it.state = State::Taken;
                taken += 1;
                got.push((k, std::mem::take(&mut it.ctl), std::mem::take(&mut it.code)));
            }
        }
        g.queued = g.queued.saturating_sub(taken);
        if g.stop && got.is_empty() {
            return None;
        }
        Some(got)
    }

    /// `live_done(key, stage)`: the translation of a taken shader is laid out (`Some(stage)`) or refused (`None`); the host asks again.
    pub fn done(&self, key: &str, stage: Option<&str>) {
        {
            let mut g = self.inner.lock().unwrap();
            let mut was_queued = false;
            if let Some(it) = g.items.get_mut(key)
                && matches!(it.state, State::Queued | State::Taken | State::Postponed)
            {
                if it.state == State::Queued {
                    was_queued = true;
                }
                match stage {
                    Some(s) if !s.is_empty() => {
                        it.state = State::Translated;
                        it.stage = s.chars().take(23).collect();
                    }
                    _ => it.state = State::Refused,
                }
                it.ctl = Vec::new();
                it.code = Vec::new();
            }
            if was_queued {
                g.queued = g.queued.saturating_sub(1);
            }
            self.answer.notify_all();
        }
        let f = self.ready.lock().unwrap().clone();
        if let Some(f) = f {
            f();
        }
    }

    /// A taken shader the live thread keeps for later: a submit thread that waits for it goes on, and the host is told « not yet » (0), never « refused », which it takes as final for the
    /// whole session. [`LiveQueue::done`] answers it in the end.
    pub fn postpone(&self, key: &str) {
        let mut g = self.inner.lock().unwrap();
        if let Some(it) = g.items.get_mut(key)
            && it.state == State::Taken
        {
            it.state = State::Postponed;
        }
        self.answer.notify_all();
    }

    /// `live_stop()`: the game is over; the live thread's `next` returns `None`, a waiting submit thread is let go.
    pub fn stop(&self) {
        let mut g = self.inner.lock().unwrap();
        g.stop = true;
        self.work.notify_all();
        self.answer.notify_all();
    }

    pub fn is_stopped(&self) -> bool {
        self.inner.lock().unwrap().stop
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::MapEnv;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const K: &str = "0123456789abcdef";

    #[test]
    fn mode_is_read_from_dm_live_shaders() {
        let e = MapEnv::new();
        assert_eq!(live_mode(&e), 2);
        for (v, m) in [
            ("pause", 2),
            ("1", 2),
            ("", 2),
            ("skip", 1),
            ("off", 0),
            ("0", 0),
        ] {
            e.set("DM_LIVE_SHADERS", v);
            assert_eq!(live_mode(&e), m, "DM_LIVE_SHADERS={v}");
        }
    }

    #[test]
    fn off_and_bad_keys_are_refused() {
        let env = Arc::new(MapEnv::with(&[("DM_LIVE_SHADERS", "off")]));
        let q = LiveQueue::new(env);
        assert_eq!(q.handler(K, b"c", b"d").0, -1);
        assert_eq!(
            q.handler("short", b"c", b"d").0,
            -1,
            "a key is 16 characters"
        );
    }

    #[test]
    fn skip_mode_queues_and_returns_at_once_then_answers_later() {
        let env = Arc::new(MapEnv::with(&[("DM_LIVE_SHADERS", "skip")]));
        let q = LiveQueue::new(env);
        assert_eq!(
            q.handler(K, b"ctl", b"code").0,
            0,
            "queued, not translated yet"
        );
        assert_eq!(
            q.handler(K, b"ctl", b"code").0,
            0,
            "asked again: still pending, queued once"
        );
        let batch = q.next(1000).unwrap();
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0], (K.to_string(), b"ctl".to_vec(), b"code".to_vec()));
        assert!(
            q.next(10).unwrap().is_empty(),
            "nothing new: an empty batch after the timeout"
        );
        q.done(K, Some("vs"));
        assert_eq!(
            q.handler(K, b"ctl", b"code"),
            (2, Some("vs".into())),
            "translated by an earlier ask"
        );
    }

    #[test]
    fn pause_mode_blocks_the_submit_thread_until_the_answer() {
        let env = Arc::new(MapEnv::with(&[
            ("DM_LIVE_SHADERS", "pause"),
            ("DM_LIVE_SHADERS_WAIT_MS", "5000"),
        ]));
        let q = LiveQueue::new(env);
        let busy = Arc::new(AtomicUsize::new(0));
        let b2 = busy.clone();
        q.set_notify(Arc::new(move |b| {
            b2.fetch_add(if b { 1 } else { 100 }, Ordering::SeqCst);
        }));
        let ready = Arc::new(AtomicUsize::new(0));
        let r2 = ready.clone();
        q.set_ready(Arc::new(move || {
            r2.fetch_add(1, Ordering::SeqCst);
        }));
        let q2 = q.clone();
        let t = std::thread::spawn(move || q2.handler(K, b"c", b"d"));
        let batch = q.next(2000).unwrap();
        assert_eq!(batch.len(), 1);
        q.done(K, Some("ps"));
        assert_eq!(
            t.join().unwrap(),
            (1, Some("ps".into())),
            "the first ask that waited gets 1"
        );
        assert_eq!(busy.load(Ordering::SeqCst), 101, "busy on, then off, once");
        assert_eq!(
            ready.load(Ordering::SeqCst),
            1,
            "the host is told to ask again"
        );
    }

    #[test]
    fn a_refused_shader_answers_minus_one_and_stop_releases_everyone() {
        let env = Arc::new(MapEnv::with(&[("DM_LIVE_SHADERS", "skip")]));
        let q = LiveQueue::new(env);
        q.handler(K, b"c", b"d");
        q.next(100).unwrap();
        q.done(K, None);
        assert_eq!(q.handler(K, b"c", b"d").0, -1);
        q.stop();
        assert!(q.next(10).is_none(), "stopped and nothing left");
        assert_eq!(
            q.handler("fedcba9876543210", b"c", b"d").0,
            -1,
            "no new shader after stop"
        );
    }

    #[test]
    fn a_postponed_shader_lets_the_game_go_on_and_is_answered_later() {
        let env = Arc::new(MapEnv::with(&[
            ("DM_LIVE_SHADERS", "pause"),
            ("DM_LIVE_SHADERS_WAIT_MS", "60000"),
        ]));
        let q = LiveQueue::new(env);
        let ready = Arc::new(AtomicUsize::new(0));
        let r2 = ready.clone();
        q.set_ready(Arc::new(move || {
            r2.fetch_add(1, Ordering::SeqCst);
        }));
        let q2 = q.clone();
        let t0 = Instant::now();
        let t = std::thread::spawn(move || q2.handler(K, b"c", b"d"));
        assert_eq!(q.next(2000).unwrap().len(), 1);
        q.postpone(K);
        assert_eq!(t.join().unwrap(), (0, None), "not yet, never refused");
        assert!(
            t0.elapsed() < Duration::from_secs(30),
            "the wait ends at once"
        );
        assert_eq!(q.handler(K, b"c", b"d"), (0, None));
        assert!(
            q.next(10).unwrap().is_empty(),
            "the live thread has it already: not queued twice"
        );
        assert_eq!(
            ready.load(Ordering::SeqCst),
            0,
            "nothing new for the host to ask"
        );
        q.done(K, Some("ps"));
        assert_eq!(q.handler(K, b"c", b"d"), (2, Some("ps".into())));
        assert_eq!(
            ready.load(Ordering::SeqCst),
            1,
            "now the host asks again and draws it"
        );
    }

    #[test]
    fn pause_wait_times_out_without_an_answer() {
        let env = Arc::new(MapEnv::with(&[
            ("DM_LIVE_SHADERS", "pause"),
            ("DM_LIVE_SHADERS_WAIT_MS", "50"),
        ]));
        let q = LiveQueue::new(env);
        let t0 = Instant::now();
        assert_eq!(q.handler(K, b"c", b"d").0, 0);
        assert!(t0.elapsed() >= Duration::from_millis(40));
    }

    #[test]
    fn atomic_mode_override_wins_without_mutating_env_and_resets() {
        let env = Arc::new(MapEnv::with(&[("DM_LIVE_SHADERS", "skip")]));
        let q = LiveQueue::new(env);
        assert_eq!(q.effective_mode(), LIVE_MODE_SKIP);

        // Switching to off refuses new shaders immediately without touching env.
        q.set_mode_override(Some(LIVE_MODE_OFF));
        assert_eq!(q.effective_mode(), LIVE_MODE_OFF);
        assert_eq!(q.handler(K, b"c", b"d").0, -1);

        // Switching back to skip accepts new shaders again.
        q.set_mode_override(Some(LIVE_MODE_SKIP));
        assert_eq!(q.handler(K, b"c", b"d").0, 0);

        // None: back to env.
        q.set_mode_override(Some(LIVE_MODE_PAUSE));
        assert_eq!(q.effective_mode(), LIVE_MODE_PAUSE);
        q.set_mode_override(None);
        assert_eq!(q.effective_mode(), LIVE_MODE_SKIP);
    }

    #[test]
    fn a_text_is_asked_apart_from_the_shader_and_never_waited_for() {
        let env = Arc::new(MapEnv::with(&[
            ("DM_LIVE_SHADERS", "pause"),
            ("DM_LIVE_SHADERS_WAIT_MS", "60000"),
        ]));
        let q = LiveQueue::new(env);
        // the shader was translated in play; Metal then refuses its library
        q.set_mode_override(Some(LIVE_MODE_SKIP));
        q.handler(K, b"c", b"d");
        q.next(100).unwrap();
        q.done(K, Some("ps"));
        q.set_mode_override(None);
        let t0 = Instant::now();
        assert_eq!(q.handler_text(K, b"c", b"d"), (0, None));
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "the game does not stand still for it, in pause mode either"
        );
        let batch = q.next(1000).unwrap();
        assert_eq!(batch.len(), 1);
        assert_eq!(text_ask(&batch[0].0), Some(K));
        assert_eq!((&batch[0].1[..], &batch[0].2[..]), (&b"c"[..], &b"d"[..]));
        q.done(&batch[0].0, Some("pixel"));
        assert_eq!(q.handler_text(K, b"c", b"d"), (2, Some("pixel".into())));
        assert_eq!(q.handler(K, b"c", b"d"), (2, Some("ps".into())));
        assert_eq!(q.handler_text("short", b"c", b"d").0, -1);
        q.set_mode_override(Some(LIVE_MODE_OFF));
        assert_eq!(
            q.handler_text("fedcba9876543210", b"c", b"d").0,
            -1,
            "off is off"
        );
    }

    #[test]
    fn done_on_queued_item_decrements_queued_count() {
        let env = Arc::new(MapEnv::with(&[("DM_LIVE_SHADERS", "skip")]));
        let q = LiveQueue::new(env);
        assert_eq!(q.handler(K, b"ctl", b"code").0, 0);
        // Mark done directly while still Queued (without calling `next()` first).
        q.done(K, Some("vs"));
        assert_eq!(q.inner.lock().unwrap().queued, 0);
        assert!(q.next(10).unwrap().is_empty());
        assert_eq!(q.handler(K, b"ctl", b"code"), (2, Some("vs".into())));
    }
}
