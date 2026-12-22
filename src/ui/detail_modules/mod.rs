//! Detail-bar modules. Pluggable units that render into a container
//! slot in a detail bar: the workspace bar, or a repo header's bar. A
//! module's [`ModuleScope`] says which bars it can render in. The host (chrome layer in
//! `src/ui/dashboard/detail.rs`) iterates over configured container
//! IDs, looks each up in the `Registry`, and dispatches `render`.
//!
//! See `docs/superpowers/specs/2026-05-25-detail-bar-modules-design.md`.

use crate::activity::events::WorkspaceEvents;
use crate::activity::proc::ProcInfo;
use crate::data::store::{Repo, Workspace, WorkspaceRecap};
use crate::git::DiffStats;
use crate::git::forge::BranchLifecycle;
use crate::ui::dashboard::status::Status;
use crate::ui::theme::Theme;
use std::collections::HashMap;

/// Borrowed snapshot of everything a module might need to render.
/// Built once per draw by the chrome layer in
/// `src/ui/dashboard/detail.rs` and passed by reference to each module.
/// Zero allocations per draw — all fields are borrowed or `Copy`.
pub struct DetailContext<'a> {
    pub repo: &'a Repo,
    pub workspace: &'a Workspace,
    pub events: Option<&'a WorkspaceEvents>,
    /// The workspace's latest `wsx recap set` digest, when it has one.
    pub recap: Option<&'a WorkspaceRecap>,
    pub procs: &'a [ProcInfo],
    /// Claude subagents running in the workspace, oldest first.
    pub subagents: &'a [crate::activity::subagents::Subagent],
    /// Tokens the primary's session has spent, subagents included.
    pub usage: Option<&'a crate::activity::token_usage::SessionUsage>,
    pub diff: Option<DiffStats>,
    pub diff_per_file: Option<&'a HashMap<String, DiffStats>>,
    /// Working-tree counts against the upstream, from `git status`.
    pub git_status: Option<crate::git::WorkspaceStatus>,
    /// Commits on the branch that the repo's base branch lacks.
    pub ahead_of_base: Option<u32>,
    /// The branch's commits against the base branch, newest first. Only
    /// the newest `tall::DIFF_BARS` carry line stats.
    pub commits: &'a [crate::git::BranchCommit],
    /// The branch's changed files against `base`, sorted by path; `None`
    /// until they've been polled against the current base.
    pub files: Option<&'a [crate::git::ChangedFile]>,
    /// The repo's base branch.
    pub base: Option<&'a str>,
    pub lifecycle: Option<BranchLifecycle>,
    pub pr_title: Option<&'a str>,
    pub pr_number: Option<u32>,
    pub status: Status,
    pub ago_secs: Option<u64>,
    pub events_scanned: bool,
    /// All of the repo's workspaces, oldest first, as
    /// [`RepoContext::workspaces`]. Lua modules see them as `ctx.workspaces`.
    pub repo_workspaces: &'a [RepoWorkspace<'a>],
    pub theme: &'a Theme,
}

/// The kind of bar a module renders in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BarKind {
    /// The bar under a selected workspace.
    Workspace,
    /// The bar under a selected repo header.
    Repo,
}

/// Which bars a module can render in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModuleScope {
    /// Only the workspace bar: every built-in, and a Lua module that
    /// doesn't say otherwise.
    #[default]
    Workspace,
    /// Only a repo header's bar.
    Repo,
    /// Either bar.
    Both,
}

impl ModuleScope {
    /// Whether a module of this scope can render in a `bar` bar.
    pub fn fits(self, bar: BarKind) -> bool {
        matches!(
            (self, bar),
            (Self::Both, _) | (Self::Workspace, BarKind::Workspace) | (Self::Repo, BarKind::Repo)
        )
    }
}

/// What a bar is showing: a workspace, or a repo (its header). Keys a
/// module's per-subject state: render caches, selectable lines, actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BarTarget {
    Workspace(crate::data::store::WorkspaceId),
    Repo(crate::data::store::RepoId),
}

impl BarTarget {
    pub fn kind(self) -> BarKind {
        match self {
            Self::Workspace(_) => BarKind::Workspace,
            Self::Repo(_) => BarKind::Repo,
        }
    }
}

/// One of the repo's workspaces, as a repo header's bar sees it.
#[derive(Debug, Clone, Copy)]
pub struct RepoWorkspace<'a> {
    pub workspace: &'a Workspace,
    pub status: Status,
    pub pr_number: Option<u32>,
    pub lifecycle: Option<BranchLifecycle>,
    pub ago_secs: Option<u64>,
}

/// What a module rendering in a repo header's bar gets: the repo and its
/// workspaces. Built once per draw, only while a repo header is selected.
pub struct RepoContext<'a> {
    pub repo: &'a Repo,
    /// All of the repo's workspaces, oldest first: not the dashboard's
    /// order, which follows its sort mode, filter, hide rules and folding.
    pub workspaces: &'a [RepoWorkspace<'a>],
    pub theme: &'a Theme,
}

pub trait DetailModule: Send + Sync {
    /// Stable identifier used in config JSON. Lowercase snake_case.
    fn id(&self) -> &str;

    /// Heading drawn above the module's body by the host. Modules do
    /// not render their own title.
    fn title(&self) -> &str;

    /// One line saying what the module shows, for the layout editor's
    /// module menu.
    fn description(&self) -> &str {
        ""
    }

    /// Whether the module reads the repo's other workspaces in a
    /// workspace's bar, which costs a status lookup per workspace to build.
    fn reads_repo_workspaces(&self) -> bool {
        false
    }

    /// Which bars the module can render in. The layout editor only
    /// offers a module for bars it fits.
    fn scope(&self) -> ModuleScope {
        ModuleScope::Workspace
    }

    /// The module's lines and selectable `(line index, id)` pairs in a
    /// repo header's bar. Only called when [`scope`](Self::scope) fits
    /// [`BarKind::Repo`].
    fn repo_lines_and_ids(
        &self,
        _ctx: &RepoContext<'_>,
        _width: u16,
    ) -> (Vec<ratatui::text::Line<'static>>, Vec<(usize, String)>) {
        (Vec::new(), Vec::new())
    }

    /// Produce the module's content lines. The container will paint
    /// these via `Paragraph` and slice them by scroll offset. `width`
    /// is the column width the content will be drawn into (use for
    /// wrapping/truncation decisions).
    fn lines(&self, ctx: &DetailContext<'_>, width: u16) -> Vec<ratatui::text::Line<'static>>;

    /// [`lines`](Self::lines), plus the selectable `(line index, id)`
    /// pairs of that same body, so a highlight can't land on a row from
    /// a different render than the one drawn.
    fn lines_and_ids(
        &self,
        ctx: &DetailContext<'_>,
        width: u16,
    ) -> (Vec<ratatui::text::Line<'static>>, Vec<(usize, String)>) {
        (self.lines(ctx, width), Vec::new())
    }

    /// Keys the module acts on while it has focus. A module with any is
    /// interactive: Tab can focus it. See
    /// `docs/superpowers/specs/2026-11-29-lua-module-actions-design.md`.
    fn actions(&self) -> &[lua::ActionDef] {
        &[]
    }

    /// The selectable lines of the module's current body for `target`,
    /// as `(line index, id)` in line order. Must not block.
    fn selectable(&self, _target: BarTarget) -> Vec<(usize, String)> {
        Vec::new()
    }

    /// Run the action bound to `key` on the line with id `id`. Must not
    /// block: the action runs later, off the UI thread, or comes back as a
    /// [`ModuleEffect`] for the app to carry out. Refused when `id` isn't
    /// in the module's current body for `target`.
    fn invoke(
        &self,
        _target: BarTarget,
        _key: lua::ActionKey,
        _id: &str,
    ) -> Result<Option<ModuleEffect>, String> {
        Err("this module has no actions".into())
    }
}

/// Something a built-in module's action asks the app to do, since modules
/// can't reach the app themselves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleEffect {
    /// Open the diff viewer on the workspace's changed file `path`.
    OpenFileDiff { path: String },
    /// Open the workspace's changed file `path` in the editor.
    EditFile { path: String },
}

/// The index into `lines` (a module's selectable `(line, id)` pairs) of
/// the line the cursor is on: the one with id `cursor`, or the first when
/// that id isn't there. `None` when there are no selectable lines.
pub fn cursor_index(lines: &[(usize, String)], cursor: Option<&str>) -> Option<usize> {
    if lines.is_empty() {
        return None;
    }
    Some(
        cursor
            .and_then(|c| lines.iter().position(|(_, id)| id == c))
            .unwrap_or(0),
    )
}

pub struct Registry {
    modules: HashMap<String, Box<dyn DetailModule>>,
    /// Ids in registration order, so menus list modules stably.
    order: Vec<String>,
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registry")
            .field("modules", &self.order)
            .finish()
    }
}

impl Registry {
    pub fn new() -> Self {
        Self {
            modules: HashMap::new(),
            order: Vec::new(),
        }
    }

    /// Add `m`, replacing any module with the same id in place (it
    /// keeps its menu slot).
    pub fn register(&mut self, m: Box<dyn DetailModule>) {
        let id = m.id().to_string();
        if self.modules.insert(id.clone(), m).is_none() {
            self.order.push(id);
        }
    }

    /// Remove module `id`. Returns whether it was registered.
    pub fn unregister(&mut self, id: &str) -> bool {
        if self.modules.remove(id).is_none() {
            return false;
        }
        self.order.retain(|o| o != id);
        true
    }

    pub fn contains(&self, id: &str) -> bool {
        self.modules.contains_key(id)
    }

    pub fn get(&self, id: &str) -> Option<&dyn DetailModule> {
        self.modules.get(id).map(|b| b.as_ref())
    }

    /// Registered ids, in registration order.
    pub fn ids(&self) -> impl Iterator<Item = &str> + '_ {
        self.order.iter().map(String::as_str)
    }

    /// Registered modules, in registration order.
    pub fn modules(&self) -> impl Iterator<Item = &dyn DetailModule> + '_ {
        self.order.iter().filter_map(|id| self.get(id))
    }

    /// Ids of the modules that fit a `bar` bar, in registration order:
    /// what the layout editor's menu offers for it.
    pub fn ids_for(&self, bar: BarKind) -> impl Iterator<Item = &str> + '_ {
        self.modules()
            .filter(move |m| m.scope().fits(bar))
            .map(|m| m.id())
    }
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}

pub mod agents;
pub mod changed_files;
pub mod git;
pub mod lua;
pub mod markdown;
pub mod processes;
pub mod recent_chat;
pub mod recent_files;
pub mod session_summary;

/// Populate `reg` with the built-in modules: session summary, recent
/// chat, processes, recent files, agents, git, and changed files. This order is the order
/// the layout editor's module menu lists them in.
pub fn register_builtins(reg: &mut Registry) {
    reg.register(Box::new(session_summary::SessionSummary));
    reg.register(Box::new(recent_chat::RecentChat));
    reg.register(Box::new(processes::Processes));
    reg.register(Box::new(recent_files::RecentFiles));
    reg.register(Box::new(agents::Agents));
    reg.register(Box::new(git::Git));
    reg.register(Box::new(changed_files::ChangedFiles::new()));
}

#[cfg(test)]
pub(crate) mod tests_helpers {
    use super::*;
    use crate::data::store::{Repo, RepoId, SetupStatus, Workspace, WorkspaceId, WorkspaceState};
    use std::path::PathBuf;

    /// Build a minimal `DetailContext` backed by leaked allocations.
    /// Sufficient for unit-testing module methods that don't need
    /// realistic data. Test-only — leaks are fine.
    pub fn stub_context() -> DetailContext<'static> {
        let repo: &'static Repo = Box::leak(Box::new(Repo {
            id: RepoId(1),
            name: "demo".into(),
            path: PathBuf::from("/r"),
            branch_prefix: String::new(),
            custom_instructions: None,
            setup_script: None,
            archive_script: None,
            pinned_commands: None,
            related_repos: None,
            base_branch: None,
            detail_bar_config: None,
            detail_bar_height: None,
            detail_bar_widths: None,
            repo_bar_config: None,
            repo_bar_height: None,
            repo_bar_widths: None,
            hide_rules: Default::default(),
            created_at: 0,
            sort_order: 0,
        }));
        let workspace: &'static Workspace = Box::leak(Box::new(Workspace {
            id: WorkspaceId(1),
            repo_id: repo.id,
            name: "ws".into(),
            branch: "br".into(),
            worktree_path: PathBuf::from("/wt"),
            state: WorkspaceState::Ready,
            setup_status: SetupStatus::Ok,
            created_at: 0,
            yolo: false,
            agent: crate::pty::session::AgentKind::Claude,
            shared: false,
            name_color: None,
            tags: Vec::new(),
        }));
        let theme: &'static Theme = Box::leak(Box::new(Theme::default()));
        DetailContext {
            repo,
            workspace,
            events: None,
            recap: None,
            procs: &[],
            subagents: &[],
            usage: None,
            diff: None,
            diff_per_file: None,
            git_status: None,
            ahead_of_base: None,
            commits: &[],
            files: None,
            base: None,
            lifecycle: None,
            pr_title: None,
            pr_number: None,
            status: Status::Idle,
            ago_secs: None,
            events_scanned: false,
            repo_workspaces: &[],
            theme,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockModule {
        id: &'static str,
        title: &'static str,
    }
    impl DetailModule for MockModule {
        fn id(&self) -> &str {
            self.id
        }
        fn title(&self) -> &str {
            self.title
        }
        fn lines(
            &self,
            _ctx: &DetailContext<'_>,
            _width: u16,
        ) -> Vec<ratatui::text::Line<'static>> {
            Vec::new()
        }
    }

    struct ScopedModule {
        id: &'static str,
        scope: ModuleScope,
    }
    impl DetailModule for ScopedModule {
        fn id(&self) -> &str {
            self.id
        }
        fn title(&self) -> &str {
            self.id
        }
        fn scope(&self) -> ModuleScope {
            self.scope
        }
        fn lines(
            &self,
            _ctx: &DetailContext<'_>,
            _width: u16,
        ) -> Vec<ratatui::text::Line<'static>> {
            Vec::new()
        }
    }

    #[test]
    fn scopes_fit_their_bars() {
        use BarKind::{Repo, Workspace};
        assert!(ModuleScope::Workspace.fits(Workspace));
        assert!(!ModuleScope::Workspace.fits(Repo));
        assert!(ModuleScope::Repo.fits(Repo));
        assert!(!ModuleScope::Repo.fits(Workspace));
        assert!(ModuleScope::Both.fits(Repo));
        assert!(ModuleScope::Both.fits(Workspace));
    }

    #[test]
    fn ids_for_lists_the_modules_that_fit_a_bar() {
        let mut reg = Registry::new();
        register_builtins(&mut reg);
        for (id, scope) in [
            ("r", ModuleScope::Repo),
            ("b", ModuleScope::Both),
            ("w", ModuleScope::Workspace),
        ] {
            reg.register(Box::new(ScopedModule { id, scope }));
        }
        assert_eq!(
            reg.ids_for(BarKind::Repo).collect::<Vec<_>>(),
            vec!["r", "b"]
        );
        let ws: Vec<_> = reg.ids_for(BarKind::Workspace).collect();
        assert!(ws.contains(&"session_summary") && ws.contains(&"b") && ws.contains(&"w"));
        assert!(!ws.contains(&"r"));
    }

    #[test]
    fn empty_registry_returns_none() {
        let reg = Registry::new();
        assert!(reg.get("anything").is_none());
    }

    #[test]
    fn register_and_get_round_trip() {
        let mut reg = Registry::new();
        reg.register(Box::new(MockModule {
            id: "foo",
            title: "FOO",
        }));
        let m = reg.get("foo").expect("module foo should be registered");
        assert_eq!(m.id(), "foo");
        assert_eq!(m.title(), "FOO");
    }

    #[test]
    fn get_unknown_returns_none() {
        let mut reg = Registry::new();
        reg.register(Box::new(MockModule {
            id: "foo",
            title: "FOO",
        }));
        assert!(reg.get("nonexistent").is_none());
    }

    #[test]
    fn ids_enumerates_all_registered() {
        let mut reg = Registry::new();
        reg.register(Box::new(MockModule {
            id: "a",
            title: "A",
        }));
        reg.register(Box::new(MockModule {
            id: "b",
            title: "B",
        }));
        let ids: std::collections::HashSet<_> = reg.ids().collect();
        assert!(ids.contains("a"));
        assert!(ids.contains("b"));
        assert_eq!(ids.len(), 2);
    }

    #[test]
    fn ids_follow_registration_order() {
        let mut reg = Registry::new();
        for (id, title) in [("b", "B"), ("a", "A"), ("c", "C"), ("a", "A2")] {
            reg.register(Box::new(MockModule { id, title }));
        }
        assert_eq!(reg.ids().collect::<Vec<_>>(), vec!["b", "a", "c"]);
        // Re-registering replaces the module but keeps its slot.
        assert_eq!(reg.get("a").unwrap().title(), "A2");
    }

    #[test]
    fn unregister_drops_module_and_menu_slot() {
        let mut reg = Registry::new();
        for (id, title) in [("a", "A"), ("b", "B")] {
            reg.register(Box::new(MockModule { id, title }));
        }
        assert!(reg.unregister("a"));
        assert!(!reg.unregister("a"));
        assert!(reg.get("a").is_none());
        assert!(!reg.contains("a"));
        assert_eq!(reg.ids().collect::<Vec<_>>(), vec!["b"]);
    }

    #[test]
    fn builtins_all_describe_themselves() {
        let mut reg = Registry::new();
        register_builtins(&mut reg);
        assert_eq!(reg.modules().count(), 7);
        for m in reg.modules() {
            assert!(!m.description().is_empty(), "{} has no description", m.id());
        }
    }

    #[test]
    fn register_builtins_includes_session_summary() {
        let mut reg = Registry::new();
        register_builtins(&mut reg);
        assert!(reg.get("session_summary").is_some());
    }

    #[test]
    fn register_builtins_includes_recent_chat() {
        let mut reg = Registry::new();
        register_builtins(&mut reg);
        assert!(reg.get("recent_chat").is_some());
    }

    #[test]
    fn register_builtins_includes_processes() {
        let mut reg = Registry::new();
        register_builtins(&mut reg);
        assert!(reg.get("processes").is_some());
    }

    #[test]
    fn register_builtins_includes_agents() {
        let mut reg = Registry::new();
        register_builtins(&mut reg);
        assert!(reg.get("agents").is_some());
    }

    #[test]
    fn register_builtins_includes_git() {
        let mut reg = Registry::new();
        register_builtins(&mut reg);
        assert!(reg.get("git").is_some());
    }

    #[test]
    fn register_builtins_includes_recent_files() {
        let mut reg = Registry::new();
        register_builtins(&mut reg);
        assert!(reg.get("recent_files").is_some());
    }
}
