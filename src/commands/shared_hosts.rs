//! SSH destinations for accessing shared workspaces on remote hosts.
//! Stored as a newline-separated `name=ssh-destination` blob in the
//! `shared_hosts` setting (e.g. `mini=eben@ebenmini.local`).
//! Unlike `remotes`, which are shell commands, shared hosts are
//! ssh destinations to be used for remote workspace browsing.

use crate::data::store::Store;
use crate::error::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedHost {
    pub name: String,
    pub dest: String,
}

pub fn parse(text: &str) -> Vec<SharedHost> {
    text.lines()
        .filter_map(|raw| {
            let line = raw.trim();
            if line.is_empty() {
                return None;
            }
            let (name, dest) = match line.split_once('=') {
                Some((lhs, rhs)) => (lhs.trim().to_string(), rhs.trim().to_string()),
                None => return None, // Lines without '=' are invalid for shared_hosts
            };
            if name.is_empty() || dest.is_empty() {
                return None;
            }
            // Reject a dest that begins with '-': ssh would parse it as an
            // option (e.g. `-oProxyCommand=…`) rather than a destination, so
            // dropping it here keeps a malformed/hostile config from smuggling
            // ssh flags into the fetch/attach argv.
            if dest.starts_with('-') {
                return None;
            }
            Some(SharedHost { name, dest })
        })
        .collect()
}

/// Returns all configured shared hosts, alphabetized by name.
pub fn list(store: &Store) -> Result<Vec<SharedHost>> {
    let raw = store.get_setting("shared_hosts")?.unwrap_or_default();
    let mut out = parse(&raw);
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Returns the SharedHost for `name`, or `None` if no shared host with that
/// name is configured. When the blob contains duplicate names, the
/// last one wins (matches the order of the underlying blob).
pub fn lookup(store: &Store, name: &str) -> Result<Option<SharedHost>> {
    let raw = store.get_setting("shared_hosts")?.unwrap_or_default();
    Ok(parse(&raw).into_iter().rev().find(|h| h.name == name))
}

pub fn ssh_bin() -> String {
    std::env::var("WSX_SSH_BIN").unwrap_or_else(|_| "ssh".to_string())
}

pub fn parse_shared_list_output(
    stdout: &str,
) -> crate::error::Result<Vec<crate::commands::shared::SharedWorkspaceRecord>> {
    serde_json::from_str(stdout)
        .map_err(|e| crate::error::Error::UserInput(format!("bad shared-list JSON from host: {e}")))
}

/// What a host's `shared list` returned, and whether the host understood
/// `--all` — i.e. runs a wsx new enough to list unshared workspaces and to
/// take `workspace share --restart`.
#[derive(Debug, Clone)]
pub struct SharedListing {
    pub records: Vec<crate::commands::shared::SharedWorkspaceRecord>,
    pub can_share: bool,
}

/// Run `ssh <dest> "sh -lc 'wsx shared list --json --all'"` and parse the
/// result, falling back to plain `--json` (shared workspaces only, no
/// remote sharing) when the host's wsx predates `--all`. Login shell so PATH
/// resolves wsx on the host. Non-zero exit maps to a user-facing error
/// carrying the captured stderr (spec: failure handling).
pub async fn fetch_shared_list(dest: &str) -> crate::error::Result<SharedListing> {
    match run_remote_wsx(dest, "shared list --json --all", REMOTE_TIMEOUT).await {
        Ok(stdout) => Ok(SharedListing {
            records: parse_shared_list_output(&stdout)?,
            can_share: true,
        }),
        Err(e) if e.to_string().contains("unknown arg: --all") => {
            let stdout = run_remote_wsx(dest, "shared list --json", REMOTE_TIMEOUT).await?;
            Ok(SharedListing {
                records: parse_shared_list_output(&stdout)?,
                can_share: false,
            })
        }
        Err(e) => Err(e),
    }
}

/// How long one poll of an attached workspace's record may take. Far below
/// `REMOTE_TIMEOUT`: it runs in the background on a loop, so a hung host
/// should only cost one skipped refresh.
const RECORD_POLL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Run `wsx shared list --json --all --only <repo>/<workspace>` on the host:
/// the one workspace's record, for refreshing an attached remote pane's bars.
/// `Ok(None)` when the host no longer lists it. A host whose wsx predates
/// `--only` fails with `unknown arg: --only`; see [`is_unknown_only_arg`].
pub async fn fetch_shared_record(
    dest: &str,
    repo: &str,
    workspace: &str,
) -> crate::error::Result<Option<crate::commands::shared::SharedWorkspaceRecord>> {
    for name in [repo, workspace] {
        if !shell_safe(name) {
            return Err(crate::error::Error::UserInput(format!(
                "can't poll {name:?} remotely: the name has characters that \
                 would need shell quoting"
            )));
        }
    }
    let stdout = run_remote_wsx(
        dest,
        &format!("shared list --json --all --only {repo}/{workspace}"),
        RECORD_POLL_TIMEOUT,
    )
    .await?;
    Ok(parse_shared_list_output(&stdout)?
        .into_iter()
        .find(|r| r.repo == repo && r.workspace == workspace))
}

/// Whether `e` is an older host rejecting `--only`: polling it again won't help.
pub fn is_unknown_only_arg(e: &crate::error::Error) -> bool {
    e.to_string().contains("unknown arg: --only")
}

/// Run `wsx workspace share <repo> <workspace> --restart --json` on the host:
/// its dashboard shares the workspace and restarts the agents inside tmux,
/// and the command returns once their sessions are live. Returns the
/// workspace's fresh record, carrying the session names to attach to.
pub async fn share_remote(
    dest: &str,
    repo: &str,
    workspace: &str,
) -> crate::error::Result<crate::commands::shared::SharedWorkspaceRecord> {
    for name in [repo, workspace] {
        if !shell_safe(name) {
            return Err(crate::error::Error::UserInput(format!(
                "can't share {name:?} remotely: the name has characters that \
                 would need shell quoting"
            )));
        }
    }
    let stdout = run_remote_wsx(
        dest,
        &format!("workspace share {repo} {workspace} --restart --json"),
        REMOTE_TIMEOUT,
    )
    .await?;
    serde_json::from_str(&stdout).map_err(|e| {
        crate::error::Error::UserInput(format!("bad share-result JSON from host: {e}"))
    })
}

/// Run `wsx workspace tag add|rm <tag> --workspace <repo>/<workspace>` on the
/// host. `tag` must already be normalized (`data::tags::normalize_tag`).
/// Returns the workspace's tags on the host afterwards, which the command
/// prints one per line.
pub async fn tag_remote(
    dest: &str,
    repo: &str,
    workspace: &str,
    tag: &str,
    add: bool,
) -> crate::error::Result<Vec<String>> {
    let op = if add { "add" } else { "rm" };
    let stdout = run_remote_tag(dest, repo, workspace, &format!("{op} {tag}")).await?;
    Ok(stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect())
}

/// Run `wsx workspace tag list --workspace <repo>/<workspace> --json` on the
/// host: the workspace's tags there.
pub async fn fetch_remote_tags(
    dest: &str,
    repo: &str,
    workspace: &str,
) -> crate::error::Result<Vec<String>> {
    let stdout = run_remote_tag(dest, repo, workspace, "list").await?;
    serde_json::from_str(&stdout)
        .map_err(|e| crate::error::Error::UserInput(format!("bad tag-list JSON from host: {e}")))
}

/// `wsx workspace tag <op_args> --workspace <repo>/<workspace>`, with `--json`
/// for `list`. Every name is checked by `shell_safe` first.
async fn run_remote_tag(
    dest: &str,
    repo: &str,
    workspace: &str,
    op_args: &str,
) -> crate::error::Result<String> {
    for name in [repo, workspace]
        .into_iter()
        .chain(op_args.split(' ').skip(1))
    {
        if !shell_safe(name) {
            return Err(crate::error::Error::UserInput(format!(
                "can't tag {name:?} remotely: the name has characters that \
                 would need shell quoting"
            )));
        }
    }
    let json = if op_args == "list" { " --json" } else { "" };
    run_remote_wsx(
        dest,
        &format!("workspace tag {op_args} --workspace {repo}/{workspace}{json}"),
        REMOTE_TIMEOUT,
    )
    .await
}

/// Run `wsx repo list --json` on the host: the repos a workspace can be
/// created in there, by name.
pub async fn fetch_remote_repos(dest: &str) -> crate::error::Result<Vec<String>> {
    #[derive(serde::Deserialize)]
    struct RepoRecord {
        name: String,
    }
    let stdout = run_remote_wsx(dest, "repo list --json", REMOTE_TIMEOUT).await?;
    // An older host ignores `--json` and prints its plain table instead.
    let repos: Vec<RepoRecord> = serde_json::from_str(&stdout).map_err(|e| {
        if stdout.trim_start().starts_with('[') {
            crate::error::Error::UserInput(format!("bad repo-list JSON from host: {e}"))
        } else {
            too_old(dest)
        }
    })?;
    Ok(repos.into_iter().map(|r| r.name).collect())
}

/// What to create on the host with `create_remote`. `name: None` lets the
/// host generate a slug; `agent: None` takes the host's `coding_agent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteCreate {
    pub repo: String,
    pub name: Option<String>,
    pub agent: Option<crate::pty::session::AgentKind>,
    pub yolo: bool,
}

/// Run `wsx workspace create <repo> … --start --json` on the host: it
/// creates a shared workspace, its dashboard starts the agents inside tmux,
/// and the command returns once their sessions are live. Returns the
/// workspace's record, carrying the session names to attach to — and also
/// when the workspace was created but its setup failed or its agents didn't
/// start (see `CreatedWorkspaceRecord`). `Err` means no workspace is known to
/// exist.
pub async fn create_remote(
    dest: &str,
    req: &RemoteCreate,
) -> crate::error::Result<crate::commands::shared::CreatedWorkspaceRecord> {
    let mut args = format!("workspace create {}", remote_arg(&req.repo)?);
    if let Some(name) = &req.name {
        args.push_str(&format!(" --name {}", remote_arg(name)?));
    }
    if let Some(agent) = req.agent {
        args.push_str(&format!(" --agent {}", agent.display_name()));
    }
    if req.yolo {
        args.push_str(" --yolo");
    }
    args.push_str(" --start --json");
    let out = run_remote_wsx_output(dest, &args, None, CREATE_TIMEOUT)
        .await
        .map_err(|e| {
            // The host may have got further than we know.
            crate::error::Error::UserInput(format!(
                "{e}; the workspace may still have been created there, so check before retrying"
            ))
        })?;
    let parsed =
        serde_json::from_slice::<crate::commands::shared::CreatedWorkspaceRecord>(&out.stdout);
    if out.status.success() {
        return parsed.map_err(|e| {
            crate::error::Error::UserInput(format!(
                "bad create-result JSON from host: {e}; the workspace may have been \
                 created there, so check before retrying"
            ))
        });
    }
    // A failed start still prints the record: the workspace exists.
    if let Ok(mut created) = parsed {
        if created.start_error.is_none() {
            created.start_error = Some(remote_failure(dest, &out).to_string());
        }
        return Ok(created);
    }
    let err = remote_failure(dest, &out);
    Err(if err.to_string().contains("unknown arg: --start") {
        too_old(dest)
    } else {
        err
    })
}

/// What `agent_send_remote` got back: the host's `queued message …` line,
/// and any warning it printed (e.g. that no dashboard runs there).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSend {
    pub queued: String,
    pub warning: String,
}

/// Run `wsx agent send --workspace <repo>/<workspace> <target> -` on the host
/// with `body` on stdin.
pub async fn agent_send_remote(
    dest: &str,
    workspace: &str,
    target: &str,
    body: &str,
) -> crate::error::Result<RemoteSend> {
    let args = format!(
        "agent send --workspace {} {} -",
        remote_arg(workspace)?,
        remote_arg(target)?
    );
    let out = run_remote_wsx_output(dest, &args, Some(body.as_bytes()), REMOTE_TIMEOUT)
        .await
        .map_err(|e| {
            crate::error::Error::UserInput(format!(
                "{e}; the message may still have been queued there, so check before resending"
            ))
        })?;
    if !out.status.success() {
        return Err(remote_failure(dest, &out));
    }
    Ok(RemoteSend {
        queued: String::from_utf8_lossy(&out.stdout).trim().to_string(),
        warning: String::from_utf8_lossy(&out.stderr).trim().to_string(),
    })
}

/// How long to wait for a host's list of synced workspaces.
const SYNC_INFO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Moving a workspace's code or state: a first sync can be large.
const SYNC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// Run a `wsx sync-host` verb on `host` and return its raw stdout.
pub async fn sync_host(
    host: &SharedHost,
    verb: &crate::sync::host::Verb,
    input: Option<&[u8]>,
) -> Result<Vec<u8>> {
    use crate::sync::host::Verb;
    let timeout = match verb {
        Verb::Commit(_) | Verb::Bundle { .. } => SYNC_TIMEOUT,
        _ => SYNC_INFO_TIMEOUT,
    };
    let out = run_remote_wsx_output(&host.dest, &verb.command()?, input, timeout)
        .await
        .map_err(|e| sync_error(host, &e.reason()))?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    Err(sync_failure(host, &out))
}

/// Run `wsx workspace sync on <repo> <workspace>` on `host`: it does what
/// turning sync on there does, first sync included.
pub async fn sync_on_remote(host: &SharedHost, repo: &str, workspace: &str) -> Result<()> {
    let args = format!(
        "workspace sync on {} {}",
        remote_arg(repo)?,
        remote_arg(workspace)?
    );
    let out = run_remote_wsx_output(&host.dest, &args, None, SYNC_TIMEOUT)
        .await
        .map_err(|e| sync_error(host, &e.reason()))?;
    if out.status.success() {
        return Ok(());
    }
    Err(sync_failure(host, &out))
}

/// Why a sync command that exited non-zero on `host` failed.
fn sync_failure(host: &SharedHost, out: &std::process::Output) -> crate::error::Error {
    let stderr = String::from_utf8_lossy(&out.stderr);
    if [
        "unknown command: sync-host",
        "unknown workspace command: sync",
    ]
    .iter()
    .any(|e| stderr.contains(e))
    {
        crate::error::Error::UserInput(format!(
            "the wsx on {} is too old to sync workspaces; upgrade it there",
            host.name
        ))
    } else if out.status.code() == Some(255) {
        // ssh's own failures; the remote command's are passed through.
        sync_error(host, &format!("can't reach it: {}", stderr.trim()))
    } else {
        let why = stderr.trim();
        let why = why.strip_prefix("error: ").unwrap_or(why);
        sync_error(host, why.strip_prefix("invalid input: ").unwrap_or(why))
    }
}

fn sync_error(host: &SharedHost, why: &str) -> crate::error::Error {
    crate::error::Error::UserInput(format!("host {} ({}): {why}", host.name, host.dest))
}

/// Push commit `id` from the repo at `from` to `to_ref` in the repo at
/// `repo` on `host`, over the same ssh as every other call.
pub async fn push_commit(
    host: &SharedHost,
    from: &std::path::Path,
    repo: &std::path::Path,
    id: &str,
    to_ref: &str,
) -> Result<()> {
    let args = [
        "push",
        "--quiet",
        "--receive-pack=git -c core.hooksPath=/dev/null receive-pack",
        "--no-signed",
        "--no-follow-tags",
        "--recurse-submodules=no",
    ];
    git_over_ssh(host, from, repo, &args, &format!("{id}:{to_ref}")).await
}

/// Fetch the objects of `from_ref` in the repo at `repo` on `host` into the
/// repo at `into`. No ref is written there.
pub async fn fetch_ref(
    host: &SharedHost,
    into: &std::path::Path,
    repo: &std::path::Path,
    from_ref: &str,
) -> Result<()> {
    let args = [
        "fetch",
        "--quiet",
        "--no-tags",
        "--no-write-fetch-head",
        "--recurse-submodules=no",
    ];
    git_over_ssh(host, into, repo, &args, from_ref).await
}

/// Run `git <args> -- <the repo at `repo` on `host`> <refspec>` in `dir`.
async fn git_over_ssh(
    host: &SharedHost,
    dir: &std::path::Path,
    repo: &std::path::Path,
    args: &[&str],
    refspec: &str,
) -> Result<()> {
    if !repo.is_absolute() {
        return Err(sync_error(host, "it named a repo by a relative path"));
    }
    let colon = if host.dest.starts_with("ssh://") {
        ""
    } else {
        ":"
    };
    let url = format!("{}{colon}{}", host.dest, repo.display());
    let ssh = crate::cli::resolve::shell_quote(&ssh_bin());
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        // Neither side's hooks, and no housekeeping: the user didn't run this.
        .args(["-c", "core.hooksPath=/dev/null", "-c", "gc.auto=0"])
        .args(["-c", "maintenance.auto=false"])
        .args(args)
        .args(["--", &url, refspec])
        .env(
            "GIT_SSH_COMMAND",
            format!("{ssh} -o BatchMode=yes -o ConnectTimeout=10"),
        )
        // Or git first runs the command to find out which ssh it is.
        .env("GIT_SSH_VARIANT", "ssh")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let verb = args[0];
    let out = tokio::time::timeout(SYNC_TIMEOUT, cmd.output())
        .await
        .map_err(|_| sync_error(host, &format!("the {verb} took too long")))??;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(sync_error(host, &format!("git {verb}: {}", stderr.trim())));
    }
    Ok(())
}

fn too_old(dest: &str) -> crate::error::Error {
    crate::error::Error::UserInput(format!(
        "the wsx on {dest} is too old to create workspaces remotely; upgrade it there"
    ))
}

/// `s` quoted as one argument of the `wsx …` command line the host's `sh`
/// parses. `run_remote_wsx_output` quotes that whole line again for the login
/// shell. Refuses what the host's wsx would misread: an empty name, a
/// flag, or control characters.
pub(crate) fn remote_arg(s: &str) -> crate::error::Result<String> {
    if s.is_empty() || s.starts_with('-') || s.chars().any(char::is_control) {
        return Err(crate::error::Error::UserInput(format!(
            "can't use {s:?} as a name on a remote host"
        )));
    }
    Ok(crate::cli::resolve::shell_quote(s))
}

/// Whether `s` needs no quoting in any shell layer. The callers that check
/// this refuse other names rather than quote them with `remote_arg`.
pub fn shell_safe(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '+' | '@'))
}

/// Overall bound on one remote call: past the host's own waits for a share
/// (`ShareWaits`, ~45s) plus slack for the connection and `gh` enrichment.
const REMOTE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);

/// A create also runs the repo's setup script on the host before the
/// agents start, which can take minutes (dependency installs, builds).
const CREATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// Run `ssh <dest> "sh -lc 'wsx <args>'"` and return its stdout.
///
/// The remote command is ONE pre-quoted argument, not several words, because
/// ssh joins the remote-command argv with single spaces and hands the result
/// to the host's login shell as `$SHELL -c "<joined>"`. Passing
/// `[dest, "sh", "-lc", "wsx shared list --json"]` would join to
/// `sh -lc wsx shared list --json`, which the login shell re-parses as
/// `sh -l -c wsx` with `shared`/`list`/`--json` as `$0`/`$1`/`$2` — running a
/// BARE `wsx` (which tries to start the TUI). Keeping the inner
/// `sh -lc 'wsx …'` as a single argument makes the quoting survive the join.
/// Single quotes inside `args` are escaped for the login shell; names in it
/// must be `shell_safe` or quoted by `remote_arg`.
async fn run_remote_wsx(
    dest: &str,
    args: &str,
    timeout: std::time::Duration,
) -> crate::error::Result<String> {
    let out = run_remote_wsx_output(dest, args, None, timeout).await?;
    if !out.status.success() {
        return Err(remote_failure(dest, &out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The error for a remote command that exited non-zero: ssh's (or wsx's)
/// stderr.
fn remote_failure(dest: &str, out: &std::process::Output) -> crate::error::Error {
    let stderr = String::from_utf8_lossy(&out.stderr);
    crate::error::Error::UserInput(format!("ssh {dest}: {}", stderr.trim()))
}

/// `run_remote_wsx` without the exit-status check, for a caller that reads
/// stdout from a failed command too. `stdin` is fed to the remote command,
/// which is how arbitrary text and bundles travel without any shell quoting.
async fn run_remote_wsx_output(
    dest: &str,
    args: &str,
    stdin: Option<&[u8]>,
    timeout: std::time::Duration,
) -> crate::error::Result<std::process::Output> {
    let mut cmd = tokio::process::Command::new(ssh_bin());
    cmd
        // `-o BatchMode=yes` keeps this background call off /dev/tty: a missing
        // key or unknown host fails fast to stderr (→ the error modal) instead
        // of blocking on a password / host-key prompt no one can answer.
        // `-o ConnectTimeout=10` bounds a hung TCP connect. Both apply to these
        // calls ONLY — the interactive attach in `app::attach_remote` omits
        // BatchMode on purpose so it can still prompt in a real terminal.
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            dest,
            &format!("sh -lc 'wsx {}'", args.replace('\'', r"'\''")),
        ])
        // Dropped on timeout: don't leave the ssh client behind.
        .kill_on_drop(true)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        // Never the caller's own stdin: ssh would swallow it.
        .stdin(match stdin {
            Some(_) => std::process::Stdio::piped(),
            None => std::process::Stdio::null(),
        });
    let run = async {
        let spawn_failed =
            |e: std::io::Error| crate::error::Error::UserInput(format!("ssh spawn failed: {e}"));
        let mut child = cmd.spawn().map_err(spawn_failed)?;
        let pipe = child.stdin.take();
        let write = async {
            if let (Some(input), Some(mut pipe)) = (stdin, pipe) {
                use tokio::io::AsyncWriteExt;
                pipe.write_all(input).await?;
                pipe.shutdown().await?;
            }
            Ok::<_, std::io::Error>(())
        };
        // Together, so a host that prints before reading can't deadlock us.
        let (wrote, out) = tokio::join!(write, child.wait_with_output());
        let out = out.map_err(spawn_failed)?;
        // On a failed command the cut-off write is a symptom; its stderr is
        // the reason. On a successful one the text was truncated.
        if out.status.success() {
            wrote.map_err(|e| {
                crate::error::Error::UserInput(format!(
                    "ssh {dest}: the host didn't read the whole input: {e}"
                ))
            })?;
        }
        Ok::<_, crate::error::Error>(out)
    };
    // `ConnectTimeout` only bounds the connect; a host that hangs after it
    // would otherwise hold the loading modal forever.
    let out = tokio::time::timeout(timeout, run).await.map_err(|_| {
        crate::error::Error::UserInput(format!(
            "ssh {dest}: no answer within {}s",
            timeout.as_secs()
        ))
    })??;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::store::Store;

    #[test]
    fn parse_splits_on_first_equals_and_skips_blank_and_invalid() {
        let hosts = parse("mini=eben@ebenmini.local\n\nbad-line\nlab=user@lab=box\n");
        assert_eq!(hosts.len(), 2);
        assert_eq!(hosts[0].name, "mini");
        assert_eq!(hosts[0].dest, "eben@ebenmini.local");
        // first '=' splits; the rest stays in dest
        assert_eq!(hosts[1].dest, "user@lab=box");
    }

    #[test]
    fn parse_rejects_option_like_dest() {
        // A dest starting with '-' would be read by ssh as an option, not a
        // host, so such entries are dropped entirely.
        let hosts = parse("evil=-oProxyCommand=touch pwned\nok=eben@mini");
        assert_eq!(hosts.len(), 1, "the option-like dest must be dropped");
        assert_eq!(hosts[0].name, "ok");
        assert_eq!(hosts[0].dest, "eben@mini");
    }

    #[test]
    fn list_reads_setting_sorted_and_lookup_is_last_write_wins() {
        let store = Store::open_in_memory().unwrap();
        store
            .set_setting("shared_hosts", "b=host-b\na=host-a\na=host-a2")
            .unwrap();
        let hosts = list(&store).unwrap();
        assert_eq!(hosts[0].name, "a");
        assert_eq!(lookup(&store, "a").unwrap().unwrap().dest, "host-a2");
        assert!(lookup(&store, "zz").unwrap().is_none());
    }

    #[tokio::test]
    async fn fetch_shared_record_asks_for_one_workspace_and_picks_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        let log = dir.path().join("ssh-args.log");
        let fake = dir.path().join("fake-ssh.sh");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\necho '[{{\"repo\":\"r\",\"workspace\":\"w\",\"branch\":\"b\",\"worktree_path\":\"/x\",\"agents\":[]}}]'\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        env.set("WSX_SSH_BIN", fake.to_str().unwrap());
        let rec = fetch_shared_record("mini", "r", "w").await.unwrap();
        assert_eq!(rec.unwrap().branch, "b");
        let argv = std::fs::read_to_string(&log).unwrap();
        assert!(
            argv.lines()
                .any(|l| l == "sh -lc 'wsx shared list --json --all --only r/w'"),
            "{argv}"
        );
        // A listing without the workspace (archived on the host) is `None`.
        assert!(
            fetch_shared_record("mini", "r", "gone")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn fetch_shared_record_refuses_names_needing_quotes() {
        assert!(fetch_shared_record("mini", "r", "w;rm").await.is_err());
    }

    #[tokio::test]
    async fn fetch_shared_list_parses_fake_ssh_output_and_surfaces_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        // Fake ssh logs its full argv so we can pin the wire shape: the remote
        // command must survive ssh's space-join as ONE pre-quoted argument.
        let log = dir.path().join("ssh-args.log");
        let ok = dir.path().join("fake-ssh-ok.sh");
        std::fs::write(
            &ok,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\necho '[{{\"repo\":\"r\",\"workspace\":\"w\",\"branch\":\"b\",\"worktree_path\":\"/x\",\"agents\":[]}}]'\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&ok, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        env.set("WSX_SSH_BIN", ok.to_str().unwrap());
        let listing = fetch_shared_list("mini").await.unwrap();
        assert_eq!(listing.records[0].workspace, "w");
        assert!(listing.can_share);

        // Pin the argv shape. `printf '%s\n' "$@"` prints one argument per line,
        // so the remote command being a SINGLE argument means the whole
        // `sh -lc 'wsx shared list --json'` string appears on one line verbatim.
        // ssh joins remote-command words with spaces before handing them to the
        // host login shell, so if this were four words the host would run a bare
        // `wsx`; keeping it one pre-quoted arg preserves the quoting across the
        // join. See `fetch_shared_list`'s doc comment.
        let argv = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = argv.lines().collect();
        assert_eq!(
            lines,
            vec![
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=10",
                "mini",
                "sh -lc 'wsx shared list --json --all'",
            ],
            "argv must be the batch-mode options, then dest, then ONE pre-quoted \
             remote-command arg; 'shared'/'list' must not appear as separate \
             top-level words: {argv:?}"
        );

        let bad = dir.path().join("fake-ssh-bad.sh");
        std::fs::write(&bad, "#!/bin/sh\necho 'connection refused' >&2\nexit 255\n").unwrap();
        std::fs::set_permissions(&bad, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        env.set("WSX_SSH_BIN", bad.to_str().unwrap());
        let err = fetch_shared_list("mini").await.unwrap_err().to_string();
        assert!(
            err.contains("connection refused"),
            "stderr must reach the error: {err}"
        );
    }

    #[tokio::test]
    async fn fetch_passes_batchmode_and_connect_timeout() {
        // Fake ssh scans its argv for both hardening options and fails with a
        // recognizable message unless BOTH are present, proving the background
        // fetch never blocks on a /dev/tty prompt and bounds a hung connect.
        let dir = tempfile::tempdir().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        let script = dir.path().join("fake-ssh-optcheck.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             have_batch=0; have_timeout=0\n\
             for a in \"$@\"; do\n\
             \t[ \"$a\" = 'BatchMode=yes' ] && have_batch=1\n\
             \t[ \"$a\" = 'ConnectTimeout=10' ] && have_timeout=1\n\
             done\n\
             if [ \"$have_batch\" = 1 ] && [ \"$have_timeout\" = 1 ]; then\n\
             \techo '[]'\n\
             else\n\
             \techo 'missing batchmode/connect-timeout hardening' >&2\n\
             \texit 255\n\
             fi\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        env.set("WSX_SSH_BIN", script.to_str().unwrap());
        let listing = fetch_shared_list("mini").await.unwrap();
        assert!(
            listing.records.is_empty(),
            "fetch should succeed (empty list) once both options are present"
        );
    }

    /// Writes an executable fake ssh at `dir/name` running `body`.
    fn fake_ssh(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        path
    }

    #[tokio::test]
    async fn fetch_falls_back_for_a_host_without_list_all() {
        // An older host rejects `--all` with a usage error; the fetch retries
        // without it and marks the listing as not shareable.
        let dir = tempfile::tempdir().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        let ssh = fake_ssh(
            dir.path(),
            "old-host.sh",
            "case \"$*\" in\n\
             *--all*) echo 'error: unknown arg: --all' >&2; exit 2;;\n\
             *) echo '[]';;\n\
             esac\n",
        );
        env.set("WSX_SSH_BIN", ssh.to_str().unwrap());
        let listing = fetch_shared_list("mini").await.unwrap();
        assert!(!listing.can_share);
        assert!(listing.records.is_empty());
    }

    #[tokio::test]
    async fn share_remote_runs_share_restart_and_parses_the_record() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        let log = dir.path().join("args.log");
        let ssh = fake_ssh(
            dir.path(),
            "share.sh",
            &format!(
                "printf '%s\\n' \"$@\" > {}\n\
                 echo '{{\"repo\":\"r\",\"workspace\":\"w\",\"branch\":\"b\",\"worktree_path\":\"/x\",\"shared\":true,\"agents\":[{{\"label\":\"claude\",\"agent\":\"claude\",\"tmux_session\":\"wsx-r-w\",\"alive\":true}}]}}'\n",
                log.display()
            ),
        );
        env.set("WSX_SSH_BIN", ssh.to_str().unwrap());

        let rec = share_remote("mini", "r", "w").await.unwrap();

        assert_eq!(rec.agents[0].tmux_session.as_deref(), Some("wsx-r-w"));
        let argv = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            argv.lines().last(),
            Some("sh -lc 'wsx workspace share r w --restart --json'"),
            "{argv}"
        );
    }

    #[tokio::test]
    async fn create_remote_runs_create_start_and_parses_the_record() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        let log = dir.path().join("args.log");
        let ssh = fake_ssh(
            dir.path(),
            "create.sh",
            &format!(
                "printf '%s\\n' \"$@\" > {}\n\
                 echo '{{\"repo\":\"r\",\"workspace\":\"new\",\"branch\":\"b\",\"worktree_path\":\"/x\",\"shared\":true,\"agents\":[{{\"label\":\"claude\",\"agent\":\"claude\",\"tmux_session\":\"wsx-r-new\",\"alive\":true}}]}}'\n",
                log.display()
            ),
        );
        env.set("WSX_SSH_BIN", ssh.to_str().unwrap());

        let req = RemoteCreate {
            repo: "r".into(),
            name: Some("new".into()),
            agent: Some(crate::pty::session::AgentKind::Codex),
            yolo: true,
        };
        let created = create_remote("mini", &req).await.unwrap();

        assert_eq!(
            created.record.agents[0].tmux_session.as_deref(),
            Some("wsx-r-new")
        );
        assert!(created.start_error.is_none() && created.setup_exit_code.is_none());
        let argv = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            argv.lines().last(),
            Some("sh -lc 'wsx workspace create r --name new --agent codex --yolo --start --json'"),
            "{argv}"
        );

        // No name or agent: the host picks both.
        let req = RemoteCreate {
            repo: "r".into(),
            name: None,
            agent: None,
            yolo: false,
        };
        create_remote("mini", &req).await.unwrap();
        let argv = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            argv.lines().last(),
            Some("sh -lc 'wsx workspace create r --start --json'"),
            "{argv}"
        );
    }

    #[tokio::test]
    async fn create_remote_names_an_old_host_and_refuses_unsafe_names() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        let ssh = fake_ssh(
            dir.path(),
            "old.sh",
            "echo 'error: unknown arg: --start' >&2; exit 2\n",
        );
        env.set("WSX_SSH_BIN", ssh.to_str().unwrap());
        let req = RemoteCreate {
            repo: "r".into(),
            name: Some("w".into()),
            agent: None,
            yolo: false,
        };
        let err = create_remote("mini", &req).await.unwrap_err().to_string();
        assert!(err.contains("too old"), "{err}");

        env.set("WSX_SSH_BIN", "/nonexistent/ssh-must-not-run");
        for (repo, name) in [("", None), ("r", Some("a\nb")), ("r", Some("-w"))] {
            let req = RemoteCreate {
                repo: repo.into(),
                name: name.map(Into::into),
                agent: None,
                yolo: false,
            };
            let err = create_remote("mini", &req).await.unwrap_err().to_string();
            assert!(err.contains("can't use"), "{repo}/{name:?}: {err}");
        }
    }

    #[tokio::test]
    async fn create_remote_returns_the_record_when_only_the_start_failed() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        let ssh = fake_ssh(
            dir.path(),
            "nodash.sh",
            "echo '{\"repo\":\"r\",\"workspace\":\"w\",\"branch\":\"b\",\"worktree_path\":\"/x\",\"agents\":[],\"setup_exit_code\":3,\"setup_log\":\"/logs/w.log\",\"start_error\":\"no wsx dashboard on this host picked up the request\"}'\n\
             echo 'error: workspace r/w was created, but its agents did not start' >&2\n\
             exit 1\n",
        );
        env.set("WSX_SSH_BIN", ssh.to_str().unwrap());
        let req = RemoteCreate {
            repo: "r".into(),
            name: Some("w".into()),
            agent: None,
            yolo: false,
        };
        let created = create_remote("mini", &req).await.unwrap();
        assert_eq!(created.record.workspace, "w");
        assert_eq!(created.setup_exit_code, Some(3));
        assert_eq!(created.setup_log.as_deref(), Some("/logs/w.log"));
        assert!(
            created.start_error.unwrap().contains("no wsx dashboard"),
            "the host's own reason is kept"
        );
    }

    #[tokio::test]
    async fn fetch_remote_repos_reads_names_and_names_an_old_host() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        let ssh = fake_ssh(
            dir.path(),
            "repos.sh",
            "echo '[{\"name\":\"backend\",\"path\":\"/b\",\"branch_prefix\":\"\"},{\"name\":\"web\",\"path\":\"/w\",\"branch_prefix\":\"x\"}]'\n",
        );
        env.set("WSX_SSH_BIN", ssh.to_str().unwrap());
        assert_eq!(
            fetch_remote_repos("mini").await.unwrap(),
            ["backend", "web"]
        );

        // An older host ignores `--json` and prints its table.
        let ssh = fake_ssh(dir.path(), "old.sh", "echo 'backend              /b'\n");
        env.set("WSX_SSH_BIN", ssh.to_str().unwrap());
        let err = fetch_remote_repos("mini").await.unwrap_err().to_string();
        assert!(err.contains("too old"), "{err}");

        // JSON that doesn't fit is a bad answer, not an old host.
        let ssh = fake_ssh(dir.path(), "bad.sh", "echo '[{\"nom\":1}]'\n");
        env.set("WSX_SSH_BIN", ssh.to_str().unwrap());
        let err = fetch_remote_repos("mini").await.unwrap_err().to_string();
        assert!(err.contains("bad repo-list JSON"), "{err}");
    }

    #[tokio::test]
    async fn share_remote_refuses_names_that_need_quoting() {
        let mut env = crate::test_support::EnvGuard::new();
        env.set("WSX_SSH_BIN", "/nonexistent/ssh-must-not-run");
        for (repo, ws) in [("r", "it's"), ("r;rm", "w"), ("r", "-w"), ("r", "a b")] {
            let err = share_remote("mini", repo, ws)
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("shell quoting"), "{repo}/{ws}: {err}");
        }
    }
}
