//! Who a synced workspace is active on, and what was last synced.
//!
//! The machine where sync was turned on is the workspace's host. Its
//! `sync_host` row is the authority on ownership: exactly one machine is
//! active, and every change of owner increments the `epoch`. A sync carries
//! the epoch its sender was given, so a machine that lost ownership while it
//! was away can't overwrite newer work.
//!
//! `workspace_sync` is each machine's own view, for a workspace it has a copy
//! of.

use crate::data::store::{RepoId, Store, WorkspaceId, now_ms};
use crate::error::{Error, Result};
use crate::git::snapshot::Snapshot;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

/// A wsx install. `id` is stable; `name` is only for showing to people.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    pub id: String,
    pub name: String,
}

/// This machine's side of a synced workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceSync {
    pub workspace_id: WorkspaceId,
    pub uuid: String,
    /// Name in `shared_hosts`; `None` when this machine is the host.
    pub host: Option<String>,
    pub epoch: i64,
    pub active: bool,
    /// The state handed over when the workspace last left this machine.
    pub left: Option<Snapshot>,
}

/// A machine asking to pick the workspace up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickupRequest {
    pub by: Machine,
    /// Hand over when the agent's turn ends rather than at once.
    pub wait_for_turn: bool,
}

/// The host's record of a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedSync {
    pub uuid: String,
    pub origin: String,
    pub slug: String,
    pub epoch: i64,
    /// `None` once released and until the next claim.
    pub active: Option<Machine>,
    pub last: Option<LastSync>,
    pub request: Option<PickupRequest>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastSync {
    pub snapshot: Snapshot,
    /// File name of the state bundle in the host's sync directory.
    pub bundle: String,
    pub synced_at: i64,
}

/// What a sync delivers.
#[derive(Debug, Clone, Copy)]
pub struct NewSync<'a> {
    pub slug: &'a str,
    pub snapshot: &'a Snapshot,
    pub bundle: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitOutcome {
    Accepted,
    /// The sender no longer owns the workspace; nothing was recorded.
    Stale,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimOutcome {
    /// The caller is now active, at this epoch.
    Claimed(i64),
    /// Still active elsewhere.
    Held(Machine),
}

/// A random (version 4) UUID.
pub fn new_uuid() -> String {
    let mut b: [u8; 16] = rand::random();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    [
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..],
    ]
    .join("-")
}

/// Whether `s` is a UUID as `new_uuid` writes it. Ids from other machines end
/// up in ref names and file paths, so they are checked before use.
pub fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == b'-',
            _ => matches!(c, b'0'..=b'9' | b'a'..=b'f'),
        })
}

const HOSTED: &str = "SELECT uuid, origin, slug, epoch, active_id, active_name, head, work, \
     bundle, synced_at, requested_id, requested_name, requested_wait FROM sync_host";

fn machine(id: Option<String>, name: Option<String>) -> Option<Machine> {
    id.map(|id| Machine {
        name: name.unwrap_or_else(|| id.clone()),
        id,
    })
}

fn row_to_hosted(r: &rusqlite::Row<'_>) -> rusqlite::Result<HostedSync> {
    let snapshot = r
        .get::<_, Option<String>>(6)?
        .zip(r.get::<_, Option<String>>(7)?)
        .map(|(head, work)| Snapshot { head, work });
    let last = snapshot
        .zip(r.get::<_, Option<String>>(8)?)
        .zip(r.get::<_, Option<i64>>(9)?)
        .map(|((snapshot, bundle), synced_at)| LastSync {
            snapshot,
            bundle,
            synced_at,
        });
    let wait_for_turn = r.get(12)?;
    Ok(HostedSync {
        uuid: r.get(0)?,
        origin: r.get(1)?,
        slug: r.get(2)?,
        epoch: r.get(3)?,
        active: machine(r.get(4)?, r.get(5)?),
        last,
        request: machine(r.get(10)?, r.get(11)?).map(|by| PickupRequest { by, wait_for_turn }),
    })
}

fn row_to_sync(r: &rusqlite::Row<'_>) -> rusqlite::Result<WorkspaceSync> {
    Ok(WorkspaceSync {
        workspace_id: WorkspaceId(r.get(0)?),
        uuid: r.get(1)?,
        host: r.get(2)?,
        epoch: r.get(3)?,
        active: r.get(4)?,
        left: r
            .get::<_, Option<String>>(5)?
            .zip(r.get::<_, Option<String>>(6)?)
            .map(|(head, work)| Snapshot { head, work }),
    })
}

const SYNC: &str = "SELECT workspace_id, uuid, host, epoch, active, left_head, left_work \
     FROM workspace_sync";

impl Store {
    /// This install's id, created on first use.
    pub fn machine_id(&self) -> Result<String> {
        if let Some(id) = self.get_setting("machine_id")? {
            return Ok(id);
        }
        // Another process may be doing the same: the first insert wins.
        self.conn().execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES ('machine_id', ?1)",
            [new_uuid()],
        )?;
        self.invalidate_settings_cache();
        self.get_setting("machine_id")?
            .ok_or_else(|| Error::UserInput("could not store this machine's id".into()))
    }

    /// Ignored paths a synced workspace of this repo carries along.
    pub fn repo_sync_include(&self, id: RepoId) -> Result<Vec<String>> {
        let text: Option<String> = self.conn().query_row(
            "SELECT sync_include FROM repos WHERE id = ?1",
            [id.0],
            |r| r.get(0),
        )?;
        Ok(text
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect())
    }

    pub fn set_repo_sync_include(&self, id: RepoId, paths: &[String]) -> Result<()> {
        let text = (!paths.is_empty()).then(|| paths.join("\n"));
        self.conn().execute(
            "UPDATE repos SET sync_include = ?2 WHERE id = ?1",
            params![id.0, text],
        )?;
        Ok(())
    }

    // --- this machine's side ---

    pub fn workspace_sync(&self, id: WorkspaceId) -> Result<Option<WorkspaceSync>> {
        Ok(self
            .conn()
            .query_row(
                &format!("{SYNC} WHERE workspace_id = ?1"),
                [id.0],
                row_to_sync,
            )
            .optional()?)
    }

    pub fn workspace_syncs(&self) -> Result<Vec<WorkspaceSync>> {
        let mut stmt = self
            .conn()
            .prepare_cached(&format!("{SYNC} ORDER BY workspace_id"))?;
        let rows = stmt.query_map([], row_to_sync)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn put_workspace_sync(&self, s: &WorkspaceSync) -> Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO workspace_sync \
                 (workspace_id, uuid, host, epoch, active, left_head, left_work) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                s.workspace_id.0,
                s.uuid,
                s.host,
                s.epoch,
                s.active,
                s.left.as_ref().map(|l| &l.head),
                s.left.as_ref().map(|l| &l.work),
            ],
        )?;
        Ok(())
    }

    pub fn delete_workspace_sync(&self, id: WorkspaceId) -> Result<()> {
        self.conn()
            .execute("DELETE FROM workspace_sync WHERE workspace_id = ?1", [id.0])?;
        Ok(())
    }

    // --- the host's side ---

    pub fn hosted_syncs(&self) -> Result<Vec<HostedSync>> {
        let mut stmt = self
            .conn()
            .prepare_cached(&format!("{HOSTED} ORDER BY slug, uuid"))?;
        let rows = stmt.query_map([], row_to_hosted)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn hosted_sync(&self, uuid: &str) -> Result<Option<HostedSync>> {
        Ok(self
            .conn()
            .query_row(&format!("{HOSTED} WHERE uuid = ?1"), [uuid], row_to_hosted)
            .optional()?)
    }

    /// Start hosting a workspace, active on `owner` at epoch 1.
    pub fn host_sync(&self, uuid: &str, origin: &str, slug: &str, owner: &Machine) -> Result<()> {
        self.conn().execute(
            "INSERT INTO sync_host (uuid, origin, slug, epoch, active_id, active_name) \
             VALUES (?1, ?2, ?3, 1, ?4, ?5)",
            params![uuid, origin, slug, owner.id, owner.name],
        )?;
        Ok(())
    }

    pub fn unhost_sync(&self, uuid: &str) -> Result<()> {
        self.conn()
            .execute("DELETE FROM sync_host WHERE uuid = ?1", [uuid])?;
        Ok(())
    }

    /// Turn sync on: host `sync` here, active on `owner`, and link the local
    /// workspace to it, together. Refuses when the workspace's link is no
    /// longer `before`, because another command changed it.
    pub fn start_hosting(
        &self,
        sync: &WorkspaceSync,
        before: Option<&WorkspaceSync>,
        origin: &str,
        slug: &str,
        owner: &Machine,
    ) -> Result<()> {
        let tx = Transaction::new_unchecked(self.conn(), TransactionBehavior::Immediate)?;
        if self.workspace_sync(sync.workspace_id)?.as_ref() != before {
            return Err(Error::UserInput(format!(
                "another command is changing sync for {slug}"
            )));
        }
        self.host_sync(&sync.uuid, origin, slug, owner)?;
        self.put_workspace_sync(sync)?;
        tx.commit()?;
        Ok(())
    }

    /// Undo `start_hosting`: drop the host's record and the local link
    /// together, the link going back to `before`. Changes nothing and returns
    /// `false` unless the workspace is active on `owner`.
    pub fn stop_hosting(
        &self,
        id: WorkspaceId,
        uuid: &str,
        owner: &str,
        before: Option<&WorkspaceSync>,
    ) -> Result<bool> {
        let tx = Transaction::new_unchecked(self.conn(), TransactionBehavior::Immediate)?;
        let stopped = self.conn().execute(
            "DELETE FROM sync_host WHERE uuid = ?1 AND active_id = ?2",
            [uuid, owner],
        )? > 0;
        if !stopped {
            return Ok(false);
        }
        if self.workspace_sync(id)?.is_some_and(|s| s.uuid == uuid) {
            match before {
                Some(b) => self.put_workspace_sync(b)?,
                None => self.delete_workspace_sync(id)?,
            }
        }
        tx.commit()?;
        Ok(true)
    }

    /// Run `f` on the current row in one immediate transaction, so that two
    /// machines asking at once are answered one after the other.
    fn with_hosted<T>(&self, uuid: &str, f: impl FnOnce(&HostedSync) -> Result<T>) -> Result<T> {
        let tx = Transaction::new_unchecked(self.conn(), TransactionBehavior::Immediate)?;
        let row = self
            .hosted_sync(uuid)?
            .ok_or_else(|| Error::UserInput("this machine doesn't host that workspace".into()))?;
        let out = f(&row)?;
        tx.commit()?;
        Ok(out)
    }

    /// Record a finished sync from `from`, and give up ownership with
    /// `release`.
    pub fn commit_sync(
        &self,
        uuid: &str,
        from: &str,
        epoch: i64,
        new: &NewSync<'_>,
        release: bool,
    ) -> Result<CommitOutcome> {
        self.with_hosted(uuid, |row| {
            if row.epoch != epoch || row.active.as_ref().is_none_or(|m| m.id != from) {
                return Ok(CommitOutcome::Stale);
            }
            self.conn().execute(
                "UPDATE sync_host SET slug = ?2, head = ?3, work = ?4, bundle = ?5, \
                     synced_at = ?6 WHERE uuid = ?1",
                params![
                    uuid,
                    new.slug,
                    new.snapshot.head,
                    new.snapshot.work,
                    new.bundle,
                    now_ms()
                ],
            )?;
            if release {
                self.conn().execute(
                    "UPDATE sync_host SET active_id = NULL, active_name = NULL WHERE uuid = ?1",
                    [uuid],
                )?;
            }
            Ok(CommitOutcome::Accepted)
        })
    }

    /// Ask the active machine to hand over. A later request replaces an
    /// earlier one.
    pub fn request_pickup(&self, uuid: &str, req: &PickupRequest) -> Result<()> {
        self.with_hosted(uuid, |_| {
            self.conn().execute(
                "UPDATE sync_host SET requested_id = ?2, requested_name = ?3, \
                     requested_wait = ?4 WHERE uuid = ?1",
                params![uuid, req.by.id, req.by.name, req.wait_for_turn],
            )?;
            Ok(())
        })
    }

    /// Withdraw `by`'s own request, if it is still the pending one.
    pub fn cancel_pickup(&self, uuid: &str, by: &str) -> Result<()> {
        self.conn().execute(
            "UPDATE sync_host SET requested_id = NULL, requested_name = NULL, \
                 requested_wait = 0 WHERE uuid = ?1 AND requested_id = ?2",
            [uuid, by],
        )?;
        Ok(())
    }

    /// Make `by` the active machine if the workspace was released. With
    /// `take_over`, also when it is still held, provided the epoch is the one
    /// given: the user agreed to take over from the owner they were shown, not
    /// from whoever has claimed it since. Claiming again while already active
    /// changes nothing, so a pickup that failed half way can be repeated.
    pub fn claim_sync(
        &self,
        uuid: &str,
        by: &Machine,
        take_over: Option<i64>,
    ) -> Result<ClaimOutcome> {
        self.with_hosted(uuid, |row| {
            match &row.active {
                Some(m) if m.id == by.id => return Ok(ClaimOutcome::Claimed(row.epoch)),
                Some(m) if take_over != Some(row.epoch) => {
                    return Ok(ClaimOutcome::Held(m.clone()));
                }
                _ => {}
            }
            if row.last.is_none() {
                return Err(Error::UserInput(
                    "that workspace has never finished a sync, so there is nothing to pick up"
                        .into(),
                ));
            }
            self.conn().execute(
                "UPDATE sync_host SET epoch = epoch + 1, active_id = ?2, active_name = ?3, \
                     requested_id = NULL, requested_name = NULL, requested_wait = 0 \
                 WHERE uuid = ?1",
                params![uuid, by.id, by.name],
            )?;
            Ok(ClaimOutcome::Claimed(row.epoch + 1))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(id: &str) -> Machine {
        Machine {
            id: id.into(),
            name: format!("{id}-name"),
        }
    }

    fn snap(s: &str) -> Snapshot {
        Snapshot {
            head: format!("h{s}"),
            work: format!("w{s}"),
        }
    }

    fn commit(s: &Store, from: &str, epoch: i64, n: &str, release: bool) -> CommitOutcome {
        let new = NewSync {
            slug: "slug",
            snapshot: &snap(n),
            bundle: n,
        };
        s.commit_sync("u", from, epoch, &new, release).unwrap()
    }

    fn hosted() -> Store {
        let s = Store::open_in_memory().unwrap();
        s.host_sync("u", "o", "slug", &m("a")).unwrap();
        s
    }

    #[test]
    fn uuids_are_valid_and_differ() {
        let (a, b) = (new_uuid(), new_uuid());
        assert!(is_uuid(&a) && is_uuid(&b) && a != b);
        for bad in [
            "",
            "../../x",
            &a[1..],
            &a.replace('-', "/"),
            &a.to_uppercase(),
        ] {
            assert!(!is_uuid(bad), "{bad}");
        }
    }

    #[test]
    fn the_machine_id_is_created_once() {
        let s = Store::open_in_memory().unwrap();
        let id = s.machine_id().unwrap();
        assert!(is_uuid(&id));
        assert_eq!(s.machine_id().unwrap(), id);
    }

    #[test]
    fn ownership_passes_by_release_and_claim() {
        let s = hosted();
        assert_eq!(commit(&s, "a", 1, "1", false), CommitOutcome::Accepted);
        assert_eq!(
            s.claim_sync("u", &m("b"), None).unwrap(),
            ClaimOutcome::Held(m("a"))
        );
        let req = PickupRequest {
            by: m("b"),
            wait_for_turn: true,
        };
        s.request_pickup("u", &req).unwrap();
        assert_eq!(s.hosted_sync("u").unwrap().unwrap().request, Some(req));
        assert_eq!(commit(&s, "a", 1, "2", true), CommitOutcome::Accepted);
        assert_eq!(
            s.claim_sync("u", &m("b"), None).unwrap(),
            ClaimOutcome::Claimed(2)
        );
        // Repeating it is harmless; a third machine is too late.
        assert_eq!(
            s.claim_sync("u", &m("b"), None).unwrap(),
            ClaimOutcome::Claimed(2)
        );
        assert_eq!(
            s.claim_sync("u", &m("c"), None).unwrap(),
            ClaimOutcome::Held(m("b"))
        );
        let row = s.hosted_sync("u").unwrap().unwrap();
        assert_eq!((row.active, row.request), (Some(m("b")), None));
        assert_eq!(row.last.unwrap().snapshot, snap("2"));
    }

    #[test]
    fn a_machine_that_was_taken_over_from_is_stale() {
        let s = hosted();
        commit(&s, "a", 1, "1", false);
        assert_eq!(
            s.claim_sync("u", &m("b"), Some(1)).unwrap(),
            ClaimOutcome::Claimed(2)
        );
        assert_eq!(commit(&s, "a", 1, "late", false), CommitOutcome::Stale);
        assert_eq!(commit(&s, "a", 2, "late", false), CommitOutcome::Stale);
        // Also after the workspace came back to it: epoch 1 is long gone.
        commit(&s, "b", 2, "2", true);
        assert_eq!(
            s.claim_sync("u", &m("a"), None).unwrap(),
            ClaimOutcome::Claimed(3)
        );
        assert_eq!(commit(&s, "a", 1, "late", false), CommitOutcome::Stale);
        assert_eq!(
            s.hosted_sync("u").unwrap().unwrap().last.unwrap().snapshot,
            snap("2")
        );
    }

    #[test]
    fn only_the_first_of_two_take_overs_wins() {
        let s = hosted();
        commit(&s, "a", 1, "1", false);
        // Both were shown `a` at epoch 1.
        let first = s.claim_sync("u", &m("b"), Some(1)).unwrap();
        assert_eq!(first, ClaimOutcome::Claimed(2));
        let second = s.claim_sync("u", &m("c"), Some(1)).unwrap();
        assert_eq!(second, ClaimOutcome::Held(m("b")));
    }

    #[test]
    fn there_is_nothing_to_claim_before_the_first_sync() {
        assert!(hosted().claim_sync("u", &m("b"), Some(1)).is_err());
        assert!(hosted().claim_sync("other", &m("b"), Some(1)).is_err());
    }

    #[test]
    fn only_the_requester_can_cancel() {
        let s = hosted();
        let req = PickupRequest {
            by: m("b"),
            wait_for_turn: false,
        };
        s.request_pickup("u", &req).unwrap();
        s.cancel_pickup("u", "c").unwrap();
        assert_eq!(s.hosted_sync("u").unwrap().unwrap().request, Some(req));
        s.cancel_pickup("u", "b").unwrap();
        assert_eq!(s.hosted_sync("u").unwrap().unwrap().request, None);
    }

    #[test]
    fn this_machines_side_round_trips_and_goes_with_the_workspace() {
        let s = Store::open_in_memory().unwrap();
        let mut sync = WorkspaceSync {
            workspace_id: WorkspaceId(7),
            uuid: "u".into(),
            host: Some("other".into()),
            epoch: 3,
            active: true,
            left: None,
        };
        s.put_workspace_sync(&sync).unwrap();
        sync.active = false;
        sync.left = Some(snap("1"));
        s.put_workspace_sync(&sync).unwrap();
        assert_eq!(
            s.workspace_sync(WorkspaceId(7)).unwrap(),
            Some(sync.clone())
        );
        assert_eq!(s.workspace_syncs().unwrap(), vec![sync]);
        s.delete_workspace(WorkspaceId(7)).unwrap();
        assert_eq!(s.workspace_syncs().unwrap(), vec![]);
    }

    #[test]
    fn the_migration_adds_the_tables_to_a_v37_store() {
        let s = Store::open_in_memory().unwrap();
        s.conn()
            .execute_batch("DROP TABLE sync_host; DROP TABLE workspace_sync;")
            .unwrap();
        s.remigrate_from(37).unwrap();
        s.remigrate_from(37).unwrap();
        assert!(s.hosted_syncs().unwrap().is_empty());
        assert!(s.workspace_syncs().unwrap().is_empty());
    }

    #[test]
    fn sync_include_round_trips_per_repo() {
        let s = Store::open_in_memory().unwrap();
        let id = s.add_repo(std::path::Path::new("/tmp/r"), "r", "").unwrap();
        assert!(s.repo_sync_include(id).unwrap().is_empty());
        let paths = vec![".env".to_string(), "my conf/local".to_string()];
        s.set_repo_sync_include(id, &paths).unwrap();
        assert_eq!(s.repo_sync_include(id).unwrap(), paths);
        s.set_repo_sync_include(id, &[]).unwrap();
        assert!(s.repo_sync_include(id).unwrap().is_empty());
    }

    fn link(uuid: &str) -> WorkspaceSync {
        WorkspaceSync {
            workspace_id: WorkspaceId(7),
            uuid: uuid.into(),
            host: None,
            epoch: 1,
            active: true,
            left: None,
        }
    }

    #[test]
    fn hosting_starts_once_and_both_rows_go_together() {
        let s = Store::open_in_memory().unwrap();
        let start = |uuid, before: Option<&WorkspaceSync>| {
            s.start_hosting(&link(uuid), before, "o", "slug", &m("a"))
        };
        start("u", None).unwrap();
        assert!(start("v", None).is_err(), "both saw no link");
        assert_eq!(s.hosted_syncs().unwrap().len(), 1);
        // Hosting it anew, then failing, brings the earlier link back.
        let before = link("u");
        start("v", Some(&before)).unwrap();
        let id = WorkspaceId(7);
        assert!(s.stop_hosting(id, "v", "a", Some(&before)).unwrap());
        assert_eq!(s.workspace_sync(id).unwrap(), Some(before));
        assert!(s.stop_hosting(id, "u", "a", None).unwrap());
        assert_eq!(s.workspace_sync(id).unwrap(), None);
        assert!(s.hosted_syncs().unwrap().is_empty());
    }

    #[test]
    fn only_the_active_machine_can_end_hosting() {
        let s = hosted();
        s.put_workspace_sync(&link("u")).unwrap();
        let stop = |by| s.stop_hosting(WorkspaceId(7), "u", by, None).unwrap();
        commit(&s, "a", 1, "1", true);
        assert!(!stop("a"), "released");
        s.claim_sync("u", &m("b"), None).unwrap();
        assert!(!stop("a"), "active on b");
        assert!(s.workspace_sync(WorkspaceId(7)).unwrap().is_some());
        assert!(stop("b"));
    }
}
