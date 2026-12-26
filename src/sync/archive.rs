//! Archiving a synced workspace. Its host archives the workspace itself, and
//! only while it is active there; any other machine just drops its own copy.

use crate::data::store::{Store, Workspace};
use crate::error::{Error, Result};
use crate::sync::host;
use std::path::{Path, PathBuf};

/// An archive of the workspace itself, under way.
#[derive(Debug)]
pub struct Archiving {
    uuid: String,
    sync_dir: Option<PathBuf>,
}

/// Check that `ws` may be archived here, before anything of it is removed.
/// On its host this also marks it archived, so that no machine picks it up
/// while it is torn down: `finish` or `undo` must follow. `None` when only a
/// local workspace or copy goes.
pub fn begin(store: &Store, ws: &Workspace) -> Result<Option<Archiving>> {
    let Some(sync) = store.workspace_sync(ws.id)? else {
        return Ok(None);
    };
    let refuse = |why: String| {
        Err(Error::UserInput(format!(
            "can't archive {}: {why}",
            ws.name
        )))
    };
    if let Some(host) = &sync.host {
        if sync.active {
            return refuse(format!(
                "it is active here but hosted on {host}; pick it up there and archive it there"
            ));
        }
        return Ok(None);
    }
    let me = store.machine_id()?;
    if !store.archive_hosted(&sync.uuid, &me)? {
        // No row: sync was being turned off.
        let Some(row) = store.hosted_sync(&sync.uuid)? else {
            return Ok(None);
        };
        return refuse(match row.active {
            Some(m) => format!("it is active on {}; pick it up here first", m.name),
            None => "it is between two machines; pick it up here first".into(),
        });
    }
    Ok(Some(Archiving {
        uuid: sync.uuid,
        sync_dir: sync_dir(store),
    }))
}

/// `Dirs::sync_dir` of the state directory `store` is in.
fn sync_dir(store: &Store) -> Option<PathBuf> {
    let db = store.conn().path().filter(|p| !p.is_empty())?;
    Some(Path::new(db).parent()?.join("sync"))
}

impl Archiving {
    /// The workspace is still there after all.
    pub fn undo(&self, store: &Store) {
        if let Err(e) = store.unarchive_hosted(&self.uuid) {
            tracing::warn!(error = %e, "failed to undo archiving a synced workspace");
        }
    }

    /// Forget the last sync once the workspace is gone. The tombstone stays.
    pub fn forget_sync(&self, store: &Store) {
        if let Err(e) = store.clear_archived_sync(&self.uuid) {
            tracing::warn!(error = %e, "failed to clear an archived workspace's sync");
        }
    }

    /// Then remove its refs and bundle. What can't be removed is swept later.
    pub async fn remove_files(&self, repo: &Path) {
        if let Some(dir) = &self.sync_dir {
            host::remove_synced(repo, dir, &self.uuid).await;
        }
    }
}
