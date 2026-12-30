//! [`App`] -- the TUI's whole mutable state, and the methods that build
//! it, refresh it from the store, and report which sessions are live.
//!
//! Selection lives in [`super::selection`] and status classification in
//! [`super::status`]; both add methods to `App` from their own files.

use super::*;

impl App {
    /// Tokens spent by the session `events` was read from, when tracked.
    pub fn usage_of(
        &self,
        events: &crate::activity::events::WorkspaceEvents,
    ) -> Option<&crate::activity::token_usage::SessionUsage> {
        self.session_usage.get(events.file_path.as_ref()?)
    }

    pub fn new(store: Store, worktree_base: PathBuf) -> Result<Self> {
        Self::build(store, worktree_base, true)
    }

    /// An `App` for a process that isn't a dashboard: skips the startup
    /// sweeps, which would disturb another process's running create.
    pub(crate) fn new_headless(store: Store, worktree_base: PathBuf) -> Result<Self> {
        Self::build(store, worktree_base, false)
    }

    fn build(store: Store, worktree_base: PathBuf, sweep: bool) -> Result<Self> {
        let theme_name = store
            .get_setting("theme")
            .ok()
            .flatten()
            .unwrap_or_default();
        let theme = crate::ui::theme::Theme::by_name(&theme_name);
        let bar_specs = crate::config::theme_file::bundled_default(&theme);
        let mut registry = crate::ui::detail_modules::Registry::new();
        crate::ui::detail_modules::register_builtins(&mut registry);
        let mut dashboard = DashboardState::default();
        dashboard.load_ordering_prefs(&store);
        let panel_width = store
            .get_setting(crate::ui::dashboard::side_panel::WIDTH_SETTING)
            .ok()
            .flatten()
            .and_then(|w| w.parse::<u16>().ok());
        dashboard.panel.width = panel_width;
        dashboard.focus_panel.width = panel_width;
        dashboard.detail_height = store
            .get_setting(crate::config::detail_bar_config::DetailBarConfig::HEIGHT_SETTING)
            .ok()
            .flatten()
            .and_then(|h| h.parse::<u16>().ok());
        dashboard.detail_widths = store
            .get_setting(crate::config::detail_bar_config::DetailBarConfig::WIDTHS_SETTING)
            .ok()
            .flatten()
            .and_then(|w| crate::config::detail_bar_config::DetailBarConfig::parse_row_widths(&w));
        let mut attached_panel = crate::ui::dashboard::side_panel::SidePanelState::default();
        attached_panel.width = panel_width;
        // Several tests construct an `App` only incidentally and then create
        // a workspace through it, which writes a setup log. Defaulting those
        // to the real `Dirs::log_dir()` puts `cargo test` in the developer's
        // own `~/.local/state/wsx/logs`; a scratch path makes "tests never
        // touch real state" true by construction. Tests that assert on log
        // contents set `log_dir` to a `TempDir` explicitly.
        let log_dir = if cfg!(test) {
            std::env::temp_dir().join("wsx-test-logs")
        } else {
            crate::config::Dirs::discover().log_dir()
        };
        let mut app = Self {
            store,
            log_dir,
            sessions: SessionManager::new(),
            resize_debounce: Default::default(),
            frame_size: None,
            view: View::Dashboard,
            modal: None,
            dashboard,
            attached_panel,
            repos: Vec::new(),
            workspaces: Vec::new(),
            selectable: Vec::new(),
            focus_section_starts: Vec::new(),
            worktree_base,
            leader_pending: false,
            leader_selected: 0,
            drawer_hold: None,
            z_leader_pending: false,
            quit: false,
            workspace_status: std::collections::HashMap::new(),
            pr_lifecycle: std::collections::HashMap::new(),
            pr_review: std::collections::HashMap::new(),
            pr_unresolved: std::collections::HashMap::new(),
            pr_comments: std::collections::HashMap::new(),
            pr_number: std::collections::HashMap::new(),
            pr_link_rect: None,
            dashboard_pr_rects: Vec::new(),
            dashboard_status_rects: Vec::new(),
            dashboard_repo_name_rects: Vec::new(),
            dashboard_focus_row_rects: Vec::new(),
            dashboard_focus_group_rects: Vec::new(),
            dashboard_focus_section_rects: Vec::new(),
            side_panel_tab_rects: Vec::new(),
            side_panel_rect: None,
            detail_bar_drag: None,
            side_panel_file_rects: Vec::new(),
            dashboard_unfocus_rect: None,
            procs_link_rect: None,
            pr_last_poll_ms: std::collections::HashMap::new(),
            pr_last_lookup: std::collections::HashMap::new(),
            pr_no_pr_streak: std::collections::HashMap::new(),
            pr_no_pr_refs: std::collections::HashMap::new(),
            dormant_tail_live: std::collections::HashSet::new(),
            git_last_poll_ms: std::collections::HashMap::new(),
            diff_last_poll_ms: std::collections::HashMap::new(),
            workspace_events: std::collections::HashMap::new(),
            agent_events: std::collections::HashMap::new(),
            workspace_subagents: std::collections::HashMap::new(),
            session_usage: std::collections::HashMap::new(),
            pushed_status: std::collections::HashMap::new(),
            agent_roster: std::collections::HashMap::new(),
            workspace_activity: std::collections::HashMap::new(),
            workspace_events_scanned: std::collections::HashSet::new(),
            workspace_needs_attention: std::collections::HashSet::new(),
            workspaces_with_multi_pane_layouts: std::collections::HashSet::new(),
            workspace_processes: std::collections::HashMap::new(),
            tick: 0,
            workspace_diff: std::collections::HashMap::new(),
            workspace_diff_per_file: std::collections::HashMap::new(),
            workspace_ahead_of_base: std::collections::HashMap::new(),
            workspace_branch_lists: std::collections::HashMap::new(),
            activity_history: std::collections::VecDeque::new(),
            msgs_queued: 0,
            last_proc_scan_ms: 0,
            pending_workspace_refresh: std::collections::HashSet::new(),
            delivering: std::collections::HashMap::new(),
            delivery_outcomes: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delivery_attempts: std::collections::HashMap::new(),
            stuck_mail: std::collections::HashSet::new(),
            // Due immediately: the first tick recovers mail queued while wsx
            // was not running.
            next_mail_drain_ms: Some(0),
            pending_acks: Vec::new(),
            ack_fails: std::collections::HashMap::new(),
            pending_edit: None,
            theme,
            bar_specs,
            theme_path: None,
            theme_active: false,
            theme_fingerprint: None,
            theme_notice: None,
            user_modules: None,
            detail_module_focus: None,
            module_cursor: Default::default(),
            module_notice: None,
            module_creates: Default::default(),
            prewarmed_claude: Default::default(),
            pm_visible: false,
            focus: crate::ui::PaneFocus::Dashboard,
            recaps: Default::default(),
            series: Vec::new(),
            series_settle_last_ms: Default::default(),
            pm_digest_selected: 0,
            pm_filter: None,
            next_create_gen: 0,
            pending_create_gen: None,
            in_flight: std::collections::HashMap::new(),
            sync_errors: std::collections::HashMap::new(),
            synced: Default::default(),
            machine_id: String::new(),
            sync_job: None,
            dirs: None,
            stopping: Vec::new(),
            next_archive_gen: 0,
            pending_archive_gen: None,
            remote_list: None,
            remote_expanded: Default::default(),
            remote: None,
            remote_target: None,
            remote_tag_writes: None,
            remote_poll_unsupported: Default::default(),
            remote_workspace: None,
            remote_attach_gen: 0,
            remote_pill_sessions: Vec::new(),
            next_remote_gen: 0,
            pending_remote_gen: None,
            // Look once on the first tick: a request queued before this
            // dashboard started produces no later commit to wake the drain.
            share_drain_pending: true,
            hide_in_progress_recorded: std::collections::HashMap::new(),
            chip_rects: Vec::new(),
            tag_chip_rects: Vec::new(),
            tags_manager_rect: None,
            attention_rects: Vec::new(),
            attention_more_rect: None,
            detail_scroll_offsets: Vec::new(),
            detail_scroll_last_target: None,
            detail_container_rects: Vec::new(),
            detail_drawn_slots: None,
            detail_columns: Vec::new(),
            attached_pane_rects: Vec::new(),
            attached_pane_focus_rects: Vec::new(),
            attached_pane_close_rects: Vec::new(),
            agent_chip_rects: Vec::new(),
            usage_graph_rect: None,
            footer_hint_rects: Vec::new(),
            usage_window_option_rects: Vec::new(),
            name_color_swatch_rects: Vec::new(),
            pinned_commands_cache: Vec::new(),
            prompt_tags_cache: Vec::new(),
            host_chip_rects: Vec::new(),
            remote_hosts_cache: Vec::new(),
            pending_bells: Vec::new(),
            startup_workspace_ids: std::collections::HashSet::new(),
            last_data_version: 0,
            registry,
            shared_detached: std::collections::HashSet::new(),
            shared_detached_polled_ms: 0,
        };
        if sweep {
            // Sweep stale Pending rows from previous runs.
            let _ = app
                .store
                .sweep_stale_pending(crate::data::store::STALE_PENDING_AFTER);
            // Resolve setup rows stranded by a crashed process (see sweep_stale_running).
            let _ = app.store.sweep_stale_running();
        }
        // Load the retained bucketed activity for the sparkline (up to
        // MAX_ACTIVITY_HOURS); the configured window selects how much is shown.
        if let Ok(buckets) = app
            .store
            .recent_activity_buckets(MAX_ACTIVITY_HOURS as usize)
        {
            app.activity_history.extend(buckets);
        }
        app.refresh()?;
        app.seed_from_scm_cache();
        // Everything present after the initial refresh predates this
        // process — its first activity observation must not ring.
        app.startup_workspace_ids = app.workspaces.iter().map(|(_, w)| w.id).collect();
        app.last_data_version = app.store.data_version().unwrap_or(0);
        Ok(app)
    }

    /// Fill the PR columns from `scm_cache` — the last PR state any wsx
    /// process saw — so a cold start opens populated instead of blank until
    /// the network poll gets round to each workspace. Only the values are
    /// seeded, never the throttle stamps, so every workspace is still
    /// re-polled on the first PR pass, except a dormant one (see
    /// `App::poll_dormant`), which keeps the seeded value until it wakes.
    ///
    /// The cached diff counts are deliberately not seeded: the desktop
    /// writer diffs against `origin/HEAD`, the dashboard against the repo's
    /// configured `base_branch` (and not at all when it is unset), so the
    /// cached number can mean something else here. The local poll computes
    /// the real one within its first pass anyway.
    ///
    /// Workspaces whose worktree is gone are skipped: no poll will ever
    /// replace their values, so seeding them would pin a stale verdict.
    pub(crate) fn seed_from_scm_cache(&mut self) {
        let Ok(rows) = self.store.all_scm_cache() else {
            return;
        };
        for (_, ws) in &self.workspaces {
            let Some(row) = rows.get(&ws.id) else {
                continue;
            };
            if !ws.worktree_path.exists() {
                continue;
            }
            if let Some(l) = row.pr_lifecycle {
                self.pr_lifecycle.insert(ws.id, l);
            }
            if let Some(n) = row.pr_number {
                self.pr_number.insert(ws.id, n);
            }
            if let Some(d) = row.pr_review {
                self.pr_review.insert(ws.id, d);
            }
            if let Some(n) = row.pr_unresolved {
                self.pr_unresolved.insert(ws.id, n);
            }
            if let Some(n) = row.pr_comments {
                self.pr_comments.insert(ws.id, n);
            }
        }
    }

    /// Detect writes committed by other processes (e.g. `wsx workspace
    /// create` from a sibling CLI) and pull them into the dashboard. Uses
    /// SQLite's `data_version` pragma — bumps only on external commits, so
    /// this is a no-op when we're the only writer. Returns true when a
    /// refresh was triggered.
    pub fn poll_external_changes(&mut self) -> bool {
        let Ok(v) = self.store.data_version() else {
            return false;
        };
        if v == self.last_data_version {
            return false;
        }
        // A sibling process committed. Memoized settings were read through our
        // own connection and may now be stale, so drop them before refreshing.
        self.store.invalidate_settings_cache();
        // Advance the cached version only after a successful refresh, so a
        // transient error (e.g. brief DB lock) leaves us in a state where
        // the next tick retries instead of silently staying stale.
        if let Err(e) = self.refresh() {
            tracing::warn!(error = %e, "external-change refresh failed; will retry next tick");
            return false;
        }
        self.last_data_version = v;
        true
    }

    /// The persisted setup log for `ws_id`, newest-last, or why there isn't
    /// one. A read failure that is NOT "no such file" is reported as such
    /// rather than as an absent log: telling someone their repo has no setup
    /// script when the real problem is a permission error sends them looking
    /// in the wrong place entirely.
    pub fn stored_setup_log(&self, ws_id: WorkspaceId) -> crate::ui::modal::StoredLog {
        use crate::ui::modal::StoredLog;
        let Some((repo_id, ws)) = self.workspaces.iter().find(|(_, w)| w.id == ws_id) else {
            return StoredLog::Missing {
                path: String::new(),
            };
        };
        let Some(repo) = self.repos.iter().find(|r| r.id == *repo_id) else {
            return StoredLog::Missing {
                path: String::new(),
            };
        };
        let path = crate::data::setup_log::setup_log_path(&self.log_dir, &repo.name, &ws.name);
        match crate::data::setup_log::read(&self.log_dir, &repo.name, &ws.name) {
            Ok(lines) => StoredLog::Lines(lines),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => StoredLog::Missing {
                path: path.display().to_string(),
            },
            Err(e) => StoredLog::Unreadable {
                path: path.display().to_string(),
                error: e.to_string(),
            },
        }
    }

    /// Hand an open setup-log viewer its persisted source once the live work
    /// it was tailing ends. The ring buffer it reads while a create runs is
    /// dropped with the `in_flight` entry, so without this a viewer left open
    /// across a finishing build would simply go blank; instead it lands on the
    /// full log the build just wrote. Cheap: the file read happens on the one
    /// tick where `stored` is still `None` and the entry has gone.
    pub fn sync_setup_log_viewer(&mut self) {
        use crate::data::in_flight::InFlightKind;
        let Some(Modal::SetupLog {
            workspace_id,
            stored: None,
            live_kind,
            ..
        }) = &self.modal
        else {
            return;
        };
        let ws_id = *workspace_id;
        let was_archive = *live_kind == Some(InFlightKind::Archive);
        if self.in_flight.contains_key(&ws_id) {
            return;
        }
        // An archive has no persisted output to fall back to, and the
        // workspace's SETUP log is emphatically not a substitute: it could
        // well end `=== OK ===` from a build that happened days ago, which
        // reads as though the archive had succeeded. Say what actually
        // happened instead.
        let resolved = if was_archive {
            crate::ui::modal::StoredLog::ArchiveFinished
        } else {
            self.stored_setup_log(ws_id)
        };
        if let Some(Modal::SetupLog { stored, .. }) = &mut self.modal {
            *stored = Some(resolved);
        }
    }

    pub fn refresh(&mut self) -> Result<()> {
        self.repos = self.store.repos()?;
        self.workspaces = Vec::new();
        for r in &self.repos {
            for w in self.store.workspaces(r.id)? {
                self.workspaces.push((r.id, w));
            }
        }
        // `refresh_shared_detached` reads `agent_roster` (both the liveness
        // and the tmux-session-ref checks), so this must be filled before
        // it runs — otherwise the sweep sees a cycle-stale (or, at cold
        // start, empty) roster. `all_workspace_agents` only depends on
        // `self.store`, and nothing between the workspaces rebuild above and
        // here writes to the DB or reads `agent_roster`, so hoisting it this
        // early is safe.
        match self.store.all_workspace_agents() {
            Ok(roster) => {
                self.agent_roster = roster;
                // Stop sessions whose instance row is gone. The TUI's own
                // removal paths kill the session themselves, but another
                // process (`wsx agent remove`, a CLI archive) can only delete
                // the row, and a session left running here would be an agent
                // nothing can address any more. Only on a successful read: an
                // errored (empty) roster must not kill every session.
                let known: std::collections::HashSet<_> = self
                    .agent_roster
                    .values()
                    .flatten()
                    .map(|instance| instance.id)
                    .collect();
                let stale: Vec<_> = self
                    .sessions
                    .iter()
                    .map(|(id, _)| id)
                    .filter(|id| !known.contains(id))
                    .collect();
                for id in stale {
                    self.sessions.remove(id);
                }
            }
            Err(_) => self.agent_roster = Default::default(),
        }
        let live_peer_ids: std::collections::HashSet<_> = self
            .agent_roster
            .values()
            .flatten()
            .filter(|instance| !instance.is_primary)
            .map(|instance| instance.id)
            .collect();
        self.agent_events.retain(|id, _| live_peer_ids.contains(id));
        // Needs `self.workspaces` populated above (it iterates shared
        // workspaces) — must run after the rebuild, not before.
        self.refresh_shared_detached();
        // Rebuild selection targets: repos in order, each followed by its workspaces.
        self.selectable.clear();
        for repo in &self.repos {
            self.selectable.push(SelectionTarget::Repo(repo.id));
            for (rid, w) in &self.workspaces {
                if *rid == repo.id {
                    self.selectable.push(SelectionTarget::Workspace(w.id));
                }
            }
        }
        if !self.selectable.is_empty() && self.dashboard.selected >= self.selectable.len() {
            self.dashboard.selected = self.selectable.len() - 1;
        }
        self.workspaces_with_multi_pane_layouts = self
            .store
            .list_multi_pane_layout_anchors()
            .unwrap_or_default()
            .into_iter()
            .collect();
        self.pushed_status = self.store.all_workspace_status().unwrap_or_default();
        self.recaps = self.store.all_workspace_recaps().unwrap_or_default();
        self.series = self.store.all_series().unwrap_or_default();
        self.refresh_synced();
        Ok(())
    }

    /// Whether `id` currently has a live (`SessionStatus::Running`) session
    /// in `self.sessions`. The shared liveness predicate:
    /// `has_live_instance` and any caller with its own already-fetched
    /// instance list (e.g. `toggle_workspace_shared`, which cannot use
    /// `agent_roster` — see its comment) all filter through this so there is
    /// exactly one definition of "running" in the app.
    pub fn instance_is_running(&self, id: crate::data::store::AgentInstanceId) -> bool {
        self.sessions.get(id).is_some_and(|s| {
            matches!(
                *s.status.read().unwrap(),
                crate::pty::session::SessionStatus::Running { .. }
            )
        })
    }

    /// Whether the instance was spawned in this wsx process and its agent has
    /// since exited. Distinct from "not running": an instance with no session
    /// entry at all was never spawned *this run* — typically because the
    /// previous wsx quit killed every PTY — and its conversation resumes with
    /// `--continue` on the next attach, so it is not "gone" the way an exited
    /// one is.
    pub fn instance_has_exited(&self, id: crate::data::store::AgentInstanceId) -> bool {
        self.sessions.get(id).is_some_and(|s| {
            matches!(
                *s.status.read().unwrap(),
                crate::pty::session::SessionStatus::Exited { .. }
            )
        })
    }

    /// Whether a peer instance is streaming output right now — the activity
    /// test behind the dashboard strip's peer spinners and the attached
    /// bar's agent pills. No session, no output yet, or an exited session
    /// (whose last output can still be fresh) is not activity.
    pub fn peer_is_active(&self, id: crate::data::store::AgentInstanceId) -> bool {
        if self.instance_has_exited(id) {
            return false;
        }
        self.sessions.get(id).is_some_and(|session| {
            crate::app::classify_activity(session.idle_secs()) == crate::app::ActivityState::Active
        })
    }

    /// The workspace's agent instances to draw on the dashboard agent strip,
    /// in roster order (primary first). Every registered instance counts
    /// except those whose session exited in this wsx run: a finished
    /// reviewer drops off the strip, but a peer with no session entry —
    /// registered in the DB, killed by a previous wsx quit — keeps its bar,
    /// since sessions never survive a restart and the roster is the only
    /// record that the agent exists.
    ///
    /// Reads the cached `agent_roster`, so it can lag behind the DB by up to
    /// one `refresh()` — fine for the dashboard render path this feeds, but
    /// wrong for a caller that just mutated the roster and needs the result
    /// to reflect that mutation immediately (see `toggle_workspace_shared`,
    /// which filters its own freshly-fetched instance list instead of
    /// calling this).
    pub fn strip_instances(
        &self,
        ws: crate::data::store::WorkspaceId,
    ) -> Vec<crate::data::agents::AgentInstance> {
        self.agent_roster
            .get(&ws)
            .map(|instances| {
                instances
                    .iter()
                    .filter(|inst| !self.instance_has_exited(inst.id))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Whether the workspace has any instance with a running session — not
    /// just the primary. Same cache-staleness caveat as `strip_instances`
    /// applies. Note the asymmetry with the strip: this is strictly
    /// `Running`, since it feeds liveness checks (the shared badge), while
    /// the strip also keeps never-started-this-run instances.
    pub fn has_live_instance(&self, ws: crate::data::store::WorkspaceId) -> bool {
        self.agent_roster.get(&ws).is_some_and(|instances| {
            instances
                .iter()
                .any(|inst| self.instance_is_running(inst.id))
        })
    }

    /// Sweep for shared workspaces whose tmux session is alive on the
    /// server while wsx holds no client for it (e.g. right after a wsx
    /// restart). Populates `shared_detached`, consumed by the shared-badge
    /// liveness check in `render` — a detached-but-alive session must keep
    /// the badge green even though this wsx holds no client for it.
    /// Throttled to one sweep per 10s — `tmux has-session` is a subprocess,
    /// so this must not run on every tick.
    fn refresh_shared_detached(&mut self) {
        let now = crate::util::time::now_ms_u64();
        if now.saturating_sub(self.shared_detached_polled_ms) < 10_000 {
            return;
        }
        self.shared_detached_polled_ms = now;
        self.shared_detached.clear();
        for (_, ws) in &self.workspaces {
            if !ws.shared {
                continue;
            }
            // One `agent_roster` lookup serves both checks (`refresh` fills
            // it before calling this method, so it's current for this
            // cycle — see the comment in `refresh`). A client on ANY
            // instance (not just the primary) means the workspace isn't
            // detached — e.g. only a side-pane codex#2 is attached while the
            // primary exited.
            if self.has_live_instance(ws.id) {
                continue;
            }
            let alive = self
                .agent_roster
                .get(&ws.id)
                .into_iter()
                .flatten()
                .filter_map(|i| i.session_ref.as_deref())
                .any(crate::pty::tmux::has_session);
            if alive {
                self.shared_detached.insert(ws.id);
            }
        }
    }

    /// Allocate a fresh generation id for a new workspace-creation task.
    pub fn alloc_create_gen(&mut self) -> u64 {
        let g = self.next_create_gen;
        self.next_create_gen = self.next_create_gen.wrapping_add(1);
        self.pending_create_gen = Some(g);
        g
    }

    /// Allocate a fresh generation id for a new workspace-archive task.
    pub fn alloc_archive_gen(&mut self) -> u64 {
        let g = self.next_archive_gen;
        self.next_archive_gen = self.next_archive_gen.wrapping_add(1);
        self.pending_archive_gen = Some(g);
        g
    }

    /// Allocate a fresh generation id for a new remote-list fetch task.
    pub fn alloc_remote_gen(&mut self) -> u64 {
        let g = self.next_remote_gen;
        self.next_remote_gen = self.next_remote_gen.wrapping_add(1);
        self.pending_remote_gen = Some(g);
        g
    }

    /// Worktree path of the workspace with `id`, or `None` if it's not in the
    /// current list. Centralizes the `workspaces.iter().find(...).map(...)`
    /// lookup that the key handlers repeat to launch external tools.
    pub(crate) fn workspace_path(
        &self,
        id: crate::data::store::WorkspaceId,
    ) -> Option<std::path::PathBuf> {
        self.workspaces
            .iter()
            .find(|(_, w)| w.id == id)
            .map(|(_, w)| w.worktree_path.clone())
    }

    /// The primary agent instance for a workspace (the creation-time agent).
    ///
    /// Deliberately collapses a DB error to `None` (same as "no primary
    /// instance") — callers are read/render paths where degrading to
    /// "session-less for this frame" is acceptable and self-heals next frame.
    /// Spawn paths that must not silently skip seeding use
    /// `resolve_primary_instance` (which returns `Result`) instead.
    pub(crate) fn primary_instance(
        &self,
        ws: crate::data::store::WorkspaceId,
    ) -> Option<crate::data::store::AgentInstanceId> {
        self.store.primary_instance_id(ws).ok().flatten()
    }

    /// The live session for a given agent instance, if any.
    pub(crate) fn session_for(
        &self,
        inst: crate::data::store::AgentInstanceId,
    ) -> Option<std::sync::Arc<crate::pty::session::Session>> {
        self.sessions.get(inst)
    }

    /// Apply a settled terminal resize to backgrounded sessions. Computes the
    /// projected single-pane size for the new terminal dimensions and resizes
    /// every running, non-visible session so re-attaching after a resize shows
    /// a freshly-repainted frame instead of one the vt100 parser clipped to
    /// stale dimensions. Visible panes are handled by the render path and left
    /// untouched here.
    pub fn apply_backgrounded_resize(&self, cols: u16, rows: u16) {
        let (w, h) = crate::app::resize_sync::projected_pane_size(cols, rows, !self.theme_active);
        let visible = crate::app::resize_sync::visible_instances(&self.view);
        self.sessions.resize_backgrounded(w, h, &visible);
    }
}

pub struct App {
    pub store: Store,
    /// Where per-workspace setup logs live (`Dirs::log_dir()`), resolved once
    /// at construction. Held rather than re-discovered at each use so the
    /// render and tick paths do no environment lookup, and so a test `App`
    /// can be pointed at a temp directory instead of the real one.
    pub log_dir: PathBuf,
    pub sessions: SessionManager,
    /// Coalesces terminal-resize events so backgrounded sessions are resized
    /// once the resize settles. See `crate::app::resize_sync`.
    pub resize_debounce: crate::app::resize_sync::ResizeDebounce,
    /// `(cols, rows)` of the last drawn frame; `None` before the first.
    /// What a chrome change (the bar theme toggling the rule row) sizes
    /// backgrounded sessions against, since no terminal resize announces it.
    pub frame_size: Option<(u16, u16)>,
    pub view: View,
    pub modal: Option<Modal>,
    /// Monotonic counter handed out to in-flight workspace creation tasks.
    pub next_create_gen: u64,
    /// Generation id of the currently in-flight workspace creation, if any.
    /// Used by the reconcile step to detect stale completions (user cancelled,
    /// new create started, etc.).
    pub pending_create_gen: Option<u64>,
    /// Why a synced workspace's last sync or handover failed, until one works.
    pub sync_errors: std::collections::HashMap<WorkspaceId, String>,
    /// Links to synced workspaces, and what their hosts list.
    pub synced: crate::app::synced::Synced,
    /// This install's id, once anything here is synced.
    pub machine_id: String,
    /// The pickup, or change of sync, that is under way.
    pub sync_job: Option<crate::app::pickup::Job>,
    /// Set by `main`. Without it there is no picking up.
    pub dirs: Option<crate::config::Dirs>,
    /// Agents killed because their workspace is leaving this machine, until
    /// they have exited. A handover must wait for them, whoever killed them.
    pub(crate) stopping: Vec<(WorkspaceId, std::sync::Arc<crate::pty::session::Session>)>,
    /// Background create/archive work, keyed by the workspace it targets.
    /// Sole source of truth for the dashboard's in-flight badges. An entry is
    /// inserted when the task is spawned and removed by the reconciler on
    /// every exit path — success, failure, and cancellation alike.
    pub in_flight: std::collections::HashMap<
        crate::data::store::WorkspaceId,
        crate::data::in_flight::InFlight,
    >,
    /// Monotonic counter handed out to in-flight workspace archive tasks.
    pub next_archive_gen: u64,
    /// Generation id of the currently in-flight workspace archive, if any.
    /// Used by the reconcile step to detect stale completions.
    pub pending_archive_gen: Option<u64>,
    /// Most recently fetched remote (tmux-shared) workspace listing, if any
    /// fetch has completed. Consumed by `Modal::RemoteWorkspaceList`
    /// rendering.
    pub remote_list: Option<RemoteList>,
    /// Hidden groups expanded in remote lists. See `RemoteExpanded`.
    pub remote_expanded: crate::app::RemoteExpanded,
    /// The live ssh-attach session while in `View::AttachedRemote`, else None.
    /// The child is a local `ssh -t … tmux attach` client; its `tmux_session`
    /// is deliberately None so `kill()`/`Drop` sever only that client, never
    /// the remote agent (the Phase 1 persistence contract, one ssh hop away).
    pub remote: Option<std::sync::Arc<crate::pty::session::Session>>,
    /// The target backing `app.remote`, kept for the `AttachedRemote` header
    /// label and the "session ended" error message. Cleared alongside `remote`.
    pub remote_target: Option<RemoteTarget>,
    /// Feeds the one task that writes remote tag edits to their hosts in the
    /// order they were made. Spawned on the first edit.
    pub remote_tag_writes: Option<tokio::sync::mpsc::UnboundedSender<RemoteTagWrite>>,
    /// ssh destinations whose wsx rejected `shared list --only`, so
    /// `remote_record_poll` stops asking them. Kept until wsx restarts.
    pub remote_poll_unsupported: std::collections::HashSet<String>,
    /// `(repo, workspace)` of the attached remote workspace, pinned at attach
    /// so it outlives a refresh that drops the attached agent's session.
    pub remote_workspace: Option<(String, String)>,
    /// Bumped on every remote attach, switch and detach, so a record poll
    /// started before one discards its answer.
    pub remote_attach_gen: u64,
    /// The tmux session behind each agent pill drawn in the last remote
    /// frame, in pill order: what the switch key and a pill click attach to.
    pub remote_pill_sessions: Vec<String>,
    /// Monotonic counter handed out to in-flight remote-list fetch tasks.
    pub next_remote_gen: u64,
    /// Generation id of the currently in-flight remote-list fetch, if any.
    /// Used by the reconcile step to detect stale completions.
    pub pending_remote_gen: Option<u64>,
    /// Share requests were left for another dashboard (or the claim failed):
    /// drain again on the next tick rather than waiting for a sibling commit.
    pub share_drain_pending: bool,
    /// Each workspace's `hide_in_progress` as last written to the store, so
    /// `record_hide_in_progress` writes only what changed.
    pub hide_in_progress_recorded: std::collections::HashMap<crate::data::store::WorkspaceId, bool>,
    pub dashboard: DashboardState,
    /// The attached view's commits / files side panel (`Ctrl-x c`), apart
    /// from the dashboard's so opening one doesn't narrow the other.
    pub attached_panel: crate::ui::dashboard::side_panel::SidePanelState,
    pub repos: Vec<Repo>,
    pub workspaces: Vec<(crate::data::store::RepoId, Workspace)>,
    pub selectable: Vec<SelectionTarget>,
    /// Indices into `selectable` where each focus-view section starts.
    pub focus_section_starts: Vec<usize>,
    pub worktree_base: PathBuf,
    pub leader_pending: bool,
    /// Highlighted row in the Ctrl-x navigation overlay. Reset to 0 each time
    /// the attached/PM leader is armed; adjusted by ↑↓ while the overlay is up.
    pub leader_selected: usize,
    /// Which surface has the bottom drawer open and the tallest body it has
    /// drawn, so the drawer only grows while that surface stays open. See
    /// `ui::drawer::hold_height`.
    pub(crate) drawer_hold: Option<(crate::app::render::DrawerOwner, u16)>,
    pub z_leader_pending: bool,
    pub quit: bool,
    pub workspace_status:
        std::collections::HashMap<crate::data::store::WorkspaceId, crate::git::WorkspaceStatus>,
    /// Cached PR lifecycle per workspace. Absent key = never polled; present
    /// key = last successful poll's result.
    pub pr_lifecycle: std::collections::HashMap<
        crate::data::store::WorkspaceId,
        crate::git::forge::BranchLifecycle,
    >,
    /// Cached PR number per workspace, populated alongside `pr_lifecycle`.
    /// Absent key = unknown. Used to render `#<n>` in the detail-bar chip.
    pub pr_number: std::collections::HashMap<crate::data::store::WorkspaceId, u32>,
    /// Cached PR review verdict per workspace, populated alongside
    /// `pr_lifecycle`. Absent key = no approval gate, never polled, or a
    /// verdict `gh` didn't report — all three render as no approval mark.
    /// Unlike `pr_lifecycle` this key is *removed* when a poll reports no
    /// verdict, so a dismissed approval can't leave a stale tick behind.
    pub pr_review: std::collections::HashMap<
        crate::data::store::WorkspaceId,
        crate::git::forge::ReviewDecision,
    >,
    /// Cached unresolved review-thread count per workspace, populated
    /// alongside `pr_review` and removed on the same rule: a poll that
    /// reports no count (probe failed, no verdict to hang it on) clears the
    /// key rather than leaving a stale number behind.
    pub pr_unresolved: std::collections::HashMap<crate::data::store::WorkspaceId, u32>,
    /// Cached human PR-comment count per workspace; same removal rule.
    pub pr_comments: std::collections::HashMap<crate::data::store::WorkspaceId, u32>,
    /// Screen rect of the clickable PR chip in the detail-bar header, with
    /// the workspace it belongs to. Set during draw, read by the mouse
    /// handler. Mirrors the `chip_rects` draw-populates / input-reads pattern.
    pub pr_link_rect: Option<(crate::data::store::WorkspaceId, ratatui::layout::Rect)>,
    /// Screen rects of the clickable PR chips in the dashboard list's PR
    /// column, one per visible row with a chip. Set during draw, read by the
    /// mouse handler to open that row's PR in the browser — same action as
    /// the detail-bar chip (`pr_link_rect`), just reachable per row.
    pub dashboard_pr_rects: Vec<(crate::data::store::WorkspaceId, ratatui::layout::Rect)>,
    /// Screen rects of the `$statuses` tally items in the dashboard header.
    /// Set during draw, read by the mouse handler to toggle that status as
    /// the list's status filter.
    pub dashboard_status_rects: Vec<(crate::ui::dashboard::status::Status, ratatui::layout::Rect)>,
    /// Screen rect of the clickable running-process count (`● Np`) on the
    /// attached view's chip row, with the workspace it belongs to. Set during
    /// draw, read by the mouse handler to open the process-list modal on click.
    /// Mirrors the `pr_link_rect` draw-populates / input-reads pattern.
    pub procs_link_rect: Option<(crate::data::store::WorkspaceId, ratatui::layout::Rect)>,
    /// Last epoch-ms we attempted a PR fetch per workspace (throttle key).
    pub pr_last_poll_ms: std::collections::HashMap<crate::data::store::WorkspaceId, i64>,
    /// How each workspace's PR was looked up on that attempt; a workspace
    /// whose lookup has changed since is fetched again at once. Absent for a
    /// review workspace whose last attempt failed.
    pub pr_last_lookup:
        std::collections::HashMap<crate::data::store::WorkspaceId, crate::git::forge::PrLookup>,
    /// Consecutive polls that found no PR for the branch; stretches its PR
    /// poll interval. Absent = the last poll found a PR, or none ran yet.
    pub pr_no_pr_streak: std::collections::HashMap<crate::data::store::WorkspaceId, u32>,
    /// Remote-tracking refs of a no-PR branch, read before its last fetch;
    /// a re-read that differs means a push and ends the backoff. Kept for a
    /// review workspace whatever its PR, with the checked-out commit added.
    pub pr_no_pr_refs:
        std::collections::HashMap<crate::data::store::WorkspaceId, crate::app::NoPrRefs>,
    /// Workspaces whose session was live on the last local pass, so a dormant
    /// one still tails the final transcript lines on the pass after it exits.
    pub dormant_tail_live: std::collections::HashSet<crate::data::store::WorkspaceId>,
    /// Last epoch-ms the local loop ran a workspace's git half (throttle key,
    /// see `LOCAL_GIT_POLL_MS`). Remove an entry to refresh it next tick.
    pub git_last_poll_ms: std::collections::HashMap<crate::data::store::WorkspaceId, i64>,
    /// Last epoch-ms we attempted a `git diff --shortstat` per workspace
    /// (throttle key). 10s minimum interval keeps the dashboard
    /// `+N −N` cell fresh without re-running diff on every 2s tick.
    pub diff_last_poll_ms: std::collections::HashMap<crate::data::store::WorkspaceId, i64>,
    pub workspace_events: std::collections::HashMap<
        crate::data::store::WorkspaceId,
        crate::activity::events::WorkspaceEvents,
    >,
    /// Session events for non-primary instances. The primary remains in
    /// `workspace_events` so dashboard history has a single owner.
    pub agent_events: std::collections::HashMap<
        crate::data::store::AgentInstanceId,
        crate::activity::events::WorkspaceEvents,
    >,
    /// Claude subagents still running in each workspace, across its Claude
    /// instances, oldest first. Refilled by the local poll after each
    /// transcript tail; a workspace with none has no entry.
    pub workspace_subagents: std::collections::HashMap<
        crate::data::store::WorkspaceId,
        Vec<crate::activity::subagents::Subagent>,
    >,
    /// Tokens spent by each tracked Claude session, subagents included, and
    /// each Codex session, by transcript path. See [`App::usage_of`].
    pub session_usage:
        std::collections::HashMap<std::path::PathBuf, crate::activity::token_usage::SessionUsage>,
    /// Last agent-pushed status per workspace, loaded from the store in
    /// `refresh()` (which fires on every external-change tick — a sibling
    /// `wsx status` write bumps `data_version`).
    pub pushed_status: std::collections::HashMap<
        crate::data::store::WorkspaceId,
        crate::data::store::ReportedStatus,
    >,
    /// Every workspace's agent instances, refilled by `refresh`. Cached so
    /// the per-frame dashboard build can resolve a workspace's agents
    /// without a SQLite round-trip per row. Liveness is NOT cached — it
    /// comes from `sessions`, which is already in memory.
    pub agent_roster: std::collections::HashMap<
        crate::data::store::WorkspaceId,
        Vec<crate::data::agents::AgentInstance>,
    >,
    /// Per-workspace tracking for attention-alert state.
    pub workspace_activity:
        std::collections::HashMap<crate::data::store::WorkspaceId, ActivityState>,
    /// Workspaces whose primary transcript has been read successfully at least
    /// once. Initialization is sticky even if that transcript later disappears
    /// or becomes unreadable/ambiguous; peer scans never initialize a workspace.
    /// Repo header names on the dashboard list — a click focuses that repo.
    pub dashboard_repo_name_rects: Vec<(crate::data::store::RepoId, ratatui::layout::Rect)>,
    /// Rows in the repo focus view — a click selects and attaches.
    pub dashboard_focus_row_rects: Vec<(crate::data::store::WorkspaceId, ratatui::layout::Rect)>,
    /// The focus view's `◂ all repos` link — a click leaves the focus view.
    pub dashboard_unfocus_rect: Option<ratatui::layout::Rect>,
    /// Until then the classifier's output is provisional (it can only see
    /// session-liveness, not stop_reason),
    /// so we hold off on recording activity / firing bells for it. Without
    /// this gate the classifier flickers from Active → AwaitingAnswer the
    /// instant the tail loop catches up, which the bell loop would treat
    /// as a legitimate transition and ring on cold start.
    pub workspace_events_scanned: std::collections::HashSet<crate::data::store::WorkspaceId>,
    /// Workspaces whose alert hasn't been acknowledged (cleared on attach).
    pub workspace_needs_attention: std::collections::HashSet<crate::data::store::WorkspaceId>,
    /// Anchors whose saved layout has more than one pane. Used by the
    /// dashboard to render the split-layout indicator. Recomputed by
    /// `App::refresh`.
    pub workspaces_with_multi_pane_layouts:
        std::collections::HashSet<crate::data::store::WorkspaceId>,
    /// Processes detected per workspace (cwd inside the workspace's
    /// worktree). Refreshed every ~10s by branch_drift_poll.
    pub workspace_processes: std::collections::HashMap<
        crate::data::store::WorkspaceId,
        Vec<crate::activity::proc::ProcInfo>,
    >,
    /// Monotonic counter incremented every animation tick. Drives
    /// dashboard spinner phase + any other tick-driven UI animation.
    pub tick: u32,
    /// Cached `git diff --shortstat` output per workspace (added/deleted).
    /// Populated lazily by the workspace-status poller.
    pub workspace_diff:
        std::collections::HashMap<crate::data::store::WorkspaceId, crate::git::DiffStats>,
    /// Commits on the workspace branch not on its base. Same poller and
    /// throttle as `workspace_diff`; feeds the `pr:none` hide exemption.
    pub workspace_ahead_of_base: std::collections::HashMap<crate::data::store::WorkspaceId, u32>,
    /// Each workspace branch's commits and changed files (sorted by path)
    /// against its base, for the side panel, shared so a frame copies a
    /// pointer rather than the lists, and tagged with the base they were
    /// computed against so a changed Base branch setting never shows the
    /// old base's lists as current. Same poller and throttle as
    /// `workspace_ahead_of_base`; dropped when a refresh fails.
    pub workspace_branch_lists: std::collections::HashMap<
        crate::data::store::WorkspaceId,
        std::sync::Arc<crate::git::BranchLists>,
    >,
    /// Per-file diff stats keyed by `WorkspaceId`, then by path relative
    /// to the worktree root (as `git diff --numstat` emits them).
    /// Populated by the same poller that maintains `workspace_diff`.
    /// Used by the detail bar's RECENT FILES section to annotate each
    /// file with its `+X −Y` delta.
    pub workspace_diff_per_file: std::collections::HashMap<
        crate::data::store::WorkspaceId,
        std::collections::HashMap<String, crate::git::DiffStats>,
    >,
    /// Rolling 24-hour history of `(hour_epoch_secs, max_live_count)` for
    /// the dashboard footer sparkline. Hydrated from `store.recent_activity_buckets`
    /// at startup; updated each tick. Newest bucket at the back.
    pub activity_history: std::collections::VecDeque<(u64, u32)>,
    /// Undelivered agent-to-agent messages, refreshed each time the mail
    /// drain runs. Read by `ui::bar::fleet` for `$msgs_queued`.
    pub msgs_queued: u32,
    /// Epoch-ms of last completed `proc::scan` — throttle source.
    pub last_proc_scan_ms: i64,
    /// Set by the repo-settings modal when the user presses Enter on a
    /// field. The run loop detects this BEFORE the next draw, suspends
    /// the TUI, invokes `external::edit_in_editor`, resumes, and saves.
    pub pending_edit: Option<PendingEdit>,
    pub theme: crate::ui::theme::Theme,
    /// Bar theme (formats + palette) resolved from `~/.config/wsx/theme.toml`
    /// merged over the bundled default. Reloaded by `maybe_reload_theme`.
    pub bar_specs: crate::config::theme_file::BarSpecs,
    /// `~/.config/wsx/theme.toml`, set by `main` after construction. `None`
    /// in tests, which then keep the bundled default.
    pub theme_path: Option<std::path::PathBuf>,
    /// Whether `bar_specs` currently comes from the file (the `bar_theme`
    /// setting was on at the last check). False means the bundled default.
    pub theme_active: bool,
    /// `(mtime, len, permission mode)` of the theme file at the last check
    /// (mode is `0` on non-unix); `None` when absent.
    pub theme_fingerprint: Option<(std::time::SystemTime, u64, u32)>,
    /// `(message, expires_at_ms)` for the footer after a failed reload.
    pub theme_notice: Option<(String, u64)>,
    /// User Lua detail bar modules from `~/.config/wsx/modules`, set by
    /// `main` after construction. `None` in tests and headless apps.
    pub user_modules: Option<crate::ui::detail_modules::lua::UserModules>,
    /// The module `PaneFocus::DetailModule` points at.
    pub detail_module_focus: Option<String>,
    /// Each interactive module's selected line id. A module whose id
    /// isn't in its current body shows its first selectable line.
    pub module_cursor: std::collections::HashMap<String, String>,
    /// `(message, expires_at_ms)` for the footer after a module action
    /// fails or its request can't be carried out.
    pub module_notice: Option<(String, u64)>,
    /// `(repo, name)` of module-requested creates still running, so a
    /// second request for the same name is refused rather than racing
    /// the first.
    pub module_creates: std::collections::HashSet<(crate::data::store::RepoId, String)>,
    /// Warm-up state for `maybe_prewarm_claude`, shared with its worker.
    pub prewarmed_claude: std::sync::Arc<crate::app::binary_prewarm::ClaudePrewarm>,
    pub pm_visible: bool,
    pub focus: crate::ui::PaneFocus,
    /// Recaps for every workspace, loaded from the store each `refresh()`.
    /// Feeds `build_pm_digest`'s per-card summary text.
    pub recaps: std::collections::HashMap<
        crate::data::store::WorkspaceId,
        crate::data::store::WorkspaceRecap,
    >,
    /// Every workspace series, loaded each `refresh()`; the focus view's
    /// `part` line reads it.
    pub series: Vec<crate::data::series::Series>,
    /// Last epoch-ms an archived part's PR was fetched (settle throttle).
    pub series_settle_last_ms: std::collections::HashMap<(crate::data::series::SeriesId, u32), i64>,
    /// Index of the selected card in the flattened PM digest (`card_at`
    /// order), clamped on render against the current card count.
    pub pm_digest_selected: usize,
    /// Live PM digest filter buffer. `None` = inactive; `Some(buf)` = filter
    /// mode, matched case-insensitively against workspace names.
    pub pm_filter: Option<String>,
    /// `(pinned-command index, rect)` per rendered chip row button from the
    /// last draw tick. The index travels with the rect rather than being
    /// recovered from its position in the vector: a pin can render
    /// zero-width (no hit emitted, shifting later indexes) or `$pins` can
    /// appear in more than one bar, so vector position alone doesn't
    /// identify which pinned command was clicked. Used by mouse/key
    /// handlers (Tasks 8 and 9) to dispatch clicks.
    pub chip_rects: Vec<(usize, ratatui::layout::Rect)>,
    /// `(tag index, rect)` per prompt-tag chip on the attached chip row.
    /// Mirrors the `chip_rects` draw-populates / input-reads pattern.
    pub tag_chip_rects: Vec<(usize, ratatui::layout::Rect)>,
    /// The prompt-tag manager chip's rect, when drawn.
    pub tags_manager_rect: Option<ratatui::layout::Rect>,
    /// Rects of the rendered attention-row entries from the last draw tick,
    /// each paired with the workspace it points to. Consumed by `handle_mouse`
    /// to attach on click. Mirrors the `chip_rects` draw-populates /
    /// input-reads pattern; cleared each frame.
    pub attention_rects: Vec<(crate::data::store::WorkspaceId, ratatui::layout::Rect)>,
    /// Rect of the attention row's `… +N more` tail from the last draw
    /// tick, when entries overflowed. Consumed by `handle_mouse` to open
    /// the updates panel. Same draw-populates / input-reads pattern as
    /// `attention_rects`; cleared each frame.
    pub attention_more_rect: Option<ratatui::layout::Rect>,
    /// Per-slot scroll offset for detail-bar containers, a slot per
    /// container in `DetailBarConfig::containers` order. Bumped by mouse
    /// wheel via `handle_mouse`, clamped on every draw to
    /// `content_height - visible_height` for the matching container.
    pub detail_scroll_offsets: Vec<u16>,
    /// Sentinel for reset-on-switch. When the bar's subject (a
    /// workspace, or a repo header) changes, `detail_scroll_offsets`
    /// zeroes out and this updates. See `src/ui/dashboard/detail.rs::render`.
    pub detail_scroll_last_target: Option<crate::ui::detail_modules::BarTarget>,
    /// Rect for each rendered detail-bar container slot, populated each
    /// draw and consumed by `handle_mouse` for hit-testing wheel events.
    /// Mirrors the `chip_rects` draw-populates-input-reads pattern.
    pub detail_container_rects: Vec<Option<ratatui::layout::Rect>>,
    /// Which container slots the full detail bar drew last time it
    /// rendered: a row dropped for lack of height, or a container the
    /// narrow collapse hides, is `false`. Unlike `detail_container_rects`
    /// it survives the per-frame reset, so focus can be settled before
    /// the bar redraws. `None` until the bar first draws.
    pub detail_drawn_slots: Option<Vec<bool>>,
    /// The detail bar's container columns as last drawn, per body row,
    /// left to right, when two or more sit side by side: the separators
    /// between them drag sideways to resize the pair. Empty otherwise.
    pub detail_columns: Vec<Vec<ratatui::layout::Rect>>,
    /// Per-pane `(session, content rect)` from the last attached-view draw.
    /// Consumed by `handle_mouse` to find the pane under the cursor and
    /// forward wheel events to a mouse-aware agent. Cleared each frame.
    pub attached_pane_rects: Vec<(
        std::sync::Arc<crate::pty::session::Session>,
        ratatui::layout::Rect,
    )>,
    /// `(focus path, full pane rect incl. title row)` per split pane from the
    /// last attached-view draw; a left click inside one focuses that pane.
    pub attached_pane_focus_rects: Vec<(crate::ui::split::FocusPath, ratatui::layout::Rect)>,
    /// `(focus path, close-button rect)` per split pane title row; a left
    /// click on one closes that pane like `Ctrl-x d`.
    pub attached_pane_close_rects: Vec<(crate::ui::split::FocusPath, ratatui::layout::Rect)>,
    /// `(instance id, rect)` for each agent pill in the attached chip row,
    /// populated each attached-view draw and consumed by `handle_mouse` to
    /// retarget the focused pane on click. Mirrors the `chip_rects`
    /// draw-populates / input-reads pattern; cleared each frame.
    pub agent_chip_rects: Vec<(crate::data::store::AgentInstanceId, ratatui::layout::Rect)>,
    /// Rect of the footer activity graph from the last draw, used by
    /// `handle_mouse` to open the usage-window picker on click. `None` when the
    /// footer is not currently drawn. Mirrors the `chip_rects` draw-populates /
    /// input-reads pattern; reset each frame.
    pub usage_graph_rect: Option<ratatui::layout::Rect>,
    /// `(rect, action)` for each clickable footer keybind hint from the last
    /// draw (dashboard, attached, and PM footers). Consumed by `handle_mouse`
    /// to fire the matching key/leader on click. Cleared each frame.
    pub footer_hint_rects: Vec<(ratatui::layout::Rect, crate::ui::footer::FooterHintAction)>,
    /// Per-option row rects of the open usage-window picker, in `UsageWindow::ALL`
    /// order, consumed by `handle_mouse` to apply a clicked option. Cleared each
    /// frame; only populated while the picker modal is open.
    pub usage_window_option_rects: Vec<ratatui::layout::Rect>,
    /// PR-section headers in the repo focus view — a click folds or
    /// unfolds the section.
    pub dashboard_focus_section_rects: Vec<(
        (
            crate::data::store::RepoId,
            crate::ui::dashboard::FocusSection,
        ),
        ratatui::layout::Rect,
    )>,
    /// Hidden-group rows in the repo focus view — a click expands or
    /// collapses the group.
    pub dashboard_focus_group_rects: Vec<(
        (
            crate::data::store::RepoId,
            crate::data::hide_rules::HideRule,
        ),
        ratatui::layout::Rect,
    )>,
    /// The side panel's tabs, on whichever view drew it — a click shows
    /// that tab.
    pub side_panel_tab_rects: Vec<(
        crate::ui::dashboard::side_panel::PanelTab,
        ratatui::layout::Rect,
    )>,
    /// The side panel, on whichever view drew it — the wheel over it
    /// scrolls it.
    pub side_panel_rect: Option<ratatui::layout::Rect>,
    /// The dashboard detail bar's rect and the heights a drag may give it,
    /// when it draws in full — a press on its top edge drags it taller or
    /// shorter.
    pub detail_bar_drag: Option<DetailBarDrag>,
    /// The side panel's file rows by file index, on whichever view drew
    /// it — a click opens that file's diff.
    pub side_panel_file_rects: Vec<(usize, ratatui::layout::Rect)>,
    /// `(palette index, rect)` per swatch drawn by the open name-color picker,
    /// consumed by `handle_mouse` to apply a clicked color. Cleared each frame;
    /// only populated while that modal is open.
    pub name_color_swatch_rects: Vec<(u8, ratatui::layout::Rect)>,
    /// Resolved pinned commands from the last draw tick (matches `chip_rects`).
    pub pinned_commands_cache: Vec<crate::commands::pinned::PinnedCommand>,
    /// Sorted prompt tags from the last draw tick (matches `tag_chip_rects`).
    pub prompt_tags_cache: Vec<crate::commands::tags::PromptTag>,
    /// `(host index, rect)` per `$hosts` chip on the dashboard footer.
    /// Mirrors the `chip_rects` draw-populates / input-reads pattern.
    pub host_chip_rects: Vec<(usize, ratatui::layout::Rect)>,
    /// Sorted shared hosts from the last draw tick (matches
    /// `host_chip_rects`), so a click opens the host that was drawn even if
    /// `shared_hosts` changed since.
    pub remote_hosts_cache: Vec<crate::commands::shared_hosts::SharedHost>,
    /// Bells queued up by the most recent draw tick. Drained and fired
    /// AFTER `terminal.draw()` returns to avoid interleaving `\x07` writes
    /// with ratatui's escape sequences.
    pub pending_bells: Vec<ActivityState>,
    /// Workspaces that already existed when wsx started. Their first
    /// activity observation is cold-start catch-up, not news — the bell
    /// loop suppresses the ring (visual marker only). Keyed on identity
    /// rather than a time window because the first JSONL scan of each
    /// workspace is queued behind the sequential 2s poll loop and can
    /// land arbitrarily late when many workspaces exist. Never pruned:
    /// membership only matters for a workspace's first observation.
    pub startup_workspace_ids: std::collections::HashSet<crate::data::store::WorkspaceId>,
    /// Last `PRAGMA data_version` value observed from the store. Compared
    /// each tick by `poll_external_changes` to detect writes from sibling
    /// `wsx` CLI processes (e.g. `wsx workspace create`) so the dashboard
    /// picks them up without needing a restart.
    pub last_data_version: i64,
    /// Workspaces whose detail-bar data needs an out-of-band refresh on
    /// the next run-loop iteration. Populated by detach handlers so the
    /// dashboard shows fresh JSONL events the moment the user returns
    /// from attached view instead of waiting for the next 2s poll.
    /// Drained by `run_loop` after each handled event.
    pub pending_workspace_refresh: std::collections::HashSet<crate::data::store::WorkspaceId>,
    pub registry: crate::ui::detail_modules::Registry,
    /// Workspaces whose shared tmux session is alive on the server while wsx
    /// holds no client for it (e.g. right after a wsx restart). Refreshed by
    /// `refresh_shared_detached`, throttled — `tmux has-session` is a subprocess.
    pub shared_detached: std::collections::HashSet<crate::data::store::WorkspaceId>,
    /// Epoch-ms of the last `refresh_shared_detached` sweep (throttle key).
    pub shared_detached_polled_ms: u64,
    /// Inbox message ids with an injection task currently in flight, mapped to
    /// the agent they are being injected into. An injection waits for the
    /// target agent to be ready, which can take many seconds; without this the
    /// retry drain would dispatch the same row again on every tick and the
    /// agent would receive it several times. The target half also gates a
    /// second worker against the same session — see `target_in_flight`.
    pub(crate) delivering: std::collections::HashMap<i64, crate::data::store::AgentInstanceId>,
    /// Outcomes reported back by those detached injection tasks. Written from
    /// the tasks (hence the `Arc<Mutex<_>>`; `Store` holds a bare
    /// `rusqlite::Connection` and can't cross the spawn), applied on the next
    /// tick by `apply_delivery_outcomes` — the only place that touches the DB.
    pub(crate) delivery_outcomes:
        std::sync::Arc<std::sync::Mutex<Vec<crate::app::messaging::DeliveryOutcome>>>,
    /// Failed injection attempts per inbox message id. Cleared on success;
    /// at `MAX_DELIVERY_ATTEMPTS` the message stops being retried. In memory
    /// rather than on the row, so a wsx restart — which also restarts the
    /// agents — gets a fresh set of attempts.
    pub(crate) delivery_attempts: std::collections::HashMap<i64, u32>,
    /// Workspaces with a queued message wsx has given up injecting. Drives the
    /// row's `✉!` badge, so a message that can't be delivered is visible on the
    /// dashboard instead of only in the log file.
    pub(crate) stuck_mail: std::collections::HashSet<crate::data::store::WorkspaceId>,
    /// When the inbox should next be drained, epoch-ms. `Some(0)` at startup so
    /// mail queued while wsx was down is picked up on the first tick — nothing
    /// else would, since `App::new` snapshots `last_data_version` and so
    /// `poll_external_changes` sees no edge. Re-armed whenever a drain leaves a
    /// message waiting on something no DB commit or outcome will announce (an
    /// agent that failed to spawn, a session that wasn't there).
    pub(crate) next_mail_drain_ms: Option<u64>,
    /// Acks whose `mark_delivered` failed, parked until their backoff expires.
    pub(crate) pending_acks: Vec<crate::app::messaging::PendingAck>,
    /// Consecutive ack failures per message id, carried across the park so the
    /// backoff keeps doubling.
    pub(crate) ack_fails: std::collections::HashMap<i64, u32>,
}

#[cfg(test)]
mod external_change_tests {
    use super::*;

    /// End-to-end guard for the settings-cache wiring. `data::settings` tests
    /// invalidate by hand; this proves the TUI actually calls it when a sibling
    /// process commits, which is the only thing that makes a memoized setting
    /// safe to serve from the render path.
    #[test]
    fn poll_external_changes_invalidates_the_settings_cache() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let store = crate::data::store::Store::open(&path).unwrap();
        let mut app = App::new(store, std::path::PathBuf::from("/tmp/wsx-test")).unwrap();

        // Warm the cache through the app's own connection.
        app.store.set_setting("theme", "dark").unwrap();
        assert_eq!(
            app.store.get_setting("theme").unwrap().as_deref(),
            Some("dark")
        );

        // A sibling `wsx` process writes through a different connection.
        let sibling = crate::data::store::Store::open(&path).unwrap();
        sibling.set_setting("theme", "light").unwrap();

        assert!(
            app.poll_external_changes(),
            "a sibling commit must be detected via data_version"
        );
        assert_eq!(
            app.store.get_setting("theme").unwrap().as_deref(),
            Some("light"),
            "detecting the commit must also drop the stale memo"
        );
    }
}

#[cfg(test)]
mod scm_seed_tests {
    use super::*;
    use crate::data::store::{NewWorkspace, Store, WorkspaceId};
    use crate::git::forge::{BranchLifecycle, PrStatus, ReviewDecision};

    fn insert(store: &Store, name: &str, worktree: &std::path::Path) -> WorkspaceId {
        let repo = store
            .add_repo(
                &std::path::PathBuf::from(format!("/tmp/{name}-repo")),
                name,
                "wsx",
            )
            .unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name,
                branch: &format!("wsx/{name}"),
                worktree_path: worktree,
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        let status = PrStatus {
            lifecycle: BranchLifecycle::PrOpen,
            number: Some(42),
            url: None,
            review: Some(ReviewDecision::Approved),
            unresolved: Some(3),
            comments: Some(6),
        };
        store.upsert_scm_pr(ws, &status, 1).unwrap();
        store.upsert_scm_git(ws, true, 10, 4, 1).unwrap();
        ws
    }

    /// A cold start opens with the PR columns the last process saw, but
    /// leaves the throttle stamps empty so the first poll pass still
    /// refreshes every workspace. The cached diff is not seeded: its base
    /// branch may not be the one the dashboard diffs against.
    #[test]
    fn new_app_seeds_pr_columns_from_the_cache_without_throttling() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        let live = insert(&store, "live", dir.path());
        let gone = insert(&store, "gone", &dir.path().join("missing"));

        let app = App::new(store, std::path::PathBuf::from("/tmp/wsx-test")).unwrap();
        assert_eq!(app.pr_lifecycle.get(&live), Some(&BranchLifecycle::PrOpen));
        assert_eq!(app.pr_number.get(&live), Some(&42));
        assert_eq!(app.pr_review.get(&live), Some(&ReviewDecision::Approved));
        assert_eq!(app.pr_unresolved.get(&live), Some(&3));
        assert_eq!(app.pr_comments.get(&live), Some(&6));
        assert!(app.workspace_diff.is_empty());
        assert!(app.pr_last_poll_ms.is_empty());
        // No poll will ever refresh a missing worktree, so it gets no
        // verdict to keep forever.
        assert!(!app.pr_lifecycle.contains_key(&gone));
    }
}

#[cfg(test)]
mod strip_instances_tests {
    use super::*;
    use crate::data::store::NewWorkspace;
    use crate::pty::session::{AgentKind, SessionStatus};

    fn test_app() -> App {
        let store = crate::data::store::Store::open_in_memory().unwrap();
        App::new(store, std::path::PathBuf::from("/tmp/wsx-test")).unwrap()
    }

    impl App {
        /// Insert a fresh repo + workspace for this test, refresh the app so
        /// it's immediately reflected, and return the new workspace id. Each
        /// call needs a distinct `name` — `workspaces.worktree_path` is
        /// UNIQUE, and `name` seeds the fixture path.
        ///
        /// `pub(crate)` (not just private to this module) so other `cfg(test)`
        /// modules in the crate — e.g. `app::render`'s row-building tests —
        /// can reuse it instead of duplicating the fixture setup.
        pub(crate) fn test_workspace(&mut self, name: &str) -> crate::data::store::WorkspaceId {
            let repo = self
                .store
                .add_repo(
                    std::path::Path::new(&format!("/tmp/{name}-repo")),
                    name,
                    "wsx",
                )
                .unwrap();
            let ws = self
                .store
                .insert_workspace(&NewWorkspace {
                    repo_id: repo,
                    name,
                    branch: &format!("wsx/{name}"),
                    worktree_path: &std::path::PathBuf::from(format!("/tmp/{name}-repo/{name}")),
                    yolo: false,
                    agent: AgentKind::Claude,
                    shared: false,
                })
                .unwrap();
            self.refresh().unwrap();
            ws
        }

        /// Register a fake session for `id` with a directly-chosen `status`,
        /// via `SessionManager::insert_fake_session` — bypasses the real
        /// spawn path (no process, no agent binary, no Tokio runtime needed)
        /// so liveness-filtering tests can pick any status synchronously.
        ///
        /// `pub(crate)`, see `test_workspace` above for why.
        pub(crate) fn test_spawn_session(
            &mut self,
            id: crate::data::store::AgentInstanceId,
            status: SessionStatus,
        ) {
            self.sessions.insert_fake_session(id, status);
        }
    }

    #[test]
    fn peer_is_active_needs_fresh_output_from_a_live_session() {
        use std::sync::atomic::Ordering;
        let mut app = test_app();
        let ws = app.test_workspace("multi");
        let running = app.store.add_workspace_agent(ws, AgentKind::Codex).unwrap();
        let exited = app.store.add_workspace_agent(ws, AgentKind::Pi).unwrap();
        let unstarted = app.store.add_workspace_agent(ws, AgentKind::Omp).unwrap();
        app.refresh().unwrap();
        app.test_spawn_session(running.id, SessionStatus::Running { pid: 2 });
        app.test_spawn_session(exited.id, SessionStatus::Exited { code: 0 });
        let now = crate::util::time::now_ms_u64();
        for id in [running.id, exited.id] {
            let session = app.sessions.get(id).unwrap();
            session.activity_ms.store(now, Ordering::Relaxed);
        }

        assert!(app.peer_is_active(running.id));
        assert!(
            !app.peer_is_active(exited.id),
            "final output of an exited peer"
        );
        assert!(!app.peer_is_active(unstarted.id), "no session");
    }

    #[test]
    fn strip_instances_excludes_exited_but_keeps_never_started_peers() {
        let mut app = test_app();
        let ws = app.test_workspace("multi");
        let primary = app
            .store
            .add_primary_agent(ws, AgentKind::Claude, 1)
            .unwrap();
        let peer_running = app.store.add_workspace_agent(ws, AgentKind::Codex).unwrap();
        let peer_exited = app.store.add_workspace_agent(ws, AgentKind::Pi).unwrap();
        // `peer_never_started` gets no session entry at all — the state every
        // registered peer is in right after a wsx restart.
        let peer_never_started = app
            .store
            .add_workspace_agent(ws, AgentKind::Hermes)
            .unwrap();
        app.refresh().unwrap();

        app.test_spawn_session(primary.id, SessionStatus::Running { pid: 1 });
        app.test_spawn_session(peer_running.id, SessionStatus::Running { pid: 2 });
        app.test_spawn_session(peer_exited.id, SessionStatus::Exited { code: 0 });

        let strip: Vec<_> = app.strip_instances(ws).into_iter().map(|i| i.id).collect();
        assert_eq!(
            strip,
            vec![primary.id, peer_running.id, peer_never_started.id]
        );
    }

    #[test]
    fn strip_instances_is_empty_for_unknown_workspace() {
        let app = test_app();
        assert!(
            app.strip_instances(crate::data::store::WorkspaceId(9999))
                .is_empty()
        );
    }

    #[test]
    fn refresh_repopulates_the_agent_roster() {
        let mut app = test_app();
        let ws = app.test_workspace("rostered");
        app.store
            .add_primary_agent(ws, AgentKind::Claude, 1)
            .unwrap();
        app.refresh().unwrap();
        assert_eq!(app.agent_roster.get(&ws).map(|v| v.len()), Some(1));

        app.store.add_workspace_agent(ws, AgentKind::Codex).unwrap();
        // Stale until refresh — this is the cache contract every mutation
        // path has to respect.
        assert_eq!(app.agent_roster.get(&ws).map(|v| v.len()), Some(1));
        app.refresh().unwrap();
        assert_eq!(app.agent_roster.get(&ws).map(|v| v.len()), Some(2));
    }

    #[test]
    fn refresh_stops_sessions_whose_instance_row_was_removed() {
        let mut app = test_app();
        let ws = app.test_workspace("pruned");
        let primary = app
            .store
            .add_primary_agent(ws, AgentKind::Claude, 1)
            .unwrap();
        let peer = app.store.add_workspace_agent(ws, AgentKind::Codex).unwrap();
        app.refresh().unwrap();
        app.test_spawn_session(primary.id, SessionStatus::Running { pid: 1 });
        app.test_spawn_session(peer.id, SessionStatus::Running { pid: 2 });

        // What `wsx agent remove` does from another process: the row goes,
        // the TUI's session is left for the next refresh to notice.
        app.store.remove_workspace_agent(peer.id).unwrap();
        app.refresh().unwrap();

        assert!(app.sessions.get(peer.id).is_none());
        assert!(app.sessions.get(primary.id).is_some());
    }

    #[test]
    fn attach_refuses_a_workspace_being_archived() {
        let mut app = test_app();
        let ws = app.test_workspace("doomed");
        app.in_flight.insert(
            ws,
            crate::data::in_flight::InFlight::archive(
                crate::data::progress::SetupProgress::shared(),
                tokio_util::sync::CancellationToken::new(),
            ),
        );
        // Archive kills the workspace's tmux sessions first, precisely so a live
        // agent cannot dirty the worktree during teardown. Attaching would
        // respawn one into a directory that is being deleted.
        attach_workspace(&mut app, ws).unwrap();
        assert!(
            !matches!(app.view, View::Attached(_)),
            "attach must be refused while an archive is in flight"
        );
    }

    #[test]
    fn attach_allows_a_workspace_that_is_only_provisioning() {
        let mut app = test_app();
        let ws = app.test_workspace("fresh");
        app.in_flight.insert(
            ws,
            crate::data::in_flight::InFlight::create(
                crate::data::progress::SetupProgress::shared(),
                tokio_util::sync::CancellationToken::new(),
            ),
        );
        // Dropping in while setup runs is the entire point of this feature.
        // Only archive is unsafe. (`assert!(!x)`, not `assert!(x == false)` —
        // clippy's `bool_assert_comparison` is denied by CI.)
        assert!(
            !crate::app::session::attach_is_blocked(&app, ws),
            "provisioning must not block attach"
        );
    }

    /// F4 regression: `ensure_workspace_session` itself must refuse while an
    /// archive is in flight, not merely `attach_workspace`'s wrapper. This is
    /// what closes the bypass routes (chip click / chord / reply Enter,
    /// `restore_attached_state`'s side-pane spawns, `switch_focused_pane_to`)
    /// that called `ensure_workspace_session`/`ensure_instance_session`
    /// directly without ever consulting `attach_is_blocked`.
    #[test]
    fn ensure_workspace_session_refuses_when_archive_in_flight() {
        let mut app = test_app();
        let ws = app.test_workspace("archiving");
        app.in_flight.insert(
            ws,
            crate::data::in_flight::InFlight::archive(
                crate::data::progress::SetupProgress::shared(),
                tokio_util::sync::CancellationToken::new(),
            ),
        );
        let outcome = crate::app::ensure_workspace_session(&mut app, ws).unwrap();
        assert_eq!(outcome, crate::app::AttachReady::Refused);
        assert!(
            app.primary_instance(ws)
                .and_then(|i| app.sessions.get(i))
                .is_none(),
            "must not spawn a session while an archive is tearing the workspace down"
        );
    }

    /// F4 regression, non-primary half: `ensure_instance_session` delegates
    /// to `ensure_workspace_session` for primary instances (covered above),
    /// but a non-primary (added) instance never reaches that delegation, so
    /// it needs its own `attach_is_blocked` check — this is exactly the
    /// "make sure non-primary instances are guarded too" requirement.
    #[test]
    fn ensure_instance_session_refuses_non_primary_when_archive_in_flight() {
        let mut app = test_app();
        let ws = app.test_workspace("archiving-peer");
        let peer = app.store.add_workspace_agent(ws, AgentKind::Codex).unwrap();
        app.in_flight.insert(
            ws,
            crate::data::in_flight::InFlight::archive(
                crate::data::progress::SetupProgress::shared(),
                tokio_util::sync::CancellationToken::new(),
            ),
        );
        let outcome = crate::app::ensure_instance_session(&mut app, peer.id, false).unwrap();
        assert_eq!(outcome, crate::app::AttachReady::Refused);
        assert!(
            app.sessions.get(peer.id).is_none(),
            "must not spawn a peer session while an archive is tearing the workspace down"
        );
    }

    /// A primary instance routed through `ensure_instance_session` must be
    /// refused too — via delegation to `ensure_workspace_session` — and must
    /// NOT be double-guarded (i.e. this must not panic/loop and must return
    /// the same single `Refused`, proving the delegation path is taken
    /// rather than a duplicate local check).
    #[test]
    fn ensure_instance_session_refuses_primary_via_delegation_when_archive_in_flight() {
        let mut app = test_app();
        let ws = app.test_workspace("archiving-primary");
        let primary = app
            .store
            .add_primary_agent(ws, AgentKind::Claude, 0)
            .unwrap();
        app.in_flight.insert(
            ws,
            crate::data::in_flight::InFlight::archive(
                crate::data::progress::SetupProgress::shared(),
                tokio_util::sync::CancellationToken::new(),
            ),
        );
        let outcome = crate::app::ensure_instance_session(&mut app, primary.id, false).unwrap();
        assert_eq!(outcome, crate::app::AttachReady::Refused);
    }

    /// A workspace whose worktree is gone (a create git refused, or a
    /// worktree deleted by hand) must not start its agent anywhere else. The
    /// spawn is refused, and the ensure turns that into an error pointing at
    /// archive rather than an `Err`, which would end the event loop.
    #[test]
    fn ensure_workspace_session_refuses_a_missing_worktree() {
        // A binary that cannot be found, so a spawn that got past the guard
        // fails as AgentMissing instead of launching a real agent.
        let home = tempfile::TempDir::new().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        env.set("HOME", home.path());
        env.set("WSX_CLAUDE_BIN", "/nonexistent/wsx-test-bin-does-not-exist");
        let mut app = test_app();
        app.store.set_setting("mcp_mirror", "off").unwrap();
        let ws = app.test_workspace("vanished");
        // Settled, as the issue's row was: a create git refused.
        app.store
            .set_workspace_state(ws, crate::data::store::WorkspaceState::Failed)
            .unwrap();
        assert!(
            !app.workspace_path(ws).unwrap().exists(),
            "the fixture's worktree must not exist"
        );

        let outcome = crate::app::ensure_workspace_session(&mut app, ws).unwrap();
        assert_eq!(outcome, crate::app::AttachReady::WorktreeMissing);
        assert!(
            app.primary_instance(ws)
                .and_then(|i| app.sessions.get(i))
                .is_none(),
            "no session may be started for a missing worktree"
        );
        match &app.modal {
            Some(crate::ui::modal::Modal::Error { message }) => {
                assert!(message.contains("'vanished'"), "{message}");
                assert!(message.contains("Archive the workspace"), "{message}");
            }
            other => panic!("expected an error modal, got {other:?}"),
        }
    }

    /// An added agent is refused the same way, and a background caller
    /// (`surface_missing = false`) gets no modal, as with a missing binary.
    #[test]
    fn ensure_instance_session_refuses_a_missing_worktree_quietly() {
        let home = tempfile::TempDir::new().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        env.set("HOME", home.path());
        env.set("WSX_CLAUDE_BIN", "/nonexistent/wsx-test-bin-does-not-exist");
        let mut app = test_app();
        app.store.set_setting("mcp_mirror", "off").unwrap();
        let ws = app.test_workspace("vanished-peer");
        // Settled, as after a worktree deleted by hand.
        app.store
            .set_workspace_state(ws, crate::data::store::WorkspaceState::Ready)
            .unwrap();
        let peer = app
            .store
            .add_workspace_agent(ws, AgentKind::Claude)
            .unwrap();

        let outcome = crate::app::ensure_instance_session(&mut app, peer.id, false).unwrap();
        assert_eq!(outcome, crate::app::AttachReady::WorktreeMissing);
        assert!(app.sessions.get(peer.id).is_none());
        assert!(app.modal.is_none(), "a background ensure must stay quiet");
    }

    /// A create that has not made its worktree yet is not missing one. Enter
    /// on its Provisioning row, or a message drained to it, is refused
    /// quietly and retried, rather than told to archive a row that is about
    /// to become healthy.
    #[test]
    fn ensure_refuses_quietly_while_the_create_has_not_made_the_worktree() {
        let home = tempfile::TempDir::new().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        env.set("HOME", home.path());
        env.set("WSX_CLAUDE_BIN", "/nonexistent/wsx-test-bin-does-not-exist");
        let mut app = test_app();
        app.store.set_setting("mcp_mirror", "off").unwrap();
        // Inserted `Pending`, as every create's row is until its worktree
        // exists, whether the create runs here or in another process.
        let ws = app.test_workspace("provisioning");
        app.store
            .add_primary_agent(ws, AgentKind::Claude, 0)
            .unwrap();
        let peer = app
            .store
            .add_workspace_agent(ws, AgentKind::Claude)
            .unwrap();

        let outcome = crate::app::ensure_workspace_session(&mut app, ws).unwrap();
        assert_eq!(outcome, crate::app::AttachReady::Refused);
        let outcome = crate::app::ensure_instance_session(&mut app, peer.id, true).unwrap();
        assert_eq!(outcome, crate::app::AttachReady::Refused);
        assert!(
            app.modal.is_none(),
            "no advice to archive a row still being created"
        );
        assert!(app.sessions.get(peer.id).is_none());
    }

    /// The message drain ensures with `surface_missing = false`, and a primary
    /// instance is handed on to the path `ensure_workspace_session` uses,
    /// which used to raise its modal regardless. That replaced whatever the
    /// user had open, such as a half-typed new-workspace name.
    #[test]
    fn a_background_ensure_of_a_primary_leaves_the_users_modal_alone() {
        let home = tempfile::TempDir::new().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        env.set("HOME", home.path());
        env.set("WSX_CLAUDE_BIN", "/nonexistent/wsx-test-bin-does-not-exist");
        let mut app = test_app();
        app.store.set_setting("mcp_mirror", "off").unwrap();
        // A settled workspace whose worktree is gone.
        let gone = app.test_workspace("primary-gone");
        app.store
            .set_workspace_state(gone, crate::data::store::WorkspaceState::Ready)
            .unwrap();
        let gone_primary = app
            .store
            .add_primary_agent(gone, AgentKind::Claude, 0)
            .unwrap();
        // One with a real worktree but no agent binary.
        let worktree = tempfile::TempDir::new().unwrap();
        let repo = app
            .store
            .add_repo(
                std::path::Path::new("/tmp/no-binary-repo"),
                "no-binary",
                "wsx",
            )
            .unwrap();
        let no_binary = app
            .store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "no-binary",
                branch: "wsx/no-binary",
                worktree_path: worktree.path(),
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        app.store
            .set_workspace_state(no_binary, crate::data::store::WorkspaceState::Ready)
            .unwrap();
        let no_binary_primary = app
            .store
            .add_primary_agent(no_binary, AgentKind::Claude, 0)
            .unwrap();
        app.refresh().unwrap();

        let typing = crate::ui::modal::Modal::NewWorkspace {
            repo_id: repo,
            name_buffer: "half-typ".to_string(),
            tags_buffer: String::new(),
            tags_focused: false,
            yolo: false,
            shared: false,
            agent: AgentKind::Claude,
            notice: None,
        };
        for (inst, expected) in [
            (gone_primary.id, crate::app::AttachReady::WorktreeMissing),
            (no_binary_primary.id, crate::app::AttachReady::AgentMissing),
        ] {
            app.modal = Some(typing.clone());
            let outcome = crate::app::ensure_instance_session(&mut app, inst, false).unwrap();
            assert_eq!(outcome, expected);
            assert!(
                matches!(
                    &app.modal,
                    Some(crate::ui::modal::Modal::NewWorkspace { name_buffer, .. })
                        if name_buffer == "half-typ"
                ),
                "{expected:?}: the user's modal must survive, got {:?}",
                app.modal
            );
        }

        // An interactive caller still gets told.
        app.modal = None;
        let outcome = crate::app::ensure_instance_session(&mut app, gone_primary.id, true).unwrap();
        assert_eq!(outcome, crate::app::AttachReady::WorktreeMissing);
        assert!(matches!(
            app.modal,
            Some(crate::ui::modal::Modal::Error { .. })
        ));
    }

    /// A `Pending` row older than the startup sweep's cutoff belongs to a
    /// create that died, such as a CLI create killed mid-fetch, and nothing
    /// will move it on before the next restart. Waiting on it would refuse
    /// Enter silently and retry its messages every heartbeat for the whole
    /// session. A create in flight here is still waited on, however long it
    /// has been running.
    #[test]
    fn only_a_live_create_is_waited_on() {
        let home = tempfile::TempDir::new().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        env.set("HOME", home.path());
        env.set("WSX_CLAUDE_BIN", "/nonexistent/wsx-test-bin-does-not-exist");
        let mut app = test_app();
        app.store.set_setting("mcp_mirror", "off").unwrap();
        let ws = app.test_workspace("died-mid-create");
        let past_cutoff = crate::data::store::now_ms()
            - crate::data::store::STALE_PENDING_AFTER.as_millis() as i64
            - 1_000;
        app.store
            .conn()
            .execute(
                "UPDATE workspaces SET created_at = ?1 WHERE id = ?2",
                rusqlite::params![past_cutoff, ws.0],
            )
            .unwrap();

        let outcome = crate::app::ensure_workspace_session(&mut app, ws).unwrap();
        assert_eq!(outcome, crate::app::AttachReady::WorktreeMissing);

        app.modal = None;
        app.in_flight.insert(
            ws,
            crate::data::in_flight::InFlight::create(
                crate::data::progress::SetupProgress::shared(),
                tokio_util::sync::CancellationToken::new(),
            ),
        );
        let outcome = crate::app::ensure_workspace_session(&mut app, ws).unwrap();
        assert_eq!(outcome, crate::app::AttachReady::Refused);
        assert!(app.modal.is_none());
    }

    /// A refused spawn must not leave anything behind for the path it
    /// refused. The MCP mirror ran first and wrote a `~/.claude.json` entry
    /// for the missing worktree, and while a create was still running the
    /// drain's retries rewrote that file every heartbeat, racing Claude
    /// Code's own writes to it.
    #[test]
    fn a_refused_spawn_does_not_mirror_mcp_servers_for_the_missing_worktree() {
        let home = tempfile::TempDir::new().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        env.set("HOME", home.path());
        env.set("WSX_CLAUDE_BIN", "/nonexistent/wsx-test-bin-does-not-exist");
        let claude_json = home.path().join(".claude.json");
        let seeded = r#"{"projects":{"/tmp/mirror-repo":{"mcpServers":{"x":{"command":"true"}}}}}"#;
        std::fs::write(&claude_json, seeded).unwrap();
        let mut app = test_app();
        assert!(
            crate::agent::mcp::enabled(&app.store),
            "mirroring is on by default"
        );
        let ws = app.test_workspace("mirror");
        app.store
            .add_primary_agent(ws, AgentKind::Claude, 0)
            .unwrap();
        let peer = app
            .store
            .add_workspace_agent(ws, AgentKind::Claude)
            .unwrap();

        // Still being created, then settled: neither may touch the file.
        let outcome = crate::app::ensure_workspace_session(&mut app, ws).unwrap();
        assert_eq!(outcome, crate::app::AttachReady::Refused);
        app.store
            .set_workspace_state(ws, crate::data::store::WorkspaceState::Ready)
            .unwrap();
        let outcome = crate::app::ensure_instance_session(&mut app, peer.id, false).unwrap();
        assert_eq!(outcome, crate::app::AttachReady::WorktreeMissing);

        assert_eq!(std::fs::read_to_string(&claude_json).unwrap(), seeded);
    }

    /// A quit mid-create leaves the row `Pending` with setup `Cancelled`, and
    /// nothing will finish it, so it gets the missing-worktree handling.
    #[test]
    fn a_create_abandoned_by_quit_counts_as_settled() {
        let home = tempfile::TempDir::new().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        env.set("HOME", home.path());
        env.set("WSX_CLAUDE_BIN", "/nonexistent/wsx-test-bin-does-not-exist");
        let mut app = test_app();
        app.store.set_setting("mcp_mirror", "off").unwrap();
        let ws = app.test_workspace("abandoned");
        app.store
            .set_setup_status(ws, crate::data::store::SetupStatus::Cancelled)
            .unwrap();

        let outcome = crate::app::ensure_workspace_session(&mut app, ws).unwrap();
        assert_eq!(outcome, crate::app::AttachReady::WorktreeMissing);
        assert!(matches!(
            app.modal,
            Some(crate::ui::modal::Modal::Error { .. })
        ));
    }
}
