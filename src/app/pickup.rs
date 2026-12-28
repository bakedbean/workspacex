//! Picking up synced workspaces from the dashboard, and turning sync on and
//! off: what `Modal::Sync` shows, and the job behind it.
//!
//! There is one job at a time, on a thread of its own. `App::poll_sync_job`
//! looks after it on every tick. A user can hide the prompt of a job that
//! can't be cancelled; what comes of it is shown once nothing else is.

use crate::app::sync::on_thread;
use crate::app::{App, SelectionTarget};
use crate::commands::shared_hosts;
use crate::commands::sync as switch;
use crate::data::store::{Store, Workspace, WorkspaceId};
use crate::error::{Error, Result};
use crate::sync::host::Hosted;
use crate::sync::link::Link;
use crate::sync::pickup::{self, Options, PickedUp, Step, Stopped};
use crate::ui::View;
use crate::ui::modal::Modal;
use crate::ui::modal::sync_prompt::{Stage, Standing, Subject, SyncPrompt};
use crate::util::time::now_ms;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// How long quitting waits for a pickup to withdraw its request.
const QUIT_WAIT: Duration = Duration::from_secs(5);

/// What the running job is for, and where it reports.
pub struct Job {
    subject: Subject,
    kind: Kind,
    step: Arc<Mutex<Option<Step>>>,
    cancel: CancellationToken,
    done: oneshot::Receiver<Result<Done>>,
}

#[derive(Clone, Copy)]
enum Kind {
    Check,
    Pickup {
        take_over: Option<i64>,
        wait_for_turn: bool,
    },
    Switch {
        on: bool,
    },
}

enum Done {
    Checked(Box<Hosted>),
    PickedUp(std::result::Result<PickedUp, Stopped>),
    Switched(String),
}

/// How to pick up, as far as the user has a say in it.
#[derive(Debug, Clone, Copy, Default)]
pub struct How {
    pub wait_for_turn: bool,
    pub take_over: Option<i64>,
    pub replace_edits: bool,
}

impl Kind {
    fn stage(self, step: Option<Step>) -> Stage {
        match self {
            Kind::Check => Stage::Checking,
            Kind::Pickup { wait_for_turn, .. } => Stage::PickingUp {
                step,
                wait_for_turn,
            },
            Kind::Switch { on } => Stage::Switching { on },
        }
    }
}

impl Job {
    fn prompt(&self) -> Modal {
        let step = self.step.lock().unwrap().clone();
        show(self.subject.clone(), self.kind.stage(step))
    }
}

fn show(subject: Subject, stage: Stage) -> Modal {
    Modal::Sync(Box::new(SyncPrompt { subject, stage }))
}

fn error(message: String) -> Modal {
    Modal::Error { message }
}

impl App {
    /// The synced workspace `id`, or one that isn't yet.
    fn sync_subject(&self, id: WorkspaceId) -> Option<Subject> {
        let (repo, ws) = self.workspaces.iter().find(|(_, w)| w.id == id)?;
        let link = self.synced.links.get(&id);
        Some(Subject {
            repo: *repo,
            workspace: Some(id),
            uuid: link.map(|l| l.uuid.clone()),
            name: ws.name.clone(),
            host: link.and_then(|l| l.host.clone()),
        })
    }

    /// Offer to pick up the copy `id`, which isn't active here. `false` if
    /// there is no way to.
    pub(crate) fn offer_pickup(&mut self, id: WorkspaceId) -> bool {
        self.refresh_synced();
        let Some(subject) = self.sync_subject(id) else {
            return false;
        };
        let Some(link) = self.synced.links.get(&id) else {
            return false;
        };
        if self.dirs.is_none() || link.active {
            return false;
        }
        let diverged = link.diverged.clone();
        match self.synced.stale_reason(link) {
            Some(why) => self.modal = Some(show(subject, Stage::Stale { why, diverged })),
            None => self.check_pickup(subject),
        }
        true
    }

    /// Offer to pick up a workspace that has no copy here.
    pub(crate) fn offer_pickup_elsewhere(&mut self, uuid: &str) {
        if let Some(subject) = self.elsewhere_subject(uuid) {
            self.check_pickup(subject);
        }
    }

    fn elsewhere_subject(&self, uuid: &str) -> Option<Subject> {
        let mut listed = self.synced.listed.iter();
        let found = listed.find(|w| w.hosted.uuid == uuid)?;
        let mut repos = self.repos.iter();
        let repo = repos.find(|r| Some(&r.name) == found.repo.as_ref())?;
        Some(Subject {
            repo: repo.id,
            workspace: None,
            uuid: Some(uuid.into()),
            name: found.hosted.slug.clone(),
            host: found.host.clone(),
        })
    }

    /// Ask the host how the workspace stands now: what was listed can be half
    /// a minute old.
    fn check_pickup(&mut self, subject: Subject) {
        let (host, uuid) = (subject.host.clone(), subject.uuid.clone());
        self.start(subject, Kind::Check, |_, _| {
            move |store: Store, _| async move {
                let uuid = uuid.unwrap_or_default();
                let link = Link::new(&store, host.as_deref())?;
                Ok(Done::Checked(Box::new(link.poll(&store, &uuid).await?)))
            }
        });
    }

    /// Pick the workspace up as `how` says.
    pub(crate) fn pick_up(&mut self, subject: Subject, how: How) {
        let Some(repo) = self.repos.iter().find(|r| r.id == subject.repo).cloned() else {
            return;
        };
        let kind = Kind::Pickup {
            take_over: how.take_over,
            wait_for_turn: how.wait_for_turn,
        };
        let of = subject.clone();
        self.start(subject, kind, move |step, cancel| {
            let opts = Options {
                host: of.host,
                uuid: of.uuid,
                take_over: how.take_over,
                replace_edits: how.replace_edits,
                wait_for_turn: how.wait_for_turn,
                cancel,
                ..Options::default()
            };
            move |store: Store, dirs| async move {
                let say = |s: Step| *step.lock().unwrap() = Some(s);
                let done = pickup::pickup(&store, &dirs, &repo, &of.name, &opts, &say).await;
                Ok(Done::PickedUp(done))
            }
        });
    }

    /// Turn sync on or off for the workspace.
    pub(crate) fn switch_sync(&mut self, subject: Subject, on: bool) {
        let found = self
            .workspaces
            .iter()
            .find(|(_, w)| Some(w.id) == subject.workspace);
        let Some(ws): Option<Workspace> = found.map(|(_, w)| w.clone()) else {
            return;
        };
        self.start(subject, Kind::Switch { on }, |_, _| {
            move |store: Store, dirs| async move {
                let report = if on {
                    switch::on(&store, &dirs, &ws).await?
                } else {
                    switch::off(&store, &dirs, &ws).await?
                };
                Ok(Done::Switched(report))
            }
        });
    }

    /// Run a job, unless one is running: then that one is shown instead.
    fn start<J, F>(
        &mut self,
        subject: Subject,
        kind: Kind,
        job: impl FnOnce(Arc<Mutex<Option<Step>>>, CancellationToken) -> J,
    ) where
        J: FnOnce(Store, crate::config::Dirs) -> F + Send + 'static,
        F: Future<Output = Result<Done>>,
    {
        let Some(dirs) = self.dirs.clone() else {
            return;
        };
        if self.sync_job.is_none() {
            let (step, cancel) = (Arc::default(), CancellationToken::new());
            let work = job(Arc::clone(&step), cancel.clone());
            let done =
                on_thread(move || async move { work(Store::open(&dirs.db_path())?, dirs).await });
            self.sync_job = Some(Job {
                subject,
                kind,
                step,
                cancel,
                done,
            });
        }
        self.modal = self.sync_job.as_ref().map(Job::prompt);
    }

    /// The user doesn't want to see the running job anymore, which is also
    /// given up if it can be.
    pub(crate) fn dismiss_sync_job(&mut self, prompt: &SyncPrompt) {
        self.modal = None;
        match &self.sync_job {
            // Nothing depends on the answer.
            Some(j) if matches!(j.kind, Kind::Check) => self.sync_job = None,
            // It has yet to withdraw its request, which `poll_sync_job` awaits.
            Some(j) if prompt.can_cancel() => j.cancel.cancel(),
            _ => {}
        }
    }

    /// Whether a job works on workspace `id`, which must stay as it is.
    pub(crate) fn sync_job_on(&self, id: WorkspaceId) -> bool {
        self.sync_job.as_ref().is_some_and(|j| {
            let uuid = self.synced.links.get(&id).map(|l| &l.uuid);
            j.subject.workspace == Some(id) || (uuid.is_some() && j.subject.uuid.as_ref() == uuid)
        })
    }

    /// Whether a prompt wouldn't be in the way of what the user is doing now.
    fn is_free(&self) -> bool {
        matches!(self.view, View::Dashboard)
            && self.modal.is_none()
            && self.dashboard.filter.is_none()
    }

    /// Show how far the job is, or what came of it, and archives that were
    /// refused.
    pub(crate) fn poll_sync_job(&mut self) {
        let free = self.is_free();
        if free && !self.synced.refused.is_empty() {
            self.modal = Some(error(self.synced.refused.remove(0)));
            return;
        }
        let Some(job) = &mut self.sync_job else {
            return;
        };
        let shown = matches!(&self.modal, Some(Modal::Sync(p)) if p.is_busy());
        if !shown && !free {
            return;
        }
        let done = match job.done.try_recv() {
            Err(oneshot::error::TryRecvError::Empty) => {
                if shown {
                    self.modal = Some(job.prompt());
                }
                return;
            }
            Err(oneshot::error::TryRecvError::Closed) => {
                Err(Error::UserInput("it crashed; see the log".into()))
            }
            Ok(done) => done,
        };
        let Some(job) = self.sync_job.take() else {
            return;
        };
        self.modal = None;
        // A listing from before must not undo what is shown now.
        self.synced.ask_again.notify_one();
        if let Err(e) = self.refresh() {
            tracing::warn!(error = %e, "refresh after a sync job failed");
        }
        self.finish(job, done, shown);
    }

    fn finish(&mut self, job: Job, done: Result<Done>, shown: bool) {
        let Job { subject, kind, .. } = job;
        let name = subject.name.clone();
        let (take_over, wait_for_turn) = match kind {
            Kind::Pickup {
                take_over,
                wait_for_turn,
            } => (take_over, wait_for_turn),
            _ => (None, false),
        };
        let stage = match done {
            Ok(Done::Checked(row)) if row.archived_at.is_some() => {
                let host = subject.host.as_deref().unwrap_or("this machine");
                self.stale(&subject, format!("it was archived on {host}"))
            }
            Ok(Done::Checked(row)) => Stage::Ask(Standing::new(&row, &self.machine_id, now_ms())),
            Ok(Done::PickedUp(Ok(up))) => return self.picked_up(up, shown),
            Ok(Done::PickedUp(Err(Stopped::NoAnswer(why)))) => {
                Stage::NoAnswer { why, wait_for_turn }
            }
            Ok(Done::PickedUp(Err(Stopped::Edited(why)))) => Stage::Edited {
                why,
                take_over,
                wait_for_turn,
            },
            Ok(Done::PickedUp(Err(Stopped::Archived { .. }))) => {
                let host = subject.host.as_deref().unwrap_or("this machine");
                self.stale(&subject, format!("it was archived on {host}"))
            }
            Ok(Done::PickedUp(Err(Stopped::Other(Error::Cancelled)))) => return,
            Ok(Done::PickedUp(Err(Stopped::Other(e)))) => {
                self.modal = Some(error(format!("{name} was not picked up: {}", e.reason())));
                return;
            }
            Ok(Done::Switched(report)) => {
                if matches!(kind, Kind::Switch { on: true })
                    && let Some(id) = subject.workspace
                {
                    self.synced.checked.insert(id, now_ms());
                }
                if !shown {
                    return;
                }
                Stage::Report(report)
            }
            Err(e) => {
                self.modal = Some(error(match kind {
                    Kind::Check => format!("{name} can't be picked up: {}", e.reason()),
                    Kind::Pickup { .. } => format!("{name} was not picked up: {}", e.reason()),
                    Kind::Switch { .. } => e.reason(),
                }));
                return;
            }
        };
        self.modal = Some(show(subject, stage));
    }

    /// What to say of a workspace that is gone from its host.
    fn stale(&self, subject: &Subject, why: String) -> Stage {
        match subject.workspace {
            Some(id) => Stage::Stale {
                why,
                diverged: self.synced.links.get(&id).and_then(|l| l.diverged.clone()),
            },
            None => Stage::Report(format!("{} can't be picked up: {why}.", subject.name)),
        }
    }

    fn picked_up(&mut self, up: PickedUp, shown: bool) {
        let id = up.workspace.id;
        if shown {
            self.dashboard.selection = Some(SelectionTarget::Workspace(id));
            if let Err(e) = crate::app::session::attach_workspace(self, id) {
                self.modal = Some(error(e.to_string()));
            }
        }
        if !up.notes.is_empty()
            && self.modal.is_none()
            && let Some(subject) = self.sync_subject(id)
        {
            let text = format!("{} was picked up.\n{}", subject.name, up.notes.join("\n"));
            self.modal = Some(show(subject, Stage::Report(text)));
        }
    }

    /// The sync toggle for the selected row: ask first, or say why it can't
    /// be used.
    pub(crate) fn offer_sync_toggle(&mut self) {
        match self.selected_target() {
            Some(SelectionTarget::Workspace(id)) => self.offer_sync_toggle_of(id),
            Some(SelectionTarget::Elsewhere { uuid, .. }) if self.dirs.is_some() => {
                self.refresh_synced();
                let Some(subject) = self.elsewhere_subject(&uuid) else {
                    return;
                };
                self.modal = Some(error(format!(
                    "{} has no copy on this machine. Its sync is turned off on {}, the \
                     machine that hosts it.",
                    subject.name,
                    subject.host.as_deref().unwrap_or("this machine"),
                )));
            }
            _ => {}
        }
    }

    /// The sync toggle for workspace `id`.
    pub(crate) fn offer_sync_toggle_of(&mut self, id: WorkspaceId) {
        if self.dirs.is_none() {
            return;
        }
        self.refresh_synced();
        let Some(subject) = self.sync_subject(id) else {
            return;
        };
        self.modal = Some(match self.sync_job.as_ref() {
            Some(job) => job.prompt(),
            None => match self.toggle_stage(id) {
                Ok(stage) => show(subject, stage),
                Err(why) => error(why),
            },
        });
    }

    fn toggle_stage(&self, id: WorkspaceId) -> std::result::Result<Stage, String> {
        let Some(link) = self.synced.links.get(&id) else {
            return Ok(Stage::ConfirmOn);
        };
        if link.leaving {
            return Err("It is being handed over to another machine right now.".into());
        }
        if let Some(why) = self.synced.stale_reason(link) {
            return Ok(Stage::ConfirmOff {
                why: format!(
                    "This copy is of no more use to it: {why}. It stays here as a workspace of its own."
                ),
            });
        }
        match &link.host {
            None if link.active => Ok(Stage::ConfirmOff {
                why: "Copies on other machines go stale, and can't be picked up anymore.".into(),
            }),
            None => Err(
                "It is hosted here but active on another machine. Pick it up here first \
                 (enter), then turn sync off."
                    .into(),
            ),
            Some(host) => {
                let known = shared_hosts::lookup(&self.store, host).map_err(|e| e.reason())?;
                if known.is_none() && link.active {
                    // The host is gone for good: this machine can take its place.
                    return Ok(Stage::ConfirmOn);
                }
                let gone =
                    self.synced.answered.contains(host) && self.synced.record(&link.uuid).is_none();
                if gone {
                    return Ok(Stage::ConfirmOff {
                        why: format!("{host} doesn't host it anymore."),
                    });
                }
                Err(format!("It is hosted on {host}; turn sync off there."))
            }
        }
    }
}

/// Withdraw the request of a pickup that is still waiting, so that the other
/// machine doesn't stop its agents for nobody. Whatever else is under way
/// gets as long to finish; it can be run again.
pub(crate) async fn on_quit(job: Option<Job>) {
    let Some(job) = job else { return };
    if matches!(job.kind, Kind::Check) {
        return;
    }
    job.cancel.cancel();
    if tokio::time::timeout(QUIT_WAIT, job.done).await.is_err() {
        eprintln!("{}: stopped before it was done", job.subject.name);
    }
}

#[cfg(test)]
#[path = "pickup_tests.rs"]
mod tests;
