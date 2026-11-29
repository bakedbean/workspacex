//! The `ctx` table a Lua module's `render` receives: an owned snapshot of
//! the borrowed [`DetailContext`], built only when a render is requested
//! (not every frame) and handed to the module's worker thread.
//!
//! The field set is a public contract (see the design spec): add fields,
//! never rename or remove them.

use crate::git::forge::BranchLifecycle;
use crate::ui::dashboard::status::Status;
use crate::ui::detail_modules::DetailContext;
use mlua::{Lua, Table};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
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
    h.finish()
}

impl Snapshot {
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
        }
    }

    pub fn to_lua(&self, lua: &Lua) -> mlua::Result<Table> {
        let t = lua.create_table()?;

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
    }
}
