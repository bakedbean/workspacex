//! tmux integration for shared workspaces.
//!
//! All tmux knowledge lives here: session-name derivation, wrapping an agent
//! `CommandBuilder` so the agent runs inside a tmux server (wsx's PTY child
//! becomes the attach client), and subprocess helpers for session lifecycle.
//! `WSX_TMUX_BIN` overrides the binary, mirroring `WSX_CLAUDE_BIN`.

use crate::pty::AgentKind;
use portable_pty::CommandBuilder;

pub fn tmux_bin() -> String {
    std::env::var("WSX_TMUX_BIN").unwrap_or_else(|_| "tmux".to_string())
}

/// A `std::process::Command` for the tmux binary with TMUX/TMUX_PANE
/// scrubbed, so invocations target the default server even when wsx
/// itself runs inside a tmux session.
fn tmux_cmd() -> std::process::Command {
    tmux_cmd_for(&tmux_bin())
}

/// `tmux_cmd` with the binary supplied by the caller — for code that must
/// resolve `WSX_TMUX_BIN` once up front (e.g. before spawning a thread)
/// rather than at invocation time.
fn tmux_cmd_for(bin: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new(bin);
    cmd.env_remove("TMUX").env_remove("TMUX_PANE");
    cmd
}

/// `tmux -V` succeeds AND reports a version >= 3.2 (`new-session -e` floor) —
/// used to gate shared spawns with a friendly error upfront instead of a
/// cryptic in-PTY failure later.
pub fn is_available() -> bool {
    tmux_cmd()
        .arg("-V")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .is_some_and(|o| version_supported(&String::from_utf8_lossy(&o.stdout)))
}

/// Parse `tmux -V` output ("tmux 3.6b", "tmux next-3.4", "tmux master") and
/// require >= 3.2. Unversioned dev builds ("master") and unparseable output
/// fail OPEN: they are newer than any release, and refusing to run on them
/// would be a worse failure mode than the late error this check prevents.
fn version_supported(version_output: &str) -> bool {
    let mut nums = Vec::with_capacity(2);
    let mut cur: Option<u32> = None;
    for c in version_output.chars() {
        match (c.to_digit(10), cur) {
            (Some(d), Some(n)) => cur = Some(n.saturating_mul(10) + d),
            (Some(d), None) => cur = Some(d),
            (None, Some(n)) => {
                nums.push(n);
                cur = None;
                if nums.len() == 2 {
                    break;
                }
            }
            (None, None) => {}
        }
    }
    if let (Some(n), true) = (cur, nums.len() < 2) {
        nums.push(n);
    }
    match nums[..] {
        [major, minor, ..] => (major, minor) >= (3, 2),
        [major] => major >= 4,
        [] => true, // "tmux master" etc. — fail open
    }
}

/// Replace anything outside [A-Za-z0-9_-] with '-'. tmux rejects '.' and ':'
/// in session names; the rest is defensive.
fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Deterministic tmux session name for one agent instance. Primary instances
/// get the bare `wsx-<repo>-<workspace>`; added instances append
/// `-<agent><ordinal>` (matching `instance_label`'s vocabulary, '#' replaced
/// by the ordinal suffix since '#' is a tmux format character).
pub fn session_name(
    repo: &str,
    workspace: &str,
    agent: AgentKind,
    ordinal: i64,
    is_primary: bool,
) -> String {
    let base = format!("wsx-{}-{}", sanitize(repo), sanitize(workspace));
    if is_primary {
        base
    } else {
        format!("{base}-{}{ordinal}", sanitize(agent.display_name()))
    }
}

/// Wrap a built agent command so it runs inside `tmux new-session -A`.
/// The returned builder spawns the tmux *client*; the agent process lives in
/// the tmux *server*, which may predate wsx and so not share its env. The
/// inner env reaches the pane through a 0600 file read by `wsx __tmux-exec`,
/// never argv (see `tmux_env`). TMUX/TMUX_PANE are stripped from both sides
/// so nesting under the user's own tmux works.
pub fn wrap_in_tmux(inner: &CommandBuilder, session_name: &str) -> std::io::Result<CommandBuilder> {
    let exe = match std::env::var_os("WSX_SELF_BIN") {
        Some(p) => std::path::PathBuf::from(p),
        None => std::env::current_exe()?,
    };
    wrap_in_tmux_in(
        inner,
        session_name,
        &crate::pty::tmux_env::run_dir(),
        &exe,
        has_session(session_name),
    )
}

/// `wrap_in_tmux` with its environment lookups supplied. When the session
/// already exists `-A` attaches and ignores the command, so no env file is
/// written for it.
pub fn wrap_in_tmux_in(
    inner: &CommandBuilder,
    session_name: &str,
    run_dir: &std::path::Path,
    wsx_exe: &std::path::Path,
    session_exists: bool,
) -> std::io::Result<CommandBuilder> {
    let mut cmd = CommandBuilder::new(tmux_bin());
    if let Some(cwd) = inner.get_cwd() {
        cmd.cwd(cwd);
    }
    for (k, v) in std::env::vars() {
        if k != "TMUX" && k != "TMUX_PANE" {
            cmd.env(k, v);
        }
    }
    // `CommandBuilder::new` pre-seeds its env map from the full process
    // environment, so the skip above only prevents *re-adding* TMUX/TMUX_PANE
    // — it doesn't remove the base-env copies. Scrub them explicitly.
    cmd.env_remove("TMUX");
    cmd.env_remove("TMUX_PANE");
    cmd.args(["new-session", "-A", "-s", session_name]);
    if let Some(cwd) = inner.get_cwd().and_then(|c| c.to_str()) {
        cmd.args(["-c", cwd]);
    }
    cmd.arg("--");
    if !session_exists {
        let vars = inner
            .iter_extra_env_as_str()
            .filter(|(k, _)| *k != "TMUX" && *k != "TMUX_PANE");
        let file = crate::pty::tmux_env::write_env_file(run_dir, session_name, vars)?;
        cmd.arg(wsx_exe);
        cmd.arg(crate::pty::tmux_env::SUBCOMMAND);
        cmd.arg(file);
        cmd.arg("--");
    }
    for a in inner.get_argv() {
        cmd.arg(a);
    }
    Ok(cmd)
}

/// Exact-match (`=name`) session existence check.
pub fn has_session(name: &str) -> bool {
    tmux_cmd()
        .args(["has-session", "-t", &format!("={name}")])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// The terminal device of a tmux session's (first) pane and the moment the
/// session was created — the terminal an agent inside it actually reads
/// from, and when that terminal came to be. `None` when the session is not
/// running or tmux is unavailable.
pub fn pane_terminal(name: &str) -> Option<(std::path::PathBuf, std::time::SystemTime)> {
    let out = tmux_cmd()
        .args([
            "display-message",
            "-p",
            "-t",
            &format!("={name}"),
            "#{pane_tty} #{session_created}",
        ])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    parse_pane_terminal(&String::from_utf8_lossy(&out.stdout))
}

/// Parse `display-message` output of the form `/dev/pts/7 1757700000`.
fn parse_pane_terminal(line: &str) -> Option<(std::path::PathBuf, std::time::SystemTime)> {
    let mut parts = line.split_whitespace();
    let tty = parts.next().filter(|t| t.starts_with("/dev/"))?;
    let secs: u64 = parts.next()?.parse().ok()?;
    Some((
        std::path::PathBuf::from(tty),
        std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs),
    ))
}

/// Exact-match kill. Returns true when a session was actually killed.
pub fn kill_session(name: &str) -> bool {
    tmux_cmd()
        .args(["kill-session", "-t", &format!("={name}")])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// The visible text of a session's pane; `None` when it isn't running.
pub fn capture_pane(name: &str) -> Option<String> {
    let out = tmux_cmd()
        .args(["capture-pane", "-p", "-t", &format!("={name}:")])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Detach the one client on `tty`, leaving other clients and the session.
pub fn detach_client(tty: &std::path::Path) -> bool {
    tmux_cmd()
        .arg("detach-client")
        .arg("-t")
        .arg(tty)
        .output()
        .is_ok_and(|o| o.status.success())
}

/// `window-size latest` stops simultaneously attached clients (desk + laptop)
/// from letterboxing each other to the smallest screen. Must run after the
/// session exists; the client spawn is asynchronous, so retry briefly in a
/// detached thread. Best-effort — a failure only degrades multi-client UX.
///
/// The binary is resolved BEFORE the thread spawns: the thread outlives the
/// caller, and re-reading `WSX_TMUX_BIN` on each retry would race tests that
/// swap it under `ENV_LOCK` (a retry can land in another test's fake-tmux
/// recorder and fail its no-tmux-calls assertion).
pub fn spawn_window_size_fixup(name: String) {
    let bin = tmux_bin();
    std::thread::spawn(move || {
        for _ in 0..20 {
            let ok = tmux_cmd_for(&bin)
                .args([
                    "set-option",
                    "-t",
                    &format!("={name}"),
                    "window-size",
                    "latest",
                ])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            if ok {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_terminal_output_parses_tty_and_epoch() {
        let (tty, created) = parse_pane_terminal("/dev/pts/7 1757700000\n").unwrap();
        assert_eq!(tty, std::path::PathBuf::from("/dev/pts/7"));
        assert_eq!(
            created,
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1757700000)
        );
        assert!(parse_pane_terminal("").is_none());
        assert!(
            parse_pane_terminal("pts/7 1\n").is_none(),
            "must be a device path"
        );
        assert!(parse_pane_terminal("/dev/pts/7 soon\n").is_none());
    }
    use crate::pty::AgentKind;
    use crate::test_support::EnvGuard;

    #[test]
    fn session_name_primary_and_added() {
        assert_eq!(
            session_name("workspacex", "big-fix", AgentKind::Claude, 1, true),
            "wsx-workspacex-big-fix"
        );
        assert_eq!(
            session_name("workspacex", "big-fix", AgentKind::Codex, 2, false),
            "wsx-workspacex-big-fix-codex2"
        );
    }

    #[test]
    fn version_floor_is_3_2_and_dev_builds_fail_open() {
        // Released versions, with and without patch letters.
        assert!(version_supported("tmux 3.6b\n"));
        assert!(version_supported("tmux 3.2a\n"));
        assert!(version_supported("tmux 3.2\n"));
        assert!(!version_supported("tmux 3.1c\n"));
        assert!(!version_supported("tmux 2.9\n"));
        // Pre-release naming carries the target version.
        assert!(version_supported("tmux next-3.4\n"));
        assert!(!version_supported("tmux next-3.1\n"));
        // Unversioned dev builds are newer than any release: fail open.
        assert!(version_supported("tmux master\n"));
        assert!(version_supported(""));
    }

    #[test]
    fn session_name_sanitizes_tmux_hostile_chars() {
        // tmux rejects '.' and ':' in session names; spaces are just hostile.
        assert_eq!(
            session_name("my.repo", "fix: thing", AgentKind::Claude, 1, true),
            "wsx-my-repo-fix--thing"
        );
    }

    #[test]
    fn wrap_keeps_env_off_argv_and_in_a_private_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut inner = portable_pty::CommandBuilder::new("claude");
        inner.cwd("/tmp/wt");
        inner.arg("--continue");
        inner.env("WSX_WORKSPACE_ID", "7");
        inner.env("SECRET_TOKEN", "hunter2");
        inner.env("TMUX", "/private/socket,123,0"); // must NOT propagate
        let wrapped = wrap_in_tmux_in(
            &inner,
            "wsx-r-w",
            dir.path(),
            std::path::Path::new("/bin/wsx"),
            false,
        )
        .unwrap();
        let argv: Vec<String> = wrapped
            .get_argv()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        // head: tmux new-session -A -s <name> -c <cwd>
        assert_eq!(
            argv[1..7],
            ["new-session", "-A", "-s", "wsx-r-w", "-c", "/tmp/wt"]
        );
        // No variable value anywhere on the command line.
        assert!(!argv.iter().any(|a| a == "-e" || a.contains("hunter2")));
        // tail: -- wsx __tmux-exec <file> -- <inner argv verbatim>
        let file = dir.path().join("wsx-r-w.env");
        assert_eq!(
            argv[7..],
            [
                "--",
                "/bin/wsx",
                crate::pty::tmux_env::SUBCOMMAND,
                file.to_str().unwrap(),
                "--",
                "claude",
                "--continue"
            ]
        );
        let vars = crate::pty::tmux_env::parse_env_file(&std::fs::read(&file).unwrap());
        let has = |k: &str, v: &str| vars.iter().any(|(a, b)| a == k && b == v);
        assert!(has("WSX_WORKSPACE_ID", "7"));
        assert!(has("SECRET_TOKEN", "hunter2"));
        assert!(!vars.iter().any(|(k, _)| k == "TMUX"));
    }

    #[test]
    fn wrap_writes_no_env_file_when_attaching_to_existing_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut inner = portable_pty::CommandBuilder::new("claude");
        inner.env("SECRET_TOKEN", "hunter2");
        let wrapped = wrap_in_tmux_in(
            &inner,
            "wsx-r-w",
            dir.path(),
            std::path::Path::new("/bin/wsx"),
            true,
        )
        .unwrap();
        let argv: Vec<String> = wrapped
            .get_argv()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert_eq!(argv[argv.len() - 2..], ["--", "claude"]);
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
    }

    #[test]
    fn wrap_scrubs_tmux_vars_from_actual_child_env() {
        // Regression: `CommandBuilder::new()` pre-seeds its env map from the
        // full process environment, so merely skipping TMUX/TMUX_PANE while
        // forwarding process vars leaves the base-env copies intact. If the
        // real process env has TMUX set (wsx running inside tmux, as in this
        // test), the wrapped command must not carry it through regardless.
        let mut env = EnvGuard::new();
        env.set("TMUX", "/private/socket,123,0");
        env.set("TMUX_PANE", "%42");

        let mut inner = portable_pty::CommandBuilder::new("claude");
        inner.cwd("/tmp/wt");
        let dir = tempfile::tempdir().unwrap();
        let wrapped = wrap_in_tmux_in(
            &inner,
            "wsx-r-w",
            dir.path(),
            std::path::Path::new("/bin/wsx"),
            false,
        )
        .unwrap();

        assert!(wrapped.get_env("TMUX").is_none());
        assert!(wrapped.get_env("TMUX_PANE").is_none());
    }
}
