//! `wsx workspace sync on|off|list`.

use crate::commands::shared_hosts;
use crate::config::Dirs;
use crate::data::store::{Store, Workspace, WorkspaceState, now_ms};
use crate::data::sync::{WorkspaceSync, new_uuid};
use crate::error::{Error, Result};
use crate::sync::host::{self, Committed, Hosted, Info, Verb};
use crate::sync::{origin, send};
use serde::Serialize;

fn repo_path(store: &Store, ws: &Workspace) -> Result<std::path::PathBuf> {
    let repo = store.repos()?.into_iter().find(|r| r.id == ws.repo_id);
    Ok(repo
        .ok_or_else(|| Error::UserInput("the workspace has no repo".into()))?
        .path)
}

/// Turn sync on, making this machine the host, and do the first sync. When
/// it is on already, sync now. Returns what to tell the user.
pub async fn on(store: &Store, dirs: &Dirs, ws: &Workspace) -> Result<String> {
    if ws.state != WorkspaceState::Ready {
        return Err(Error::UserInput(format!(
            "workspace {} is not ready to sync",
            ws.name
        )));
    }
    let before = store.workspace_sync(ws.id)?;
    if let Some(sync) = &before {
        if !sync.active {
            return Err(Error::UserInput(format!(
                "{} is synced and active on another machine",
                ws.name
            )));
        }
        // A host the user removed from `shared_hosts` is gone for good. One
        // that is listed but doesn't have the workspace, or doesn't answer,
        // is an error: hosting it here as well could fork it.
        let gone = match &sync.host {
            Some(name) => shared_hosts::lookup(store, name)?.is_none(),
            None => false,
        };
        if !gone {
            return resync(store, dirs, ws, sync).await;
        }
    }
    let url = origin::of(&repo_path(store, ws)?).await.ok_or_else(|| {
        Error::UserInput(
            "synced workspaces need a repo with an `origin` remote other machines share".into(),
        )
    })?;
    // Other machines name the repo by its origin, so it must be unambiguous.
    origin::find_repo(store, &url).await?;

    let me = host::this_machine(store)?;
    let sync = WorkspaceSync {
        workspace_id: ws.id,
        uuid: new_uuid(),
        host: None,
        epoch: 1,
        active: true,
        left: None,
    };
    store.start_hosting(&sync, before.as_ref(), &url, &ws.name, &me)?;
    if let Err(e) = send::send(store, dirs, ws, &sync).await {
        // The first error is the one to report.
        let repo = repo_path(store, ws)?;
        let _ = host::forget(
            store,
            dirs,
            &repo,
            ws.id,
            &sync.uuid,
            &me.id,
            before.as_ref(),
        )
        .await;
        return Err(e);
    }
    Ok(format!(
        "sync is on for {}; {} hosts it\n\
         to pick it up elsewhere, that machine needs ssh access to this one and an entry \
         for it in shared_hosts (wsx config edit shared_hosts)",
        ws.name, me.name
    ))
}

/// Whether `host` has the workspace. An error when it can't be asked.
async fn hosts(store: &Store, host: &str, uuid: &str) -> Result<bool> {
    let host = send::lookup_host(store, host)?;
    let out = shared_hosts::sync_host(&host, &Verb::Info, None).await?;
    let info: Info = serde_json::from_slice(&out)?;
    Ok(info.workspaces.iter().any(|w| w.uuid == uuid))
}

async fn resync(
    store: &Store,
    dirs: &Dirs,
    ws: &Workspace,
    sync: &WorkspaceSync,
) -> Result<String> {
    if let Some(host) = &sync.host {
        let has = hosts(store, host, &sync.uuid).await.map_err(|e| {
            Error::UserInput(format!(
                "{}\nif {host} is gone for good, remove it from shared_hosts and turn sync \
                 on again to host the workspace here",
                e.reason()
            ))
        })?;
        if !has {
            return Err(Error::UserInput(format!(
                "{host} doesn't host {} (anymore); to host it here, turn sync off here first",
                ws.name
            )));
        }
    }
    let host = sync.host.as_deref().unwrap_or("this machine");
    match send::send(store, dirs, ws, sync).await? {
        Committed::Accepted => Ok(format!(
            "sync is already on for {}, hosted on {host}; synced it now",
            ws.name
        )),
        Committed::Stale { saved } => Err(Error::UserInput(format!(
            "{} was picked up on another machine; its state here was saved on {host} as {saved}",
            ws.name
        ))),
    }
}

/// Turn sync off, on the host and while the workspace is active there. A
/// copy whose host no longer has the workspace is just unlinked.
pub async fn off(store: &Store, dirs: &Dirs, ws: &Workspace) -> Result<String> {
    let sync = store
        .workspace_sync(ws.id)?
        .ok_or_else(|| Error::UserInput(format!("{} is not synced", ws.name)))?;
    if let Some(host) = sync.host {
        if hosts(store, &host, &sync.uuid).await.is_ok_and(|has| !has) {
            store.delete_workspace_sync(ws.id)?;
            return Ok(format!(
                "sync is off for {}; {host} no longer hosted it",
                ws.name
            ));
        }
        return Err(Error::UserInput(format!(
            "{} is hosted on {host}; turn sync off there",
            ws.name
        )));
    }
    let repo = repo_path(store, ws)?;
    let me = store.machine_id()?;
    let kept = host::forget(store, dirs, &repo, ws.id, &sync.uuid, &me, None)
        .await
        .map_err(|e| {
            Error::UserInput(format!(
                "can't turn sync off for {}: {}",
                ws.name,
                e.reason()
            ))
        })?;
    let mut report = format!(
        "sync is off for {}; copies on other machines are stale now",
        ws.name
    );
    if !kept.is_empty() {
        report.push_str("\nkept work that had diverged: ");
        report.push_str(&kept.join(", "));
    }
    Ok(report)
}

/// What `sync list` found.
#[derive(Debug, Serialize)]
pub struct Listing {
    pub workspaces: Vec<Listed>,
    /// Hosts that could not be asked.
    pub failed: Vec<Failed>,
}

#[derive(Debug, Serialize)]
pub struct Listed {
    /// Name in `shared_hosts`; `None` when hosted here.
    pub host: Option<String>,
    /// This machine's name for the repo, if it has it.
    pub repo: Option<String>,
    pub active_here: bool,
    #[serde(flatten)]
    pub hosted: Hosted,
}

#[derive(Debug, Serialize)]
pub struct Failed {
    pub host: String,
    pub error: String,
}

/// The synced workspaces hosted here and on every shared host.
pub async fn list(store: &Store) -> Result<Listing> {
    let mut repos = std::collections::HashMap::new();
    for r in store.repos()? {
        if let Some(url) = origin::of(&r.path).await {
            repos.insert(url, r.name);
        }
    }
    let here = host::info(store)?;
    let me = here.machine.id.clone();
    let hosts = shared_hosts::list(store)?;
    let asked = hosts.iter().map(async |h| -> Result<Info> {
        let out = shared_hosts::sync_host(h, &Verb::Info, None).await?;
        serde_json::from_slice(&out)
            .map_err(|e| Error::UserInput(format!("host {}: bad answer: {e}", h.name)))
    });
    let answers = futures::future::join_all(asked).await;

    let mut out = Listing {
        workspaces: Vec::new(),
        failed: Vec::new(),
    };
    let mut seen = std::collections::HashSet::from([me.clone()]);
    let mut add = |host: Option<String>, info: Info| {
        out.workspaces
            .extend(info.workspaces.into_iter().map(|hosted| Listed {
                host: host.clone(),
                repo: repos.get(&hosted.origin).cloned(),
                active_here: hosted.active.as_ref().is_some_and(|m| m.id == me),
                hosted,
            }));
    };
    add(None, here);
    for (h, answer) in hosts.into_iter().zip(answers) {
        match answer {
            // A machine can be listed twice, or be this one.
            Ok(info) if !seen.insert(info.machine.id.clone()) => {}
            Ok(info) => add(Some(h.name), info),
            Err(e) => out.failed.push(Failed {
                host: h.name,
                error: e.reason(),
            }),
        }
    }
    Ok(out)
}

/// One tab-separated line per workspace: repo, slug, host, where it is
/// active, epoch, age of the last sync.
pub fn render(list: &Listing) -> String {
    if list.workspaces.is_empty() {
        return "no synced workspaces\n".into();
    }
    let mut out = String::new();
    for w in &list.workspaces {
        let h = &w.hosted;
        let active = match &h.active {
            _ if w.active_here => "active here".to_string(),
            Some(m) => format!("active on {}", m.name),
            None => "not active".into(),
        };
        let synced = h.synced_at.map_or("never synced".to_string(), |at| {
            format!(
                "synced {} ago",
                crate::util::time::format_age(now_ms() - at)
            )
        });
        let line = [
            w.repo.as_deref().unwrap_or(&h.origin),
            &h.slug,
            &format!("hosted {}", w.host.as_deref().unwrap_or("here")),
            &active,
            &format!("epoch {}", h.epoch),
            &synced,
        ]
        .join("\t");
        // Names come from other machines: none may drive the terminal.
        out.extend(line.chars().filter(|c| *c == '\t' || !c.is_control()));
        out.push('\n');
    }
    out
}
