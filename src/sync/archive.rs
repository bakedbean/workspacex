//! Archiving a synced workspace. Its host archives the workspace itself, and
//! only while it is active there. Any other machine just drops its own copy;
//! if that is the active one, the workspace goes back to its host first.

use crate::config::Dirs;
use crate::data::store::{Store, Workspace};
use crate::data::sync::WorkspaceSync;
use crate::error::{Error, Result};
use crate::sync::handover::{self, Gone};
use crate::sync::host;
use crate::sync::lock::{self, SyncLock};
use std::path::{Path, PathBuf};

/// An archive that may go ahead. No sync, handover or pickup of the workspace
/// runs here for as long as this lives. Once it is torn down `forget_sync`
/// and `remove_files` must follow, or `undo` if that failed.
#[derive(Default)]
pub struct Archiving {
    /// The host that the workspace was sent back to.
    pub sent_back_to: Option<String>,
    /// Set when this is the host, and the workspace itself is archived.
    hosted: Option<Hosted>,
    _lock: Option<SyncLock>,
}

struct Hosted {
    uuid: String,
    sync_dir: PathBuf,
}

/// Check that `ws` may be archived here, before anything of it is removed.
///
/// On its host this also marks it archived, so that no machine picks it up
/// while it is torn down. Where it is active but not hosted, its agents are
/// stopped with `stop` and it is sent back; an error means that this didn't
/// happen, so nothing may be removed.
pub async fn begin(
    store: &Store,
    dirs: &Dirs,
    ws: &Workspace,
    stop: &impl AsyncFn() -> Result<()>,
) -> Result<Archiving> {
    let Some(before) = store.workspace_sync(ws.id)? else {
        return Ok(Archiving::default());
    };
    let refuse = |why: String| {
        Err(Error::UserInput(format!(
            "can't archive {}: {why}",
            ws.name
        )))
    };
    let lock = Some(lock::acquire(dirs, &before.uuid, lock::WAIT).await?);
    // Again, now that nothing else changes it.
    let Some(mut sync) = store.workspace_sync(ws.id)? else {
        return Ok(Archiving::default());
    };
    if sync.active != before.active {
        // What the user agreed to was about the other case.
        return refuse("it was just moved between machines; look at it again first".into());
    }
    if let Some(host) = sync.host.clone() {
        let sent_back_to = match sync.active {
            true => send_back(store, dirs, ws, &mut sync, &host, stop).await?,
            false => None,
        };
        return Ok(Archiving {
            sent_back_to,
            hosted: None,
            _lock: lock,
        });
    }
    let me = store.machine_id()?;
    if !store.archive_hosted(&sync.uuid, &me)? {
        // No row: sync was being turned off.
        let Some(row) = store.hosted_sync(&sync.uuid)? else {
            return Ok(Archiving::default());
        };
        return refuse(match row.active {
            Some(m) => format!("it is active on {}; pick it up here first", m.name),
            None => "it is between two machines; pick it up here first".into(),
        });
    }
    Ok(Archiving {
        sent_back_to: None,
        hosted: Some(Hosted {
            uuid: sync.uuid,
            sync_dir: dirs.sync_dir(),
        }),
        _lock: lock,
    })
}

/// Returns the host if it has the workspace now, or `None` if it had no use
/// for it and nothing here is lost with the copy.
async fn send_back(
    store: &Store,
    dirs: &Dirs,
    ws: &Workspace,
    sync: &mut WorkspaceSync,
    host: &str,
    stop: &impl AsyncFn() -> Result<()>,
) -> Result<Option<String>> {
    // Holding the lock: a handover that died left it.
    store.set_sync_leaving(ws.id, false)?;
    sync.leaving = false;
    match handover::send_back(store, dirs, ws, sync, stop).await {
        Ok(None) => Ok(Some(host.into())),
        Ok(Some(Gone { saved: None })) => Ok(None),
        Ok(Some(Gone { saved: Some(saved) })) => Err(Error::UserInput(format!(
            "{0} is not active here anymore, and what was done here since is not part of it. \
             That was saved as {saved}. Nothing was removed; archive {0} again to remove this \
             copy",
            ws.name
        ))),
        Err(e) => {
            let here = store.workspace_sync(ws.id)?.is_some_and(|s| s.active);
            Err(Error::UserInput(format!(
                "can't send {} back to {host}: {}\nNothing was removed{}",
                ws.name,
                e.reason(),
                if here {
                    ", and it is still active here"
                } else {
                    ""
                }
            )))
        }
    }
}

impl Archiving {
    /// The workspace is still there after all. One that was sent back stays
    /// so: what is left here is an inactive copy.
    pub fn undo(&self, store: &Store) {
        if let Some(h) = &self.hosted
            && let Err(e) = store.unarchive_hosted(&h.uuid)
        {
            tracing::warn!(error = %e, "failed to undo archiving a synced workspace");
        }
    }

    /// Forget the last sync once the workspace is gone. The tombstone stays.
    pub fn forget_sync(&self, store: &Store) {
        if let Some(h) = &self.hosted
            && let Err(e) = store.clear_archived_sync(&h.uuid)
        {
            tracing::warn!(error = %e, "failed to clear an archived workspace's sync");
        }
    }

    /// Then remove its refs and bundle. What can't be removed is swept later.
    pub async fn remove_files(&self, repo: &Path) {
        if let Some(h) = &self.hosted {
            host::remove_synced(repo, &h.sync_dir, &h.uuid).await;
        }
    }
}
