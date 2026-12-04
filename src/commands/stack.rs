//! `wsx workspace create --stack-on`: start a layer of a stacked-PR split
//! from the branch of the layer below, and record that link on the series.
//! `wsx stack restack`: move a layer onto its new base once the layer below
//! merges or changes.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::Path;

use crate::data::series::{SeriesJoin, SeriesPart};
use crate::data::store::{Repo, Store, Workspace, WorkspaceId};
use crate::error::{Error, Result};
use crate::git::RebaseOutcome;
use crate::git::forge::BranchLifecycle;

/// What `prepare_stacked_create` resolved before anything is created.
#[derive(Debug, Clone)]
pub struct StackStart {
    pub parent: Workspace,
    pub parent_tip: String,
    pub start: String,
}

/// Resolve the parent and the commit the new worktree starts from. Refuses
/// an `--at` that doesn't descend from the parent's tip, so nothing is made.
pub async fn prepare_stacked_create(
    store: &Store,
    repo: &Repo,
    parent_slug: &str,
    at: Option<&str>,
) -> Result<StackStart> {
    let parent = store
        .workspaces(repo.id)?
        .into_iter()
        .find(|w| w.name == parent_slug)
        .ok_or_else(|| {
            Error::UserInput(format!(
                "--stack-on: no workspace named {parent_slug} in repo {}",
                repo.name
            ))
        })?;
    // Qualified so a same-named tag can't stand in for the branch.
    let parent_tip =
        crate::git::rev_parse(&repo.path, &format!("refs/heads/{}", parent.branch)).await?;
    let start = match at {
        Some(rev) => crate::git::rev_parse(&repo.path, rev).await?,
        None => parent_tip.clone(),
    };
    if !crate::git::is_ancestor(&repo.path, &parent_tip, &start).await? {
        let short: String = parent_tip.chars().take(7).collect();
        return Err(Error::UserInput(format!(
            "--at <rev> does not build on {}'s branch tip ({short}); trim {}'s branch to the bottom layer first (git reset --hard <last commit of that layer>)",
            parent.name, parent.name
        )));
    }
    Ok(StackStart {
        parent,
        parent_tip,
        start,
    })
}

/// Join the parent's series (starting one if needed) and record which part
/// the child is stacked on and the commit it was split from.
pub fn link_stacked(
    store: &Store,
    parent: WorkspaceId,
    child: WorkspaceId,
    parent_tip: &str,
) -> Result<SeriesJoin> {
    let join = store.continue_series(parent, child)?;
    let parent_part = store
        .series_for_workspace(parent)?
        .and_then(|s| {
            s.parts
                .iter()
                .find(|p| p.workspace_id == parent)
                .map(|p| p.part)
        })
        .ok_or_else(|| Error::UserInput("the parent is not in a series".into()))?;
    store.set_part_stack(child, Some(parent_part), Some(parent_tip))?;
    Ok(join)
}

/// The `workspace create --stack-on` line; flags an untitled series.
pub fn stacked_report(
    repo: &str,
    parent: &str,
    parent_part: u32,
    part: u32,
    title: Option<&str>,
    display_title: &str,
) -> String {
    let base = format!(
        "stacked on {repo}/{parent} (part {parent_part}) as part {part} of \"{display_title}\""
    );
    match title {
        Some(_) => base,
        None => format!("{base} (no title yet; set one with wsx series title)"),
    }
}

/// An ancestor part as restack's planner sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AncestorView {
    pub part: u32,
    pub slug: String,
    pub branch: String,
    pub live: bool,
    pub lifecycle: Option<BranchLifecycle>,
    pub stacked_on: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestackTarget {
    Part { part: u32, branch: String },
    RepoBase,
}

fn not_stacked(slug: &str) -> Error {
    Error::UserInput(format!("{slug} is not a stacked workspace"))
}

/// Walk up from `me.stacked_on`, skipping merged layers, to the first live
/// unmerged one (or the repo base when every ancestor merged).
pub fn plan_restack(
    me: &SeriesPart,
    ancestors: &BTreeMap<u32, AncestorView>,
) -> Result<RestackTarget> {
    let mut next = me.stacked_on.ok_or_else(|| not_stacked(&me.slug))?;
    let mut seen = BTreeSet::new();
    loop {
        if !seen.insert(next) {
            return Err(Error::UserInput(format!(
                "{}'s stack loops back to part {next}",
                me.slug
            )));
        }
        let a = ancestors.get(&next).ok_or_else(|| {
            Error::UserInput(format!(
                "part {next} below {} is missing from its series",
                me.slug
            ))
        })?;
        match a.lifecycle {
            Some(BranchLifecycle::PrMerged) => match a.stacked_on {
                Some(p) => next = p,
                None => return Ok(RestackTarget::RepoBase),
            },
            Some(BranchLifecycle::PrClosed) => {
                return Err(Error::UserInput(format!(
                    "{}'s PR was closed without merging; reopen or merge it before restacking {}",
                    a.slug, me.slug
                )));
            }
            _ if a.live => {
                return Ok(RestackTarget::Part {
                    part: a.part,
                    branch: a.branch.clone(),
                });
            }
            _ => {
                return Err(Error::UserInput(format!(
                    "{} was archived without its PR merging; {} has no base to restack onto",
                    a.slug, me.slug
                )));
            }
        }
    }
}

/// Ask GitHub for a part's PR state; `(cached, true)` when it can't answer.
/// `cached` is `scm_cache` for a live part, the part snapshot otherwise.
pub async fn resolve_lifecycle(
    part: &SeriesPart,
    repo_path: &Path,
    cached: Option<BranchLifecycle>,
) -> (Option<BranchLifecycle>, bool) {
    let query = match (part.archived_at, part.pr_number) {
        (None, _) => part.branch.clone(),
        (Some(_), Some(n)) => n.to_string(),
        (Some(_), None) => return (cached, false),
    };
    match crate::git::forge::fetch_pr_status_basic(repo_path, &query).await {
        Ok(Some(s)) => (Some(s.lifecycle), false),
        _ => (cached, true),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestackResult {
    UpToDate,
    Recorded { onto: String },
    Rebased { onto: String },
    Conflict { onto: String },
}

/// `RestackResult` plus what the CLI prints alongside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestackOutcome {
    pub result: RestackResult,
    /// The new base commit.
    pub sha: String,
    /// The PR's new base branch, when the layer moved to a different parent.
    pub retarget: Option<String>,
    /// Slugs whose PR state came from the cache because `gh` couldn't answer.
    pub from_cache: Vec<String>,
}

/// Rebase `ws` onto its new base (spec: `wsx stack restack`, steps 1-7).
pub async fn restack(store: &Store, ws: &Workspace) -> Result<RestackOutcome> {
    let repo_path = repo_for(store, ws)?.path;
    let cache = store.all_scm_cache()?;
    restack_with(store, ws, |p: SeriesPart| {
        let cached = match p.archived_at {
            None => cache.get(&p.workspace_id).and_then(|c| c.pr_lifecycle),
            Some(_) => p.pr_lifecycle,
        };
        let repo_path = repo_path.clone();
        async move { resolve_lifecycle(&p, &repo_path, cached).await }
    })
    .await
}

fn repo_for(store: &Store, ws: &Workspace) -> Result<Repo> {
    store
        .repos()?
        .into_iter()
        .find(|r| r.id == ws.repo_id)
        .ok_or_else(|| Error::UserInput(format!("{}'s repo is not registered", ws.name)))
}

/// `restack` with the PR-state lookup injected (tests pass a stub).
pub async fn restack_with<F, Fut>(
    store: &Store,
    ws: &Workspace,
    lifecycle: F,
) -> Result<RestackOutcome>
where
    F: Fn(SeriesPart) -> Fut,
    Fut: Future<Output = (Option<BranchLifecycle>, bool)>,
{
    let series = store
        .series_for_workspace(ws.id)?
        .ok_or_else(|| not_stacked(&ws.name))?;
    let me = series
        .parts
        .iter()
        .find(|p| p.workspace_id == ws.id)
        .cloned()
        .ok_or_else(|| not_stacked(&ws.name))?;
    if me.stacked_on.is_none() {
        return Err(match me.base_sha {
            Some(_) => Error::UserInput(format!(
                "{} already sits on the repo base; nothing below it to restack onto",
                ws.name
            )),
            None => not_stacked(&ws.name),
        });
    }
    let base_sha = me.base_sha.clone().ok_or_else(|| {
        Error::UserInput(format!(
            "{} was created before stacking was recorded (no base commit), so restack can't tell its commits from the parent's",
            ws.name
        ))
    })?;
    let wt = &ws.worktree_path;
    if crate::git::operation_in_progress(wt).await? {
        return Err(Error::UserInput(format!(
            "{} has a rebase, merge or cherry-pick in progress; finish or abort it first",
            ws.name
        )));
    }
    // `rebase_onto` rewrites whatever HEAD is, so it must be this layer.
    if crate::git::current_branch(wt).await? != ws.branch {
        return Err(Error::UserInput(format!(
            "{}'s worktree is not on its branch; check out {} before restacking",
            ws.name, ws.branch
        )));
    }
    let status = crate::git::workspace_status(wt).await?;
    if status.modified > 0 || status.untracked > 0 {
        return Err(Error::UserInput(format!(
            "{} has uncommitted changes; commit or stash them before restacking",
            ws.name
        )));
    }

    // Resolve PR state up the chain until the first unmerged layer, which
    // is as far as the planner walks.
    let mut ancestors = BTreeMap::new();
    let mut from_cache = Vec::new();
    let mut next = me.stacked_on;
    while let Some(n) = next {
        if ancestors.contains_key(&n) {
            break;
        }
        let Some(p) = series.parts.iter().find(|p| p.part == n) else {
            break;
        };
        let (lc, cached) = lifecycle(p.clone()).await;
        if cached {
            from_cache.push(p.slug.clone());
        }
        ancestors.insert(
            n,
            AncestorView {
                part: n,
                slug: p.slug.clone(),
                branch: p.branch.clone(),
                live: p.archived_at.is_none(),
                lifecycle: lc,
                stacked_on: p.stacked_on,
            },
        );
        next = match lc {
            Some(BranchLifecycle::PrMerged) => p.stacked_on,
            _ => None,
        };
    }

    let target = plan_restack(&me, &ancestors)?;
    let repo = repo_for(store, ws)?;
    let (target_ref, new_on, base_name) = match target {
        RestackTarget::Part { part, branch } => (branch.clone(), Some(part), branch),
        RestackTarget::RepoBase => {
            let r =
                crate::git::resolve_repo_base_ref(&repo.path, repo.base_branch.as_deref()).await?;
            crate::git::fetch_for_base(&repo.path, Some(&r)).await?;
            let name =
                crate::git::base_branch_name(&r, &crate::git::remote_names(&repo.path).await);
            (r, None, name)
        }
    };
    let onto = match new_on {
        Some(_) => crate::git::rev_parse(wt, &format!("refs/heads/{target_ref}")).await?,
        None => crate::git::rev_parse(wt, &format!("refs/remotes/{target_ref}")).await?,
    };
    let retarget = (new_on != me.stacked_on).then_some(base_name);
    let outcome = |result| RestackOutcome {
        result,
        sha: onto.clone(),
        retarget: retarget.clone(),
        from_cache: from_cache.clone(),
    };

    let base_in_head = crate::git::is_ancestor(wt, &base_sha, "HEAD").await?;
    let rewritten = || {
        Error::UserInput(format!(
            "{}'s branch was rewritten outside restack (a manual rebase, or a conflicted restack finished after its base moved), so its recorded base is no longer in its history; inspect `git log`, then re-run once the layer sits on its base",
            ws.name
        ))
    };
    if onto == base_sha && new_on == me.stacked_on {
        return match base_in_head {
            true => Ok(outcome(RestackResult::UpToDate)),
            false => Err(rewritten()),
        };
    }
    // A re-run after the user finished a conflicted rebase: just record. A
    // target behind the recorded base (the parent moved backwards) isn't
    // that case; it falls through to a real rebase that drops those commits.
    let behind_base = onto != base_sha && crate::git::is_ancestor(wt, &onto, &base_sha).await?;
    if !behind_base && crate::git::is_ancestor(wt, &onto, "HEAD").await? {
        store.set_part_stack(ws.id, new_on, Some(&onto))?;
        return Ok(outcome(RestackResult::Recorded { onto: target_ref }));
    }
    // Rebasing from a base outside HEAD's history would replay the wrong
    // commits, so a branch rewritten behind restack's back is refused.
    if !base_in_head {
        return Err(rewritten());
    }
    match crate::git::rebase_onto(wt, &onto, &base_sha).await? {
        RebaseOutcome::Done => {
            store.set_part_stack(ws.id, new_on, Some(&onto))?;
            Ok(outcome(RestackResult::Rebased { onto: target_ref }))
        }
        RebaseOutcome::Conflict => Ok(outcome(RestackResult::Conflict { onto: target_ref })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::series::SeriesPart;
    use crate::data::store::NewWorkspace;
    use crate::pty::session::AgentKind;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .current_dir(dir)
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    fn commit(dir: &Path, f: &str) {
        std::fs::write(dir.join(f), f).unwrap();
        git(dir, &["add", f]);
        git(dir, &["commit", "-q", "-m", f]);
    }

    /// Repo with `wsx/a` (one commit past main) as workspace `a`, plus a
    /// second workspace `b` to act as a child.
    fn fixture() -> (tempfile::TempDir, Store, Repo, Workspace, WorkspaceId) {
        let dir = tempfile::TempDir::new().unwrap();
        let p = dir.path();
        git(p, &["init", "-q", "-b", "main"]);
        git(p, &["config", "user.email", "t@e.com"]);
        git(p, &["config", "user.name", "T"]);
        commit(p, "base");
        git(p, &["branch", "wsx/a"]);
        git(p, &["checkout", "-q", "wsx/a"]);
        commit(p, "a1");
        let store = Store::open_in_memory().unwrap();
        let id = store.add_repo(p, "demo", "wsx").unwrap();
        let repo = crate::data::repo::list(&store)
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let mk = |name: &str, branch: &str| {
            store
                .insert_workspace(&NewWorkspace {
                    repo_id: id,
                    name,
                    branch,
                    worktree_path: &PathBuf::from(format!("/tmp/none-{name}")),
                    yolo: false,
                    agent: AgentKind::Claude,
                    shared: false,
                })
                .unwrap()
        };
        let a = mk("a", "wsx/a");
        let b = mk("b", "wsx/b");
        let parent = store
            .workspaces(id)
            .unwrap()
            .into_iter()
            .find(|w| w.id == a)
            .unwrap();
        (dir, store, repo, parent, b)
    }

    #[tokio::test]
    async fn stacked_start_defaults_to_parent_tip() {
        let (_d, store, repo, parent, _) = fixture();
        let s = prepare_stacked_create(&store, &repo, "a", None)
            .await
            .unwrap();
        let tip = crate::git::rev_parse(&repo.path, "wsx/a").await.unwrap();
        assert_eq!(s.parent.id, parent.id);
        assert_eq!(s.parent_tip, tip);
        assert_eq!(s.start, tip);
    }

    #[tokio::test]
    async fn stacked_start_ignores_tag_shadowing_parent_branch() {
        let (_d, store, repo, _, _) = fixture();
        git(&repo.path, &["tag", "wsx/a", "main"]);
        let s = prepare_stacked_create(&store, &repo, "a", None)
            .await
            .unwrap();
        let tip = crate::git::rev_parse(&repo.path, "refs/heads/wsx/a")
            .await
            .unwrap();
        assert_eq!(s.parent_tip, tip);
    }

    #[tokio::test]
    async fn stacked_start_accepts_at_descending_parent_tip() {
        let (_d, store, repo, _, _) = fixture();
        commit(&repo.path, "a2");
        let head = crate::git::rev_parse(&repo.path, "HEAD").await.unwrap();
        let s = prepare_stacked_create(&store, &repo, "a", Some("HEAD"))
            .await
            .unwrap();
        assert_eq!(s.start, head);
    }

    #[tokio::test]
    async fn stacked_start_refuses_at_not_descending_parent_tip() {
        let (_d, store, repo, _, _) = fixture();
        let err = prepare_stacked_create(&store, &repo, "a", Some("main"))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("trim"), "{err}");
    }

    #[tokio::test]
    async fn stacked_start_refuses_unknown_parent() {
        let (_d, store, repo, _, _) = fixture();
        let err = prepare_stacked_create(&store, &repo, "nope", None)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("--stack-on: "), "{err}");
        assert_eq!(err.matches("invalid input").count(), 1, "{err}");
    }

    #[test]
    fn link_stacked_records_parent_part_and_tip() {
        let (_d, store, _, parent, child) = fixture();
        let j = link_stacked(&store, parent.id, child, "abc123").unwrap();
        assert!(j.started);
        assert_eq!(j.part, 2);
        let s = store.series_for_workspace(child).unwrap().unwrap();
        let c = s.parts.iter().find(|p| p.workspace_id == child).unwrap();
        assert_eq!(c.part, 2);
        assert_eq!(c.stacked_on, Some(1));
        assert_eq!(c.base_sha.as_deref(), Some("abc123"));
    }

    #[test]
    fn stacked_report_formats() {
        assert_eq!(
            stacked_report("demo", "a", 1, 2, None, "a"),
            "stacked on demo/a (part 1) as part 2 of \"a\" (no title yet; set one with wsx series title)"
        );
        assert_eq!(
            stacked_report("demo", "a", 1, 2, Some("Feat"), "Feat"),
            "stacked on demo/a (part 1) as part 2 of \"Feat\""
        );
    }

    fn part(n: u32, slug: &str, stacked_on: Option<u32>) -> SeriesPart {
        SeriesPart {
            series_id: crate::data::series::SeriesId(1),
            part: n,
            workspace_id: WorkspaceId(n as i64),
            slug: slug.into(),
            branch: format!("wsx/{slug}"),
            pr_number: None,
            pr_lifecycle: None,
            archived_at: None,
            stacked_on,
            base_sha: Some("b".into()),
        }
    }

    fn view(
        n: u32,
        slug: &str,
        live: bool,
        lifecycle: Option<BranchLifecycle>,
        stacked_on: Option<u32>,
    ) -> (u32, AncestorView) {
        (
            n,
            AncestorView {
                part: n,
                slug: slug.into(),
                branch: format!("wsx/{slug}"),
                live,
                lifecycle,
                stacked_on,
            },
        )
    }

    use BranchLifecycle::{PrClosed, PrMerged, PrOpen};

    #[test]
    fn plan_targets_live_unmerged_parent() {
        let me = part(2, "b", Some(1));
        let a = BTreeMap::from([view(1, "a", true, Some(PrOpen), None)]);
        assert_eq!(
            plan_restack(&me, &a).unwrap(),
            RestackTarget::Part {
                part: 1,
                branch: "wsx/a".into()
            }
        );
    }

    #[test]
    fn plan_targets_repo_base_when_bottom_parent_merged() {
        let me = part(2, "b", Some(1));
        let a = BTreeMap::from([view(1, "a", false, Some(PrMerged), None)]);
        assert_eq!(plan_restack(&me, &a).unwrap(), RestackTarget::RepoBase);
    }

    #[test]
    fn plan_skips_every_merged_ancestor() {
        let me = part(3, "c", Some(2));
        let a = BTreeMap::from([
            view(1, "a", false, Some(PrMerged), None),
            view(2, "b", true, Some(PrMerged), Some(1)),
        ]);
        assert_eq!(plan_restack(&me, &a).unwrap(), RestackTarget::RepoBase);
    }

    #[test]
    fn plan_stops_at_first_live_unmerged_ancestor() {
        let me = part(3, "c", Some(2));
        let a = BTreeMap::from([
            view(1, "a", true, Some(PrOpen), None),
            view(2, "b", true, Some(PrMerged), Some(1)),
        ]);
        assert_eq!(
            plan_restack(&me, &a).unwrap(),
            RestackTarget::Part {
                part: 1,
                branch: "wsx/a".into()
            }
        );
    }

    #[test]
    fn plan_refuses_closed_parent() {
        let me = part(2, "b", Some(1));
        let a = BTreeMap::from([view(1, "a", true, Some(PrClosed), None)]);
        let err = plan_restack(&me, &a).unwrap_err().to_string();
        assert!(err.contains("closed") && err.contains('a'), "{err}");
    }

    #[test]
    fn plan_refuses_archived_unmerged_parent() {
        let me = part(2, "b", Some(1));
        let a = BTreeMap::from([view(1, "a", false, Some(PrOpen), None)]);
        let err = plan_restack(&me, &a).unwrap_err().to_string();
        assert!(err.contains("archived") && err.contains('a'), "{err}");
    }

    #[test]
    fn plan_refuses_unstacked_workspace() {
        let me = part(1, "a", None);
        let err = plan_restack(&me, &BTreeMap::new()).unwrap_err().to_string();
        assert!(err.contains("a is not a stacked workspace"), "{err}");
    }

    fn sha(dir: &Path, rev: &str) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args(["rev-parse", rev])
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn git_out(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn write_commit(dir: &Path, f: &str, body: &str, msg: &str) {
        std::fs::write(dir.join(f), body).unwrap();
        git(dir, &["add", f]);
        git(dir, &["commit", "-q", "-m", msg]);
    }

    /// `origin` with main; a clone where `a` (wsx/a: p1, p2) is part 1 and
    /// `b` (wsx/b: c1 on p2) is stacked on it as part 2.
    struct Stack {
        _d: tempfile::TempDir,
        store: Store,
        origin: PathBuf,
        repo: PathBuf,
        wt_a: PathBuf,
        wt_b: PathBuf,
        child: Workspace,
    }

    fn stack_fixture() -> Stack {
        let d = tempfile::TempDir::new().unwrap();
        let origin = d.path().join("origin");
        let repo = d.path().join("repo");
        std::fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        git(&origin, &["config", "user.email", "t@e.com"]);
        git(&origin, &["config", "user.name", "T"]);
        commit(&origin, "base");
        git(
            d.path(),
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                repo.to_str().unwrap(),
            ],
        );
        git(&repo, &["config", "user.email", "t@e.com"]);
        git(&repo, &["config", "user.name", "T"]);
        let wt_a = d.path().join("wt-a");
        let wt_b = d.path().join("wt-b");
        let add = |path: &Path, branch: &str, from: &str| {
            git(
                &repo,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "--no-track",
                    "-b",
                    branch,
                    path.to_str().unwrap(),
                    from,
                ],
            )
        };
        add(&wt_a, "wsx/a", "origin/main");
        commit(&wt_a, "p1");
        commit(&wt_a, "p2");
        add(&wt_b, "wsx/b", "wsx/a");
        commit(&wt_b, "c1");

        let store = Store::open_in_memory().unwrap();
        let id = store.add_repo(&repo, "demo", "wsx").unwrap();
        let mk = |name: &str, branch: &str, path: &Path| {
            store
                .insert_workspace(&NewWorkspace {
                    repo_id: id,
                    name,
                    branch,
                    worktree_path: path,
                    yolo: false,
                    agent: AgentKind::Claude,
                    shared: false,
                })
                .unwrap()
        };
        let a = mk("a", "wsx/a", &wt_a);
        let b = mk("b", "wsx/b", &wt_b);
        link_stacked(&store, a, b, &sha(&wt_a, "HEAD")).unwrap();
        let child = store
            .workspaces(id)
            .unwrap()
            .into_iter()
            .find(|w| w.id == b)
            .unwrap();
        Stack {
            _d: d,
            store,
            origin,
            repo,
            wt_a,
            wt_b,
            child,
        }
    }

    fn part_of(s: &Stack, ws: &Workspace) -> SeriesPart {
        s.store
            .series_for_workspace(ws.id)
            .unwrap()
            .unwrap()
            .parts
            .into_iter()
            .find(|p| p.workspace_id == ws.id)
            .unwrap()
    }

    fn child_part(s: &Stack) -> SeriesPart {
        part_of(s, &s.child)
    }

    /// Adds part 3: `c` (wsx/c: d1 on c1) stacked on `b`.
    fn add_third_part(s: &Stack) -> (PathBuf, Workspace) {
        let wt_c = s._d.path().join("wt-c");
        git(
            &s.repo,
            &[
                "worktree",
                "add",
                "-q",
                "--no-track",
                "-b",
                "wsx/c",
                wt_c.to_str().unwrap(),
                "wsx/b",
            ],
        );
        commit(&wt_c, "d1");
        let c = s
            .store
            .insert_workspace(&NewWorkspace {
                repo_id: s.child.repo_id,
                name: "c",
                branch: "wsx/c",
                worktree_path: &wt_c,
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        link_stacked(&s.store, s.child.id, c, &sha(&s.wt_b, "HEAD")).unwrap();
        let ws = s
            .store
            .workspaces(s.child.repo_id)
            .unwrap()
            .into_iter()
            .find(|w| w.id == c)
            .unwrap();
        (wt_c, ws)
    }

    async fn run_with(s: &Stack, lc: BranchLifecycle) -> Result<RestackOutcome> {
        restack_with(
            &s.store,
            &s.child,
            move |_| async move { (Some(lc), false) },
        )
        .await
    }

    #[tokio::test]
    async fn restack_after_squash_merge_replays_only_own_commits() {
        let s = stack_fixture();
        // The squash differs from p2 (edited in review), so replaying the
        // parent's commits would conflict rather than drop out as empty.
        std::fs::write(s.origin.join("p1"), "p1").unwrap();
        git(&s.origin, &["add", "p1"]);
        write_commit(&s.origin, "p2", "p2 reviewed", "squash: p1 + p2");
        let main = sha(&s.origin, "HEAD");
        let out = run_with(&s, PrMerged).await.unwrap();
        assert_eq!(
            out.result,
            RestackResult::Rebased {
                onto: "origin/main".into()
            }
        );
        assert_eq!(out.retarget.as_deref(), Some("main"));
        assert_eq!(
            git_out(&s.wt_b, &["log", "--format=%s", "origin/main..HEAD"]),
            "c1"
        );
        assert_eq!(
            git_out(&s.wt_b, &["diff", "--name-only", "origin/main", "HEAD"]),
            "c1"
        );
        assert_eq!(sha(&s.wt_b, "HEAD^"), main);
        let p = child_part(&s);
        assert_eq!(p.stacked_on, None);
        assert_eq!(p.base_sha.as_deref(), Some(main.as_str()));
    }

    #[tokio::test]
    async fn restack_onto_grandparent_when_parent_merged() {
        let s = stack_fixture();
        let (wt_c, c) = add_third_part(&s);
        // b's PR squash-merged into wsx/a, with a review edit to c1.
        write_commit(&s.wt_a, "c1", "c1 reviewed", "squash: c1");
        let tip = sha(&s.wt_a, "HEAD");
        let out = restack_with(&s.store, &c, |p: SeriesPart| async move {
            match p.slug.as_str() {
                "b" => (Some(PrMerged), false),
                _ => (Some(PrOpen), false),
            }
        })
        .await
        .unwrap();
        assert_eq!(
            out.result,
            RestackResult::Rebased {
                onto: "wsx/a".into()
            }
        );
        assert_eq!(out.retarget.as_deref(), Some("wsx/a"));
        assert_eq!(out.sha, tip);
        assert_eq!(sha(&wt_c, "HEAD^"), tip);
        assert_eq!(git_out(&wt_c, &["log", "--format=%s", "wsx/a..HEAD"]), "d1");
        let p = part_of(&s, &c);
        assert_eq!(p.stacked_on, Some(1));
        assert_eq!(p.base_sha.as_deref(), Some(tip.as_str()));
    }

    #[tokio::test]
    async fn restack_refuses_branch_rewritten_off_its_base() {
        let s = stack_fixture();
        // A manual rebase drops the recorded base from b's history.
        git(&s.wt_b, &["rebase", "-q", "--onto", "origin/main", "wsx/a"]);
        commit(&s.wt_a, "p3");
        let head = sha(&s.wt_b, "HEAD");
        let before = child_part(&s).base_sha;
        let err = run_with(&s, PrOpen).await.unwrap_err().to_string();
        assert!(err.contains("rewritten outside restack"), "{err}");
        assert_eq!(sha(&s.wt_b, "HEAD"), head);
        assert_eq!(child_part(&s).base_sha, before);
    }

    #[tokio::test]
    async fn restack_refuses_rewritten_branch_even_when_parent_unchanged() {
        let s = stack_fixture();
        git(&s.wt_b, &["rebase", "-q", "--onto", "origin/main", "wsx/a"]);
        let err = run_with(&s, PrOpen).await.unwrap_err().to_string();
        assert!(err.contains("rewritten outside restack"), "{err}");
    }

    #[tokio::test]
    async fn restack_follows_parent_moved_backwards() {
        let s = stack_fixture();
        // The parent drops p2; the child must drop it too, not adopt it.
        git(&s.wt_a, &["reset", "-q", "--hard", "HEAD~1"]);
        let p1 = sha(&s.wt_a, "HEAD");
        let out = run_with(&s, PrOpen).await.unwrap();
        assert_eq!(
            out.result,
            RestackResult::Rebased {
                onto: "wsx/a".into()
            }
        );
        assert_eq!(
            git_out(&s.wt_b, &["log", "--format=%s", "wsx/a..HEAD"]),
            "c1"
        );
        assert_eq!(sha(&s.wt_b, "HEAD^"), p1);
        assert_eq!(child_part(&s).base_sha.as_deref(), Some(p1.as_str()));
    }

    #[tokio::test]
    async fn restack_refuses_detached_head() {
        let s = stack_fixture();
        git(&s.wt_b, &["checkout", "-q", "--detach"]);
        commit(&s.wt_a, "p3");
        let head = sha(&s.wt_b, "HEAD");
        let before = child_part(&s).base_sha;
        let err = run_with(&s, PrOpen).await.unwrap_err().to_string();
        assert!(err.contains("check out wsx/b"), "{err}");
        assert_eq!(sha(&s.wt_b, "HEAD"), head);
        assert_eq!(child_part(&s).base_sha, before);
    }

    #[tokio::test]
    async fn restack_refuses_other_branch_checked_out() {
        let s = stack_fixture();
        git(&s.wt_b, &["checkout", "-q", "-b", "tmp"]);
        commit(&s.wt_a, "p3");
        let (tmp, layer) = (sha(&s.wt_b, "tmp"), sha(&s.wt_b, "wsx/b"));
        let before = child_part(&s).base_sha;
        let err = run_with(&s, PrOpen).await.unwrap_err().to_string();
        assert!(err.contains("check out wsx/b"), "{err}");
        assert_eq!(sha(&s.wt_b, "tmp"), tmp);
        assert_eq!(sha(&s.wt_b, "wsx/b"), layer);
        assert_eq!(child_part(&s).base_sha, before);
    }

    #[tokio::test]
    async fn restack_ignores_tag_shadowing_remote_base() {
        let s = stack_fixture();
        write_commit(&s.origin, "p1", "p1 squashed", "squash: p1 + p2");
        let main = sha(&s.origin, "HEAD");
        // A tag named like the remote ref, pointing at the old base.
        git(&s.repo, &["tag", "origin/main", "refs/remotes/origin/main"]);
        run_with(&s, PrMerged).await.unwrap();
        assert_eq!(sha(&s.wt_b, "HEAD^"), main);
        assert_eq!(child_part(&s).base_sha.as_deref(), Some(main.as_str()));
    }

    #[tokio::test]
    async fn restack_after_reaching_repo_base_says_so() {
        let s = stack_fixture();
        write_commit(&s.origin, "p1", "p1 squashed", "squash: p1 + p2");
        run_with(&s, PrMerged).await.unwrap();
        let err = run_with(&s, PrMerged).await.unwrap_err().to_string();
        assert!(
            err.contains("b already sits on the repo base; nothing below it to restack onto"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn restack_onto_parent_new_tip() {
        let s = stack_fixture();
        commit(&s.wt_a, "p3");
        let tip = sha(&s.wt_a, "HEAD");
        let out = run_with(&s, PrOpen).await.unwrap();
        assert_eq!(
            out.result,
            RestackResult::Rebased {
                onto: "wsx/a".into()
            }
        );
        assert_eq!(out.retarget, None);
        assert_eq!(sha(&s.wt_b, "HEAD^"), tip);
        let p = child_part(&s);
        assert_eq!(p.stacked_on, Some(1));
        assert_eq!(p.base_sha.as_deref(), Some(tip.as_str()));
    }

    #[tokio::test]
    async fn restack_up_to_date() {
        let s = stack_fixture();
        let head = sha(&s.wt_b, "HEAD");
        let out = restack_with(&s.store, &s.child, |_| async { (Some(PrOpen), true) })
            .await
            .unwrap();
        assert_eq!(out.result, RestackResult::UpToDate);
        assert_eq!(out.from_cache, vec!["a".to_string()]);
        assert_eq!(sha(&s.wt_b, "HEAD"), head);
    }

    #[tokio::test]
    async fn restack_refuses_dirty_worktree() {
        let s = stack_fixture();
        std::fs::write(s.wt_b.join("c1"), "edited").unwrap();
        let err = run_with(&s, PrOpen).await.unwrap_err().to_string();
        assert!(err.contains("uncommitted changes"), "{err}");
    }

    #[tokio::test]
    async fn restack_refuses_mid_rebase() {
        let s = stack_fixture();
        let p = git_out(&s.wt_b, &["rev-parse", "--git-path", "rebase-merge"]);
        let p = PathBuf::from(p);
        let p = if p.is_absolute() { p } else { s.wt_b.join(p) };
        std::fs::create_dir_all(p).unwrap();
        let err = run_with(&s, PrOpen).await.unwrap_err().to_string();
        assert!(err.contains("in progress"), "{err}");
    }

    #[tokio::test]
    async fn restack_conflict_leaves_row_untouched() {
        let s = stack_fixture();
        let before = child_part(&s).base_sha;
        write_commit(&s.wt_a, "c1", "parent", "p3");
        let out = run_with(&s, PrOpen).await.unwrap();
        assert_eq!(
            out.result,
            RestackResult::Conflict {
                onto: "wsx/a".into()
            }
        );
        assert_eq!(child_part(&s).base_sha, before);
    }

    #[tokio::test]
    async fn restack_rerun_after_manual_continue_only_records() {
        let s = stack_fixture();
        write_commit(&s.wt_a, "c1", "parent", "p3");
        let tip = sha(&s.wt_a, "HEAD");
        run_with(&s, PrOpen).await.unwrap();
        std::fs::write(s.wt_b.join("c1"), "resolved").unwrap();
        git(&s.wt_b, &["add", "c1"]);
        let ok = Command::new("git")
            .current_dir(&s.wt_b)
            .env("GIT_EDITOR", "true")
            .args(["rebase", "--continue"])
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let head = sha(&s.wt_b, "HEAD");
        let out = run_with(&s, PrOpen).await.unwrap();
        assert_eq!(
            out.result,
            RestackResult::Recorded {
                onto: "wsx/a".into()
            }
        );
        assert_eq!(sha(&s.wt_b, "HEAD"), head);
        assert_eq!(child_part(&s).base_sha.as_deref(), Some(tip.as_str()));
    }

    #[tokio::test]
    async fn lifecycle_falls_back_to_cache_when_gh_fails() {
        let p = part(1, "a", None);
        let got = resolve_lifecycle(&p, Path::new("/nonexistent/wsx-repo"), Some(PrMerged)).await;
        assert_eq!(got, (Some(PrMerged), true));
    }
}
