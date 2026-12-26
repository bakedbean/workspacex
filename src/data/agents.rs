//! Roster of agent instances attached to a workspace.
//!
//! An *agent instance* is one agent attached to a workspace. The workspace's
//! original (creation-time) agent is its primary instance; additional agents
//! — including duplicates of the same kind — are non-primary instances.

use crate::data::store::{AgentInstanceId, Store, WorkspaceId, now_ms};
use crate::error::Result;
use crate::pty::session::AgentKind;
use rusqlite::OptionalExtension;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentInstance {
    pub id: AgentInstanceId,
    pub workspace_id: WorkspaceId,
    pub agent: AgentKind,
    pub ordinal: i64,
    pub is_primary: bool,
    pub session_ref: Option<String>,
    /// The harness's own session identity for this instance, used to resume
    /// exactly this instance's conversation on respawn: a session id
    /// (Claude: from hooks; Codex: from notify; pi: minted by wsx) or a
    /// session file path (omp: from its terminal breadcrumb). `None` until
    /// known; never set for Hermes. See `app::spawn::recorded_resume_id`.
    pub agent_session_id: Option<String>,
    pub created_at: i64,
}

/// The single source of truth for an instance's display/address name.
/// `ordinal` is 1-based; the first instance of a kind (ordinal 1, and
/// defensively anything < 1) gets the bare agent name, while ordinal >= 2
/// gets a `name#N` suffix.
/// The footer, the `wsx agent send` CLI, and delivered message banners all
/// call this so they cannot disagree about what "claude#2" is called.
pub fn instance_label(agent: AgentKind, ordinal: i64) -> String {
    if ordinal <= 1 {
        agent.display_name().to_string()
    } else {
        format!("{}#{}", agent.display_name(), ordinal)
    }
}

impl AgentInstance {
    pub fn label(&self) -> String {
        instance_label(self.agent, self.ordinal)
    }
}

fn row_to_instance(r: &rusqlite::Row) -> rusqlite::Result<AgentInstance> {
    Ok(AgentInstance {
        id: AgentInstanceId(r.get(0)?),
        workspace_id: WorkspaceId(r.get(1)?),
        agent: AgentKind::from_str_or_default(Some(&r.get::<_, String>(2)?)),
        ordinal: r.get(3)?,
        is_primary: r.get::<_, i64>(4)? != 0,
        session_ref: r.get(5)?,
        created_at: r.get(6)?,
        agent_session_id: r.get(7)?,
    })
}

impl Store {
    /// All instances for a workspace, primary first then by creation time.
    pub fn workspace_agents(&self, ws: WorkspaceId) -> Result<Vec<AgentInstance>> {
        let mut stmt = self.conn().prepare_cached(
            "SELECT id, workspace_id, agent, ordinal, is_primary, session_ref, created_at, agent_session_id
             FROM workspace_agents WHERE workspace_id = ?1
             ORDER BY is_primary DESC, created_at ASC, id ASC",
        )?;
        let rows = stmt.query_map([ws.0], row_to_instance)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Every instance in the database, grouped by workspace. Each group is
    /// ordered exactly like `workspace_agents`: primary first, then by
    /// creation time. One statement for the whole table — the dashboard
    /// refreshes this per `App::refresh`, not per frame, so a per-workspace
    /// query in a loop would be needless I/O.
    pub fn all_workspace_agents(
        &self,
    ) -> Result<std::collections::HashMap<WorkspaceId, Vec<AgentInstance>>> {
        let mut stmt = self.conn().prepare(
            "SELECT id, workspace_id, agent, ordinal, is_primary, session_ref, created_at, agent_session_id
             FROM workspace_agents
             ORDER BY workspace_id ASC, is_primary DESC, created_at ASC, id ASC",
        )?;
        let rows = stmt.query_map([], row_to_instance)?;
        let mut map: std::collections::HashMap<WorkspaceId, Vec<AgentInstance>> =
            std::collections::HashMap::new();
        for row in rows {
            let inst = row?;
            map.entry(inst.workspace_id).or_default().push(inst);
        }
        Ok(map)
    }

    /// Add a non-primary instance, computing the next ordinal for its kind.
    pub fn add_workspace_agent(&self, ws: WorkspaceId, agent: AgentKind) -> Result<AgentInstance> {
        // The MAX(ordinal)+1 SELECT and the INSERT are two statements. The TUI
        // is single-threaded and the CLI is the only other writer, so a race is
        // unlikely; the UNIQUE(workspace_id, agent, ordinal) constraint is the
        // backstop and would surface a clean error (not a panic) on collision.
        let next: i64 = self.conn().query_row(
            "SELECT COALESCE(MAX(ordinal), 0) + 1 FROM workspace_agents
             WHERE workspace_id = ?1 AND agent = ?2",
            rusqlite::params![ws.0, agent.store_value()],
            |r| r.get(0),
        )?;
        let now = now_ms();
        self.conn().execute(
            "INSERT INTO workspace_agents (workspace_id, agent, ordinal, is_primary, created_at)
             VALUES (?1, ?2, ?3, 0, ?4)",
            rusqlite::params![ws.0, agent.store_value(), next, now],
        )?;
        Ok(AgentInstance {
            id: AgentInstanceId(self.conn().last_insert_rowid()),
            workspace_id: ws,
            agent,
            ordinal: next,
            is_primary: false,
            session_ref: None,
            agent_session_id: None,
            created_at: now,
        })
    }

    /// Add a non-primary instance under the label it has on another machine.
    pub fn add_agent_with_ordinal(
        &self,
        ws: WorkspaceId,
        agent: AgentKind,
        ordinal: i64,
    ) -> Result<AgentInstanceId> {
        self.conn().execute(
            "INSERT INTO workspace_agents (workspace_id, agent, ordinal, is_primary, created_at)
             VALUES (?1, ?2, ?3, 0, ?4)",
            rusqlite::params![ws.0, agent.store_value(), ordinal, now_ms()],
        )?;
        Ok(AgentInstanceId(self.conn().last_insert_rowid()))
    }

    /// Seed the primary instance for a freshly created workspace.
    pub fn add_primary_agent(
        &self,
        ws: WorkspaceId,
        agent: AgentKind,
        created_at: i64,
    ) -> Result<AgentInstance> {
        self.conn().execute(
            "INSERT INTO workspace_agents (workspace_id, agent, ordinal, is_primary, created_at)
             VALUES (?1, ?2, 1, 1, ?3)",
            rusqlite::params![ws.0, agent.store_value(), created_at],
        )?;
        Ok(AgentInstance {
            id: AgentInstanceId(self.conn().last_insert_rowid()),
            workspace_id: ws,
            agent,
            ordinal: 1,
            is_primary: true,
            session_ref: None,
            agent_session_id: None,
            created_at,
        })
    }

    pub fn remove_workspace_agent(&self, id: AgentInstanceId) -> Result<()> {
        // One IMMEDIATE transaction: a concurrent status hook for this agent
        // either lands before (and is cleared here) or after (and finds the
        // agent gone, so it cannot write an orphan row).
        let tx = rusqlite::Transaction::new_unchecked(
            self.conn(),
            rusqlite::TransactionBehavior::Immediate,
        )?;
        // Clear any inbox rows targeting this instance first: agent_messages
        // has an FK (target_agent_id -> workspace_agents.id) with no cascade,
        // and delivered messages are retained, so the row delete below would
        // FK-violate once any message had ever been sent to this agent. The
        // `IN (... WHERE is_primary = 0)` guard mirrors the row delete's
        // own guard so a primary's inbox is never wiped.
        tx.execute(
            "DELETE FROM agent_messages WHERE target_agent_id = ?1
             AND ?1 IN (SELECT id FROM workspace_agents WHERE is_primary = 0)",
            [id.0],
        )?;
        let ws: Option<i64> = tx
            .query_row(
                "SELECT workspace_id FROM workspace_agents WHERE id = ?1 AND is_primary = 0",
                [id.0],
                |r| r.get(0),
            )
            .optional()?;
        // Only deletes non-primary rows.
        let deleted = tx.execute(
            "DELETE FROM workspace_agents WHERE id = ?1 AND is_primary = 0",
            [id.0],
        )?;
        if deleted == 0 {
            let exists: i64 = tx.query_row(
                "SELECT count(*) FROM workspace_agents WHERE id = ?1",
                [id.0],
                |r| r.get(0),
            )?;
            return Err(crate::error::Error::UserInput(if exists == 0 {
                "agent not found".into()
            } else {
                "cannot remove the primary agent".into()
            }));
        }
        // The removed agent's status must stop counting toward the
        // workspace's derived row (it may have been the `blocked` one).
        if let Some(ws) = ws {
            tx.execute("DELETE FROM agent_status WHERE agent_id = ?1", [id.0])?;
            crate::data::status::rederive_workspace_status(&tx, WorkspaceId(ws))?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn set_instance_session_ref(&self, id: AgentInstanceId, session_ref: &str) -> Result<()> {
        let n = self.conn().execute(
            "UPDATE workspace_agents SET session_ref = ?1 WHERE id = ?2",
            rusqlite::params![session_ref, id.0],
        )?;
        if n == 0 {
            return Err(crate::error::Error::UserInput("agent not found".into()));
        }
        Ok(())
    }

    /// Clear an instance's tmux `session_ref` back to NULL. Called when a
    /// workspace is unshared via the TUI: after the direct respawn (or after
    /// killing a detached-but-alive tmux session), the stored name no longer
    /// addresses anything, so it must not linger and be reused.
    pub fn clear_instance_session_ref(&self, id: AgentInstanceId) -> Result<()> {
        self.conn().execute(
            "UPDATE workspace_agents SET session_ref = NULL WHERE id = ?1",
            [id.0],
        )?;
        Ok(())
    }

    /// Record the harness session id an instance's hooks reported. Overwrites
    /// any earlier value: the newest report is the conversation the instance
    /// is actually in (a `/clear` or in-session resume moves it).
    pub fn set_instance_agent_session(&self, id: AgentInstanceId, session_id: &str) -> Result<()> {
        let n = self.conn().execute(
            "UPDATE workspace_agents SET agent_session_id = ?1 WHERE id = ?2",
            rusqlite::params![session_id, id.0],
        )?;
        if n == 0 {
            return Err(crate::error::Error::UserInput("agent not found".into()));
        }
        Ok(())
    }

    /// Whether any *other* instance already claims `name` as its `session_ref`.
    /// Used by the tmux-name derivation to disambiguate first-spawn collisions:
    /// distinct workspaces can sanitize to the same base name (repo `a` + ws
    /// `b-c` vs repo `a-b` + ws `c`), and without this check `tmux new-session
    /// -A` would silently attach to the wrong agent/worktree.
    pub fn session_ref_in_use(&self, name: &str, exclude: AgentInstanceId) -> Result<bool> {
        let n: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM workspace_agents WHERE session_ref = ?1 AND id != ?2",
            rusqlite::params![name, exclude.0],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// Resolve a label like "claude" or "claude#2" to an instance id.
    ///
    /// The reserved label `primary` resolves to the workspace's primary
    /// instance. A caller addressing *another* workspace cannot run
    /// `wsx agent list` against it to discover labels, so `primary` gives it a
    /// name that is always correct for a freshly created workspace (exactly one
    /// agent, and it is primary). No `AgentKind::display_name()` is `primary`,
    /// so the alias cannot shadow a real label.
    pub fn resolve_instance_label(
        &self,
        ws: WorkspaceId,
        label: &str,
    ) -> Result<Option<AgentInstanceId>> {
        if label == "primary" {
            return self.primary_instance_id(ws);
        }
        Ok(self
            .workspace_agents(ws)?
            .into_iter()
            .find(|i| i.label() == label)
            .map(|i| i.id))
    }

    /// A single instance by its id.
    pub fn workspace_agents_by_id(&self, id: AgentInstanceId) -> Result<Option<AgentInstance>> {
        let mut stmt = self.conn().prepare_cached(
            "SELECT id, workspace_id, agent, ordinal, is_primary, session_ref, created_at, agent_session_id
             FROM workspace_agents WHERE id = ?1",
        )?;
        let r = stmt.query_row([id.0], row_to_instance).optional()?;
        Ok(r)
    }

    /// The primary instance id for a workspace.
    pub fn primary_instance_id(&self, ws: WorkspaceId) -> Result<Option<AgentInstanceId>> {
        let mut stmt = self.conn().prepare_cached(
            "SELECT id FROM workspace_agents WHERE workspace_id = ?1 AND is_primary = 1",
        )?;
        Ok(stmt
            .query_row([ws.0], |r| r.get::<_, i64>(0))
            .optional()?
            .map(AgentInstanceId))
    }
}

#[cfg(test)]
mod store_tests {
    use super::*;
    use crate::data::store::{NewWorkspace, Store, WorkspaceId};

    fn seed_ws_with_primary(store: &Store) -> WorkspaceId {
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "wsx")
            .unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "w1",
                branch: "wsx/w1",
                worktree_path: std::path::Path::new("/tmp/r/w1"),
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        store.add_primary_agent(ws, AgentKind::Claude, 1).unwrap();
        ws
    }

    #[test]
    fn add_then_list_computes_ordinals_and_labels() {
        let store = Store::open_in_memory().unwrap();
        let ws = seed_ws_with_primary(&store);
        let second = store.add_workspace_agent(ws, AgentKind::Claude).unwrap();
        let codex = store.add_workspace_agent(ws, AgentKind::Codex).unwrap();
        assert_eq!(second.ordinal, 2);
        assert_eq!(second.label(), "claude#2");
        assert_eq!(codex.ordinal, 1);
        assert_eq!(codex.label(), "codex");

        let all = store.workspace_agents(ws).unwrap();
        assert_eq!(all.len(), 3);
        assert!(all[0].is_primary); // primary first
    }

    #[test]
    fn remove_refuses_primary_but_removes_others() {
        let store = Store::open_in_memory().unwrap();
        let ws = seed_ws_with_primary(&store);
        let primary = store.workspace_agents(ws).unwrap()[0].id;
        assert!(store.remove_workspace_agent(primary).is_err());

        let added = store.add_workspace_agent(ws, AgentKind::Pi).unwrap();
        store.remove_workspace_agent(added.id).unwrap();
        assert_eq!(store.workspace_agents(ws).unwrap().len(), 1);
    }

    #[test]
    fn remove_agent_with_messages_does_not_fk_violate() {
        // agent_messages.target_agent_id FKs to workspace_agents.id (no cascade)
        // and delivered messages are retained, so removing an agent that has
        // ever received a message must clear those rows first.
        let store = Store::open_in_memory().unwrap();
        let ws = seed_ws_with_primary(&store);
        let added = store.add_workspace_agent(ws, AgentKind::Codex).unwrap();
        store.enqueue_message(ws, added.id, None, "ping").unwrap();
        // Would FK-violate without the inbox cleanup in remove_workspace_agent.
        store.remove_workspace_agent(added.id).unwrap();
        assert_eq!(store.workspace_agents(ws).unwrap().len(), 1);
        assert!(store.undelivered_messages().unwrap().is_empty());
    }

    #[test]
    fn duplicate_primary_is_rejected_by_unique_index() {
        // The partial unique index enforces exactly one primary per workspace.
        let store = Store::open_in_memory().unwrap();
        let ws = seed_ws_with_primary(&store); // already has one primary
        assert!(store.add_primary_agent(ws, AgentKind::Codex, 1).is_err());
    }

    #[test]
    fn resolve_label_and_primary_id() {
        let store = Store::open_in_memory().unwrap();
        let ws = seed_ws_with_primary(&store);
        let second = store.add_workspace_agent(ws, AgentKind::Claude).unwrap();
        assert_eq!(
            store.resolve_instance_label(ws, "claude#2").unwrap(),
            Some(second.id)
        );
        assert_eq!(store.resolve_instance_label(ws, "nope").unwrap(), None);
        assert!(store.primary_instance_id(ws).unwrap().is_some());
    }

    #[test]
    fn resolve_primary_alias_returns_the_primary_instance() {
        let store = Store::open_in_memory().unwrap();
        let ws = seed_ws_with_primary(&store);
        // A second claude exists so `primary` cannot match by kind alone.
        let second = store.add_workspace_agent(ws, AgentKind::Claude).unwrap();
        let primary = store.primary_instance_id(ws).unwrap().unwrap();
        assert_ne!(primary, second.id);
        assert_eq!(
            store.resolve_instance_label(ws, "primary").unwrap(),
            Some(primary)
        );
        // The alias must not shadow ordinary labels.
        assert_eq!(
            store.resolve_instance_label(ws, "claude").unwrap(),
            Some(primary)
        );
        assert_eq!(
            store.resolve_instance_label(ws, "claude#2").unwrap(),
            Some(second.id)
        );
    }

    #[test]
    fn primary_alias_is_agent_kind_agnostic() {
        // The alias must work when the primary is not a claude — the sender
        // of a handoff does not know the target workspace's agent kind.
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r2"), "r2", "wsx")
            .unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "w2",
                branch: "wsx/w2",
                worktree_path: std::path::Path::new("/tmp/r2/w2"),
                yolo: false,
                agent: AgentKind::Hermes,
                shared: false,
            })
            .unwrap();
        let p = store.add_primary_agent(ws, AgentKind::Hermes, 1).unwrap();
        assert_eq!(
            store.resolve_instance_label(ws, "primary").unwrap(),
            Some(p.id)
        );
        assert_eq!(store.resolve_instance_label(ws, "claude").unwrap(), None);
    }

    #[test]
    fn no_agent_kind_shadows_the_primary_alias() {
        // `resolve_instance_label` reserves "primary"; nothing enforces that
        // no `AgentKind::display_name()` collides with it. If a future kind
        // were ever named "primary" it would silently shadow a real label.
        for kind in AgentKind::ALL {
            assert_ne!(
                kind.display_name(),
                "primary",
                "{kind:?} must not be named 'primary'"
            );
        }
    }

    #[test]
    fn remove_nonexistent_agent_errors() {
        let store = Store::open_in_memory().unwrap();
        let _ = seed_ws_with_primary(&store);
        assert!(store.remove_workspace_agent(AgentInstanceId(9999)).is_err());
    }

    #[test]
    fn set_session_ref_on_unknown_id_errors() {
        let store = Store::open_in_memory().unwrap();
        let _ = seed_ws_with_primary(&store);
        assert!(
            store
                .set_instance_session_ref(AgentInstanceId(9999), "x")
                .is_err()
        );
    }

    #[test]
    fn set_session_ref_persists() {
        let store = Store::open_in_memory().unwrap();
        let ws = seed_ws_with_primary(&store);
        let added = store.add_workspace_agent(ws, AgentKind::Codex).unwrap();
        store
            .set_instance_session_ref(added.id, "sess-123")
            .unwrap();
        let reloaded = store
            .workspace_agents(ws)
            .unwrap()
            .into_iter()
            .find(|i| i.id == added.id)
            .unwrap();
        assert_eq!(reloaded.session_ref.as_deref(), Some("sess-123"));
    }

    #[test]
    fn set_agent_session_persists_and_overwrites() {
        let store = Store::open_in_memory().unwrap();
        let ws = seed_ws_with_primary(&store);
        let added = store.add_workspace_agent(ws, AgentKind::Claude).unwrap();
        assert_eq!(
            added.agent_session_id, None,
            "unreported until a hook lands"
        );
        store
            .set_instance_agent_session(added.id, "aaaa-1111")
            .unwrap();
        store
            .set_instance_agent_session(added.id, "bbbb-2222")
            .unwrap();
        let reloaded = store.workspace_agents_by_id(added.id).unwrap().unwrap();
        assert_eq!(reloaded.agent_session_id.as_deref(), Some("bbbb-2222"));
        // The list query carries it too, and the primary is untouched.
        let all = store.workspace_agents(ws).unwrap();
        let primary = all.iter().find(|a| a.is_primary).unwrap();
        assert_eq!(primary.agent_session_id, None);
        assert_eq!(
            all.iter()
                .find(|a| a.id == added.id)
                .unwrap()
                .agent_session_id
                .as_deref(),
            Some("bbbb-2222")
        );
    }

    #[test]
    fn set_agent_session_on_unknown_id_errors() {
        let store = Store::open_in_memory().unwrap();
        assert!(
            store
                .set_instance_agent_session(AgentInstanceId(9999), "x")
                .is_err()
        );
    }

    #[test]
    fn clear_session_ref_resets_to_null() {
        let store = Store::open_in_memory().unwrap();
        let ws = seed_ws_with_primary(&store);
        let added = store.add_workspace_agent(ws, AgentKind::Codex).unwrap();
        store.set_instance_session_ref(added.id, "sess-9").unwrap();
        store.clear_instance_session_ref(added.id).unwrap();
        let reloaded = store
            .workspace_agents(ws)
            .unwrap()
            .into_iter()
            .find(|i| i.id == added.id)
            .unwrap();
        assert_eq!(reloaded.session_ref, None);
        // Clearing a never-set / unknown id is a no-op, not an error.
        store
            .clear_instance_session_ref(AgentInstanceId(9999))
            .unwrap();
    }

    #[test]
    fn session_ref_in_use_detects_other_claimants_and_excludes_self() {
        let store = Store::open_in_memory().unwrap();
        let ws = seed_ws_with_primary(&store);
        let a = store.add_workspace_agent(ws, AgentKind::Codex).unwrap();
        let b = store.add_workspace_agent(ws, AgentKind::Claude).unwrap();
        store.set_instance_session_ref(a.id, "wsx-r-w").unwrap();
        // `b` derives the same name: `a` already owns it.
        assert!(store.session_ref_in_use("wsx-r-w", b.id).unwrap());
        // Excluding the owner itself reports "free" (so a re-spawn of `a`
        // sees its own name as available, not a collision).
        assert!(!store.session_ref_in_use("wsx-r-w", a.id).unwrap());
        // A name nobody claims is free.
        assert!(!store.session_ref_in_use("wsx-r-other", b.id).unwrap());
    }

    #[test]
    fn workspace_agents_by_id_returns_instance_or_none() {
        let store = Store::open_in_memory().unwrap();
        let ws = seed_ws_with_primary(&store);
        let added = store.add_workspace_agent(ws, AgentKind::Codex).unwrap();
        let got = store.workspace_agents_by_id(added.id).unwrap().unwrap();
        assert_eq!(got.id, added.id);
        assert_eq!(got.agent, AgentKind::Codex);
        assert!(!got.is_primary);
        assert!(
            store
                .workspace_agents_by_id(AgentInstanceId(9999))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn add_primary_agent_seeds_single_primary() {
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
                agent: AgentKind::Hermes,
                shared: false,
            })
            .unwrap();
        store.add_primary_agent(ws, AgentKind::Hermes, 1).unwrap();
        let all = store.workspace_agents(ws).unwrap();
        assert_eq!(all.len(), 1);
        assert!(all[0].is_primary);
        assert_eq!(all[0].agent, AgentKind::Hermes);
    }

    #[test]
    fn all_workspace_agents_groups_by_workspace_and_keeps_primary_first() {
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "wsx")
            .unwrap();
        let mk = |name: &str| {
            store
                .insert_workspace(&NewWorkspace {
                    repo_id: repo,
                    name,
                    branch: name,
                    worktree_path: &std::path::PathBuf::from(format!("/tmp/r/{name}")),
                    yolo: false,
                    agent: AgentKind::Claude,
                    shared: false,
                })
                .unwrap()
        };
        let ws_a = mk("a");
        let ws_b = mk("b");
        store.add_primary_agent(ws_a, AgentKind::Claude, 1).unwrap();
        store.add_workspace_agent(ws_a, AgentKind::Codex).unwrap();
        store.add_primary_agent(ws_b, AgentKind::Pi, 1).unwrap();

        let map = store.all_workspace_agents().unwrap();

        // Grouped per workspace.
        assert_eq!(map.get(&ws_a).map(|v| v.len()), Some(2));
        assert_eq!(map.get(&ws_b).map(|v| v.len()), Some(1));
        // Primary first, then creation order — same contract as workspace_agents().
        let a = &map[&ws_a];
        assert!(a[0].is_primary, "primary must sort first");
        assert_eq!(a[0].agent, AgentKind::Claude);
        assert_eq!(a[1].agent, AgentKind::Codex);
        assert!(!a[1].is_primary);
        // Matches the per-workspace query exactly.
        assert_eq!(store.workspace_agents(ws_a).unwrap(), *a);
    }

    #[test]
    fn all_workspace_agents_omits_workspaces_with_no_instances() {
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "wsx")
            .unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "lonely",
                branch: "lonely",
                worktree_path: std::path::Path::new("/tmp/r/w"),
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        assert!(!store.all_workspace_agents().unwrap().contains_key(&ws));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_label_omits_suffix_for_first_and_adds_for_rest() {
        // ordinal < 1 collapses to the bare name (locks in the `<= 1`
        // boundary against a future refactor to `== 1`).
        assert_eq!(instance_label(AgentKind::Claude, 0), "claude");
        assert_eq!(instance_label(AgentKind::Claude, 1), "claude");
        assert_eq!(instance_label(AgentKind::Claude, 2), "claude#2");
        assert_eq!(instance_label(AgentKind::Codex, 3), "codex#3");
    }
}
