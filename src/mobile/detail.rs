//! The selected workspace's detail modules on `wsx mobile`: what the
//! dashboard's detail bar renders from, gathered for one workspace without
//! a dashboard. Store reads happen on the UI loop ([`Facts::load`]); git,
//! `lsof` and the transcript tail run in a background task
//! ([`refresh`]), whose result replaces the shown [`DetailData`].

use crate::activity::events::WorkspaceEvents;
use crate::activity::proc::ProcInfo;
use crate::activity::subagents::Subagent;
use crate::activity::token_usage::{self, LogFormat, SessionUsage};
use crate::config::detail_bar_config::DetailBarConfig;
use crate::data::agents::AgentInstance;
use crate::data::store::{
    Repo, ReportedState, ReportedStatus, Store, Workspace, WorkspaceId, WorkspaceRecap,
};
use crate::git::forge::BranchLifecycle;
use crate::git::{BranchCommit, ChangedFile, DiffStats, WorkspaceStatus};
use crate::ui::dashboard::status::Status;
use crate::ui::detail_modules::{DetailContext, Registry, RepoWorkspace};
use crate::ui::theme::Theme;
use std::collections::HashMap;

/// How often the slower polls rerun: the diff, commit and file lists, and
/// the `lsof` process scan. The dashboard throttles both to the same.
const SLOW_POLL_MS: i64 = 10_000;

/// A workspace's PR and reported status, as a sibling row in `ctx.workspaces`.
#[derive(Debug, Clone)]
pub struct Sibling {
    pub workspace: Workspace,
    pub status: Status,
    pub pr_number: Option<u32>,
    pub lifecycle: Option<BranchLifecycle>,
    pub ago_secs: Option<u64>,
}

/// What the store says about one workspace, read on the UI loop: the
/// store is not shared with the background task.
#[derive(Debug, Clone)]
pub struct Facts {
    pub repo: Repo,
    pub workspace: Workspace,
    pub recap: Option<WorkspaceRecap>,
    pub reported: Option<ReportedStatus>,
    pub lifecycle: Option<BranchLifecycle>,
    pub pr_number: Option<u32>,
    pub roster: Vec<AgentInstance>,
    pub config: DetailBarConfig,
    /// The repo's workspaces, oldest first, when a placed module reads them.
    pub siblings: Vec<Sibling>,
}

impl Facts {
    /// `ws`'s facts, or `None` when it's gone. `registry` says whether any
    /// placed module reads the repo's other workspaces, which costs a pass
    /// over them.
    pub fn load(store: &Store, ws: WorkspaceId, registry: &Registry, now_ms: i64) -> Option<Self> {
        let workspace = store.workspace_by_id(ws).ok()??;
        let repo = store
            .repos()
            .ok()?
            .into_iter()
            .find(|r| r.id == workspace.repo_id)?;
        let config = crate::config::detail_bar_config::resolve(&repo, store);
        let statuses = store.all_workspace_status().unwrap_or_default();
        let scm = store.all_scm_cache().unwrap_or_default();
        let wants_siblings = config
            .containers()
            .flatten()
            .any(|id| registry.get(id).is_some_and(|m| m.reads_repo_workspaces()));
        let siblings = if wants_siblings {
            store
                .workspaces(repo.id)
                .unwrap_or_default()
                .into_iter()
                .map(|w| {
                    let reported = statuses.get(&w.id);
                    let cache = scm.get(&w.id);
                    Sibling {
                        status: status_of(reported),
                        pr_number: cache.and_then(|c| c.pr_number),
                        lifecycle: cache.and_then(|c| c.pr_lifecycle),
                        ago_secs: age_secs(reported, now_ms),
                        workspace: w,
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        let cache = scm.get(&ws);
        Some(Self {
            recap: store.workspace_recap(ws).ok().flatten(),
            reported: statuses.get(&ws).cloned(),
            lifecycle: cache.and_then(|c| c.pr_lifecycle),
            pr_number: cache.and_then(|c| c.pr_number),
            roster: store.workspace_agents(ws).unwrap_or_default(),
            config,
            siblings,
            repo,
            workspace,
        })
    }
}

/// The module `Status` for a reported one: mobile has no PTY to classify,
/// so the agent's own report stands in.
pub fn status_of(s: Option<&ReportedStatus>) -> Status {
    match s.map(|s| s.state) {
        Some(ReportedState::Blocked) => Status::Question,
        Some(ReportedState::Working) | Some(ReportedState::Busy) => Status::Thinking,
        Some(ReportedState::Waiting) => Status::Waiting,
        Some(ReportedState::Done) => Status::Complete,
        None => Status::Idle,
    }
}

fn age_secs(s: Option<&ReportedStatus>, now_ms: i64) -> Option<u64> {
    s.map(|s| (now_ms.saturating_sub(s.reported_at).max(0) / 1000) as u64)
}

/// Everything one workspace's modules render from. Facts from the store,
/// the rest polled; each poll keeps its last answer until the next one.
#[derive(Debug, Clone)]
pub struct DetailData {
    pub facts: Facts,
    pub events: Option<WorkspaceEvents>,
    /// The primary's transcript has been read at least once.
    pub events_scanned: bool,
    pub procs: Vec<ProcInfo>,
    pub subagents: Vec<Subagent>,
    /// Tokens the primary's session has spent, subagents included.
    pub usage: Option<SessionUsage>,
    pub git_status: Option<WorkspaceStatus>,
    pub diff: Option<DiffStats>,
    pub diff_per_file: Option<HashMap<String, DiffStats>>,
    pub ahead_of_base: Option<u32>,
    pub commits: Vec<BranchCommit>,
    pub files: Option<Vec<ChangedFile>>,
    last_slow_poll_ms: Option<i64>,
}

impl DetailData {
    pub fn new(facts: Facts) -> Self {
        Self {
            facts,
            events: None,
            events_scanned: false,
            procs: Vec::new(),
            subagents: Vec::new(),
            usage: None,
            git_status: None,
            diff: None,
            diff_per_file: None,
            ahead_of_base: None,
            commits: Vec::new(),
            files: None,
            last_slow_poll_ms: None,
        }
    }

    pub fn id(&self) -> WorkspaceId {
        self.facts.workspace.id
    }

    /// Render the modules as a stacked column `width` wide; see
    /// [`crate::ui::dashboard::detail::render_stacked`].
    pub fn render(
        &self,
        registry: &Registry,
        width: u16,
        now_ms: i64,
        theme: &Theme,
    ) -> ratatui::buffer::Buffer {
        let f = &self.facts;
        let siblings: Vec<RepoWorkspace<'_>> = f
            .siblings
            .iter()
            .map(|s| RepoWorkspace {
                workspace: &s.workspace,
                status: s.status,
                pr_number: s.pr_number,
                lifecycle: s.lifecycle,
                ago_secs: s.ago_secs,
            })
            .collect();
        let ctx = DetailContext {
            repo: &f.repo,
            workspace: &f.workspace,
            events: self.events.as_ref(),
            recap: f.recap.as_ref(),
            procs: &self.procs,
            subagents: &self.subagents,
            usage: self.usage.as_ref(),
            diff: self.diff,
            diff_per_file: self.diff_per_file.as_ref(),
            git_status: self.git_status,
            ahead_of_base: self.ahead_of_base,
            commits: &self.commits,
            files: self.files.as_deref(),
            base: f.repo.base_branch.as_deref(),
            lifecycle: f.lifecycle,
            pr_title: None,
            pr_number: f.pr_number,
            status: status_of(f.reported.as_ref()),
            ago_secs: age_secs(f.reported.as_ref(), now_ms),
            events_scanned: self.events_scanned,
            repo_workspaces: &siblings,
            theme,
        };
        crate::ui::dashboard::detail::render_stacked(&f.config, registry, ctx, width, theme)
    }
}

/// Bring `data` up to date with `facts`: tail the primary's transcript,
/// rescan its subagents and git status, and, every [`SLOW_POLL_MS`], the
/// diff, branch lists and processes. Starts afresh when `data` is for
/// another workspace.
pub async fn refresh(facts: Facts, data: Option<DetailData>) -> DetailData {
    let mut d = match data {
        Some(mut d) if d.id() == facts.workspace.id => {
            d.facts = facts;
            d
        }
        _ => DetailData::new(facts),
    };
    let path = d.facts.workspace.worktree_path.clone();
    if !path.exists() {
        // Nothing left to poll: drop what the worktree used to show.
        let mut gone = DetailData::new(d.facts);
        gone.events_scanned = true;
        return gone;
    }
    tail_events(&mut d).await;
    let now_ms = crate::util::time::now_ms();
    if let Some(file) = d.events.as_ref().and_then(|e| e.file_path.clone()) {
        let format = d
            .facts
            .roster
            .iter()
            .find(|a| a.is_primary)
            .and_then(|a| LogFormat::of(a.agent));
        let scan = tokio::task::spawn_blocking(move || {
            (
                crate::activity::subagents::scan(&file, crate::util::time::now_ms()),
                format.map(|f| token_usage::scan(f, &file)),
            )
        })
        .await;
        if let Ok((subs, usage)) = scan {
            if let Ok(subs) = subs {
                d.subagents = subs;
            }
            if let Some(Ok(usage)) = usage {
                d.usage = Some(usage);
            }
        }
    }
    if let Ok(status) = crate::git::workspace_status(&path).await {
        d.git_status = Some(status);
    }
    let due = d
        .last_slow_poll_ms
        .is_none_or(|t| now_ms.saturating_sub(t) >= SLOW_POLL_MS);
    if !due {
        return d;
    }
    d.last_slow_poll_ms = Some(now_ms);
    if let Some(base) = d.facts.repo.base_branch.clone() {
        d.diff = crate::git::workspace_diff_stats(&path, &base).await;
        d.ahead_of_base = crate::git::commits_ahead_of(&path, &base).await;
        d.commits = match d.ahead_of_base {
            Some(0) | None => Vec::new(),
            Some(_) => match crate::git::branch_commits(&path, &base).await {
                Some(mut commits) => {
                    let n = crate::ui::dashboard::tall::DIFF_BARS;
                    if let Some(recent) = crate::git::recent_commit_stats(&path, &base, n).await {
                        crate::git::attach_stats(&mut commits, &recent);
                    }
                    commits
                }
                None => Vec::new(),
            },
        };
        d.files = crate::git::branch_changed_files(&path, &base).await;
        d.diff_per_file = d.files.as_deref().map(crate::git::per_file_stats);
    }
    let procs = crate::activity::proc::scan().await;
    let id = d.id();
    d.procs = crate::activity::proc::bucket_by_worktree(&procs, &[(id, path.as_path())])
        .remove(&id)
        .unwrap_or_default();
    d
}

/// Read what the primary agent wrote to its transcript since the last
/// refresh, from the start on the first: the dashboard's tail, for one
/// workspace.
async fn tail_events(d: &mut DetailData) {
    let Some(primary) = d.facts.roster.iter().find(|a| a.is_primary).cloned() else {
        clear_session(d);
        return;
    };
    let same_kind = d
        .facts
        .roster
        .iter()
        .filter(|a| a.agent == primary.agent)
        .count();
    let worktree = d.facts.workspace.worktree_path.clone();
    let (prev_file, prev_offset) = d
        .events
        .as_ref()
        .map_or((None, 0), |e| (e.file_path.clone(), e.byte_offset));
    let read = tokio::task::spawn_blocking(move || {
        let Some(file) =
            crate::activity::locate_instance_session_file(&primary, &worktree, same_kind)
        else {
            return Tail::NoSession;
        };
        let from = if prev_file.as_ref() == Some(&file) {
            prev_offset
        } else {
            0
        };
        match crate::activity::tail_session_for(primary.agent, &file, from) {
            Ok(update) => Tail::Read(file, from, Box::new(update)),
            Err(_) => Tail::Failed(file),
        }
    })
    .await;
    match read {
        Ok(Tail::Read(file, from, update)) => apply_read(d, file, from, *update),
        // No transcript: nothing is loading, and nothing from an earlier
        // session still applies.
        Ok(Tail::NoSession) => clear_session(d),
        // A failed read keeps an unchanged session, as the dashboard does,
        // but never shows another session's data.
        Ok(Tail::Failed(file)) => {
            if d.events.as_ref().and_then(|e| e.file_path.as_ref()) != Some(&file) {
                clear_session(d);
            }
        }
        // A panicked read keeps what we had; the next tick retries.
        Err(_) => {}
    }
}

/// What one transcript read found.
enum Tail {
    Read(
        std::path::PathBuf,
        u64,
        Box<crate::activity::events::TailUpdate>,
    ),
    NoSession,
    /// The transcript is there but couldn't be read.
    Failed(std::path::PathBuf),
}

/// Take in a transcript read. What was scanned beside another session's
/// transcript goes with it: a scan that then fails keeps the last result,
/// which must be this session's own.
fn apply_read(
    d: &mut DetailData,
    file: std::path::PathBuf,
    from: u64,
    update: crate::activity::events::TailUpdate,
) {
    let evt = d.events.get_or_insert_with(WorkspaceEvents::default);
    if evt.file_path.as_ref() != Some(&file) {
        d.subagents.clear();
        d.usage = None;
    }
    crate::activity::apply_tail_update(evt, file, from, update);
    d.events_scanned = true;
}

/// Forget the session's events and subagents: there's no session to show.
fn clear_session(d: &mut DetailData) {
    d.events = None;
    d.subagents.clear();
    d.usage = None;
    d.events_scanned = true;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reported_states_map_to_module_statuses() {
        let at = |state| ReportedStatus {
            state,
            message: None,
            source: "agent".into(),
            reported_at: 0,
        };
        assert_eq!(status_of(None), Status::Idle);
        assert_eq!(
            status_of(Some(&at(ReportedState::Blocked))),
            Status::Question
        );
        assert_eq!(status_of(Some(&at(ReportedState::Busy))), Status::Thinking);
        assert_eq!(status_of(Some(&at(ReportedState::Done))), Status::Complete);
    }

    #[tokio::test]
    async fn facts_load_and_a_missing_worktree_keeps_the_store_view() {
        use crate::data::store::NewWorkspace;
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "x")
            .unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "w",
                branch: "w",
                worktree_path: std::path::Path::new("/nonexistent/wsx-mobile-detail"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        let mut reg = Registry::new();
        crate::ui::detail_modules::register_builtins(&mut reg);
        let facts = Facts::load(&store, ws, &reg, 0).unwrap();
        assert_eq!(facts.workspace.name, "w");
        let d = refresh(facts, None).await;
        assert_eq!(d.id(), ws);
        let buf = d.render(&reg, 30, 0, &Theme::default());
        assert!(buf.area.height > 0, "the default layout places modules");
    }

    /// A session that's gone takes its events and subagents with it.
    #[tokio::test]
    async fn a_vanished_session_clears_what_it_showed() {
        use crate::data::store::NewWorkspace;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        let repo = store.add_repo(dir.path(), "r", "x").unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "w",
                branch: "w",
                worktree_path: dir.path(),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        let reg = Registry::new();
        let facts = Facts::load(&store, ws, &reg, 0).unwrap();
        let mut stale = DetailData::new(facts.clone());
        stale.events = Some(WorkspaceEvents {
            file_path: Some("/nonexistent/old.jsonl".into()),
            ..Default::default()
        });
        // Another session's transcript drops the old one's total; more of
        // the same transcript keeps it, whatever the next scan does.
        let new = dir.path().join("new.jsonl");
        std::fs::write(&new, "{}\n").unwrap();
        let read = |from| crate::activity::events::tail_session(&new, from).unwrap();
        let mut switched = stale.clone();
        switched.usage = Some(SessionUsage::default());
        apply_read(&mut switched, new.clone(), 0, read(0));
        assert_eq!(switched.usage, None);
        switched.usage = Some(SessionUsage::default());
        apply_read(&mut switched, new.clone(), 3, read(3));
        assert!(switched.usage.is_some());
        let d = refresh(facts.clone(), Some(stale.clone())).await;
        assert!(d.events.is_none(), "no primary agent, no session");
        assert!(d.events_scanned);
        // The same once the worktree is gone.
        let mut gone = facts;
        gone.workspace.worktree_path = "/nonexistent/wsx-mobile-gone".into();
        stale.ahead_of_base = Some(3);
        let d = refresh(gone, Some(stale)).await;
        assert!(d.events.is_none() && d.ahead_of_base.is_none());
    }
}
