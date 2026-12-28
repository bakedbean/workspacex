use crate::data::progress::{SetupPhase, SharedProgress};
use crate::data::setup::{self, SetupLine, SetupResult};
use crate::data::store::{
    AgentInstanceId, NewWorkspace, Repo, SetupStatus, Store, Workspace, WorkspaceId, WorkspaceState,
};
use crate::error::{Error, Result};
use crate::git;
use crate::pty::session::AgentKind;
use crate::util::names;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct CreatedWorkspace {
    pub workspace: Workspace,
    pub setup_result: SetupResult,
    /// Where the setup log was actually written, when one was. `None` when the
    /// repo has no setup script, or when the log could not be opened at all —
    /// logging is best-effort and never fails a create, so a caller that wants
    /// to point at the log must be told whether there is one to point at.
    ///
    /// This is the path the log was *opened* under, not one recomputed from the
    /// workspace row afterwards: a rename racing a slow setup script moves the
    /// row's name out from under the file, and a recomputed path would name a
    /// file that does not exist.
    pub setup_log: Option<PathBuf>,
    /// The id of the queued starter prompt, when the create was given one.
    pub prompt_message_id: Option<i64>,
}

/// A message for the new workspace's primary agent, queued as the worktree
/// becomes ready so it can be delivered while setup still runs.
#[derive(Debug, Clone, Copy)]
pub struct StarterPrompt<'a> {
    pub body: &'a str,
    pub from: Option<AgentInstanceId>,
}

/// Insert the row, its primary agent and its tags in one IMMEDIATE
/// transaction, so a failure part-way leaves no half-made row and no reader
/// sees the row untagged.
fn insert_row(store: &Store, new: &NewWorkspace<'_>, tags: &[String]) -> Result<WorkspaceId> {
    let tx = rusqlite::Transaction::new_unchecked(
        store.conn(),
        rusqlite::TransactionBehavior::Immediate,
    )?;
    let id = store.insert_workspace(new)?;
    store.add_primary_agent(id, new.agent, crate::data::store::now_ms())?;
    for tag in tags {
        store.add_workspace_tag(id, tag)?;
    }
    tx.commit()?;
    Ok(id)
}

/// Mark `id` Ready and queue its starter prompt in one transaction. Not
/// earlier: until `create_worktree` returns, the directory may hold a partial
/// checkout with no session snapshot, and the drain would spawn into it.
/// On failure the row is marked Failed.
fn mark_ready(
    store: &Store,
    id: WorkspaceId,
    prompt: Option<StarterPrompt<'_>>,
) -> Result<Option<i64>> {
    let queued = (|| {
        let tx = rusqlite::Transaction::new_unchecked(
            store.conn(),
            rusqlite::TransactionBehavior::Immediate,
        )?;
        store.set_workspace_state(id, WorkspaceState::Ready)?;
        let msg = match prompt {
            Some(p) => {
                let target = store.primary_instance_id(id)?.ok_or_else(|| {
                    Error::UserInput("the new workspace has no primary agent".into())
                })?;
                Some(store.enqueue_message(id, target, p.from, p.body)?)
            }
            None => None,
        };
        tx.commit()?;
        Ok(msg)
    })();
    if queued.is_err() {
        let _ = store.set_workspace_state(id, WorkspaceState::Failed);
    }
    queued
}

/// Compose a workspace's git branch from its repo's branch prefix and the
/// workspace name: `<prefix>/<name>`, or just `<name>` when no prefix is set.
/// Shared by create, create_with_app, and rename so the shape never drifts.
fn compose_branch(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{}/{}", prefix.trim_end_matches('/'), name)
    }
}

/// Refuse a branch git will not create, before any row exists for it. The
/// name otherwise first meets git at `git worktree add`, after the row is
/// inserted, so a name like `wsx integration`, or one whose branch is already
/// taken in `repo` (say by an unmerged branch that archive kept), would leave
/// a `Failed` row behind with no worktree. The whole `<prefix>/<name>` branch
/// is checked, since that is what `git worktree add -b` is given.
///
/// Anything that fails after the insert still leaves its `Failed` row, as a
/// failed fetch does. `git worktree add -b` creates the branch before it
/// checks the target directory, so a later failure there can leave a branch
/// behind, and the row is what lets archive delete it.
async fn ensure_valid_branch(repo: &Path, branch: &str) -> Result<()> {
    if !git::is_valid_branch_name(branch).await? {
        return Err(Error::UserInput(format!(
            "'{branch}' is not a valid git branch name"
        )));
    }
    match git::conflicting_branch(repo, branch).await? {
        None => Ok(()),
        Some(existing) if existing == branch => Err(Error::UserInput(format!(
            "a branch named '{branch}' already exists"
        ))),
        Some(existing) => Err(Error::UserInput(format!(
            "'{branch}' clashes with the existing branch '{existing}'"
        ))),
    }
}

/// Check a typed name the way `create` will, so the new-workspace modal can
/// refuse it inline instead of closing on a create that is bound to fail.
pub async fn validate_name(store: &Store, repo: &Repo, name: &str) -> Result<()> {
    let prefix = crate::data::repo::resolve_branch_prefix(repo, store)?;
    validate_name_with_prefix(&repo.path, &prefix, name).await
}

/// [`validate_name`] with the branch prefix already resolved, for callers
/// that can't hold the `Store` across the git check (it isn't `Sync`).
pub async fn validate_name_with_prefix(repo_path: &Path, prefix: &str, name: &str) -> Result<()> {
    ensure_valid_branch(repo_path, &compose_branch(prefix, name)).await
}

/// Map a setup run's outcome to the persisted setup status.
pub(crate) fn setup_status_for(result: &SetupResult) -> SetupStatus {
    match result {
        SetupResult::Ok => SetupStatus::Ok,
        SetupResult::Skipped => SetupStatus::Skipped,
        SetupResult::Failed { .. } => SetupStatus::Failed,
    }
}

/// Create a new workspace: insert pending row, create worktree, mark
/// ready, run setup script, record setup status.
// Workspace creation genuinely needs all these inputs; a params struct would
// not improve clarity here.
#[allow(clippy::too_many_arguments)]
pub async fn create<F: FnMut(SetupLine) + Send>(
    store: &Store,
    repo: &Repo,
    name: Option<&str>,
    worktree_base: &Path,
    yolo: bool,
    shared: bool,
    agent: AgentKind,
    log_dir: &Path,
    prompt: Option<StarterPrompt<'_>>,
    start_point: Option<&str>,
    cancel: tokio_util::sync::CancellationToken,
    on_setup_line: F,
) -> Result<CreatedWorkspace> {
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }

    let name = match name {
        Some(s) if !s.trim().is_empty() => s.trim().to_string(),
        _ => names::generate(),
    };
    let prefix = crate::data::repo::resolve_branch_prefix(repo, store)?;
    let branch = compose_branch(&prefix, &name);
    ensure_valid_branch(&repo.path, &branch).await?;
    let worktree_path = worktree_base.join(&repo.name).join(&name);

    let repo_base = repo
        .base_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    // An explicit start point (a stacked layer's parent commit) replaces the
    // repo base and is a local commit, so there is nothing to fetch.
    let base = start_point.or(repo_base);

    // Insert the row BEFORE any slow I/O so the dashboard can show it the
    // instant creation starts — that immediacy is the whole point of
    // backgrounding. This reverses the original order, which fetched first
    // to avoid leaving an orphan row behind a failed fetch. With a Failed
    // state that the dashboard now badges, that "orphan" is a visible,
    // actionable row rather than a silent one.
    let id = insert_row(
        store,
        &NewWorkspace {
            repo_id: repo.id,
            name: &name,
            branch: &branch,
            worktree_path: &worktree_path,
            yolo,
            agent,
            shared,
        },
        &[],
    )?;

    let fetch_result = {
        let lock = crate::data::repo_lock::for_repo(repo.id);
        let _guard = lock.lock().await;
        if start_point.is_none() {
            git::fetch_for_base(&repo.path, base).await
        } else {
            Ok(())
        }
    };
    if let Err(e) = fetch_result {
        store.set_workspace_state(id, WorkspaceState::Failed)?;
        return Err(e);
    }
    if cancel.is_cancelled() {
        store.set_workspace_state(id, WorkspaceState::Failed)?;
        return Err(Error::Cancelled);
    }

    let worktree_result = {
        let lock = crate::data::repo_lock::for_repo(repo.id);
        let _guard = lock.lock().await;
        git::create_worktree(&repo.path, &branch, base, &worktree_path).await
    };
    if let Err(e) = worktree_result {
        store.set_workspace_state(id, WorkspaceState::Failed)?;
        return Err(e);
    }
    let prompt_message_id = mark_ready(store, id, prompt)?;

    if cancel.is_cancelled() {
        store.set_setup_status(id, SetupStatus::Cancelled)?;
        return Err(Error::Cancelled);
    }

    store.set_setup_status(id, SetupStatus::Running)?;
    let setup_result = run_setup_logged(
        repo.setup_script.as_deref(),
        &repo.path,
        &worktree_path,
        &repo.name,
        &name,
        log_dir,
        on_setup_line,
        cancel.clone(),
    )
    .await;
    let (setup_result, setup_log) = match setup_result {
        Ok(r) => r,
        Err(Error::Cancelled) => {
            store.set_setup_status(id, SetupStatus::Cancelled)?;
            return Err(Error::Cancelled);
        }
        Err(e) => {
            // A shell spawn/read/wait failure, not a cancellation. Without
            // this, the row is left recorded as `Running` forever (or until
            // some later TUI startup sweeps it), even though nothing is
            // actually running.
            store.set_setup_status(id, SetupStatus::Failed)?;
            return Err(e);
        }
    };
    let status = setup_status_for(&setup_result);
    store.set_setup_status(id, status)?;

    let ws = store
        .workspaces(repo.id)?
        .into_iter()
        .find(|w| w.id == id)
        .ok_or_else(|| Error::Store(rusqlite::Error::QueryReturnedNoRows))?;
    Ok(CreatedWorkspace {
        workspace: ws,
        setup_result,
        setup_log,
        prompt_message_id,
    })
}

/// Run the setup script while teeing each captured line to two consumers: the
/// caller's live sink (`on_line` — the creation modal's progress buffer in the
/// TUI, a no-op in the CLI) and a best-effort per-workspace log file under
/// `log_dir` (so a failed setup is inspectable after the modal closes, or after
/// a CLI create has already printed and exited). The log is opened only when a
/// setup script is present; all log I/O is best-effort and never affects the
/// returned result. Returns the same `Result<SetupResult>` as
/// `setup::run_setup`.
///
/// Both creation paths go through here: a setup failure is equally opaque
/// whichever one produced it, so neither may skip the log.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_setup_logged<F: FnMut(SetupLine) + Send>(
    script: Option<&str>,
    repo_root: &Path,
    worktree: &Path,
    repo_name: &str,
    ws_name: &str,
    log_dir: &Path,
    mut on_line: F,
    cancel: tokio_util::sync::CancellationToken,
) -> Result<(SetupResult, Option<PathBuf>)> {
    let mut log = match script {
        Some(s) if !s.trim().is_empty() => crate::data::setup_log::create(
            log_dir,
            repo_name,
            ws_name,
            worktree,
            crate::util::time::now_secs(),
        ),
        _ => None,
    };
    // Only claim a path once the file is actually open: `setup_log::create`
    // returns `None` for an unwritable log directory, and reporting a path in
    // that case would send a reader to a file that was never created.
    let log_path = log
        .is_some()
        .then(|| crate::data::setup_log::setup_log_path(log_dir, repo_name, ws_name));
    let log_ref = &mut log;
    let result = setup::run_setup(script, repo_root, worktree, cancel, |line| {
        // Both sinks keep the stream apart: the file writes stderr with a
        // `! ` prefix, and the live buffer marks it the same way, so the
        // viewer highlights a failing script's complaints while it is still
        // running and not only once the log has been written.
        if let Some(w) = log_ref.as_mut() {
            let _ = crate::data::setup_log::write_line(w, &line);
        }
        on_line(line);
    })
    .await?;
    if let Some(mut w) = log {
        let _ = crate::data::setup_log::write_footer(&mut w, &result);
    }
    Ok((result, log_path))
}

/// TUI-friendly variant of `create` that interleaves App lock acquisition
/// with the long-running async git/setup phases. Unlike `create`, this
/// function never holds the App lock across `.await` boundaries on git or
/// setup work, so the event loop can continue to tick and redraw.
///
/// Cancellation: same semantics as `create`. Pre-fetch and pre-insert
/// cancellation returns `Err(Cancelled)` cleanly. Cancellation during
/// setup marks the row `SetupStatus::Cancelled` and leaves the worktree
/// on disk.
///
/// `tags` must already be normalized (`data::tags::normalize_all`); they are
/// written alongside the row so it never appears untagged.
// Workspace creation genuinely needs all these inputs; a params struct would
// not improve clarity here.
#[allow(clippy::too_many_arguments)]
pub async fn create_with_app(
    app: crate::app::SharedApp,
    repo: Repo,
    name: Option<String>,
    tags: &[String],
    worktree_base: PathBuf,
    yolo: bool,
    shared: bool,
    agent: AgentKind,
    prompt: Option<StarterPrompt<'_>>,
    progress: SharedProgress,
    cancel: tokio_util::sync::CancellationToken,
) -> Result<CreatedWorkspace> {
    // --- Phase 1 (short, locked): compute names/paths, no I/O. ---
    // `log_dir` comes off the App rather than from `Dirs::discover()` at the
    // point of use, so a test App pointed at a temp directory does not write
    // setup logs into the developer's own `~/.local/state/wsx/logs`.
    let (final_name, branch, worktree_path, log_dir) = {
        let g = app.lock().await;
        let resolved_name = match name.as_deref() {
            Some(s) if !s.trim().is_empty() => s.trim().to_string(),
            _ => crate::util::names::generate(),
        };
        let prefix = crate::data::repo::resolve_branch_prefix(&repo, &g.store)?;
        let branch = compose_branch(&prefix, &resolved_name);
        let worktree_path = worktree_base.join(&repo.name).join(&resolved_name);
        (resolved_name, branch, worktree_path, g.log_dir.clone())
    };
    // Outside the lock, since it runs git, but still ahead of the Phase 2
    // insert: a branch git refuses must never get a row.
    ensure_valid_branch(&repo.path, &branch).await?;
    let base = repo
        .base_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }

    // --- Phase 2 (short, locked): insert the row before any slow I/O so the
    // dashboard can show it the instant creation starts, and register the
    // `in_flight` entry. ---
    let id = {
        let mut g = app.lock().await;
        let ws_id = insert_row(
            &g.store,
            &NewWorkspace {
                repo_id: repo.id,
                name: &final_name,
                branch: &branch,
                worktree_path: &worktree_path,
                yolo,
                agent,
                shared,
            },
            tags,
        )?;
        // Register in App's in_flight registry now that the workspace id
        // exists — this is what lets the dashboard show an in-flight badge
        // and what a later-opened SetupProgress viewer reads from.
        g.in_flight.insert(
            ws_id,
            crate::data::in_flight::InFlight::create(progress.clone(), cancel.clone()),
        );
        // Repopulate `App.workspaces` now, while the lock is held, so the new
        // row (and its Provisioning badge) appears on the dashboard immediately.
        // `App::refresh` is otherwise only triggered by `poll_external_changes`,
        // which watches `PRAGMA data_version` — and a self-write through this
        // same connection does not bump it, so nothing else would pick this up
        // until the operation finishes.
        let _ = g.refresh();
        ws_id
    };

    // From here on, `id` has a live `in_flight` entry. Every remaining exit
    // path — the fetch, a cancellation check, any Phase 4/5/6 error, and the
    // final success — must remove it exactly once. Run all of it as one block
    // whose `?` and early `return`s stay local, then remove the entry exactly
    // once, unconditionally, after it completes — regardless of which path
    // was taken or whether it succeeded.
    let result: Result<CreatedWorkspace> = async {
        // --- Phase 3 (unlocked, async): fetch base branch. A fetch failure
        // marks the row Failed rather than leaving it Pending forever, since
        // the row is now visible on the dashboard from before the fetch ran. ---
        if let Ok(mut p) = progress.lock() {
            p.set_phase(SetupPhase::Fetching);
        }
        let fetch_result = {
            let lock = crate::data::repo_lock::for_repo(repo.id);
            let _guard = lock.lock().await;
            crate::git::fetch_for_base(&repo.path, base).await
        };
        if let Err(e) = fetch_result {
            let g = app.lock().await;
            g.store.set_workspace_state(id, WorkspaceState::Failed)?;
            return Err(e);
        }

        if cancel.is_cancelled() {
            let g = app.lock().await;
            g.store.set_workspace_state(id, WorkspaceState::Failed)?;
            return Err(Error::Cancelled);
        }

        // --- Phase 4 (unlocked, async): create worktree. ---
        if let Ok(mut p) = progress.lock() {
            p.set_phase(SetupPhase::CreatingWorktree);
        }
        let worktree_result = {
            let lock = crate::data::repo_lock::for_repo(repo.id);
            let _guard = lock.lock().await;
            crate::git::create_worktree(&repo.path, &branch, base, &worktree_path).await
        };
        if let Err(e) = worktree_result {
            let g = app.lock().await;
            g.store.set_workspace_state(id, WorkspaceState::Failed)?;
            return Err(e);
        }
        let prompt_message_id = {
            let mut g = app.lock().await;
            let msg = mark_ready(&g.store, id, prompt)?;
            // An in-process write doesn't bump data_version, so wake the drain.
            if msg.is_some() {
                g.next_mail_drain_ms = Some(crate::util::time::now_ms_u64());
            }
            msg
        };

        if cancel.is_cancelled() {
            let g = app.lock().await;
            g.store.set_setup_status(id, SetupStatus::Cancelled)?;
            return Err(Error::Cancelled);
        }

        // --- Phase 5 (unlocked, async): run setup script. ---
        if let Ok(mut p) = progress.lock() {
            p.set_phase(SetupPhase::RunningSetup);
        }
        {
            let g = app.lock().await;
            g.store.set_setup_status(id, SetupStatus::Running)?;
        }
        let setup_result = run_setup_logged(
            repo.setup_script.as_deref(),
            &repo.path,
            &worktree_path,
            &repo.name,
            &final_name,
            &log_dir,
            |line| {
                if let Ok(mut p) = progress.lock() {
                    match &line {
                        SetupLine::Stdout(s) => p.push_line(s),
                        SetupLine::Stderr(s) => p.push_stderr_line(s),
                    }
                }
            },
            cancel.clone(),
        )
        .await;
        let (setup_result, setup_log) = match setup_result {
            Ok(r) => r,
            Err(Error::Cancelled) => {
                let g = app.lock().await;
                g.store.set_setup_status(id, SetupStatus::Cancelled)?;
                return Err(Error::Cancelled);
            }
            Err(e) => {
                // A shell spawn/read/wait failure, not a cancellation.
                // Without this, the row is left recorded as `Running`
                // forever (or until some later TUI startup sweeps it), even
                // though nothing is actually running.
                let g = app.lock().await;
                g.store.set_setup_status(id, SetupStatus::Failed)?;
                return Err(e);
            }
        };
        let status = setup_status_for(&setup_result);

        // --- Phase 6 (short, locked): finalize. ---
        let ws = {
            let g = app.lock().await;
            g.store.set_setup_status(id, status)?;
            g.store
                .workspaces(repo.id)?
                .into_iter()
                .find(|w| w.id == id)
                .ok_or_else(|| Error::Store(rusqlite::Error::QueryReturnedNoRows))?
        };
        Ok(CreatedWorkspace {
            workspace: ws,
            setup_result,
            setup_log,
            prompt_message_id,
        })
    }
    .await;

    {
        let mut g = app.lock().await;
        g.in_flight.remove(&id);
    }
    result
}

#[derive(Debug, Clone, Default)]
pub struct ArchiveOpts {
    pub keep_worktree: bool,
    pub force_branch_delete: bool,
}

/// Kill the tmux sessions backing a workspace's agent instances, keyed off the
/// stored `session_ref` rather than the `shared` flag. Any instance with a
/// `session_ref` is killed; instances without one never spawned in tmux and
/// are skipped. The `shared` flag is deliberately NOT consulted: a workspace
/// that was unshared via the CLI (which flag-flips without restarting sessions)
/// keeps a live tmux agent, and gating on `shared` here would leak it on
/// archive. Best-effort: a dead server or already-killed session must not block
/// archiving.
pub(crate) fn kill_tmux_sessions_for(store: &Store, ws: &Workspace) {
    if let Ok(instances) = store.workspace_agents(ws.id) {
        for inst in instances {
            if let Some(name) = &inst.session_ref {
                crate::pty::tmux::kill_session(name);
            }
        }
    }
}

/// What `archive` did.
#[derive(Debug)]
pub struct Archived {
    pub script: SetupResult,
    /// The host of a synced workspace that was active here, which has it now.
    pub sent_back_to: Option<String>,
}

pub async fn archive<F: FnMut(SetupLine) + Send>(
    store: &Store,
    dirs: &crate::config::Dirs,
    repo: &Repo,
    ws: &Workspace,
    opts: ArchiveOpts,
    on_archive_line: F,
) -> Result<Archived> {
    let stop = async || crate::sync::handover::stop_other_agents(store, ws).await;
    let synced = crate::sync::archive::begin(store, dirs, ws, &stop).await?;
    match tear_down(store, repo, ws, opts, on_archive_line).await {
        Ok(script) => {
            synced.forget_sync(store);
            synced.remove_files(&repo.path).await;
            Ok(Archived {
                script,
                sent_back_to: synced.sent_back_to,
            })
        }
        Err(e) => {
            synced.undo(store);
            Err(e)
        }
    }
}

async fn tear_down<F: FnMut(SetupLine) + Send>(
    store: &Store,
    repo: &Repo,
    ws: &Workspace,
    opts: ArchiveOpts,
    on_archive_line: F,
) -> Result<SetupResult> {
    // Kill any live tmux agent FIRST, before the archive script or worktree
    // removal run — a detached agent still writing to the worktree would
    // otherwise dirty it mid-archive.
    kill_tmux_sessions_for(store, ws);
    // Then stop the tracked processes (dev servers, watchers — whatever the
    // processes modal lists) so nothing keeps running against a worktree
    // that is about to be deleted. TERM first, KILL after a grace period.
    // `--keep-worktree` keeps the checkout for continued use, so whatever
    // runs in it is left alone too. Best-effort: failures are logged by
    // the helper and never block the archive.
    if !opts.keep_worktree && ws.worktree_path.exists() {
        crate::activity::proc::kill_tracked_processes(ws.id, &ws.worktree_path).await;
    }
    // A fetch or checkout failure can now deliberately leave a row whose
    // worktree never existed on disk. `run_script` sets `.current_dir` to
    // the worktree, so running the archive script against a nonexistent
    // directory would fail the spawn and strand the row forever. Skip the
    // script and fall through to branch deletion / row removal so the row
    // can always be cleaned up.
    let archive_result = if ws.worktree_path.exists() {
        setup::run_archive(
            repo.archive_script.as_deref(),
            &repo.path,
            &ws.worktree_path,
            tokio_util::sync::CancellationToken::new(),
            on_archive_line,
        )
        .await?
    } else {
        SetupResult::Skipped
    };
    if !opts.keep_worktree && ws.worktree_path.exists() {
        let lock = crate::data::repo_lock::for_repo(repo.id);
        let _guard = lock.lock().await;
        git::remove_worktree(&repo.path, &ws.worktree_path).await?;
    }
    let _ = git::branch_delete(&repo.path, &ws.branch, opts.force_branch_delete).await;
    store.delete_workspace(ws.id)?;
    if crate::agent::mcp::enabled(store)
        && let Err(e) = crate::agent::mcp::remove_worktree_entry(&ws.worktree_path)
    {
        tracing::warn!(error = %e, "failed to remove worktree entry from ~/.claude.json");
    }
    Ok(archive_result)
}

/// Record archive progress for the row badge and the progress viewer.
/// Replaces the old modal-step mutation: with the archive backgrounded,
/// there is no modal to advance.
pub(crate) async fn note_archive_step(
    app: &crate::app::SharedApp,
    ws_id: WorkspaceId,
    label: &str,
) {
    let g = app.lock().await;
    if let Some(f) = g.in_flight.get(&ws_id)
        && let Ok(mut p) = f.progress.lock()
    {
        p.push_line(label);
    }
}

/// TUI-friendly variant of `archive` that interleaves App lock acquisition
/// with the long-running async git/script phases. Unlike `archive`, this
/// function never holds the App lock across `.await` boundaries on the
/// archive script or `git worktree remove`, so the event loop can continue
/// to tick and redraw.
pub async fn archive_with_app(
    app: crate::app::SharedApp,
    repo: Repo,
    ws: Workspace,
    opts: ArchiveOpts,
) -> Result<SetupResult> {
    let synced = crate::app::sync::begin_archive(&app, &ws).await?;
    let repo_path = repo.path.clone();
    let result = tear_down_with_app(app.clone(), repo, ws, opts).await;
    match &result {
        Ok(_) => {
            synced.forget_sync(&app.lock().await.store);
            synced.remove_files(&repo_path).await;
        }
        Err(_) => synced.undo(&app.lock().await.store),
    }
    result
}

async fn tear_down_with_app(
    app: crate::app::SharedApp,
    repo: Repo,
    ws: Workspace,
    opts: ArchiveOpts,
) -> Result<SetupResult> {
    // --- Phase 0 (short, locked): kill any live tmux agent BEFORE anything
    //     else runs, so a detached agent can't dirty the worktree while the
    //     archive script / worktree removal proceed. ---
    {
        let g = app.lock().await;
        kill_tmux_sessions_for(&g.store, &ws);
    }

    // --- Phase 0b (unlocked, async): stop the tracked processes — the ones
    //     the processes modal lists — so a dev server or watcher isn't left
    //     running against a deleted worktree. TERM, grace, then KILL. ---
    //     Skipped with `keep_worktree`, same as the CLI path. Best-effort:
    //     a process we couldn't signal is reported on the badge and the
    //     archive carries on. ---
    if !opts.keep_worktree && ws.worktree_path.exists() {
        note_archive_step(&app, ws.id, "stopping processes").await;
        let teardown =
            crate::activity::proc::kill_tracked_processes(ws.id, &ws.worktree_path).await;
        let n = teardown.tracked.len();
        if n > 0 {
            let plural = if n == 1 { "" } else { "es" };
            note_archive_step(&app, ws.id, &format!("stopped {n} process{plural}")).await;
        }
        for (pid, err) in &teardown.report.failed {
            note_archive_step(&app, ws.id, &format!("could not stop pid {pid}: {err}")).await;
        }
    }

    // --- Phase 1 (unlocked, async): run the archive script if any. Skipped
    // when the worktree never made it to disk (e.g. a fetch/checkout
    // failure left a row with no worktree) — `run_script` sets
    // `.current_dir` to the worktree, so spawning against a nonexistent
    // directory would fail and strand the row forever. ---
    let archive_result = if ws.worktree_path.exists() {
        setup::run_archive(
            repo.archive_script.as_deref(),
            &repo.path,
            &ws.worktree_path,
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await?
    } else {
        SetupResult::Skipped
    };

    note_archive_step(&app, ws.id, "removing worktree").await;

    // --- Phase 2 (unlocked, async): remove the worktree from disk. ---
    if !opts.keep_worktree && ws.worktree_path.exists() {
        let lock = crate::data::repo_lock::for_repo(repo.id);
        let _guard = lock.lock().await;
        git::remove_worktree(&repo.path, &ws.worktree_path).await?;
    }

    note_archive_step(&app, ws.id, "deleting branch").await;

    // --- Phase 3 (unlocked, async): delete the branch. Failures here
    //     are non-fatal and intentionally swallowed, matching `archive`. ---
    let _ = git::branch_delete(&repo.path, &ws.branch, opts.force_branch_delete).await;

    note_archive_step(&app, ws.id, "cleaning up").await;

    // --- Phase 4 (short, locked): delete the store row + clean up MCP. ---
    {
        let g = app.lock().await;
        g.store.delete_workspace(ws.id)?;
        if crate::agent::mcp::enabled(&g.store)
            && let Err(e) = crate::agent::mcp::remove_worktree_entry(&ws.worktree_path)
        {
            tracing::warn!(error = %e, "failed to remove worktree entry from ~/.claude.json");
        }
    }

    Ok(archive_result)
}

/// Untracked worktrees discovered on disk that the store doesn't know about.
pub async fn discover_untracked(repo: &Repo, store: &Store) -> Result<Vec<git::WorktreeInfo>> {
    let live = git::list_worktrees(&repo.path).await?;
    let tracked: std::collections::HashSet<PathBuf> = store
        .workspaces(repo.id)?
        .into_iter()
        .map(|w| w.worktree_path)
        .collect();
    Ok(live
        .into_iter()
        .filter(|w| w.path != repo.path) // exclude main worktree
        .filter(|w| !tracked.contains(&w.path))
        .collect())
}

/// Import an existing worktree into the registry.
pub fn import_existing(
    store: &Store,
    repo: &Repo,
    info: &git::WorktreeInfo,
    name: &str,
) -> Result<WorkspaceId> {
    let branch = info.branch.clone().unwrap_or_else(|| "(detached)".into());
    let agent = AgentKind::Claude;
    let id = store.insert_workspace(&NewWorkspace {
        repo_id: repo.id,
        name,
        branch: &branch,
        worktree_path: &info.path,
        yolo: false,
        agent,
        shared: false,
    })?;
    store.add_primary_agent(id, agent, crate::data::store::now_ms())?;
    store.set_workspace_state(id, WorkspaceState::Ready)?;
    store.set_setup_status(id, SetupStatus::Skipped)?;
    Ok(id)
}

/// Slugify a free-text prompt into a kebab-case workspace name.
/// Returns None if the result is too short to be useful.
pub fn slugify_prompt(text: &str) -> Option<String> {
    let cleaned: String = text
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let words: Vec<&str> = cleaned.split('-').filter(|s| !s.is_empty()).collect();
    if words.is_empty() {
        return None;
    }

    // Drop stopwords from the front so "fix the bug" -> "fix-bug" not "fix-the".
    const STOP: &[&str] = &[
        "the", "a", "an", "to", "for", "of", "and", "or", "is", "in", "on",
    ];
    let picked: Vec<&&str> = words.iter().filter(|w| !STOP.contains(w)).take(5).collect();
    if picked.is_empty() {
        return None;
    }

    let mut slug = picked.iter().map(|s| **s).collect::<Vec<&str>>().join("-");
    if slug.len() > 32 {
        slug.truncate(32);
        slug = slug.trim_end_matches('-').to_string();
    }
    if slug.len() < 6 { None } else { Some(slug) }
}

/// Normalize user-typed text into a kebab-case slug: lowercase, map
/// anything that is not an ASCII letter or digit to '-' (non-ASCII
/// letters and digits are treated as separators too), collapse dash
/// runs, trim edge dashes. Unlike `slugify_prompt` this never drops
/// words and has no minimum length — the user typed exactly the slug
/// they want. Returns `None` when no ASCII alphanumerics remain.
pub fn normalize_slug(text: &str) -> Option<String> {
    let cleaned: String = text
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let words: Vec<&str> = cleaned.split('-').filter(|s| !s.is_empty()).collect();
    if words.is_empty() {
        None
    } else {
        Some(words.join("-"))
    }
}

/// Rename a workspace's name AND its git branch. Idempotent.
/// Caller is responsible for refreshing App state after.
///
/// `log_dir` is taken as a parameter rather than read from
/// `Dirs::discover()` here: the setup log moves with the workspace, and a
/// function that resolves the real user's state directory internally turns
/// every `rename` test into one that mutates `~/.local/state/wsx/logs`.
/// Callers pass `Dirs::discover().log_dir()`; tests pass a temp dir.
pub async fn rename(
    store: &Store,
    repo: &Repo,
    ws: &Workspace,
    new_name: &str,
    log_dir: &Path,
) -> Result<()> {
    if new_name == ws.name {
        return Ok(());
    }
    let prefix = crate::data::repo::resolve_branch_prefix(repo, store)?;
    let new_branch = compose_branch(&prefix, new_name);
    // Branch rename first — if it fails (e.g. name collision), DB stays intact.
    git::rename_branch(&repo.path, &ws.branch, &new_branch).await?;
    store.rename_workspace(ws.id, new_name)?;
    store.set_workspace_branch(ws.id, &new_branch)?;
    // The setup log is addressed by workspace name, so it has to follow the
    // rename or the log viewer loses it. Best-effort and last: a log that
    // cannot be moved is not worth failing an otherwise complete rename over.
    crate::data::setup_log::rename(log_dir, &repo.name, &ws.name, new_name);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn init_git_repo() -> TempDir {
        let dir = TempDir::new().unwrap();
        let r = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .current_dir(dir.path())
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        r(&["init", "-q", "-b", "main"]);
        r(&["config", "user.email", "t@e"]);
        r(&["config", "user.name", "t"]);
        r(&["commit", "--allow-empty", "-q", "-m", "init"]);
        dir
    }

    #[tokio::test]
    async fn fetch_failure_leaves_a_failed_row_not_no_row() {
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        // A remote that resolves by name but cannot be fetched from, so
        // `fetch_for_base` gets past its remote-name check and then fails.
        assert!(
            std::process::Command::new("git")
                .current_dir(repo_dir.path())
                .args(["remote", "add", "origin", "/nonexistent/bare.git"])
                .status()
                .unwrap()
                .success()
        );
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        store.set_repo_base_branch(id, Some("origin/main")).unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();

        let log_dir_tmp = tempfile::TempDir::new().unwrap();
        let err = create(
            &store,
            &repo,
            Some("alpha"),
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            None,
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await;
        assert!(err.is_err(), "fetch against a bogus remote must fail");

        let rows = store.workspaces(repo.id).unwrap();
        assert_eq!(
            rows.len(),
            1,
            "the row must survive so the failure is visible"
        );
        assert_eq!(rows[0].name, "alpha");
        assert_eq!(rows[0].state, WorkspaceState::Failed);
    }

    /// The failed-fetch row above is deliberate, but a name git refuses is
    /// known to fail before any I/O, so it must be refused before a row
    /// exists. Otherwise it leaves a `Failed` row with no worktree behind.
    #[tokio::test]
    async fn create_refuses_an_invalid_branch_name_before_inserting_a_row() {
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();

        let log_dir_tmp = tempfile::TempDir::new().unwrap();
        let err = create(
            &store,
            &repo,
            Some("wsx integration"),
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            None,
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap_err();
        match err {
            Error::UserInput(msg) => {
                assert_eq!(msg, "'wsx/wsx integration' is not a valid git branch name")
            }
            other => panic!("expected UserInput, got {other:?}"),
        }
        assert!(
            store.workspaces(repo.id).unwrap().is_empty(),
            "an invalid name must not leave a row behind"
        );
        assert!(!base.path().join("demo").join("wsx integration").exists());
    }

    /// Archive keeps an unmerged branch, so re-creating the same name used to
    /// pass every check and then fail in `git worktree add -b`, after the row
    /// was in. A branch whose path overlaps an existing one fails the same
    /// way. Both must be refused before a row exists.
    #[tokio::test]
    async fn create_refuses_a_branch_that_already_exists_before_inserting_a_row() {
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();
        let log_dir_tmp = tempfile::TempDir::new().unwrap();
        let try_create = |name: &'static str| {
            create(
                &store,
                &repo,
                Some(name),
                base.path(),
                false,
                false,
                crate::pty::session::AgentKind::Claude,
                log_dir_tmp.path(),
                None,
                None,
                tokio_util::sync::CancellationToken::new(),
                |_| {},
            )
        };

        // An unmerged `fix-login` that archive keeps.
        let created = try_create("fix-login").await.unwrap();
        assert!(
            std::process::Command::new("git")
                .current_dir(&created.workspace.worktree_path)
                .args(["commit", "--allow-empty", "-q", "-m", "wip"])
                .status()
                .unwrap()
                .success()
        );
        archive(
            &store,
            &crate::config::Dirs::for_test("/nonexistent"),
            &repo,
            &created.workspace,
            ArchiveOpts::default(),
            |_| {},
        )
        .await
        .unwrap();
        assert!(store.workspaces(repo.id).unwrap().is_empty());

        let messages = [
            ("fix-login", "a branch named 'wsx/fix-login' already exists"),
            (
                "fix-login/more",
                "'wsx/fix-login/more' clashes with the existing branch 'wsx/fix-login'",
            ),
        ];
        for (name, expected) in messages {
            match try_create(name).await.unwrap_err() {
                Error::UserInput(msg) => assert_eq!(msg, expected),
                other => panic!("{name}: expected UserInput, got {other:?}"),
            }
            assert!(
                store.workspaces(repo.id).unwrap().is_empty(),
                "{name}: no row may be left behind"
            );
        }
    }

    #[tokio::test]
    async fn create_makes_worktree_and_inserts_row() {
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();

        let log_dir_tmp = tempfile::TempDir::new().unwrap();
        let created = create(
            &store,
            &repo,
            Some("alpha"),
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            None,
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(created.workspace.name, "alpha");
        assert_eq!(created.workspace.branch, "wsx/alpha");
        assert_eq!(created.workspace.state, WorkspaceState::Ready);
        assert_eq!(created.workspace.setup_status, SetupStatus::Skipped);
        assert!(!created.workspace.yolo);
        assert!(created.workspace.worktree_path.join(".git").exists());
    }

    #[tokio::test]
    async fn create_with_start_point_branches_from_it() {
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(repo_dir.path())
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success());
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        git(&["commit", "--allow-empty", "-q", "-m", "c1"]);
        let c1 = git(&["rev-parse", "HEAD"]);
        git(&["commit", "--allow-empty", "-q", "-m", "c2"]);
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        // No such remote: a fetch would fail, so success proves it was skipped.
        store.set_repo_base_branch(id, Some("origin/main")).unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();

        let log_dir_tmp = tempfile::TempDir::new().unwrap();
        let created = create(
            &store,
            &repo,
            Some("alpha"),
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            Some(&c1),
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
        let head = std::process::Command::new("git")
            .current_dir(&created.workspace.worktree_path)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8(head.stdout).unwrap().trim(), c1);
    }

    #[tokio::test]
    async fn create_with_yolo_sets_flag() {
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();

        let log_dir_tmp = tempfile::TempDir::new().unwrap();
        let created = create(
            &store,
            &repo,
            Some("wild"),
            base.path(),
            true,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            None,
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
        assert!(created.workspace.yolo);
    }

    #[tokio::test]
    async fn create_generates_name_when_none_given() {
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "")
            .await
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();
        let log_dir_tmp = tempfile::TempDir::new().unwrap();
        let created = create(
            &store,
            &repo,
            None,
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            None,
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
        assert!(created.workspace.name.contains('-'));
    }

    #[tokio::test]
    async fn create_records_setup_failure_but_keeps_workspace_ready() {
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "")
            .await
            .unwrap();
        store.set_repo_setup_script(id, Some("exit 1")).unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();
        let log_dir_tmp = tempfile::TempDir::new().unwrap();
        let created = create(
            &store,
            &repo,
            Some("a"),
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            None,
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(created.workspace.state, WorkspaceState::Ready);
        assert_eq!(created.workspace.setup_status, SetupStatus::Failed);
    }

    #[tokio::test]
    async fn archive_removes_row_and_worktree() {
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "")
            .await
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();
        let log_dir_tmp = tempfile::TempDir::new().unwrap();
        let created = create(
            &store,
            &repo,
            Some("doomed"),
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            None,
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
        archive(
            &store,
            &crate::config::Dirs::for_test("/nonexistent"),
            &repo,
            &created.workspace,
            ArchiveOpts {
                force_branch_delete: true,
                ..Default::default()
            },
            |_| {},
        )
        .await
        .unwrap();
        assert!(store.workspaces(repo.id).unwrap().is_empty());
        assert!(!created.workspace.worktree_path.exists());
    }

    /// A tracked-process stand-in for the archive tests: a python child
    /// whose cwd is the worktree, listening on a TCP socket so it
    /// survives the ancestor denylist even when the test itself runs
    /// under a wsx-hosted `claude`. Reaped on a thread so liveness
    /// probes see it exit promptly; SIGKILLed on drop so a failed
    /// assertion can't leak it for its 60s lifetime.
    struct TrackedListener {
        pid: i32,
        waiter: Option<std::thread::JoinHandle<std::process::ExitStatus>>,
    }

    impl TrackedListener {
        /// `None` when the environment can't run the test at all (no
        /// lsof, no python3) — the caller prints a skip and returns.
        async fn spawn(ws: &Workspace) -> Option<Self> {
            if std::process::Command::new("lsof")
                .arg("-v")
                .output()
                .is_err()
            {
                eprintln!("skipping: lsof not installed");
                return None;
            }
            let Ok(mut child) = std::process::Command::new("python3")
                .args([
                    "-c",
                    "import socket,time\ns=socket.socket()\ns.bind(('127.0.0.1',0))\ns.listen()\ntime.sleep(60)",
                ])
                .current_dir(&ws.worktree_path)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            else {
                eprintln!("skipping: python3 not installed");
                return None;
            };
            let pid = child.id() as i32;
            let waiter = std::thread::spawn(move || child.wait().unwrap());
            let me = Self {
                pid,
                waiter: Some(waiter),
            };
            // Wait until the scanner buckets the listener under this
            // worktree, so the archive's own scan is guaranteed to see it.
            for _ in 0..50 {
                let procs = crate::activity::proc::scan().await;
                let buckets = crate::activity::proc::bucket_by_worktree(
                    &procs,
                    &[(ws.id, ws.worktree_path.as_path())],
                );
                if buckets
                    .get(&ws.id)
                    .is_some_and(|v| v.iter().any(|p| p.pid == pid))
                {
                    return Some(me);
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            panic!("scan never bucketed the listener under the worktree");
        }

        fn alive(&self) -> bool {
            crate::activity::proc::pid_alive(self.pid)
        }

        fn status(mut self) -> std::process::ExitStatus {
            self.waiter.take().unwrap().join().unwrap()
        }
    }

    impl Drop for TrackedListener {
        fn drop(&mut self) {
            if self.waiter.is_some() {
                // SAFETY: plain signal send to a pid this test spawned.
                unsafe {
                    libc::kill(self.pid, libc::SIGKILL);
                }
            }
        }
    }

    /// Shared setup: a repo, a workspace named "doomed", and its worktree
    /// on disk.
    async fn repo_with_doomed_workspace() -> (Store, TempDir, TempDir, Repo, Workspace) {
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "")
            .await
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();
        let log_dir_tmp = tempfile::TempDir::new().unwrap();
        let created = create(
            &store,
            &repo,
            Some("doomed"),
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            None,
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
        (store, repo_dir, base, repo, created.workspace)
    }

    /// Archive must stop the workspace's tracked processes (the ones the
    /// processes modal lists) before tearing the worktree out from under
    /// them.
    #[tokio::test]
    async fn archive_terminates_tracked_processes() {
        use std::os::unix::process::ExitStatusExt;
        let (store, _repo_dir, _base, repo, ws) = repo_with_doomed_workspace().await;
        let Some(listener) = TrackedListener::spawn(&ws).await else {
            return;
        };
        archive(
            &store,
            &crate::config::Dirs::for_test("/nonexistent"),
            &repo,
            &ws,
            ArchiveOpts {
                force_branch_delete: true,
                ..Default::default()
            },
            |_| {},
        )
        .await
        .unwrap();
        assert!(
            !listener.alive(),
            "tracked process still alive after archive"
        );
        assert_eq!(listener.status().signal(), Some(libc::SIGTERM));
        assert!(!ws.worktree_path.exists());
    }

    /// `--keep-worktree` means the user intends to keep using the
    /// checkout, so whatever is running in it is theirs to keep too.
    #[tokio::test]
    async fn archive_with_keep_worktree_leaves_tracked_processes_alone() {
        let (store, _repo_dir, _base, repo, ws) = repo_with_doomed_workspace().await;
        let Some(listener) = TrackedListener::spawn(&ws).await else {
            return;
        };
        archive(
            &store,
            &crate::config::Dirs::for_test("/nonexistent"),
            &repo,
            &ws,
            ArchiveOpts {
                keep_worktree: true,
                force_branch_delete: true,
            },
            |_| {},
        )
        .await
        .unwrap();
        assert!(
            listener.alive(),
            "--keep-worktree must not stop the worktree's processes"
        );
        assert!(ws.worktree_path.exists());
        assert!(store.workspaces(repo.id).unwrap().is_empty());
    }

    /// The dashboard path goes through the same teardown as the CLI.
    #[tokio::test]
    async fn archive_with_app_terminates_tracked_processes() {
        use std::os::unix::process::ExitStatusExt;
        use std::sync::Arc;
        use tokio::sync::Mutex;
        let (store, _repo_dir, base, repo, ws) = repo_with_doomed_workspace().await;
        let Some(listener) = TrackedListener::spawn(&ws).await else {
            return;
        };
        let progress = crate::data::progress::SetupProgress::shared();
        let app = crate::app::App::new(store, base.path().to_path_buf()).unwrap();
        let shared = Arc::new(Mutex::new(app));
        {
            let mut g = shared.lock().await;
            g.in_flight.insert(
                ws.id,
                crate::data::in_flight::InFlight::archive(
                    progress.clone(),
                    tokio_util::sync::CancellationToken::new(),
                ),
            );
        }
        archive_with_app(
            shared.clone(),
            repo.clone(),
            ws.clone(),
            ArchiveOpts {
                force_branch_delete: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(
            !listener.alive(),
            "tracked process still alive after archive_with_app"
        );
        assert_eq!(listener.status().signal(), Some(libc::SIGTERM));
        let recent = progress.lock().unwrap().recent(10);
        assert!(
            recent.iter().any(|l| l.contains("stopped 1 process")),
            "progress should name the count: {recent:?}"
        );
    }

    /// Regression: a workspace whose directory exists on disk but is no longer
    /// a registered git worktree (half-created or manually-deleted worktree)
    /// must still archive cleanly. Previously `git worktree remove` errored
    /// with "is not a working tree", aborting archival before the store row was
    /// deleted, so the workspace could never be removed.
    #[tokio::test]
    async fn archive_removes_orphaned_worktree_dir() {
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "")
            .await
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();
        let log_dir_tmp = tempfile::TempDir::new().unwrap();
        let created = create(
            &store,
            &repo,
            Some("doomed"),
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            None,
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
        let wt = created.workspace.worktree_path.clone();

        // Corrupt into the orphaned state: deregister the worktree from git and
        // wipe the dir, then recreate a bare directory at the same path.
        git::remove_worktree(repo_dir.path(), &wt).await.unwrap();
        std::fs::create_dir_all(wt.join("portal")).unwrap();
        assert!(wt.exists());

        archive(
            &store,
            &crate::config::Dirs::for_test("/nonexistent"),
            &repo,
            &created.workspace,
            ArchiveOpts {
                force_branch_delete: true,
                ..Default::default()
            },
            |_| {},
        )
        .await
        .unwrap();
        assert!(store.workspaces(repo.id).unwrap().is_empty());
        assert!(!wt.exists());
    }

    #[test]
    fn slugify_basic() {
        assert_eq!(
            slugify_prompt("fix the login form validation bug"),
            Some("fix-login-form-validation-bug".into())
        );
        assert_eq!(slugify_prompt("hi"), None);
        assert_eq!(slugify_prompt("..."), None);
        assert_eq!(
            slugify_prompt("Fix Issue #123!!"),
            Some("fix-issue-123".into())
        );
    }

    #[test]
    fn normalize_slug_cases() {
        // Exact slugs pass through untouched.
        assert_eq!(normalize_slug("wip-ci"), Some("wip-ci".into()));
        // Lowercasing + punctuation → dashes.
        assert_eq!(normalize_slug("Fix Login!!"), Some("fix-login".into()));
        // Dash runs collapse, edges trim.
        assert_eq!(normalize_slug("--a--b--"), Some("a-b".into()));
        // No stopword dropping, no length floor (contrast slugify_prompt).
        assert_eq!(normalize_slug("the"), Some("the".into()));
        assert_eq!(normalize_slug("x"), Some("x".into()));
        // Nothing alphanumeric → None.
        assert_eq!(normalize_slug("..."), None);
        assert_eq!(normalize_slug(""), None);
    }

    #[tokio::test]
    async fn rename_updates_name_and_branch() {
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();
        let log_dir_tmp = tempfile::TempDir::new().unwrap();
        let created = create(
            &store,
            &repo,
            Some("alpha"),
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            None,
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();

        // A temp log dir, never the real one: this test renames repo `demo`'s
        // workspace `alpha`, and against `Dirs::discover()` that would move
        // the developer's own `~/.local/state/wsx/logs/setup-demo-alpha.log`.
        let logs = TempDir::new().unwrap();
        rename(&store, &repo, &created.workspace, "fix-bug", logs.path())
            .await
            .unwrap();

        let refreshed = store.workspaces(repo.id).unwrap();
        let ws = refreshed
            .iter()
            .find(|w| w.id == created.workspace.id)
            .unwrap();
        assert_eq!(ws.name, "fix-bug");
        assert_eq!(ws.branch, "wsx/fix-bug");

        // Confirm the git branch was actually renamed.
        let branches = std::process::Command::new("git")
            .current_dir(&repo.path)
            .args(["branch", "--list", "--format=%(refname:short)"])
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&branches.stdout);
        assert!(
            out.lines().any(|b| b == "wsx/fix-bug"),
            "expected wsx/fix-bug branch, got: {out}"
        );
        assert!(!out.lines().any(|b| b == "wsx/alpha"));
    }

    #[tokio::test]
    async fn discover_finds_untracked_worktree() {
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "")
            .await
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();
        let wt = base.path().join("orphan");
        git::create_worktree(&repo.path, "orphan", None, &wt)
            .await
            .unwrap();
        let found = discover_untracked(&repo, &store).await.unwrap();
        // git worktree list reports canonical paths; macOS resolves $TMPDIR
        // through a /private symlink, so compare canonicalized.
        let wt_canon = std::fs::canonicalize(&wt).unwrap();
        assert!(found.iter().any(|w| {
            std::fs::canonicalize(&w.path)
                .map(|p| p == wt_canon)
                .unwrap_or(false)
        }));
    }

    #[tokio::test]
    async fn create_runs_setup_script_when_set() {
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "")
            .await
            .unwrap();
        let base = TempDir::new().unwrap();
        // Touch a marker file inside the worktree.
        store
            .set_repo_setup_script(id, Some("touch wsx-setup-marker"))
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let log_dir_tmp = tempfile::TempDir::new().unwrap();
        let created = create(
            &store,
            &repo,
            Some("a"),
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            None,
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(created.workspace.setup_status, SetupStatus::Ok);
        assert!(
            created
                .workspace
                .worktree_path
                .join("wsx-setup-marker")
                .exists()
        );
    }

    #[tokio::test]
    async fn archive_runs_archive_script_when_set() {
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "")
            .await
            .unwrap();
        let base = TempDir::new().unwrap();
        let scratch = TempDir::new().unwrap();
        let marker = scratch.path().join("wsx-archive-marker");
        let script = format!("touch '{}'", marker.display());
        store.set_repo_archive_script(id, Some(&script)).unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let log_dir_tmp = tempfile::TempDir::new().unwrap();
        let created = create(
            &store,
            &repo,
            Some("doomed"),
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            None,
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
        archive(
            &store,
            &crate::config::Dirs::for_test("/nonexistent"),
            &repo,
            &created.workspace,
            ArchiveOpts {
                force_branch_delete: true,
                ..Default::default()
            },
            |_| {},
        )
        .await
        .unwrap();
        assert!(marker.exists(), "archive script did not run");
    }

    #[tokio::test]
    async fn archive_with_app_removes_workspace_and_worktree() {
        use std::sync::Arc;
        use tokio::sync::Mutex;
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "")
            .await
            .unwrap();
        let base = TempDir::new().unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let log_dir_tmp = tempfile::TempDir::new().unwrap();
        let created = create(
            &store,
            &repo,
            Some("doomed"),
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            None,
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
        let worktree_path = created.workspace.worktree_path.clone();
        let ws_id = created.workspace.id;
        // Build a minimal App wrapping the populated store so we can pass
        // it as SharedApp.
        let app = crate::app::App::new(store, base.path().to_path_buf()).unwrap();
        let shared = Arc::new(Mutex::new(app));
        let result = archive_with_app(
            shared.clone(),
            repo.clone(),
            created.workspace.clone(),
            ArchiveOpts {
                force_branch_delete: true,
                ..Default::default()
            },
        )
        .await;
        assert!(result.is_ok(), "archive_with_app failed: {result:?}");
        // Worktree is gone from disk.
        assert!(
            !worktree_path.exists(),
            "worktree still present after archive"
        );
        // Workspace row is gone from the store.
        let g = shared.lock().await;
        assert!(
            g.store
                .workspaces(repo.id)
                .unwrap()
                .iter()
                .all(|w| w.id != ws_id),
            "workspace row still present after archive"
        );
    }

    /// Regression test for the `note_archive_step` wiring inside
    /// `archive_with_app`. The three calls between phases are easy to drop
    /// accidentally in a refactor; this test catches that. We seed an
    /// `in_flight` archive entry keyed by the workspace id (mirroring what
    /// the `y` handler does before spawning), drive the full archive, and
    /// assert its progress sink recorded all three phase labels in order.
    /// This test calls `archive_with_app` directly, so `reconcile_archive_result`
    /// never runs and the in_flight entry is left in place for inspection.
    #[tokio::test]
    async fn archive_with_app_notes_progress_through_phases() {
        use std::sync::Arc;
        use tokio::sync::Mutex;
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "")
            .await
            .unwrap();
        let base = TempDir::new().unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let log_dir_tmp = tempfile::TempDir::new().unwrap();
        let created = create(
            &store,
            &repo,
            Some("doomed"),
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            None,
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
        let progress = crate::data::progress::SetupProgress::shared();
        let app = crate::app::App::new(store, base.path().to_path_buf()).unwrap();
        let shared = Arc::new(Mutex::new(app));
        {
            let mut g = shared.lock().await;
            g.in_flight.insert(
                created.workspace.id,
                crate::data::in_flight::InFlight::archive(
                    progress.clone(),
                    tokio_util::sync::CancellationToken::new(),
                ),
            );
        }
        let result = archive_with_app(
            shared.clone(),
            repo.clone(),
            created.workspace.clone(),
            ArchiveOpts {
                force_branch_delete: true,
                ..Default::default()
            },
        )
        .await;
        assert!(result.is_ok(), "archive_with_app failed: {result:?}");
        let recent = progress.lock().unwrap().recent(10);
        assert!(
            recent.iter().any(|l| l.contains("stopping processes")),
            "{recent:?}"
        );
        assert!(
            recent.iter().any(|l| l.contains("removing worktree")),
            "{recent:?}"
        );
        assert!(
            recent.iter().any(|l| l.contains("deleting branch")),
            "{recent:?}"
        );
        assert!(
            recent.iter().any(|l| l.contains("cleaning up")),
            "{recent:?}"
        );
    }

    #[tokio::test]
    async fn create_returns_cancelled_when_token_cancelled_before_start() {
        use tokio_util::sync::CancellationToken;
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();
        let log_dir_tmp = TempDir::new().unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        let result = create(
            &store,
            &repo,
            Some("alpha"),
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            None,
            cancel,
            |_| {},
        )
        .await;
        assert!(matches!(result, Err(Error::Cancelled)), "got {result:?}");
        let rows = store.workspaces(id).unwrap();
        assert!(
            rows.is_empty(),
            "no row should be inserted when pre-cancelled"
        );
    }

    #[tokio::test]
    async fn create_marks_setup_status_cancelled_when_cancelled_during_setup() {
        use tokio_util::sync::CancellationToken;
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        // A setup script that signals it has actually started (touches a
        // marker file) before sleeping. The canceller below polls for that
        // marker rather than racing a fixed sleep against `create`'s
        // fetch/worktree phases: both now take the process-global
        // `repo_lock` guard (F1), which is keyed by raw integer repo id and
        // so can be held by an unrelated, concurrently-running test whose
        // fresh in-memory store happens to assign the same small id —
        // pushing those phases' latency past a fixed short sleep under
        // parallel test load.
        let marker_dir = TempDir::new().unwrap();
        let marker = marker_dir.path().join("started");
        store
            .set_repo_setup_script(
                id,
                Some(&format!("touch '{}' && sleep 10", marker.display())),
            )
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();
        let log_dir_tmp = TempDir::new().unwrap();
        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();
        let marker_clone = marker.clone();
        tokio::spawn(async move {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !marker_clone.exists() && std::time::Instant::now() < deadline {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            cancel_clone.cancel();
        });
        let result = create(
            &store,
            &repo,
            Some("alpha"),
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            None,
            cancel,
            |_| {},
        )
        .await;
        assert!(matches!(result, Err(Error::Cancelled)), "got {result:?}");
        let rows = store.workspaces(id).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].setup_status, SetupStatus::Cancelled);
        assert_eq!(rows[0].state, WorkspaceState::Ready);
        assert!(
            rows[0].worktree_path.exists(),
            "worktree should remain on disk"
        );
    }

    #[tokio::test]
    async fn create_with_app_works_end_to_end_without_holding_lock() {
        use crate::app::App;
        use std::sync::Arc;
        use tokio::sync::Mutex;
        use tokio_util::sync::CancellationToken;
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        let base = TempDir::new().unwrap();
        let app = Arc::new(Mutex::new(
            App::new(store, base.path().to_path_buf()).unwrap(),
        ));
        let repo = {
            let g = app.lock().await;
            g.repos[0].clone()
        };

        let cancel = CancellationToken::new();
        let progress = crate::data::progress::SetupProgress::shared();
        let created = create_with_app(
            app.clone(),
            repo,
            Some("alpha".to_string()),
            &[],
            base.path().to_path_buf(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            None,
            progress,
            cancel,
        )
        .await
        .unwrap();
        assert_eq!(created.workspace.name, "alpha");
        // The lock should NOT be held at this point — we can grab it.
        let g = app.try_lock().expect("lock should be free");
        assert!(
            !g.in_flight.contains_key(&created.workspace.id),
            "create_with_app must remove its own in_flight entry on success"
        );
        drop(g);
    }

    #[tokio::test]
    async fn create_with_app_tags_the_row_at_insert() {
        use crate::app::App;
        use std::sync::Arc;
        use tokio::sync::Mutex;
        use tokio_util::sync::CancellationToken;
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        let base = TempDir::new().unwrap();
        let app = Arc::new(Mutex::new(
            App::new(store, base.path().to_path_buf()).unwrap(),
        ));
        let repo = {
            let g = app.lock().await;
            g.repos[0].clone()
        };
        let created = create_with_app(
            app.clone(),
            repo,
            Some("alpha".to_string()),
            &["ui".to_string(), "spike".to_string()],
            base.path().to_path_buf(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            None,
            crate::data::progress::SetupProgress::shared(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let g = app.lock().await;
        let ws = g
            .store
            .workspace_by_id(created.workspace.id)
            .unwrap()
            .unwrap();
        let tags: Vec<&str> = ws.tags.iter().map(|t| &**t).collect();
        assert_eq!(tags, ["spike", "ui"]);
    }

    #[tokio::test]
    async fn create_with_app_rolls_back_the_row_when_a_tag_write_fails() {
        use crate::app::App;
        use std::sync::Arc;
        use tokio::sync::Mutex;
        use tokio_util::sync::CancellationToken;
        let store = Store::open_in_memory().unwrap();
        store
            .conn()
            .execute_batch(
                "CREATE TRIGGER boom BEFORE INSERT ON workspace_tags
                 BEGIN SELECT RAISE(ABORT, 'boom'); END",
            )
            .unwrap();
        let repo_dir = init_git_repo();
        crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        let base = TempDir::new().unwrap();
        let app = Arc::new(Mutex::new(
            App::new(store, base.path().to_path_buf()).unwrap(),
        ));
        let repo = {
            let g = app.lock().await;
            g.repos[0].clone()
        };
        let repo_id = repo.id;
        let result = create_with_app(
            app.clone(),
            repo,
            Some("alpha".to_string()),
            &["ui".to_string()],
            base.path().to_path_buf(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            None,
            crate::data::progress::SetupProgress::shared(),
            CancellationToken::new(),
        )
        .await;
        assert!(result.is_err());
        let g = app.lock().await;
        assert!(
            g.store.workspaces(repo_id).unwrap().is_empty(),
            "a failed tag write must not leave a half-made row"
        );
        assert!(g.in_flight.is_empty());
    }

    /// The directory exists while `git worktree add` runs, but the checkout
    /// and session snapshot don't yet; a prompt queued then would spawn the
    /// agent into it. A blocking post-checkout hook holds that window open.
    #[tokio::test]
    async fn create_queues_no_prompt_until_the_worktree_is_added() {
        use tokio_util::sync::CancellationToken;
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("wsx.db");
        let store = Store::open(&db).unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        let (marker, gate) = (tmp.path().join("checkout"), tmp.path().join("gate"));
        let hook = repo_dir.path().join(".git/hooks/post-checkout");
        std::fs::write(
            &hook,
            format!(
                "#!/bin/sh\ntouch '{}'\nwhile [ ! -f '{}' ]; do sleep 0.05; done\n",
                marker.display(),
                gate.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();
        let log_dir = TempDir::new().unwrap();
        let watcher = tokio::spawn(async move {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !marker.exists() && std::time::Instant::now() < deadline {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert!(marker.exists(), "post-checkout never ran");
            let reader = Store::open(&db).unwrap();
            let queued = reader.undelivered_messages().unwrap().len();
            let state = reader.workspaces(id).unwrap()[0].state.clone();
            std::fs::write(&gate, "").unwrap();
            (queued, state)
        });
        let created = create(
            &store,
            &repo,
            Some("alpha"),
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir.path(),
            Some(StarterPrompt {
                body: "hi",
                from: None,
            }),
            None,
            CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(watcher.await.unwrap(), (0, WorkspaceState::Pending));
        assert!(created.prompt_message_id.is_some());
        assert_eq!(created.workspace.state, WorkspaceState::Ready);
    }

    /// `--prompt` runs in the CLI while the dashboard reads the queue from
    /// another connection; the prompt must be there before setup finishes.
    #[tokio::test]
    async fn create_queues_the_starter_prompt_before_setup_runs() {
        use tokio_util::sync::CancellationToken;
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("wsx.db");
        let store = Store::open(&db).unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        let (marker, gate) = (tmp.path().join("running"), tmp.path().join("gate"));
        store
            .set_repo_setup_script(
                id,
                Some(&format!(
                    "touch '{}'; while [ ! -f '{}' ]; do sleep 0.05; done",
                    marker.display(),
                    gate.display()
                )),
            )
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();
        let log_dir = TempDir::new().unwrap();
        let watcher = tokio::spawn(async move {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !marker.exists() && std::time::Instant::now() < deadline {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert!(marker.exists(), "setup never started");
            let reader = Store::open(&db).unwrap();
            let queued: Vec<String> = reader
                .undelivered_messages()
                .unwrap()
                .into_iter()
                .map(|m| m.body)
                .collect();
            std::fs::write(&gate, "").unwrap();
            queued
        });
        let created = create(
            &store,
            &repo,
            Some("alpha"),
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir.path(),
            Some(StarterPrompt {
                body: "look at ticket 42",
                from: None,
            }),
            None,
            CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(watcher.await.unwrap(), ["look at ticket 42"]);
        let msg = store
            .message_by_id(created.prompt_message_id.expect("prompt id"))
            .unwrap()
            .unwrap();
        assert_eq!(
            Some(msg.target_agent_id),
            store.primary_instance_id(created.workspace.id).unwrap()
        );
    }

    /// The prompt is queued with the Ready transition: if it can't be,
    /// the row is Failed rather than Ready and idle without it.
    #[tokio::test]
    async fn create_with_app_fails_the_row_when_the_prompt_cannot_be_queued() {
        use crate::app::App;
        use std::sync::Arc;
        use tokio::sync::Mutex;
        use tokio_util::sync::CancellationToken;
        let store = Store::open_in_memory().unwrap();
        store
            .conn()
            .execute_batch(
                "CREATE TRIGGER boom BEFORE INSERT ON agent_messages
                 BEGIN SELECT RAISE(ABORT, 'boom'); END",
            )
            .unwrap();
        let repo_dir = init_git_repo();
        crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        let base = TempDir::new().unwrap();
        let app = Arc::new(Mutex::new(
            App::new(store, base.path().to_path_buf()).unwrap(),
        ));
        let repo = app.lock().await.repos[0].clone();
        let repo_id = repo.id;
        let result = create_with_app(
            app.clone(),
            repo,
            Some("alpha".to_string()),
            &[],
            base.path().to_path_buf(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            Some(StarterPrompt {
                body: "hi",
                from: None,
            }),
            crate::data::progress::SetupProgress::shared(),
            CancellationToken::new(),
        )
        .await;
        assert!(result.is_err());
        let g = app.lock().await;
        let rows = g.store.workspaces(repo_id).unwrap();
        assert_eq!(rows[0].state, WorkspaceState::Failed);
        assert!(g.store.undelivered_messages().unwrap().is_empty());
        assert!(g.in_flight.is_empty());
    }

    /// The modal checks the name before it closes, but `create_with_app` is
    /// the function that inserts the row, so it refuses on its own too.
    #[tokio::test]
    async fn create_with_app_refuses_an_invalid_branch_name_before_inserting_a_row() {
        use crate::app::App;
        use std::sync::Arc;
        use tokio::sync::Mutex;
        use tokio_util::sync::CancellationToken;
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        let base = TempDir::new().unwrap();
        let app = Arc::new(Mutex::new(
            App::new(store, base.path().to_path_buf()).unwrap(),
        ));
        let repo = {
            let g = app.lock().await;
            g.repos[0].clone()
        };
        let repo_id = repo.id;

        let result = create_with_app(
            app.clone(),
            repo,
            Some("a..b".to_string()),
            &[],
            base.path().to_path_buf(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            None,
            crate::data::progress::SetupProgress::shared(),
            CancellationToken::new(),
        )
        .await;
        assert!(
            matches!(result, Err(Error::UserInput(_))),
            "expected UserInput, got {result:?}"
        );
        let g = app.lock().await;
        assert!(
            g.store.workspaces(repo_id).unwrap().is_empty(),
            "an invalid name must not leave a row behind"
        );
        assert!(
            g.in_flight.is_empty(),
            "no in_flight entry may be registered"
        );
    }

    #[tokio::test]
    async fn create_with_app_refuses_an_existing_branch_before_inserting_a_row() {
        use crate::app::App;
        use std::sync::Arc;
        use tokio::sync::Mutex;
        use tokio_util::sync::CancellationToken;
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        assert!(
            std::process::Command::new("git")
                .current_dir(repo_dir.path())
                .args(["branch", "wsx/taken"])
                .status()
                .unwrap()
                .success()
        );
        let base = TempDir::new().unwrap();
        let app = Arc::new(Mutex::new(
            App::new(store, base.path().to_path_buf()).unwrap(),
        ));
        let repo = {
            let g = app.lock().await;
            g.repos[0].clone()
        };
        let repo_id = repo.id;

        let result = create_with_app(
            app.clone(),
            repo,
            Some("taken".to_string()),
            &[],
            base.path().to_path_buf(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            None,
            crate::data::progress::SetupProgress::shared(),
            CancellationToken::new(),
        )
        .await;
        match result {
            Err(Error::UserInput(msg)) => {
                assert_eq!(msg, "a branch named 'wsx/taken' already exists")
            }
            other => panic!("expected UserInput, got {other:?}"),
        }
        let g = app.lock().await;
        assert!(g.store.workspaces(repo_id).unwrap().is_empty());
        assert!(
            g.in_flight.is_empty(),
            "no in_flight entry may be registered"
        );
    }

    /// F1 regression: `App.workspaces` is otherwise only repopulated by
    /// `App::refresh`, whose sole automatic trigger (`poll_external_changes`)
    /// watches `PRAGMA data_version` — which a self-write through the App's
    /// own connection does not bump (see `store.rs`'s
    /// `self_write_does_not_change_data_version`). Without an explicit
    /// refresh right after the Phase 2 insert, the new row would not appear
    /// on the dashboard until the whole create finished, defeating the
    /// point of backgrounding creation. This drives a real create with a
    /// slow setup script through `create_with_app` and asserts the row
    /// shows up in `app.workspaces` while the task is still running, not
    /// only after it completes.
    #[tokio::test]
    async fn create_with_app_refreshes_app_workspaces_before_setup_completes() {
        use crate::app::App;
        use std::sync::Arc;
        use tokio::sync::Mutex;
        use tokio_util::sync::CancellationToken;

        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let repo_id = crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        // A slow setup script keeps the task past Phase 2 for long enough
        // to observe app.workspaces mid-flight.
        store
            .set_repo_setup_script(repo_id, Some("sleep 2"))
            .unwrap();
        let base = TempDir::new().unwrap();
        let base_path = base.path().to_path_buf();
        let app = Arc::new(Mutex::new(App::new(store, base_path.clone()).unwrap()));
        let repo = {
            let g = app.lock().await;
            g.repos[0].clone()
        };

        let cancel = CancellationToken::new();
        let progress = crate::data::progress::SetupProgress::shared();
        let app_clone = app.clone();
        let handle = tokio::spawn(async move {
            create_with_app(
                app_clone,
                repo,
                Some("beta".to_string()),
                &[],
                base_path,
                false,
                false,
                crate::pty::session::AgentKind::Claude,
                None,
                progress,
                cancel,
            )
            .await
        });

        // Poll for the row to appear, bounded so a regression fails fast
        // instead of hanging.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            {
                let g = app.lock().await;
                if g.workspaces.iter().any(|(_, w)| w.name == "beta") {
                    break;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "new workspace row never appeared in app.workspaces"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        // We must have observed this WHILE the create was still running
        // (the setup script's 2s sleep hasn't elapsed yet) — not merely
        // after the whole thing finished.
        assert!(
            !handle.is_finished(),
            "row should appear before the slow setup script finishes"
        );

        handle.await.unwrap().unwrap();
    }

    /// Regression test for the fix-round-1 finding: `reconcile_create_result`
    /// used to remove EVERY `InFlightKind::Create` entry on any non-`Ok`
    /// result, on the theory that `pending_create_gen` meant only one create
    /// could ever be in flight. That theory is false once the blocking modal
    /// is gone — nothing prevents a second create from starting while a
    /// first is still running, so a blanket sweep on failure could evict a
    /// different, still-live create's entry. The fix moved entry removal
    /// into `create_with_app` itself, which only ever removes the id it
    /// inserted. This drives a real create through to a genuine failure
    /// (Phase 4's `git worktree add`, forced to fail by pre-occupying its
    /// target path with a plain file) with an unrelated in_flight entry
    /// already seeded, and asserts only the failing create's own entry is
    /// gone.
    #[tokio::test]
    async fn failing_create_removes_only_its_own_in_flight_entry() {
        use crate::app::App;
        use std::sync::Arc;
        use tokio::sync::Mutex;
        use tokio_util::sync::CancellationToken;

        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        let base = TempDir::new().unwrap();
        let app = Arc::new(Mutex::new(
            App::new(store, base.path().to_path_buf()).unwrap(),
        ));
        let repo = {
            let g = app.lock().await;
            g.repos[0].clone()
        };

        // Pre-occupy the exact path create_with_app will target with a
        // plain file, so `git worktree add` fails deterministically at
        // Phase 4 — a genuine `Err` return AFTER Phase 3 has already
        // inserted this create's in_flight entry.
        let doomed_path = base.path().join(&repo.name).join("doomed");
        std::fs::create_dir_all(doomed_path.parent().unwrap()).unwrap();
        std::fs::write(&doomed_path, b"occupying the worktree path").unwrap();

        // Seed an unrelated in_flight entry standing in for a second,
        // concurrent create that must survive the first one's failure.
        let other_id = crate::data::store::WorkspaceId(999_999);
        {
            let mut g = app.lock().await;
            g.in_flight.insert(
                other_id,
                crate::data::in_flight::InFlight::create(
                    crate::data::progress::SetupProgress::shared(),
                    CancellationToken::new(),
                ),
            );
        }

        let cancel = CancellationToken::new();
        let progress = crate::data::progress::SetupProgress::shared();
        let repo_id = repo.id;
        let result = create_with_app(
            app.clone(),
            repo,
            Some("doomed".to_string()),
            &[],
            base.path().to_path_buf(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            None,
            progress,
            cancel,
        )
        .await;
        assert!(
            result.is_err(),
            "worktree add should fail against an occupied path: {result:?}"
        );

        let g = app.lock().await;
        let failed_id = g
            .store
            .workspaces(repo_id)
            .unwrap()
            .into_iter()
            .find(|w| w.name == "doomed")
            .expect("the row is inserted in Phase 3 even though the create fails")
            .id;
        assert!(
            !g.in_flight.contains_key(&failed_id),
            "the failing create's own entry should be removed"
        );
        assert!(
            g.in_flight.contains_key(&other_id),
            "an unrelated in_flight entry must survive another create's failure"
        );
    }

    /// Regression test for the fix-round-2 finding: per-block `remove(&id)`
    /// calls placed AFTER each `g.store.<call>()?` meant a store failure
    /// skipped the removal, and two blocks — the literal
    /// `set_workspace_state(Ready)` and `set_setup_status(Running)` writes —
    /// had no removal at all, leaking the entry permanently on any error
    /// there (`reconcile_create_result` no longer sweeps as of fix round 1).
    /// The fix wraps everything after registration in one block and removes
    /// the entry exactly once, unconditionally, after it — so where inside
    /// the block a failure originates no longer matters. This test forces
    /// failure via cancellation deep inside Phase 5 (during the setup
    /// script), i.e. AFTER execution has passed through both of the
    /// previously-unprotected Ready/Running blocks, and checks the entry is
    /// still gone. Paired with `failing_create_removes_only_its_own_in_flight_entry`
    /// above (which fails early, in Phase 4, before either of those blocks
    /// runs), the two bracket the whole post-registration span: a real
    /// sqlite failure at exactly those two call sites was not practical to
    /// induce deterministically in an in-memory store, so this exercises the
    /// same "no local remove in this block" hazard from the other side.
    #[tokio::test]
    async fn cancelled_create_during_setup_script_still_removes_its_in_flight_entry() {
        use crate::app::App;
        use std::sync::Arc;
        use tokio::sync::Mutex;
        use tokio_util::sync::CancellationToken;

        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let repo_id = crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        // A setup script that touches a marker file before sleeping, so the
        // canceller below can poll for actual Phase 5 entry (Ready/Running
        // both already written) instead of racing a fixed sleep against
        // Phases 3/4's fetch/worktree — both now take the process-global
        // `repo_lock` guard (F1), keyed by raw integer repo id, so they can
        // be delayed by an unrelated concurrently-running test whose own
        // fresh in-memory store happens to land on the same small id.
        let marker_dir = TempDir::new().unwrap();
        let marker = marker_dir.path().join("started");
        store
            .set_repo_setup_script(
                repo_id,
                Some(&format!("touch '{}' && sleep 10", marker.display())),
            )
            .unwrap();
        let base = TempDir::new().unwrap();
        let app = Arc::new(Mutex::new(
            App::new(store, base.path().to_path_buf()).unwrap(),
        ));
        let repo = {
            let g = app.lock().await;
            g.repos[0].clone()
        };

        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();
        let marker_clone = marker.clone();
        tokio::spawn(async move {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !marker_clone.exists() && std::time::Instant::now() < deadline {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            cancel_clone.cancel();
        });

        let progress = crate::data::progress::SetupProgress::shared();
        let result = create_with_app(
            app.clone(),
            repo,
            Some("cancel-mid-setup".to_string()),
            &[],
            base.path().to_path_buf(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            None,
            progress,
            cancel,
        )
        .await;
        assert!(matches!(result, Err(Error::Cancelled)), "got {result:?}");

        let g = app.lock().await;
        assert!(
            g.in_flight.is_empty(),
            "the in_flight entry must be removed even when the failure surfaces \
             deep inside the post-registration block, past both of the literal \
             store-write blocks fix-round-1 left with no removal at all"
        );
    }

    #[tokio::test]
    async fn note_archive_step_pushes_a_line_when_entry_present() {
        use std::sync::Arc;
        use tokio::sync::Mutex;
        let store = Store::open_in_memory().unwrap();
        let tmp = TempDir::new().unwrap();
        let app = Arc::new(Mutex::new(
            crate::app::App::new(store, tmp.path().to_path_buf()).unwrap(),
        ));
        let ws_id = crate::data::store::WorkspaceId(1);
        let progress = crate::data::progress::SetupProgress::shared();
        {
            let mut g = app.lock().await;
            g.in_flight.insert(
                ws_id,
                crate::data::in_flight::InFlight::archive(
                    progress.clone(),
                    tokio_util::sync::CancellationToken::new(),
                ),
            );
        }
        super::note_archive_step(&app, ws_id, "removing worktree").await;
        let recent = progress.lock().unwrap().recent(10);
        assert!(
            recent.iter().any(|l| l.contains("removing worktree")),
            "{recent:?}"
        );
    }

    #[tokio::test]
    async fn note_archive_step_is_noop_when_no_in_flight_entry() {
        use std::sync::Arc;
        use tokio::sync::Mutex;
        let store = Store::open_in_memory().unwrap();
        let tmp = TempDir::new().unwrap();
        let app = Arc::new(Mutex::new(
            crate::app::App::new(store, tmp.path().to_path_buf()).unwrap(),
        ));
        // No in_flight entry seeded — must not panic and must be a no-op.
        super::note_archive_step(
            &app,
            crate::data::store::WorkspaceId(1),
            "removing worktree",
        )
        .await;
        let g = app.lock().await;
        assert!(g.in_flight.is_empty());
    }

    /// The CLI's `wsx workspace create` discards setup output (its sink is
    /// `|_| {}`), so before this the only trace of a failing setup script was
    /// an exit code — the log the TUI wrote did not exist for CLI-created
    /// workspaces, and `wsx` had nothing to show for them.
    #[tokio::test]
    async fn create_writes_setup_log_for_the_cli_path() {
        use crate::data::setup_log::setup_log_path;

        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        store
            .set_repo_setup_script(id, Some("echo hello-stdout; echo oops-stderr 1>&2; exit 3"))
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();
        let log_dir_tmp = TempDir::new().unwrap();

        let created = create(
            &store,
            &repo,
            Some("alpha"),
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            None,
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();

        assert_eq!(created.workspace.setup_status, SetupStatus::Failed);
        let body =
            std::fs::read_to_string(setup_log_path(log_dir_tmp.path(), "demo", "alpha")).unwrap();
        assert!(body.contains("=== setup: demo/alpha ==="), "{body}");
        assert!(body.contains("hello-stdout"), "{body}");
        assert!(body.contains("! oops-stderr"), "{body}");
        assert!(body.contains("=== FAILED (exit 3) ==="), "{body}");
    }

    /// Logging is best-effort: an unwritable log directory must not fail the
    /// create, must not swallow the setup outcome, and must not report a log
    /// path — a caller that points the user at `setup_log` would otherwise send
    /// them to a file that was never created.
    #[tokio::test]
    async fn create_survives_an_unwritable_log_dir() {
        use std::sync::{Arc, Mutex};

        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        store
            .set_repo_setup_script(id, Some("echo still-streaming; exit 4"))
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();

        // A regular file where the log directory should be: `setup_log::create`
        // cannot `create_dir_all` through it, so it hands back `None`.
        let blocker = TempDir::new().unwrap();
        let log_dir = blocker.path().join("not-a-dir");
        std::fs::write(&log_dir, b"i am a file").unwrap();

        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_w = Arc::clone(&seen);
        let created = create(
            &store,
            &repo,
            Some("alpha"),
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            &log_dir,
            None,
            None,
            tokio_util::sync::CancellationToken::new(),
            move |line| {
                if let SetupLine::Stdout(l) = line {
                    seen_w.lock().unwrap().push(l);
                }
            },
        )
        .await
        .unwrap();

        assert!(
            matches!(created.setup_result, SetupResult::Failed { exit_code: 4 }),
            "{:?}",
            created.setup_result
        );
        assert_eq!(created.workspace.setup_status, SetupStatus::Failed);
        assert!(
            created.setup_log.is_none(),
            "no log was written, so none may be reported: {:?}",
            created.setup_log
        );
        // The live sink is independent of the log and must still see the run.
        let seen = seen.lock().unwrap();
        assert!(
            seen.iter().any(|l| l.contains("still-streaming")),
            "{seen:?}"
        );
    }

    /// The log is named for the workspace's *final* name, so an auto-generated
    /// slug must not write its log under the empty/absent requested name.
    #[tokio::test]
    async fn create_logs_under_the_generated_name() {
        use crate::data::setup_log::setup_log_path;

        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        store
            .set_repo_setup_script(id, Some("echo generated"))
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();
        let log_dir_tmp = TempDir::new().unwrap();

        let created = create(
            &store,
            &repo,
            None,
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            None,
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();

        let path = setup_log_path(log_dir_tmp.path(), "demo", &created.workspace.name);
        assert!(path.exists(), "no log at {}", path.display());
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("generated")
        );
    }

    #[tokio::test]
    async fn run_setup_logged_writes_failure_log() {
        use crate::data::progress::SetupProgress;
        use crate::data::setup::SetupResult;
        use crate::data::setup_log::setup_log_path;
        use tokio_util::sync::CancellationToken;

        let work = TempDir::new().unwrap(); // stands in for repo_root + worktree
        let logs = TempDir::new().unwrap();
        let progress = SetupProgress::shared();
        let script = "echo hello-stdout; echo oops-stderr 1>&2; exit 3";

        let (result, log_path) = run_setup_logged(
            Some(script),
            work.path(),
            work.path(),
            "myrepo",
            "foo",
            logs.path(),
            |line| {
                if let Ok(mut p) = progress.lock() {
                    match &line {
                        SetupLine::Stdout(s) => p.push_line(s),
                        SetupLine::Stderr(s) => p.push_stderr_line(s),
                    }
                }
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();

        assert!(
            matches!(result, SetupResult::Failed { exit_code: 3 }),
            "{result:?}"
        );
        // The reported path is the one actually written, so a caller can point
        // at it without recomputing (and guessing) it.
        assert_eq!(log_path, Some(setup_log_path(logs.path(), "myrepo", "foo")));
        let body = std::fs::read_to_string(setup_log_path(logs.path(), "myrepo", "foo")).unwrap();
        assert!(body.contains("=== setup: myrepo/foo ==="), "{body}");
        assert!(body.contains("hello-stdout"), "{body}");
        assert!(body.contains("! oops-stderr"), "{body}");
        assert!(body.contains("=== FAILED (exit 3) ==="), "{body}");

        // The progress sink is still fed (the modal behavior is unchanged).
        let recent = progress.lock().unwrap().recent(10);
        assert!(
            recent.iter().any(|l| l.contains("hello-stdout")),
            "{recent:?}"
        );
    }

    #[tokio::test]
    async fn run_setup_logged_writes_no_file_without_script() {
        use crate::data::progress::SetupProgress;
        use crate::data::setup::SetupResult;
        use crate::data::setup_log::setup_log_path;
        use tokio_util::sync::CancellationToken;

        let work = TempDir::new().unwrap();
        let logs = TempDir::new().unwrap();
        let progress = SetupProgress::shared();

        let (result, log_path) = run_setup_logged(
            None,
            work.path(),
            work.path(),
            "myrepo",
            "bar",
            logs.path(),
            |line| {
                if let Ok(mut p) = progress.lock() {
                    match &line {
                        SetupLine::Stdout(s) => p.push_line(s),
                        SetupLine::Stderr(s) => p.push_stderr_line(s),
                    }
                }
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();

        assert!(matches!(result, SetupResult::Skipped), "{result:?}");
        assert!(log_path.is_none(), "no script must report no log");
        assert!(!setup_log_path(logs.path(), "myrepo", "bar").exists());
    }

    #[tokio::test]
    async fn create_branches_off_configured_base() {
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        // Add a second commit on main so HEAD advances.
        let r = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .current_dir(repo_dir.path())
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        std::fs::write(repo_dir.path().join("b.txt"), "v1").unwrap();
        r(&["add", "b.txt"]);
        r(&["commit", "-q", "-m", "add b"]);
        let prev_out = std::process::Command::new("git")
            .current_dir(repo_dir.path())
            .args(["rev-parse", "HEAD~1"])
            .output()
            .unwrap();
        let prev_sha = String::from_utf8_lossy(&prev_out.stdout).trim().to_string();
        r(&["branch", "staging", &prev_sha]);

        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "")
            .await
            .unwrap();
        store.set_repo_base_branch(id, Some("staging")).unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let wt_root = TempDir::new().unwrap();

        let log_dir_tmp = tempfile::TempDir::new().unwrap();
        let created = create(
            &store,
            &repo,
            Some("from-staging"),
            wt_root.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            None,
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();

        let head = std::process::Command::new("git")
            .current_dir(&created.workspace.worktree_path)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        let wt_head = String::from_utf8_lossy(&head.stdout).trim().to_string();
        assert_eq!(
            wt_head, prev_sha,
            "workspace should be at staging's commit, not main HEAD"
        );
    }

    /// Archiving a shared workspace must kill the tmux session backing its
    /// primary agent instance, or the session leaks in tmux forever. Fakes
    /// tmux via `WSX_TMUX_BIN` pointing at a recorder script so no real
    /// tmux server is needed.
    #[tokio::test]
    async fn archive_kills_tmux_sessions_of_shared_workspace() {
        use crate::data::store::{NewWorkspace, WorkspaceState};

        let dir = TempDir::new().unwrap();
        let log = dir.path().join("tmux-calls.log");
        let fake = dir.path().join("fake-tmux.sh");
        std::fs::write(
            &fake,
            format!("#!/bin/sh\necho \"$@\" >> {}\n", log.display()),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        env.set("WSX_TMUX_BIN", fake.to_str().unwrap());

        let store = Store::open_in_memory().unwrap();
        let repo_id = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "")
            .unwrap();
        let ws_id = store
            .insert_workspace(&NewWorkspace {
                repo_id,
                name: "w",
                branch: "r/w",
                worktree_path: dir.path(),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: true,
            })
            .unwrap();
        store
            .set_workspace_state(ws_id, WorkspaceState::Ready)
            .unwrap();
        let primary = store
            .add_primary_agent(ws_id, crate::pty::session::AgentKind::Claude, 0)
            .unwrap();
        store
            .set_instance_session_ref(primary.id, "wsx-r-w")
            .unwrap();

        let ws = store.workspace_by_id(ws_id).unwrap().unwrap();
        kill_tmux_sessions_for(&store, &ws);

        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(
            calls.contains("kill-session -t =wsx-r-w"),
            "expected a kill-session call for wsx-r-w, got: {calls:?}"
        );
    }

    /// I1 regression: a workspace that was UNSHARED (shared = false) but still
    /// carries a stale `session_ref` from its shared past — e.g. after a CLI
    /// `wsx workspace unshare`, which flag-flips without restarting sessions —
    /// must still have its live tmux agent killed on archive. Keying off the
    /// stored ref rather than the `shared` flag is exactly what closes this
    /// leak.
    #[tokio::test]
    async fn archive_kills_tmux_session_of_unshared_workspace_with_stale_ref() {
        use crate::data::store::{NewWorkspace, WorkspaceState};

        let dir = TempDir::new().unwrap();
        let log = dir.path().join("tmux-calls.log");
        let fake = dir.path().join("fake-tmux.sh");
        std::fs::write(
            &fake,
            format!("#!/bin/sh\necho \"$@\" >> {}\n", log.display()),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        env.set("WSX_TMUX_BIN", fake.to_str().unwrap());

        let store = Store::open_in_memory().unwrap();
        let repo_id = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "")
            .unwrap();
        let ws_id = store
            .insert_workspace(&NewWorkspace {
                repo_id,
                name: "w",
                branch: "r/w",
                worktree_path: dir.path(),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false, // unshared, but the ref lingers
            })
            .unwrap();
        store
            .set_workspace_state(ws_id, WorkspaceState::Ready)
            .unwrap();
        let primary = store
            .add_primary_agent(ws_id, crate::pty::session::AgentKind::Claude, 0)
            .unwrap();
        store
            .set_instance_session_ref(primary.id, "wsx-r-w")
            .unwrap();

        let ws = store.workspace_by_id(ws_id).unwrap().unwrap();
        kill_tmux_sessions_for(&store, &ws);

        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(
            calls.contains("kill-session -t =wsx-r-w"),
            "unshared workspace with a stale ref must still be killed, got: {calls:?}"
        );
    }

    /// A truly direct workspace never spawned in tmux (its instances carry no
    /// `session_ref`), so archiving it must not issue any tmux calls at all.
    #[tokio::test]
    async fn archive_does_not_touch_tmux_for_direct_workspace() {
        use crate::data::store::{NewWorkspace, WorkspaceState};

        let dir = TempDir::new().unwrap();
        let log = dir.path().join("tmux-calls.log");
        let fake = dir.path().join("fake-tmux.sh");
        std::fs::write(
            &fake,
            format!("#!/bin/sh\necho \"$@\" >> {}\n", log.display()),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        env.set("WSX_TMUX_BIN", fake.to_str().unwrap());

        let store = Store::open_in_memory().unwrap();
        let repo_id = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "")
            .unwrap();
        let ws_id = store
            .insert_workspace(&NewWorkspace {
                repo_id,
                name: "w",
                branch: "r/w",
                worktree_path: dir.path(),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        store
            .set_workspace_state(ws_id, WorkspaceState::Ready)
            .unwrap();
        // True direct workspace: primary has NO session_ref (never spawned in
        // tmux), so there is nothing to kill.
        store
            .add_primary_agent(ws_id, crate::pty::session::AgentKind::Claude, 0)
            .unwrap();

        let ws = store.workspace_by_id(ws_id).unwrap().unwrap();
        kill_tmux_sessions_for(&store, &ws);

        let calls = match std::fs::read_to_string(&log) {
            Ok(calls) => calls,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => panic!("failed to read tmux call log: {e}"),
        };
        assert!(
            calls.is_empty(),
            "direct workspace archive must not call tmux, got: {calls:?}"
        );
    }

    // A guard, not a reproduction: unserialized concurrent `git worktree add`
    // calls usually succeed, so this does not reliably fail without the lock.
    // It exists so a future change that breaks concurrent creation outright is
    // caught, and to document that N-at-once is now a supported flow.
    #[tokio::test]
    async fn concurrent_creates_in_one_repo_all_succeed() {
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();

        // `Store` is not Sync, so drive the concurrency through the git layer
        // directly — that is what the lock guards.
        let mut handles = Vec::new();
        for name in ["alpha", "beta", "gamma"] {
            let repo_path = repo.path.clone();
            let branch = format!("wsx/{name}");
            let path = base.path().join("demo").join(name);
            let repo_id = repo.id;
            handles.push(tokio::spawn(async move {
                let lock = crate::data::repo_lock::for_repo(repo_id);
                let _guard = lock.lock().await;
                crate::git::create_worktree(&repo_path, &branch, None, &path).await
            }));
        }
        for h in handles {
            h.await
                .unwrap()
                .expect("every concurrent worktree add must succeed");
        }
        for name in ["alpha", "beta", "gamma"] {
            assert!(base.path().join("demo").join(name).join(".git").exists());
        }
    }

    /// F1 regression: `concurrent_creates_in_one_repo_all_succeed` above passes
    /// `base = None`, so `fetch_for_base` always no-ops there and the fetch
    /// path is never exercised. This sibling test configures a real,
    /// fetchable remote so `fetch_for_base` performs an actual `git fetch`,
    /// and drives several of them concurrently — each under its own,
    /// separately-acquired `repo_lock` guard, then a second separately-
    /// acquired guard around `create_worktree`, mirroring how
    /// `create`/`create_with_app` guard the two phases independently rather
    /// than holding one guard across both. A guard, not a reproduction:
    /// unserialized concurrent `git fetch`/`git worktree add` calls against
    /// the same repo usually succeed too, so this does not reliably fail
    /// without the lock; it exists so a future change that drops the fetch
    /// guard is caught.
    #[tokio::test]
    async fn concurrent_creates_fetch_and_worktree_phases_are_each_serialized() {
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        // A real, fetchable remote so `fetch_for_base` runs an actual `git
        // fetch` rather than a no-op.
        let remote_dir = TempDir::new().unwrap();
        assert!(
            std::process::Command::new("git")
                .args([
                    "clone",
                    "--bare",
                    repo_dir.path().to_str().unwrap(),
                    remote_dir.path().to_str().unwrap(),
                ])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            std::process::Command::new("git")
                .current_dir(repo_dir.path())
                .args([
                    "remote",
                    "add",
                    "origin",
                    remote_dir.path().to_str().unwrap(),
                ])
                .status()
                .unwrap()
                .success()
        );

        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        store.set_repo_base_branch(id, Some("origin/main")).unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let base = TempDir::new().unwrap();

        let mut handles = Vec::new();
        for name in ["alpha", "beta", "gamma"] {
            let repo_path = repo.path.clone();
            let repo_id = repo.id;
            let branch = format!("wsx/{name}");
            let path = base.path().join("demo").join(name);
            handles.push(tokio::spawn(async move {
                // Separate guard acquisition for the fetch, mirroring
                // `create`/`create_with_app` — never one guard held across
                // both phases.
                {
                    let lock = crate::data::repo_lock::for_repo(repo_id);
                    let _guard = lock.lock().await;
                    git::fetch_for_base(&repo_path, Some("origin/main"))
                        .await
                        .unwrap();
                }
                let lock = crate::data::repo_lock::for_repo(repo_id);
                let _guard = lock.lock().await;
                git::create_worktree(&repo_path, &branch, Some("origin/main"), &path).await
            }));
        }
        for h in handles {
            h.await
                .unwrap()
                .expect("every concurrent create (fetch + worktree) must succeed");
        }
        for name in ["alpha", "beta", "gamma"] {
            assert!(base.path().join("demo").join(name).join(".git").exists());
        }
    }

    /// F3 regression: a fetch/checkout failure can leave a row whose
    /// worktree never made it to disk. Archive used to run the archive
    /// script unconditionally first; `run_script` sets `.current_dir` to
    /// the (nonexistent) worktree, so the spawn failed with ENOENT and `?`
    /// propagated before branch deletion or the store-row removal ran,
    /// stranding the row permanently. This drives `archive` against a
    /// workspace whose worktree has been removed from disk, with an
    /// archive script configured that would leave a marker file if it ran,
    /// and asserts the row is still cleaned up and the script did NOT run.
    #[tokio::test]
    async fn archive_skips_script_and_cleans_up_when_worktree_missing() {
        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "")
            .await
            .unwrap();
        let base = TempDir::new().unwrap();
        let scratch = TempDir::new().unwrap();
        let marker = scratch.path().join("would-have-run");
        let script = format!("touch '{}'", marker.display());
        store.set_repo_archive_script(id, Some(&script)).unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let log_dir_tmp = tempfile::TempDir::new().unwrap();
        let created = create(
            &store,
            &repo,
            Some("ghost"),
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            None,
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
        let wt = created.workspace.worktree_path.clone();
        git::remove_worktree(repo_dir.path(), &wt).await.unwrap();
        assert!(!wt.exists(), "worktree must be gone before archiving");

        let result = archive(
            &store,
            &crate::config::Dirs::for_test("/nonexistent"),
            &repo,
            &created.workspace,
            ArchiveOpts {
                force_branch_delete: true,
                ..Default::default()
            },
            |_| {},
        )
        .await;
        assert!(
            result.is_ok(),
            "archive must succeed even with no worktree on disk: {result:?}"
        );
        assert!(
            store.workspaces(repo.id).unwrap().is_empty(),
            "the row must still be removed"
        );
        assert!(
            !marker.exists(),
            "the archive script must be skipped when there is no worktree"
        );
    }

    /// Same as `archive_skips_script_and_cleans_up_when_worktree_missing`
    /// but through `archive_with_app`, which has its own separate call to
    /// `run_archive` guarded the same way.
    #[tokio::test]
    async fn archive_with_app_skips_script_and_cleans_up_when_worktree_missing() {
        use std::sync::Arc;
        use tokio::sync::Mutex;

        let store = Store::open_in_memory().unwrap();
        let repo_dir = init_git_repo();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "")
            .await
            .unwrap();
        let base = TempDir::new().unwrap();
        let scratch = TempDir::new().unwrap();
        let marker = scratch.path().join("would-have-run");
        let script = format!("touch '{}'", marker.display());
        store.set_repo_archive_script(id, Some(&script)).unwrap();
        let repo = store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        let log_dir_tmp = tempfile::TempDir::new().unwrap();
        let created = create(
            &store,
            &repo,
            Some("ghost"),
            base.path(),
            false,
            false,
            crate::pty::session::AgentKind::Claude,
            log_dir_tmp.path(),
            None,
            None,
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
        let wt = created.workspace.worktree_path.clone();
        git::remove_worktree(repo_dir.path(), &wt).await.unwrap();
        assert!(!wt.exists(), "worktree must be gone before archiving");

        let ws_id = created.workspace.id;
        let app = crate::app::App::new(store, base.path().to_path_buf()).unwrap();
        let shared = Arc::new(Mutex::new(app));
        let result = archive_with_app(
            shared.clone(),
            repo.clone(),
            created.workspace.clone(),
            ArchiveOpts {
                force_branch_delete: true,
                ..Default::default()
            },
        )
        .await;
        assert!(
            result.is_ok(),
            "archive_with_app must succeed even with no worktree on disk: {result:?}"
        );
        assert!(!marker.exists(), "the archive script must be skipped");
        let g = shared.lock().await;
        assert!(
            g.store
                .workspaces(repo.id)
                .unwrap()
                .iter()
                .all(|w| w.id != ws_id),
            "the row must still be removed"
        );
    }
}
