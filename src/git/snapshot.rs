//! Capturing a worktree's exact state as git objects, and putting it back.
//!
//! A snapshot is a commit whose tree is the whole working tree (tracked and
//! untracked, minus ignored files). Its first parent is HEAD and its second a
//! commit of the staged tree, so commits, staged and unstaged changes can all
//! be told apart again after a push to another clone. Everything runs against
//! a private copy of the index: the user's own index and `git status` never
//! change by taking one.
//!
//! The commits use a fixed identity and date, so an unchanged worktree always
//! yields the same ids, and comparing ids is how callers detect changes.

use crate::error::{Error, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::process::Command;

/// Untracked files larger than this in total stop a snapshot: most likely
/// build output or data that belongs in `.gitignore`.
pub const MAX_UNTRACKED_BYTES: u64 = 100 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// The branch tip.
    pub head: String,
    /// The working-tree commit described in the module docs.
    pub work: String,
}

/// A private index file, removed (with its lock) when dropped.
struct TempIndex(PathBuf);

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let mut lock = self.0.clone().into_os_string();
        lock.push(".lock");
        let _ = std::fs::remove_file(lock);
    }
}

async fn git(cwd: &Path, index: Option<&TempIndex>, args: &[&str]) -> Result<String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(cwd).args([
        // A repo's hooks must not run (or veto) behind the user's back.
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "advice.addEmbeddedRepo=false",
    ]);
    cmd.args(args)
        .env("GIT_AUTHOR_NAME", "wsx")
        .env("GIT_AUTHOR_EMAIL", "wsx@localhost")
        .env("GIT_AUTHOR_DATE", "@0 +0000")
        .env("GIT_COMMITTER_NAME", "wsx")
        .env("GIT_COMMITTER_EMAIL", "wsx@localhost")
        .env("GIT_COMMITTER_DATE", "@0 +0000");
    if let Some(i) = index {
        cmd.env("GIT_INDEX_FILE", &i.0);
    }
    let out = cmd
        .output()
        .await
        .map_err(|e| Error::Git(format!("spawn git: {e}")))?;
    if !out.status.success() {
        return Err(Error::Git(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Run git in `cwd` the way snapshots do, with the repo's hooks off, and
/// return its trimmed stdout.
pub(crate) async fn plumbing(cwd: &Path, args: &[&str]) -> Result<String> {
    git_line(cwd, None, args).await
}

async fn git_line(cwd: &Path, index: Option<&TempIndex>, args: &[&str]) -> Result<String> {
    Ok(git(cwd, index, args).await?.trim().to_string())
}

fn refuse(why: impl std::fmt::Display) -> Error {
    Error::UserInput(format!("can't sync this workspace: {why}"))
}

/// Refuse a worktree whose state a snapshot could not carry faithfully.
pub async fn check_syncable(worktree: &Path) -> Result<()> {
    check_with_cap(worktree, MAX_UNTRACKED_BYTES).await
}

async fn check_with_cap(worktree: &Path, cap: u64) -> Result<()> {
    if super::operation_in_progress(worktree).await? {
        return Err(refuse("a merge, rebase or cherry-pick is in progress"));
    }
    if !git(worktree, None, &["ls-files", "-u"]).await?.is_empty() {
        return Err(refuse("it has unresolved conflicts"));
    }
    branch_ref(worktree).await?;
    let staged = git(worktree, None, &["ls-files", "-s", "-z"]).await?;
    if let Some(path) = gitlink(&staged) {
        return Err(refuse(format!("{path} is a submodule")));
    }
    // git doesn't look at these files, so edits to them would go unseen.
    let flagged = git(worktree, None, &["ls-files", "-v", "-z"]).await?;
    if let Some(path) = flagged
        .split('\0')
        .find(|e| e.starts_with(|c: char| c == 'S' || c.is_ascii_lowercase()))
    {
        return Err(refuse(format!(
            "{} is marked assume-unchanged or skip-worktree",
            &path[2..]
        )));
    }
    let untracked = git(
        worktree,
        None,
        &["ls-files", "-o", "--exclude-standard", "-z"],
    )
    .await?;
    let mut total = 0;
    for path in untracked.split('\0').filter(|p| !p.is_empty()) {
        // git lists a nested repository as its directory, with the slash.
        if path.ends_with('/') {
            return Err(refuse(format!("{path} is a separate git repository")));
        }
        total += std::fs::symlink_metadata(worktree.join(path)).map_or(0, |m| m.len());
    }
    check_filters(worktree).await?;
    if total > cap {
        return Err(refuse(format!(
            "it has {} MB of untracked files (the limit is {} MB); \
             add build output and data to .gitignore",
            total / (1024 * 1024),
            cap / (1024 * 1024),
        )));
    }
    Ok(())
}

/// The first submodule in `ls-files -s -z` output.
fn gitlink(listing: &str) -> Option<&str> {
    listing
        .split('\0')
        .find(|e| e.starts_with("160000 "))
        .and_then(|e| e.split_once('\t'))
        .map(|(_, path)| path)
}

/// Refuse files with a content filter (Git LFS, git-crypt, nbstripout): what
/// git stores for them isn't what is on disk, so a snapshot could drop content
/// and an edit could go unnoticed.
async fn check_filters(worktree: &Path) -> Result<()> {
    let files = git(
        worktree,
        None,
        &["ls-files", "-c", "-o", "--exclude-standard", "-z"],
    )
    .await?;
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(worktree)
        .args(["check-attr", "-z", "--stdin", "filter"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| Error::Git(format!("spawn git: {e}")))?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    // Together: git answers while it reads.
    let (wrote, out) = tokio::join!(
        async move {
            use tokio::io::AsyncWriteExt;
            stdin.write_all(files.as_bytes()).await
        },
        child.wait_with_output()
    );
    let out = out?;
    if !out.status.success() {
        return Err(Error::Git(format!(
            "git check-attr failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    wrote?;
    let out = String::from_utf8_lossy(&out.stdout);
    // Triples of path, attribute, value.
    let fields: Vec<&str> = out.split('\0').collect();
    match fields
        .chunks_exact(3)
        .find(|f| !matches!(f[2], "unspecified" | "unset"))
    {
        Some(f) if f[2] == "lfs" => Err(refuse(format!("{} is stored in Git LFS", f[0]))),
        Some(f) => Err(refuse(format!(
            "{} goes through the git filter \"{}\"",
            f[0], f[2]
        ))),
        None => Ok(()),
    }
}

/// The full ref name of the branch `worktree` is on.
async fn branch_ref(worktree: &Path) -> Result<String> {
    git_line(worktree, None, &["symbolic-ref", "-q", "HEAD"])
        .await
        .map_err(|_| refuse("it is not on a branch"))
}

/// Holds git's own lock on a worktree's index, so nothing can be staged
/// while a restore replaces it.
struct IndexLock {
    index: PathBuf,
    lock: PathBuf,
}

impl IndexLock {
    async fn acquire(worktree: &Path) -> Result<Self> {
        let gitdir = git_line(worktree, None, &["rev-parse", "--absolute-git-dir"]).await?;
        let index = PathBuf::from(gitdir).join("index");
        let lock = index.with_extension("lock");
        match std::fs::File::create_new(&lock) {
            Ok(_) => Ok(Self { index, lock }),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(Error::Git(format!(
                "another git command is running in {} ({} exists)",
                worktree.display(),
                lock.display()
            ))),
            Err(e) => Err(e.into()),
        }
    }

    /// Make `new` the worktree's index.
    fn replace(self, new: &TempIndex) -> Result<()> {
        Ok(std::fs::rename(&new.0, &self.index)?)
    }
}

impl Drop for IndexLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.lock);
    }
}

/// Copy the worktree's index to a private file next to it.
async fn copy_index(worktree: &Path) -> Result<TempIndex> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let gitdir =
        PathBuf::from(git_line(worktree, None, &["rev-parse", "--absolute-git-dir"]).await?);
    let real = gitdir.join("index");
    let copy = TempIndex(gitdir.join(format!(
        "wsx-sync-index-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )));
    if real.exists() {
        // Read the time first: git trusts an entry's cached stat only when
        // the file is older than the index, so a copy with a newer time could
        // hide an edit made just after the real index was written.
        let modified = std::fs::metadata(&real)?.modified()?;
        std::fs::copy(&real, &copy.0)?;
        std::fs::File::options()
            .write(true)
            .open(&copy.0)?
            .set_modified(modified)?;
    }
    Ok(copy)
}

/// Snapshot `worktree`. The objects are unreferenced: the caller must push or
/// point a ref at `work` to keep them.
pub async fn take(worktree: &Path) -> Result<Snapshot> {
    Ok(take_with_index(worktree).await?.0)
}

/// `take`, also returning the private index, which then matches `work`.
async fn take_with_index(worktree: &Path) -> Result<(Snapshot, TempIndex)> {
    check_syncable(worktree).await?;
    let index = copy_index(worktree).await?;
    let i = Some(&index);
    let head = super::rev_parse(worktree, "HEAD").await?;
    let staged = git_line(worktree, i, &["write-tree"]).await?;
    git(worktree, i, &["add", "-A"]).await?;
    let tree = git_line(worktree, i, &["write-tree"]).await?;
    let staged = commit_tree(worktree, &staged, &[&head], "wsx sync: staged").await?;
    let work = commit_tree(worktree, &tree, &[&head, &staged], "wsx sync: work").await?;
    Ok((Snapshot { head, work }, index))
}

async fn commit_tree(cwd: &Path, tree: &str, parents: &[&str], msg: &str) -> Result<String> {
    let mut args = vec!["commit-tree", tree, "-m", msg];
    for p in parents {
        args.extend(["-p", p]);
    }
    git_line(cwd, None, &args).await
}

async fn tree_of(cwd: &Path, rev: &str) -> Result<String> {
    git_line(
        cwd,
        None,
        &["rev-parse", "--verify", &format!("{rev}^{{tree}}")],
    )
    .await
}

/// Whether nothing in `s` is staged, changed or untracked.
pub(crate) async fn is_clean(cwd: &Path, s: &Snapshot) -> Result<bool> {
    let head = tree_of(cwd, &s.head).await?;
    Ok(tree_of(cwd, &s.work).await? == head
        && tree_of(cwd, &format!("{}^2", s.work)).await? == head)
}

/// Whether `now` is `expected`, or a restore from `expected` to `to` that was
/// cut short after replacing the files.
pub(crate) async fn restorable(
    cwd: &Path,
    now: &Snapshot,
    expected: &Snapshot,
    to: &Snapshot,
) -> Result<bool> {
    if now == expected || now == to {
        return Ok(true);
    }
    let staged = |s: &Snapshot| format!("{}^2", s.work);
    let now_staged = tree_of(cwd, &staged(now)).await?;
    Ok((now.head == expected.head || now.head == to.head)
        && tree_of(cwd, &now.work).await? == tree_of(cwd, &to.work).await?
        && (now_staged == tree_of(cwd, &staged(expected)).await?
            || now_staged == tree_of(cwd, &staged(to)).await?))
}

/// Turn a worktree on `branch` in state `expected` into state `to`: files,
/// branch tip and staged changes. Both snapshots' objects must be present.
///
/// Refuses, changing nothing, when the worktree is no longer in `expected`
/// (someone edited it), is on another branch, or has an untracked or ignored
/// file in the way. Safe to run again after a failure.
pub async fn restore(
    worktree: &Path,
    branch: &str,
    expected: &Snapshot,
    to: &Snapshot,
) -> Result<()> {
    let lock = IndexLock::acquire(worktree).await?;
    let on = branch_ref(worktree).await?;
    let branch = format!("refs/heads/{branch}");
    if on != branch {
        return Err(Error::UserInput(format!(
            "{} is on {on}, not {branch}",
            worktree.display()
        )));
    }
    let (now, index) = take_with_index(worktree).await?;
    if !restorable(worktree, &now, expected, to).await? {
        return Err(Error::UserInput(format!(
            "{} has changes made since it was last synced",
            worktree.display()
        )));
    }
    if now == *to {
        return Ok(());
    }
    refuse_blocked(worktree, &now, to).await?;
    // `index` matches the files on disk, so git can tell which ones this
    // changes and refuses if any was edited in the meantime.
    let i = Some(&index);
    git(worktree, i, &["read-tree", "-u", "-m", &now.work, &to.work]).await?;
    // By name, not HEAD: a branch switched to meanwhile must not move.
    let update = ["update-ref", "-m", "wsx sync", &branch, &to.head, &now.head];
    git(worktree, None, &update).await?;
    let staged = tree_of(worktree, &format!("{}^2", to.work)).await?;
    git(worktree, i, &["read-tree", &staged]).await?;
    // Exits 1 merely because some files differ from the index.
    let _ = git(worktree, i, &["update-index", "-q", "--refresh"]).await;
    lock.replace(&index)
}

/// Refuse when a file `to` adds would land on something ignored: `read-tree`
/// protects untracked files but silently overwrites ignored ones, and those
/// (`.env`) are in no snapshot.
async fn refuse_blocked(worktree: &Path, now: &Snapshot, to: &Snapshot) -> Result<()> {
    let list = ["ls-files", "-o", "-i", "--exclude-standard", "--directory"];
    let ignored = git(worktree, None, &[&list[..], &["-z"]].concat()).await?;
    let ignored: Vec<&str> = ignored.split('\0').filter(|p| !p.is_empty()).collect();
    let diff = ["diff-tree", "-r", "-z", "--no-renames", "--name-only"];
    let range = ["--diff-filter=A", &now.work, &to.work];
    let added = git(worktree, None, &[&diff[..], &range[..]].concat()).await?;
    for path in added.split('\0').filter(|p| !p.is_empty()) {
        let blocked = match std::fs::symlink_metadata(worktree.join(path)) {
            // A tracked directory may become a file. Any other is unknown to
            // git, or is known under another spelling of the same name.
            Ok(m) if m.is_dir() => {
                git(worktree, None, &["ls-tree", "-d", &now.work, "--", path])
                    .await?
                    .is_empty()
                    && has_files(&worktree.join(path))?
            }
            _ => false,
        };
        if blocked || is_blocked(worktree, path, &ignored) {
            return Err(Error::UserInput(format!(
                "{path} is in the way in {}: it is ignored there but part of the \
                 synced work; move it aside first",
                worktree.display()
            )));
        }
    }
    Ok(())
}

/// Whether `dir` holds anything but empty directories.
fn has_files(dir: &Path) -> Result<bool> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() || has_files(&entry.path())? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_blocked(worktree: &Path, added: &str, ignored: &[&str]) -> bool {
    // Names differing only in case are one file on macOS; refusing them
    // everywhere costs nothing.
    let under = |path: &str, dir: &str| {
        path.to_lowercase()
            .strip_prefix(&dir.trim_end_matches('/').to_lowercase())
            .is_some_and(|rest| rest.starts_with('/'))
    };
    if ignored
        .iter()
        .any(|i| under(i, added) || (!i.ends_with('/') && under(added, i)))
    {
        return true;
    }
    match std::fs::symlink_metadata(worktree.join(added)) {
        // A directory holding only tracked files may become a file.
        Ok(m) => !m.is_dir(),
        // Not a directory: a parent that is a tracked file, which git
        // replaces, or an ignored one, caught above unless inside an ignored
        // directory.
        Err(e) if e.kind() == std::io::ErrorKind::NotADirectory => {
            ignored.iter().any(|i| i.ends_with('/') && under(added, i))
        }
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command as Sync;

    fn sh(dir: &Path, script: &str) -> String {
        let out = Sync::new("sh")
            .arg("-ec")
            .arg(script)
            .current_dir(dir)
            .envs([
                ("GIT_AUTHOR_NAME", "t"),
                ("GIT_AUTHOR_EMAIL", "t@t"),
                ("GIT_COMMITTER_NAME", "t"),
                ("GIT_COMMITTER_EMAIL", "t@t"),
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{script}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    /// Clones `a` and `b` of one repo, each on branch `feat`.
    fn clones() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        sh(
            tmp.path(),
            "git init -q -b main o; cd o; printf 'one\\n' > f; echo gone > del; echo x > run; \
             echo ignored > .gitignore; git add -A; git commit -qm init; cd ..; \
             git clone -q o a; git clone -q o b; \
             git -C a switch -qc feat; git -C b switch -qc feat",
        );
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        (tmp, a, b)
    }

    fn state(dir: &Path) -> String {
        sh(
            dir,
            "git rev-parse HEAD; git branch --show-current; git status --porcelain; \
             git diff; git diff --cached; cat f",
        )
    }

    fn busy(dir: &Path) {
        sh(
            dir,
            "echo c >> f; git commit -qam local; echo staged >> f; git add f; \
             echo unstaged >> f; git rm -q del; chmod +x run; ln -s f link; \
             mkdir -p d; echo new > d/new; echo secret > ignored",
        );
    }

    fn fetch(from: &Path, to: &Path, s: &Snapshot) {
        sh(
            from,
            &format!("git push -q '{}' {}:refs/wsx/t", to.display(), s.work),
        );
    }

    #[tokio::test]
    async fn everything_but_ignored_files_round_trips() {
        let (_t, a, b) = clones();
        let start = take(&b).await.unwrap();
        busy(&a);
        let s = take(&a).await.unwrap();
        fetch(&a, &b, &s);
        restore(&b, "feat", &start, &s).await.unwrap();
        assert_eq!(state(&a), state(&b));
        assert_eq!(take(&b).await.unwrap(), s, "same state, same ids");
        assert!(b.join("link").is_symlink());
        assert_eq!(
            std::fs::metadata(b.join("run"))
                .unwrap()
                .permissions()
                .mode()
                & 0o111,
            0o111
        );
        assert!(!b.join("ignored").exists());

        // And back again, over the copy `a` still holds.
        sh(&b, "rm -r d link; echo more >> f; git commit -qam second");
        let s2 = take(&b).await.unwrap();
        fetch(&b, &a, &s2);
        restore(&a, "feat", &s, &s2).await.unwrap();
        assert_eq!(state(&a), state(&b));
        assert!(!a.join("d").exists());
        assert!(a.join("ignored").exists(), "ignored files are left alone");
    }

    #[tokio::test]
    async fn taking_one_leaves_the_index_alone_and_no_files_behind() {
        let (_t, a, _b) = clones();
        busy(&a);
        let index = std::fs::read(a.join(".git/index")).unwrap();
        let s = take(&a).await.unwrap();
        assert_eq!(take(&a).await.unwrap(), s);
        assert_eq!(std::fs::read(a.join(".git/index")).unwrap(), index);
        assert_eq!(sh(&a, "ls .git | grep -c wsx || true").trim(), "0");
    }

    #[tokio::test]
    async fn a_repos_hooks_do_not_run() {
        let (_t, a, _b) = clones();
        sh(
            &a,
            "for h in post-index-change reference-transaction; do \
             printf '#!/bin/sh\\ntouch ../hooked\\nexit 1\\n' > .git/hooks/$h; \
             chmod +x .git/hooks/$h; done; echo z >> f",
        );
        let s = take(&a).await.unwrap();
        restore(&a, "feat", &s, &s).await.unwrap();
        assert!(!a.join("../hooked").exists());
    }

    #[tokio::test]
    async fn an_edited_copy_is_refused_untouched() {
        let (_t, a, b) = clones();
        let start = take(&b).await.unwrap();
        busy(&a);
        let s = take(&a).await.unwrap();
        fetch(&a, &b, &s);
        for edit in ["echo mine >> run", "echo mine > d", "echo q > f; git add f"] {
            sh(&b, edit);
            let before = state(&b);
            let err = restore(&b, "feat", &start, &s)
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("changes made since"), "{edit}: {err}");
            assert_eq!(state(&b), before, "{edit}");
            sh(&b, "git reset -q --hard; rm -f d");
        }
    }

    #[tokio::test]
    async fn an_ignored_file_in_the_way_is_not_overwritten() {
        for (theirs, mine) in [
            ("echo t > ignored", "echo precious > ignored"),
            (
                "mkdir ignored; echo t > ignored/x",
                "echo precious > ignored",
            ),
            (
                "echo t > ignored",
                "mkdir ignored; echo precious > ignored/x",
            ),
            (
                "mkdir ignored; echo t > ignored/x",
                "mkdir ignored; echo precious > ignored/x",
            ),
        ] {
            let (_t, a, b) = clones();
            sh(&b, mine);
            let start = take(&b).await.unwrap();
            sh(
                &a,
                &format!("{theirs}; git add -f ignored; git commit -qm add"),
            );
            let s = take(&a).await.unwrap();
            fetch(&a, &b, &s);
            let err = restore(&b, "feat", &start, &s)
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("in the way"), "{theirs} / {mine}: {err}");
            assert!(sh(&b, "cat ignored ignored/x 2>/dev/null || true").contains("precious"));
            assert_eq!(take(&b).await.unwrap(), start);
        }
    }

    #[tokio::test]
    async fn an_ignored_directory_is_not_replaced_by_a_file() {
        // The directory-only pattern, and a name differing in case.
        for (pattern, dir) in [("cache/", "cache"), ("Cache/", "Cache")] {
            let (_t, a, b) = clones();
            sh(
                &b,
                &format!(
                    "echo {pattern} > .git/info/exclude; mkdir {dir}; echo precious > {dir}/item"
                ),
            );
            let start = take(&b).await.unwrap();
            sh(&a, "echo t > cache; git add -f cache; git commit -qm add");
            let s = take(&a).await.unwrap();
            fetch(&a, &b, &s);
            let err = restore(&b, "feat", &start, &s)
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("in the way"), "{err}");
            assert_eq!(sh(&b, &format!("cat {dir}/item")), "precious\n");
        }
    }

    #[tokio::test]
    async fn another_branch_at_the_same_commit_is_not_moved() {
        let (_t, a, b) = clones();
        let start = take(&b).await.unwrap();
        busy(&a);
        let s = take(&a).await.unwrap();
        fetch(&a, &b, &s);
        sh(&b, "git switch -qc mine");
        let before = state(&b);
        let err = restore(&b, "feat", &start, &s)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("refs/heads/mine"), "{err}");
        assert_eq!(state(&b), before);
    }

    #[tokio::test]
    async fn nothing_can_be_staged_during_a_restore() {
        let (_t, a, b) = clones();
        let start = take(&b).await.unwrap();
        busy(&a);
        let s = take(&a).await.unwrap();
        fetch(&a, &b, &s);
        let held = IndexLock::acquire(&b).await.unwrap();
        let add = Sync::new("git").args(["add", "f"]).current_dir(&b).output();
        assert!(!add.unwrap().status.success(), "git honours the lock");
        let err = restore(&b, "feat", &start, &s)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("another git command"), "{err}");
        drop(held);
        restore(&b, "feat", &start, &s).await.unwrap();
        assert_eq!(state(&a), state(&b));
        assert_eq!(sh(&b, "ls .git | grep -c 'lock\\|wsx' || true").trim(), "0");
    }

    #[tokio::test]
    async fn new_files_beside_ignored_ones_and_type_changes_are_fine() {
        let (_t, a, b) = clones();
        for d in [&a, &b] {
            sh(
                d,
                "mkdir -p dir; echo 1 > dir/one; git add dir; git commit -qm dir --date=@0",
            );
        }
        sh(&b, "mkdir ignored; echo precious > ignored/x");
        let start = take(&b).await.unwrap();
        sh(
            &a,
            "rm -r dir; echo now-a-file > dir; rm run; mkdir run; echo r > run/r; \
             mkdir ignored; echo k > ignored/keep; git add -f ignored/keep",
        );
        let s = take(&a).await.unwrap();
        fetch(&a, &b, &s);
        restore(&b, "feat", &start, &s).await.unwrap();
        assert_eq!(state(&a), state(&b));
        assert_eq!(
            sh(&b, "cat ignored/x dir run/r"),
            "precious\nnow-a-file\nr\n"
        );
    }

    #[tokio::test]
    async fn a_restore_cut_short_after_the_files_can_be_repeated() {
        let (_t, a, b) = clones();
        let start = take(&b).await.unwrap();
        busy(&a);
        let s = take(&a).await.unwrap();
        fetch(&a, &b, &s);
        {
            let (now, index) = take_with_index(&b).await.unwrap();
            git(
                &b,
                Some(&index),
                &["read-tree", "-u", "-m", &now.work, &s.work],
            )
            .await
            .unwrap();
        }
        restore(&b, "feat", &start, &s).await.unwrap();
        assert_eq!(state(&a), state(&b));
    }

    #[tokio::test]
    async fn states_a_snapshot_cannot_carry_are_refused() {
        for (setup, want) in [
            (
                "git init -q nested; cd nested; git commit -q --allow-empty -m n",
                "separate git repository",
            ),
            ("echo 'f filter=lfs' > .gitattributes", "Git LFS"),
            (
                "echo 'new filter=strip' > .git/info/attributes; echo x > new",
                "\"strip\"",
            ),
            (
                "git update-index --assume-unchanged f; echo unseen >> f",
                "assume-unchanged",
            ),
            (
                "git update-index --skip-worktree f; echo unseen >> f",
                "skip-worktree",
            ),
            ("git switch -q --detach", "not on a branch"),
            (
                "git update-index --add --cacheinfo 160000,$(git rev-parse HEAD),sub",
                "submodule",
            ),
            (
                "git switch -qc other; echo 1 > f; git commit -qam 1; git switch -q feat; \
                 echo 2 > f; git commit -qam 2; git merge other >/dev/null || true",
                "in progress",
            ),
        ] {
            let (_t, a, _b) = clones();
            sh(&a, setup);
            let err = take(&a).await.unwrap_err().to_string();
            assert!(err.contains(want), "{setup}: {err}");
        }
    }

    #[tokio::test]
    async fn untracked_files_over_the_cap_are_refused_but_ignored_ones_do_not_count() {
        let (_t, a, _b) = clones();
        sh(&a, "head -c 5000 /dev/zero > ignored");
        check_with_cap(&a, 1000).await.unwrap();
        sh(&a, "head -c 5000 /dev/zero > big");
        let err = check_with_cap(&a, 1000).await.unwrap_err().to_string();
        assert!(err.contains("untracked"), "{err}");
    }
}
