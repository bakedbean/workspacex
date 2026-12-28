//! The dashboard's part in synced workspaces: it keeps their hosts up to
//! date, answers when another machine wants one, and stops its agents in
//! those that aren't active here.
//!
//! ssh, git and the bundle's files are slow, and none of it may hold up the
//! event loop, so each workspace's work runs on a thread of its own with its
//! own connection to the store. A plain thread, since the runtime would wait
//! for its blocking tasks when wsx quits.

use crate::app::{App, SharedApp};
use crate::config::Dirs;
use crate::data::store::{ReportedState, Store, Workspace, WorkspaceId, WorkspaceState};
use crate::error::{Error, Result};
use crate::pty::session::Session;
use crate::sync::archive::{self, Archiving};
use crate::sync::handover::{self, Handover, Standing};
use crate::sync::link::Link;
use crate::sync::{host, lock, pickup};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

const TICK: Duration = Duration::from_secs(1);
/// How often the host is asked whether another machine wants the workspace.
const ASK_EVERY: Duration = Duration::from_secs(10);
/// How often a workspace is synced while its agents work.
const SYNC_EVERY: Duration = Duration::from_secs(30);
/// How often every host is asked for its synced workspaces.
const LIST_EVERY: Duration = Duration::from_secs(30);
/// How long to leave a host alone that failed.
const RETRY_AFTER: Duration = Duration::from_secs(30);
/// How long an agent gets to exit before it is killed the hard way.
const EXIT_GRACE: Duration = Duration::from_secs(5);
/// How long quitting may take for the last sync.
const QUIT_WAIT: Duration = Duration::from_secs(60);

/// What the poll remembers about an active workspace.
struct Tracked {
    ask_at: Instant,
    sync_at: Instant,
    working: bool,
    /// Whether it synced: a mere look at the host isn't one.
    running: Option<oneshot::Receiver<Result<bool>>>,
}

#[derive(Default)]
struct Poll(HashMap<WorkspaceId, Tracked>);

/// Runs for as long as the dashboard does.
pub async fn poll(app: SharedApp, dirs: Dirs) {
    let swept = dirs.clone();
    drop(on_thread(move || async move {
        let store = Store::open(&swept.db_path())?;
        host::sweep_orphans(&store, &swept).await
    }));
    tokio::join!(
        keep_listing(&app, &dirs),
        keep_syncing(&app, &dirs),
        keep_taking_back(&app, &dirs)
    );
}

/// Restore the workspaces that other machines sent back to this one, their
/// host. Each return is tried once: what fails is left to the user, or to
/// the next time wsx starts.
async fn keep_taking_back(app: &SharedApp, dirs: &Dirs) {
    let mut tried = HashMap::new();
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let due = app
            .lock()
            .await
            .synced
            .to_take_back(crate::util::time::now_ms());
        for (uuid, sent_at) in due {
            if tried.insert(uuid.clone(), sent_at) == Some(sent_at) {
                continue;
            }
            let dirs = dirs.clone();
            let id = uuid.clone();
            let done = on_thread(move || async move {
                pickup::take_back(&Store::open(&dirs.db_path())?, &dirs, &id).await
            });
            match done.await {
                Ok(Ok(None)) => continue,
                Ok(Ok(Some(up))) => {
                    tracing::info!(ws = up.workspace.id.0, notes = ?up.notes, "restored a workspace that was sent back");
                }
                Ok(Err(e)) => {
                    tracing::warn!(uuid, error = %e, "a workspace that was sent back was not restored")
                }
                Err(_) => tracing::warn!(uuid, "restoring a workspace that was sent back crashed"),
            }
            let mut g = app.lock().await;
            g.synced.ask_again.notify_one();
            if let Err(e) = g.refresh() {
                tracing::warn!(error = %e, "refresh after a restore failed");
            }
        }
    }
}

/// Keep `App::synced` up to date with what the hosts have.
async fn keep_listing(app: &SharedApp, dirs: &Dirs) {
    let again = app.lock().await.synced.ask_again.clone();
    loop {
        list_once(app, dirs).await;
        tokio::select! {
            _ = tokio::time::sleep(LIST_EVERY) => {}
            _ = again.notified() => {}
        }
    }
}

async fn list_once(app: &SharedApp, dirs: &Dirs) {
    let dirs = dirs.clone();
    let listed = on_thread(move || async move {
        crate::commands::sync::list(&Store::open(&dirs.db_path())?).await
    });
    match listed.await {
        Ok(Ok(listing)) => {
            let mut g = app.lock().await;
            if g.machine_id.is_empty() && !listing.workspaces.is_empty() {
                g.machine_id = g.store.machine_id().unwrap_or_default();
            }
            g.synced.update(listing);
        }
        Ok(Err(e)) => tracing::debug!(error = %e, "listing synced workspaces failed"),
        Err(_) => tracing::warn!("listing synced workspaces crashed"),
    }
}

async fn keep_syncing(app: &SharedApp, dirs: &Dirs) {
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut poll = Poll::default();
    loop {
        tick.tick().await;
        if let Err(e) = poll.tick(app, dirs, Instant::now()).await {
            tracing::debug!(error = %e, "sync poll failed; will retry");
        }
    }
}

/// Run `job` on a thread with a runtime of its own. Nothing arrives if it
/// panics.
pub(crate) fn on_thread<T, F>(
    job: impl FnOnce() -> F + Send + 'static,
) -> oneshot::Receiver<Result<T>>
where
    T: Send + 'static,
    F: Future<Output = Result<T>>,
{
    let (tx, rx) = oneshot::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        let _ = tx.send(match runtime {
            Ok(rt) => rt.block_on(job()),
            Err(e) => Err(e.into()),
        });
    });
    rx
}

impl Poll {
    async fn tick(&mut self, app: &SharedApp, dirs: &Dirs, now: Instant) -> Result<()> {
        let mut g = app.lock().await;
        let app_ref = &mut *g;
        for (id, t) in &mut self.0 {
            let Some(done) = t.running.as_mut().map(|r| r.try_recv()) else {
                continue;
            };
            let error = match done {
                Err(oneshot::error::TryRecvError::Empty) => continue,
                Ok(Ok(synced)) => {
                    if synced {
                        let now = crate::util::time::now_ms();
                        app_ref.synced.checked.insert(*id, now);
                    }
                    None
                }
                Ok(Err(e)) => Some(e.reason()),
                Err(oneshot::error::TryRecvError::Closed) => Some("syncing it crashed".into()),
            };
            t.running = None;
            match error {
                None => {
                    app_ref.sync_errors.remove(id);
                }
                Some(e) => {
                    t.ask_at = now + RETRY_AFTER;
                    if app_ref.sync_errors.get(id) != Some(&e) {
                        tracing::warn!(ws = id.0, error = %e, "sync failed");
                        app_ref.sync_errors.insert(*id, e);
                    }
                }
            }
        }

        // On the event loop's lock: don't wait for another process's.
        let links = app_ref
            .store
            .without_busy_wait(|| app_ref.store.workspace_syncs())?;
        // For the badges: another process may have changed one.
        app_ref.refresh_synced();
        self.0
            .retain(|id, t| t.running.is_some() || links.iter().any(|l| l.workspace_id == *id));
        let me = app_ref.store.machine_id()?;
        for link in links {
            let id = link.workspace_id;
            if !link.usable() {
                // Whichever process hands it over, only this one can stop
                // the agents that are its children.
                stop_own_agents(app_ref, id);
            }
            if !link.active {
                app_ref.sync_errors.remove(&id);
                app_ref.synced.checked.remove(&id);
                self.0.retain(|i, t| *i != id || t.running.is_some());
                continue;
            }
            let ready = app_ref.workspaces.iter().any(|(_, w)| {
                w.id == id && w.state == WorkspaceState::Ready && w.worktree_path.is_dir()
            });
            if !ready || app_ref.in_flight.contains_key(&id) {
                continue;
            }
            let working = app_ref
                .store
                .workspace_status(id)?
                .is_some_and(|s| s.state == ReportedState::Working);
            let t = self.0.entry(id).or_insert(Tracked {
                ask_at: now,
                sync_at: now,
                working,
                running: None,
            });
            if t.working && !working {
                t.sync_at = now;
            }
            t.working = working;
            // The host's own record costs nothing to look at.
            let wanted = link.host.is_none()
                && app_ref.store.hosted_sync(&link.uuid)?.is_some_and(|h| {
                    h.request.is_some_and(|r| !(r.wait_for_turn && working))
                        || h.active.is_none_or(|m| m.id != me)
                });
            let failed = app_ref.sync_errors.contains_key(&id) && now < t.ask_at;
            if t.running.is_some() || failed {
                continue;
            }
            let sync = now >= t.sync_at;
            if !sync && !wanted && now < t.ask_at {
                continue;
            }
            t.ask_at = now + ASK_EVERY;
            if sync {
                t.sync_at = now + SYNC_EVERY;
            }
            let (app, dirs) = (app.clone(), dirs.clone());
            t.running = Some(on_thread(move || async move {
                look_after(&app, &dirs, id, sync, working).await
            }));
        }
        Ok(())
    }
}

/// Kill this dashboard's agents in `id`, and those in tmux it is attached to.
/// They are in `App::stopping` until they have exited. A pane that showed one
/// falls back to the dashboard on the next draw.
fn stop_own_agents(app: &mut App, id: WorkspaceId) {
    app.stopping.retain(|(_, s)| !s.has_exited());
    let agents = app.store.workspace_agents(id).unwrap_or_default();
    let mine: Vec<_> = agents
        .iter()
        .filter_map(|a| Some((a.id, app.sessions.get(a.id)?)))
        .collect();
    if !mine.is_empty() {
        app.harvest_session_identities();
    }
    for (agent, session) in mine {
        app.sessions.remove(agent);
        app.stopping.push((id, session));
    }
}

/// Stop every agent of the workspace on this machine. An error if one is
/// still there: it could write after the last sync.
async fn stop_agents(app: &SharedApp, store: &Store, ws: &Workspace) -> Result<()> {
    let stopping: Vec<_> = {
        let mut g = app.lock().await;
        stop_own_agents(&mut g, ws.id);
        let of_ws = g.stopping.iter().filter(|(id, _)| *id == ws.id);
        of_ws.map(|(_, s)| s.clone()).collect()
    };
    // Includes a tmux session's agent, whose client is what stopped here.
    handover::stop_other_agents(store, ws).await?;
    for session in stopping {
        if !session.wait_killed(EXIT_GRACE).await {
            return Err(Error::UserInput(format!(
                "an agent in {} could not be stopped",
                ws.name
            )));
        }
    }
    Ok(())
}

/// One look at an active workspace: hand it over if another machine wants
/// it, give it up if one took it, or else sync it if `sync` says so.
/// Returns whether the host now has all of it.
async fn look_after(
    app: &SharedApp,
    dirs: &Dirs,
    id: WorkspaceId,
    sync: bool,
    working: bool,
) -> Result<bool> {
    let store = Store::open(&dirs.db_path())?;
    let Some(link) = store.workspace_sync(id)? else {
        return Ok(false);
    };
    let Some(_lock) = lock::try_acquire(dirs, &link.uuid)? else {
        return Ok(false);
    };
    // Again, now that nothing else changes it.
    let (Some(mut link), Some(ws)) = (store.workspace_sync(id)?, store.workspace_by_id(id)?) else {
        return Ok(false);
    };
    if !link.active {
        return Ok(false);
    }
    // Set while holding the lock: a handover died. If it got as far as
    // releasing, agents must wait until the host says who is active.
    if link.leaving && link.left.is_none() {
        store.set_sync_leaving(id, false)?;
        link.leaving = false;
    }
    let stop = async || stop_agents(app, &store, &ws).await;
    let host = Link::new(&store, link.host.as_deref())?;
    match handover::check_in(&store, dirs, &host, &mut link).await? {
        Standing::Lost { .. } | Standing::Archived => {
            let gone = handover::give_up(&store, dirs, &ws, &link, &stop).await?;
            tracing::info!(ws = id.0, saved = ?gone.saved, "picked up on another machine");
            return Ok(false);
        }
        Standing::Active { request } => {
            if link.leaving {
                store.set_sync_leaving(id, false)?;
                link.leaving = false;
            }
            if request.is_some_and(|r| !(r.wait_for_turn && working)) {
                let done = handover::hand_over(&store, dirs, &ws, &mut link, &stop).await?;
                tracing::info!(ws = id.0, outcome = ?done, "handover");
                if done != Handover::Withdrawn {
                    return Ok(false);
                }
            }
        }
    }
    if sync {
        let done = handover::sync_now(&store, dirs, &ws, &mut link, &stop).await?;
        return Ok(!matches!(done, handover::Synced::Gone(_)));
    }
    Ok(false)
}

/// `sync::archive::begin` for the dashboard, off its event loop: sending a
/// workspace back to its host takes ssh.
pub(crate) async fn begin_archive(app: &SharedApp, ws: &Workspace) -> Result<Archiving> {
    let (dirs, link) = {
        let g = app.lock().await;
        (g.dirs.clone(), g.store.workspace_sync(ws.id)?)
    };
    let Some(link) = link else {
        return Ok(Archiving::default());
    };
    let dirs = dirs.ok_or_else(|| Error::UserInput("no state directory".into()))?;
    if let Some(host) = link.host.filter(|_| link.active) {
        let step = format!("sending it back to {host}");
        crate::data::workspace::note_archive_step(app, ws.id, &step).await;
    }
    let (app, ws) = (app.clone(), ws.clone());
    on_thread(move || async move {
        let store = Store::open(&dirs.db_path())?;
        let stop = async || stop_agents(&app, &store, &ws).await;
        archive::begin(&store, &dirs, &ws, &stop).await
    })
    .await
    .unwrap_or_else(|_| Err(Error::UserInput("archiving it crashed; see the log".into())))
}

/// Sync what is active here one last time, so that another machine can take
/// over from the state wsx was quit in. Its direct agents are stopped first:
/// they end with wsx anyway. Those in tmux work on.
pub async fn on_quit(app: &SharedApp, dirs: &Dirs) {
    let pickup = app.lock().await.sync_job.take();
    crate::app::pickup::on_quit(pickup).await;
    let mut jobs = Vec::new();
    {
        let mut g = app.lock().await;
        let links = g.store.workspace_syncs().unwrap_or_default();
        for link in links.into_iter().filter(|l| l.active) {
            let id = link.workspace_id;
            let agents = g.store.workspace_agents(id).unwrap_or_default();
            if !agents.is_empty() {
                g.harvest_session_identities();
            }
            let mut stopped: Vec<Arc<Session>> = Vec::new();
            for a in agents {
                if let Some(s) = g.sessions.get(a.id).filter(|s| s.tmux_session.is_none()) {
                    g.sessions.remove(a.id);
                    stopped.push(s);
                }
            }
            let found = g.workspaces.iter().find(|(_, w)| w.id == id);
            let Some((_, ws)) = found.filter(|(_, w)| w.state == WorkspaceState::Ready) else {
                continue;
            };
            let (name, app, dirs) = (ws.name.clone(), app.clone(), dirs.clone());
            let job = on_thread(move || async move {
                for session in stopped {
                    session.wait_killed(EXIT_GRACE).await;
                }
                last_sync(&app, &dirs, id).await
            });
            jobs.push((name, job));
        }
    }
    if jobs.is_empty() {
        return;
    }
    let names: Vec<_> = jobs.iter().map(|(name, _)| name.as_str()).collect();
    eprintln!("syncing {}", names.join(", "));
    let deadline = tokio::time::Instant::now() + QUIT_WAIT;
    for (name, job) in jobs {
        let why = match tokio::time::timeout_at(deadline, job).await {
            Ok(Ok(Ok(()))) => continue,
            Ok(Ok(Err(e))) => e.reason(),
            Ok(Err(_)) => "syncing it crashed".into(),
            Err(_) => "it took too long".into(),
        };
        eprintln!("{name} was not synced: {why}");
    }
}

async fn last_sync(app: &SharedApp, dirs: &Dirs, id: WorkspaceId) -> Result<()> {
    let store = Store::open(&dirs.db_path())?;
    let Some(link) = store.workspace_sync(id)? else {
        return Ok(());
    };
    // A sync or handover may be under way.
    let _lock = lock::acquire(dirs, &link.uuid, QUIT_WAIT).await?;
    let (Some(mut link), Some(ws)) = (store.workspace_sync(id)?, store.workspace_by_id(id)?) else {
        return Ok(());
    };
    if !link.active {
        return Ok(());
    }
    let stop = async || stop_agents(app, &store, &ws).await;
    match handover::sync_now(&store, dirs, &ws, &mut link, &stop).await? {
        handover::Synced::Gone(handover::Gone { saved }) => Err(Error::UserInput(format!(
            "it was picked up on another machine{}",
            saved.map_or(String::new(), |s| format!(
                "; what was done here since is kept as {s}"
            ))
        ))),
        _ => Ok(()),
    }
}

#[cfg(test)]
#[path = "sync_tests.rs"]
mod tests;
