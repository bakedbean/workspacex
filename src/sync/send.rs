//! Sending a workspace's state to its host, from the machine it is active
//! on. When that machine is the host, the same steps run without ssh.

use crate::config::Dirs;
use crate::data::messages::{Delivery, MessageScope};
use crate::data::store::{Repo, Store, Workspace};
use crate::data::sync::{Release, WorkspaceSync};
use crate::error::{Error, Result};
use crate::git::snapshot::{self, Snapshot, plumbing};
use crate::pty::session::AgentKind;
use crate::sync::bundle::{self, Agent, Manifest, Recap};
use crate::sync::host::{self, Commit, Committed, Hosted};
use crate::sync::link::Link;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Starts the session id of an agent whose conversation didn't come along.
/// A recorded id that has no session makes the agent start fresh, where no id
/// at all would make it resume whatever last ran in its directory.
pub(super) const NO_SESSION: &str = "moved-";

/// The first words of the message that tells an agent it moved. It is about
/// one move only, so it doesn't travel with the next.
pub(super) const MOVED: &str = "This workspace was just moved here from another machine";

/// Tells whether a workspace changed since it was last sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    work: String,
    files: u64,
    manifest: u64,
}

impl std::fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {:x} {:x}", self.work, self.files, self.manifest)
    }
}

impl Fingerprint {
    /// What to record as sent for a state that was just picked up: its work
    /// is on the host already, but the manifest will differ.
    pub fn picked_up(snapshot: &Snapshot, files: u64) -> String {
        format!("{} {files:x} -", snapshot.work)
    }

    /// Whether code and conversations are as in the sync recorded as `sent`,
    /// so that nothing is lost if this state is dropped.
    pub fn same_work(&self, sent: Option<&str>) -> bool {
        let mine = format!("{} {:x} ", self.work, self.files);
        sent.is_some_and(|s| s.starts_with(&mine))
    }
}

/// A workspace's state, before reading what goes in the bundle.
pub struct Look {
    pub snapshot: Snapshot,
    pub fingerprint: Fingerprint,
    /// Messages in the manifest that no agent has seen yet.
    queued: Vec<i64>,
    manifest: Manifest,
    include: Vec<String>,
    transcripts: PathBuf,
}

pub fn repo_of(store: &Store, ws: &Workspace) -> Result<Repo> {
    let repo = store.repos()?.into_iter().find(|r| r.id == ws.repo_id);
    repo.ok_or_else(|| Error::UserInput("the workspace has no repo".into()))
}

pub async fn look(store: &Store, ws: &Workspace, sync: &WorkspaceSync) -> Result<Look> {
    use std::hash::{Hash, Hasher};
    let include = store.repo_sync_include(ws.repo_id)?;
    check_ignored(&ws.worktree_path, &include).await?;
    let snapshot = snapshot::take(&ws.worktree_path).await?;
    let (manifest, queued) = describe(store, ws, sync)?;
    let transcripts = crate::pty::session::claude_session_dir(&ws.worktree_path)
        .unwrap_or_else(|| PathBuf::from("/nonexistent"));
    let files = bundle::files_stamp(&manifest, &transcripts, &ws.worktree_path, &include)?;
    let mut hash = std::hash::DefaultHasher::new();
    serde_json::to_string(&manifest)?.hash(&mut hash);
    Ok(Look {
        fingerprint: Fingerprint {
            work: snapshot.work.clone(),
            files,
            manifest: hash.finish(),
        },
        snapshot,
        queued,
        manifest,
        include,
        transcripts,
    })
}

pub struct Sent {
    pub outcome: Committed,
    pub snapshot: Snapshot,
    pub fingerprint: Fingerprint,
    /// Ids of the queued messages that went along.
    pub queued: Vec<i64>,
}

/// Send the workspace's current state to its host, and give it up if `release`
/// says so: once the host accepts that, another machine can claim it. The
/// caller holds the `sync::lock`, and has stopped the agents if releasing.
///
/// An error means that the workspace is still active here as far as anyone
/// can tell. If the host did take a release after all and the connection
/// failed for longer than this waits, `handover::standing` finds out later.
pub async fn send(
    store: &Store,
    dirs: &Dirs,
    ws: &Workspace,
    sync: &WorkspaceSync,
    release: Release,
) -> Result<Sent> {
    let link = Link::new(store, sync.host.as_deref())?;
    let look = look(store, ws, sync).await?;
    // Held in memory: it has the included files, which are often secrets.
    let mut state = Vec::new();
    bundle::write(
        &mut state,
        &look.manifest,
        &look.transcripts,
        &ws.worktree_path,
        &look.include,
    )?;

    let begun = link.begin(store, dirs, &sync.uuid).await?;
    let staging = host::staging_ref(&sync.uuid, &begun.token)?;
    let work = &look.snapshot.work;
    link.push(&ws.worktree_path, &begun, work, &staging).await?;
    if release != Release::No {
        // First, so that it is known even if this process dies right after
        // the host lets go.
        store.set_sync_left(ws.id, &look.snapshot)?;
    }
    let commit = Commit {
        uuid: sync.uuid.clone(),
        machine: store.machine_id()?,
        epoch: sync.epoch,
        staged: begun.token,
        bytes: state.len() as u64,
        release,
    };
    let outcome = match link.commit(store, dirs, &commit, &state).await {
        Err(e) if release != Release::No => {
            match released_anyway(store, &link, sync, &look.snapshot).await {
                true => Committed::Accepted,
                false => return Err(e),
            }
        }
        done => done?,
    };
    if outcome == Committed::Accepted {
        store.set_sync_sent(ws.id, &look.fingerprint.to_string())?;
    }
    Ok(Sent {
        outcome,
        snapshot: look.snapshot,
        fingerprint: look.fingerprint,
        queued: look.queued,
    })
}

/// Whether a release whose answer got lost did arrive. Sending it again with
/// a new token can't tell, because that is refused either way.
async fn released_anyway(
    store: &Store,
    link: &Link,
    sync: &WorkspaceSync,
    sent: &Snapshot,
) -> bool {
    for wait in [0, 1, 3] {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        if let Ok(row) = link.poll(store, &sync.uuid).await {
            return has_released(&row, sync.epoch, &sent.work);
        }
    }
    false
}

/// Whether the host's `row` shows that the machine that was active at `epoch`
/// released the workspace with `work`. Only that machine can end its epoch
/// with nobody active; a higher epoch means that someone claimed it since.
fn has_released(row: &Hosted, epoch: i64, work: &str) -> bool {
    row.work.as_deref() == Some(work)
        && (row.epoch > epoch || (row.epoch == epoch && row.active.is_none()))
}

/// Refuse `sync_include` files that git doesn't ignore, tracked ones too: the
/// snapshot would put their current content in the object store, where secrets
/// must not go.
pub(super) async fn check_ignored(worktree: &Path, include: &[String]) -> Result<()> {
    if include.is_empty() {
        return Ok(());
    }
    let list = ["--literal-pathspecs", "ls-files", "-c", "-o"];
    let mut args = [&list[..], &["--exclude-standard", "--"]].concat();
    args.extend(include.iter().map(String::as_str));
    let seen = plumbing(worktree, &args).await?;
    match seen.lines().next() {
        Some(path) => Err(Error::UserInput(format!(
            "{path} is in sync_include but git doesn't ignore it, so it would be stored in \
             git; list only files that are untracked and in .gitignore"
        ))),
        None => Ok(()),
    }
}

/// The name a copy goes by on other machines: `alias`, unless this one was
/// renamed since it got a number added to that.
pub(super) fn shared_name<'a>(name: &'a str, alias: Option<&'a str>) -> &'a str {
    let numbered = |a: &&str| {
        let n = name.strip_prefix(a).and_then(|r| r.strip_prefix('-'));
        n.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    alias.filter(numbered).unwrap_or(name)
}

/// The manifest, and the ids of the queued messages in it.
fn describe(store: &Store, ws: &Workspace, sync: &WorkspaceSync) -> Result<(Manifest, Vec<i64>)> {
    let mut agents = Vec::new();
    let mut ids = Vec::new();
    for a in store.workspace_agents(ws.id)? {
        // Other kinds keep their sessions elsewhere and don't travel yet.
        let session_id = a.agent_session_id.filter(|id| {
            a.agent == AgentKind::Claude
                && !id.starts_with(NO_SESSION)
                && bundle::check_session_id(id).is_ok()
        });
        let mut queued = store.list_messages(MessageScope::To(a.id), true, usize::MAX)?;
        queued.retain(|m| m.delivered_at.is_none());
        ids.extend(queued.iter().map(|m| m.id));
        queued.retain(|m| m.delivery != Delivery::Keys && !m.body.starts_with(MOVED));
        agents.push(Agent {
            kind: a.agent.display_name().to_string(),
            ordinal: a.ordinal,
            primary: a.is_primary,
            session_id,
            queued: queued.into_iter().map(|m| m.body).collect(),
        });
    }
    let recap = store.workspace_recap(ws.id)?.unwrap_or_default();
    let manifest = Manifest {
        version: bundle::VERSION,
        slug: shared_name(&ws.name, sync.alias_slug.as_deref()).to_string(),
        branch: shared_name(&ws.branch, sync.alias_branch.as_deref()).to_string(),
        yolo: ws.yolo,
        worktree: ws.worktree_path.clone(),
        os: std::env::consts::OS.to_string(),
        agents,
        tags: ws.tags.iter().map(|t| t.to_string()).collect(),
        recap: Recap {
            goal: recap.goal,
            state: recap.state,
            next: recap.next,
            goal_short: recap.goal_short,
            state_short: recap.state_short,
            next_short: recap.next_short,
        },
    };
    Ok((manifest, ids))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::sync::Machine;

    #[test]
    fn a_numbered_copy_goes_by_its_shared_name() {
        for (name, alias, shared) in [
            ("feat", None, "feat"),
            ("feat-2", Some("feat"), "feat"),
            ("feat-2", None, "feat-2"),
            ("renamed", Some("feat"), "renamed"),
            ("feat-two", Some("feat"), "feat-two"),
        ] {
            assert_eq!(shared_name(name, alias), shared, "{name} {alias:?}");
        }
    }

    #[test]
    fn what_a_row_says_about_a_release_whose_answer_got_lost() {
        let row = |epoch, active: Option<&str>, work: &str| Hosted {
            uuid: "u".into(),
            origin: "o".into(),
            slug: "s".into(),
            epoch,
            active: active.map(|id| Machine {
                id: id.into(),
                name: id.into(),
            }),
            returned: false,
            head: Some("h".into()),
            work: Some(work.into()),
            synced_at: Some(1),
            request: None,
            archived_at: None,
            seen: None,
        };
        assert!(has_released(&row(3, None, "w"), 3, "w"));
        assert!(has_released(&row(4, Some("b"), "w"), 3, "w"), "and claimed");
        assert!(!has_released(&row(3, Some("a"), "w"), 3, "w"), "never came");
        assert!(!has_released(&row(3, Some("a"), "old"), 3, "w"));
        assert!(
            !has_released(&row(4, Some("b"), "old"), 3, "w"),
            "taken over"
        );
    }

    #[test]
    fn a_fingerprint_tells_work_from_bookkeeping() {
        let f = |work: &str, files, manifest| Fingerprint {
            work: work.into(),
            files,
            manifest,
        };
        let sent = f("w", 1, 2).to_string();
        assert!(f("w", 1, 3).same_work(Some(&sent)), "a new recap");
        assert!(!f("w", 2, 2).same_work(Some(&sent)), "a longer transcript");
        assert!(!f("x", 1, 2).same_work(Some(&sent)));
        assert!(!f("w", 1, 2).same_work(None));
    }
}
