//! The machine moved to: `wsx workspace pickup`.
//!
//! Every step can be cut short and the pickup run again. Before the claim
//! nothing has changed anywhere. After it the host names this machine as the
//! active one, so a second run claims the same sync again and carries on; the
//! local copy counts as inactive, and no agent can start in it, until the
//! last step makes everything true in one transaction.

use crate::config::Dirs;
use crate::data::setup::SetupResult;
use crate::data::store::{
    NewWorkspace, Repo, SetupStatus, Store, Workspace, WorkspaceId, WorkspaceState, now_ms,
};
use crate::data::sync::{PickupRequest, WorkspaceSync};
use crate::data::workspace;
use crate::error::{Error, Result};
use crate::git::{self, snapshot, snapshot::Snapshot};
use crate::pty::session::AgentKind;
use crate::sync::bundle::{self, Agent, Manifest};
use crate::sync::handover::{self, Standing};
use crate::sync::host::{self, Claimed, Hosted};
use crate::sync::link::Link;
use crate::sync::send::{Fingerprint, MOVED, NO_SESSION, check_ignored, shared_name};
use crate::sync::{lock, origin};
use rusqlite::{Transaction, TransactionBehavior};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// How long the active machine gets to answer: it looks for requests every
/// ten seconds, then has to send its last changes.
pub const WAIT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub struct Options {
    /// Where to look for the workspace: a name in `shared_hosts`.
    pub host: Option<String>,
    /// The workspace the user picked from a list, instead of looking for one
    /// by name. `host` is where it was listed, `None` for this machine.
    pub uuid: Option<String>,
    /// Continue from the last sync, without the other machine's consent, if
    /// this is still the epoch: the user chose to when shown it.
    pub take_over: Option<i64>,
    /// Replace edits made to an inactive copy here. They are saved first.
    pub replace_edits: bool,
    /// Only if it was sent back to this machine, its host, and is still
    /// waiting for that. No agent starts until the user opens it.
    pub returned: bool,
    /// Ask for a handover when the agents' turn ends rather than at once.
    pub wait_for_turn: bool,
    pub wait: Duration,
    /// Withdraws the request while waiting for a handover, and stops the
    /// setup script. The steps between are short, and safe to kill.
    pub cancel: CancellationToken,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            host: None,
            uuid: None,
            take_over: None,
            replace_edits: false,
            returned: false,
            wait_for_turn: false,
            wait: WAIT,
            cancel: CancellationToken::new(),
        }
    }
}

#[derive(Debug)]
pub struct PickedUp {
    pub workspace: Workspace,
    /// What the user should know: names that changed, files put aside.
    pub notes: Vec<String>,
}

/// A step that can take a while.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Until it answers, a pickup can be cancelled without a trace.
    Asking { machine: String, slug: String },
    /// From here on the workspace belongs to this machine.
    Fetching,
    /// The workspace can be used already.
    SettingUp,
}

impl std::fmt::Display for Step {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Step::Asking { machine, slug } => write!(f, "asking {machine} to hand over {slug}"),
            Step::Fetching => f.write_str("fetching its code and conversations"),
            Step::SettingUp => f.write_str("running the setup script"),
        }
    }
}

/// Why a pickup stopped. The first two are for the user to decide, and the
/// pickup is run again with their answer. As an `Error` each says how to
/// give that answer on the command line.
#[derive(Debug)]
pub enum Stopped {
    NoAnswer(NoAnswer),
    Edited(Edited),
    /// Archived on its host. A copy here can go too.
    Archived {
        slug: String,
    },
    Other(Error),
}

/// The active machine did not hand over in time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoAnswer {
    pub machine: String,
    pub slug: String,
    /// What to take over at, if the user chooses to.
    pub epoch: i64,
    /// Epoch ms on the host.
    pub synced_at: Option<i64>,
    pub waited: Duration,
}

impl NoAnswer {
    /// Age of the state that taking over would continue from.
    pub fn sync_age(&self) -> String {
        self.synced_at.map_or("an unknown time".into(), |at| {
            crate::util::time::format_age(now_ms() - at)
        })
    }
}

/// The inactive copy here was changed. The changes are saved and nothing was
/// replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edited {
    pub slug: String,
    pub path: PathBuf,
    /// The ref that holds them.
    pub saved: String,
}

impl From<Error> for Stopped {
    fn from(e: Error) -> Self {
        Stopped::Other(e)
    }
}

impl From<Stopped> for Error {
    fn from(s: Stopped) -> Self {
        Error::UserInput(match s {
            Stopped::Other(e) => return e,
            Stopped::NoAnswer(n) => format!(
                "{other} did not hand over {slug} within {}s; is wsx running there?\n\
                 Its last sync was {} ago. Run this again to keep waiting, or add \
                 `--take-over {}` to continue from that sync. What was done on {other} since \
                 then is kept there, but won't be part of the workspace.",
                n.waited.as_secs(),
                n.sync_age(),
                n.epoch,
                other = n.machine,
                slug = n.slug,
            ),
            Stopped::Edited(e) => format!(
                "{} was edited while {} was active on another machine. Nothing was replaced, \
                 and the edits are saved as {saved} (see `git diff HEAD {saved}` there).\n\
                 Add `--replace-edits` to put the workspace's current state in their place.",
                e.path.display(),
                e.slug,
                saved = e.saved,
            ),
            Stopped::Archived { slug } => {
                format!("{slug} was archived on its host; a copy left here can be archived too")
            }
        })
    }
}

/// Pick up a workspace hosted here that another machine sent back, without
/// anybody asking for it. `None` if there was nothing to do (anymore).
///
/// A copy here that was edited is left alone, and from then on it is up to
/// the user to pick the workspace up. Any other failure can be tried again,
/// also when this machine had claimed the workspace already.
pub async fn take_back(store: &Store, dirs: &Dirs, uuid: &str) -> Result<Option<PickedUp>> {
    let waiting = || -> Result<Option<_>> {
        let row = store.hosted_sync(uuid)?;
        Ok(row.filter(|r| r.returned && r.archived_at.is_none()))
    };
    let Some(row) = waiting()? else {
        return Ok(None);
    };
    let repo = match find_copy(store, uuid)? {
        Some((ws, _)) => crate::sync::send::repo_of(store, &ws)?,
        None => origin::find_repo(store, &row.origin).await?,
    };
    let opts = Options {
        uuid: Some(uuid.into()),
        returned: true,
        ..Options::default()
    };
    match pickup(store, dirs, &repo, &row.slug, &opts, &|_| {}).await {
        Ok(up) => Ok(Some(up)),
        Err(e @ Stopped::Edited(_)) => Err(e.into()),
        // Another dashboard here was faster, or another machine.
        Err(_) if waiting()?.is_none() => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// What to pick up.
struct Target {
    link: Link,
    uuid: String,
    slug: String,
}

/// Continue the workspace `slug` of `repo` on this machine. `say` is told of
/// each step that can take a while.
pub async fn pickup(
    store: &Store,
    dirs: &Dirs,
    repo: &Repo,
    slug: &str,
    opts: &Options,
    say: &dyn Fn(Step),
) -> std::result::Result<PickedUp, Stopped> {
    let target = match &opts.uuid {
        Some(uuid) => listed(store, repo, slug, uuid, opts.host.as_deref()).await?,
        None => find(store, repo, slug, opts.host.as_deref()).await?,
    };
    let lock = lock::acquire(dirs, &target.uuid, lock::WAIT).await?;
    // Now that nothing else changes it.
    let copy = find_copy(store, &target.uuid)?;
    let me = host::this_machine(store)?;
    let mut notes = Vec::new();
    if let Some((ws, sync)) = &copy {
        if sync.active {
            let mut sync = sync.clone();
            // Holding the lock: a handover that died left it.
            store.set_sync_leaving(ws.id, false)?;
            match handover::standing(store, dirs, &target.link, &mut sync).await? {
                Standing::Active { .. } => {
                    let why = format!("{} is already active here", ws.name);
                    return Err(Error::UserInput(why).into());
                }
                Standing::Archived => return Err(archived(slug)),
                Standing::Lost { .. } => {
                    let stop = async || handover::stop_other_agents(store, ws).await;
                    handover::give_up(store, dirs, ws, &sync, &stop).await?;
                }
            }
        }
    }
    let copy = find_copy(store, &target.uuid)?;
    let row = target.link.poll(store, &target.uuid).await?;
    if row.archived_at.is_some() {
        return Err(archived(slug));
    }
    if opts.returned && !row.returned {
        let why = format!("{slug} is not waiting to come back here anymore");
        return Err(Error::UserInput(why).into());
    }
    let resuming = row.active.as_ref().is_some_and(|m| m.id == me.id);
    if let Some((ws, sync)) = &copy {
        // Before anything is asked of the other machine. When resuming, the
        // copy can be anywhere between the two states; that is checked below.
        if !resuming && ws.worktree_path.exists() {
            expected_state(store, repo, ws, sync, None, opts.replace_edits)
                .await
                .inspect_err(|e| leave_edited(store, &target.uuid, &me.id, opts, e))?;
        }
    }

    let (from, to, epoch) = take(store, dirs, &target, row, opts, say).await?;
    say(Step::Fetching);
    target
        .link
        .fetch(&repo.path, &from, &target.uuid, &to)
        .await?;
    let unpacked = Unpacked::new(store, dirs, &target).await?;
    let manifest = &unpacked.manifest;

    let (ws, sync) = match copy {
        Some(copy) => copy,
        None => add_copy(store, dirs, repo, &target, manifest, &to).await?,
    };
    if ws.state != WorkspaceState::Ready && sync.left.is_none() && ws.worktree_path.exists() {
        // A first pickup that was killed while git was still writing it.
        git::remove_worktree(&repo.path, &ws.worktree_path).await?;
    }
    let (mut ws, mut sync) = follow_names(store, dirs, repo, ws, sync, manifest, &to).await?;
    if !ws.worktree_path.exists() {
        make_worktree(store, repo, &mut ws, &mut sync, manifest, &to).await?;
    }
    let expected = expected_state(store, repo, &ws, &sync, Some(&to), opts.replace_edits)
        .await
        .inspect_err(|e| leave_edited(store, &target.uuid, &me.id, opts, e))?;
    snapshot::restore(&ws.worktree_path, &ws.branch, &expected, &to).await?;
    sync.left = Some(to.clone());
    store.put_workspace_sync(&sync)?;

    // After the worktree was made: that notes the sessions already there as
    // somebody else's.
    let transcripts = crate::pty::session::claude_session_dir(&ws.worktree_path)
        .ok_or_else(|| Error::UserInput("can't tell where Claude keeps its sessions".into()))?;
    let aside = dirs
        .sync_dir()
        .join(&target.uuid)
        .join(format!("replaced-{}", now_ms()));
    let include = store.repo_sync_include(repo.id)?;
    check_ignored(&ws.worktree_path, &include).await?;
    if bundle::install(
        &unpacked.dir,
        &transcripts,
        &ws.worktree_path,
        &include,
        &aside,
    )? {
        notes.push(format!(
            "files here that differed from the ones that came along were kept in {}",
            aside.display()
        ));
    }

    if let Some(saved) = &sync.diverged {
        notes.push(format!(
            "what was done here after the other machine took over is kept as {saved}"
        ));
    }
    if sync.alias_slug.is_some() || sync.alias_branch.is_some() {
        notes.push(format!(
            "its name was taken here, so it is {} on branch {} on this machine",
            ws.name, ws.branch
        ));
    }
    let files = bundle::files_stamp(manifest, &transcripts, &ws.worktree_path, &include)?;
    sync.sent = Some(Fingerprint::picked_up(&to, files));
    remove_agents(store, &ws, manifest)?;
    sync.resting = opts.returned;
    activate(store, &ws, &sync, epoch, manifest)?;
    // Setup can take minutes, and the workspace is in use from here on.
    drop(lock);

    if ws.setup_status == SetupStatus::NotRun {
        say(Step::SettingUp);
        if let Some(note) = set_up(store, dirs, repo, &ws, &opts.cancel).await? {
            notes.push(note);
        }
    }
    let workspace = store
        .workspace_by_id(ws.id)?
        .ok_or(Error::Store(rusqlite::Error::QueryReturnedNoRows))?;
    Ok(PickedUp { workspace, notes })
}

/// What was sent back finds its copy here edited: what happens next is up to
/// the user, and until then any machine can have it. The lock is held.
fn leave_edited(store: &Store, uuid: &str, me: &str, opts: &Options, why: &Stopped) {
    if opts.returned
        && matches!(why, Stopped::Edited(_))
        && let Err(e) = store.leave_returned(uuid, me)
    {
        tracing::warn!(uuid, error = %e, "failed to leave an edited copy to the user");
    }
}

fn archived(slug: &str) -> Stopped {
    Stopped::Archived { slug: slug.into() }
}

fn find_copy(store: &Store, uuid: &str) -> Result<Option<(Workspace, WorkspaceSync)>> {
    let Some(sync) = store
        .workspace_syncs()?
        .into_iter()
        .find(|s| s.uuid == uuid)
    else {
        return Ok(None);
    };
    Ok(store
        .workspace_by_id(sync.workspace_id)?
        .map(|ws| (ws, sync)))
}

/// The workspace `uuid` that `host` was seen to have for `repo`.
async fn listed(
    store: &Store,
    repo: &Repo,
    slug: &str,
    uuid: &str,
    host: Option<&str>,
) -> Result<Target> {
    if find_copy(store, uuid)?.is_none() {
        // It was matched by origin, which another registered repo can have.
        let url = origin::of(&repo.path)
            .await
            .ok_or_else(|| Error::UserInput(format!("{} has no `origin` remote", repo.name)))?;
        origin::find_repo(store, &url).await?;
    }
    Ok(Target {
        link: Link::new(store, host)?,
        uuid: uuid.into(),
        slug: slug.into(),
    })
}

/// Find the workspace called `slug`: a copy of that name here, or else one
/// that this machine or a shared host has under it.
async fn find(store: &Store, repo: &Repo, slug: &str, host: Option<&str>) -> Result<Target> {
    let local = store.workspaces(repo.id)?;
    if let Some(ws) = local.iter().find(|w| w.name == slug) {
        if let Some(sync) = store.workspace_sync(ws.id)? {
            if host.is_none() || host == sync.host.as_deref() {
                return Ok(Target {
                    link: Link::new(store, sync.host.as_deref())?,
                    uuid: sync.uuid,
                    slug: slug.into(),
                });
            }
        }
    }
    if let Some(name) = host {
        crate::sync::link::lookup_host(store, name)?;
    }
    let url = origin::of(&repo.path)
        .await
        .ok_or_else(|| Error::UserInput(format!("{} has no `origin` remote", repo.name)))?;
    let listing = crate::commands::sync::list(store).await?;
    let mut found: Vec<_> = listing
        .workspaces
        .into_iter()
        .filter(|w| host.is_none() || host == w.host.as_deref())
        .filter(|w| w.hosted.slug == slug && w.hosted.origin == url)
        .filter(|w| w.hosted.archived_at.is_none())
        .collect();
    if found.len() > 1 {
        let hosts: Vec<_> = found
            .iter()
            .map(|w| w.host.as_deref().unwrap_or("this machine"))
            .collect();
        return Err(Error::UserInput(format!(
            "several synced workspaces are called {slug}, on {}; name one with --host",
            hosts.join(", ")
        )));
    }
    let Some(w) = found.pop() else {
        let mut why = format!("no synced workspace {slug} found for {}", repo.name);
        for f in &listing.failed {
            if host.is_none_or(|h| h == f.host) {
                why.push_str(&format!("\n{}", f.error));
            }
        }
        return Err(Error::UserInput(why));
    };
    // It matched by origin, which another registered repo can have too.
    origin::find_repo(store, &url).await?;
    Ok(Target {
        link: Link::new(store, w.host.as_deref())?,
        uuid: w.hosted.uuid,
        slug: slug.into(),
    })
}

/// Become the active machine: the host's repo, the state to continue from
/// and the new epoch.
async fn take(
    store: &Store,
    dirs: &Dirs,
    target: &Target,
    row: Hosted,
    opts: &Options,
    say: &dyn Fn(Step),
) -> std::result::Result<(PathBuf, Snapshot, i64), Stopped> {
    let me = host::this_machine(store)?;
    if let Some(other) = row.active.as_ref().filter(|m| m.id != me.id) {
        if row.synced_at.is_none() {
            return Err(Stopped::Other(Error::UserInput(format!(
                "{} has never finished a sync, so there is nothing to pick up",
                target.slug
            ))));
        }
        if opts.take_over.is_none() {
            say(Step::Asking {
                machine: other.name.clone(),
                slug: target.slug.clone(),
            });
            wait_for_release(store, target, opts).await?;
        }
    }
    // The last moment at which nothing has changed yet.
    if opts.cancel.is_cancelled() {
        return Err(Error::Cancelled.into());
    }
    let claimed = if opts.returned {
        host::claim_returned(store, dirs, &target.uuid, row.epoch).await?
    } else {
        let link = &target.link;
        link.claim(store, dirs, &target.uuid, &me, opts.take_over)
            .await?
    };
    match claimed {
        Claimed::Claimed {
            epoch,
            repo,
            head,
            work,
        } => Ok((repo, Snapshot { head, work }, epoch)),
        Claimed::Held { by } => {
            let row = target.link.poll(store, &target.uuid).await?;
            Err(Stopped::Other(Error::UserInput(format!(
                "{} is active on {} now{}",
                target.slug,
                by.name,
                match opts.take_over {
                    Some(_) => format!(
                        ", at epoch {}: something changed since you chose to take over",
                        row.epoch
                    ),
                    None => String::new(),
                }
            ))))
        }
    }
}

/// Ask the active machine to hand over and wait until it did. When it doesn't
/// in time, or the user gives up, the request is withdrawn, so that it
/// doesn't stop its agents for nobody.
///
/// A dashboard that says its agent is still in its turn, when that is what
/// was to be waited for, is answering: only silence counts against the time.
async fn wait_for_release(
    store: &Store,
    target: &Target,
    opts: &Options,
) -> std::result::Result<(), Stopped> {
    let link = &target.link;
    let request = PickupRequest {
        by: host::this_machine(store)?,
        wait_for_turn: opts.wait_for_turn,
    };
    let wait = async {
        let mut deadline = Instant::now() + opts.wait;
        loop {
            let row = link.poll(store, &target.uuid).await?;
            if row.active.is_none() || row.archived_at.is_some() {
                return Ok::<_, Error>(None);
            }
            // Again if it is gone: another machine asked too, or was faster.
            if row.request.as_ref() != Some(&request) {
                link.request(store, &target.uuid, &request).await?;
            }
            if opts.wait_for_turn && row.mid_turn() {
                deadline = Instant::now() + opts.wait;
            }
            if Instant::now() >= deadline {
                return Ok(Some(row));
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    let waited = tokio::select! {
        done = wait => done,
        _ = opts.cancel.cancelled() => Err(Error::Cancelled),
    };
    if let Ok(None) = waited {
        return Ok(());
    }
    let withdrawn = link.cancel(store, &target.uuid, &request.by.id).await;
    let row = match waited? {
        Some(row) => row,
        None => return Ok(()),
    };
    withdrawn?;
    // It may have let go just before.
    if link.poll(store, &target.uuid).await?.active.is_none() {
        return Ok(());
    }
    Err(Stopped::NoAnswer(NoAnswer {
        machine: row.active.map_or("the other machine".into(), |m| m.name),
        slug: target.slug.clone(),
        epoch: row.epoch,
        synced_at: row.synced_at,
        waited: opts.wait,
    }))
}

/// A bundle, unpacked where only the user can read it, for as long as this
/// lives.
struct Unpacked {
    dir: PathBuf,
    manifest: Manifest,
}

impl Drop for Unpacked {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Unpacked {
    async fn new(store: &Store, dirs: &Dirs, target: &Target) -> Result<Self> {
        let bytes = target.link.bundle(store, dirs, &target.uuid).await?;
        // One per workspace: the lock is held, so a leftover is a dead one.
        let dir = dirs.sync_dir().join(format!("incoming-{}", target.uuid));
        let _ = std::fs::remove_dir_all(&dir);
        bundle::create_dirs(&dirs.sync_dir())?;
        let checked = match bundle::read(&bytes[..], &dir) {
            Ok(m) => check_manifest(&m).await.map(|()| m),
            Err(e) => Err(e),
        };
        match checked {
            Ok(manifest) => Ok(Self { dir, manifest }),
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                Err(e)
            }
        }
    }
}

/// The names in a manifest come from another machine and end up in paths and
/// git commands.
async fn check_manifest(m: &Manifest) -> Result<()> {
    let bad = |what: &str| Err(Error::UserInput(format!("bad sync bundle: {what}")));
    if !bundle::is_plain(Path::new(&m.slug))
        || m.slug.starts_with('-')
        || m.slug.chars().any(char::is_control)
    {
        return bad(&format!("{:?} is not a workspace name", m.slug));
    }
    if m.branch.starts_with('-') || !git::is_valid_branch_name(&m.branch).await? {
        return bad(&format!("{:?} is not a branch name", m.branch));
    }
    if m.agents.iter().filter(|a| a.primary).count() != 1 {
        return bad("it doesn't have one primary agent");
    }
    m.agents.iter().try_for_each(|a| kind_of(a).map(drop))
}

fn kind_of(a: &Agent) -> Result<AgentKind> {
    let kind = AgentKind::from_str_or_default(Some(&a.kind));
    if kind.display_name() == a.kind && a.ordinal > 0 {
        return Ok(kind);
    }
    Err(Error::UserInput(format!(
        "this wsx doesn't know the agent {:?}; upgrade it",
        a.kind
    )))
}

/// The state the copy is in, which is safe to replace: the one it was left
/// with, or one that an earlier pickup of `to` got to. Anything else is
/// somebody's edits. They are saved, and only replaced if `replace` says so.
async fn expected_state(
    store: &Store,
    repo: &Repo,
    ws: &Workspace,
    sync: &WorkspaceSync,
    to: Option<&Snapshot>,
    replace: bool,
) -> std::result::Result<Snapshot, Stopped> {
    let path = &ws.worktree_path;
    let now = snapshot::take(path).await?;
    if sync.left.as_ref() == Some(&now) || to == Some(&now) {
        return Ok(now);
    }
    match (&sync.left, to) {
        // An error means that objects are missing, so it isn't that.
        (Some(left), Some(to))
            if snapshot::restorable(path, &now, left, to)
                .await
                .unwrap_or(false) =>
        {
            return Ok(left.clone());
        }
        // Not known, but there is nothing here to lose.
        (None, to) if snapshot::is_clean(path, &now).await? => {
            let contained = match to {
                Some(to) => git::is_ancestor(path, &now.head, &to.head).await?,
                None => true,
            };
            if contained {
                return Ok(now);
            }
        }
        _ => {}
    }
    let me = store.machine_id()?;
    let saved = host::keep_diverged(&repo.path, &sync.uuid, &me, sync.epoch, &now.work).await?;
    if replace {
        return Ok(now);
    }
    Err(Stopped::Edited(Edited {
        slug: ws.name.clone(),
        path: path.clone(),
        saved,
    }))
}

/// `name`, or `name-2` and so on, whichever is the first that `free` accepts.
async fn numbered(name: &str, free: impl AsyncFn(&str) -> Result<bool>) -> Result<String> {
    for n in 1..100 {
        let candidate = match n {
            1 => name.to_string(),
            n => format!("{name}-{n}"),
        };
        if free(&candidate).await? {
            return Ok(candidate);
        }
    }
    Err(Error::UserInput(format!("no name like {name} is free")))
}

/// A branch name for the workspace that is not in use. `own` is the branch it
/// has already. One left from an earlier copy is removed if `to` has all of
/// its commits.
async fn free_branch(repo: &Repo, name: &str, own: Option<&str>, to: &Snapshot) -> Result<String> {
    numbered(name, async |branch: &str| {
        let Some(existing) = git::conflicting_branch(&repo.path, branch).await? else {
            return Ok(true);
        };
        if own == Some(existing.as_str()) {
            return Ok(true);
        }
        if existing != branch {
            return Ok(false);
        }
        let used = git::list_worktrees(&repo.path).await?;
        let full = format!("refs/heads/{branch}");
        if used.iter().any(|w| w.branch.as_deref() == Some(branch))
            || !git::is_ancestor(&repo.path, &full, &to.head).await?
        {
            return Ok(false);
        }
        git::branch_delete(&repo.path, branch, true).await?;
        Ok(true)
    })
    .await
}

/// `slug`, or a numbered one if another workspace has it.
async fn free_slug(
    store: &Store,
    repo: &Repo,
    slug: &str,
    own: Option<WorkspaceId>,
) -> Result<String> {
    let taken = store.workspaces(repo.id)?;
    numbered(slug, async |s: &str| {
        Ok(!taken.iter().any(|w| w.name == s && Some(w.id) != own))
    })
    .await
}

/// Add the rows of a workspace that has no copy here yet, linked as inactive
/// from the start.
async fn add_copy(
    store: &Store,
    dirs: &Dirs,
    repo: &Repo,
    target: &Target,
    manifest: &Manifest,
    to: &Snapshot,
) -> Result<(Workspace, WorkspaceSync)> {
    let slug = free_slug(store, repo, &manifest.slug, None).await?;
    let base = dirs.app_dir().join("worktrees").join(&repo.name);
    // A renamed workspace keeps the directory of its old name.
    let all = store.all_workspaces()?;
    let dir = numbered(&slug, async |s: &str| {
        let path = base.join(s);
        Ok(!path.exists() && !all.iter().any(|w| w.worktree_path == path))
    })
    .await?;
    let branch = free_branch(repo, &manifest.branch, None, to).await?;
    let primary = manifest.agents.iter().find(|a| a.primary);
    let agent = kind_of(primary.expect("check_manifest saw one"))?;

    let tx = Transaction::new_unchecked(store.conn(), TransactionBehavior::Immediate)?;
    let id = store.insert_workspace(&NewWorkspace {
        repo_id: repo.id,
        name: &slug,
        branch: &branch,
        worktree_path: &base.join(dir),
        yolo: manifest.yolo,
        agent,
        shared: false,
    })?;
    store.add_primary_agent(id, agent, now_ms())?;
    let sync = WorkspaceSync {
        active: false,
        alias_slug: (slug != manifest.slug).then(|| manifest.slug.clone()),
        alias_branch: (branch != manifest.branch).then(|| manifest.branch.clone()),
        ..WorkspaceSync::active(
            id,
            target.uuid.clone(),
            target.link.host().map(String::from),
            0,
        )
    };
    store.put_workspace_sync(&sync)?;
    tx.commit()?;
    let ws = store
        .workspace_by_id(id)?
        .ok_or(Error::Store(rusqlite::Error::QueryReturnedNoRows))?;
    Ok((ws, sync))
}

/// Give the copy the name and branch the workspace has now, if it was renamed
/// elsewhere.
async fn follow_names(
    store: &Store,
    dirs: &Dirs,
    repo: &Repo,
    mut ws: Workspace,
    mut sync: WorkspaceSync,
    manifest: &Manifest,
    to: &Snapshot,
) -> Result<(Workspace, WorkspaceSync)> {
    if shared_name(&ws.name, sync.alias_slug.as_deref()) != manifest.slug {
        let slug = free_slug(store, repo, &manifest.slug, Some(ws.id)).await?;
        store.rename_workspace(ws.id, &slug)?;
        crate::data::setup_log::rename(&dirs.log_dir(), &repo.name, &ws.name, &slug);
        sync.alias_slug = (slug != manifest.slug).then(|| manifest.slug.clone());
        ws.name = slug;
    }
    if ws.worktree_path.exists()
        && shared_name(&ws.branch, sync.alias_branch.as_deref()) != manifest.branch
    {
        let branch = free_branch(repo, &manifest.branch, Some(&ws.branch), to).await?;
        git::rename_branch(&repo.path, &ws.branch, &branch).await?;
        store.set_workspace_branch(ws.id, &branch)?;
        sync.alias_branch = (branch != manifest.branch).then(|| manifest.branch.clone());
        ws.branch = branch;
    }
    store.put_workspace_sync(&sync)?;
    Ok((ws, sync))
}

/// Make the copy's worktree, at the branch tip of `to`.
async fn make_worktree(
    store: &Store,
    repo: &Repo,
    ws: &mut Workspace,
    sync: &mut WorkspaceSync,
    manifest: &Manifest,
    to: &Snapshot,
) -> Result<()> {
    let lock = crate::data::repo_lock::for_repo(repo.id);
    let _guard = lock.lock().await;
    // One deleted by hand is still registered, with its branch in use.
    snapshot::plumbing(&repo.path, &["worktree", "prune"]).await?;
    let branch = free_branch(repo, &manifest.branch, None, to).await?;
    if branch != ws.branch {
        store.set_workspace_branch(ws.id, &branch)?;
        sync.alias_branch = (branch != manifest.branch).then(|| manifest.branch.clone());
        ws.branch = branch;
    }
    // What the old worktree was left with is gone.
    sync.left = None;
    store.put_workspace_sync(sync)?;
    if let Err(e) =
        git::create_worktree(&repo.path, &ws.branch, Some(&to.head), &ws.worktree_path).await
    {
        store.set_workspace_state(ws.id, WorkspaceState::Failed)?;
        return Err(e);
    }
    sync.left = Some(snapshot::take(&ws.worktree_path).await?);
    store.put_workspace_sync(sync)
}

/// Remove the added agents that were removed on another machine.
fn remove_agents(store: &Store, ws: &Workspace, manifest: &Manifest) -> Result<()> {
    for a in store.workspace_agents(ws.id)? {
        let still = |m: &Agent| m.kind == a.agent.display_name() && m.ordinal == a.ordinal;
        if !a.is_primary && !manifest.agents.iter().any(still) {
            store.remove_workspace_agent(a.id)?;
        }
    }
    Ok(())
}

/// Make the workspace active here, with everything its manifest says, all at
/// once: from then on a dashboard starts its agents and syncs it.
fn activate(
    store: &Store,
    ws: &Workspace,
    sync: &WorkspaceSync,
    epoch: i64,
    manifest: &Manifest,
) -> Result<()> {
    let tx = Transaction::new_unchecked(store.conn(), TransactionBehavior::Immediate)?;
    store.conn().execute(
        "UPDATE workspaces SET yolo = ?2 WHERE id = ?1",
        rusqlite::params![ws.id.0, manifest.yolo],
    )?;
    store.set_workspace_state(ws.id, WorkspaceState::Ready)?;
    for tag in &ws.tags {
        store.remove_workspace_tag(ws.id, tag)?;
    }
    for tag in crate::data::tags::normalize_all(&manifest.tags)? {
        store.add_workspace_tag(ws.id, &tag)?;
    }
    let r = &manifest.recap;
    store.clear_workspace_recap(ws.id)?;
    if *r != bundle::Recap::default() {
        store.set_workspace_recap(
            ws.id,
            r.goal.as_deref(),
            r.state.as_deref(),
            r.next.as_deref(),
            r.goal_short.as_deref(),
            r.state_short.as_deref(),
            r.next_short.as_deref(),
        )?;
    }

    let here = store.workspace_agents(ws.id)?;
    for a in &manifest.agents {
        let kind = kind_of(a)?;
        let id = match here
            .iter()
            .find(|h| h.agent == kind && h.ordinal == a.ordinal)
        {
            Some(h) => h.id,
            None => store.add_agent_with_ordinal(ws.id, kind, a.ordinal)?,
        };
        let session = a.session_id.as_deref().filter(|s| {
            kind == AgentKind::Claude
                && crate::pty::session::claude_session_exists(&ws.worktree_path, s)
        });
        match session {
            Some(s) => store.set_instance_agent_session(id, s)?,
            None => {
                let none = format!("{NO_SESSION}{}", crate::data::sync::new_uuid());
                store.set_instance_agent_session(id, &none)?;
            }
        }
        store.enqueue_message(ws.id, id, None, &note(ws, manifest, session.is_some()))?;
        for body in &a.queued {
            store.enqueue_message(ws.id, id, None, body)?;
        }
    }
    store.put_workspace_sync(&WorkspaceSync {
        epoch,
        active: true,
        leaving: false,
        left: None,
        diverged: None,
        ..sync.clone()
    })?;
    // Only has an effect on the host.
    store.clear_returned(&sync.uuid)?;
    tx.commit()?;
    Ok(())
}

/// What an agent is told about the move.
fn note(ws: &Workspace, manifest: &Manifest, resumed: bool) -> String {
    let mut out = format!(
        "{MOVED}.\n\
         - The worktree was {} on {}; it is {} on {} now. Use the new path.\n\
         - Commits, staged and unstaged changes and untracked files came along. Running \
         processes, build output and other ignored files did not, so rebuild or restart \
         what you need.\n",
        manifest.worktree.display(),
        manifest.os,
        ws.worktree_path.display(),
        std::env::consts::OS,
    );
    if !resumed {
        out.push_str(
            "- The conversation about this work could not come along; this is a new one. \
             `git status`, `git diff` and `git log` show what was done.\n",
        );
        let r = &manifest.recap;
        for (what, text) in [("Goal", &r.goal), ("State", &r.state), ("Next", &r.next)] {
            if let Some(text) = text {
                out.push_str(&format!("- {what}: {text}\n"));
            }
        }
    }
    out.push_str(
        "If something was under way, say briefly where it stands, then wait for the user.",
    );
    out
}

/// Run the repo's setup script, as for a workspace created here. A failure
/// is something to report; the workspace is usable without it.
async fn set_up(
    store: &Store,
    dirs: &Dirs,
    repo: &Repo,
    ws: &Workspace,
    cancel: &CancellationToken,
) -> Result<Option<String>> {
    store.set_setup_status(ws.id, SetupStatus::Running)?;
    let ran = workspace::run_setup_logged(
        repo.setup_script.as_deref(),
        &repo.path,
        &ws.worktree_path,
        &repo.name,
        &ws.name,
        &dirs.log_dir(),
        |_| {},
        cancel.clone(),
    )
    .await;
    let (status, note) = match &ran {
        Ok((result, log)) => (
            workspace::setup_status_for(result),
            match result {
                SetupResult::Failed { exit_code } => Some(format!(
                    "the setup script exited with code {exit_code}{}",
                    log.as_ref()
                        .map(|l| format!("; its log is {}", l.display()))
                        .unwrap_or_default()
                )),
                _ => None,
            },
        ),
        Err(Error::Cancelled) => (SetupStatus::Cancelled, Some("setup was cancelled".into())),
        Err(e) => (
            SetupStatus::Failed,
            Some(format!("the setup script could not run: {}", e.reason())),
        ),
    };
    store.set_setup_status(ws.id, status)?;
    Ok(note)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::sync::{Machine, new_uuid};

    const OTHER: &str = "31779d79-0e0b-42d1-afd4-67eab976c811";

    /// A workspace hosted here and active on another machine that never
    /// answers.
    fn held() -> (Store, Target) {
        let store = Store::open_in_memory().unwrap();
        let other = Machine {
            id: OTHER.into(),
            name: "laptop".into(),
        };
        let uuid = new_uuid();
        store.host_sync(&uuid, "o", "feat", &other).unwrap();
        let target = Target {
            link: Link::Here,
            uuid,
            slug: "feat".into(),
        };
        (store, target)
    }

    #[tokio::test]
    async fn a_request_nobody_answers_is_withdrawn() {
        let (store, target) = held();
        let opts = Options {
            wait: Duration::ZERO,
            ..Options::default()
        };
        let e = wait_for_release(&store, &target, &opts).await.unwrap_err();
        let Stopped::NoAnswer(n) = &e else {
            panic!("{e:?}");
        };
        assert_eq!((n.machine.as_str(), n.epoch), ("laptop", 1));
        let e = Error::from(e).to_string();
        assert!(e.contains("laptop did not hand over feat"), "{e}");
        assert!(e.contains("`--take-over 1`"), "{e}");
        let row = store.hosted_sync(&target.uuid).unwrap().unwrap();
        assert_eq!((row.request, row.epoch), (None, 1));
        assert_eq!(row.active.unwrap().id, OTHER);
    }

    /// Waiting for a turn to end is not cut short while the other dashboard
    /// says that it goes on. Once that falls silent, it is.
    #[tokio::test]
    async fn a_turn_that_goes_on_is_an_answer() {
        let (store, target) = held();
        let seen = |ago: i64| {
            store
                .conn()
                .execute(
                    "UPDATE sync_host SET agent_state = 'working', seen_at = ?1",
                    [now_ms() - ago],
                )
                .unwrap();
        };
        seen(0);
        let opts = |wait_for_turn| Options {
            wait: Duration::from_millis(50),
            wait_for_turn,
            ..Options::default()
        };
        let at_once = wait_for_release(&store, &target, &opts(false)).await;
        assert!(matches!(at_once, Err(Stopped::NoAnswer(_))));
        let mine = opts(true);
        let mut waiting = std::pin::pin!(wait_for_release(&store, &target, &mine));
        // It looks once a second: past the second look.
        tokio::select! {
            done = &mut waiting => panic!("stopped waiting: {done:?}"),
            _ = tokio::time::sleep(Duration::from_millis(1300)) => {}
        }
        seen(10 * 60_000);
        assert!(matches!(waiting.await, Err(Stopped::NoAnswer(_))));
    }

    #[tokio::test]
    async fn giving_up_withdraws_the_request() {
        let (store, target) = held();
        let opts = Options::default();
        let give_up = async {
            while store
                .hosted_sync(&target.uuid)
                .unwrap()
                .unwrap()
                .request
                .is_none()
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            opts.cancel.cancel();
        };
        let (waited, ()) = tokio::join!(wait_for_release(&store, &target, &opts), give_up);
        assert!(matches!(waited, Err(Stopped::Other(Error::Cancelled))));
        let row = store.hosted_sync(&target.uuid).unwrap().unwrap();
        assert_eq!(row.request, None);
    }

    #[tokio::test]
    async fn names_from_a_bundle_are_checked() {
        let good = Manifest {
            version: bundle::VERSION,
            slug: "feat".into(),
            branch: "me/feat".into(),
            yolo: false,
            worktree: "/x".into(),
            os: "linux".into(),
            agents: vec![Agent {
                kind: "claude".into(),
                ordinal: 1,
                primary: true,
                session_id: None,
                queued: Vec::new(),
            }],
            tags: Vec::new(),
            recap: Default::default(),
        };
        check_manifest(&good).await.unwrap();
        let bad = |change: fn(&mut Manifest)| {
            let mut m = good.clone();
            change(&mut m);
            m
        };
        for m in [
            bad(|m| m.slug = "../x".into()),
            bad(|m| m.slug = "/x".into()),
            bad(|m| m.slug = "-x".into()),
            bad(|m| m.slug = "a\nb".into()),
            bad(|m| m.branch = "--force".into()),
            bad(|m| m.branch = "a..b".into()),
            bad(|m| m.agents[0].kind = "later".into()),
            bad(|m| m.agents[0].primary = false),
        ] {
            assert!(check_manifest(&m).await.is_err(), "{m:?}");
        }
    }
}
