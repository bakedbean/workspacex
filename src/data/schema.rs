//! Database schema: table DDL and the forward-only migration ladder.
//!
//! `migrate()` runs on every `Store::open` / `open_in_memory`, and returns
//! without writing when `user_version` is already `SCHEMA_VERSION`. Every
//! process opens the store (each hook call, each widget poll), so on a slow
//! disk a no-op open that still committed would hold the write lock for
//! seconds. Below that, the steps past the stored version run in one
//! IMMEDIATE transaction: two processes upgrading at once (the TUI and a hook)
//! take turns, and the second re-reads the version under the lock and finds
//! nothing left to do; a crash rolls the whole upgrade back. Steps stay
//! idempotent anyway — column-adds via `add_column_if_missing`, schema batches
//! via `CREATE TABLE IF NOT EXISTS` — as a cheap guard against a database
//! whose version and schema disagree. Lives in its own module so the query
//! methods in `store.rs` aren't buried under the DDL.

use crate::data::store::Store;
use crate::error::Result;

/// The `user_version` the last step of `migrate()` sets. Bump it with each
/// new step.
pub(crate) const SCHEMA_VERSION: i64 = 42;

impl Store {
    pub(crate) fn migrate(&self) -> Result<()> {
        let v: i64 = self
            .conn()
            .query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if v >= SCHEMA_VERSION {
            return Ok(());
        }
        let tx = rusqlite::Transaction::new_unchecked(
            self.conn(),
            rusqlite::TransactionBehavior::Immediate,
        )?;
        // Another process may have upgraded while we waited for the lock.
        let v: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        self.upgrade_from(v)?;
        tx.commit()?;
        Ok(())
    }

    /// Run every step past `v`. Called only inside `migrate`'s transaction.
    fn upgrade_from(&self, v: i64) -> Result<()> {
        if v >= SCHEMA_VERSION {
            return Ok(());
        }
        if v < 1 {
            self.conn().execute_batch(SCHEMA_V1)?;
        }
        if v < 2 {
            self.conn().execute_batch(SCHEMA_V2_SETTINGS)?;
            self.add_column_if_missing("repos", "custom_instructions", "custom_instructions TEXT")?;
            self.conn().execute("PRAGMA user_version = 2", [])?;
        }
        if v < 3 {
            self.add_column_if_missing("repos", "setup_script", "setup_script TEXT")?;
            self.add_column_if_missing("repos", "archive_script", "archive_script TEXT")?;
            self.conn().execute("PRAGMA user_version = 3", [])?;
        }
        if v < 4 {
            self.add_column_if_missing("workspaces", "yolo", "yolo INTEGER NOT NULL DEFAULT 0")?;
            self.conn().execute("PRAGMA user_version = 4", [])?;
        }
        if v < 5 {
            self.add_column_if_missing("repos", "pinned_commands", "pinned_commands TEXT")?;
            self.conn().execute("PRAGMA user_version = 5", [])?;
        }
        if v < 6 {
            self.add_column_if_missing("repos", "related_repos", "related_repos TEXT")?;
            self.conn().execute("PRAGMA user_version = 6", [])?;
        }
        if v < 7 {
            self.add_column_if_missing("repos", "base_branch", "base_branch TEXT")?;
            self.conn().execute("PRAGMA user_version = 7", [])?;
        }
        if v < 8 {
            self.conn().execute_batch(SCHEMA_V8_ACTIVITY_BUCKETS)?;
            self.conn().execute("PRAGMA user_version = 8", [])?;
        }
        if v < 9 {
            self.add_column_if_missing(
                "workspaces",
                "agent",
                "agent TEXT NOT NULL DEFAULT 'claude'",
            )?;
            self.conn().execute("PRAGMA user_version = 9", [])?;
        }
        if v < 10 {
            self.conn().execute_batch(SCHEMA_V10_WORKSPACE_LAYOUTS)?;
            self.conn().execute("PRAGMA user_version = 10", [])?;
        }
        if v < 11 {
            self.add_column_if_missing("repos", "detail_bar_config", "detail_bar_config TEXT")?;
            self.conn().execute("PRAGMA user_version = 11", [])?;
        }
        if v < 12 {
            self.conn().execute_batch(SCHEMA_V12_MULTI_AGENT)?;
            // Backfill one primary instance row per existing workspace from the
            // denormalized workspaces.agent column.
            self.conn().execute(
                "INSERT OR IGNORE INTO workspace_agents \
                     (workspace_id, agent, ordinal, is_primary, created_at)
                 SELECT id, agent, 1, 1, created_at FROM workspaces",
                [],
            )?;
            self.conn().execute("PRAGMA user_version = 12", [])?;
        }
        if v < 13 {
            self.add_column_if_missing("repos", "chronology_config", "chronology_config TEXT")?;
            self.conn().execute("PRAGMA user_version = 13", [])?;
        }
        if v < 14 {
            let has_col: i64 = self.conn().query_row(
                "SELECT count(*) FROM pragma_table_info('repos') WHERE name = 'sort_order'",
                [],
                |r| r.get(0),
            )?;
            if has_col == 0 {
                // Add the column and seed initial ranks together (`migrate`'s
                // transaction makes them atomic): with the column present but
                // unseeded, the seed would never run again, every repo would
                // stay at sort_order=0, and swaps (which preserve the value
                // set) would all be no-ops.
                self.conn().execute(
                    "ALTER TABLE repos ADD COLUMN sort_order INTEGER NOT NULL DEFAULT 0",
                    [],
                )?;
                // Seed a unique, deterministic alphabetical rank (case-insensitive,
                // id as tiebreak) for repos that predate this column. Stays inside
                // the column-creation guard so re-runs never clobber the user's
                // manual ordering.
                self.conn().execute(
                    "UPDATE repos SET sort_order = (\
                         SELECT COUNT(*) FROM repos r2 \
                         WHERE LOWER(r2.name) < LOWER(repos.name) \
                            OR (LOWER(r2.name) = LOWER(repos.name) AND r2.id < repos.id)\
                     )",
                    [],
                )?;
            }
            self.conn().execute("PRAGMA user_version = 14", [])?;
        }
        if v < 15 {
            self.conn().execute_batch(SCHEMA_V15_WORKSPACE_STATUS)?;
            self.conn().execute("PRAGMA user_version = 15", [])?;
        }
        if v < 16 {
            self.add_column_if_missing(
                "workspaces",
                "shared",
                "shared INTEGER NOT NULL DEFAULT 0",
            )?;
            self.conn().execute("PRAGMA user_version = 16", [])?;
        }
        if v < 17 {
            self.conn().execute_batch(SCHEMA_V17_WORKSPACE_RECAP)?;
            self.conn().execute("PRAGMA user_version = 17", [])?;
        }
        if v < 18 {
            self.conn().execute_batch(SCHEMA_V18_SCM_CACHE)?;
            self.conn().execute("PRAGMA user_version = 18", [])?;
        }
        if v < 19 {
            self.add_column_if_missing("scm_cache", "pr_url", "pr_url TEXT")?;
            self.add_column_if_missing("scm_cache", "git_fetched_at", "git_fetched_at INTEGER")?;
            self.conn().execute("PRAGMA user_version = 19", [])?;
        }
        if v < 20 {
            self.add_column_if_missing("workspace_recap", "goal_short", "goal_short TEXT")?;
            self.add_column_if_missing("workspace_recap", "state_short", "state_short TEXT")?;
            self.add_column_if_missing("workspace_recap", "next_short", "next_short TEXT")?;
            self.conn().execute("PRAGMA user_version = 20", [])?;
        }
        if v < 21 {
            self.add_column_if_missing("scm_cache", "pr_review", "pr_review TEXT")?;
            self.conn().execute("PRAGMA user_version = 21", [])?;
        }
        if v < 22 {
            // Per-workspace dashboard name color: an xterm-256 palette index,
            // NULL for "use the theme default". Nullable with no DEFAULT so the
            // absence of a choice stays distinguishable from picking color 0.
            self.add_column_if_missing("workspaces", "name_color", "name_color INTEGER")?;
            self.conn().execute("PRAGMA user_version = 22", [])?;
        }
        if v < 23 {
            // Unresolved review-thread count for the PR. NULL means "never
            // fetched / couldn't fetch", distinct from 0 — every conversation
            // resolved — which renders as no number either way.
            self.add_column_if_missing("scm_cache", "pr_unresolved", "pr_unresolved INTEGER")?;
            self.conn().execute("PRAGMA user_version = 23", [])?;
        }
        if v < 24 {
            // The agent harness's own session id for this instance (Claude: the
            // `session_id` its hooks report). Lets a respawn resume THIS
            // instance's conversation by id instead of `--continue`, which
            // cannot tell two agents sharing one worktree apart. NULL until the
            // harness reports one; never a tmux name (that is `session_ref`).
            self.add_column_if_missing(
                "workspace_agents",
                "agent_session_id",
                "agent_session_id TEXT",
            )?;
            self.conn().execute("PRAGMA user_version = 24", [])?;
        }
        if v < 25 {
            // Why a message was retired without ever reaching the agent (its
            // binary is not installed). `delivered_at` is still set on those
            // rows so the drain stops retrying them; this column is what lets
            // `wsx agent messages` report them as dropped rather than delivered.
            self.add_column_if_missing("agent_messages", "drop_reason", "drop_reason TEXT")?;
            self.conn().execute("PRAGMA user_version = 25", [])?;
        }
        if v < 26 {
            // Per-agent status. `workspace_status` stays as the derived,
            // workspace-level row every dashboard reads; `agent_status` holds
            // what each instance last reported (see `data::status`). Create +
            // backfill only when the table is new: re-running the backfill
            // would copy a peer-derived workspace row onto a primary that
            // never reported it.
            if !has_agent_status_table(self.conn())? {
                self.conn().execute_batch(SCHEMA_V26_AGENT_STATUS)?;
                // Before this table existed every push landed on the one
                // workspace row, and the primary is the agent it described.
                self.conn().execute(
                    "INSERT INTO agent_status \
                         (agent_id, workspace_id, state, message, source, reported_at) \
                     SELECT a.id, s.workspace_id, s.state, s.message, s.source, s.reported_at \
                     FROM workspace_status s \
                     JOIN workspace_agents a \
                       ON a.workspace_id = s.workspace_id AND a.is_primary = 1",
                    [],
                )?;
            }
            self.conn().execute("PRAGMA user_version = 26", [])?;
        }
        if v < 27 {
            // Set once a turn-end hook has confirmed a model-pushed status
            // (see `data::status::merge_hook`): the next turn-end replaces it.
            // Every full-row write (`INSERT OR REPLACE`, including an older
            // binary's) resets it to 0 by omission.
            for table in ["agent_status", "workspace_status"] {
                self.add_column_if_missing(
                    table,
                    "turn_ended",
                    "turn_ended INTEGER NOT NULL DEFAULT 0",
                )?;
            }
            self.conn().execute("PRAGMA user_version = 27", [])?;
        }
        if v < 28 {
            self.conn().execute_batch(SCHEMA_V28_SHARE_REQUESTS)?;
            self.conn().execute("PRAGMA user_version = 28", [])?;
        }
        if v < 29 {
            self.add_column_if_missing("repos", "hide_rules", "hide_rules TEXT")?;
            self.conn().execute("PRAGMA user_version = 29", [])?;
        }
        if v < 30 {
            self.conn().execute_batch(SCHEMA_V30_WORKSPACE_TAGS)?;
            self.conn().execute("PRAGMA user_version = 30", [])?;
        }
        if v < 31 {
            self.conn().execute_batch(SCHEMA_V31_SERIES)?;
            self.conn().execute("PRAGMA user_version = 31", [])?;
        }
        if v < 32 {
            // Human conversation-comment count on the PR. NULL means never
            // fetched / couldn't fetch, distinct from 0.
            self.add_column_if_missing("scm_cache", "pr_comments", "pr_comments INTEGER")?;
            self.conn().execute("PRAGMA user_version = 32", [])?;
        }
        if v < 33 {
            // Dragged detail-bar sizes for a repo with its own layout.
            // NULL means not dragged: the bar sizes itself automatically.
            self.add_column_if_missing("repos", "detail_bar_height", "detail_bar_height INTEGER")?;
            self.add_column_if_missing("repos", "detail_bar_widths", "detail_bar_widths TEXT")?;
            self.conn().execute("PRAGMA user_version = 33", [])?;
        }
        if v < 34 {
            // The repo header's own detail bar: its layout (JSON shaped
            // like `detail_bar_config`) and dragged sizes. There is no
            // global repo-header layout; NULL means the repo has none.
            self.add_column_if_missing("repos", "repo_bar_config", "repo_bar_config TEXT")?;
            self.add_column_if_missing("repos", "repo_bar_height", "repo_bar_height INTEGER")?;
            self.add_column_if_missing("repos", "repo_bar_widths", "repo_bar_widths TEXT")?;
            self.conn().execute("PRAGMA user_version = 34", [])?;
        }
        if v < 35 {
            // Whether the dashboard last saw the workspace in progress (work,
            // a live agent, recent activity), the one hide-rule fact only the
            // dashboard can know. `shared list` reads it to hide a workspace
            // the way the host's dashboard does. NULL: never recorded.
            self.add_column_if_missing(
                "workspaces",
                "hide_in_progress",
                "hide_in_progress INTEGER",
            )?;
            self.conn().execute("PRAGMA user_version = 35", [])?;
        }
        if v < 36 {
            // Stacked workspaces: the part this one is stacked on and the
            // base commit of its layer. NULL: not stacked.
            self.add_column_if_missing("series_parts", "stacked_on", "stacked_on INTEGER")?;
            self.add_column_if_missing("series_parts", "base_sha", "base_sha TEXT")?;
            self.conn().execute("PRAGMA user_version = 36", [])?;
        }
        if v < 37 {
            // How the dashboard injects a queued message: NULL is peer mail
            // (wrapped in the `[message #N …]` banner), `verbatim` is text a
            // person typed (`wsx mobile`), `keys` is raw keystrokes written
            // without a submitting Enter. See `data::messages::Delivery`.
            self.add_column_if_missing("agent_messages", "delivery", "delivery TEXT")?;
            self.conn().execute("PRAGMA user_version = 37", [])?;
        }
        if v < 38 {
            self.conn().execute_batch(SCHEMA_V38_SYNC)?;
            self.conn().execute("PRAGMA user_version = 38", [])?;
        }
        if v < 39 {
            // Ignored files a synced workspace carries, one path per line.
            self.add_column_if_missing("repos", "sync_include", "sync_include TEXT")?;
            self.conn().execute("PRAGMA user_version = 39", [])?;
        }
        if v < 40 {
            // Handing a synced workspace over: see `data::sync`.
            for (table, column, def) in [
                (
                    "workspace_sync",
                    "leaving",
                    "leaving INTEGER NOT NULL DEFAULT 0",
                ),
                ("workspace_sync", "sent", "sent TEXT"),
                ("workspace_sync", "diverged", "diverged TEXT"),
                ("workspace_sync", "alias_slug", "alias_slug TEXT"),
                ("workspace_sync", "alias_branch", "alias_branch TEXT"),
                ("sync_host", "archived_at", "archived_at INTEGER"),
            ] {
                self.add_column_if_missing(table, column, def)?;
            }
            self.conn().execute("PRAGMA user_version = 40", [])?;
        }
        if v < 41 {
            // The active machine's dashboard, as its host last heard from it.
            self.add_column_if_missing("sync_host", "seen_at", "seen_at INTEGER")?;
            self.add_column_if_missing("sync_host", "agent_state", "agent_state TEXT")?;
            self.conn().execute("PRAGMA user_version = 41", [])?;
        }
        if v < 42 {
            // A synced workspace sent back to its host: see `data::sync`.
            self.add_column_if_missing(
                "sync_host",
                "returned",
                "returned INTEGER NOT NULL DEFAULT 0",
            )?;
            self.add_column_if_missing(
                "workspace_sync",
                "resting",
                "resting INTEGER NOT NULL DEFAULT 0",
            )?;
            self.conn().execute("PRAGMA user_version = 42", [])?;
        }
        debug_assert_eq!(
            self.conn()
                .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
            SCHEMA_VERSION,
            "the last migration step must set SCHEMA_VERSION"
        );
        Ok(())
    }

    /// Add `column` to `table` only if it is not already present.
    ///
    /// Guards an `ALTER TABLE ... ADD COLUMN` behind a `pragma_table_info`
    /// existence check, so a step re-run against a schema that already has
    /// the column (a version rewound by hand or by a test) is a no-op. `column_def` is the full definition that
    /// follows `ADD COLUMN` (e.g. `"yolo INTEGER NOT NULL DEFAULT 0"`).
    ///
    /// `table`/`column_def` are interpolated into the SQL because identifiers
    /// cannot be bound; every caller passes a hardcoded literal, never user
    /// input.
    fn add_column_if_missing(&self, table: &str, column: &str, column_def: &str) -> Result<()> {
        let exists: i64 = self.conn().query_row(
            &format!("SELECT count(*) FROM pragma_table_info('{table}') WHERE name = ?1"),
            rusqlite::params![column],
            |r| r.get(0),
        )?;
        if exists == 0 {
            self.conn()
                .execute(&format!("ALTER TABLE {table} ADD COLUMN {column_def}"), [])?;
        }
        Ok(())
    }
}

fn has_agent_status_table(conn: &rusqlite::Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'agent_status'",
        [],
        |r| r.get::<_, i64>(0),
    )? > 0)
}

const SCHEMA_V1: &str = r#"
CREATE TABLE IF NOT EXISTS repos (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    name          TEXT NOT NULL,
    path          TEXT NOT NULL UNIQUE,
    branch_prefix TEXT NOT NULL DEFAULT '',
    created_at    INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS workspaces (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id        INTEGER NOT NULL REFERENCES repos(id),
    name           TEXT NOT NULL,
    branch         TEXT NOT NULL,
    worktree_path  TEXT NOT NULL UNIQUE,
    state          TEXT NOT NULL,
    setup_status   TEXT NOT NULL,
    created_at     INTEGER NOT NULL,
    yolo           INTEGER NOT NULL DEFAULT 0,
    UNIQUE(repo_id, name)
);

PRAGMA user_version = 1;
"#;

const SCHEMA_V2_SETTINGS: &str = "
CREATE TABLE IF NOT EXISTS settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
";

const SCHEMA_V8_ACTIVITY_BUCKETS: &str = "
CREATE TABLE IF NOT EXISTS activity_buckets (
    hour_epoch INTEGER PRIMARY KEY,
    max_live   INTEGER NOT NULL
);
";

const SCHEMA_V10_WORKSPACE_LAYOUTS: &str = "
CREATE TABLE IF NOT EXISTS workspace_layouts (
    anchor_workspace_id INTEGER PRIMARY KEY
        REFERENCES workspaces(id) ON DELETE CASCADE,
    tree_json TEXT NOT NULL,
    focus_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
";

const SCHEMA_V15_WORKSPACE_STATUS: &str = "
CREATE TABLE IF NOT EXISTS workspace_status (
    workspace_id INTEGER PRIMARY KEY REFERENCES workspaces(id) ON DELETE CASCADE,
    state        TEXT NOT NULL,
    message      TEXT,
    source       TEXT NOT NULL,
    reported_at  INTEGER NOT NULL
);
";

// No foreign keys, like `agent_messages`: rows are cleaned up explicitly
// (delete_workspace / remove_repo / remove_workspace_agent), and an FK to
// workspace_agents would block deleting those parent rows.
const SCHEMA_V26_AGENT_STATUS: &str = "
CREATE TABLE IF NOT EXISTS agent_status (
    agent_id     INTEGER PRIMARY KEY,
    workspace_id INTEGER NOT NULL,
    state        TEXT NOT NULL,
    message      TEXT,
    source       TEXT NOT NULL,
    reported_at  INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_agent_status_ws ON agent_status(workspace_id);
";

// Requests for the running dashboard to share a workspace and start its
// agents in tmux (see `data::share_requests`). No foreign key, like
// `agent_messages`: rows are short-lived and cleaned up explicitly.
const SCHEMA_V28_SHARE_REQUESTS: &str = "
CREATE TABLE IF NOT EXISTS share_requests (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    workspace_id INTEGER NOT NULL,
    created_at   INTEGER NOT NULL,
    claimed_at   INTEGER,
    finished_at  INTEGER,
    error        TEXT
);
";

// Synced workspaces (see `data::sync`). `workspace_sync` is this machine's
// side, `sync_host` the record a host keeps. No foreign key: `sync_host` rows
// describe workspaces that may only exist on another machine.
const SCHEMA_V38_SYNC: &str = "
CREATE TABLE IF NOT EXISTS workspace_sync (
    workspace_id INTEGER PRIMARY KEY,
    uuid         TEXT NOT NULL UNIQUE,
    host         TEXT,
    epoch        INTEGER NOT NULL,
    active       INTEGER NOT NULL,
    left_head    TEXT,
    left_work    TEXT
);
CREATE TABLE IF NOT EXISTS sync_host (
    uuid           TEXT PRIMARY KEY,
    origin         TEXT NOT NULL,
    slug           TEXT NOT NULL,
    epoch          INTEGER NOT NULL,
    active_id      TEXT,
    active_name    TEXT,
    head           TEXT,
    work           TEXT,
    bundle         TEXT,
    synced_at      INTEGER,
    requested_id   TEXT,
    requested_name TEXT,
    requested_wait INTEGER NOT NULL DEFAULT 0
);
";

const SCHEMA_V30_WORKSPACE_TAGS: &str = "
CREATE TABLE IF NOT EXISTS workspace_tags (
    workspace_id INTEGER NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    tag          TEXT NOT NULL,
    PRIMARY KEY (workspace_id, tag)
);
";

// No FK to `workspaces`: parts outlive archiving (see `data::series`).
const SCHEMA_V31_SERIES: &str = "
CREATE TABLE IF NOT EXISTS series (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id    INTEGER NOT NULL REFERENCES repos(id),
    title      TEXT,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS series_parts (
    series_id    INTEGER NOT NULL REFERENCES series(id),
    part         INTEGER NOT NULL,
    workspace_id INTEGER NOT NULL UNIQUE,
    slug         TEXT NOT NULL,
    branch       TEXT NOT NULL,
    pr_number    INTEGER,
    pr_lifecycle TEXT,
    archived_at  INTEGER,
    PRIMARY KEY (series_id, part)
);
";

const SCHEMA_V17_WORKSPACE_RECAP: &str = "
CREATE TABLE IF NOT EXISTS workspace_recap (
    workspace_id INTEGER PRIMARY KEY REFERENCES workspaces(id) ON DELETE CASCADE,
    goal         TEXT,
    state        TEXT,
    next         TEXT,
    updated_at   INTEGER NOT NULL
);
";

const SCHEMA_V18_SCM_CACHE: &str = "
CREATE TABLE IF NOT EXISTS scm_cache (
    workspace_id INTEGER PRIMARY KEY REFERENCES workspaces(id),
    pr_lifecycle TEXT,
    pr_number    INTEGER,
    dirty        INTEGER,
    additions    INTEGER,
    deletions    INTEGER,
    fetched_at   INTEGER
);
";

const SCHEMA_V12_MULTI_AGENT: &str = r#"
CREATE TABLE IF NOT EXISTS workspace_agents (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    workspace_id  INTEGER NOT NULL REFERENCES workspaces(id),
    agent         TEXT    NOT NULL,
    -- ordinal is per (workspace, agent): claude ordinal 1 and codex ordinal 1 coexist.
    ordinal       INTEGER NOT NULL,
    is_primary    INTEGER NOT NULL DEFAULT 0,
    session_ref   TEXT,
    created_at    INTEGER NOT NULL,
    UNIQUE(workspace_id, agent, ordinal)
);
CREATE INDEX IF NOT EXISTS idx_workspace_agents_ws ON workspace_agents(workspace_id);
-- Exactly one primary per workspace. The runtime assumes this (primary_instance_id
-- uses query_row); enforce it at the DB layer so a stray second primary can't be
-- inserted and cause nondeterministic resolution.
CREATE UNIQUE INDEX IF NOT EXISTS idx_workspace_agents_one_primary
    ON workspace_agents(workspace_id) WHERE is_primary = 1;

CREATE TABLE IF NOT EXISTS agent_messages (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    -- workspace_id is a denormalized filter column with NO foreign key. Message
    -- rows are cleaned up explicitly (delete_workspace / remove_repo /
    -- remove_workspace_agent) rather than by cascade: target_agent_id's FK to
    -- workspace_agents would otherwise block deleting those parent rows.
    workspace_id    INTEGER NOT NULL,
    target_agent_id INTEGER NOT NULL REFERENCES workspace_agents(id),
    from_agent_id   INTEGER,
    body            TEXT NOT NULL,
    created_at      INTEGER NOT NULL,
    delivered_at    INTEGER,
    drop_reason     TEXT,
    delivery        TEXT
);
CREATE INDEX IF NOT EXISTS idx_agent_messages_undelivered
    ON agent_messages(workspace_id) WHERE delivered_at IS NULL;
"#;
