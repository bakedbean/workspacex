use crate::error::Result;
use crate::pty::session::AgentKind;
use rusqlite::{Connection, OptionalExtension};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RepoId(pub i64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct WorkspaceId(pub i64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct AgentInstanceId(pub i64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceState {
    Pending,
    Ready,
    Failed,
    Orphaned,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupStatus {
    NotRun,
    Skipped,
    Ok,
    Failed,
    Cancelled,
    /// The setup script is running right now, in THIS process. Persisted
    /// only so a crashed process leaves evidence for `sweep_stale_running`
    /// to resolve at the next startup — it is never the source for a
    /// dashboard badge, because it cannot distinguish live work from the
    /// remains of a killed process. `App::in_flight` is that source.
    Running,
}

/// The agent-facing status vocabulary. Distinct from the six *display*
/// `Status` states: an agent never reports itself idle or stalled — those
/// stay wsx-inferred.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportedState {
    Working,
    Waiting,
    Blocked,
    Done,
    /// Hook-inferred: the agent's turn ended but background work (subagents,
    /// shell tasks, workflows) is still in flight, so the session is parked and
    /// will auto-resume — it is *not* done. Never settable via `wsx status set`
    /// (it is absent from `parse`, the agent-facing vocabulary); only the Claude
    /// `Stop` hook emits it, from a non-empty `background_tasks` payload. It
    /// round-trips through storage via `from_stored`.
    Busy,
}

impl ReportedState {
    pub fn as_str(self) -> &'static str {
        match self {
            ReportedState::Working => "working",
            ReportedState::Waiting => "waiting",
            ReportedState::Blocked => "blocked",
            ReportedState::Done => "done",
            ReportedState::Busy => "busy",
        }
    }

    /// Parse the *agent-facing* vocabulary (what `wsx status set` accepts).
    /// Deliberately excludes the internal `busy` state — agents cannot push it.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "working" => Some(ReportedState::Working),
            "waiting" => Some(ReportedState::Waiting),
            "blocked" => Some(ReportedState::Blocked),
            "done" => Some(ReportedState::Done),
            _ => None,
        }
    }

    /// Parse a state read back from storage. Superset of `parse` that also
    /// accepts the internal `busy` token so a hook-emitted `Busy` round-trips.
    pub fn from_stored(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "busy" => Some(ReportedState::Busy),
            other => Self::parse(other),
        }
    }
}

/// A row from the `workspace_status` table: the last status an agent pushed.
#[derive(Debug, Clone)]
pub struct ReportedStatus {
    pub state: ReportedState,
    pub message: Option<String>,
    pub source: String,
    pub reported_at: i64,
}

/// A row from the `workspace_recap` table: the goal / state / next digest a
/// workspace's agent maintains via `wsx recap set`. The `*_short` fields are
/// agent-authored keyword distillations rendered by the dashboard row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceRecap {
    pub goal: Option<String>,
    pub state: Option<String>,
    pub next: Option<String>,
    pub goal_short: Option<String>,
    pub state_short: Option<String>,
    pub next_short: Option<String>,
    pub updated_at: i64,
}

#[derive(Debug, Clone)]
pub struct Repo {
    pub id: RepoId,
    pub name: String,
    pub path: PathBuf,
    pub branch_prefix: String,
    pub custom_instructions: Option<String>,
    pub setup_script: Option<String>,
    pub archive_script: Option<String>,
    pub pinned_commands: Option<String>,
    pub related_repos: Option<String>,
    pub base_branch: Option<String>,
    pub detail_bar_config: Option<String>,
    /// The detail bar's dragged height, used while this repo has its own
    /// layout; `None` sizes it automatically.
    pub detail_bar_height: Option<u16>,
    /// The detail bar's dragged column widths (`a,b;c,d`, as the global
    /// `detail_bar_widths` setting), used while this repo has its own
    /// layout; `None` splits each row evenly.
    pub detail_bar_widths: Option<String>,
    /// The repo header's own detail bar layout (JSON shaped like
    /// `detail_bar_config`). Separate from the workspace bar; `None`
    /// means the repo header shows no bar.
    pub repo_bar_config: Option<String>,
    /// The repo header bar's dragged height; `None` sizes it automatically.
    pub repo_bar_height: Option<u16>,
    /// The repo header bar's dragged column widths (`a,b;c,d`); `None`
    /// splits each row evenly.
    pub repo_bar_widths: Option<String>,
    /// Dashboard hide rules, parsed from the `hide_rules` column.
    pub hide_rules: crate::data::hide_rules::HideRules,
    pub created_at: i64,
    pub sort_order: i64,
}

#[derive(Debug, Clone)]
pub struct Workspace {
    pub id: WorkspaceId,
    pub repo_id: RepoId,
    pub name: String,
    pub branch: String,
    pub worktree_path: PathBuf,
    pub state: WorkspaceState,
    pub setup_status: SetupStatus,
    pub created_at: i64,
    pub yolo: bool,
    pub agent: AgentKind,
    pub shared: bool,
    /// Custom xterm-256 palette index for this workspace's name on the
    /// dashboard row. `None` = the theme's default styling.
    pub name_color: Option<u8>,
    /// Sorted; names satisfy `data::tags::normalize_tag`.
    pub tags: Vec<std::sync::Arc<str>>,
}

#[derive(Debug, Clone)]
pub struct NewWorkspace<'a> {
    pub repo_id: RepoId,
    pub name: &'a str,
    pub branch: &'a str,
    pub worktree_path: &'a Path,
    pub yolo: bool,
    pub agent: AgentKind,
    pub shared: bool,
}

pub struct Store {
    conn: Connection,
    /// Memoized `settings` rows — see `crate::data::settings`. Kept here so no
    /// caller can bypass it. `RwLock` rather than `RefCell` so `Store` stays
    /// `Sync`; reads are uncontended and cost orders of magnitude less than the
    /// SQLite round trip they replace.
    pub(crate) settings_cache: std::sync::RwLock<HashMap<String, Option<String>>>,
}

impl Store {
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let store = Self {
            conn,
            settings_cache: std::sync::RwLock::new(HashMap::new()),
        };
        store.migrate()?;
        Ok(store)
    }

    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        // The usual pairing with WAL: commits stop waiting on fsync (only
        // checkpoints sync), so a slow disk no longer stretches every write
        // lock. The database stays consistent through any crash, and a crash
        // of wsx itself loses nothing; an OS crash or power loss can roll
        // back every commit since the last checkpoint. This is state wsx
        // rebuilds or agents re-report, not data worth an fsync per write.
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        // Writers (the TUI and a sibling `wsx status` CLI process) contend for
        // the single WAL writer slot; wait up to 3s rather than erroring out
        // immediately with SQLITE_BUSY.
        conn.busy_timeout(BUSY_TIMEOUT)?;
        let store = Self {
            conn,
            settings_cache: std::sync::RwLock::new(HashMap::new()),
        };
        store.migrate()?;
        Ok(store)
    }

    pub fn insert_workspace(&self, w: &NewWorkspace) -> Result<WorkspaceId> {
        let now = now_ms();
        let agent_str = w.agent.store_value();
        self.conn.execute(
            "INSERT INTO workspaces (repo_id, name, branch, worktree_path, state, setup_status, created_at, yolo, agent, shared)
             VALUES (?1, ?2, ?3, ?4, 'Pending', 'NotRun', ?5, ?6, ?7, ?8)",
            rusqlite::params![w.repo_id.0, w.name, w.branch, w.worktree_path.to_string_lossy(), now, w.yolo as i64, agent_str, w.shared as i64],
        )?;
        Ok(WorkspaceId(self.conn.last_insert_rowid()))
    }

    pub fn delete_workspace(&self, id: WorkspaceId) -> Result<()> {
        // `workspace_agents.workspace_id` references `workspaces(id)` WITHOUT
        // `ON DELETE CASCADE`, so clear any agent-instance rows first or the
        // foreign-key constraint would block the delete. (Now that sessions are
        // keyed by primary instance, attached workspaces always have a row.)
        //
        // Manual cascade: agent_messages.target_agent_id → workspace_agents → workspaces
        self.conn
            .execute("DELETE FROM agent_messages WHERE workspace_id = ?1", [id.0])?;
        self.conn
            .execute("DELETE FROM agent_status WHERE workspace_id = ?1", [id.0])?;
        self.conn
            .execute("DELETE FROM share_requests WHERE workspace_id = ?1", [id.0])?;
        self.conn
            .execute("DELETE FROM workspace_sync WHERE workspace_id = ?1", [id.0])?;
        self.conn.execute(
            "DELETE FROM workspace_agents WHERE workspace_id = ?1",
            [id.0],
        )?;
        // Series parts outlive the workspace: freeze its last-known PR first.
        self.conn.execute(
            "UPDATE series_parts SET archived_at = ?2, \
               pr_number = COALESCE((SELECT pr_number FROM scm_cache WHERE workspace_id = ?1), pr_number), \
               pr_lifecycle = COALESCE((SELECT pr_lifecycle FROM scm_cache WHERE workspace_id = ?1), pr_lifecycle) \
             WHERE workspace_id = ?1",
            rusqlite::params![id.0, crate::util::time::now_ms() / 1000],
        )?;
        self.conn
            .execute("DELETE FROM scm_cache WHERE workspace_id = ?1", [id.0])?;
        self.conn
            .execute("DELETE FROM workspaces WHERE id = ?1", [id.0])?;
        Ok(())
    }

    pub fn rename_workspace(&self, id: WorkspaceId, name: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE workspaces SET name = ?1 WHERE id = ?2",
            rusqlite::params![name, id.0],
        )?;
        self.conn.execute(
            "UPDATE series_parts SET slug = ?1 WHERE workspace_id = ?2",
            rusqlite::params![name, id.0],
        )?;
        Ok(())
    }

    pub fn set_workspace_branch(&self, id: WorkspaceId, branch: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE workspaces SET branch = ?1 WHERE id = ?2",
            rusqlite::params![branch, id.0],
        )?;
        self.conn.execute(
            "UPDATE series_parts SET branch = ?1 WHERE workspace_id = ?2",
            rusqlite::params![branch, id.0],
        )?;
        Ok(())
    }

    pub fn set_workspace_agent(
        &self,
        id: WorkspaceId,
        agent: crate::pty::session::AgentKind,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE workspaces SET agent = ?1 WHERE id = ?2",
            rusqlite::params![agent.store_value(), id.0],
        )?;
        // Keep the primary workspace_agents row in sync (the spec's single-writer
        // invariant: workspaces.agent is a denormalized mirror of the primary
        // instance's kind). Compute a collision-free ordinal for the new kind:
        // the next free ordinal among existing rows of that kind (the primary
        // currently holds its OLD kind, so it isn't counted) — which is 1 for the
        // common single-agent replace, or MAX+1 if added instances of the new
        // kind already exist.
        let next_ordinal: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(ordinal), 0) + 1 FROM workspace_agents
             WHERE workspace_id = ?1 AND agent = ?2",
            rusqlite::params![id.0, agent.store_value()],
            |r| r.get(0),
        )?;
        // A session identity belongs to one harness: a Claude session id means
        // nothing to Codex, and a Hermes primary would otherwise carry a
        // "recorded but missing" id forever. Clear it with the kind change.
        self.conn.execute(
            "UPDATE workspace_agents SET agent = ?1, ordinal = ?2, agent_session_id = NULL
             WHERE workspace_id = ?3 AND is_primary = 1",
            rusqlite::params![agent.store_value(), next_ordinal, id.0],
        )?;
        Ok(())
    }

    pub fn set_workspace_shared(&self, id: WorkspaceId, shared: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE workspaces SET shared = ?1 WHERE id = ?2",
            rusqlite::params![shared as i64, id.0],
        )?;
        Ok(())
    }

    /// Set (or clear, with `None`) the workspace's custom dashboard name color.
    pub fn set_workspace_name_color(&self, id: WorkspaceId, color: Option<u8>) -> Result<()> {
        self.conn.execute(
            "UPDATE workspaces SET name_color = ?1 WHERE id = ?2",
            rusqlite::params![color.map(i64::from), id.0],
        )?;
        Ok(())
    }

    pub fn add_workspace_tag(&self, id: WorkspaceId, tag: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO workspace_tags (workspace_id, tag) VALUES (?1, ?2)",
            rusqlite::params![id.0, tag],
        )?;
        self.forget_pr_if_review_changed(id, tag)
    }

    /// The `review` tag decides which PR a workspace is about, so after a
    /// change to it the cached PR may be the wrong one.
    fn forget_pr_if_review_changed(&self, id: WorkspaceId, tag: &str) -> Result<()> {
        if tag == crate::data::tags::REVIEW_TAG && self.conn.changes() > 0 {
            self.clear_scm_pr(id)?;
        }
        Ok(())
    }

    pub fn remove_workspace_tag(&self, id: WorkspaceId, tag: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM workspace_tags WHERE workspace_id = ?1 AND tag = ?2",
            rusqlite::params![id.0, tag],
        )?;
        self.forget_pr_if_review_changed(id, tag)
    }

    /// Every tag in use, sorted, with how many workspaces carry it.
    pub fn all_tags(&self) -> Result<Vec<(String, usize)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT tag, count(*) FROM workspace_tags GROUP BY tag ORDER BY tag")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as usize)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn set_workspace_state(&self, id: WorkspaceId, state: WorkspaceState) -> Result<()> {
        self.conn.execute(
            "UPDATE workspaces SET state = ?1 WHERE id = ?2",
            rusqlite::params![state_label(&state), id.0],
        )?;
        Ok(())
    }

    pub fn set_setup_status(&self, id: WorkspaceId, status: SetupStatus) -> Result<()> {
        self.conn.execute(
            "UPDATE workspaces SET setup_status = ?1 WHERE id = ?2",
            rusqlite::params![setup_label(&status), id.0],
        )?;
        Ok(())
    }

    /// Record whether the dashboard sees `id` in progress, for `shared list`
    /// to hide it the way the dashboard does (see `HideSubject::in_progress`).
    pub fn set_workspace_hide_in_progress(&self, id: WorkspaceId, in_progress: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE workspaces SET hide_in_progress = ?1 WHERE id = ?2",
            rusqlite::params![in_progress, id.0],
        )?;
        Ok(())
    }

    /// Forget every recorded `hide_in_progress`, for a dashboard shutting
    /// down: with nobody watching, the snapshot would only go stale.
    pub fn clear_workspace_hide_in_progress(&self) -> Result<()> {
        self.conn.execute(
            "UPDATE workspaces SET hide_in_progress = NULL WHERE hide_in_progress IS NOT NULL",
            [],
        )?;
        Ok(())
    }

    /// Each workspace's last recorded `hide_in_progress`; workspaces the
    /// dashboard never recorded are absent.
    pub fn workspace_hide_in_progress(&self) -> Result<HashMap<WorkspaceId, bool>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, hide_in_progress FROM workspaces WHERE hide_in_progress IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |r| Ok((WorkspaceId(r.get(0)?), r.get::<_, bool>(1)?)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn workspaces(&self, repo_id: RepoId) -> Result<Vec<Workspace>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {WORKSPACE_COLS} FROM workspaces WHERE repo_id = ?1 ORDER BY id"
        ))?;
        let rows = stmt.query_map([repo_id.0], row_to_workspace)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// SQLite's `data_version` counter — increments whenever ANOTHER
    /// connection commits a write to this database. Our own writes through
    /// this connection do not bump it, so polling this is a cheap way for
    /// the TUI to detect external mutations (e.g. `wsx workspace create`
    /// from a sibling CLI process) without thrashing on self-induced changes.
    pub fn data_version(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("PRAGMA data_version", [], |r| r.get(0))?)
    }

    pub fn sweep_stale_pending(&self, older_than: std::time::Duration) -> Result<usize> {
        let cutoff = now_ms() - older_than.as_millis() as i64;
        let n = self.conn.execute(
            "UPDATE workspaces SET state = 'Orphaned'
             WHERE state = 'Pending' AND created_at < ?1",
            [cutoff],
        )?;
        Ok(n)
    }

    /// Resolve setup rows stranded by a crashed process. Unlike
    /// `sweep_stale_pending` this takes no age cutoff: `Running` is written
    /// only by a live in-process task, so any row still carrying it when we
    /// start up belongs to a process that is already gone. Runs once at
    /// startup, before the first draw, so the dashboard never renders a
    /// spinner for work that died.
    pub fn sweep_stale_running(&self) -> Result<usize> {
        let n = self.conn.execute(
            "UPDATE workspaces SET setup_status = 'Cancelled' WHERE setup_status = 'Running'",
            [],
        )?;
        Ok(n)
    }

    /// Fetch a single workspace by its id.
    pub fn workspace_by_id(&self, id: WorkspaceId) -> Result<Option<Workspace>> {
        let r = self
            .conn
            .query_row(
                &format!("SELECT {WORKSPACE_COLS} FROM workspaces WHERE id = ?1"),
                [id.0],
                row_to_workspace,
            )
            .optional()?;
        Ok(r)
    }

    /// All workspaces across every repo (used by `resolve_current_workspace`).
    pub fn all_workspaces(&self) -> Result<Vec<Workspace>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {WORKSPACE_COLS} FROM workspaces ORDER BY id"
        ))?;
        let rows = stmt.query_map([], row_to_workspace)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub(crate) fn conn(&self) -> &rusqlite::Connection {
        &self.conn
    }

    /// Run `f` with the busy wait off, so a write lock another process holds
    /// fails fast with SQLITE_BUSY (see `Error::is_busy`) instead of blocking
    /// for up to `BUSY_TIMEOUT`. For writes on the dashboard's event loop,
    /// where that wait would freeze input; the caller retries later.
    pub(crate) fn without_busy_wait<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        /// Restores the wait on drop, so a panicking `f` can't leave the
        /// connection failing fast for every later caller.
        struct Restore<'a>(&'a Connection, std::time::Duration);
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                if let Err(e) = self.0.busy_timeout(self.1) {
                    tracing::warn!(error = %e, "failed to restore busy_timeout");
                }
            }
        }
        let prev: i64 = self
            .conn
            .pragma_query_value(None, "busy_timeout", |r| r.get(0))?;
        let _restore = Restore(
            &self.conn,
            std::time::Duration::from_millis(prev.max(0) as u64),
        );
        self.conn.busy_timeout(std::time::Duration::ZERO)?;
        f()
    }

    /// Rewind `user_version` to `version` and migrate, re-running every step
    /// past it — as a racing process, or one that crashed before a step's
    /// version bump, would.
    #[cfg(test)]
    pub(crate) fn remigrate_from(&self, version: i64) -> Result<()> {
        self.conn
            .execute(&format!("PRAGMA user_version = {version}"), [])?;
        self.migrate()
    }
}

/// How long an on-disk store waits for another connection's write lock
/// before failing with SQLITE_BUSY.
pub const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// How old a `Pending` row must be before it is taken to belong to a create
/// that died: the cutoff `App::new` passes to `sweep_stale_pending`, and the
/// point where a spawn stops waiting for the row's worktree.
pub const STALE_PENDING_AFTER: std::time::Duration = std::time::Duration::from_secs(300);

pub(crate) fn now_ms() -> i64 {
    crate::util::time::now_ms()
}

/// Column 12 is the comma-joined tag list; tags can't contain commas.
const WORKSPACE_COLS: &str = "id, repo_id, name, branch, worktree_path, state, setup_status, \
     created_at, yolo, agent, shared, name_color, \
     (SELECT group_concat(tag, ',') FROM workspace_tags t WHERE t.workspace_id = workspaces.id)";

fn row_to_workspace(r: &rusqlite::Row) -> rusqlite::Result<Workspace> {
    Ok(Workspace {
        id: WorkspaceId(r.get(0)?),
        repo_id: RepoId(r.get(1)?),
        name: r.get(2)?,
        branch: r.get(3)?,
        worktree_path: PathBuf::from(r.get::<_, String>(4)?),
        state: parse_state(&r.get::<_, String>(5)?),
        setup_status: parse_setup(&r.get::<_, String>(6)?),
        created_at: r.get(7)?,
        yolo: r.get::<_, i64>(8)? != 0,
        agent: AgentKind::from_str_or_default(Some(&r.get::<_, String>(9)?)),
        shared: r.get::<_, i64>(10)? != 0,
        // Stored as INTEGER; anything outside 0..=255 (only reachable via a
        // hand-edited DB) reads back as "no custom color" rather than failing
        // the whole row.
        name_color: r
            .get::<_, Option<i64>>(11)?
            .and_then(|v| u8::try_from(v).ok()),
        tags: {
            let mut v: Vec<std::sync::Arc<str>> = r
                .get::<_, Option<String>>(12)?
                .unwrap_or_default()
                .split(',')
                .filter(|s| !s.is_empty())
                .map(std::sync::Arc::from)
                .collect();
            v.sort();
            v
        },
    })
}

fn state_label(s: &WorkspaceState) -> &'static str {
    match s {
        WorkspaceState::Pending => "Pending",
        WorkspaceState::Ready => "Ready",
        WorkspaceState::Failed => "Failed",
        WorkspaceState::Orphaned => "Orphaned",
    }
}
fn parse_state(s: &str) -> WorkspaceState {
    match s {
        "Pending" => WorkspaceState::Pending,
        "Ready" => WorkspaceState::Ready,
        "Failed" => WorkspaceState::Failed,
        _ => WorkspaceState::Orphaned,
    }
}
fn setup_label(s: &SetupStatus) -> &'static str {
    match s {
        SetupStatus::NotRun => "NotRun",
        SetupStatus::Skipped => "Skipped",
        SetupStatus::Ok => "Ok",
        SetupStatus::Failed => "Failed",
        SetupStatus::Cancelled => "Cancelled",
        SetupStatus::Running => "Running",
    }
}
fn parse_setup(s: &str) -> SetupStatus {
    match s {
        "Ok" => SetupStatus::Ok,
        "Failed" => SetupStatus::Failed,
        "Skipped" => SetupStatus::Skipped,
        "Cancelled" => SetupStatus::Cancelled,
        "Running" => SetupStatus::Running,
        _ => SetupStatus::NotRun,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Layout-test leaf: a workspace paired with a same-numbered instance id.
    /// Layout persistence doesn't validate instance ids, so any id round-trips.
    fn lt(id: WorkspaceId) -> crate::ui::split::AttachTarget {
        crate::ui::split::AttachTarget {
            workspace_id: id,
            instance: AgentInstanceId(id.0),
        }
    }

    #[test]
    fn open_in_memory_runs_migrations_idempotently() {
        let store = Store::open_in_memory().unwrap();
        // Re-running the ladder should not fail.
        store.remigrate_from(1).unwrap();
        // Tables exist by querying their count.
        let count: i64 = store
            .conn
            .query_row("SELECT count(*) FROM repos", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn repo_crud_round_trip() {
        let store = Store::open_in_memory().unwrap();
        let id = store.add_repo(Path::new("/some/repo"), "demo", "").unwrap();
        let repos = store.repos().unwrap();
        assert_eq!(repos.len(), 1);
        assert_eq!(repos[0].id, id);
        assert_eq!(repos[0].name, "demo");
        assert_eq!(repos[0].path, PathBuf::from("/some/repo"));
        assert_eq!(repos[0].branch_prefix, "");

        store.remove_repo(id).unwrap();
        assert!(store.repos().unwrap().is_empty());
    }

    #[test]
    fn add_repo_rejects_duplicate_path() {
        let store = Store::open_in_memory().unwrap();
        store.add_repo(Path::new("/a"), "first", "").unwrap();
        let err = store.add_repo(Path::new("/a"), "second", "");
        assert!(err.is_err());
    }

    #[test]
    fn workspace_lifecycle() {
        let store = Store::open_in_memory().unwrap();
        let repo = store.add_repo(Path::new("/r"), "r", "").unwrap();
        let id = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "fix-bug",
                branch: "wsx/fix-bug",
                worktree_path: Path::new("/wts/fix-bug"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();

        let ws = store.workspaces(repo).unwrap();
        assert_eq!(ws.len(), 1);
        assert_eq!(ws[0].state, WorkspaceState::Pending);
        assert_eq!(ws[0].setup_status, SetupStatus::NotRun);

        store
            .set_workspace_state(id, WorkspaceState::Ready)
            .unwrap();
        store.set_setup_status(id, SetupStatus::Ok).unwrap();

        let ws = store.workspaces(repo).unwrap();
        assert_eq!(ws[0].state, WorkspaceState::Ready);
        assert_eq!(ws[0].setup_status, SetupStatus::Ok);

        store.delete_workspace(id).unwrap();
        assert!(store.workspaces(repo).unwrap().is_empty());
    }

    #[test]
    fn workspace_shared_flag_roundtrips_and_flips() {
        let store = Store::open_in_memory().unwrap();
        let repo = store.add_repo(Path::new("/tmp/r"), "r", "wsx").unwrap();
        let id = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "w",
                branch: "wsx/w",
                worktree_path: Path::new("/tmp/r/w"),
                yolo: false,
                agent: AgentKind::Claude,
                shared: true,
            })
            .unwrap();
        assert!(store.workspace_by_id(id).unwrap().unwrap().shared);
        store.set_workspace_shared(id, false).unwrap();
        assert!(!store.workspace_by_id(id).unwrap().unwrap().shared);
    }

    #[test]
    fn migrate_v16_is_idempotent() {
        let store = Store::open_in_memory().unwrap();
        store.remigrate_from(1).unwrap(); // second run must not error
        let v: i64 = store
            .conn()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert!(v >= 16);
    }

    #[test]
    fn migrate_v20_recap_short_columns_idempotent() {
        let store = Store::open_in_memory().unwrap();
        store.remigrate_from(1).unwrap(); // re-run must not error
        let n: i64 = store
            .conn()
            .query_row(
                "SELECT count(*) FROM pragma_table_info('workspace_recap') \
                 WHERE name IN ('goal_short','state_short','next_short')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 3, "all three short-form columns must exist");
    }

    #[test]
    fn migrate_v21_scm_pr_review_column_idempotent() {
        let store = Store::open_in_memory().unwrap();
        store.remigrate_from(1).unwrap(); // re-run must not error
        let n: i64 = store
            .conn()
            .query_row(
                "SELECT count(*) FROM pragma_table_info('scm_cache') \
                 WHERE name = 'pr_review'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "pr_review column must exist exactly once");
    }

    #[test]
    fn migrate_v23_scm_pr_unresolved_column_idempotent() {
        let store = Store::open_in_memory().unwrap();
        store.remigrate_from(1).unwrap(); // re-run must not error
        let n: i64 = store
            .conn()
            .query_row(
                "SELECT count(*) FROM pragma_table_info('scm_cache') \
                 WHERE name = 'pr_unresolved'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "pr_unresolved column must exist exactly once");
    }

    #[test]
    fn migrate_v32_scm_pr_comments_column_idempotent() {
        let store = Store::open_in_memory().unwrap();
        store.remigrate_from(1).unwrap(); // re-run must not error
        let n: i64 = store
            .conn()
            .query_row(
                "SELECT count(*) FROM pragma_table_info('scm_cache') \
                 WHERE name = 'pr_comments'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "pr_comments column must exist exactly once");
    }

    #[test]
    fn settings_crud_round_trip() {
        let store = Store::open_in_memory().unwrap();
        assert!(store.get_setting("foo").unwrap().is_none());
        store.set_setting("foo", "bar").unwrap();
        assert_eq!(store.get_setting("foo").unwrap().as_deref(), Some("bar"));
        store.set_setting("foo", "baz").unwrap(); // upsert
        assert_eq!(store.get_setting("foo").unwrap().as_deref(), Some("baz"));
        let all = store.list_settings().unwrap();
        assert_eq!(all, vec![("foo".to_string(), "baz".to_string())]);
        store.delete_setting("foo").unwrap();
        assert!(store.get_setting("foo").unwrap().is_none());
    }

    #[test]
    fn repo_custom_instructions_round_trip() {
        let store = Store::open_in_memory().unwrap();
        let id = store.add_repo(Path::new("/r"), "demo", "").unwrap();
        let repos = store.repos().unwrap();
        assert_eq!(repos[0].custom_instructions, None);
        store
            .set_repo_custom_instructions(id, Some("Use ruff"))
            .unwrap();
        let repos = store.repos().unwrap();
        assert_eq!(repos[0].custom_instructions.as_deref(), Some("Use ruff"));
        store.set_repo_custom_instructions(id, None).unwrap();
        let repos = store.repos().unwrap();
        assert_eq!(repos[0].custom_instructions, None);
    }

    #[test]
    fn repo_base_branch_round_trip() {
        let store = Store::open_in_memory().unwrap();
        let id = store.add_repo(Path::new("/r"), "demo", "").unwrap();
        let repos = store.repos().unwrap();
        assert_eq!(repos[0].base_branch, None);

        store.set_repo_base_branch(id, Some("origin/main")).unwrap();
        let repos = store.repos().unwrap();
        assert_eq!(repos[0].base_branch.as_deref(), Some("origin/main"));

        store.set_repo_base_branch(id, None).unwrap();
        let repos = store.repos().unwrap();
        assert_eq!(repos[0].base_branch, None);
    }

    #[test]
    fn detail_bar_config_column_round_trips() {
        let store = Store::open_in_memory().unwrap();
        let id = store.add_repo(Path::new("/some/repo"), "demo", "").unwrap();

        // Default: column is NULL.
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        assert!(repo.detail_bar_config.is_none());

        // Set a value, read it back.
        store
            .set_repo_detail_bar_config(id, Some(r#"{"visible":false}"#))
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        assert_eq!(
            repo.detail_bar_config.as_deref(),
            Some(r#"{"visible":false}"#)
        );

        // Clear it back to NULL.
        store.set_repo_detail_bar_config(id, None).unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        assert!(repo.detail_bar_config.is_none());
    }

    #[test]
    fn detail_bar_sizes_columns_round_trip() {
        let store = Store::open_in_memory().unwrap();
        let id = store.add_repo(Path::new("/some/repo"), "demo", "").unwrap();
        let repo = |store: &Store| {
            store
                .repos()
                .unwrap()
                .into_iter()
                .find(|r| r.id == id)
                .unwrap()
        };
        assert_eq!(repo(&store).detail_bar_height, None);
        assert_eq!(repo(&store).detail_bar_widths, None);

        store.set_repo_detail_bar_height(id, Some(14)).unwrap();
        store
            .set_repo_detail_bar_widths(id, Some("2,1;1,1,1"))
            .unwrap();
        assert_eq!(repo(&store).detail_bar_height, Some(14));
        assert_eq!(repo(&store).detail_bar_widths.as_deref(), Some("2,1;1,1,1"));

        store
            .set_repo_detail_bar(id, Some("{}"), None, None)
            .unwrap();
        assert_eq!(repo(&store).detail_bar_config.as_deref(), Some("{}"));
        assert_eq!(repo(&store).detail_bar_height, None);
        assert_eq!(repo(&store).detail_bar_widths, None);
    }

    #[test]
    fn repo_bar_columns_round_trip_apart_from_the_workspace_bar() {
        let store = Store::open_in_memory().unwrap();
        let id = store.add_repo(Path::new("/some/repo"), "demo", "").unwrap();
        let repo = |store: &Store| {
            store
                .repos()
                .unwrap()
                .into_iter()
                .find(|r| r.id == id)
                .unwrap()
        };
        assert_eq!(repo(&store).repo_bar_config, None);
        assert_eq!(repo(&store).repo_bar_height, None);
        assert_eq!(repo(&store).repo_bar_widths, None);

        store
            .set_repo_bar_config(id, Some(r#"{"containers":[["x"]]}"#))
            .unwrap();
        store.set_repo_bar_height(id, Some(12)).unwrap();
        store.set_repo_bar_widths(id, Some("3,1")).unwrap();
        let r = repo(&store);
        assert_eq!(
            r.repo_bar_config.as_deref(),
            Some(r#"{"containers":[["x"]]}"#)
        );
        assert_eq!(r.repo_bar_height, Some(12));
        assert_eq!(r.repo_bar_widths.as_deref(), Some("3,1"));
        // The workspace bar's columns are untouched.
        assert_eq!(r.detail_bar_config, None);
        assert_eq!(r.detail_bar_height, None);
        assert_eq!(r.detail_bar_widths, None);

        store.set_repo_bar(id, None, None, None).unwrap();
        let r = repo(&store);
        assert_eq!(r.repo_bar_config, None);
        assert_eq!(r.repo_bar_height, None);
        assert_eq!(r.repo_bar_widths, None);
    }

    #[test]
    fn hide_rules_column_round_trips() {
        use crate::data::hide_rules::{HideRule, HideRules, PrCriterion};
        let store = Store::open_in_memory().unwrap();
        let id = store.add_repo(Path::new("/some/repo"), "demo", "").unwrap();
        let load = |s: &Store| s.repos().unwrap().into_iter().find(|r| r.id == id).unwrap();
        assert!(load(&store).hide_rules.is_empty());

        let rules = HideRules::parse(Some("pr:merged,pr:none"));
        store.set_repo_hide_rules(id, &rules).unwrap();
        assert!(
            load(&store)
                .hide_rules
                .contains(&HideRule::Pr(PrCriterion::Merged))
        );
        assert_eq!(load(&store).hide_rules, rules);

        store
            .set_repo_hide_rules(id, &HideRules::default())
            .unwrap();
        assert!(load(&store).hide_rules.is_empty());
    }

    #[test]
    fn migrate_v29_repo_hide_rules_column_idempotent() {
        let store = Store::open_in_memory().unwrap();
        store.remigrate_from(1).unwrap();
        let n: i64 = store
            .conn()
            .query_row(
                "SELECT count(*) FROM pragma_table_info('repos') WHERE name = 'hide_rules'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "hide_rules column must exist exactly once");
    }

    #[test]
    fn migrate_v35_adds_hide_in_progress_to_a_v34_store() {
        let store = Store::open_in_memory().unwrap();
        let repo = store.add_repo(Path::new("/some/repo"), "demo", "").unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "w",
                branch: "demo/w",
                worktree_path: Path::new("/some/repo/w"),
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        store
            .conn()
            .execute("ALTER TABLE workspaces DROP COLUMN hide_in_progress", [])
            .unwrap();
        store.remigrate_from(34).unwrap();
        assert!(store.workspace_hide_in_progress().unwrap().is_empty());
        store.set_workspace_hide_in_progress(ws, false).unwrap();
        assert_eq!(
            store.workspace_hide_in_progress().unwrap().get(&ws),
            Some(&false)
        );
        store.clear_workspace_hide_in_progress().unwrap();
        assert!(store.workspace_hide_in_progress().unwrap().is_empty());
    }

    #[test]
    fn migrate_v34_upgrades_a_v33_store_and_keeps_its_repos() {
        let store = Store::open_in_memory().unwrap();
        let id = store.add_repo(Path::new("/some/repo"), "demo", "").unwrap();
        store
            .set_repo_detail_bar(
                id,
                Some(r#"{"containers":[["git"]]}"#),
                Some(11),
                Some("2,1"),
            )
            .unwrap();
        store.set_setting("detail_bar_height", "9").unwrap();
        // Back to a v33 store: none of the repo-header columns yet.
        for col in ["repo_bar_config", "repo_bar_height", "repo_bar_widths"] {
            store
                .conn()
                .execute(&format!("ALTER TABLE repos DROP COLUMN {col}"), [])
                .unwrap();
        }
        store.remigrate_from(33).unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        assert_eq!(
            repo.detail_bar_config.as_deref(),
            Some(r#"{"containers":[["git"]]}"#)
        );
        assert_eq!(repo.detail_bar_height, Some(11));
        assert_eq!(repo.detail_bar_widths.as_deref(), Some("2,1"));
        assert_eq!(repo.repo_bar_config, None);
        assert_eq!(repo.repo_bar_height, None);
        assert_eq!(repo.repo_bar_widths, None);
        assert_eq!(
            store.get_setting("detail_bar_height").unwrap().as_deref(),
            Some("9")
        );

        // A step that stopped after adding some columns completes on rerun.
        store
            .conn()
            .execute("ALTER TABLE repos DROP COLUMN repo_bar_widths", [])
            .unwrap();
        store.set_repo_bar_height(id, Some(7)).unwrap();
        store.remigrate_from(33).unwrap();
        for col in ["repo_bar_config", "repo_bar_height", "repo_bar_widths"] {
            let n: i64 = store
                .conn()
                .query_row(
                    "SELECT count(*) FROM pragma_table_info('repos') WHERE name = ?1",
                    [col],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "{col} must exist exactly once");
        }
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        assert_eq!(repo.repo_bar_height, Some(7));
    }

    #[test]
    fn activity_bucket_round_trip_and_prune() {
        let store = Store::open_in_memory().unwrap();
        store.set_activity_bucket(100, 3).unwrap();
        store.set_activity_bucket(200, 5).unwrap();
        store.set_activity_bucket(300, 1).unwrap();

        // recent_activity_buckets returns in ascending hour order.
        let all = store.recent_activity_buckets(50).unwrap();
        assert_eq!(all, vec![(100, 3), (200, 5), (300, 1)]);

        // Update an existing bucket — upsert semantics.
        store.set_activity_bucket(200, 9).unwrap();
        let updated = store.recent_activity_buckets(50).unwrap();
        assert_eq!(updated, vec![(100, 3), (200, 9), (300, 1)]);

        // Prune drops anything older than the cutoff (exclusive).
        store.prune_activity_buckets_before(200).unwrap();
        let after_prune = store.recent_activity_buckets(50).unwrap();
        assert_eq!(after_prune, vec![(200, 9), (300, 1)]);
    }

    #[test]
    fn set_repo_branch_prefix_updates_value() {
        let store = Store::open_in_memory().unwrap();
        let id = store.add_repo(Path::new("/r"), "demo", "old").unwrap();
        store.set_repo_branch_prefix(id, "new").unwrap();
        assert_eq!(store.repos().unwrap()[0].branch_prefix, "new");
        store.set_repo_branch_prefix(id, "").unwrap();
        assert_eq!(store.repos().unwrap()[0].branch_prefix, "");
    }

    #[test]
    fn repo_setup_and_archive_scripts_default_null() {
        let store = Store::open_in_memory().unwrap();
        let _id = store.add_repo(Path::new("/r"), "demo", "").unwrap();
        let repos = store.repos().unwrap();
        assert_eq!(repos[0].setup_script, None);
        assert_eq!(repos[0].archive_script, None);
    }

    #[test]
    fn repo_setup_script_round_trip() {
        let store = Store::open_in_memory().unwrap();
        let id = store.add_repo(Path::new("/r"), "demo", "").unwrap();
        assert_eq!(store.repos().unwrap()[0].setup_script, None);

        store
            .set_repo_setup_script(id, Some("bun install"))
            .unwrap();
        assert_eq!(
            store.repos().unwrap()[0].setup_script.as_deref(),
            Some("bun install")
        );

        store.set_repo_setup_script(id, None).unwrap();
        assert_eq!(store.repos().unwrap()[0].setup_script, None);
    }

    #[test]
    fn repo_archive_script_round_trip() {
        let store = Store::open_in_memory().unwrap();
        let id = store.add_repo(Path::new("/r"), "demo", "").unwrap();
        assert_eq!(store.repos().unwrap()[0].archive_script, None);

        store
            .set_repo_archive_script(id, Some("rm -rf node_modules"))
            .unwrap();
        assert_eq!(
            store.repos().unwrap()[0].archive_script.as_deref(),
            Some("rm -rf node_modules")
        );

        store.set_repo_archive_script(id, None).unwrap();
        assert_eq!(store.repos().unwrap()[0].archive_script, None);
    }

    #[test]
    fn set_repo_pinned_commands_round_trips() {
        let store = Store::open_in_memory().unwrap();
        let id = store.add_repo(Path::new("/x"), "demo", "").unwrap();
        store
            .set_repo_pinned_commands(id, Some("PR=/pull-request"))
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        assert_eq!(repo.pinned_commands.as_deref(), Some("PR=/pull-request"));

        store.set_repo_pinned_commands(id, None).unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        assert!(repo.pinned_commands.is_none());
    }

    #[test]
    fn set_repo_related_repos_round_trips() {
        let store = Store::open_in_memory().unwrap();
        let id = store.add_repo(Path::new("/x"), "demo", "").unwrap();
        store
            .set_repo_related_repos(id, Some("frontend, marketing"))
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        assert_eq!(repo.related_repos.as_deref(), Some("frontend, marketing"));

        store.set_repo_related_repos(id, None).unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        assert!(repo.related_repos.is_none());
    }

    #[test]
    fn set_repo_path_round_trip() {
        let store = Store::open_in_memory().unwrap();
        let id = store.add_repo(Path::new("/old/app"), "app", "eg").unwrap();
        store
            .set_repo_setup_script(id, Some("pnpm install"))
            .unwrap();
        store.set_repo_path(id, Path::new("/mono")).unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        assert_eq!(repo.path, PathBuf::from("/mono"));
        // Everything else on the row survives the move.
        assert_eq!(repo.name, "app");
        assert_eq!(repo.branch_prefix, "eg");
        assert_eq!(repo.setup_script.as_deref(), Some("pnpm install"));
    }

    #[test]
    fn set_repo_path_rejects_path_of_another_repo() {
        let store = Store::open_in_memory().unwrap();
        let a = store.add_repo(Path::new("/a"), "a", "").unwrap();
        store.add_repo(Path::new("/b"), "b", "").unwrap();
        let err = store.set_repo_path(a, Path::new("/b")).unwrap_err();
        assert!(err.to_string().contains("'b'"), "{err}");
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == a)
            .unwrap();
        assert_eq!(repo.path, PathBuf::from("/a"));
    }

    #[test]
    fn set_repo_name_round_trip() {
        let store = Store::open_in_memory().unwrap();
        let id = store.add_repo(Path::new("/r"), "old-name", "").unwrap();
        store.set_repo_name(id, "new-name").unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        assert_eq!(repo.name, "new-name");
    }

    #[test]
    fn set_repo_name_rejects_empty() {
        let store = Store::open_in_memory().unwrap();
        let id = store.add_repo(Path::new("/r"), "demo", "").unwrap();
        let err = store.set_repo_name(id, "");
        assert!(err.is_err());
        let err = store.set_repo_name(id, "  ");
        assert!(err.is_err());
        // Name unchanged after failed attempts.
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        assert_eq!(repo.name, "demo");
    }

    #[test]
    fn set_repo_name_rejects_duplicate() {
        let store = Store::open_in_memory().unwrap();
        store.add_repo(Path::new("/a"), "existing", "").unwrap();
        let id = store.add_repo(Path::new("/b"), "demo", "").unwrap();
        let err = store.set_repo_name(id, "existing");
        assert!(err.is_err());
        // Renaming to the same name is fine.
        store.set_repo_name(id, "demo").unwrap();
    }

    #[test]
    fn set_repo_name_cascades_to_related_repos() {
        let store = Store::open_in_memory().unwrap();
        let backend = store
            .add_repo(Path::new("/backend"), "backend", "")
            .unwrap();
        let frontend = store
            .add_repo(Path::new("/frontend"), "frontend", "")
            .unwrap();
        // frontend lists backend as a related repo.
        store
            .set_repo_related_repos(frontend, Some("backend, marketing"))
            .unwrap();
        // Rename backend -> api-backend
        store.set_repo_name(backend, "api-backend").unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == frontend)
            .unwrap();
        assert_eq!(
            repo.related_repos.as_deref(),
            Some("api-backend, marketing"),
            "frontend's related_repos should have 'backend' replaced with 'api-backend'"
        );
    }

    #[test]
    fn set_repo_name_does_not_cascade_to_unrelated_repos() {
        let store = Store::open_in_memory().unwrap();
        let backend = store
            .add_repo(Path::new("/backend"), "backend", "")
            .unwrap();
        let frontend = store
            .add_repo(Path::new("/frontend"), "frontend", "")
            .unwrap();
        store
            .set_repo_related_repos(frontend, Some("marketing"))
            .unwrap();
        // Rename backend; frontend doesn't reference it, so should be unchanged.
        store.set_repo_name(backend, "api-backend").unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == frontend)
            .unwrap();
        assert_eq!(repo.related_repos.as_deref(), Some("marketing"));
    }

    #[test]
    fn set_repo_name_no_substring_false_positive_in_related_repos() {
        let store = Store::open_in_memory().unwrap();
        let front = store.add_repo(Path::new("/front"), "front", "").unwrap();
        let frontend = store
            .add_repo(Path::new("/frontend"), "frontend", "")
            .unwrap();
        // frontend lists both "front" and "frontend" (referring to itself?).
        store
            .set_repo_related_repos(frontend, Some("front, marketing"))
            .unwrap();
        // Rename "front" -> "old-front" — should NOT touch "front" inside "frontend"
        store.set_repo_name(front, "old-front").unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == frontend)
            .unwrap();
        assert_eq!(
            repo.related_repos.as_deref(),
            Some("old-front, marketing"),
            "should replace exact name only, no substring damage"
        );
    }

    #[test]
    fn workspace_yolo_round_trip() {
        let store = Store::open_in_memory().unwrap();
        let repo = store.add_repo(Path::new("/r"), "r", "").unwrap();
        store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "tame",
                branch: "wsx/tame",
                worktree_path: Path::new("/wts/tame"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "wild",
                branch: "wsx/wild",
                worktree_path: Path::new("/wts/wild"),
                yolo: true,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        let ws = store.workspaces(repo).unwrap();
        let tame = ws.iter().find(|w| w.name == "tame").unwrap();
        let wild = ws.iter().find(|w| w.name == "wild").unwrap();
        assert!(!tame.yolo);
        assert!(wild.yolo);
    }

    #[test]
    fn sweep_stale_pending_marks_orphaned() {
        use std::time::Duration;
        let store = Store::open_in_memory().unwrap();
        let repo = store.add_repo(Path::new("/r"), "r", "").unwrap();
        let id = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "stuck",
                branch: "wsx/stuck",
                worktree_path: Path::new("/wts/stuck"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        // Backdate the row to look stale.
        store
            .conn
            .execute("UPDATE workspaces SET created_at = 0 WHERE id = ?1", [id.0])
            .unwrap();

        let swept = store.sweep_stale_pending(Duration::from_secs(60)).unwrap();
        assert_eq!(swept, 1);
        let ws = &store.workspaces(repo).unwrap()[0];
        assert_eq!(ws.state, WorkspaceState::Orphaned);
    }

    #[test]
    fn data_version_increments_on_external_writes() {
        // Two connections to the same on-disk DB. data_version on conn A must
        // bump only after conn B commits a write — this is the signal the TUI
        // uses to detect that a sibling `wsx` CLI process added a workspace.
        let dir = tempfile::TempDir::new().unwrap();
        let db = dir.path().join("wsx.db");
        let a = Store::open(&db).unwrap();
        let b = Store::open(&db).unwrap();

        let v0 = a.data_version().unwrap();
        // A self-write through conn A must NOT change A's data_version, or
        // the TUI would refresh on its own edits and we'd churn every tick.
        a.add_repo(Path::new("/from/a"), "from-a", "").unwrap();
        assert_eq!(a.data_version().unwrap(), v0, "self-write must not bump");

        // External write through conn B must bump A's data_version.
        b.add_repo(Path::new("/from/b"), "from-b", "").unwrap();
        assert!(
            a.data_version().unwrap() > v0,
            "external write must bump data_version"
        );
    }

    #[test]
    fn migration_v10_creates_workspace_layouts_table() {
        let store = Store::open_in_memory().unwrap();
        let v: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert!(v >= 10, "user_version should be at least 10, got {v}");
        let count: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='workspace_layouts'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1, "workspace_layouts table should exist");
    }

    #[test]
    fn setup_status_cancelled_roundtrips() {
        let store = Store::open_in_memory().unwrap();
        // Insert a repo + workspace fixture.
        let repo_id = store
            .add_repo(Path::new("/tmp/demo"), "demo", "wsx")
            .unwrap();
        let id = store
            .insert_workspace(&NewWorkspace {
                repo_id,
                name: "alpha",
                branch: "wsx/alpha",
                worktree_path: Path::new("/tmp/demo/alpha"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        store.set_setup_status(id, SetupStatus::Cancelled).unwrap();
        let ws = store.workspaces(repo_id).unwrap();
        assert_eq!(ws[0].setup_status, SetupStatus::Cancelled);
    }

    #[test]
    fn set_then_get_workspace_layout_round_trips() {
        use crate::ui::split::{SplitDirection, SplitTree};
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/r"), "r", "x")
            .unwrap();
        let id = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "a",
                branch: "x/a",
                worktree_path: std::path::Path::new("/r/a"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        let mut tree = SplitTree::Leaf(lt(id));
        tree.split(&[], SplitDirection::Vertical, lt(id));
        let focus = vec![1];
        store.set_workspace_layout(id, &tree, &focus).unwrap();
        let got = store
            .get_workspace_layout(id)
            .unwrap()
            .expect("layout present");
        assert_eq!(got.0.leaves().len(), 2);
        assert_eq!(got.1, focus);
    }

    #[test]
    fn get_workspace_layout_returns_none_when_absent() {
        let store = Store::open_in_memory().unwrap();
        assert!(
            store
                .get_workspace_layout(WorkspaceId(999))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn archiving_workspace_cascades_to_layout_row() {
        use crate::ui::split::SplitTree;
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/r"), "r", "x")
            .unwrap();
        let id = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "a",
                branch: "x/a",
                worktree_path: std::path::Path::new("/r/a"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        store
            .set_workspace_layout(id, &SplitTree::Leaf(lt(id)), &[])
            .unwrap();
        store.delete_workspace(id).unwrap();
        assert!(store.get_workspace_layout(id).unwrap().is_none());
    }

    #[test]
    fn set_workspace_layout_replaces_existing() {
        use crate::ui::split::{SplitDirection, SplitTree};
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/r"), "r", "x")
            .unwrap();
        let id = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "a",
                branch: "x/a",
                worktree_path: std::path::Path::new("/r/a"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        let single = SplitTree::Leaf(lt(id));
        let mut pair = SplitTree::Leaf(lt(id));
        pair.split(&[], SplitDirection::Vertical, lt(id));
        store.set_workspace_layout(id, &single, &[]).unwrap();
        store.set_workspace_layout(id, &pair, &[1]).unwrap();
        let got = store.get_workspace_layout(id).unwrap().unwrap();
        assert_eq!(got.0.leaves().len(), 2, "second write wins");
    }

    #[test]
    fn get_workspace_layout_returns_none_on_corrupted_json_and_deletes_row() {
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/r"), "r", "x")
            .unwrap();
        let id = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "a",
                branch: "x/a",
                worktree_path: std::path::Path::new("/r/a"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO workspace_layouts (anchor_workspace_id, tree_json, focus_json, updated_at)
                 VALUES (?1, 'not-json', '[]', 0)",
                [id.0],
            )
            .unwrap();
        assert!(store.get_workspace_layout(id).unwrap().is_none());
        let count: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM workspace_layouts WHERE anchor_workspace_id = ?1",
                [id.0],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 0, "corrupt row deleted on read");
    }

    #[test]
    fn list_multi_pane_layout_anchors_returns_only_multi_leaf_layouts() {
        use crate::ui::split::{SplitDirection, SplitTree};
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/r"), "r", "x")
            .unwrap();
        let a = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "a",
                branch: "x/a",
                worktree_path: std::path::Path::new("/r/a"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        let b = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "b",
                branch: "x/b",
                worktree_path: std::path::Path::new("/r/b"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        // a: single-leaf layout (should NOT appear).
        store
            .set_workspace_layout(a, &SplitTree::Leaf(lt(a)), &[])
            .unwrap();
        // b: two-leaf layout (should appear).
        let mut pair = SplitTree::Leaf(lt(b));
        pair.split(&[], SplitDirection::Vertical, lt(a));
        store.set_workspace_layout(b, &pair, &[1]).unwrap();
        let got = store.list_multi_pane_layout_anchors().unwrap();
        assert_eq!(got, vec![b], "only multi-pane anchors returned");
    }

    #[test]
    fn list_multi_pane_layout_anchors_deletes_corrupt_rows() {
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/r"), "r", "x")
            .unwrap();
        let id = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "a",
                branch: "x/a",
                worktree_path: std::path::Path::new("/r/a"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        // Plant a corrupt row directly.
        store
            .conn
            .execute(
                "INSERT INTO workspace_layouts (anchor_workspace_id, tree_json, focus_json, updated_at)
                 VALUES (?1, 'not-json', '[]', 0)",
                [id.0],
            )
            .unwrap();
        let got = store.list_multi_pane_layout_anchors().unwrap();
        assert!(got.is_empty(), "corrupt row not returned");
        let count: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM workspace_layouts WHERE anchor_workspace_id = ?1",
                [id.0],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 0, "corrupt row deleted by the listing call");
    }

    #[test]
    fn workspace_name_color_defaults_to_none_and_round_trips() {
        let store = Store::open_in_memory().unwrap();
        let repo = store.add_repo(Path::new("/r"), "r", "").unwrap();
        let id = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "ws",
                branch: "wsx/ws",
                worktree_path: Path::new("/wts/ws"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();

        let fetch = |id| {
            store
                .workspace_by_id(id)
                .unwrap()
                .expect("workspace present")
                .name_color
        };
        assert_eq!(fetch(id), None, "a fresh workspace has no custom color");

        store.set_workspace_name_color(id, Some(180)).unwrap();
        assert_eq!(fetch(id), Some(180));

        store.set_workspace_name_color(id, None).unwrap();
        assert_eq!(fetch(id), None, "None clears the column back to default");
    }

    #[test]
    fn workspace_name_color_survives_a_migrate_rerun() {
        // A step re-runs when a racing process or a crash leaves the version
        // behind, so the column-add must not clobber a stored color.
        let store = Store::open_in_memory().unwrap();
        let repo = store.add_repo(Path::new("/r"), "r", "").unwrap();
        let id = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "ws",
                branch: "wsx/ws",
                worktree_path: Path::new("/wts/ws"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        store.set_workspace_name_color(id, Some(42)).unwrap();

        store.remigrate_from(21).unwrap();

        assert_eq!(
            store.workspace_by_id(id).unwrap().unwrap().name_color,
            Some(42),
        );
    }

    #[test]
    fn set_workspace_agent_clears_the_previous_harness_session_id() {
        use crate::pty::session::AgentKind;
        let store = Store::open_in_memory().unwrap();
        let repo_id = store
            .add_repo(std::path::Path::new("/tmp/r"), "repo", "")
            .unwrap();
        let id = store
            .insert_workspace(&NewWorkspace {
                repo_id,
                name: "w",
                branch: "b",
                worktree_path: std::path::Path::new("/tmp/w"),
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        let primary = store.add_primary_agent(id, AgentKind::Claude, 1).unwrap();
        store
            .set_instance_agent_session(primary.id, "claude-session-uuid")
            .unwrap();
        store.set_workspace_agent(id, AgentKind::Codex).unwrap();
        let row = store.workspace_agents_by_id(primary.id).unwrap().unwrap();
        assert_eq!(row.agent, AgentKind::Codex);
        assert_eq!(
            row.agent_session_id, None,
            "a Claude id is not a Codex thread"
        );
    }

    #[test]
    fn set_workspace_agent_updates_row() {
        use crate::pty::session::AgentKind;
        let store = Store::open_in_memory().unwrap();
        let repo_id = store
            .add_repo(std::path::Path::new("/tmp/r"), "repo", "")
            .unwrap();
        let id = store
            .insert_workspace(&NewWorkspace {
                repo_id,
                name: "ws",
                branch: "repo/ws",
                worktree_path: std::path::Path::new("/tmp/wsx-test/ws"),
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        store.set_workspace_agent(id, AgentKind::Hermes).unwrap();
        let ws = store
            .workspaces(repo_id)
            .unwrap()
            .into_iter()
            .find(|w| w.id == id)
            .expect("workspace present");
        assert_eq!(ws.agent, AgentKind::Hermes);
    }

    #[test]
    fn set_workspace_agent_syncs_primary_instance_row() {
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "wsx")
            .unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "w",
                branch: "wsx/w",
                worktree_path: std::path::Path::new("/tmp/r/w"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        store
            .add_primary_agent(ws, crate::pty::session::AgentKind::Claude, 1)
            .unwrap();

        store
            .set_workspace_agent(ws, crate::pty::session::AgentKind::Codex)
            .unwrap();

        let primary = store
            .workspace_agents(ws)
            .unwrap()
            .into_iter()
            .find(|i| i.is_primary)
            .unwrap();
        assert_eq!(primary.agent, crate::pty::session::AgentKind::Codex);
        assert_eq!(primary.ordinal, 1); // no added codex existed → ordinal 1
        assert_eq!(primary.label(), "codex");
    }

    #[test]
    fn set_workspace_agent_avoids_ordinal_collision_with_added_instance() {
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "wsx")
            .unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "w",
                branch: "wsx/w",
                worktree_path: std::path::Path::new("/tmp/r/w"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        store
            .add_primary_agent(ws, crate::pty::session::AgentKind::Claude, 1)
            .unwrap();
        // An added codex already occupies (ws, codex, ordinal 1).
        store
            .add_workspace_agent(ws, crate::pty::session::AgentKind::Codex)
            .unwrap();

        // Replacing the primary's kind to codex must NOT collide on UNIQUE(ws,agent,ordinal).
        store
            .set_workspace_agent(ws, crate::pty::session::AgentKind::Codex)
            .unwrap();

        let all = store.workspace_agents(ws).unwrap();
        let primary = all.iter().find(|i| i.is_primary).unwrap();
        assert_eq!(primary.agent, crate::pty::session::AgentKind::Codex);
        assert_eq!(primary.ordinal, 2); // codex#1 was taken by the added one
        // Both codex instances coexist, distinct ordinals.
        assert_eq!(
            all.iter()
                .filter(|i| i.agent == crate::pty::session::AgentKind::Codex)
                .count(),
            2
        );
    }

    #[test]
    fn migration_v12_backfills_one_primary_instance_per_workspace() {
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "wsx")
            .unwrap();
        store
            .conn()
            .execute(
                "INSERT INTO workspaces (repo_id, name, branch, worktree_path, state, setup_status, created_at, yolo, agent)
                 VALUES (?1, 'w1', 'wsx/w1', '/tmp/r/w1', 'Ready', 'Ok', 7, 0, 'codex')",
                [repo.0],
            )
            .unwrap();
        let ws = WorkspaceId(store.conn().last_insert_rowid());

        // Simulate a pre-V12 database, then re-run the migration to exercise backfill.
        store
            .conn()
            .execute("DELETE FROM workspace_agents", [])
            .unwrap();
        store.remigrate_from(11).unwrap();

        let count: i64 = store
            .conn()
            .query_row(
                "SELECT count(*) FROM workspace_agents WHERE workspace_id = ?1 AND is_primary = 1",
                [ws.0],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);

        let agent: String = store
            .conn()
            .query_row(
                "SELECT agent FROM workspace_agents WHERE workspace_id = ?1",
                [ws.0],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(agent, "codex");

        // Simulate a crash between the DDL and the version bump: re-enter the
        // `v < 12` block with the backfilled rows already present. `INSERT OR
        // IGNORE` must keep this idempotent (count stays 1, not 2).
        store.remigrate_from(11).unwrap();
        let count_after_reentry: i64 = store
            .conn()
            .query_row(
                "SELECT count(*) FROM workspace_agents WHERE workspace_id = ?1",
                [ws.0],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count_after_reentry, 1);

        let v: i64 = store
            .conn()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, crate::data::schema::SCHEMA_VERSION);
    }

    #[test]
    fn repos_load_in_sort_order() {
        let store = Store::open_in_memory().unwrap();
        // Raw insert with explicit, out-of-order sort_order values.
        store
            .conn()
            .execute(
                "INSERT INTO repos (name, path, branch_prefix, created_at, sort_order) \
                 VALUES ('b','/tmp/wsx-b','',0,2),('a','/tmp/wsx-a','',0,0),('c','/tmp/wsx-c','',0,1)",
                [],
            )
            .unwrap();
        let names: Vec<String> = store.repos().unwrap().into_iter().map(|r| r.name).collect();
        assert_eq!(
            names,
            vec!["a", "c", "b"],
            "ordered by sort_order, not name or id"
        );
    }

    #[test]
    fn migration_seeds_on_upgrade_then_preserves_custom_order() {
        let store = Store::open_in_memory().unwrap();
        // Simulate a genuine pre-v14 database where the column does not exist.
        // Dropping the column is what forces the v14 ALTER + one-time seed
        // path; rewinding to v13 is what re-enters the step.
        store
            .conn()
            .execute("ALTER TABLE repos DROP COLUMN sort_order", [])
            .unwrap();
        store
            .conn()
            .execute(
                "INSERT INTO repos (name, path, branch_prefix, created_at) \
                 VALUES ('charlie','/tmp/wsx-c','',0),\
                        ('alpha','/tmp/wsx-a','',0),\
                        ('bravo','/tmp/wsx-b','',0)",
                [],
            )
            .unwrap();

        // Upgrade migration: adds the column and seeds alphabetical ranks once.
        store.remigrate_from(13).unwrap();
        let repos = store.repos().unwrap();
        assert_eq!(
            repos.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            vec!["alpha", "bravo", "charlie"]
        );
        assert_eq!(
            repos.iter().map(|r| r.sort_order).collect::<Vec<_>>(),
            vec![0, 1, 2],
            "pre-existing repos seeded with unique 0-based alphabetical ranks"
        );

        // The user reorders, then the step re-runs (a racing process, or a
        // crash before its version bump). The seed must NOT re-run and clobber
        // the manual order.
        let id = |n: &str| repos.iter().find(|r| r.name == n).unwrap().id;
        store
            .swap_repo_sort_order(id("charlie"), id("alpha"))
            .unwrap();
        store.remigrate_from(13).unwrap();
        let names: Vec<String> = store.repos().unwrap().into_iter().map(|r| r.name).collect();
        assert_eq!(
            names,
            vec!["charlie", "bravo", "alpha"],
            "manual order must survive a re-run of the v14 step"
        );
    }

    #[test]
    fn sort_order_persists_across_reopen() {
        // Reproduces the real quit/restart scenario: a manual reorder must
        // survive closing and reopening the on-disk database. `migrate()` runs
        // on every `Store::open`, so the v14 seed must not re-run and clobber
        // the user's order.
        let dir = std::env::temp_dir().join(format!("wsx-persist-reopen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("wsx.db");

        let charlie;
        let alpha;
        {
            let store = Store::open(&db).unwrap();
            alpha = store
                .add_repo(std::path::Path::new("/tmp/wsx-alpha"), "alpha", "")
                .unwrap(); // sort_order 0
            store
                .add_repo(std::path::Path::new("/tmp/wsx-bravo"), "bravo", "")
                .unwrap(); // sort_order 1
            charlie = store
                .add_repo(std::path::Path::new("/tmp/wsx-charlie"), "charlie", "")
                .unwrap(); // sort_order 2
            // Move charlie to the top (custom, non-alphabetical order).
            store.swap_repo_sort_order(charlie, alpha).unwrap();
            let names: Vec<String> = store.repos().unwrap().into_iter().map(|r| r.name).collect();
            assert_eq!(
                names,
                vec!["charlie", "bravo", "alpha"],
                "custom order applied in-session"
            );
        } // store dropped → connection closed (simulates quit)

        // Reopen the same file (simulates restart).
        let store = Store::open(&db).unwrap();
        let names: Vec<String> = store.repos().unwrap().into_iter().map(|r| r.name).collect();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            names,
            vec!["charlie", "bravo", "alpha"],
            "manual repo order must persist across restart"
        );
    }

    #[test]
    fn add_repo_appends_to_tail_sort_order() {
        let store = Store::open_in_memory().unwrap();
        // "zeta" then "alpha": even though alpha sorts first by name, the
        // tail-append rule must give zeta=0, alpha=1 (registration order).
        store
            .add_repo(std::path::Path::new("/tmp/wsx-zeta"), "zeta", "")
            .unwrap();
        store
            .add_repo(std::path::Path::new("/tmp/wsx-alpha2"), "alpha", "")
            .unwrap();

        let order =
            |name: &str, repos: &[Repo]| repos.iter().find(|r| r.name == name).unwrap().sort_order;
        let repos = store.repos().unwrap();
        assert_eq!(
            order("zeta", &repos),
            0,
            "first registered → tail of empty list → 0"
        );
        assert_eq!(
            order("alpha", &repos),
            1,
            "second registered → appended after → 1"
        );
    }

    #[test]
    fn workspace_status_round_trips() {
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "r/")
            .unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "w",
                branch: "r/w",
                worktree_path: std::path::Path::new("/tmp/r/w"),
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap(); // returns WorkspaceId

        assert!(store.workspace_status(ws).unwrap().is_none());

        store
            .set_workspace_status(ws, ReportedState::Blocked, Some("need a decision"), "model")
            .unwrap();
        let got = store.workspace_status(ws).unwrap().unwrap();
        assert_eq!(got.state, ReportedState::Blocked);
        assert_eq!(got.message.as_deref(), Some("need a decision"));
        assert_eq!(got.source, "model");
        assert!(got.reported_at > 0);

        // INSERT OR REPLACE: second write wins, keyed by workspace.
        store
            .set_workspace_status(ws, ReportedState::Done, None, "hook")
            .unwrap();
        let got = store.workspace_status(ws).unwrap().unwrap();
        assert_eq!(got.state, ReportedState::Done);
        assert_eq!(got.message, None);
        assert_eq!(got.source, "hook");

        store.clear_workspace_status(ws).unwrap();
        assert!(store.workspace_status(ws).unwrap().is_none());
    }

    #[test]
    fn all_workspace_status_returns_map() {
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "r/")
            .unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "w",
                branch: "r/w",
                worktree_path: std::path::Path::new("/tmp/r/w"),
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        store
            .set_workspace_status(ws, ReportedState::Working, None, "model")
            .unwrap();
        let map = store.all_workspace_status().unwrap();
        assert_eq!(map.get(&ws).map(|s| s.state), Some(ReportedState::Working));
    }

    #[test]
    fn reported_state_parse_round_trips() {
        for st in [
            ReportedState::Working,
            ReportedState::Waiting,
            ReportedState::Blocked,
            ReportedState::Done,
        ] {
            assert_eq!(ReportedState::parse(st.as_str()), Some(st));
        }
        assert_eq!(ReportedState::parse("nonsense"), None);
    }

    #[test]
    fn busy_state_round_trips_but_is_not_agent_settable() {
        // `Busy` is hook-internal: it must survive a storage round-trip via
        // `from_stored`, yet stay out of the agent-facing `parse` vocabulary so
        // `wsx status set busy` is rejected.
        assert_eq!(
            ReportedState::from_stored(ReportedState::Busy.as_str()),
            Some(ReportedState::Busy)
        );
        assert_eq!(ReportedState::parse("busy"), None);
    }

    #[test]
    fn swap_repo_sort_order_swaps_two_repos() {
        let store = Store::open_in_memory().unwrap();
        let a = store
            .add_repo(std::path::Path::new("/tmp/wsx-a"), "aaa", "")
            .unwrap(); // sort_order 0
        let b = store
            .add_repo(std::path::Path::new("/tmp/wsx-b"), "bbb", "")
            .unwrap(); // sort_order 1

        store.swap_repo_sort_order(a, b).unwrap();

        let repos = store.repos().unwrap();
        // After swap, bbb (now 0) sorts before aaa (now 1).
        let names: Vec<&str> = repos.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["bbb", "aaa"], "swap reorders the load order");

        let so = |name: &str| repos.iter().find(|r| r.name == name).unwrap().sort_order;
        assert_eq!(so("bbb"), 0);
        assert_eq!(so("aaa"), 1);
    }

    #[test]
    fn open_sets_busy_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("state.db")).unwrap();
        let ms: i64 = store
            .conn()
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            ms, 3000,
            "Store::open must set busy_timeout to exactly 3000ms"
        );
    }

    #[test]
    fn running_setup_status_round_trips() {
        assert_eq!(setup_label(&SetupStatus::Running), "Running");
        assert_eq!(parse_setup("Running"), SetupStatus::Running);
    }

    #[test]
    fn sweep_stale_running_resolves_only_running_rows() {
        let store = Store::open_in_memory().unwrap();
        // Raw insert, matching how the other tests in this module make repos
        // (there is no `insert_repo`; `repo::add` is async and wants a real
        // git repo on disk, which this test does not need).
        store
            .conn()
            .execute(
                "INSERT INTO repos (name, path, branch_prefix, created_at) \
                 VALUES ('demo','/tmp/wsx-demo','wsx',0)",
                [],
            )
            .unwrap();
        let repo = store.repos().unwrap().into_iter().next().unwrap().id;

        let mut ids = Vec::new();
        for (name, status) in [
            ("a", SetupStatus::Running),
            ("b", SetupStatus::Ok),
            ("c", SetupStatus::Failed),
            ("d", SetupStatus::NotRun),
        ] {
            let id = store
                .insert_workspace(&NewWorkspace {
                    repo_id: repo,
                    name,
                    branch: &format!("wsx/{name}"),
                    worktree_path: &std::path::PathBuf::from(format!("/tmp/demo/{name}")),
                    yolo: false,
                    agent: crate::pty::session::AgentKind::Claude,
                    shared: false,
                })
                .unwrap();
            store.set_setup_status(id, status).unwrap();
            ids.push(id);
        }

        assert_eq!(
            store.sweep_stale_running().unwrap(),
            1,
            "only the Running row"
        );

        let after: Vec<SetupStatus> = ids
            .iter()
            .map(|id| store.workspace_by_id(*id).unwrap().unwrap().setup_status)
            .collect();
        assert_eq!(
            after,
            vec![
                SetupStatus::Cancelled,
                SetupStatus::Ok,
                SetupStatus::Failed,
                SetupStatus::NotRun,
            ],
            "Running becomes Cancelled; every other status is untouched"
        );
    }

    fn ws_in(store: &Store, repo: RepoId, name: &str) -> WorkspaceId {
        let path = format!("/tmp/tags-{name}");
        store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name,
                branch: name,
                worktree_path: Path::new(&path),
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap()
    }

    fn tag_names(w: &Workspace) -> Vec<String> {
        w.tags.iter().map(|t| t.to_string()).collect()
    }

    #[test]
    fn workspace_tags_load_sorted_and_add_is_idempotent() {
        let store = Store::open_in_memory().unwrap();
        let r = store.add_repo(Path::new("/r"), "r", "").unwrap();
        let w = ws_in(&store, r, "a");
        store.add_workspace_tag(w, "spike").unwrap();
        store.add_workspace_tag(w, "parked").unwrap();
        store.add_workspace_tag(w, "spike").unwrap();
        let ws = store.workspace_by_id(w).unwrap().unwrap();
        assert_eq!(tag_names(&ws), ["parked", "spike"]);
        assert_eq!(
            tag_names(&store.workspaces(r).unwrap()[0]),
            ["parked", "spike"]
        );
        assert_eq!(
            tag_names(&store.all_workspaces().unwrap()[0]),
            ["parked", "spike"]
        );
    }

    #[test]
    fn changing_the_review_tag_forgets_the_cached_pr() {
        let store = Store::open_in_memory().unwrap();
        let repo = store.add_repo(Path::new("/tmp/r"), "r", "x").unwrap();
        let id = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "w",
                branch: "x/w",
                worktree_path: Path::new("/tmp/r/w"),
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        let cache = || {
            let pr = crate::git::forge::PrStatus {
                lifecycle: crate::git::forge::BranchLifecycle::PrMerged,
                number: Some(3),
                url: None,
                review: None,
                unresolved: None,
                comments: None,
            };
            store.upsert_scm_pr(id, &pr, 1).unwrap();
        };
        let number = || store.all_scm_cache().unwrap()[&id].pr_number;

        cache();
        store.add_workspace_tag(id, "ui").unwrap();
        assert_eq!(number(), Some(3), "other tags don't matter");
        store.add_workspace_tag(id, "review").unwrap();
        assert_eq!(number(), None);
        cache();
        store.add_workspace_tag(id, "review").unwrap();
        assert_eq!(number(), Some(3), "already tagged");
        store.remove_workspace_tag(id, "review").unwrap();
        assert_eq!(number(), None);
    }

    #[test]
    fn remove_workspace_tag_is_idempotent() {
        let store = Store::open_in_memory().unwrap();
        let r = store.add_repo(Path::new("/r"), "r", "").unwrap();
        let w = ws_in(&store, r, "a");
        store.add_workspace_tag(w, "spike").unwrap();
        store.remove_workspace_tag(w, "spike").unwrap();
        store.remove_workspace_tag(w, "spike").unwrap();
        assert!(store.workspace_by_id(w).unwrap().unwrap().tags.is_empty());
    }

    #[test]
    fn all_tags_are_distinct_sorted_and_counted() {
        let store = Store::open_in_memory().unwrap();
        let r1 = store.add_repo(Path::new("/r1"), "r1", "").unwrap();
        let r2 = store.add_repo(Path::new("/r2"), "r2", "").unwrap();
        let a = ws_in(&store, r1, "a");
        let b = ws_in(&store, r2, "b");
        store.add_workspace_tag(a, "spike").unwrap();
        store.add_workspace_tag(b, "spike").unwrap();
        store.add_workspace_tag(b, "parked").unwrap();
        assert_eq!(
            store.all_tags().unwrap(),
            vec![("parked".to_string(), 1), ("spike".to_string(), 2)]
        );
    }

    #[test]
    fn tags_cascade_on_workspace_delete() {
        let store = Store::open_in_memory().unwrap();
        let r = store.add_repo(Path::new("/r"), "r", "").unwrap();
        let w = ws_in(&store, r, "a");
        store.add_workspace_tag(w, "spike").unwrap();
        store.delete_workspace(w).unwrap();
        assert!(store.all_tags().unwrap().is_empty());
    }

    #[test]
    fn v30_migration_reruns_cleanly() {
        let store = Store::open_in_memory().unwrap();
        store.remigrate_from(29).unwrap();
        store.remigrate_from(29).unwrap();
        let v: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert!(v >= 30, "{v}");
    }

    #[test]
    fn without_busy_wait_restores_the_previous_wait() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(&dir.path().join("wsx.db")).unwrap();
        let wait = |s: &Store| -> i64 {
            s.conn
                .pragma_query_value(None, "busy_timeout", |r| r.get(0))
                .unwrap()
        };
        store
            .conn
            .busy_timeout(std::time::Duration::from_millis(1234))
            .unwrap();
        let inside = store.without_busy_wait(|| Ok(wait(&store))).unwrap();
        assert_eq!(inside, 0);
        assert_eq!(wait(&store), 1234);

        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = store.without_busy_wait(|| -> Result<()> { panic!("boom") });
        }));
        assert!(panicked.is_err());
        assert_eq!(wait(&store), 1234, "restored even when f panics");
    }

    #[test]
    fn on_disk_store_uses_wal_with_normal_sync() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(&dir.path().join("wsx.db")).unwrap();
        let mode: String = store
            .conn
            .pragma_query_value(None, "journal_mode", |r| r.get(0))
            .unwrap();
        // 1 = NORMAL.
        let sync: i64 = store
            .conn
            .pragma_query_value(None, "synchronous", |r| r.get(0))
            .unwrap();
        assert_eq!((mode.as_str(), sync), ("wal", 1));
    }

    /// Every hook call and widget poll opens the store, so an open of a
    /// database that is already current must not commit anything: on a slow
    /// disk each commit holds the write lock the dashboard is waiting on.
    #[test]
    fn opening_a_current_database_commits_nothing() {
        let dir = tempfile::TempDir::new().unwrap();
        let db = dir.path().join("wsx.db");
        let first = Store::open(&db).unwrap();
        let v0 = first.data_version().unwrap();
        let _second = Store::open(&db).unwrap();
        assert_eq!(
            first.data_version().unwrap(),
            v0,
            "a second open must not commit"
        );
    }
}
