//! What the dashboard knows about synced workspaces: this machine's links,
//! and what their hosts said last. `App::refresh` reads the first from the
//! store; `app::sync` asks the hosts in the background.

use crate::app::App;
use crate::commands::sync::{Listed, Listing};
use crate::data::store::{Repo, WorkspaceId};
use crate::data::sync::{HostedSync, WorkspaceSync};
use crate::sync::host::Hosted;
use crate::ui::dashboard::synced::{ElsewhereItem, SyncBadge};
use std::collections::HashMap;

/// A workspace whose agents work is synced every 30 seconds. One that wasn't
/// for twice as long is behind.
const BEHIND_MS: i64 = 60_000;

/// How long a machine that asked for a workspace gets to claim it, once it is
/// free: it looks every second.
const REQUEST_MS: i64 = 10_000;

#[derive(Default)]
pub struct Synced {
    /// This machine's links, by workspace.
    pub links: HashMap<WorkspaceId, WorkspaceSync>,
    /// The records of the workspaces hosted here, by sync id.
    pub hosted: HashMap<String, HostedSync>,
    /// What each host listed when it last answered.
    pub listed: Vec<Listed>,
    /// Hosts that answered the last time they were asked.
    pub answered: Vec<String>,
    /// `(name, error)` of those that didn't.
    pub failed: Vec<(String, String)>,
    /// When a workspace active here was last known to be the same as on its
    /// host (epoch ms).
    pub checked: HashMap<WorkspaceId, i64>,
    /// Why archives of synced workspaces were refused, until the user has
    /// seen it.
    pub refused: Vec<String>,
    /// Asks the hosts now rather than at the next interval.
    pub ask_again: std::sync::Arc<tokio::sync::Notify>,
}

/// Names from other machines may not drive the terminal.
fn clean(s: &mut String) {
    s.retain(|c| !c.is_control());
}

impl Synced {
    /// Take in a new listing. A host that didn't answer keeps what it listed
    /// before: its workspaces are still there.
    pub fn update(&mut self, new: Listing) {
        let silent = |w: &Listed| {
            new.failed
                .iter()
                .any(|f| Some(f.host.as_str()) == w.host.as_deref())
        };
        let mut listed: Vec<Listed> = std::mem::take(&mut self.listed)
            .into_iter()
            .filter(silent)
            .collect();
        listed.extend(new.workspaces);
        for w in &mut listed {
            clean(&mut w.hosted.slug);
            if let Some(m) = &mut w.hosted.active {
                clean(&mut m.name);
            }
        }
        listed.sort_by(|a, b| a.hosted.slug.cmp(&b.hosted.slug));
        self.listed = listed;
        self.answered = new.answered;
        self.failed = new
            .failed
            .into_iter()
            .map(|f| (f.host, f.error.replace(|c: char| c.is_control(), " ")))
            .collect();
    }

    /// The host's record of `uuid`, as far as it is known here.
    pub fn record(&self, uuid: &str) -> Option<Hosted> {
        if let Some(h) = self.hosted.get(uuid) {
            return Some(h.clone().into());
        }
        let mut listed = self.listed.iter();
        Some(listed.find(|w| w.hosted.uuid == uuid)?.hosted.clone())
    }

    /// The workspaces hosted here that another machine sent back and that this
    /// one should restore now, each with when that was.
    pub fn to_take_back(&self, now_ms: i64) -> Vec<(String, i64)> {
        let due = |h: &&HostedSync| {
            let sent_at = h.last.as_ref().map_or(0, |l| l.synced_at);
            let mut links = self.links.values();
            let link = links.find(|l| l.uuid == h.uuid);
            h.returned
                && h.archived_at.is_none()
                // `look_after` gives a copy up that lost the workspace. Work
                // done there that is nowhere else is for the user to see.
                && link.is_none_or(|l| !l.active && l.diverged.is_none())
                // A machine that asked for it before it was sent back.
                && (h.request.is_none() || now_ms - sent_at >= REQUEST_MS)
        };
        let due = self.hosted.values().filter(due);
        due.filter_map(|h| Some((h.uuid.clone(), h.last.as_ref()?.synced_at)))
            .collect()
    }

    /// Why the copy linked by `link` is of no more use, if so.
    pub fn stale_reason(&self, link: &WorkspaceSync) -> Option<String> {
        if link.active {
            return None;
        }
        let host = link.host.as_deref();
        match self.record(&link.uuid) {
            Some(row) => row
                .archived_at
                .map(|_| format!("it was archived on {}", host.unwrap_or("this machine"))),
            None => {
                let host = host.filter(|h| self.answered.iter().any(|a| a == h))?;
                Some(format!("sync was turned off for it on {host}"))
            }
        }
    }

    /// The badge for workspace `id`; `None` if it isn't synced. `error` says
    /// that its last sync failed.
    pub fn badge(&self, id: WorkspaceId, error: bool, me: &str, now_ms: i64) -> Option<SyncBadge> {
        let link = self.links.get(&id)?;
        let row = self.record(&link.uuid);
        if link.active {
            if link.leaving {
                return Some(SyncBadge::HandingOver);
            }
            let checked = self.checked.get(&id).copied();
            if !error && checked.is_some_and(|at| now_ms - at < BEHIND_MS) {
                return Some(SyncBadge::Synced);
            }
            let last = checked.or(row.and_then(|r| r.synced_at));
            return Some(SyncBadge::Pending(
                last.map(|at| crate::util::time::format_age(now_ms - at)),
            ));
        }
        Some(if link.diverged.is_some() {
            SyncBadge::Diverged
        } else if self.stale_reason(link).is_some() {
            SyncBadge::Stale
        } else {
            // A record that says this machine is active at the epoch it left
            // is only older than that.
            let taken = |r: &Hosted| r.epoch > link.epoch;
            away(row.as_ref(), me, taken)
        })
    }
}

/// The badge of a workspace that isn't active here, from its host's record.
/// `taken` tells whether that this machine is active, if it says so, is true.
fn away(row: Option<&Hosted>, me: &str, taken: impl Fn(&Hosted) -> bool) -> SyncBadge {
    match row {
        Some(r) => match &r.active {
            None => SyncBadge::Unclaimed,
            Some(m) if m.id != me => SyncBadge::On(Some(m.name.clone())),
            Some(_) if taken(r) => SyncBadge::Unfinished,
            Some(_) => SyncBadge::On(None),
        },
        None => SyncBadge::On(None),
    }
}

impl App {
    /// Read what the store has on synced workspaces.
    pub(crate) fn refresh_synced(&mut self) {
        // A database that is busy for a moment changes nothing.
        let (Ok(links), Ok(hosted)) = (self.store.workspace_syncs(), self.store.hosted_syncs())
        else {
            return;
        };
        self.synced.links = links.into_iter().map(|l| (l.workspace_id, l)).collect();
        self.synced.hosted = hosted.into_iter().map(|h| (h.uuid.clone(), h)).collect();
        // Only the ones that sync need this machine's id, and reading it the
        // first time writes it.
        if !(self.synced.links.is_empty() && self.synced.hosted.is_empty()) {
            self.machine_id = self.store.machine_id().unwrap_or_default();
        }
    }

    /// The machine that archiving workspace `id` sends it back to: its host,
    /// if it is active here and not archived there already.
    pub(crate) fn goes_back_to(&self, id: WorkspaceId) -> Option<String> {
        let link = self.synced.links.get(&id).filter(|l| l.active)?;
        let gone = |r: Hosted| r.archived_at.is_some();
        if self.synced.record(&link.uuid).is_some_and(gone) {
            return None;
        }
        link.host.clone()
    }

    /// The badge of workspace `id`, if it is synced.
    pub(crate) fn sync_badge(&self, id: WorkspaceId, now_ms: i64) -> Option<SyncBadge> {
        let error = self.sync_errors.contains_key(&id);
        self.synced.badge(id, error, &self.machine_id, now_ms)
    }

    /// The synced workspaces of `repos` that have no copy here.
    pub(crate) fn elsewhere_items(&self, repos: &[Repo], now_ms: i64) -> Vec<ElsewhereItem> {
        self.elsewhere()
            .filter_map(|w| {
                let repo = repos.iter().find(|r| Some(&r.name) == w.repo.as_ref())?;
                let h = &w.hosted;
                Some(ElsewhereItem {
                    repo: repo.id,
                    uuid: h.uuid.clone(),
                    slug: h.slug.clone(),
                    badge: away(Some(h), &self.machine_id, |_| true),
                    ago_secs: h.synced_at.map(|at| ((now_ms - at).max(0) / 1000) as u64),
                })
            })
            .collect()
    }

    /// Listed workspaces without a copy here. One of a repo that isn't
    /// registered on this machine has nowhere to go and is left out.
    fn elsewhere(&self) -> impl Iterator<Item = &Listed> {
        self.synced.listed.iter().filter(|w| {
            w.repo.is_some()
                && w.hosted.archived_at.is_none()
                && !self.synced.links.values().any(|l| l.uuid == w.hosted.uuid)
        })
    }

    pub(crate) fn has_elsewhere(&self, repo: &Repo) -> bool {
        self.elsewhere()
            .any(|w| w.repo.as_deref() == Some(repo.name.as_str()))
    }
}

#[cfg(test)]
#[path = "synced_tests.rs"]
mod tests;
