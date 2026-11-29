//! A user module's worker thread and render cache.
//!
//! The thread owns the module's Lua state. The UI thread never runs Lua:
//! [`Worker::view`] reads the cache and, when the entry it needs is
//! missing or stale, leaves a request for the thread. A newer request
//! replaces an unread older one, so a burst of frames (or a quick scroll
//! through workspaces) costs one render.

use super::context::Snapshot;
use super::runtime::{ModuleDef, Runtime};
use super::spans::Body;
use crate::data::store::WorkspaceId;
use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Workspaces whose last render is kept; the oldest is evicted past it.
const MAX_ENTRIES: usize = 32;
/// Least time between renders triggered by a change in the dashboard's
/// data (rather than by `interval`), so data that changes every poll
/// can't keep a module rendering back to back.
pub const MIN_DATA_REFRESH: Duration = Duration::from_secs(1);

pub type Outcome = Result<Arc<Body>, String>;

#[derive(Debug)]
struct Entry {
    width: u16,
    /// Fingerprint of the data the render was given.
    fingerprint: u64,
    at: Instant,
    outcome: Outcome,
}

/// A copy of a cache entry for drawing. The body is shared, so taking
/// one is cheap and the lock isn't held while it is styled.
#[derive(Debug, Clone)]
pub struct Cached {
    pub outcome: Outcome,
}

struct Request {
    key: WorkspaceId,
    width: u16,
    fingerprint: u64,
    snap: Snapshot,
}

#[derive(Default)]
struct State {
    pending: Option<Request>,
    in_flight: Option<(WorkspaceId, u16)>,
    entries: HashMap<WorkspaceId, Entry>,
    /// Entry keys, oldest render first.
    order: VecDeque<WorkspaceId>,
    closed: bool,
}

type Shared = Arc<(Mutex<State>, Condvar)>;

fn lock(shared: &Shared) -> MutexGuard<'_, State> {
    // A panic while holding the lock leaves plain data behind; keep going.
    shared.0.lock().unwrap_or_else(|p| p.into_inner())
}

pub struct Worker {
    shared: Shared,
}

impl std::fmt::Debug for Worker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Worker").finish_non_exhaustive()
    }
}

/// A module loading on its thread. Poll it with [`Loading::poll`]; drop
/// it to abandon the load (the thread then exits once loading ends).
#[derive(Debug)]
pub struct Loading {
    rx: Receiver<Result<(ModuleDef, Worker), String>>,
    started: Instant,
}

impl Loading {
    /// The load's result, once there is one.
    pub fn poll(&self) -> Option<Result<(ModuleDef, Worker), String>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err("the module's thread stopped while loading".into()))
            }
        }
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// Block until the load finishes. For tests.
    #[cfg(test)]
    pub fn wait(self) -> Result<(ModuleDef, Worker), String> {
        self.rx
            .recv()
            .unwrap_or_else(|_| Err("the module's thread stopped while loading".into()))
    }
}

impl Worker {
    /// Start a thread for module `name` that gets the module's source
    /// from `source` (reading the file happens here, off the UI thread),
    /// loads it, and then serves renders. Returns at once.
    pub fn start(
        name: &str,
        source: impl FnOnce() -> Result<String, String> + Send + 'static,
    ) -> Loading {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let started = Instant::now();
        let thread_name = name.to_string();
        let spawned = std::thread::Builder::new()
            .name(format!("wsx-lua-{name}"))
            .spawn(move || {
                let loaded = source().and_then(|src| Runtime::load(&thread_name, &src));
                let (def, rt) = match loaded {
                    Ok(ok) => ok,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                };
                let shared: Shared = Arc::default();
                let worker = Worker {
                    shared: shared.clone(),
                };
                // If nobody is waiting any more, `worker` is dropped with
                // the failed send, which closes `shared`, and `run` returns.
                let _ = tx.send(Ok((def, worker)));
                run(&thread_name, &rt, &shared);
            });
        if let Err(e) = spawned {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let _ = tx.send(Err(format!("can't start a thread for the module: {e}")));
            return Loading { rx, started };
        }
        Loading { rx, started }
    }

    /// The cached render for workspace `key`, first asking the thread
    /// for a new one when there is none at this `width`, when it is older
    /// than `interval`, or when the dashboard data it was rendered from
    /// has changed (`fingerprint` differs) and it is at least
    /// [`MIN_DATA_REFRESH`] old. The returned entry may be stale while the
    /// new one renders. `snap` is only called when a request is made, and
    /// outside the lock.
    pub fn view(
        &self,
        key: WorkspaceId,
        width: u16,
        fingerprint: u64,
        interval: Duration,
        snap: impl FnOnce() -> Snapshot,
    ) -> Option<Cached> {
        let needed = |st: &State| {
            let fresh = st.entries.get(&key).is_some_and(|e| {
                let age = e.at.elapsed();
                e.width == width
                    && if e.fingerprint == fingerprint {
                        age < interval
                    } else {
                        age < MIN_DATA_REFRESH.min(interval)
                    }
            });
            // Any render in flight for this slot counts: once it lands,
            // the checks above decide whether another is due, which keeps
            // data-triggered renders at least MIN_DATA_REFRESH apart.
            let asked = st.in_flight == Some((key, width))
                || st.pending.as_ref().is_some_and(|p| {
                    p.key == key && p.width == width && p.fingerprint == fingerprint
                });
            !fresh && !asked
        };
        let cached = |st: &State| {
            st.entries.get(&key).map(|e| Cached {
                outcome: e.outcome.clone(),
            })
        };
        {
            let st = lock(&self.shared);
            if !needed(&st) {
                return cached(&st);
            }
        }
        let snap = snap();
        let mut st = lock(&self.shared);
        // The worker may have moved on while the lock was released.
        if needed(&st) {
            st.pending = Some(Request {
                key,
                width,
                fingerprint,
                snap,
            });
            self.shared.1.notify_one();
        }
        cached(&st)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        lock(&self.shared).closed = true;
        self.shared.1.notify_one();
    }
}

fn run(name: &str, rt: &Runtime, shared: &Shared) {
    loop {
        let req = {
            let mut st = lock(shared);
            loop {
                if st.closed {
                    return;
                }
                if let Some(r) = st.pending.take() {
                    st.in_flight = Some((r.key, r.width));
                    break r;
                }
                st = shared.1.wait(st).unwrap_or_else(|p| p.into_inner());
            }
        };
        let outcome: Outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            rt.render(&req.snap, req.width)
        }))
        .unwrap_or_else(|_| Err("the module crashed wsx's Lua host".into()))
        .map(Arc::new);
        if let Err(e) = &outcome {
            tracing::warn!(module = name, error = %e, "lua detail module render failed");
        }
        {
            let mut st = lock(shared);
            st.in_flight = None;
            st.order.retain(|k| *k != req.key);
            st.order.push_back(req.key);
            st.entries.insert(
                req.key,
                Entry {
                    width: req.width,
                    fingerprint: req.fingerprint,
                    at: Instant::now(),
                    outcome,
                },
            );
            while st.order.len() > MAX_ENTRIES {
                if let Some(old) = st.order.pop_front() {
                    st.entries.remove(&old);
                }
            }
        }
        // Repaint now rather than on the next animation tick.
        crate::pty::wake::output_wake().notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::detail_modules::tests_helpers::stub_context;

    fn snap() -> Snapshot {
        Snapshot::from_ctx(&stub_context())
    }

    fn spawn(name: &str, src: &'static str) -> Result<(ModuleDef, Worker), String> {
        Worker::start(name, move || Ok(src.to_string())).wait()
    }

    fn text(o: &Outcome) -> String {
        match o {
            Ok(b) => b
                .iter()
                .map(|l| l.iter().map(|s| s.text.as_str()).collect::<String>())
                .collect::<Vec<_>>()
                .join("|"),
            Err(m) => format!("ERR {m}"),
        }
    }

    /// Poll `view` until the entry for `key` satisfies `done`.
    fn wait_for(w: &Worker, key: i64, width: u16, done: impl Fn(&Cached) -> bool) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let got = w.view(WorkspaceId(key), width, 0, Duration::from_secs(3600), snap);
            if let Some(c) = got.filter(|c| done(c)) {
                return text(&c.outcome);
            }
            assert!(Instant::now() < deadline, "worker never rendered");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn renders_off_thread_and_caches_per_width() {
        let (_, w) = spawn(
            "count",
            r#"local n = 0
            return { render = function(ctx, width)
                n = n + 1
                return { n .. "@" .. width }
            end }"#,
        )
        .unwrap();
        assert_eq!(wait_for(&w, 1, 20, |_| true), "1@20");
        // Fresh at the same width: no new render.
        assert_eq!(wait_for(&w, 1, 20, |_| true), "1@20");
        // A new width re-renders.
        assert_eq!(
            wait_for(&w, 1, 30, |c| text(&c.outcome).ends_with("@30")),
            "2@30"
        );
    }

    #[test]
    fn errors_are_cached_as_outcomes() {
        let (_, w) = spawn(
            "boom",
            r#"return { render = function() error("kaboom") end }"#,
        )
        .unwrap();
        let got = wait_for(&w, 1, 20, |_| true);
        assert!(got.starts_with("ERR") && got.contains("kaboom"), "{got}");
    }

    #[test]
    fn load_errors_come_back_from_the_thread() {
        let e = spawn("bad", "return 1").unwrap_err();
        assert!(e.contains("must return a table"), "{e}");
        let e = Worker::start("unreadable", || Err("can't read it".into()))
            .wait()
            .unwrap_err();
        assert_eq!(e, "can't read it");
    }

    #[test]
    fn start_returns_before_a_slow_load_finishes() {
        let started = Instant::now();
        let loading = Worker::start("slow", || {
            std::thread::sleep(Duration::from_millis(300));
            Ok("return { render = function() return {} end }".into())
        });
        assert!(started.elapsed() < Duration::from_millis(100));
        assert!(loading.poll().is_none());
        assert!(loading.wait().is_ok());
    }

    #[test]
    fn stale_entries_are_refreshed_after_the_interval() {
        let (_, w) = spawn(
            "tick",
            r#"local n = 0
            return { render = function() n = n + 1 return { tostring(n) } end }"#,
        )
        .unwrap();
        assert_eq!(wait_for(&w, 1, 20, |_| true), "1");
        // Zero interval: every view asks again.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let got = w.view(WorkspaceId(1), 20, 0, Duration::ZERO, snap);
            if got.is_some_and(|c| text(&c.outcome) != "1") {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn changed_data_re_renders_but_not_back_to_back() {
        let (_, w) = spawn(
            "fp",
            r#"local n = 0
            return { render = function() n = n + 1 return { tostring(n) } end }"#,
        )
        .unwrap();
        let hour = Duration::from_secs(3600);
        let view = |fp: u64| {
            w.view(WorkspaceId(1), 20, fp, hour, snap)
                .map(|c| text(&c.outcome))
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while view(1).as_deref() != Some("1") {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        let first = Instant::now();
        // The data changed, but the last render is under MIN_DATA_REFRESH
        // old: keep showing it.
        assert_eq!(view(2).as_deref(), Some("1"));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(view(2).as_deref(), Some("1"));
        // Once it's old enough, the change triggers a render, well
        // before the hour-long interval.
        while view(2).as_deref() != Some("2") {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(first.elapsed() >= MIN_DATA_REFRESH - Duration::from_millis(150));
        // Same data again: no further renders.
        std::thread::sleep(MIN_DATA_REFRESH + Duration::from_millis(100));
        assert_eq!(view(2).as_deref(), Some("2"));
    }

    #[test]
    fn old_workspaces_are_evicted() {
        let (_, w) = spawn("e", r#"return { render = function() return {} end }"#).unwrap();
        for k in 0..(MAX_ENTRIES as i64 + 5) {
            wait_for(&w, k, 10, |_| true);
        }
        let st = lock(&w.shared);
        assert_eq!(st.entries.len(), MAX_ENTRIES);
        assert!(!st.entries.contains_key(&WorkspaceId(0)));
    }
}
