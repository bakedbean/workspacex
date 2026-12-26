//! argv -> [`CliAction`].
//!
//! `parse_args` reads the leading group token and hands the rest of the
//! iterator to that group's parser. Group parsers live one per file and
//! mirror the groups in [`super::groups::GROUPS`].

use super::action::{CliAction, HelpTopic};
use super::groups::group_name;
use crate::error::{Error, Result};

pub(crate) mod agent;
pub(crate) mod config;
pub(crate) mod desktop;
pub(crate) mod new;
pub(crate) mod repo;
pub(crate) mod reporting;
pub(crate) mod series;
pub(crate) mod stack;
pub(crate) mod sync_host;
pub(crate) mod theme;
pub(crate) mod workspace;

use agent::parse_agent;
use config::parse_config;
use desktop::{parse_desktop, parse_menubar, parse_remote, parse_setup, parse_waybar};
use new::parse_new;
use repo::parse_repo;
use reporting::{parse_context, parse_recap, parse_status};
use series::parse_series;
use stack::parse_stack;
use theme::parse_theme;
use workspace::{parse_shared, parse_workspace};

/// The dashed help flags. Bare `help` is handled separately — only in a
/// subcommand position — because it is a legitimate argument value/name
/// elsewhere (e.g. a repo named `help`).
fn is_help_flag(tok: &str) -> bool {
    matches!(tok, "--help" | "-h")
}

fn is_version(tok: &str) -> bool {
    matches!(tok, "--version" | "-V")
}

pub(in crate::cli) type Args = dyn Iterator<Item = String>;

/// Trailing flags of a read-only inspection command.
#[derive(Debug, Default)]
pub(in crate::cli) struct ReadFlags {
    /// `--workspace <repo>/<slug>`: inspect another workspace.
    pub workspace: Option<String>,
    /// `--json`: machine-readable output. Only accepted when the caller
    /// passes `json_ok`.
    pub json: bool,
}

/// Consume the trailing flags of a read-only inspection command (`agent
/// list`, `status show`, `recap show`, `context show`). Anything else —
/// including `--json` where it isn't supported — is a usage error naming
/// `usage`.
pub(in crate::cli) fn parse_read_flags(
    it: &mut Args,
    usage: &str,
    json_ok: bool,
) -> Result<ReadFlags> {
    let mut flags = ReadFlags::default();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--workspace" => {
                // A flag in the value slot means the value was forgotten
                // (`--workspace --json`); say that, not "no repo named --json".
                let value =
                    it.next()
                        .filter(|v| !v.starts_with("--"))
                        .ok_or_else(|| Error::Usage {
                            group: None,
                            msg: "--workspace needs value (<repo>/<slug>)".into(),
                        })?;
                flags.workspace = Some(value);
            }
            "--json" if json_ok => flags.json = true,
            other => {
                return Err(Error::Usage {
                    group: None,
                    msg: format!("unexpected argument: {other} (usage: {usage})"),
                });
            }
        }
    }
    Ok(flags)
}

pub fn parse_args(args: Vec<String>) -> Result<CliAction> {
    let mut rest: Vec<String> = args.into_iter().skip(1).collect();
    let first = if rest.is_empty() {
        None
    } else {
        Some(rest.remove(0))
    };

    match first.as_deref() {
        None => return Ok(CliAction::Tui { select: None }),
        // Match the literal `help` subcommand before the is_help() flag guard,
        // so `wsx help <group>` resolves the group instead of collapsing to Root.
        Some("help") => {
            let topic = match rest.first().and_then(|s| group_name(s)) {
                Some(g) => HelpTopic::Group(g),
                None => HelpTopic::Root,
            };
            return Ok(CliAction::Help(topic));
        }
        Some(t) if is_help_flag(t) => return Ok(CliAction::Help(HelpTopic::Root)),
        Some(t) if is_version(t) => return Ok(CliAction::Version),
        Some("--select") => {
            let Some(target) = rest.first().cloned() else {
                return Err(Error::Usage {
                    group: None,
                    msg: "--select needs <repo>/<slug>".into(),
                });
            };
            let Some((repo, slug)) = target.split_once('/') else {
                return Err(Error::Usage {
                    group: None,
                    msg: "--select target must be <repo>/<slug>".into(),
                });
            };
            return Ok(CliAction::Tui {
                select: Some((repo.to_string(), slug.to_string())),
            });
        }
        _ => {}
    }

    let group = first.as_deref().expect("None handled above");

    // Before the help scan below: a `--help` after the repo is task text.
    if group == "new" {
        return parse_new(&mut rest.into_iter()).map_err(|e| tag_group(e, group));
    }

    // Per-group help. `--help`/`-h` are flag-style and may appear anywhere
    // (`wsx agent send --help`); bare `help` is only a help request in the
    // subcommand slot (`wsx agent help`), since it is a valid value/name
    // elsewhere (e.g. `wsx repo remove help` removes a repo named `help`).
    let wants_group_help =
        rest.iter().any(|a| is_help_flag(a)) || rest.first().map(|a| a.as_str()) == Some("help");
    if wants_group_help {
        if let Some(g) = group_name(group) {
            return Ok(CliAction::Help(HelpTopic::Group(g)));
        }
    }

    let mut it = rest.into_iter();
    match group {
        "repo" => parse_repo(&mut it).map_err(|e| tag_group(e, group)),
        "config" => parse_config(&mut it).map_err(|e| tag_group(e, group)),
        "theme" => parse_theme(&mut it).map_err(|e| tag_group(e, group)),
        "remote" => parse_remote(&mut it).map_err(|e| tag_group(e, group)),
        "shared" => parse_shared(&mut it).map_err(|e| tag_group(e, group)),
        "workspace" => parse_workspace(&mut it).map_err(|e| tag_group(e, group)),
        "agent" => parse_agent(&mut it).map_err(|e| tag_group(e, group)),
        "setup" => parse_setup(&mut it).map_err(|e| tag_group(e, group)),
        "status" => parse_status(&mut it).map_err(|e| tag_group(e, group)),
        "recap" => parse_recap(&mut it).map_err(|e| tag_group(e, group)),
        "series" => parse_series(&mut it).map_err(|e| tag_group(e, group)),
        "stack" => parse_stack(&mut it).map_err(|e| tag_group(e, group)),
        "context" => parse_context(&mut it).map_err(|e| tag_group(e, group)),
        "waybar" => parse_waybar(&mut it).map_err(|e| tag_group(e, group)),
        "desktop" => parse_desktop(&mut it).map_err(|e| tag_group(e, group)),
        "menubar" => parse_menubar(&mut it).map_err(|e| tag_group(e, group)),
        "sync-host" => sync_host::parse_sync_host(&mut it),
        "mobile" => match it.next() {
            None => Ok(CliAction::Mobile),
            Some(other) => Err(Error::Usage {
                group: Some("mobile"),
                msg: format!("unexpected argument: {other} (usage: wsx mobile)"),
            }),
        },
        other => Err(Error::Usage {
            group: None,
            msg: format!("unknown command: {other}"),
        }),
    }
}

fn tag_group(e: Error, group: &str) -> Error {
    match e {
        Error::Usage { group: None, msg } => Error::Usage {
            group: group_name(group),
            msg,
        },
        other => other,
    }
}
