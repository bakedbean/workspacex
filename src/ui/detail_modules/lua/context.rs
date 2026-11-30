//! The `ctx` table a Lua module's `render` receives: an owned snapshot of
//! the borrowed [`DetailContext`] (a workspace's bar) or [`RepoContext`]
//! (a repo header's bar), built only when a render is requested (not
//! every frame) and handed to the module's worker thread. `ctx.kind`
//! says which: `"workspace"` or `"repo"`.
//!
//! The field set is a public contract (see the design spec): add fields,
//! never rename or remove them.

use crate::git::forge::BranchLifecycle;
use crate::ui::dashboard::status::Status;
use crate::ui::detail_modules::{DetailContext, RepoContext, RepoWorkspace};
use mlua::{Lua, Table};
use std::path::{Path, PathBuf};

/// What a module renders from (and its actions run with).
// Built once per render request (seconds apart) and moved to the worker,
// never stored in bulk, so the size gap between variants doesn't matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Snapshot {
    Workspace(WorkspaceSnapshot),
    Repo(RepoSnapshot),
}

impl Snapshot {
    /// A workspace bar's snapshot.
    pub fn from_ctx(ctx: &DetailContext<'_>) -> Self {
        Self::Workspace(WorkspaceSnapshot::from_ctx(ctx))
    }

    /// A repo header bar's snapshot.
    pub fn from_repo_ctx(ctx: &RepoContext<'_>) -> Self {
        Self::Repo(RepoSnapshot::from_ctx(ctx))
    }

    /// Where `wsx.exec` runs: the workspace's worktree, or the repo's
    /// checkout.
    pub fn cwd(&self) -> &Path {
        match self {
            Self::Workspace(w) => &w.worktree,
            Self::Repo(r) => &r.repo_path,
        }
    }

    /// The repo the snapshot belongs to: `wsx.create_workspace`'s default.
    pub fn repo_name(&self) -> &str {
        match self {
            Self::Workspace(w) => &w.repo_name,
            Self::Repo(r) => &r.repo_name,
        }
    }

    pub fn to_lua(&self, lua: &Lua) -> mlua::Result<Table> {
        match self {
            Self::Workspace(w) => w.to_lua(lua),
            Self::Repo(r) => r.to_lua(lua),
        }
    }
}

/// One of the repo's workspaces in a [`RepoSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoWorkspaceSnapshot {
    pub name: String,
    pub branch: String,
    pub worktree: PathBuf,
    pub status: &'static str,
    pub pr_number: Option<u32>,
    pub pr_state: Option<&'static str>,
    pub ago_secs: Option<u64>,
}

/// A repo header bar's `ctx`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoSnapshot {
    pub repo_name: String,
    pub repo_path: PathBuf,
    pub base_branch: Option<String>,
    pub workspaces: Vec<RepoWorkspaceSnapshot>,
}

impl RepoSnapshot {
    pub fn from_ctx(ctx: &RepoContext<'_>) -> Self {
        Self {
            repo_name: ctx.repo.name.clone(),
            repo_path: ctx.repo.path.clone(),
            base_branch: ctx.repo.base_branch.clone(),
            workspaces: workspace_rows(ctx.workspaces),
        }
    }

    pub fn to_lua(&self, lua: &Lua) -> mlua::Result<Table> {
        let t = lua.create_table()?;
        t.set("kind", "repo")?;
        let repo = lua.create_table()?;
        repo.set("name", self.repo_name.as_str())?;
        repo.set("path", self.repo_path.to_string_lossy().as_ref())?;
        repo.set("base_branch", self.base_branch.as_deref())?;
        t.set("repo", repo)?;
        t.set("workspaces", workspaces_to_lua(lua, &self.workspaces)?)?;
        Ok(t)
    }
}

fn workspace_rows(rows: &[RepoWorkspace<'_>]) -> Vec<RepoWorkspaceSnapshot> {
    rows.iter()
        .map(|w| RepoWorkspaceSnapshot {
            name: w.workspace.name.clone(),
            branch: w.workspace.branch.clone(),
            worktree: w.workspace.worktree_path.clone(),
            status: status_name(w.status),
            pr_number: w.pr_number,
            pr_state: w.lifecycle.map(lifecycle_name),
            ago_secs: w.ago_secs,
        })
        .collect()
}

/// `ctx.workspaces`, the same in both kinds of bar.
fn workspaces_to_lua(lua: &Lua, rows: &[RepoWorkspaceSnapshot]) -> mlua::Result<Table> {
    let list = lua.create_table()?;
    for (i, w) in rows.iter().enumerate() {
        let ws = lua.create_table()?;
        ws.set("name", w.name.as_str())?;
        ws.set("branch", w.branch.as_str())?;
        ws.set("path", w.worktree.to_string_lossy().as_ref())?;
        ws.set("status", w.status)?;
        if w.pr_number.is_some() || w.pr_state.is_some() {
            let pr = lua.create_table()?;
            pr.set("number", w.pr_number)?;
            pr.set("state", w.pr_state)?;
            ws.set("pr", pr)?;
        }
        ws.set("ago_secs", w.ago_secs)?;
        list.set(i + 1, ws)?;
    }
    Ok(list)
}

/// Hash what `ctx.workspaces` carries but the ages.
fn hash_workspaces(rows: &[RepoWorkspace<'_>], h: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    rows.len().hash(h);
    for w in rows {
        w.workspace.id.hash(h);
        w.workspace.name.hash(h);
        w.workspace.branch.hash(h);
        w.workspace.worktree_path.hash(h);
        w.status.hash(h);
        w.pr_number.hash(h);
        w.lifecycle.map(lifecycle_name).hash(h);
    }
}

/// [`fingerprint`] for a repo header's bar: everything the snapshot
/// carries but the workspaces' ages.
pub fn repo_fingerprint(ctx: &RepoContext<'_>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    ctx.repo.name.hash(&mut h);
    // Also where `wsx.exec` runs.
    ctx.repo.path.hash(&mut h);
    ctx.repo.base_branch.hash(&mut h);
    hash_workspaces(ctx.workspaces, &mut h);
    h.finish()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceSnapshot {
    pub repo_name: String,
    pub repo_path: PathBuf,
    pub workspace_name: String,
    pub branch: String,
    pub worktree: PathBuf,
    pub status: &'static str,
    pub diff: Option<(u32, u32)>,
    pub git: Option<crate::git::WorkspaceStatus>,
    pub ahead_of_base: Option<u32>,
    pub commits: Vec<(String, String)>,
    pub pr_number: Option<u32>,
    pub pr_title: Option<String>,
    pub pr_state: Option<&'static str>,
    pub recap: Option<(Option<String>, Option<String>, Option<String>)>,
    pub procs: Vec<(i32, String)>,
    pub ago_secs: Option<u64>,
    /// The repo's workspaces, this one included.
    pub workspaces: Vec<RepoWorkspaceSnapshot>,
}

fn status_name(s: Status) -> &'static str {
    match s {
        Status::Question => "question",
        Status::Stalled => "stalled",
        Status::Waiting => "waiting",
        Status::Thinking => "thinking",
        Status::Complete => "complete",
        Status::Idle => "idle",
    }
}

fn lifecycle_name(l: BranchLifecycle) -> &'static str {
    match l {
        BranchLifecycle::NoPr => "none",
        BranchLifecycle::PrDraft => "draft",
        BranchLifecycle::PrOpen => "open",
        BranchLifecycle::PrConflicted => "conflicted",
        BranchLifecycle::PrMerged => "merged",
        BranchLifecycle::PrClosed => "closed",
    }
}

/// A cheap fingerprint of the dashboard data a [`Snapshot`] would carry,
/// computed every frame without allocating so a module can re-render
/// when that data changes. It leaves out `ago_secs`, which changes every
/// second and would otherwise re-render modules continuously, and covers
/// the commit list by its length and newest hash, process list by pid.
pub fn fingerprint(ctx: &DetailContext<'_>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    ctx.workspace.name.hash(&mut h);
    ctx.workspace.branch.hash(&mut h);
    ctx.status.hash(&mut h);
    ctx.diff.map(|d| (d.added, d.removed)).hash(&mut h);
    ctx.git_status
        .map(|g| (g.modified, g.untracked, g.ahead, g.behind, g.upstream))
        .hash(&mut h);
    ctx.ahead_of_base.hash(&mut h);
    ctx.commits.len().hash(&mut h);
    ctx.commits.first().map(|c| c.hash.as_str()).hash(&mut h);
    ctx.pr_number.hash(&mut h);
    ctx.pr_title.hash(&mut h);
    ctx.lifecycle.map(lifecycle_name).hash(&mut h);
    ctx.recap.map(|r| r.updated_at).hash(&mut h);
    ctx.procs.len().hash(&mut h);
    for p in ctx.procs {
        p.pid.hash(&mut h);
    }
    hash_workspaces(ctx.repo_workspaces, &mut h);
    h.finish()
}

impl WorkspaceSnapshot {
    pub fn from_ctx(ctx: &DetailContext<'_>) -> Self {
        Self {
            repo_name: ctx.repo.name.clone(),
            repo_path: ctx.repo.path.clone(),
            workspace_name: ctx.workspace.name.clone(),
            branch: ctx.workspace.branch.clone(),
            worktree: ctx.workspace.worktree_path.clone(),
            status: status_name(ctx.status),
            diff: ctx.diff.map(|d| (d.added, d.removed)),
            git: ctx.git_status,
            ahead_of_base: ctx.ahead_of_base,
            commits: ctx
                .commits
                .iter()
                .map(|c| (c.hash.clone(), c.subject.clone()))
                .collect(),
            pr_number: ctx.pr_number,
            pr_title: ctx.pr_title.map(str::to_string),
            pr_state: ctx.lifecycle.map(lifecycle_name),
            recap: ctx
                .recap
                .map(|r| (r.goal.clone(), r.state.clone(), r.next.clone())),
            procs: ctx
                .procs
                .iter()
                .map(|p| {
                    let cmd = if p.cmdline.is_empty() {
                        &p.command
                    } else {
                        &p.cmdline
                    };
                    (p.pid, cmd.clone())
                })
                .collect(),
            ago_secs: ctx.ago_secs,
            workspaces: workspace_rows(ctx.repo_workspaces),
        }
    }

    pub fn to_lua(&self, lua: &Lua) -> mlua::Result<Table> {
        let t = lua.create_table()?;
        t.set("kind", "workspace")?;

        let repo = lua.create_table()?;
        repo.set("name", self.repo_name.as_str())?;
        repo.set("path", self.repo_path.to_string_lossy().as_ref())?;
        t.set("repo", repo)?;

        let ws = lua.create_table()?;
        ws.set("name", self.workspace_name.as_str())?;
        ws.set("branch", self.branch.as_str())?;
        ws.set("path", self.worktree.to_string_lossy().as_ref())?;
        t.set("workspace", ws)?;

        t.set("status", self.status)?;

        if let Some((added, removed)) = self.diff {
            let d = lua.create_table()?;
            d.set("added", added)?;
            d.set("removed", removed)?;
            t.set("diff", d)?;
        }
        if let Some(g) = self.git {
            let gt = lua.create_table()?;
            gt.set("modified", g.modified)?;
            gt.set("untracked", g.untracked)?;
            gt.set("ahead", g.ahead)?;
            gt.set("behind", g.behind)?;
            gt.set("upstream", g.upstream)?;
            t.set("git", gt)?;
        }
        t.set("ahead_of_base", self.ahead_of_base)?;

        let commits = lua.create_table()?;
        for (i, (hash, subject)) in self.commits.iter().enumerate() {
            let c = lua.create_table()?;
            c.set("hash", hash.as_str())?;
            c.set("subject", subject.as_str())?;
            commits.set(i + 1, c)?;
        }
        t.set("commits", commits)?;

        if self.pr_number.is_some() || self.pr_title.is_some() || self.pr_state.is_some() {
            let pr = lua.create_table()?;
            pr.set("number", self.pr_number)?;
            pr.set("title", self.pr_title.as_deref())?;
            pr.set("state", self.pr_state)?;
            t.set("pr", pr)?;
        }
        if let Some((goal, state, next)) = &self.recap {
            let r = lua.create_table()?;
            r.set("goal", goal.as_deref())?;
            r.set("state", state.as_deref())?;
            r.set("next", next.as_deref())?;
            t.set("recap", r)?;
        }

        let procs = lua.create_table()?;
        for (i, (pid, cmd)) in self.procs.iter().enumerate() {
            let p = lua.create_table()?;
            p.set("pid", *pid)?;
            p.set("command", cmd.as_str())?;
            procs.set(i + 1, p)?;
        }
        t.set("procs", procs)?;
        t.set("ago_secs", self.ago_secs)?;
        t.set("workspaces", workspaces_to_lua(lua, &self.workspaces)?)?;
        Ok(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::detail_modules::tests_helpers::stub_context;

    #[test]
    fn fingerprint_tracks_data_but_not_the_clock() {
        let mut ctx = stub_context();
        let base = fingerprint(&ctx);
        ctx.ago_secs = Some(99);
        assert_eq!(fingerprint(&ctx), base, "ago_secs must not count");
        ctx.status = Status::Question;
        let q = fingerprint(&ctx);
        assert_ne!(q, base);
        ctx.diff = Some(crate::git::DiffStats {
            added: 1,
            removed: 0,
        });
        assert_ne!(fingerprint(&ctx), q);
    }

    #[test]
    fn snapshot_exposes_workspace_and_status() {
        let mut ctx = stub_context();
        ctx.pr_number = Some(42);
        ctx.lifecycle = Some(BranchLifecycle::PrOpen);
        let snap = Snapshot::from_ctx(&ctx);
        let lua = Lua::new();
        lua.globals()
            .set("ctx", snap.to_lua(&lua).unwrap())
            .unwrap();
        let out: String = lua
            .load(
                "return ctx.workspace.name .. ' ' .. ctx.workspace.branch .. ' ' \
                 .. ctx.status .. ' ' .. ctx.pr.number .. ' ' .. ctx.pr.state \
                 .. ' ' .. tostring(ctx.diff) .. ' ' .. #ctx.commits",
            )
            .eval()
            .unwrap();
        assert_eq!(out, "ws br idle 42 open nil 0");
        let kind: String = lua.load("return ctx.kind").eval().unwrap();
        assert_eq!(kind, "workspace");
    }

    #[test]
    fn workspace_snapshot_lists_the_repos_workspaces() {
        let mut ctx = stub_context();
        let rows = [RepoWorkspace {
            workspace: ctx.workspace,
            status: Status::Waiting,
            pr_number: Some(9),
            lifecycle: Some(BranchLifecycle::PrOpen),
            ago_secs: None,
        }];
        let empty = fingerprint(&ctx);
        ctx.repo_workspaces = &rows;
        assert_ne!(fingerprint(&ctx), empty, "siblings must count");
        let lua = Lua::new();
        lua.globals()
            .set("ctx", Snapshot::from_ctx(&ctx).to_lua(&lua).unwrap())
            .unwrap();
        let out: String = lua
            .load("local w = ctx.workspaces[1] return #ctx.workspaces .. ' ' .. w.name .. ' ' .. w.pr.number")
            .eval()
            .unwrap();
        assert_eq!(out, "1 ws 9");
    }

    #[test]
    fn repo_snapshot_lists_the_repos_workspaces() {
        use crate::ui::detail_modules::RepoContext;
        let base = stub_context();
        let workspaces = [RepoWorkspace {
            workspace: base.workspace,
            status: Status::Question,
            pr_number: Some(7),
            lifecycle: Some(BranchLifecycle::PrDraft),
            ago_secs: Some(5),
        }];
        let ctx = RepoContext {
            repo: base.repo,
            workspaces: &workspaces,
            theme: base.theme,
        };
        let snap = Snapshot::from_repo_ctx(&ctx);
        assert_eq!(snap.cwd(), Path::new("/r"));
        assert_eq!(snap.repo_name(), "demo");
        let lua = Lua::new();
        lua.globals()
            .set("ctx", snap.to_lua(&lua).unwrap())
            .unwrap();
        let out: String = lua
            .load(
                "local w = ctx.workspaces[1] \
                 return ctx.kind .. ' ' .. ctx.repo.name .. ' ' .. #ctx.workspaces \
                 .. ' ' .. w.name .. ' ' .. w.status .. ' ' .. w.pr.number .. ' ' .. w.pr.state \
                 .. ' ' .. tostring(ctx.repo.base_branch)",
            )
            .eval()
            .unwrap();
        assert_eq!(out, "repo demo 1 ws question 7 draft nil");
    }

    #[test]
    fn repo_fingerprint_tracks_workspaces_but_not_ages() {
        use crate::ui::detail_modules::RepoContext;
        let base = stub_context();
        let mut row = RepoWorkspace {
            workspace: base.workspace,
            status: Status::Idle,
            pr_number: None,
            lifecycle: None,
            ago_secs: Some(1),
        };
        let fp = |rows: &[RepoWorkspace<'_>]| {
            repo_fingerprint(&RepoContext {
                repo: base.repo,
                workspaces: rows,
                theme: base.theme,
            })
        };
        let first = fp(&[row]);
        row.ago_secs = Some(99);
        assert_eq!(fp(&[row]), first);
        row.status = Status::Thinking;
        assert_ne!(fp(&[row]), first);
        assert_ne!(fp(&[]), first);
    }

    #[test]
    fn repo_fingerprint_tracks_paths() {
        use crate::ui::detail_modules::RepoContext;
        let base = stub_context();
        let fp = |repo: &crate::data::store::Repo, ws: &crate::data::store::Workspace| {
            let rows = [RepoWorkspace {
                workspace: ws,
                status: Status::Idle,
                pr_number: None,
                lifecycle: None,
                ago_secs: None,
            }];
            repo_fingerprint(&RepoContext {
                repo,
                workspaces: &rows,
                theme: base.theme,
            })
        };
        let first = fp(base.repo, base.workspace);
        let mut moved_repo = base.repo.clone();
        moved_repo.path = PathBuf::from("/elsewhere");
        assert_ne!(fp(&moved_repo, base.workspace), first, "repo path");
        let mut moved_ws = base.workspace.clone();
        moved_ws.worktree_path = PathBuf::from("/elsewhere/wt");
        assert_ne!(fp(base.repo, &moved_ws), first, "worktree path");
    }
}
