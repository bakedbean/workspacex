//! What the dashboard cursor is pointing at, and moving it by name.

use super::*;

/// See [`App::poll_view`].
pub(crate) struct PollView {
    pub(crate) focused: std::collections::HashSet<crate::data::store::WorkspaceId>,
    filtering: bool,
}

impl App {
    /// The durable, authoritative selection target. Returns
    /// `dashboard.selection` rather than indexing `selectable`, so the
    /// selection survives a temporarily-hidden row (folded repo / filter /
    /// quiet repo) instead of silently following the index onto a neighbor.
    pub fn selected_target(&self) -> Option<SelectionTarget> {
        self.dashboard.selection.clone()
    }

    /// The repo the selection belongs to: the header itself, a workspace's
    /// owner, or a hidden group's repo.
    /// With nothing selected, the repo the dashboard is focused on, so `n`
    /// in an empty focus view still creates in that repo.
    pub(crate) fn selected_repo(&self) -> Option<crate::data::store::RepoId> {
        let Some(target) = self.selected_target() else {
            return self.dashboard.focused_repo;
        };
        match target {
            SelectionTarget::Repo(id)
            | SelectionTarget::HiddenGroup { repo: id, .. }
            | SelectionTarget::Elsewhere { repo: id, .. }
            | SelectionTarget::FocusSection { repo: id, .. } => Some(id),
            SelectionTarget::Workspace(wid) => self
                .workspaces
                .iter()
                .find(|(_, w)| w.id == wid)
                .map(|(rid, _)| *rid),
        }
    }

    /// The repo whose header bar the dashboard shows: a selected repo
    /// header, or in the focus view any selection that isn't a workspace.
    pub(crate) fn bar_repo_header(&self) -> Option<crate::data::store::RepoId> {
        match self.selected_target() {
            Some(SelectionTarget::Repo(id)) => Some(id),
            Some(SelectionTarget::Workspace(_)) => None,
            _ => self.dashboard.focused_repo,
        }
    }

    /// Set the selection by index into the current `selectable`, keeping the
    /// durable `selection` target and the `selected` nav cursor in sync. Use
    /// this anywhere selection *intent* changes via an index (nav, click,
    /// landing on a freshly-created workspace).
    pub(crate) fn select_index(&mut self, idx: usize) {
        self.dashboard.selected = idx;
        self.dashboard.selection = self.selectable.get(idx).cloned();
    }

    /// The facts hide rules test for `ws`, from the app's caches. Every hide
    /// decision goes through here so rows, selection and picker counts agree.
    pub(crate) fn hide_subject(
        &self,
        ws: crate::data::store::WorkspaceId,
    ) -> crate::data::hide_rules::HideSubject {
        let idle_secs = crate::app::render::dashboard::workspace_age_secs(
            self,
            ws,
            crate::util::time::now_ms(),
        );
        self.hide_subject_with_age(ws, idle_secs)
    }

    /// `hide_subject` with the age already in hand (the row builder has it).
    pub(crate) fn hide_subject_with_age(
        &self,
        ws: crate::data::store::WorkspaceId,
        idle_secs: Option<u64>,
    ) -> crate::data::hide_rules::HideSubject {
        let workspace = self
            .workspaces
            .iter()
            .find(|(_, w)| w.id == ws)
            .map(|(_, w)| w);
        self.hide_subject_of(ws, workspace, idle_secs)
    }

    /// `hide_subject_with_age` with the workspace row already in hand.
    fn hide_subject_of(
        &self,
        ws: crate::data::store::WorkspaceId,
        workspace: Option<&crate::data::store::Workspace>,
        idle_secs: Option<u64>,
    ) -> crate::data::hide_rules::HideSubject {
        use crate::data::store::ReportedState;
        let dirty = self
            .workspace_status
            .get(&ws)
            .is_some_and(|s| s.modified > 0 || s.untracked > 0);
        let ahead = self
            .workspace_ahead_of_base
            .get(&ws)
            .is_some_and(|n| *n > 0);
        let session_live = self.session_live(ws);
        let reported_live = matches!(
            self.fresh_reported_status(ws).map(|r| r.state),
            Some(
                ReportedState::Working
                    | ReportedState::Waiting
                    | ReportedState::Blocked
                    | ReportedState::Busy
            )
        );
        let tags = workspace.map(|w| w.tags.clone()).unwrap_or_default();
        // Creation counts as activity, so a fresh workspace isn't hidden
        // before anyone has touched it.
        let created_secs = workspace
            .filter(|w| w.created_at > 0)
            .map(|w| ((crate::util::time::now_ms() - w.created_at).max(0) / 1000) as u64);
        let idle_secs = match (idle_secs, created_secs) {
            (Some(a), Some(c)) => Some(a.min(c)),
            (a, c) => a.or(c),
        };
        crate::data::hide_rules::HideSubject {
            lifecycle: self.pr_lifecycle.get(&ws).copied(),
            work_in_progress: dirty || ahead,
            agent_live: session_live || reported_live,
            idle_secs,
            tags,
        }
    }

    /// A running agent session in `ws`, local or shared-detached.
    pub(crate) fn session_live(&self, ws: crate::data::store::WorkspaceId) -> bool {
        self.agent_roster.get(&ws).is_some_and(|instances| {
            instances.iter().any(|inst| {
                self.sessions.get(inst.id).is_some_and(|s| {
                    matches!(
                        *s.status.read().unwrap(),
                        crate::pty::session::SessionStatus::Running { .. }
                    )
                })
            })
        }) || self.shared_detached.contains(&ws)
    }

    /// Facts `poll_dormant` needs that don't vary by workspace, gathered once
    /// per poll pass.
    pub(crate) fn poll_view(&self) -> PollView {
        let mut focused = std::collections::HashSet::new();
        if let Some(SelectionTarget::Workspace(ws)) = self.selected_target() {
            focused.insert(ws);
        }
        if let crate::ui::View::Attached(s) = &self.view {
            focused.extend(s.leaves().into_iter().map(|t| t.workspace_id));
        }
        // Any active search lists hidden rows flat, the updates panel's too.
        let nonempty = |f: &Option<String>| f.as_deref().is_some_and(|f| !f.is_empty());
        let filtering = nonempty(&self.dashboard.filter)
            || self.dashboard.status_filter.is_some()
            || matches!(&self.modal, Some(crate::ui::modal::Modal::UpdatesPanel { filter, .. }) if nonempty(filter));
        PollView { focused, filtering }
    }

    /// Whether the poll loops leave `w` alone: a merged PR or a collapsed
    /// hidden group, and not in focus.
    pub(crate) fn poll_dormant(
        &self,
        view: &PollView,
        w: &crate::data::store::Workspace,
        repo: &crate::data::store::Repo,
    ) -> bool {
        if view.focused.contains(&w.id) {
            return false;
        }
        if self.pr_lifecycle.get(&w.id) == Some(&crate::git::forge::BranchLifecycle::PrMerged) {
            return true;
        }
        if view.filtering || repo.hide_rules.is_empty() {
            return false;
        }
        let age = crate::app::render::dashboard::workspace_age_secs(
            self,
            w.id,
            crate::util::time::now_ms(),
        );
        repo.hide_rules
            .classify(&self.hide_subject_of(w.id, Some(w), age))
            .is_some_and(|rule| !self.dashboard.expanded_hidden.contains(&(repo.id, rule)))
    }

    /// The group whose rule hides `ws`, ignoring any active `/` filter.
    pub(crate) fn hidden_group_of(
        &self,
        ws: crate::data::store::WorkspaceId,
    ) -> Option<(
        crate::data::store::RepoId,
        crate::data::hide_rules::HideRule,
    )> {
        let rid = self
            .workspaces
            .iter()
            .find(|(_, w)| w.id == ws)
            .map(|(r, _)| *r)?;
        let repo = self.repos.iter().find(|r| r.id == rid)?;
        repo.hide_rules
            .classify(&self.hide_subject(ws))
            .map(|rule| (rid, rule))
    }

    /// The tag of the tag group the selection is on or inside. A status filter
    /// lists hidden rows flat, so a row isn't in a group while one is active.
    pub(crate) fn selected_group_tag(&self) -> Option<String> {
        let rule = match self.selected_target()? {
            SelectionTarget::HiddenGroup { rule, .. } => rule,
            SelectionTarget::Workspace(id) if self.dashboard.status_filter.is_none() => {
                self.hidden_group_of(id)?.1
            }
            _ => return None,
        };
        match rule {
            crate::data::hide_rules::HideRule::Tag(tag) => Some(tag.to_string()),
            crate::data::hide_rules::HideRule::Pr(_) => None,
        }
    }

    /// Whether the attached view's top bar leaves `ws` out: the repo's hide
    /// rules, minus tag rules for a workspace carrying a `top_bar_show_tags` tag.
    pub(crate) fn hidden_from_top_bar(&self, ws: crate::data::store::WorkspaceId) -> bool {
        let Some(rid) = self
            .workspaces
            .iter()
            .find(|(_, w)| w.id == ws)
            .map(|(r, _)| *r)
        else {
            return false;
        };
        self.repos.iter().find(|r| r.id == rid).is_some_and(|repo| {
            !repo.hide_rules.is_empty()
                && repo
                    .hide_rules
                    .hides_unless_shown(&self.hide_subject(ws), &self.dashboard.top_bar_show_tags)
        })
    }

    /// Select a workspace by repo name + workspace slug, unfolding its repo.
    /// Returns false if the pair doesn't exist or is otherwise unselectable. A
    /// hidden workspace's group is expanded and the selection resolves on the
    /// next draw.
    /// Used by automation surfaces (waybar jump, `wsx --select`).
    pub fn select_workspace_by_name(&mut self, repo_name: &str, slug: &str) -> bool {
        let Some(repo_id) = self
            .repos
            .iter()
            .find(|r| r.name == repo_name)
            .map(|r| r.id)
        else {
            return false;
        };
        let Some(ws_id) = self
            .workspaces
            .iter()
            .find(|(rid, w)| *rid == repo_id && w.name == slug)
            .map(|(_, w)| w.id)
        else {
            return false;
        };
        self.dashboard.folded.insert(repo_id.0 as u64, false);
        // A hidden workspace isn't in `selectable` until its group expands;
        // expand it and let the next draw's reconcile resolve the index. An
        // active filter bypasses hiding, so `selectable` already answers.
        let filtering = self
            .dashboard
            .filter
            .as_deref()
            .is_some_and(|f| !f.is_empty());
        if let Some(group) = self.hidden_group_of(ws_id).filter(|_| !filtering) {
            self.dashboard.expanded_hidden.insert(group);
            if !self.selectable.contains(&SelectionTarget::Workspace(ws_id)) {
                self.dashboard.selection = Some(SelectionTarget::Workspace(ws_id));
                return true;
            }
        }
        match self
            .selectable
            .iter()
            .position(|t| *t == SelectionTarget::Workspace(ws_id))
        {
            Some(idx) => {
                self.select_index(idx);
                true
            }
            None => false,
        }
    }

    /// Select a workspace by repo name + slug and attach to it — the
    /// programmatic equivalent of highlighting the row and pressing Enter.
    /// Returns false when the pair doesn't exist. A missing agent binary
    /// surfaces as the in-TUI `AgentMissing` modal (attach aborts, selection
    /// and any attention marker stay); other attach errors are logged. Either
    /// way automation callers still land on the right row.
    /// Used by automation surfaces (waybar jump, `wsx --select`).
    pub fn open_workspace_by_name(&mut self, repo_name: &str, slug: &str) -> bool {
        if !self.select_workspace_by_name(repo_name, slug) {
            return false;
        }
        let Some(SelectionTarget::Workspace(ws_id)) = self.selected_target() else {
            return false;
        };
        if let Err(e) = attach_workspace(self, ws_id) {
            tracing::warn!(error = %e, "automation attach failed; staying on dashboard");
        }
        true
    }

    /// Whether a selection target still refers to a live repo/workspace.
    /// Used by `reconcile_selection` to tell a temporarily-hidden target
    /// (park it) from a removed one (fall back to a neighbor).
    pub(crate) fn selection_target_exists(&self, t: SelectionTarget) -> bool {
        match t {
            SelectionTarget::Repo(id) => self.repos.iter().any(|r| r.id == id),
            SelectionTarget::Workspace(id) => self.workspaces.iter().any(|(_, w)| w.id == id),
            SelectionTarget::HiddenGroup { repo, .. }
            | SelectionTarget::Elsewhere { repo, .. }
            | SelectionTarget::FocusSection { repo, .. } => self.repos.iter().any(|r| r.id == repo),
        }
    }

    /// Retarget the focused attached pane to `inst` (switching the visible agent
    /// in place), spawning its session if needed. No-op if not in attached view
    /// or the instance is unknown.
    pub(crate) fn switch_focused_pane_to(
        &mut self,
        inst: crate::data::store::AgentInstanceId,
    ) -> Result<()> {
        // Only retarget once the session is actually ready. On a missing
        // binary, ensure_instance_session sets the AgentMissing modal and
        // returns AgentMissing WITHOUT spawning — retargeting anyway would
        // point the focused leaf at a sessionless instance, and the next
        // draw's "leaf session missing -> bounce to Dashboard" guard would
        // then collapse the whole split. Same for Refused (a live archive
        // refused the ensure) and WorktreeMissing. Mirror attach_workspace
        // and bail.
        match ensure_instance_session(self, inst, true)? {
            AttachReady::Ok => {}
            AttachReady::AgentMissing | AttachReady::Refused | AttachReady::WorktreeMissing => {
                return Ok(());
            }
        }
        let Some(instance) = self.store.workspace_agents_by_id(inst)? else {
            return Ok(());
        };
        if let crate::ui::View::Attached(state) = &mut self.view {
            let target = crate::ui::split::AttachTarget {
                workspace_id: instance.workspace_id,
                instance: inst,
            };
            let path = state.focus.clone();
            state.set_leaf_target(&path, target);
        }
        Ok(())
    }
}

/// Zero detail-bar scroll offsets and update the sentinel when the
/// bar's subject (a workspace or a repo header) changes. Called by
/// `app::render::draw` before the
/// detail bar renders. Takes the two fields by mutable reference rather
/// than `&mut App` so the caller can hold an immutable borrow of
/// `app.workspaces` (or another field) at the same call site — direct
/// field access lets the borrow checker split disjoint borrows where a
/// method on `&mut App` cannot.
pub(crate) fn reset_detail_scroll_on_target_change<T: PartialEq>(
    offsets: &mut [u16],
    last_target: &mut Option<T>,
    current: Option<T>,
) {
    if *last_target != current {
        offsets.iter_mut().for_each(|o| *o = 0);
        *last_target = current;
    }
}

#[cfg(test)]
mod selection_helper_tests {
    use super::*;
    use crate::data::store::{NewWorkspace, Store};
    use std::path::PathBuf;

    fn app_with_one_workspace() -> (App, crate::data::store::WorkspaceId) {
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "x")
            .unwrap();
        let w = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "a",
                branch: "x/a",
                worktree_path: std::path::Path::new("/tmp/r/a"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        let app = App::new(store, PathBuf::from("/tmp/wsx-test")).unwrap();
        (app, w)
    }

    #[test]
    fn select_index_sets_both_fields() {
        let (mut app, w) = app_with_one_workspace();
        let idx = app
            .selectable
            .iter()
            .position(|t| *t == SelectionTarget::Workspace(w))
            .unwrap();
        app.select_index(idx);
        assert_eq!(app.dashboard.selected, idx);
        assert_eq!(app.dashboard.selection, Some(SelectionTarget::Workspace(w)));
    }

    #[test]
    fn selected_target_returns_durable_selection_not_index() {
        let (mut app, w) = app_with_one_workspace();
        app.dashboard.selection = Some(SelectionTarget::Workspace(w));
        // Deliberately desync the index to a different slot (the repo header).
        app.dashboard.selected = 0;
        assert_eq!(
            app.selected_target(),
            Some(SelectionTarget::Workspace(w)),
            "selected_target follows the durable selection, not the index"
        );
    }

    #[test]
    fn selection_target_exists_tracks_workspaces_and_repos() {
        let (app, w) = app_with_one_workspace();
        let repo_id = app.repos[0].id;
        assert!(app.selection_target_exists(SelectionTarget::Workspace(w)));
        assert!(app.selection_target_exists(SelectionTarget::Repo(repo_id)));
        assert!(!app.selection_target_exists(SelectionTarget::Workspace(
            crate::data::store::WorkspaceId(9999)
        )));
    }
}

#[cfg(test)]
mod select_by_name_tests {
    use super::*;
    use crate::data::store::{NewWorkspace, Store};
    use std::path::PathBuf;

    fn app_with_one_workspace() -> App {
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "x")
            .unwrap();
        store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "a",
                branch: "x/a",
                // An existing directory: `open_selects_and_attaches` really
                // spawns the agent in it.
                worktree_path: std::path::Path::new("."),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        App::new(store, PathBuf::from("/tmp/wsx-test")).unwrap()
    }

    #[test]
    fn selects_existing_workspace_and_unfolds_repo() {
        let mut app = app_with_one_workspace();
        let repo_name = app.repos[0].name.clone();
        let ws = app.workspaces[0].1.clone();
        app.dashboard.folded.insert(app.repos[0].id.0 as u64, true); // folded → must unfold
        assert!(app.select_workspace_by_name(&repo_name, &ws.name));
        assert_eq!(
            app.dashboard.folded.get(&(app.repos[0].id.0 as u64)),
            Some(&false)
        );
        assert_eq!(
            app.selected_target(),
            Some(SelectionTarget::Workspace(ws.id))
        );
    }

    #[test]
    fn unknown_names_return_false_and_leave_selection_alone() {
        let mut app = app_with_one_workspace();
        let before = app.selected_target();
        assert!(!app.select_workspace_by_name("nope", "nothing"));
        assert!(!app.select_workspace_by_name(&app.repos[0].name.clone(), "nothing"));
        assert_eq!(app.selected_target(), before);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn open_selects_and_attaches() {
        let mut env = crate::test_support::EnvGuard::new();
        env.set(
            "WSX_CLAUDE_BIN",
            crate::test_support::cat_ignore_args_path(),
        );
        let mut app = app_with_one_workspace();
        let repo_name = app.repos[0].name.clone();
        let ws = app.workspaces[0].1.clone();
        assert!(app.open_workspace_by_name(&repo_name, &ws.name));
        assert_eq!(
            app.selected_target(),
            Some(SelectionTarget::Workspace(ws.id))
        );
        assert!(
            matches!(&app.view, crate::ui::View::Attached(s)
                if s.focused_target().map(|t| t.workspace_id) == Some(ws.id)),
            "open_workspace_by_name should attach like Enter does; got {:?}",
            app.view
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn open_unknown_returns_false_and_stays_on_dashboard() {
        let mut app = app_with_one_workspace();
        assert!(!app.open_workspace_by_name("nope", "nothing"));
        assert!(matches!(app.view, crate::ui::View::Dashboard));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn open_with_missing_agent_keeps_attention_and_dashboard() {
        let mut env = crate::test_support::EnvGuard::new();
        env.set("WSX_CLAUDE_BIN", "/nonexistent/claude-not-here");
        let mut app = app_with_one_workspace();
        let repo_name = app.repos[0].name.clone();
        let ws = app.workspaces[0].1.clone();
        app.workspace_needs_attention.insert(ws.id);
        assert!(app.open_workspace_by_name(&repo_name, &ws.name));
        assert!(matches!(app.view, crate::ui::View::Dashboard));
        assert!(
            app.workspace_needs_attention.contains(&ws.id),
            "a jump that could not attach must not dismiss attention"
        );
        assert_eq!(
            app.selected_target(),
            Some(SelectionTarget::Workspace(ws.id)),
            "selection should still land on the row"
        );
    }
}

impl App {
    /// Write each workspace's `HideSubject::in_progress` to the store when it
    /// changes, so `wsx shared list` on this host hides workspaces the way
    /// this dashboard does: it can test every other fact itself, but not a
    /// running session or recent activity. Runs on the event loop, so a busy
    /// store is skipped and the change written on a later tick.
    pub(crate) fn record_hide_in_progress(&mut self) {
        let ids: Vec<_> = self.workspaces.iter().map(|(_, w)| w.id).collect();
        for id in ids {
            let now = self.hide_subject(id).in_progress();
            if self.hide_in_progress_recorded.get(&id) == Some(&now) {
                continue;
            }
            let wrote = self
                .store
                .without_busy_wait(|| self.store.set_workspace_hide_in_progress(id, now));
            match wrote {
                Ok(()) => {
                    self.hide_in_progress_recorded.insert(id, now);
                }
                Err(e) => {
                    tracing::debug!(error = %e, "hide_in_progress not recorded; retrying");
                    return;
                }
            }
        }
    }
}
