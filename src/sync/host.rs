//! What a host does for the machines syncing with it: the `wsx sync-host`
//! verbs, which they run over ssh. For a workspace active on the host
//! itself, the same functions are called directly.
//!
//! A sync arrives in two parts. `begin` names a staging ref, the sender
//! pushes the work snapshot there, and `commit` takes the state bundle on
//! stdin. Only then does the store's row change, in one transaction, so a
//! connection lost at any point leaves the previous sync in place. The row is
//! the authority; the refs below only keep its objects alive and fetchable:
//!
//! ```text
//! refs/wsx/staging/<uuid>/<token>                  pushed, not committed
//! refs/wsx/sync/<uuid>/{head,work}                 the last sync
//! refs/wsx/sync/<uuid>/diverged/<machine>-<epoch>  a refused sync's work
//! ```
//!
//! An archived workspace keeps its row, as a tombstone, and nothing else.

use crate::commands::shared_hosts::remote_arg;
use crate::config::Dirs;
use crate::data::store::{ReportedState, Store, WorkspaceId, now_ms};
use crate::data::sync::{
    ClaimOutcome, CommitOutcome, HostedSync, Machine, NewSync, PickupRequest, Presence, Release,
    WorkspaceSync, is_uuid, new_uuid,
};
use crate::error::{Error, Result};
use crate::git::snapshot::{Snapshot, plumbing};
use crate::sync::{bundle, origin};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// Bump when two versions of wsx could misunderstand each other's verbs.
pub const PROTOCOL: u32 = 3;

/// How long an unfinished sync's leftovers are kept: long enough that its
/// sender can't still be at work.
const STAGING_MAX_AGE_MS: i64 = 24 * 60 * 60 * 1000;

/// One `wsx sync-host` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verb {
    /// Everything hosted here.
    Info,
    /// Start a sync.
    Begin { uuid: String },
    /// Finish one, with the bundle on stdin.
    Commit(Commit),
    /// Ask the active machine to hand over.
    Request {
        uuid: String,
        by: Machine,
        wait_for_turn: bool,
    },
    /// Withdraw that request.
    Cancel { uuid: String, machine: String },
    /// One hosted workspace. A dashboard on its active machine asks this to
    /// see requests, and says so with `from`.
    Poll {
        uuid: String,
        from: Option<Presence>,
    },
    /// Become the active machine.
    Claim {
        uuid: String,
        by: Machine,
        /// Even if it is still active elsewhere, as long as this is still
        /// the epoch: the user chose to continue from the last sync.
        take_over: Option<i64>,
    },
    /// Write the last sync's bundle to stdout.
    Bundle { uuid: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub uuid: String,
    pub machine: String,
    pub epoch: i64,
    /// The token `begin` gave.
    pub staged: String,
    /// The bundle's size. A dropped connection just ends the input early.
    pub bytes: u64,
    pub release: Release,
}

impl Verb {
    /// The command line that `cli::parse::sync_host` reads back on the host.
    pub fn command(&self) -> Result<String> {
        let by = |m: &Machine| -> Result<String> {
            Ok(format!(
                "--machine {} --name {}",
                remote_arg(&m.id)?,
                remote_arg(&m.name)?
            ))
        };
        let flag = |on: bool, f: &'static str| if on { f } else { "" };
        let verb = match self {
            Verb::Info => "info".to_string(),
            Verb::Begin { uuid } => format!("begin {}", remote_arg(uuid)?),
            Verb::Commit(c) => format!(
                "commit {} --machine {} --epoch {} --staged {} --bytes {}{}",
                remote_arg(&c.uuid)?,
                remote_arg(&c.machine)?,
                c.epoch,
                remote_arg(&c.staged)?,
                c.bytes,
                match c.release {
                    Release::No => "",
                    Release::ToAny => " --release",
                    Release::ToHost => " --return",
                },
            ),
            Verb::Request {
                uuid,
                by: m,
                wait_for_turn,
            } => format!(
                "request {} {}{}",
                remote_arg(uuid)?,
                by(m)?,
                flag(*wait_for_turn, " --wait"),
            ),
            Verb::Cancel { uuid, machine } => format!(
                "cancel {} --machine {}",
                remote_arg(uuid)?,
                remote_arg(machine)?
            ),
            Verb::Poll { uuid, from } => {
                let mut line = format!("poll {}", remote_arg(uuid)?);
                if let Some(p) = from {
                    line.push_str(&format!(" --machine {}", remote_arg(&p.machine)?));
                    if let Some(agent) = p.agent {
                        line.push_str(&format!(" --agent {}", agent.as_str()));
                    }
                }
                line
            }
            Verb::Claim {
                uuid,
                by: m,
                take_over,
            } => format!(
                "claim {} {}{}",
                remote_arg(uuid)?,
                by(m)?,
                take_over.map_or(String::new(), |epoch| format!(" --force {epoch}")),
            ),
            Verb::Bundle { uuid } => format!("bundle {}", remote_arg(uuid)?),
        };
        Ok(format!("sync-host --protocol {PROTOCOL} {verb}"))
    }
}

/// What `info` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Info {
    pub machine: Machine,
    pub workspaces: Vec<Hosted>,
}

/// A hosted workspace, as other machines see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hosted {
    pub uuid: String,
    pub origin: String,
    pub slug: String,
    pub epoch: i64,
    /// `None` between a release and the next claim.
    pub active: Option<Machine>,
    /// `HostedSync::returned`.
    #[serde(default)]
    pub returned: bool,
    /// The token of the last sync, which tells its sender that it arrived.
    #[serde(default)]
    pub token: Option<String>,
    pub head: Option<String>,
    pub work: Option<String>,
    /// Epoch ms; `None` before the first sync.
    pub synced_at: Option<i64>,
    pub request: Option<PickupRequest>,
    /// Epoch ms. A copy of it on another machine is of no more use.
    #[serde(default)]
    pub archived_at: Option<i64>,
    /// `None` when no dashboard on the active machine was ever heard from.
    #[serde(default)]
    pub seen: Option<Heard>,
}

/// `data::sync::Seen` as other machines get it: an age, since their clocks
/// may differ from the host's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heard {
    pub ago_ms: i64,
    /// `ReportedState::as_str`.
    pub agent: Option<String>,
}

/// A dashboard asks every ten seconds, but not while it is sending.
const HEARD_FROM_MS: i64 = 45_000;

impl Hosted {
    /// What the active machine's agents are doing, if a dashboard there was
    /// just heard from: `Some(None)` when they reported nothing.
    pub fn agent_now(&self) -> Option<Option<ReportedState>> {
        let seen = self.seen.as_ref().filter(|s| s.ago_ms < HEARD_FROM_MS)?;
        Some(seen.agent.as_deref().and_then(ReportedState::from_stored))
    }

    /// Whether an agent is known to be in the middle of its turn.
    pub fn mid_turn(&self) -> bool {
        self.agent_now() == Some(Some(ReportedState::Working))
    }
}

impl From<HostedSync> for Hosted {
    fn from(h: HostedSync) -> Self {
        let synced_at = h.last.as_ref().map(|l| l.synced_at);
        let token = h.last.as_ref().and_then(|l| l.bundle.split('.').next());
        let token = token.map(String::from);
        let (head, work) = h.last.map(|l| (l.snapshot.head, l.snapshot.work)).unzip();
        Self {
            uuid: h.uuid,
            origin: h.origin,
            slug: h.slug,
            epoch: h.epoch,
            active: h.active,
            returned: h.returned,
            token,
            head,
            work,
            synced_at,
            request: h.request,
            archived_at: h.archived_at,
            seen: h.seen.map(|s| Heard {
                ago_ms: (now_ms() - s.at).max(0),
                agent: s.agent.map(|a| a.as_str().to_string()),
            }),
        }
    }
}

/// What `begin` prints: push the work snapshot to `staging_ref(uuid, token)`
/// in the repo at `repo`, then commit with `token`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Begun {
    pub repo: PathBuf,
    pub token: String,
}

/// What `commit` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Committed {
    Accepted,
    /// The sender no longer owns the workspace. Its work was kept as `saved`,
    /// a ref in the host's repo, and the recorded sync was left alone.
    Stale {
        saved: String,
    },
}

/// What `claim` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Claimed {
    /// The caller is active now. Its code is `refs/wsx/sync/<uuid>/*` in
    /// `repo`.
    Claimed {
        epoch: i64,
        repo: PathBuf,
        head: String,
        work: String,
    },
    /// Still active on `by`.
    Held { by: Machine },
}

/// This machine, as it introduces itself to others.
pub fn this_machine(store: &Store) -> Result<Machine> {
    Ok(Machine {
        id: store.machine_id()?,
        name: crate::mobile::host_name(),
    })
}

/// Run `verb` for a caller that speaks `protocol`.
pub async fn run(
    store: &Store,
    dirs: &Dirs,
    protocol: u32,
    verb: Verb,
    input: impl Read,
    mut out: impl Write,
) -> Result<()> {
    if protocol != PROTOCOL {
        return Err(Error::UserInput(format!(
            "{} speaks sync protocol {PROTOCOL} and the machine calling it {protocol}; \
             upgrade wsx on {}",
            crate::mobile::host_name(),
            if protocol < PROTOCOL {
                "the calling machine".to_string()
            } else {
                crate::mobile::host_name()
            }
        )));
    }
    let json = match verb {
        Verb::Info => serde_json::to_string(&info(store)?)?,
        Verb::Begin { uuid } => serde_json::to_string(&begin(store, dirs, &uuid).await?)?,
        Verb::Commit(c) => serde_json::to_string(&commit(store, dirs, &c, input).await?)?,
        Verb::Request {
            uuid,
            by,
            wait_for_turn,
        } => {
            check_ids(&[&uuid, &by.id])?;
            store.request_pickup(&uuid, &PickupRequest { by, wait_for_turn })?;
            serde_json::to_string(&poll(store, &uuid)?)?
        }
        Verb::Cancel { uuid, machine } => {
            check_ids(&[&uuid, &machine])?;
            store.cancel_pickup(&uuid, &machine)?;
            serde_json::to_string(&poll(store, &uuid)?)?
        }
        Verb::Poll { uuid, from } => {
            if let Some(p) = &from {
                check_ids(&[&uuid, &p.machine])?;
                store.saw_active(&uuid, p)?;
            }
            serde_json::to_string(&poll(store, &uuid)?)?
        }
        Verb::Claim {
            uuid,
            by,
            take_over,
        } => serde_json::to_string(&claim(store, dirs, &uuid, &by, take_over).await?)?,
        Verb::Bundle { uuid } => {
            std::io::copy(&mut open_bundle(store, dirs, &uuid)?, &mut out)?;
            out.flush()?;
            return Ok(());
        }
    };
    writeln!(out, "{json}")?;
    Ok(())
}

/// Ids arrive from other machines and end up in refs and paths.
fn check_ids(ids: &[&str]) -> Result<()> {
    match ids.iter().find(|id| !is_uuid(id)) {
        Some(id) => Err(Error::UserInput(format!("{id:?} is not a sync id"))),
        None => Ok(()),
    }
}

fn known(store: &Store, uuid: &str) -> Result<HostedSync> {
    check_ids(&[uuid])?;
    store.hosted_sync(uuid)?.ok_or_else(|| {
        Error::UserInput(format!(
            "{} doesn't host that workspace (anymore)",
            crate::mobile::host_name()
        ))
    })
}

fn hosted(store: &Store, uuid: &str) -> Result<HostedSync> {
    let row = known(store, uuid)?;
    if row.archived_at.is_some() {
        return Err(Error::UserInput(format!(
            "that workspace was archived on {}",
            crate::mobile::host_name()
        )));
    }
    Ok(row)
}

/// When a staging token was made, or `None` if it isn't one.
fn token_time(token: &str) -> Option<i64> {
    let (ms, id) = token.split_once('-')?;
    let digits = !ms.is_empty() && ms.bytes().all(|b| b.is_ascii_digit());
    (digits && is_uuid(id)).then(|| ms.parse().ok())?
}

/// Where the sender pushes its work snapshot. Refuses a malformed token,
/// since either side may have it from the other.
pub fn staging_ref(uuid: &str, token: &str) -> Result<String> {
    check_ids(&[uuid])?;
    if token_time(token).is_none() {
        return Err(Error::UserInput(format!("{token:?} is not a sync token")));
    }
    Ok(format!("refs/wsx/staging/{uuid}/{token}"))
}

pub(super) fn sync_ref(uuid: &str, name: &str) -> String {
    format!("refs/wsx/sync/{uuid}/{name}")
}

pub fn info(store: &Store) -> Result<Info> {
    Ok(Info {
        machine: this_machine(store)?,
        workspaces: store.hosted_syncs()?.into_iter().map(Into::into).collect(),
    })
}

/// Answers for an archived workspace too.
pub fn poll(store: &Store, uuid: &str) -> Result<Hosted> {
    Ok(known(store, uuid)?.into())
}

pub async fn begin(store: &Store, dirs: &Dirs, uuid: &str) -> Result<Begun> {
    let row = hosted(store, uuid)?;
    let repo = origin::find_repo(store, &row.origin).await?;
    sweep(&repo.path, &dirs.sync_dir().join(uuid), &row).await;
    Ok(Begun {
        repo: std::path::absolute(&repo.path)?,
        token: format!("{}-{}", now_ms(), new_uuid()),
    })
}

/// Remove what syncs that never finished left behind. Best effort.
async fn sweep(repo: &Path, dir: &Path, row: &HostedSync) {
    let expired =
        |token: &str| token_time(token).is_some_and(|t| t < now_ms() - STAGING_MAX_AGE_MS);
    let prefix = format!("refs/wsx/staging/{}/", row.uuid);
    for r in refs_under(repo, &prefix).await {
        if r.strip_prefix(&prefix).is_some_and(expired) {
            let _ = plumbing(repo, &["update-ref", "-d", &r]).await;
        }
    }
    let current = row.last.as_ref().map(|l| l.bundle.as_str());
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let token = name.split('.').next().unwrap_or_default();
        if Some(name.as_ref()) != current && expired(token) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

async fn refs_under(repo: &Path, prefix: &str) -> Vec<String> {
    let list = plumbing(repo, &["for-each-ref", "--format=%(refname)", prefix]).await;
    list.unwrap_or_default().lines().map(String::from).collect()
}

pub async fn commit(store: &Store, dirs: &Dirs, c: &Commit, input: impl Read) -> Result<Committed> {
    check_ids(&[&c.uuid, &c.machine])?;
    let staging = staging_ref(&c.uuid, &c.staged)?;
    let before = hosted(store, &c.uuid)?;
    let repo = origin::find_repo(store, &before.origin).await?.path;
    let dir = dirs.sync_dir().join(&c.uuid);
    // Each attempt has its own file, so that cleaning up after one can't
    // delete what another one stored.
    let mine = format!("{}.", c.staged);
    let name = format!("{mine}{:016x}.tar", rand::random::<u64>());
    let file = dir.join(&name);
    // Repeated because the answer got lost.
    if before
        .last
        .as_ref()
        .is_some_and(|l| l.bundle.starts_with(&mine))
    {
        return Ok(Committed::Accepted);
    }

    let done = async {
        let slug = receive(input, c.bytes, &dir, &name)?;
        let snapshot = staged_snapshot(&repo, &staging).await?;
        let new = NewSync {
            slug: &slug,
            snapshot: &snapshot,
            bundle: &name,
        };
        match store.commit_sync(&c.uuid, &c.machine, c.epoch, &new, c.release)? {
            CommitOutcome::Accepted => Ok(Committed::Accepted),
            CommitOutcome::Stale => {
                let saved =
                    keep_diverged(&repo, &c.uuid, &c.machine, c.epoch, &snapshot.work).await?;
                let kept = saved.rsplit('/').next().unwrap_or_default();
                // The same work can come with a longer conversation.
                let mut to = dir.join(format!("diverged-{kept}.tar"));
                if to.exists() {
                    to = dir.join(format!("diverged-{kept}-{}.tar", c.staged));
                }
                std::fs::rename(&file, to)?;
                Ok(Committed::Stale { saved })
            }
        }
    }
    .await;

    match &done {
        // The staging ref goes only once others hold on to the objects. If
        // that fails the sync still counts: claiming points the refs again.
        Ok(Committed::Accepted) => {
            if point_refs(store, &repo, &c.uuid).await.is_ok() {
                let _ = plumbing(&repo, &["update-ref", "-d", &staging]).await;
            }
            if let Some(old) = before.last {
                let _ = std::fs::remove_file(dir.join(old.bundle));
            }
        }
        Ok(Committed::Stale { .. }) => {
            let _ = plumbing(&repo, &["update-ref", "-d", &staging]).await;
        }
        Err(_) => {
            let _ = std::fs::remove_file(&file);
            let _ = plumbing(&repo, &["update-ref", "-d", &staging]).await;
        }
    }
    done
}

/// Store a bundle of exactly `bytes` bytes as `dir/name`, readable only by
/// the user, and return the slug in its manifest.
fn receive(input: impl Read, bytes: u64, dir: &Path, name: &str) -> Result<String> {
    bundle::create_dirs(dir)?;
    let part = dir.join(format!("{name}.part"));
    let stored = (|| {
        let mut file = std::fs::File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&part)?;
        // One more than promised, to notice an input that is too long.
        let got = std::io::copy(&mut input.take(bytes.saturating_add(1)), &mut file)?;
        if got != bytes {
            return Err(Error::UserInput(format!(
                "the sync was cut short: {got} of {bytes} bytes arrived"
            )));
        }
        file.sync_all()?;
        let manifest = bundle::read_manifest(std::fs::File::open(&part)?)?;
        if manifest.slug.is_empty() || manifest.slug.chars().any(char::is_control) {
            return Err(Error::UserInput("the sync has a malformed slug".into()));
        }
        std::fs::rename(&part, dir.join(name))?;
        Ok(manifest.slug)
    })();
    if stored.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    stored
}

/// Point a `diverged` ref for `machine` and `epoch` at `work`, and return its
/// name. Never one that holds other work: that gets a number instead.
pub(super) async fn keep_diverged(
    repo: &Path,
    uuid: &str,
    machine: &str,
    epoch: i64,
    work: &str,
) -> Result<String> {
    check_ids(&[uuid, machine])?;
    let first = sync_ref(uuid, &format!("diverged/{machine}-{epoch}"));
    let mut name = first.clone();
    for n in 2.. {
        match crate::git::rev_parse(repo, &name).await {
            Ok(there) if there == work => break,
            Ok(_) => name = format!("{first}-{n}"),
            Err(_) => {
                // The empty old value: only if it still doesn't exist.
                plumbing(repo, &["update-ref", &name, work, ""]).await?;
                break;
            }
        }
    }
    Ok(name)
}

/// The snapshot pushed to `staging`.
async fn staged_snapshot(repo: &Path, staging: &str) -> Result<Snapshot> {
    read_snapshot(repo, staging).await.map_err(|e| match e {
        Error::Git(_) => Error::UserInput("the sync's code never arrived".into()),
        e => e,
    })
}

/// The snapshot whose `work` is `rev`; its first parent is the branch tip.
pub(super) async fn read_snapshot(repo: &Path, rev: &str) -> Result<Snapshot> {
    let parents = plumbing(repo, &["rev-list", "--parents", "-n1", rev, "--"]).await?;
    match parents.split(' ').collect::<Vec<_>>()[..] {
        [work, head, _staged] => Ok(Snapshot {
            head: head.to_string(),
            work: work.to_string(),
        }),
        _ => Err(Error::UserInput("the sync's code is not a snapshot".into())),
    }
}

/// Make the sync refs match the recorded sync.
async fn point_refs(store: &Store, repo: &Path, uuid: &str) -> Result<()> {
    let Some(last) = hosted(store, uuid)?.last else {
        return Ok(());
    };
    for (name, id) in [("head", &last.snapshot.head), ("work", &last.snapshot.work)] {
        plumbing(repo, &["update-ref", &sync_ref(uuid, name), id]).await?;
    }
    Ok(())
}

/// Make `by` the active machine. What it needs next is checked first, so a
/// claim isn't granted for a sync that can't be fetched.
pub async fn claim(
    store: &Store,
    dirs: &Dirs,
    uuid: &str,
    by: &Machine,
    take_over: Option<i64>,
) -> Result<Claimed> {
    let claim = || store.claim_sync(uuid, by, take_over);
    claim_with(store, dirs, uuid, by, claim).await
}

/// `claim` for this machine, the host, of what was sent back to it at
/// `epoch`. An error if another machine has claimed it since.
pub async fn claim_returned(store: &Store, dirs: &Dirs, uuid: &str, epoch: i64) -> Result<Claimed> {
    let me = this_machine(store)?;
    let claim = || store.claim_returned(uuid, &me, epoch);
    claim_with(store, dirs, uuid, &me, claim).await
}

async fn claim_with(
    store: &Store,
    dirs: &Dirs,
    uuid: &str,
    by: &Machine,
    claim: impl FnOnce() -> Result<ClaimOutcome>,
) -> Result<Claimed> {
    check_ids(&[&by.id])?;
    let row = hosted(store, uuid)?;
    let repo = origin::find_repo(store, &row.origin).await?.path;
    if row.last.is_some() {
        open_bundle(store, dirs, uuid)?;
        point_refs(store, &repo, uuid).await?;
    }
    let epoch = match claim()? {
        ClaimOutcome::Claimed(epoch) => epoch,
        ClaimOutcome::Held(by) => return Ok(Claimed::Held { by }),
    };
    // Read again: a last sync may have landed before the claim did.
    point_refs(store, &repo, uuid).await?;
    let last = hosted(store, uuid)?.last.ok_or_else(never_synced)?;
    Ok(Claimed::Claimed {
        epoch,
        repo: std::path::absolute(&repo)?,
        head: last.snapshot.head,
        work: last.snapshot.work,
    })
}

fn never_synced() -> Error {
    Error::UserInput("that workspace has never finished a sync".into())
}

pub fn open_bundle(store: &Store, dirs: &Dirs, uuid: &str) -> Result<std::fs::File> {
    let last = hosted(store, uuid)?.last.ok_or_else(never_synced)?;
    let path = dirs.sync_dir().join(uuid).join(&last.bundle);
    std::fs::File::open(&path)
        .map_err(|e| Error::UserInput(format!("can't read the sync {}: {e}", path.display())))
}

/// Stop hosting `uuid`, the workspace `ws` here, which must be active on
/// `me`. Its link goes back to `before`. Then drop the refs and bundles:
/// being cut short there only leaves files behind. Diverged work is kept;
/// its refs are returned.
pub async fn forget(
    store: &Store,
    dirs: &Dirs,
    repo: &Path,
    ws: WorkspaceId,
    uuid: &str,
    me: &str,
    before: Option<&WorkspaceSync>,
) -> Result<Vec<String>> {
    let row = hosted(store, uuid)?;
    if !store.stop_hosting(ws, uuid, me, before)? {
        return Err(Error::UserInput(match row.active.filter(|m| m.id != me) {
            Some(m) => format!("it is active on {}; pick it up here first", m.name),
            None => "it is between two machines; pick it up here first".into(),
        }));
    }
    Ok(remove_synced(repo, &dirs.sync_dir(), uuid).await)
}

/// Remove the refs and bundles of a workspace that isn't hosted here
/// anymore, but not the work that had diverged: its refs are returned.
/// Best effort.
pub(super) async fn remove_synced(repo: &Path, sync_dir: &Path, uuid: &str) -> Vec<String> {
    remove_refs(repo, uuid).await;
    remove_bundles(&sync_dir.join(uuid));
    refs_under(repo, &sync_ref(uuid, "diverged/")).await
}

async fn remove_refs(repo: &Path, uuid: &str) {
    let staging = refs_under(repo, &format!("refs/wsx/staging/{uuid}/")).await;
    for r in staging
        .into_iter()
        .chain(["head", "work"].map(|n| sync_ref(uuid, n)))
    {
        let _ = plumbing(repo, &["update-ref", "-d", &r]).await;
    }
}

/// The files of a workspace's sync directory that only serve syncing, as
/// opposed to work that was put aside.
fn sweepable(dir: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    entries
        .filter(|e| !e.file_name().to_string_lossy().starts_with("diverged-"))
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect()
}

fn remove_bundles(dir: &Path) {
    for file in sweepable(dir) {
        let _ = std::fs::remove_file(file);
    }
    // Fails, as it should, when something worth keeping remains.
    let _ = std::fs::remove_dir(dir);
}

/// Finish what a `sync off` or an archive that was killed while cleaning up
/// left behind. Bundles go last, so one that is still there tells that this
/// wsx hosted the workspace; refs alone don't, because another install (a
/// sandbox, say) can have the same clone registered. Best effort.
pub async fn sweep_orphans(store: &Store, dirs: &Dirs) -> Result<()> {
    let mut left = Vec::new();
    for entry in std::fs::read_dir(dirs.sync_dir())
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_uuid(&name) && !sweepable(&entry.path()).is_empty() {
            left.push(name);
        }
    }
    // Read after the listing: a row always comes before its files.
    let rows = store.hosted_syncs()?;
    left.retain(|uuid| {
        !rows
            .iter()
            .any(|r| r.uuid == *uuid && r.archived_at.is_none())
    });
    if left.is_empty() {
        return Ok(());
    }
    for repo in store.repos()? {
        for uuid in &left {
            remove_refs(&repo.path, uuid).await;
        }
    }
    for uuid in &left {
        remove_bundles(&dirs.sync_dir().join(uuid));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::bundle::{Manifest, Recap, VERSION};
    use std::os::unix::fs::PermissionsExt;

    const ID: &str = "31779d79-0e0b-42d1-afd4-67eab976c811";
    const A: &str = "aaaaaaaa-0e0b-42d1-afd4-67eab976c811";
    const B: &str = "bbbbbbbb-0e0b-42d1-afd4-67eab976c811";

    fn m(id: &str) -> Machine {
        Machine {
            id: id.into(),
            name: id[..1].into(),
        }
    }

    fn sh(dir: &Path, script: &str) -> String {
        let out = std::process::Command::new("sh")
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
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{script}: {err}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// A host whose repo `r` holds a workspace active on machine A.
    struct Fx {
        _tmp: tempfile::TempDir,
        dirs: Dirs,
        store: Store,
        repo: PathBuf,
    }

    fn fx() -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs::for_test(tmp.path().join("state"));
        let store = Store::open(&dirs.db_path()).unwrap();
        let repo = tmp.path().join("r");
        sh(
            tmp.path(),
            "git init -q -b main r; cd r; git remote add origin git@h:me/r.git; \
             echo 0 > f; git add f; git commit -qm init",
        );
        store.add_repo(&repo, "r", "").unwrap();
        store.host_sync(ID, "h/me/r", "slug", &m(A)).unwrap();
        Fx {
            _tmp: tmp,
            dirs,
            store,
            repo,
        }
    }

    fn a_bundle(slug: &str) -> Vec<u8> {
        let manifest = Manifest {
            version: VERSION,
            slug: slug.into(),
            branch: "b".into(),
            yolo: false,
            worktree: "/w".into(),
            os: "linux".into(),
            agents: vec![],
            tags: vec![],
            recap: Recap::default(),
        };
        let mut out = Vec::new();
        bundle::write(&mut out, &manifest, Path::new("/x"), Path::new("/x"), &[]).unwrap();
        out
    }

    impl Fx {
        /// Begin a sync of the repo's state with `content` in `f`, and stage
        /// its code.
        async fn stage(&self, content: &str) -> (String, Snapshot) {
            let begun = begin(&self.store, &self.dirs, ID).await.unwrap();
            assert_eq!(begun.repo, self.repo);
            std::fs::write(self.repo.join("f"), content).unwrap();
            let s = crate::git::snapshot::take(&self.repo).await.unwrap();
            let r = staging_ref(ID, &begun.token).unwrap();
            sh(&self.repo, &format!("git update-ref {r} {}", s.work));
            (begun.token, s)
        }

        async fn commit(
            &self,
            from: &str,
            epoch: i64,
            token: &str,
            sent: &[u8],
            bytes: usize,
        ) -> Result<Committed> {
            let c = Commit {
                uuid: ID.into(),
                machine: from.into(),
                epoch,
                staged: token.into(),
                bytes: bytes as u64,
                release: Release::No,
            };
            commit(&self.store, &self.dirs, &c, sent).await
        }

        async fn sync(&self, from: &str, epoch: i64, content: &str) -> (Committed, Snapshot) {
            let (token, s) = self.stage(content).await;
            let b = a_bundle(content);
            let done = self.commit(from, epoch, &token, &b, b.len()).await;
            (done.unwrap(), s)
        }

        fn refs(&self) -> String {
            sh(
                &self.repo,
                "git for-each-ref --format='%(refname) %(objectname)' refs/wsx",
            )
        }

        fn files(&self) -> Vec<String> {
            let dir = self.dirs.sync_dir().join(ID);
            let mut names: Vec<_> = std::fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }

        fn read(&self) -> Vec<u8> {
            let mut out = Vec::new();
            open_bundle(&self.store, &self.dirs, ID)
                .unwrap()
                .read_to_end(&mut out)
                .unwrap();
            out
        }
    }

    #[tokio::test]
    async fn a_sync_replaces_the_one_before_and_leaves_nothing_else() {
        let fx = fx();
        fx.sync(A, 1, "one").await;
        let (done, s) = fx.sync(A, 1, "two").await;
        assert_eq!(done, Committed::Accepted);
        let row = poll(&fx.store, ID).unwrap();
        assert_eq!(row.slug, "two");
        assert_eq!(
            (row.head, row.work),
            (Some(s.head.clone()), Some(s.work.clone()))
        );
        assert_eq!(
            fx.refs(),
            format!(
                "refs/wsx/sync/{ID}/head {}\nrefs/wsx/sync/{ID}/work {}",
                s.head, s.work
            )
        );
        assert_eq!(fx.read(), a_bundle("two"));
        let files = fx.files();
        assert_eq!(files.len(), 1, "{files:?}");
        let path = fx.dirs.sync_dir().join(ID).join(&files[0]);
        let mode = std::fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[tokio::test]
    async fn an_interrupted_sync_leaves_the_last_one_usable() {
        let fx = fx();
        fx.sync(A, 1, "good").await;
        let (row, refs, files) = (poll(&fx.store, ID).unwrap(), fx.refs(), fx.files());
        let unchanged = |what: &str| {
            assert_eq!(poll(&fx.store, ID).unwrap(), row, "{what}");
            assert_eq!(fx.read(), a_bundle("good"), "{what}");
        };

        let b = a_bundle("bad");
        let (token, _) = fx.stage("bad").await;
        unchanged("only the code arrived");
        // Cut where a tar entry ends, which the archive itself can't reveal.
        let e = fx.commit(A, 1, &token, &b[..b.len() - 1024], b.len()).await;
        assert!(e.unwrap_err().to_string().contains("cut short"));
        unchanged("half a bundle");
        assert_eq!((fx.refs(), fx.files()), (refs.clone(), files.clone()));

        let begun = begin(&fx.store, &fx.dirs, ID).await.unwrap();
        let e = fx.commit(A, 1, &begun.token, &b, b.len()).await;
        assert!(e.unwrap_err().to_string().contains("never arrived"));
        unchanged("only the bundle arrived");
        assert_eq!((fx.refs(), fx.files()), (refs, files));
    }

    #[tokio::test]
    async fn repeating_a_finished_commit_changes_nothing() {
        let fx = fx();
        let (token, _) = fx.stage("one").await;
        let b = a_bundle("one");
        for _ in 0..2 {
            let done = fx.commit(A, 1, &token, &b, b.len()).await.unwrap();
            assert_eq!(done, Committed::Accepted);
            assert_eq!(fx.read(), b);
        }
    }

    /// Input that lets another commit of the same token finish first.
    struct Overtaken<'a, F: FnMut()>(&'a [u8], F, bool);

    impl<F: FnMut()> Read for Overtaken<'_, F> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if !std::mem::replace(&mut self.2, true) {
                (self.1)();
            }
            self.0.read(buf)
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_overtaken_attempt_does_not_harm_the_accepted_one() {
        let fx = fx();
        let (token, s) = fx.stage("one").await;
        let b = a_bundle("one");
        let c = Commit {
            uuid: ID.into(),
            machine: A.into(),
            epoch: 1,
            staged: token.clone(),
            bytes: b.len() as u64,
            release: Release::No,
        };
        let winner = || {
            let run = fx.commit(A, 1, &token, &b, b.len());
            let done =
                tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(run));
            assert_eq!(done.unwrap(), Committed::Accepted);
        };
        let late = commit(&fx.store, &fx.dirs, &c, Overtaken(&b, winner, false)).await;
        assert!(late.is_err(), "its staging ref is gone");
        assert_eq!(poll(&fx.store, ID).unwrap().work, Some(s.work));
        assert_eq!(fx.read(), b);
        assert_eq!(fx.files().len(), 1);
    }

    #[tokio::test]
    async fn leftovers_are_swept_once_they_are_old() {
        let fx = fx();
        fx.sync(A, 1, "good").await;
        let (fresh, s) = fx.stage("x").await;
        let old = format!("17-{B}");
        sh(
            &fx.repo,
            &format!("git update-ref refs/wsx/staging/{ID}/{old} {}", s.work),
        );
        let dir = fx.dirs.sync_dir().join(ID);
        for f in [format!("{old}.tar"), format!("{old}.tar.part")] {
            std::fs::write(dir.join(f), "").unwrap();
        }
        begin(&fx.store, &fx.dirs, ID).await.unwrap();
        assert!(!fx.refs().contains(&old));
        assert!(fx.refs().contains(&fresh));
        assert_eq!(fx.files().len(), 1);
    }

    #[tokio::test]
    async fn a_stale_sync_is_refused_and_its_work_kept() {
        let fx = fx();
        fx.sync(A, 1, "base").await;
        let claimed = claim(&fx.store, &fx.dirs, ID, &m(B), Some(1)).await;
        assert!(matches!(
            claimed.unwrap(),
            Claimed::Claimed { epoch: 2, .. }
        ));
        let (_, current) = fx.sync(B, 2, "newer").await;
        let (done, late) = fx.sync(A, 1, "late").await;
        let saved = format!("refs/wsx/sync/{ID}/diverged/{A}-1");
        assert_eq!(
            done,
            Committed::Stale {
                saved: saved.clone()
            }
        );
        assert_eq!(sh(&fx.repo, &format!("git rev-parse {saved}")), late.work);
        assert_eq!(poll(&fx.store, ID).unwrap().work, Some(current.work));
        assert_eq!(fx.read(), a_bundle("newer"));
        let kept = format!("diverged-{A}-1.tar");
        assert!(fx.files().contains(&kept));
        assert!(!fx.refs().contains("staging"));

        // Turning sync off is up to the active machine, and keeps that work.
        let off = async |me| {
            let ws = WorkspaceId(7);
            forget(&fx.store, &fx.dirs, &fx.repo, ws, ID, me, None).await
        };
        assert!(
            off(A)
                .await
                .unwrap_err()
                .to_string()
                .contains("active on b")
        );
        assert_eq!(off(B).await.unwrap(), std::slice::from_ref(&saved));
        assert_eq!(fx.refs(), format!("{saved} {}", late.work));
        assert_eq!(fx.files(), [kept]);
        assert!(info(&fx.store).unwrap().workspaces.is_empty());
    }

    #[tokio::test]
    async fn a_claim_needs_a_release_or_the_current_epoch() {
        let fx = fx();
        let try_claim = async |by, over| claim(&fx.store, &fx.dirs, ID, &m(by), over).await;
        assert!(try_claim(B, Some(1)).await.is_err(), "nothing synced yet");
        let (_, s) = fx.sync(A, 1, "one").await;
        for over in [None, Some(7)] {
            assert_eq!(
                try_claim(B, over).await.unwrap(),
                Claimed::Held { by: m(A) }
            );
        }
        // A claim repairs refs that a crash left behind the recorded sync.
        sh(
            &fx.repo,
            &format!("git update-ref -d refs/wsx/sync/{ID}/work"),
        );
        assert_eq!(
            try_claim(B, Some(1)).await.unwrap(),
            Claimed::Claimed {
                epoch: 2,
                repo: fx.repo.clone(),
                head: s.head,
                work: s.work.clone(),
            }
        );
        assert!(fx.refs().contains(&s.work));
    }

    #[tokio::test]
    async fn a_claim_is_refused_when_the_bundle_is_gone() {
        let fx = fx();
        fx.sync(A, 1, "one").await;
        std::fs::remove_dir_all(fx.dirs.sync_dir()).unwrap();
        let e = claim(&fx.store, &fx.dirs, ID, &m(B), Some(1)).await;
        assert!(e.is_err());
        assert_eq!(poll(&fx.store, ID).unwrap().active, Some(m(A)));
    }

    #[tokio::test]
    async fn malformed_ids_are_refused_before_they_reach_a_path_or_ref() {
        let fx = fx();
        let (token, _) = fx.stage("x").await;
        let b = a_bundle("x");
        for bad in [
            "../../x",
            "",
            "17-x",
            &format!("-1-{B}"),
            &format!("{token}/x"),
        ] {
            assert!(fx.commit(A, 1, bad, &b, b.len()).await.is_err(), "{bad}");
        }
        assert!(fx.commit("../a", 1, &token, &b, b.len()).await.is_err());
        for bad in ["../x", "", "refs/heads/main"] {
            assert!(begin(&fx.store, &fx.dirs, bad).await.is_err(), "{bad}");
            assert!(poll(&fx.store, bad).is_err(), "{bad}");
        }
        assert!(!fx.dirs.sync_dir().exists());
    }

    #[tokio::test]
    async fn verbs_answer_in_json_and_another_protocol_is_refused() {
        let fx = fx();
        let run = async |protocol, verb| -> Result<String> {
            let mut out = Vec::new();
            run(&fx.store, &fx.dirs, protocol, verb, &b""[..], &mut out).await?;
            Ok(String::from_utf8(out).unwrap())
        };
        let request = Verb::Request {
            uuid: ID.into(),
            by: m(B),
            wait_for_turn: true,
        };
        let row: Hosted = serde_json::from_str(&run(PROTOCOL, request).await.unwrap()).unwrap();
        assert_eq!(
            row.request,
            Some(PickupRequest {
                by: m(B),
                wait_for_turn: true
            })
        );
        let cancel = Verb::Cancel {
            uuid: ID.into(),
            machine: B.into(),
        };
        run(PROTOCOL, cancel).await.unwrap();
        let got: Info = serde_json::from_str(&run(PROTOCOL, Verb::Info).await.unwrap()).unwrap();
        assert_eq!(got.workspaces, [poll(&fx.store, ID).unwrap()]);
        assert_eq!(got.workspaces[0].request, None);
        let e = run(0, Verb::Info).await.unwrap_err().to_string();
        assert!(e.contains("upgrade wsx on the calling machine"), "{e}");
    }

    #[tokio::test]
    async fn work_that_diverged_twice_is_kept_twice() {
        let fx = fx();
        fx.sync(A, 1, "base").await;
        claim(&fx.store, &fx.dirs, ID, &m(B), Some(1))
            .await
            .unwrap();
        let mut kept = Vec::new();
        for content in ["one", "two", "two"] {
            let (Committed::Stale { saved }, s) = fx.sync(A, 1, content).await else {
                panic!("accepted");
            };
            assert_eq!(sh(&fx.repo, &format!("git rev-parse {saved}")), s.work);
            kept.push(saved);
        }
        assert_ne!(kept[0], kept[1]);
        assert_eq!(kept[1], kept[2], "the same work");
        let bundles = fx.files();
        let bundles = bundles.iter().filter(|f| f.starts_with("diverged-"));
        assert_eq!(bundles.count(), 3, "each has its own conversation");
    }

    #[tokio::test]
    async fn an_archived_workspace_answers_only_that_it_was() {
        let fx = fx();
        fx.sync(A, 1, "one").await;
        assert!(fx.store.archive_hosted(ID, A).unwrap());
        assert!(poll(&fx.store, ID).unwrap().archived_at.is_some());
        let e = begin(&fx.store, &fx.dirs, ID).await.unwrap_err();
        assert!(e.to_string().contains("was archived on"), "{e}");
        let e = claim(&fx.store, &fx.dirs, ID, &m(B), Some(1)).await;
        assert!(e.is_err());
    }

    #[tokio::test]
    async fn what_a_killed_sync_off_left_is_swept() {
        let fx = fx();
        fx.sync(A, 1, "base").await;
        claim(&fx.store, &fx.dirs, ID, &m(B), Some(1))
            .await
            .unwrap();
        fx.sync(A, 1, "late").await;
        fx.stage("half").await;
        let before = (fx.refs(), fx.files());
        sweep_orphans(&fx.store, &fx.dirs).await.unwrap();
        assert_eq!((fx.refs(), fx.files()), before, "still hosted");

        let ws = WorkspaceId(7);
        assert!(fx.store.stop_hosting(ws, ID, B, None).unwrap());
        sweep_orphans(&fx.store, &fx.dirs).await.unwrap();
        let refs = fx.refs();
        assert!(refs.contains("diverged") && refs.lines().count() == 1);
        assert_eq!(fx.files(), [format!("diverged-{A}-1.tar")]);
    }
}
