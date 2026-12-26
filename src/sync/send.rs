//! Sending a workspace's state to its host, from the machine it is active
//! on. When that machine is the host, the same steps run without ssh.

use crate::commands::shared_hosts::{self, SharedHost};
use crate::config::Dirs;
use crate::data::messages::{Delivery, MessageScope};
use crate::data::store::{Repo, Store, Workspace};
use crate::data::sync::WorkspaceSync;
use crate::error::{Error, Result};
use crate::git::snapshot::{self, plumbing};
use crate::pty::session::AgentKind;
use crate::sync::bundle::{self, Agent, Manifest, Recap};
use crate::sync::host::{self, Begun, Commit, Committed, Verb};
use std::path::{Path, PathBuf};

/// The `shared_hosts` entry named `name`, a workspace's host.
pub fn lookup_host(store: &Store, name: &str) -> Result<SharedHost> {
    shared_hosts::lookup(store, name)?.ok_or_else(|| {
        Error::UserInput(format!(
            "this workspace is hosted on {name}, which is not in shared_hosts"
        ))
    })
}

/// Send the workspace's current state to its host. Nothing about the
/// workspace or its running agents changes.
pub async fn send(
    store: &Store,
    dirs: &Dirs,
    ws: &Workspace,
    sync: &WorkspaceSync,
) -> Result<Committed> {
    let repo = store.repos()?.into_iter().find(|r| r.id == ws.repo_id);
    let repo = repo.ok_or_else(|| Error::UserInput("the workspace has no repo".into()))?;
    let include = store.repo_sync_include(repo.id)?;
    check_ignored(&ws.worktree_path, &include).await?;
    let snapshot = snapshot::take(&ws.worktree_path).await?;
    // Held in memory: it has the included files, which are often secrets.
    let state = pack(store, ws, &include)?;

    let host = match &sync.host {
        Some(name) => Some(lookup_host(store, name)?),
        None => None,
    };
    let uuid = sync.uuid.clone();
    let begun: Begun = match &host {
        Some(h) => {
            let verb = Verb::Begin { uuid: uuid.clone() };
            serde_json::from_slice(&shared_hosts::sync_host(h, &verb, None).await?)?
        }
        None => host::begin(store, dirs, &uuid).await?,
    };
    let staging = host::staging_ref(&uuid, &begun.token)?;
    push(host.as_ref(), &repo, ws, &begun, &snapshot.work, &staging).await?;
    let commit = Commit {
        uuid,
        machine: store.machine_id()?,
        epoch: sync.epoch,
        staged: begun.token,
        bytes: state.len() as u64,
        release: false,
    };
    match &host {
        Some(h) => {
            let verb = Verb::Commit(commit);
            let out = shared_hosts::sync_host(h, &verb, Some(&state)).await?;
            Ok(serde_json::from_slice(&out)?)
        }
        None => host::commit(store, dirs, &commit, &state[..]).await,
    }
}

async fn push(
    host: Option<&SharedHost>,
    repo: &Repo,
    ws: &Workspace,
    begun: &Begun,
    work: &str,
    staging: &str,
) -> Result<()> {
    match host {
        Some(h) => {
            shared_hosts::push_commit(h, &ws.worktree_path, &begun.repo, work, staging).await
        }
        // The worktree shares its repo's objects.
        None => {
            plumbing(&repo.path, &["update-ref", staging, work]).await?;
            Ok(())
        }
    }
}

/// Refuse `sync_include` files that git doesn't ignore, tracked ones too: the
/// snapshot would put their current content in the object store, where secrets
/// must not go.
async fn check_ignored(worktree: &Path, include: &[String]) -> Result<()> {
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

fn pack(store: &Store, ws: &Workspace, include: &[String]) -> Result<Vec<u8>> {
    let mut agents = Vec::new();
    for a in store.workspace_agents(ws.id)? {
        // Other kinds keep their sessions elsewhere and don't travel yet.
        let session_id = a
            .agent_session_id
            .filter(|id| a.agent == AgentKind::Claude && bundle::check_session_id(id).is_ok());
        let queued = store
            .list_messages(MessageScope::To(a.id), true, usize::MAX)?
            .into_iter()
            .filter(|m| m.delivered_at.is_none() && m.delivery != Delivery::Keys)
            .map(|m| m.body)
            .collect();
        agents.push(Agent {
            kind: a.agent.display_name().to_string(),
            ordinal: a.ordinal,
            primary: a.is_primary,
            session_id,
            queued,
        });
    }
    let recap = store.workspace_recap(ws.id)?.unwrap_or_default();
    let manifest = Manifest {
        version: bundle::VERSION,
        slug: ws.name.clone(),
        branch: ws.branch.clone(),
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
    let transcripts = crate::pty::session::claude_session_dir(&ws.worktree_path)
        .unwrap_or_else(|| PathBuf::from("/nonexistent"));
    let mut out = Vec::new();
    bundle::write(
        &mut out,
        &manifest,
        &transcripts,
        &ws.worktree_path,
        include,
    )?;
    Ok(out)
}
