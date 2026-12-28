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

use crate::data::store::{RepoId, ReportedState, Store, WorkspaceId, now_ms};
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
    /// The state handed over when the workspace last left this machine. Set
    /// just before the host is told, so also after an attempt that failed.
    pub left: Option<Snapshot>,
    /// Being handed over right now: its agents must stop and stay stopped,
    /// in every dashboard. Left behind by one that died doing it, which the
    /// next holder of `sync::lock` notices.
    pub leaving: bool,
    /// Active here because another machine sent it back, and not opened
    /// since: messages for its agents wait rather than start them.
    pub resting: bool,
    /// What the last accepted sync held (`sync::send::Fingerprint`).
    pub sent: Option<String>,
    /// Where work done here after another machine took over is kept
    /// (`sync::handover::Gone::saved`), until it is picked up here again.
    pub diverged: Option<String>,
    /// The workspace's name and branch on the other machines, where they
    /// were taken here and this copy got a numbered one.
    pub alias_slug: Option<String>,
    pub alias_branch: Option<String>,
}

impl WorkspaceSync {
    /// A link to a workspace that was just turned on or claimed here.
    pub fn active(id: WorkspaceId, uuid: String, host: Option<String>, epoch: i64) -> Self {
        Self {
            workspace_id: id,
            uuid,
            host,
            epoch,
            active: true,
            left: None,
            leaving: false,
            resting: false,
            sent: None,
            diverged: None,
            alias_slug: None,
            alias_branch: None,
        }
    }

    /// Whether agents may run here.
    pub fn usable(&self) -> bool {
        self.active && !self.leaving
    }
}

/// A machine asking to pick the workspace up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickupRequest {
    pub by: Machine,
    /// Hand over when the agent's turn ends rather than at once.
    pub wait_for_turn: bool,
}

/// A dashboard on the active machine, telling the host that it is there. Only
/// a running one can answer a pickup request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Presence {
    /// Id of the machine.
    pub machine: String,
    /// What the workspace's agents reported last.
    pub agent: Option<ReportedState>,
}

/// When the host last heard from the active machine's dashboard, and what
/// the agents there were doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    /// Epoch ms on the host.
    pub at: i64,
    pub agent: Option<ReportedState>,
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
    /// Released for this machine to pick up again by itself
    /// (`Release::ToHost`), and that isn't finished: neither has another
    /// machine claimed it.
    pub returned: bool,
    pub last: Option<LastSync>,
    pub request: Option<PickupRequest>,
    /// Epoch ms. The row stays behind so that other machines can tell that
    /// their copy is of an archived workspace.
    pub archived_at: Option<i64>,
    /// `None` until the active machine's dashboard first asks for requests.
    pub seen: Option<Seen>,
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

/// Whether a sync's sender gives the workspace up with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release {
    No,
    /// To whichever machine claims it: one has asked for it.
    ToAny,
    /// Back to the host, which picks it up unasked.
    ToHost,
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
     bundle, synced_at, requested_id, requested_name, requested_wait, archived_at, \
     seen_at, agent_state, returned FROM sync_host";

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
    let agent: Option<String> = r.get(15)?;
    Ok(HostedSync {
        uuid: r.get(0)?,
        origin: r.get(1)?,
        slug: r.get(2)?,
        epoch: r.get(3)?,
        active: machine(r.get(4)?, r.get(5)?),
        returned: r.get(16)?,
        last,
        request: machine(r.get(10)?, r.get(11)?).map(|by| PickupRequest { by, wait_for_turn }),
        archived_at: r.get(13)?,
        seen: r.get::<_, Option<i64>>(14)?.map(|at| Seen {
            at,
            agent: agent.as_deref().and_then(ReportedState::from_stored),
        }),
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
        leaving: r.get(7)?,
        sent: r.get(8)?,
        diverged: r.get(9)?,
        alias_slug: r.get(10)?,
        alias_branch: r.get(11)?,
        resting: r.get(12)?,
    })
}

const SYNC: &str = "SELECT workspace_id, uuid, host, epoch, active, left_head, left_work, \
     leaving, sent, diverged, alias_slug, alias_branch, resting FROM workspace_sync";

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
                 (workspace_id, uuid, host, epoch, active, left_head, left_work, \
                  leaving, sent, diverged, alias_slug, alias_branch, resting) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                s.workspace_id.0,
                s.uuid,
                s.host,
                s.epoch,
                s.active,
                s.left.as_ref().map(|l| &l.head),
                s.left.as_ref().map(|l| &l.work),
                s.leaving,
                s.sent,
                s.diverged,
                s.alias_slug,
                s.alias_branch,
                s.resting,
            ],
        )?;
        Ok(())
    }

    fn set_sync(&self, id: WorkspaceId, column: &str, value: &dyn rusqlite::ToSql) -> Result<()> {
        self.conn().execute(
            &format!("UPDATE workspace_sync SET {column} = ?2 WHERE workspace_id = ?1"),
            params![id.0, value],
        )?;
        Ok(())
    }

    pub fn set_sync_leaving(&self, id: WorkspaceId, leaving: bool) -> Result<()> {
        self.set_sync(id, "leaving", &leaving)
    }

    pub fn set_sync_resting(&self, id: WorkspaceId, resting: bool) -> Result<()> {
        self.set_sync(id, "resting", &resting)
    }

    pub fn set_sync_epoch(&self, id: WorkspaceId, epoch: i64) -> Result<()> {
        self.set_sync(id, "epoch", &epoch)
    }

    pub fn set_sync_sent(&self, id: WorkspaceId, sent: &str) -> Result<()> {
        self.set_sync(id, "sent", &sent)
    }

    pub fn set_sync_left(&self, id: WorkspaceId, left: &Snapshot) -> Result<()> {
        self.conn().execute(
            "UPDATE workspace_sync SET left_head = ?2, left_work = ?3 WHERE workspace_id = ?1",
            params![id.0, left.head, left.work],
        )?;
        Ok(())
    }

    /// Record that the workspace is no longer active here, with `sync` as
    /// its new link. The queued messages `moved` went with it, so they must
    /// not reach an agent here as well, and no agent is at work anymore.
    pub fn leave_workspace(&self, sync: &WorkspaceSync, moved: &[i64]) -> Result<()> {
        let sync = WorkspaceSync {
            active: false,
            leaving: false,
            resting: false,
            ..sync.clone()
        };
        let tx = Transaction::new_unchecked(self.conn(), TransactionBehavior::Immediate)?;
        self.put_workspace_sync(&sync)?;
        for id in moved {
            self.mark_dropped(*id, "moved to another machine with the workspace")?;
        }
        for table in ["agent_status", "workspace_status"] {
            self.conn().execute(
                &format!("DELETE FROM {table} WHERE workspace_id = ?1"),
                [sync.workspace_id.0],
            )?;
        }
        tx.commit()?;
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

    /// Mark `uuid`, active on `owner`, as archived: nobody can sync it or
    /// pick it up anymore. `false`, changing nothing, when it is active
    /// elsewhere or between two machines. Marking it again is fine.
    pub fn archive_hosted(&self, uuid: &str, owner: &str) -> Result<bool> {
        Ok(self.conn().execute(
            "UPDATE sync_host SET archived_at = COALESCE(archived_at, ?3) \
             WHERE uuid = ?1 AND active_id = ?2",
            params![uuid, owner, now_ms()],
        )? > 0)
    }

    /// Undo `archive_hosted`, for an archive that failed.
    pub fn unarchive_hosted(&self, uuid: &str) -> Result<()> {
        self.conn().execute(
            "UPDATE sync_host SET archived_at = NULL WHERE uuid = ?1",
            [uuid],
        )?;
        Ok(())
    }

    /// Forget the last sync of an archived workspace, whose refs and bundle
    /// are about to go.
    pub fn clear_archived_sync(&self, uuid: &str) -> Result<()> {
        self.conn().execute(
            "UPDATE sync_host SET head = NULL, work = NULL, bundle = NULL, \
                 requested_id = NULL, requested_name = NULL, requested_wait = 0 \
             WHERE uuid = ?1 AND archived_at IS NOT NULL",
            [uuid],
        )?;
        Ok(())
    }

    /// Run `f` on the current row in one immediate transaction, so that two
    /// machines asking at once are answered one after the other.
    fn with_hosted<T>(&self, uuid: &str, f: impl FnOnce(&HostedSync) -> Result<T>) -> Result<T> {
        let tx = Transaction::new_unchecked(self.conn(), TransactionBehavior::Immediate)?;
        let row = self
            .hosted_sync(uuid)?
            .ok_or_else(|| Error::UserInput("this machine doesn't host that workspace".into()))?;
        if row.archived_at.is_some() {
            return Err(Error::UserInput("that workspace was archived".into()));
        }
        let out = f(&row)?;
        tx.commit()?;
        Ok(out)
    }

    /// Record a finished sync from `from`, and give up ownership if `release`
    /// says so.
    pub fn commit_sync(
        &self,
        uuid: &str,
        from: &str,
        epoch: i64,
        new: &NewSync<'_>,
        release: Release,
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
            if release != Release::No {
                self.conn().execute(
                    "UPDATE sync_host SET active_id = NULL, active_name = NULL, \
                         seen_at = NULL, agent_state = NULL, returned = ?2 WHERE uuid = ?1",
                    params![uuid, release == Release::ToHost],
                )?;
            }
            Ok(CommitOutcome::Accepted)
        })
    }

    /// Leave a workspace that was sent back for anyone to pick up, also when
    /// `me`, the host, had claimed it already but not restored it.
    pub fn leave_returned(&self, uuid: &str, me: &str) -> Result<()> {
        self.conn().execute(
            "UPDATE sync_host SET returned = 0, \
                 active_name = CASE WHEN active_id = ?2 THEN NULL ELSE active_name END, \
                 active_id = CASE WHEN active_id = ?2 THEN NULL ELSE active_id END \
             WHERE uuid = ?1 AND returned",
            [uuid, me],
        )?;
        Ok(())
    }

    /// The workspace that was sent back is here now.
    pub fn clear_returned(&self, uuid: &str) -> Result<()> {
        self.conn()
            .execute("UPDATE sync_host SET returned = 0 WHERE uuid = ?1", [uuid])?;
        Ok(())
    }

    /// Note that a dashboard on the active machine was just heard from.
    /// Nothing happens for a machine that isn't active.
    pub fn saw_active(&self, uuid: &str, who: &Presence) -> Result<()> {
        self.conn().execute(
            "UPDATE sync_host SET seen_at = ?3, agent_state = ?4 \
             WHERE uuid = ?1 AND active_id = ?2 AND archived_at IS NULL",
            params![uuid, who.machine, now_ms(), who.agent.map(|a| a.as_str())],
        )?;
        Ok(())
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
    /// changes nothing, so a pickup that failed half way can be repeated. For
    /// the same reason a workspace that was sent back stays `returned` when
    /// this machine, its host, claims it: `clear_returned` ends that.
    pub fn claim_sync(
        &self,
        uuid: &str,
        by: &Machine,
        take_over: Option<i64>,
    ) -> Result<ClaimOutcome> {
        self.claim_if(uuid, by, take_over, |_| Ok(()))
    }

    /// `claim_sync` for `me`, the host, if the workspace is still the one
    /// that was sent back at `epoch`. An error if it isn't.
    pub fn claim_returned(&self, uuid: &str, me: &Machine, epoch: i64) -> Result<ClaimOutcome> {
        self.claim_if(uuid, me, None, |row| {
            if row.returned && row.epoch == epoch {
                return Ok(());
            }
            Err(Error::UserInput(
                "another machine picked the workspace up first".into(),
            ))
        })
    }

    fn claim_if(
        &self,
        uuid: &str,
        by: &Machine,
        take_over: Option<i64>,
        check: impl FnOnce(&HostedSync) -> Result<()>,
    ) -> Result<ClaimOutcome> {
        let home = self.machine_id()? == by.id;
        self.with_hosted(uuid, |row| {
            check(row)?;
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
                     requested_id = NULL, requested_name = NULL, requested_wait = 0, \
                     seen_at = NULL, agent_state = NULL, returned = returned AND ?4 \
                 WHERE uuid = ?1",
                params![uuid, by.id, by.name, home],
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
        let release = if release { Release::ToAny } else { Release::No };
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
    fn only_the_active_machine_is_seen_and_only_while_active() {
        let s = hosted();
        let seen = || s.hosted_sync("u").unwrap().unwrap().seen;
        let who = |machine: &str| Presence {
            machine: machine.into(),
            agent: Some(ReportedState::Working),
        };
        assert_eq!(seen(), None);
        s.saw_active("u", &who("b")).unwrap();
        assert_eq!(seen(), None, "b isn't active");
        s.saw_active("u", &who("a")).unwrap();
        assert_eq!(seen().unwrap().agent, Some(ReportedState::Working));
        commit(&s, "a", 1, "1", false);
        assert!(seen().is_some());
        s.claim_sync("u", &m("b"), Some(1)).unwrap();
        assert_eq!(seen(), None, "taken over");
        s.saw_active("u", &who("b")).unwrap();
        commit(&s, "b", 2, "2", true);
        assert_eq!(seen(), None, "released");
    }

    #[test]
    fn a_host_can_tell_what_was_sent_back_until_it_has_it() {
        let s = hosted();
        let home = Machine {
            id: s.machine_id().unwrap(),
            name: "home".into(),
        };
        let returned = || s.hosted_sync("u").unwrap().unwrap().returned;
        let send_back = |from, epoch| {
            let new = NewSync {
                slug: "slug",
                snapshot: &snap("1"),
                bundle: "1",
            };
            let done = s.commit_sync("u", from, epoch, &new, Release::ToHost);
            assert_eq!(done.unwrap(), CommitOutcome::Accepted);
            assert!(returned());
        };
        send_back("a", 1);
        s.claim_sync("u", &m("b"), None).unwrap();
        assert!(!returned(), "b was faster");
        send_back("b", 2);
        // b claims it again and releases it for a machine that asked.
        s.claim_sync("u", &m("b"), None).unwrap();
        commit(&s, "b", 3, "2", true);
        assert!(s.claim_returned("u", &home, 2).is_err(), "not the host's");
        s.claim_sync("u", &m("b"), None).unwrap();
        send_back("b", 4);
        assert!(s.claim_returned("u", &home, 2).is_err(), "an earlier one");
        let claimed = ClaimOutcome::Claimed(5);
        assert_eq!(s.claim_returned("u", &home, 4).unwrap(), claimed);
        assert!(returned(), "claimed, but not restored yet");
        assert_eq!(s.claim_returned("u", &home, 5).unwrap(), claimed, "again");
        s.leave_returned("u", &home.id).unwrap();
        let row = s.hosted_sync("u").unwrap().unwrap();
        assert_eq!((row.active, row.returned), (None, false));
        s.claim_sync("u", &m("b"), None).unwrap();
        s.leave_returned("u", &home.id).unwrap();
        assert!(s.hosted_sync("u").unwrap().unwrap().active.is_some());
        send_back("b", 6);
        s.claim_returned("u", &home, 6).unwrap();
        s.clear_returned("u").unwrap();
        assert!(!returned());
        commit(&s, &home.id, 7, "2", true);
        assert!(!returned(), "released for a machine that asked");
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
        let mut sync = WorkspaceSync::active(WorkspaceId(7), "u".into(), Some("other".into()), 3);
        s.put_workspace_sync(&sync).unwrap();
        sync.active = false;
        sync.left = Some(snap("1"));
        sync.leaving = true;
        sync.resting = true;
        sync.sent = Some("s".into());
        sync.diverged = Some("d".into());
        sync.alias_slug = Some("as".into());
        sync.alias_branch = Some("ab".into());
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
        WorkspaceSync::active(WorkspaceId(7), uuid.into(), None, 1)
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

    #[test]
    fn an_archived_workspace_stays_known_but_unclaimable() {
        let s = hosted();
        commit(&s, "a", 1, "1", false);
        assert!(!s.archive_hosted("u", "b").unwrap(), "active on a");
        assert!(s.archive_hosted("u", "a").unwrap());
        assert!(s.archive_hosted("u", "a").unwrap(), "again after a crash");
        for over in [None, Some(1)] {
            assert!(s.claim_sync("u", &m("b"), over).is_err());
        }
        s.unarchive_hosted("u").unwrap();
        assert_eq!(commit(&s, "a", 1, "2", true), CommitOutcome::Accepted);
        assert!(!s.archive_hosted("u", "a").unwrap(), "released");
        s.claim_sync("u", &m("a"), None).unwrap();
        assert!(s.archive_hosted("u", "a").unwrap());
        s.clear_archived_sync("u").unwrap();
        let row = s.hosted_sync("u").unwrap().unwrap();
        assert!(row.archived_at.is_some() && row.last.is_none());
    }
}
