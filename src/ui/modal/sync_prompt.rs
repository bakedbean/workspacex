//! The prompt to pick a synced workspace up here, and to turn sync on or
//! off. `app::pickup` moves it from stage to stage.

use crate::data::store::{RepoId, ReportedState, WorkspaceId};
use crate::sync::host::Hosted;
use crate::sync::pickup::{Edited, NoAnswer, Step};
use crate::ui::drawer::Hint;

/// The workspace a prompt is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subject {
    pub repo: RepoId,
    /// Its copy on this machine, if there is one.
    pub workspace: Option<WorkspaceId>,
    /// Its sync id; `None` while it isn't synced.
    pub uuid: Option<String>,
    pub name: String,
    /// The machine that hosts it, a name in `shared_hosts`; `None` for this
    /// one.
    pub host: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SyncPrompt {
    pub subject: Subject,
    pub stage: Stage,
}

#[derive(Debug, Clone)]
pub enum Stage {
    /// Asking the host how things stand.
    Checking,
    /// Pick it up?
    Ask(Standing),
    PickingUp {
        step: Option<Step>,
        /// It was asked for at the end of the agent's turn.
        wait_for_turn: bool,
    },
    NoAnswer {
        why: NoAnswer,
        wait_for_turn: bool,
    },
    Edited {
        why: Edited,
        take_over: Option<i64>,
        wait_for_turn: bool,
    },
    /// The copy here is of no more use, for this reason.
    Stale {
        why: String,
        /// Where work done here that is nowhere else was saved.
        diverged: Option<String>,
    },
    /// Turn sync on, or off with what that would mean.
    ConfirmOn,
    ConfirmOff {
        why: String,
    },
    Switching {
        on: bool,
    },
    /// It is done, with what there is to know.
    Report(String),
}

/// Who has the workspace, by its host's record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Standing {
    pub active: Active,
    /// Age of the last sync.
    pub synced: Option<String>,
    /// What the agent there does; `None` if no dashboard there was heard
    /// from lately.
    pub agent: Option<Option<ReportedState>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Active {
    On(String),
    Nowhere,
    /// Here: an earlier pickup was cut short.
    Here,
}

impl Standing {
    pub fn new(row: &Hosted, me: &str, now_ms: i64) -> Self {
        let clean = |s: &str| s.replace(|c: char| c.is_control(), "");
        Self {
            active: match &row.active {
                None => Active::Nowhere,
                Some(m) if m.id == me => Active::Here,
                Some(m) => Active::On(clean(&m.name)),
            },
            synced: row
                .synced_at
                .map(|at| crate::util::time::format_age(now_ms - at)),
            agent: row.agent_now(),
        }
    }

    pub fn mid_turn(&self) -> bool {
        matches!(self.active, Active::On(_)) && self.agent == Some(Some(ReportedState::Working))
    }

    fn text(&self, name: &str) -> String {
        let synced = match &self.synced {
            Some(age) => format!("Last sync: {age} ago."),
            None => "It was never synced completely.".into(),
        };
        match &self.active {
            Active::Here => format!("{name} was being picked up here, but that didn't finish."),
            Active::Nowhere => {
                format!("{name} was handed over and no machine has it now.\n{synced}")
            }
            Active::On(machine) => {
                let agent = match self.agent {
                    Some(Some(ReportedState::Working)) => "Its agent is in the middle of a turn.",
                    Some(Some(ReportedState::Busy)) => {
                        "Its agent is between turns, with work in the background."
                    }
                    Some(Some(ReportedState::Waiting)) => "Its agent is waiting.",
                    Some(Some(ReportedState::Blocked)) => {
                        "Its agent is blocked and needs an answer."
                    }
                    Some(Some(ReportedState::Done)) => "Its agent is done.",
                    Some(None) => "Its agent hasn't reported what it is doing.",
                    None => {
                        "wsx was not heard from there lately. It has to run there to hand the \
                         workspace over."
                    }
                };
                format!("{name} is active on {machine}. {synced}\n{agent}")
            }
        }
    }
}

const YES_NO: &[Hint<'static>] = &[("y", "yes"), ("n", "cancel")];

impl SyncPrompt {
    /// The title, text and keys to show.
    pub fn view(&self, spinner: char) -> (&'static str, String, &'static [Hint<'static>]) {
        let name = &self.subject.name;
        let host = self.subject.host.as_deref().unwrap_or("this machine");
        match &self.stage {
            Stage::Checking => (
                "pick up workspace",
                format!("{spinner} asking {host} about {name}…"),
                &[("esc", "cancel")],
            ),
            Stage::Ask(s) if s.mid_turn() => (
                "pick up workspace",
                format!("{}\n\nPick it up here?", s.text(name)),
                &[("y", "now"), ("w", "when the turn ends"), ("n", "cancel")],
            ),
            Stage::Ask(s) => (
                "pick up workspace",
                format!("{}\n\nPick it up here?", s.text(name)),
                YES_NO,
            ),
            Stage::PickingUp {
                step,
                wait_for_turn,
            } => {
                let line = match step {
                    None => format!("picking up {name}"),
                    Some(s) => s.to_string(),
                };
                let more = match step {
                    Some(Step::Asking { .. }) if *wait_for_turn => {
                        "\nIt does so when its agent's turn ends."
                    }
                    Some(Step::SettingUp) => "\nThe workspace can be used already.",
                    _ => "",
                };
                let keys: &[Hint] = if self.can_cancel() {
                    &[("esc", "cancel")]
                } else {
                    &[("esc", "hide")]
                };
                (
                    "pick up workspace",
                    format!("{spinner} {line}…{more}"),
                    keys,
                )
            }
            Stage::NoAnswer { why, .. } => {
                let m = &why.machine;
                (
                    "no answer",
                    format!(
                        "{m} did not hand over {name} within {}s; is wsx running there?\n\
                         Its last sync was {} ago. You can continue from that. What was done \
                         on {m} since then is kept there, but won't be part of the workspace.",
                        why.waited.as_secs(),
                        why.sync_age(),
                    ),
                    &[
                        ("w", "keep waiting"),
                        ("t", "take over from the last sync"),
                        ("esc", "cancel"),
                    ],
                )
            }
            Stage::Edited { why, .. } => (
                "edited here",
                format!(
                    "{name} was edited here while it was active on another machine. Nothing \
                     was replaced, and the edits are saved as {}.\n\n\
                     Put the workspace's current state in their place?",
                    why.saved
                ),
                &[("r", "replace the edits"), ("esc", "cancel")],
            ),
            Stage::Stale { why, diverged } => {
                let kept = diverged.as_ref().map_or(String::new(), |d| {
                    format!("\nWork done here that is nowhere else was saved as {d}.")
                });
                (
                    "stale copy",
                    format!(
                        "The copy of {name} on this machine is not in use anymore: {why}.{kept}\n\n\
                         Archive the copy? That deletes its worktree and branch here."
                    ),
                    &[("y", "archive"), ("n", "keep")],
                )
            }
            Stage::ConfirmOn => (
                "sync workspace",
                format!(
                    "Turn sync on for {name}?\n\
                     This machine will host it: others with it in shared_hosts can pick the \
                     workspace up while it can be reached over ssh."
                ),
                YES_NO,
            ),
            Stage::ConfirmOff { why } => (
                "sync workspace",
                format!("Turn sync off for {name}?\n{why}"),
                YES_NO,
            ),
            Stage::Switching { on } => (
                "sync workspace",
                format!(
                    "{spinner} turning sync {} for {name}…",
                    if *on { "on" } else { "off" }
                ),
                &[("esc", "hide")],
            ),
            Stage::Report(text) => ("synced workspace", text.clone(), &[("esc", "close")]),
        }
    }

    /// Whether giving up now leaves everything as it was. Once the workspace
    /// was claimed it doesn't.
    pub fn can_cancel(&self) -> bool {
        matches!(
            &self.stage,
            Stage::PickingUp {
                step: None | Some(Step::Asking { .. }),
                ..
            }
        )
    }

    /// Whether something is under way that reports to this prompt.
    pub fn is_busy(&self) -> bool {
        matches!(
            self.stage,
            Stage::Checking | Stage::PickingUp { .. } | Stage::Switching { .. }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::host::Heard;

    fn row(agent: Option<Heard>) -> Hosted {
        Hosted {
            uuid: "u".into(),
            origin: "o".into(),
            slug: "feat".into(),
            epoch: 3,
            active: Some(crate::data::sync::Machine {
                id: "b".into(),
                name: "laptop".into(),
            }),
            returned: false,
            token: None,
            work: None,
            head: None,
            synced_at: Some(1_000_000 - 240_000),
            request: None,
            archived_at: None,
            seen: agent,
        }
    }

    fn ask(seen: Option<Heard>) -> (String, Vec<&'static str>) {
        let prompt = SyncPrompt {
            subject: Subject {
                repo: RepoId(1),
                workspace: None,
                uuid: Some("u".into()),
                name: "feat".into(),
                host: Some("mini".into()),
            },
            stage: Stage::Ask(Standing::new(&row(seen), "a", 1_000_000)),
        };
        let (_, text, keys) = prompt.view('*');
        (text, keys.iter().map(|(_, what)| *what).collect())
    }

    #[test]
    fn the_question_says_what_is_known_of_the_other_machine() {
        let heard = |ago_ms, agent: Option<&str>| {
            Some(Heard {
                ago_ms,
                agent: agent.map(String::from),
            })
        };
        let (text, keys) = ask(heard(5_000, Some("working")));
        assert!(text.contains("feat is active on laptop. Last sync: 4m ago."));
        assert!(text.contains("in the middle of a turn"), "{text}");
        assert_eq!(keys, ["now", "when the turn ends", "cancel"]);

        let (text, keys) = ask(heard(5_000, Some("done")));
        assert!(text.contains("agent is done"), "{text}");
        assert_eq!(keys, ["yes", "cancel"]);

        // What it did minutes ago says nothing about now.
        for old in [heard(300_000, Some("working")), None] {
            let (text, keys) = ask(old);
            assert!(text.contains("not heard from there lately"), "{text}");
            assert_eq!(keys, ["yes", "cancel"]);
        }
    }
}
