//! `wsx workspace create --stack-on`: start a layer of a stacked-PR split
//! from the branch of the layer below, and record that link on the series.

use crate::data::series::SeriesJoin;
use crate::data::store::{Repo, Store, Workspace, WorkspaceId};
use crate::error::{Error, Result};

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
    let parent_tip = crate::git::rev_parse(&repo.path, &parent.branch).await?;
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

#[cfg(test)]
mod tests {
    use super::*;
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
}
