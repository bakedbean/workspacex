//! `wsx sync-host` — run by other machines over ssh, never typed by a
//! person, so it is left out of the help. `sync::host::Verb::command` writes
//! what this reads.

use super::Args;
use crate::cli::action::CliAction;
use crate::data::store::ReportedState;
use crate::data::sync::{Machine, Presence, Release};
use crate::error::{Error, Result};
use crate::sync::host::{Commit, PROTOCOL, Verb};

fn usage(msg: impl std::fmt::Display) -> Error {
    Error::Usage {
        group: None,
        msg: format!("sync-host: {msg}"),
    }
}

fn number<T: std::str::FromStr>(flag: &str, value: Option<String>) -> Result<T> {
    let value = value.ok_or_else(|| usage(format!("missing {flag}")))?;
    value
        .parse()
        .map_err(|_| usage(format!("bad {flag}: {value:?}")))
}

pub(in crate::cli) fn parse_sync_host(it: &mut Args) -> Result<CliAction> {
    let mut protocol = PROTOCOL;
    let mut verb = it.next();
    if verb.as_deref() == Some("--protocol") {
        protocol = number("--protocol", it.next())?;
        verb = it.next();
    }
    let verb = verb.ok_or_else(|| usage("missing verb"))?;
    // Another protocol's arguments may not parse; `run` refuses it anyway,
    // with a message that says which machine to upgrade.
    if verb == "info" || protocol != PROTOCOL {
        return Ok(CliAction::SyncHost {
            protocol,
            verb: Verb::Info,
        });
    }
    let uuid = it.next().ok_or_else(|| usage("missing id"))?;
    let (mut machine, mut name, mut epoch) = (None, None, None);
    let (mut staged, mut bytes, mut agent) = (None, None, None);
    let (mut release, mut wait_for_turn, mut take_over) = (Release::No, false, None);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--machine" => machine = it.next(),
            "--name" => name = it.next(),
            "--epoch" => epoch = it.next(),
            "--staged" => staged = it.next(),
            "--bytes" => bytes = it.next(),
            "--agent" => {
                let state = it.next().and_then(|s| ReportedState::from_stored(&s));
                agent = Some(state.ok_or_else(|| usage("bad --agent"))?);
            }
            "--release" => release = Release::ToAny,
            "--return" => release = Release::ToHost,
            "--wait" => wait_for_turn = true,
            "--force" => take_over = Some(number("--force", it.next())?),
            other => return Err(usage(format!("unknown arg: {other}"))),
        }
    }
    if verb == "poll" {
        let from = machine.map(|machine| Presence { machine, agent });
        return Ok(CliAction::SyncHost {
            protocol,
            verb: Verb::Poll { uuid, from },
        });
    }
    let machine = || machine.ok_or_else(|| usage("missing --machine"));
    let by = |id: String| Machine {
        name: name.unwrap_or_else(|| id.clone()),
        id,
    };
    let verb = match verb.as_str() {
        "begin" => Verb::Begin { uuid },
        "commit" => Verb::Commit(Commit {
            uuid,
            machine: machine()?,
            epoch: number("--epoch", epoch)?,
            staged: staged.ok_or_else(|| usage("missing --staged"))?,
            bytes: number("--bytes", bytes)?,
            release,
        }),
        "request" => Verb::Request {
            uuid,
            by: by(machine()?),
            wait_for_turn,
        },
        "cancel" => Verb::Cancel {
            uuid,
            machine: machine()?,
        },
        "claim" => Verb::Claim {
            uuid,
            by: by(machine()?),
            take_over,
        },
        "bundle" => Verb::Bundle { uuid },
        other => return Err(usage(format!("unknown verb: {other}"))),
    };
    Ok(CliAction::SyncHost { protocol, verb })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_line_reads_back_as_its_verb() {
        let uuid = "31779d79-0e0b-42d1-afd4-67eab976c811".to_string();
        let by = Machine {
            id: uuid.clone(),
            name: "Eben's Mac $(x)".into(),
        };
        let commit = |release| {
            Verb::Commit(Commit {
                uuid: uuid.clone(),
                machine: uuid.clone(),
                epoch: 3,
                staged: format!("17-{uuid}"),
                bytes: 99,
                release,
            })
        };
        for verb in [
            Verb::Info,
            Verb::Begin { uuid: uuid.clone() },
            commit(Release::No),
            commit(Release::ToAny),
            commit(Release::ToHost),
            Verb::Request {
                uuid: uuid.clone(),
                by: by.clone(),
                wait_for_turn: true,
            },
            Verb::Cancel {
                uuid: uuid.clone(),
                machine: uuid.clone(),
            },
            Verb::Poll {
                uuid: uuid.clone(),
                from: None,
            },
            Verb::Poll {
                uuid: uuid.clone(),
                from: Some(Presence {
                    machine: uuid.clone(),
                    agent: Some(ReportedState::Busy),
                }),
            },
            Verb::Claim {
                uuid: uuid.clone(),
                by,
                take_over: Some(4),
            },
            Verb::Bundle { uuid: uuid.clone() },
        ] {
            let line = format!("wsx {}", verb.command().unwrap());
            let args = shlex::split(&line).unwrap();
            match crate::cli::parse_args(args).unwrap() {
                CliAction::SyncHost {
                    protocol,
                    verb: got,
                } => {
                    assert_eq!((protocol, got), (PROTOCOL, verb), "{line}");
                }
                other => panic!("{line}: {other:?}"),
            }
        }
    }

    #[test]
    fn a_newer_protocols_arguments_still_reach_the_version_check() {
        let args = "wsx sync-host --protocol 9 commit --new-flag".split(' ');
        let got = crate::cli::parse_args(args.map(String::from).collect()).unwrap();
        assert!(matches!(got, CliAction::SyncHost { protocol: 9, .. }));
    }
}
