//! A workspace's host, whether that is another machine or this one.

use crate::commands::shared_hosts::{self, SharedHost};
use crate::config::Dirs;
use crate::data::store::Store;
use crate::data::sync::{Machine, PickupRequest, Presence};
use crate::error::{Error, Result};
use crate::git::snapshot::{Snapshot, plumbing};
use crate::sync::host::{self, Begun, Claimed, Commit, Committed, Hosted, Verb};
use serde::de::DeserializeOwned;
use std::io::Read;
use std::path::Path;

pub enum Link {
    Here,
    There(SharedHost),
}

/// The `shared_hosts` entry named `name`, a workspace's host.
pub fn lookup_host(store: &Store, name: &str) -> Result<SharedHost> {
    shared_hosts::lookup(store, name)?.ok_or_else(|| {
        Error::UserInput(format!(
            "this workspace is hosted on {name}, which is not in shared_hosts"
        ))
    })
}

async fn ask<T: DeserializeOwned>(h: &SharedHost, verb: &Verb, input: Option<&[u8]>) -> Result<T> {
    let out = shared_hosts::sync_host(h, verb, input).await?;
    serde_json::from_slice(&out)
        .map_err(|e| Error::UserInput(format!("host {}: bad answer: {e}", h.name)))
}

impl Link {
    /// The link for `WorkspaceSync::host`.
    pub fn new(store: &Store, host: Option<&str>) -> Result<Self> {
        Ok(match host {
            Some(name) => Link::There(lookup_host(store, name)?),
            None => Link::Here,
        })
    }

    /// Name in `shared_hosts`.
    pub fn host(&self) -> Option<&str> {
        match self {
            Link::Here => None,
            Link::There(h) => Some(&h.name),
        }
    }

    pub async fn poll(&self, store: &Store, uuid: &str) -> Result<Hosted> {
        match self {
            Link::Here => host::poll(store, uuid),
            Link::There(h) => {
                let verb = Verb::Poll {
                    uuid: uuid.into(),
                    from: None,
                };
                ask(h, &verb, None).await
            }
        }
    }

    /// `poll`, letting the host know that a dashboard here is running.
    pub async fn check_in(&self, store: &Store, uuid: &str, from: Presence) -> Result<Hosted> {
        match self {
            Link::Here => {
                store.saw_active(uuid, &from)?;
                host::poll(store, uuid)
            }
            Link::There(h) => {
                let verb = Verb::Poll {
                    uuid: uuid.into(),
                    from: Some(from),
                };
                ask(h, &verb, None).await
            }
        }
    }

    pub async fn request(&self, store: &Store, uuid: &str, req: &PickupRequest) -> Result<()> {
        match self {
            Link::Here => store.request_pickup(uuid, req),
            Link::There(h) => {
                let verb = Verb::Request {
                    uuid: uuid.into(),
                    by: req.by.clone(),
                    wait_for_turn: req.wait_for_turn,
                };
                ask::<Hosted>(h, &verb, None).await.map(drop)
            }
        }
    }

    pub async fn cancel(&self, store: &Store, uuid: &str, machine: &str) -> Result<()> {
        match self {
            Link::Here => store.cancel_pickup(uuid, machine),
            Link::There(h) => {
                let verb = Verb::Cancel {
                    uuid: uuid.into(),
                    machine: machine.into(),
                };
                ask::<Hosted>(h, &verb, None).await.map(drop)
            }
        }
    }

    pub async fn claim(
        &self,
        store: &Store,
        dirs: &Dirs,
        uuid: &str,
        by: &Machine,
        take_over: Option<i64>,
    ) -> Result<Claimed> {
        match self {
            Link::Here => host::claim(store, dirs, uuid, by, take_over).await,
            Link::There(h) => {
                let verb = Verb::Claim {
                    uuid: uuid.into(),
                    by: by.clone(),
                    take_over,
                };
                ask(h, &verb, None).await
            }
        }
    }

    pub async fn begin(&self, store: &Store, dirs: &Dirs, uuid: &str) -> Result<Begun> {
        match self {
            Link::Here => host::begin(store, dirs, uuid).await,
            Link::There(h) => ask(h, &Verb::Begin { uuid: uuid.into() }, None).await,
        }
    }

    /// Bring commit `work` from `worktree` to `staging` on the host.
    pub async fn push(
        &self,
        worktree: &Path,
        begun: &Begun,
        work: &str,
        staging: &str,
    ) -> Result<()> {
        match self {
            // The worktree shares its repo's objects.
            Link::Here => {
                plumbing(&begun.repo, &["update-ref", staging, work]).await?;
                Ok(())
            }
            Link::There(h) => {
                shared_hosts::push_commit(h, worktree, &begun.repo, work, staging).await
            }
        }
    }

    pub async fn commit(
        &self,
        store: &Store,
        dirs: &Dirs,
        commit: &Commit,
        state: &[u8],
    ) -> Result<Committed> {
        match self {
            Link::Here => host::commit(store, dirs, commit, state).await,
            Link::There(h) => ask(h, &Verb::Commit(commit.clone()), Some(state)).await,
        }
    }

    /// Bring the claimed sync's code into the repo at `into`, checking that
    /// it is what the claim named.
    pub async fn fetch(&self, into: &Path, from: &Path, uuid: &str, to: &Snapshot) -> Result<()> {
        if let Link::There(h) = self {
            shared_hosts::fetch_ref(h, into, from, &host::sync_ref(uuid, "work")).await?;
        }
        let missing = |_| Error::UserInput("the synced code didn't arrive; try again".into());
        let got = host::read_snapshot(into, &to.work).await.map_err(missing)?;
        if got != *to {
            return Err(Error::UserInput(
                "the host's record of the last sync doesn't match its code".into(),
            ));
        }
        Ok(())
    }

    /// The last sync's bundle.
    pub async fn bundle(&self, store: &Store, dirs: &Dirs, uuid: &str) -> Result<Vec<u8>> {
        match self {
            Link::Here => {
                let mut out = Vec::new();
                host::open_bundle(store, dirs, uuid)?.read_to_end(&mut out)?;
                Ok(out)
            }
            Link::There(h) => {
                shared_hosts::sync_host(h, &Verb::Bundle { uuid: uuid.into() }, None).await
            }
        }
    }
}
