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
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Workspaces whose last render is kept; the oldest is evicted past it.
const MAX_ENTRIES: usize = 32;
/// How long `spawn` waits for the file to load. Loading itself is cut
/// off by the runtime's load budget well before this.
const LOAD_WAIT: Duration = Duration::from_secs(3);

#[derive(Debug)]
pub struct Entry {
    pub width: u16,
    pub at: Instant,
    pub outcome: Result<Body, String>,
}

struct Request {
    key: WorkspaceId,
    width: u16,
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

impl Worker {
    /// Start a thread for module `name`, load `source` on it, and wait
    /// for the result.
    pub fn spawn(name: &str, source: String) -> Result<(ModuleDef, Worker), String> {
        let shared: Shared = Arc::default();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let thread_shared = shared.clone();
        let thread_name = name.to_string();
        std::thread::Builder::new()
            .name(format!("wsx-lua-{name}"))
            .spawn(move || {
                let rt = match Runtime::load(&thread_name, &source) {
                    Ok((def, rt)) => {
                        let _ = tx.send(Ok(def));
                        rt
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                };
                run(&thread_name, &rt, &thread_shared);
            })
            .map_err(|e| format!("can't start a thread for the module: {e}"))?;
        match rx.recv_timeout(LOAD_WAIT) {
            Ok(Ok(def)) => Ok((def, Worker { shared })),
            Ok(Err(e)) => Err(e),
            Err(_) => {
                lock(&shared).closed = true;
                Err("the module took too long to load".into())
            }
        }
    }

    /// Hand `f` the cached render for workspace `key`, first asking the
    /// thread for a new one when there is none at this `width` or it is
    /// older than `interval`. `snap` is only called when a request is made.
    pub fn view<R>(
        &self,
        key: WorkspaceId,
        width: u16,
        interval: Duration,
        snap: impl FnOnce() -> Snapshot,
        f: impl FnOnce(Option<&Entry>) -> R,
    ) -> R {
        let mut st = lock(&self.shared);
        let fresh = st
            .entries
            .get(&key)
            .is_some_and(|e| e.width == width && e.at.elapsed() < interval);
        let asked = st.in_flight == Some((key, width))
            || st
                .pending
                .as_ref()
                .is_some_and(|p| p.key == key && p.width == width);
        if !fresh && !asked {
            st.pending = Some(Request {
                key,
                width,
                snap: snap(),
            });
            self.shared.1.notify_one();
        }
        f(st.entries.get(&key))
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
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            rt.render(&req.snap, req.width)
        }))
        .unwrap_or_else(|_| Err("the module crashed wsx's Lua host".into()));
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

    /// Poll `view` until the entry for `key` satisfies `done`.
    fn wait_for(w: &Worker, key: i64, width: u16, done: impl Fn(&Entry) -> bool) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let got = w.view(
                WorkspaceId(key),
                width,
                Duration::from_secs(3600),
                snap,
                |e| {
                    e.filter(|e| done(e)).map(|e| match &e.outcome {
                        Ok(b) => b
                            .iter()
                            .map(|l| l.iter().map(|s| s.text.as_str()).collect::<String>())
                            .collect::<Vec<_>>()
                            .join("|"),
                        Err(m) => format!("ERR {m}"),
                    })
                },
            );
            if let Some(g) = got {
                return g;
            }
            assert!(Instant::now() < deadline, "worker never rendered");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn renders_off_thread_and_caches_per_width() {
        let (_, w) = Worker::spawn(
            "count",
            r#"local n = 0
            return { render = function(ctx, width)
                n = n + 1
                return { n .. "@" .. width }
            end }"#
                .into(),
        )
        .unwrap();
        assert_eq!(wait_for(&w, 1, 20, |_| true), "1@20");
        // Fresh at the same width: no new render.
        assert_eq!(wait_for(&w, 1, 20, |_| true), "1@20");
        // A new width re-renders.
        assert_eq!(wait_for(&w, 1, 30, |e| e.width == 30), "2@30");
    }

    #[test]
    fn errors_are_cached_as_outcomes() {
        let (_, w) = Worker::spawn(
            "boom",
            r#"return { render = function() error("kaboom") end }"#.into(),
        )
        .unwrap();
        let got = wait_for(&w, 1, 20, |_| true);
        assert!(got.starts_with("ERR") && got.contains("kaboom"), "{got}");
    }

    #[test]
    fn load_errors_come_back_from_spawn() {
        let e = Worker::spawn("bad", "return 1".into()).unwrap_err();
        assert!(e.contains("must return a table"), "{e}");
    }

    #[test]
    fn stale_entries_are_refreshed_after_the_interval() {
        let (_, w) = Worker::spawn(
            "tick",
            r#"local n = 0
            return { render = function() n = n + 1 return { tostring(n) } end }"#
                .into(),
        )
        .unwrap();
        assert_eq!(wait_for(&w, 1, 20, |_| true), "1");
        // Zero interval: every view asks again.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let n = w.view(WorkspaceId(1), 20, Duration::ZERO, snap, |e| {
                e.and_then(|e| e.outcome.as_ref().ok().cloned())
            });
            if n.is_some_and(|b| b[0][0].text != "1") {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn old_workspaces_are_evicted() {
        let (_, w) = Worker::spawn(
            "e",
            r#"return { render = function() return {} end }"#.into(),
        )
        .unwrap();
        for k in 0..(MAX_ENTRIES as i64 + 5) {
            wait_for(&w, k, 10, |_| true);
        }
        let st = lock(&w.shared);
        assert_eq!(st.entries.len(), MAX_ENTRIES);
        assert!(!st.entries.contains_key(&WorkspaceId(0)));
    }
}
