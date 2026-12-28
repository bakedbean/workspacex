//! The machine being left: keeping the host up to date, handing the
//! workspace over when another machine asks, sending it back to its host, and
//! giving it up when another machine took over without asking.
//!
//! Everything here runs under the workspace's `sync::lock`. The order in
//! `hand_over` and `send_back` is what makes a failure harmless: the state is
//! sent once while the agents still run, they are stopped only when that
//! worked, and the workspace stays active here until the host has said that it
//! let go.

use crate::config::Dirs;
use crate::data::store::{Store, Workspace};
use crate::data::sync::{Machine, PickupRequest, Presence, Release, WorkspaceSync};
use crate::error::{Error, Result};
use crate::sync::host::{self, Claimed, Committed, Hosted};
use crate::sync::link::Link;
use crate::sync::send::{self, Sent};
use std::time::Duration;

/// How long another dashboard on this machine has to notice that its agents
/// must stop: it looks every second.
const OTHERS_STOP: Duration = Duration::from_millis(2500);

/// Where this machine stands, by the host's record.
#[derive(Debug, PartialEq, Eq)]
pub enum Standing {
    Active {
        request: Option<PickupRequest>,
    },
    /// Another machine took over; nobody is active if it released it since.
    Lost {
        by: Option<Machine>,
    },
    /// Archived on its host.
    Archived,
}

/// Ask the host whether the workspace is still active here, and bring the
/// epoch in `sync` and the store up to date.
pub async fn standing(
    store: &Store,
    dirs: &Dirs,
    link: &Link,
    sync: &mut WorkspaceSync,
) -> Result<Standing> {
    let row = link.poll(store, &sync.uuid).await?;
    judge(store, dirs, link, sync, row).await
}

/// `standing`, for a dashboard: the host learns that one is running here,
/// so that it can say so to a machine about to pick the workspace up.
pub async fn check_in(
    store: &Store,
    dirs: &Dirs,
    link: &Link,
    sync: &mut WorkspaceSync,
) -> Result<Standing> {
    let from = Presence {
        machine: store.machine_id()?,
        agent: store.workspace_status(sync.workspace_id)?.map(|s| s.state),
    };
    let row = link.check_in(store, &sync.uuid, from).await?;
    judge(store, dirs, link, sync, row).await
}

async fn judge(
    store: &Store,
    dirs: &Dirs,
    link: &Link,
    sync: &mut WorkspaceSync,
    row: Hosted,
) -> Result<Standing> {
    if row.archived_at.is_some() {
        return Ok(Standing::Archived);
    }
    let me = host::this_machine(store)?;
    let mut request = row.request.filter(|r| r.by.id != me.id);
    let epoch = match row.active {
        Some(m) if m.id == me.id => row.epoch,
        // Only this machine could end its own epoch: it released the
        // workspace without learning so. As nobody picked it up, take it
        // back, unless someone does so right now.
        None if row.epoch == sync.epoch => {
            match link.claim(store, dirs, &sync.uuid, &me, None).await? {
                Claimed::Claimed { epoch, .. } => {
                    request = None;
                    epoch
                }
                Claimed::Held { by } => return Ok(Standing::Lost { by: Some(by) }),
            }
        }
        by => return Ok(Standing::Lost { by }),
    };
    if epoch != sync.epoch {
        store.set_sync_epoch(sync.workspace_id, epoch)?;
        sync.epoch = epoch;
    }
    Ok(Standing::Active { request })
}

#[derive(Debug, PartialEq, Eq)]
pub enum Synced {
    Unchanged,
    Sent,
    /// Another machine took over; see `Gone`.
    Gone(Gone),
}

/// Send the workspace's state if it changed since the last time.
pub async fn sync_now(
    store: &Store,
    dirs: &Dirs,
    ws: &Workspace,
    sync: &mut WorkspaceSync,
    stop: &impl AsyncFn() -> Result<()>,
) -> Result<Synced> {
    let now = send::look(store, ws, sync).await?.fingerprint.to_string();
    if sync.sent.as_ref() == Some(&now) {
        return Ok(Synced::Unchanged);
    }
    let sent = send::send(store, dirs, ws, sync, Release::No).await?;
    match &sent.outcome {
        Committed::Accepted => {
            sync.sent = Some(sent.fingerprint.to_string());
            Ok(Synced::Sent)
        }
        Committed::Stale { saved } => {
            let saved = saved.clone();
            store.set_sync_leaving(ws.id, true)?;
            stop().await?;
            Ok(Synced::Gone(refused(store, sync, sent, saved)?))
        }
    }
}

/// The workspace is no longer active here.
#[derive(Debug, PartialEq, Eq)]
pub struct Gone {
    /// Where what was done here after the other machine took over is kept:
    /// a ref in this machine's repo, or "<ref> on <host>".
    pub saved: Option<String>,
}

fn on_host(sync: &WorkspaceSync, saved: String) -> String {
    match &sync.host {
        Some(host) => format!("{saved} on {host}"),
        None => saved,
    }
}

fn refused(store: &Store, sync: &WorkspaceSync, sent: Sent, saved: String) -> Result<Gone> {
    let saved = (!sent.fingerprint.same_work(sync.sent.as_deref())).then(|| on_host(sync, saved));
    let link = WorkspaceSync {
        left: Some(sent.snapshot),
        diverged: saved.clone(),
        ..sync.clone()
    };
    // What was queued stays queued: it may never have reached the host.
    store.leave_workspace(&link, &[])?;
    Ok(Gone { saved })
}

/// Another machine took over: stop the agents, save what the host doesn't
/// have and make the workspace inactive here.
pub async fn give_up(
    store: &Store,
    dirs: &Dirs,
    ws: &Workspace,
    sync: &WorkspaceSync,
    stop: &impl AsyncFn() -> Result<()>,
) -> Result<Gone> {
    store.set_sync_leaving(ws.id, true)?;
    stop().await?;
    let look = match send::look(store, ws, sync).await {
        Ok(look) => look,
        Err(e) => {
            // Without a snapshot (a merge is in progress, say) the work is
            // only in the worktree. Not knowing `left`, a pickup checks it.
            let link = WorkspaceSync {
                left: None,
                ..sync.clone()
            };
            store.leave_workspace(&link, &[])?;
            return Err(Error::UserInput(format!(
                "{} was picked up on another machine, and work done here since could not be \
                 saved, so it is only in {}: {}",
                ws.name,
                ws.worktree_path.display(),
                e.reason()
            )));
        }
    };
    let mut gone = WorkspaceSync {
        left: Some(look.snapshot.clone()),
        diverged: None,
        ..sync.clone()
    };
    if !look.fingerprint.same_work(sync.sent.as_deref()) {
        // The host refuses it, and keeps it together with the conversation.
        // Failing that, keep the code here.
        gone.diverged = match send::send(store, dirs, ws, sync, Release::No).await {
            Ok(Sent {
                outcome: Committed::Stale { saved },
                snapshot,
                ..
            }) => {
                gone.left = Some(snapshot);
                Some(on_host(sync, saved))
            }
            _ => Some(
                host::keep_diverged(
                    &send::repo_of(store, ws)?.path,
                    &sync.uuid,
                    &store.machine_id()?,
                    sync.epoch,
                    &look.snapshot.work,
                )
                .await?,
            ),
        };
    }
    store.leave_workspace(&gone, &[])?;
    Ok(Gone {
        saved: gone.diverged,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum Handover {
    Done,
    /// The request was withdrawn meanwhile. The agents were left alone.
    Withdrawn,
    /// Another machine took over meanwhile.
    Gone(Gone),
}

/// Hand the workspace over to the machine that asked for it. `stop` stops its
/// agents. On an error it is still active here and they can be started again.
pub async fn hand_over(
    store: &Store,
    dirs: &Dirs,
    ws: &Workspace,
    sync: &mut WorkspaceSync,
    stop: &impl AsyncFn() -> Result<()>,
) -> Result<Handover> {
    // With the agents still running: a host that can't be reached or a
    // worktree that can't be synced shows here, and the bulk travels now.
    if let Synced::Gone(gone) = sync_now(store, dirs, ws, sync, stop).await? {
        return Ok(Handover::Gone(gone));
    }
    let link = Link::new(store, sync.host.as_deref())?;
    match standing(store, dirs, &link, sync).await? {
        Standing::Active { request: Some(_) } => {}
        Standing::Active { request: None } => return Ok(Handover::Withdrawn),
        Standing::Archived => return Err(Error::UserInput("it was archived".into())),
        Standing::Lost { .. } => {
            let gone = give_up(store, dirs, ws, sync, stop).await?;
            return Ok(Handover::Gone(gone));
        }
    }

    Ok(
        match let_go(store, dirs, ws, sync, Release::ToAny, stop).await? {
            None => Handover::Done,
            Some(gone) => Handover::Gone(gone),
        },
    )
}

/// Give the workspace back to its host, which restores it unasked. `None`
/// once the host has it. `Some` if another machine took over instead. On an
/// error it is still active here, as with `hand_over`.
pub async fn send_back(
    store: &Store,
    dirs: &Dirs,
    ws: &Workspace,
    sync: &mut WorkspaceSync,
    stop: &impl AsyncFn() -> Result<()>,
) -> Result<Option<Gone>> {
    let link = Link::new(store, sync.host.as_deref())?;
    match standing(store, dirs, &link, sync).await? {
        Standing::Active { .. } => {}
        Standing::Archived => return Err(Error::UserInput("it was archived".into())),
        Standing::Lost { .. } => {
            return give_up(store, dirs, ws, sync, stop).await.map(Some);
        }
    }
    // As in `hand_over`, once with the agents still running.
    if let Synced::Gone(gone) = sync_now(store, dirs, ws, sync, stop).await? {
        return Ok(Some(gone));
    }
    let_go(store, dirs, ws, sync, Release::ToHost, stop).await
}

/// The end of every handover: stop the agents, send the final state and
/// release the workspace. `Some` if another machine took over meanwhile.
async fn let_go(
    store: &Store,
    dirs: &Dirs,
    ws: &Workspace,
    sync: &WorkspaceSync,
    release: Release,
    stop: &impl AsyncFn() -> Result<()>,
) -> Result<Option<Gone>> {
    // From here no dashboard starts an agent, and each stops its own.
    store.set_sync_leaving(ws.id, true)?;
    let sent = match stop().await {
        Ok(()) => send::send(store, dirs, ws, sync, release).await,
        Err(e) => Err(e),
    };
    let sent = match sent {
        Ok(sent) => sent,
        Err(e) => {
            store.set_sync_leaving(ws.id, false)?;
            return Err(e);
        }
    };
    if let Committed::Stale { saved } = &sent.outcome {
        let saved = saved.clone();
        return refused(store, sync, sent, saved).map(Some);
    }
    let link = WorkspaceSync {
        left: Some(sent.snapshot),
        sent: Some(sent.fingerprint.to_string()),
        diverged: None,
        ..sync.clone()
    };
    store.leave_workspace(&link, &sent.queued)?;
    Ok(None)
}

/// Stop the workspace's agents that don't belong to this process: those in
/// tmux directly, those of other dashboards by giving them time to see
/// `WorkspaceSync::leaving`.
pub async fn stop_other_agents(store: &Store, ws: &Workspace) -> Result<()> {
    let agents = store.workspace_agents(ws.id).unwrap_or_default();
    let names = agents.into_iter().filter_map(|a| a.session_ref);
    let running: Vec<i32> = names
        .filter_map(|name| crate::pty::tmux::pane_pid(&name))
        .collect();
    crate::data::workspace::kill_tmux_sessions_for(store, ws);
    // tmux only signals them. What they still write must be in the sync.
    // SAFETY: signal 0 only asks whether the process exists.
    let alive = |pid: &i32| unsafe { libc::kill(*pid, 0) } == 0;
    let mut waited = 0;
    while running.iter().any(alive) {
        match waited {
            // SAFETY: they ran a moment ago and still do.
            50 => running.iter().filter(|p| alive(p)).for_each(|p| unsafe {
                libc::kill(*p, libc::SIGKILL);
            }),
            70 => {
                return Err(Error::UserInput(format!(
                    "an agent of {} in tmux could not be stopped",
                    ws.name
                )));
            }
            _ => {}
        }
        waited += 1;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if crate::app::ipc::any_other_live_tui() {
        tokio::time::sleep(OTHERS_STOP).await;
    }
    Ok(())
}
