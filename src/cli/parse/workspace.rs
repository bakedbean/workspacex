//! `wsx workspace` and `wsx shared` — the workspace lifecycle, and
//! sharing a workspace's tmux session with another machine.

use super::Args;
use crate::cli::action::{CliAction, TagOp};
use crate::error::{Error, Result};

pub(in crate::cli) fn parse_shared(it: &mut Args) -> Result<CliAction> {
    match it.next().as_deref() {
        Some("list") => {
            let mut json = false;
            let mut all = false;
            let mut only = None;
            while let Some(arg) = it.next() {
                match arg.as_str() {
                    "--json" => json = true,
                    "--all" => all = true,
                    "--only" => {
                        let spec = it.next().unwrap_or_default();
                        let Some((repo, workspace)) = spec
                            .split_once('/')
                            .filter(|(r, w)| !r.is_empty() && !w.is_empty())
                        else {
                            return Err(Error::Usage {
                                group: None,
                                msg: "--only needs <repo>/<workspace>".into(),
                            });
                        };
                        only = Some((repo.to_string(), workspace.to_string()));
                    }
                    other => {
                        return Err(Error::Usage {
                            group: None,
                            msg: format!("unknown arg: {other}"),
                        });
                    }
                }
            }
            Ok(CliAction::SharedList { json, all, only })
        }
        other => Err(Error::Usage {
            group: None,
            msg: match other {
                Some(cmd) => format!("unknown shared command: {cmd}"),
                None => "missing shared command".into(),
            },
        }),
    }
}

pub(in crate::cli) fn parse_workspace(it: &mut Args) -> Result<CliAction> {
    match it.next().as_deref() {
        Some("create") => {
            let repo = it.next().ok_or_else(|| Error::Usage {
                group: None,
                msg:
                    "workspace create <repo> [--name <slug>] [--yolo] [--shared] [--start [--json]] [--agent claude|pi|hermes|codex|omp|agy] [--prompt <text>] [--continues <slug>] [--stack-on <slug> [--at <rev>]] [--sync] [--host <name>]"
                        .into(),
            })?;
            let mut name: Option<String> = None;
            let mut yolo = false;
            let mut shared = false;
            let mut agent: Option<String> = None;
            let mut prompt: Option<String> = None;
            let mut start = false;
            let mut json = false;
            let mut continues: Option<String> = None;
            let mut stack_on: Option<String> = None;
            let mut at: Option<String> = None;
            let mut host: Option<String> = None;
            let mut sync = false;
            while let Some(arg) = it.next() {
                match arg.as_str() {
                    "--continues" => {
                        continues = Some(it.next().ok_or_else(|| Error::Usage {
                            group: None,
                            msg: "--continues needs value (the slug of the workspace this continues)"
                                .into(),
                        })?);
                    }
                    "--stack-on" => {
                        stack_on = Some(it.next().ok_or_else(|| {
                            Error::Usage {
                                group: None,
                                msg:
                                    "--stack-on needs value (the slug of the workspace to stack on)"
                                        .into(),
                            }
                        })?);
                    }
                    "--at" => {
                        at = Some(it.next().ok_or_else(|| Error::Usage {
                            group: None,
                            msg: "--at needs value (a commit on the --stack-on branch)".into(),
                        })?);
                    }
                    "--host" => {
                        host = Some(it.next().ok_or_else(|| Error::Usage {
                            group: None,
                            msg: "--host needs value (a name from the shared_hosts setting)".into(),
                        })?);
                    }
                    "--name" => {
                        name = Some(it.next().ok_or_else(|| Error::Usage {
                            group: None,
                            msg: "--name needs value".into(),
                        })?);
                    }
                    "--prompt" => {
                        prompt = Some(it.next().ok_or_else(|| Error::Usage {
                            group: None,
                            msg: "--prompt needs value (the text to seed the agent with)".into(),
                        })?);
                    }
                    "--yolo" => yolo = true,
                    "--shared" => shared = true,
                    "--start" => start = true,
                    "--sync" => sync = true,
                    "--json" => json = true,
                    "--agent" => {
                        agent = Some(it.next().ok_or_else(|| {
                            Error::Usage {
                                group: None,
                                msg: "--agent needs value (claude, pi, hermes, codex, omp, or agy)"
                                    .into(),
                            }
                        })?);
                    }
                    other => {
                        return Err(Error::Usage {
                            group: None,
                            msg: format!("unknown arg: {other}"),
                        });
                    }
                }
            }
            // Validate against the canonical agent set so this can't drift from
            // `AgentKind` as kinds are added or renamed — the same reason
            // `agent add` validates this way. The hand-maintained chain this
            // replaces would have rejected `omp` on the day it was added.
            if let Some(ref a) = agent
                && !crate::pty::session::AgentKind::ALL
                    .iter()
                    .any(|k| k.display_name() == a)
            {
                let valid = crate::pty::session::AgentKind::ALL
                    .iter()
                    .map(|k| k.display_name())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(Error::Usage {
                    group: None,
                    msg: format!("--agent must be one of [{valid}], got '{a}'"),
                });
            }
            // `--start` is what a remote host's picker runs: sharing is the
            // only way the dashboard can start a workspace for someone else
            // to attach to, so it implies `--shared` rather than refusing.
            if json && !start {
                return Err(Error::Usage {
                    group: None,
                    msg: "--json needs --start".into(),
                });
            }
            if stack_on.is_some() && continues.is_some() {
                return Err(Error::Usage {
                    group: None,
                    msg: "--stack-on and --continues can't be combined (--stack-on already joins the series)"
                        .into(),
                });
            }
            if at.is_some() && stack_on.is_none() {
                return Err(Error::Usage {
                    group: None,
                    msg: "--at needs --stack-on".into(),
                });
            }
            if let Some(host) = host {
                // Series and stacks live in this machine's store, and a prompt
                // is arbitrary text that `agent send --host` carries on stdin.
                for (given, flag, why) in [
                    (
                        continues.is_some(),
                        "--continues",
                        "a series can't span machines",
                    ),
                    (
                        stack_on.is_some(),
                        "--stack-on",
                        "a stack can't span machines",
                    ),
                    (
                        prompt.is_some(),
                        "--prompt",
                        "send it with `wsx agent send --host` afterwards",
                    ),
                    (json, "--json", "it prints no record"),
                    (
                        sync,
                        "--sync",
                        "the machine that turns sync on becomes the host, so run \
                         `wsx workspace sync on` there",
                    ),
                ] {
                    if given {
                        return Err(Error::Usage {
                            group: None,
                            msg: format!("{flag} can't be combined with --host ({why})"),
                        });
                    }
                }
                // `--shared` and `--start` are implied on a host.
                return Ok(CliAction::HostWorkspaceCreate {
                    host,
                    repo,
                    name,
                    yolo,
                    agent,
                });
            }
            Ok(CliAction::WorkspaceCreate {
                repo,
                name,
                yolo,
                shared: shared || start,
                agent,
                prompt,
                start,
                json,
                continues,
                stack_on,
                at,
                sync,
            })
        }
        Some("list") => {
            let mut repo = None;
            let mut json = false;
            for arg in &mut *it {
                match arg.as_str() {
                    "--json" => json = true,
                    _ if repo.is_none() => repo = Some(arg),
                    other => {
                        return Err(Error::Usage {
                            group: None,
                            msg: format!(
                                "unexpected argument: {other} (usage: workspace list [<repo>] [--json])"
                            ),
                        });
                    }
                }
            }
            Ok(CliAction::WorkspaceList { repo, json })
        }
        Some("path") => {
            let repo = it.next().ok_or_else(|| Error::Usage {
                group: None,
                msg: "workspace path <repo> <name>".into(),
            })?;
            let name = it.next().ok_or_else(|| Error::Usage {
                group: None,
                msg: "workspace path <repo> <name>".into(),
            })?;
            Ok(CliAction::WorkspacePath { repo, name })
        }
        Some("rename") => {
            let repo = it.next().ok_or_else(|| Error::Usage {
                group: None,
                msg: "workspace rename <repo> <name> <new-name>".into(),
            })?;
            let name = it.next().ok_or_else(|| Error::Usage {
                group: None,
                msg: "workspace rename <repo> <name> <new-name>".into(),
            })?;
            let new_name = it.next().ok_or_else(|| Error::Usage {
                group: None,
                msg: "workspace rename <repo> <name> <new-name>".into(),
            })?;
            Ok(CliAction::WorkspaceRename {
                repo,
                name,
                new_name,
            })
        }
        Some("archive") => {
            let repo = it.next().ok_or_else(|| Error::Usage {
                group: None,
                msg: "workspace archive <repo> <name> [--keep-worktree] [--force-delete-branch]"
                    .into(),
            })?;
            let name = it.next().ok_or_else(|| Error::Usage {
                group: None,
                msg: "workspace archive <repo> <name> [--keep-worktree] [--force-delete-branch]"
                    .into(),
            })?;
            let mut keep_worktree = false;
            let mut force_delete_branch = false;
            for arg in &mut *it {
                match arg.as_str() {
                    "--keep-worktree" => keep_worktree = true,
                    "--force-delete-branch" => force_delete_branch = true,
                    other => {
                        return Err(Error::Usage {
                            group: None,
                            msg: format!("unknown arg: {other}"),
                        });
                    }
                }
            }
            Ok(CliAction::WorkspaceArchive {
                repo,
                name,
                keep_worktree,
                force_delete_branch,
            })
        }
        Some("tag") => {
            const USAGE: &str = "workspace tag add|rm <tag>... [--workspace <repo>/<slug>] \
                                 | list [--workspace <repo>/<slug> | --all] [--json]";
            let usage = || Error::Usage {
                group: None,
                msg: USAGE.into(),
            };
            let op = match it.next().as_deref() {
                Some("add") => TagOp::Add,
                Some("rm") => TagOp::Rm,
                Some("list") => TagOp::List,
                _ => return Err(usage()),
            };
            let (mut tags, mut workspace, mut all, mut json) = (Vec::new(), None, false, false);
            while let Some(arg) = it.next() {
                match arg.as_str() {
                    "--workspace" => {
                        let value = it.next().filter(|v| !v.starts_with("--"));
                        workspace = Some(value.ok_or_else(|| Error::Usage {
                            group: None,
                            msg: "--workspace needs value (<repo>/<slug>)".into(),
                        })?);
                    }
                    "--all" if op == TagOp::List => all = true,
                    "--json" if op == TagOp::List => json = true,
                    s if s.starts_with("--") => return Err(usage()),
                    _ if op != TagOp::List => tags.push(arg),
                    _ => return Err(usage()),
                }
            }
            if (op != TagOp::List && tags.is_empty()) || (all && workspace.is_some()) {
                return Err(usage());
            }
            Ok(CliAction::WorkspaceTag {
                op,
                tags,
                workspace,
                all,
                json,
            })
        }
        Some("sync") => {
            let usage = || Error::Usage {
                group: None,
                msg: "workspace sync on|off <repo> <name> | list [--json]".into(),
            };
            let op = it.next().ok_or_else(usage)?;
            let args: Vec<String> = it.collect();
            match (op.as_str(), &args[..]) {
                ("on" | "off", [repo, name]) => Ok(CliAction::WorkspaceSync {
                    repo: repo.clone(),
                    name: name.clone(),
                    on: op == "on",
                }),
                ("list", []) => Ok(CliAction::WorkspaceSyncList { json: false }),
                ("list", [flag]) if flag == "--json" => {
                    Ok(CliAction::WorkspaceSyncList { json: true })
                }
                _ => Err(usage()),
            }
        }
        Some("pickup") => {
            let usage = || Error::Usage {
                group: None,
                msg: "workspace pickup <repo> <name> [--host <name>] [--take-over <epoch>] \
                      [--replace-edits]"
                    .into(),
            };
            let (mut names, mut host, mut take_over) = (Vec::new(), None, None);
            let mut replace_edits = false;
            while let Some(arg) = it.next() {
                match arg.as_str() {
                    "--host" => host = Some(it.next().ok_or_else(usage)?),
                    "--take-over" => {
                        let epoch = it.next().and_then(|e| e.parse().ok());
                        take_over = Some(epoch.ok_or_else(usage)?);
                    }
                    "--replace-edits" => replace_edits = true,
                    a if a.starts_with("--") => return Err(usage()),
                    _ => names.push(arg),
                }
            }
            let [repo, name] = names.try_into().map_err(|_| usage())?;
            Ok(CliAction::WorkspacePickup {
                repo,
                name,
                host,
                take_over,
                replace_edits,
            })
        }
        Some(sub @ ("share" | "unshare")) => {
            let shared = sub == "share";
            let usage = if shared {
                "workspace share <repo> <name> [--restart [--json]]"
            } else {
                "workspace unshare <repo> <name>"
            };
            let usage_err = || Error::Usage {
                group: None,
                msg: usage.into(),
            };
            let repo = it.next().ok_or_else(usage_err)?;
            let name = it.next().ok_or_else(usage_err)?;
            let mut restart = false;
            let mut json = false;
            for arg in &mut *it {
                match arg.as_str() {
                    "--restart" if shared => restart = true,
                    "--json" if shared => json = true,
                    other => {
                        return Err(Error::Usage {
                            group: None,
                            msg: format!("unknown arg: {other}"),
                        });
                    }
                }
            }
            if json && !restart {
                return Err(Error::Usage {
                    group: None,
                    msg: "--json needs --restart".into(),
                });
            }
            Ok(CliAction::WorkspaceShare {
                repo,
                name,
                shared,
                restart,
                json,
            })
        }
        other => Err(Error::Usage {
            group: None,
            msg: match other {
                Some(cmd) => format!("unknown workspace command: {cmd}"),
                None => "missing workspace command".into(),
            },
        }),
    }
}
