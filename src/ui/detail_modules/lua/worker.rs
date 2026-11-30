//! A user module's worker thread and render cache.
//!
//! The thread owns the module's Lua state. The UI thread never runs Lua:
//! [`Worker::view`] reads the cache and, when the entry it needs is
//! missing or stale, leaves a request for the thread. A newer request
//! replaces an unread older one, so a burst of frames (or a quick scroll
//! through workspaces) costs one render.

use super::context::Snapshot;
use super::runtime::{ActionKey, CreateRequest, ModuleDef, ModuleRequest, Runtime};
use super::spans::Rendered;
use crate::ui::detail_modules::BarTarget;
use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Bar targets whose last render is kept; the oldest is evicted past it.
const MAX_ENTRIES: usize = 32;
/// Least time between renders triggered by a change in the dashboard's
/// data (rather than by `interval`), so data that changes every poll
/// can't keep a module rendering back to back.
pub const MIN_DATA_REFRESH: Duration = Duration::from_secs(1);

/// Actions waiting for the thread; a key held down can't queue more.
const MAX_QUEUED_ACTIONS: usize = 4;

pub type Outcome = Result<Arc<Rendered>, String>;

/// Something a module's action asks of the dashboard, or reports to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleEvent {
    /// `wsx.create_workspace`, with `repo` already defaulted to the repo
    /// the module rendered for.
    Create {
        module: String,
        repo: String,
        request: CreateRequest,
    },
    /// `wsx.open_workspace`, with `repo` already defaulted likewise.
    Open {
        module: String,
        repo: String,
        name: String,
    },
    ActionFailed {
        module: String,
        error: String,
    },
}

#[derive(Debug)]
struct Entry {
    width: u16,
    /// Fingerprint of the data the render was given.
    fingerprint: u64,
    at: Instant,
    /// Set after an action, so the next view renders again.
    stale: bool,
    /// What the render was given; actions on this workspace get it too.
    snap: Arc<Snapshot>,
    outcome: Outcome,
}

/// A copy of a cache entry for drawing. The body is shared, so taking
/// one is cheap and the lock isn't held while it is styled.
#[derive(Debug, Clone)]
pub struct Cached {
    pub outcome: Outcome,
}

struct Request {
    key: BarTarget,
    width: u16,
    fingerprint: u64,
    snap: Snapshot,
}

struct ActionRequest {
    key: BarTarget,
    action: ActionKey,
    id: String,
    snap: Arc<Snapshot>,
}

#[derive(Default)]
struct State {
    pending: Option<Request>,
    actions: VecDeque<ActionRequest>,
    in_flight: Option<(BarTarget, u16)>,
    entries: HashMap<BarTarget, Entry>,
    /// Entry keys, oldest render first.
    order: VecDeque<BarTarget>,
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
        events: Sender<ModuleEvent>,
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
                run(&thread_name, &rt, &shared, &events);
            });
        if let Err(e) = spawned {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let _ = tx.send(Err(format!("can't start a thread for the module: {e}")));
            return Loading { rx, started };
        }
        Loading { rx, started }
    }

    /// The cached render for `key`, first asking the thread
    /// for a new one when there is none at this `width`, when it is older
    /// than `interval`, or when the dashboard data it was rendered from
    /// has changed (`fingerprint` differs) and it is at least
    /// [`MIN_DATA_REFRESH`] old. The returned entry may be stale while the
    /// new one renders. `snap` is only called when a request is made, and
    /// outside the lock.
    pub fn view(
        &self,
        key: BarTarget,
        width: u16,
        fingerprint: u64,
        interval: Duration,
        snap: impl FnOnce() -> Snapshot,
    ) -> Option<Cached> {
        let needed = |st: &State| {
            let fresh = st.entries.get(&key).is_some_and(|e| {
                let age = e.at.elapsed();
                e.width == width
                    && !e.stale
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

    /// The selectable `(line, id)` pairs of the cached render for
    /// `key`. Never asks for a render.
    pub fn selectable(&self, key: BarTarget) -> Vec<(usize, String)> {
        let st = lock(&self.shared);
        match st.entries.get(&key).map(|e| &e.outcome) {
            Some(Ok(r)) => r.ids.clone(),
            _ => Vec::new(),
        }
    }

    /// Queue `action` on the line with id `id` for `key`,
    /// with the snapshot `key` last rendered from. The id must be
    /// in that same render: the caller read it under an earlier lock, and
    /// a render may have replaced the entry since.
    pub fn invoke(&self, key: BarTarget, action: ActionKey, id: &str) -> Result<(), String> {
        let mut st = lock(&self.shared);
        let Some(entry) = st.entries.get(&key) else {
            return Err("the module hasn't rendered yet".into());
        };
        let listed = matches!(&entry.outcome, Ok(r) if r.ids.iter().any(|(_, i)| i == id));
        if !listed {
            return Err("the list changed under the cursor; try again".into());
        }
        let snap = entry.snap.clone();
        if st.actions.len() >= MAX_QUEUED_ACTIONS {
            return Err("the module is still busy with earlier actions".into());
        }
        st.actions.push_back(ActionRequest {
            key,
            action,
            id: id.to_string(),
            snap,
        });
        self.shared.1.notify_one();
        Ok(())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        lock(&self.shared).closed = true;
        self.shared.1.notify_one();
    }
}

enum Job {
    Render(Box<Request>),
    Action(ActionRequest),
}

/// Run one action and pass what it asked for to the dashboard.
fn act(name: &str, rt: &Runtime, shared: &Shared, events: &Sender<ModuleEvent>, a: ActionRequest) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rt.run_action(&a.snap, a.action, &a.id)
    }))
    .unwrap_or_else(|_| Err("the module crashed wsx's Lua host".into()));
    match result {
        Ok(requests) => {
            let default_repo = || a.snap.repo_name().to_string();
            for request in requests {
                let event = match request {
                    ModuleRequest::Create(request) => ModuleEvent::Create {
                        module: name.to_string(),
                        repo: request.repo.clone().unwrap_or_else(default_repo),
                        request,
                    },
                    ModuleRequest::Open { repo, name: ws } => ModuleEvent::Open {
                        module: name.to_string(),
                        repo: repo.unwrap_or_else(default_repo),
                        name: ws,
                    },
                };
                let _ = events.send(event);
            }
        }
        Err(error) => {
            tracing::warn!(module = name, error = %error, "lua detail module action failed");
            let _ = events.send(ModuleEvent::ActionFailed {
                module: name.to_string(),
                error,
            });
        }
    }
    // Show what the action changed.
    if let Some(e) = lock(shared).entries.get_mut(&a.key) {
        e.stale = true;
    }
    crate::pty::wake::output_wake().notify();
}

fn run(name: &str, rt: &Runtime, shared: &Shared, events: &Sender<ModuleEvent>) {
    loop {
        let job = {
            let mut st = lock(shared);
            loop {
                if st.closed {
                    // Reloaded or removed: say so for each action the user
                    // asked for that won't run now. One already running
                    // finishes, and its requests still go out.
                    for _ in st.actions.drain(..) {
                        let _ = events.send(ModuleEvent::ActionFailed {
                            module: name.to_string(),
                            error: "the module was reloaded before the action ran".into(),
                        });
                    }
                    return;
                }
                // Actions first: the user is waiting on them.
                if let Some(a) = st.actions.pop_front() {
                    break Job::Action(a);
                }
                if let Some(r) = st.pending.take() {
                    st.in_flight = Some((r.key, r.width));
                    break Job::Render(Box::new(r));
                }
                st = shared.1.wait(st).unwrap_or_else(|p| p.into_inner());
            }
        };
        let req = match job {
            Job::Action(a) => {
                act(name, rt, shared, events, a);
                continue;
            }
            Job::Render(r) => *r,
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
                    stale: false,
                    snap: Arc::new(req.snap),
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
    use crate::data::store::WorkspaceId;
    use crate::ui::detail_modules::tests_helpers::stub_context;

    /// The stub workspace, rooted in a directory that exists: an action
    /// that gets to run `wsx.exec` must be able to start its program
    /// there (the stub's own `/wt` doesn't exist).
    fn snap() -> Snapshot {
        let mut s = super::super::context::WorkspaceSnapshot::from_ctx(&stub_context());
        s.worktree = std::env::temp_dir();
        Snapshot::Workspace(s)
    }

    fn spawn(name: &str, src: &'static str) -> Result<(ModuleDef, Worker), String> {
        Worker::start(
            name,
            move || Ok(src.to_string()),
            std::sync::mpsc::channel().0,
        )
        .wait()
    }

    fn text(o: &Outcome) -> String {
        match o {
            Ok(b) => b
                .body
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
            let got = w.view(
                BarTarget::Workspace(WorkspaceId(key)),
                width,
                0,
                Duration::from_secs(3600),
                snap,
            );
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
        let e = Worker::start(
            "unreadable",
            || Err("can't read it".into()),
            std::sync::mpsc::channel().0,
        )
        .wait()
        .unwrap_err();
        assert_eq!(e, "can't read it");
    }

    #[test]
    fn start_returns_before_a_slow_load_finishes() {
        let started = Instant::now();
        let loading = Worker::start(
            "slow",
            || {
                std::thread::sleep(Duration::from_millis(300));
                Ok("return { render = function() return {} end }".into())
            },
            std::sync::mpsc::channel().0,
        );
        assert!(started.elapsed() < Duration::from_millis(100));
        assert!(loading.poll().is_none());
        assert!(loading.wait().is_ok());
    }

    #[test]
    fn actions_run_on_the_thread_and_report_creates() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (_, w) = Worker::start(
            "acts",
            || {
                Ok(r#"local n = 0
                return {
                    render = function() n = n + 1 return { { id = "a", "item " .. n } } end,
                    actions = {
                        enter = function(ctx, id)
                            wsx.create_workspace({ name = "cs-" .. id, tags = { "support" } })
                        end,
                        x = function() error("nope") end,
                    },
                }"#
                .into())
            },
            tx,
        )
        .wait()
        .unwrap();
        let key = BarTarget::Workspace(WorkspaceId(1));
        assert!(
            w.invoke(key, ActionKey::Enter, "a").is_err(),
            "no render yet"
        );
        assert_eq!(wait_for(&w, 1, 20, |_| true), "item 1");
        assert_eq!(w.selectable(key), vec![(0, "a".to_string())]);
        let e = w.invoke(key, ActionKey::Enter, "gone").unwrap_err();
        assert!(e.contains("list changed"), "{e}");

        w.invoke(key, ActionKey::Enter, "a").unwrap();
        let ev = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(
            ev,
            ModuleEvent::Create {
                module: "acts".into(),
                repo: "demo".into(),
                request: CreateRequest {
                    name: Some("cs-a".into()),
                    tags: vec!["support".into()],
                    ..Default::default()
                },
            }
        );
        // The action marks the render stale, so the next view re-renders
        // well before the hour-long interval.
        assert_eq!(
            wait_for(&w, 1, 20, |c| text(&c.outcome) == "item 2"),
            "item 2"
        );

        w.invoke(key, ActionKey::Char('x'), "a").unwrap();
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            ModuleEvent::ActionFailed { module, error } => {
                assert_eq!(module, "acts");
                assert!(error.contains("nope"), "{error}");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn actions_dropped_by_a_reload_are_reported() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (_, w) = Worker::start(
            "slow",
            || {
                Ok(r#"return {
                    render = function() return { { id = "a", "x" } } end,
                    actions = { enter = function() wsx.exec({ "sleep", "0.3" }) end },
                }"#
                .into())
            },
            tx,
        )
        .wait()
        .unwrap();
        let key = BarTarget::Workspace(WorkspaceId(1));
        wait_for(&w, 1, 20, |_| true);
        for _ in 0..3 {
            w.invoke(key, ActionKey::Enter, "a").unwrap();
        }
        drop(w);
        // The first may already be running and finish quietly; the rest
        // are reported.
        let mut dropped = 0;
        while let Ok(ev) = rx.recv_timeout(Duration::from_secs(10)) {
            match ev {
                ModuleEvent::ActionFailed { error, .. } if error.contains("reloaded") => {
                    dropped += 1
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert!(dropped >= 2, "{dropped}");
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
            let got = w.view(
                BarTarget::Workspace(WorkspaceId(1)),
                20,
                0,
                Duration::ZERO,
                snap,
            );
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
            w.view(BarTarget::Workspace(WorkspaceId(1)), 20, fp, hour, snap)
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
        assert!(
            !st.entries
                .contains_key(&BarTarget::Workspace(WorkspaceId(0)))
        );
    }
}
