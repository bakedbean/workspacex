//! Prior-session detection and Hermes session-resumption plumbing.
//!
//! Answers "does this worktree already have a persisted agent session, and if
//! so which one?" for each [`AgentKind`]. Claude/Pi/Codex detection is
//! filesystem-based; Hermes additionally records a per-worktree spawn marker
//! (under the gitdir) and queries `~/.hermes/state.db`. Re-exported from
//! `pty::session` so existing `crate::pty::session::*` call sites keep working.
//!
//! Claude/Pi/Codex all index their sessions by the worktree PATH, and wsx
//! recycles paths: archiving a workspace frees its slug, and the next
//! workspace drawing that slug for the same repo lands on the byte-identical
//! `<base>/<repo>/<slug>`. Path alone therefore can't answer "is this session
//! MINE?" — see [`write_worktree_epoch`] for the marker that disambiguates.

use crate::pty::agent_kind::AgentKind;
use crate::pty::session::resolve_gitdir;
use std::path::Path;

/// Gitdir-relative location of the session snapshot.
const WORKTREE_SESSIONS_MARKER: &str = "info/wsx-worktree-sessions";

/// The agent sessions that already existed at this worktree path the moment
/// the worktree was created — i.e. everything left behind by a *previous*
/// occupant of the path.
#[derive(Debug, Default, Clone)]
pub(crate) struct SessionSnapshot {
    /// Claude session JSONL file names.
    claude: std::collections::HashSet<String>,
    /// Pi session JSONL file names.
    pi: std::collections::HashSet<String>,
    /// Newest Codex rollout matching this cwd, as an absolute path.
    codex: Option<String>,
    /// omp session JSONL file names.
    omp: std::collections::HashSet<String>,
    /// agy's last conversation id for this cwd.
    agy: Option<String>,
}

impl SessionSnapshot {
    /// True if `name` is one of the Claude sessions that predate this worktree.
    fn has_claude(&self, name: &str) -> bool {
        self.claude.contains(name)
    }

    /// True if `name` is one of the Pi sessions that predate this worktree.
    fn has_pi(&self, name: &str) -> bool {
        self.pi.contains(name)
    }

    /// True if `name` is one of the omp sessions that predate this worktree.
    fn has_omp(&self, name: &str) -> bool {
        self.omp.contains(name)
    }

    /// True if `id` is the agy conversation that predates this worktree.
    fn is_agy(&self, id: &str) -> bool {
        self.agy.as_deref() == Some(id)
    }

    /// True if `rollout` is the Codex rollout that predates this worktree.
    fn is_codex(&self, rollout: &Path) -> bool {
        self.codex.as_deref() == Some(rollout.to_string_lossy().as_ref())
    }
}

/// Claude's session directory for `worktree`, or None if the path can't be
/// canonicalized. Claude stores sessions at
/// `~/.claude/projects/<encoded-cwd>/<uuid>.jsonl`, where the cwd encoding
/// maps every non-alphanumeric character to `-` (see
/// [`crate::activity::events::encode_cwd`], which delegates to sessionx).
pub(crate) fn claude_session_dir(worktree: &Path) -> Option<std::path::PathBuf> {
    let abs = std::fs::canonicalize(worktree).ok()?;
    let encoded = crate::activity::events::encode_cwd(&abs);
    Some(dirs::home_dir()?.join(".claude/projects").join(encoded))
}

/// True if Claude has a persisted session `session_id` for `worktree` —
/// i.e. `~/.claude/projects/<encoded-cwd>/<session_id>.jsonl` exists. The
/// guard before `--resume <id>`: Claude refuses to start when the id names
/// nothing, so a recorded id whose file is gone (deleted, or never flushed)
/// spawns fresh instead (`app::spawn`). No snapshot gate applies — the id was
/// reported by this workspace's own instance, so it is "ours" by construction.
pub fn claude_session_exists(worktree: &Path, session_id: &str) -> bool {
    claude_session_file(worktree, session_id).is_some()
}

/// The existing transcript for exactly this Claude session, never a cwd fallback.
pub(crate) fn claude_session_file(worktree: &Path, session_id: &str) -> Option<std::path::PathBuf> {
    if !plausible_session_id(session_id) {
        return None;
    }
    let path = claude_session_dir(worktree)?.join(format!("{session_id}.jsonl"));
    path.is_file().then_some(path)
}

/// True if pi has a persisted session `session_id` for `worktree` — a
/// `<timestamp>_<session_id>.jsonl` in its cwd-keyed session directory. Pi's
/// `--session-id` creates the session when this is false, so the check only
/// decides Fresh-vs-Continue for the spawn (handoff note, model flags), not
/// whether the flag is safe to pass.
pub fn pi_session_exists(worktree: &Path, session_id: &str) -> bool {
    pi_session_file(worktree, session_id).is_some()
}

/// The existing transcript whose full pi id matches this instance's pin.
pub(crate) fn pi_session_file(worktree: &Path, session_id: &str) -> Option<std::path::PathBuf> {
    if !pi_session_id_is_valid(session_id) {
        return None;
    }
    pi_session_files(worktree)
        .into_iter()
        .find(|file| file.id == session_id && file.path.is_file())
        .map(|file| file.path)
}

/// Test seam: pi's session directory for a worktree.
#[cfg(test)]
pub fn pi_session_dir_for_test(worktree: &Path) -> std::path::PathBuf {
    pi_session_dir(worktree).expect("canonicalizable worktree")
}

/// One of pi's session files for a worktree: the id from its file name
/// (`<timestamp>_<id>.jsonl`), its path, and its mtime.
#[derive(Debug, Clone)]
pub struct PiSessionFile {
    pub id: String,
    pub path: std::path::PathBuf,
    pub modified: std::time::SystemTime,
}

/// Every pi session file in `worktree`'s session directory.
pub fn pi_session_files(worktree: &Path) -> Vec<PiSessionFile> {
    let Some(dir) = pi_session_dir(worktree) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let name = path.file_name()?.to_str()?;
            let stem = name.strip_suffix(".jsonl")?;
            // `<timestamp>_<id>`: the timestamp never contains `_`, an id
            // might (user-chosen `--session-id`), so split at the first.
            let (_, id) = stem.split_once('_')?;
            if !pi_session_id_is_valid(id) {
                return None;
            }
            let modified = e.metadata().ok()?.modified().ok()?;
            Some(PiSessionFile {
                id: id.to_string(),
                path,
                modified,
            })
        })
        .collect()
}

/// The newest pi session in `worktree` not in `exclude` — for adopting a
/// pre-existing conversation as a primary's identity (it was the only pi
/// agent there before per-instance ids existed). `exclude` carries the ids
/// other instances already own so a peer's session is never adopted, and
/// sessions named in the worktree snapshot (a previous occupant of a
/// recycled path, see `write_worktree_sessions`) are never candidates.
pub fn newest_pi_session_id(worktree: &Path, exclude: &[String]) -> Option<String> {
    let snapshot = read_worktree_sessions(worktree);
    pi_session_files(worktree)
        .into_iter()
        .filter(|f| {
            let name = f.path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            snapshot.as_ref().is_none_or(|s| !s.has_pi(name))
        })
        .filter(|f| !exclude.iter().any(|x| x == &f.id))
        .max_by(|a, b| a.modified.cmp(&b.modified).then_with(|| a.id.cmp(&b.id)))
        .map(|f| f.id)
}

/// True if Codex has a rollout for thread `session_id` on disk — a
/// `rollout-<timestamp>-<session_id>.jsonl` anywhere under
/// `~/.codex/sessions/YYYY/MM/DD/`. Codex indexes threads globally (not per
/// cwd), so no worktree argument: `codex resume <id>` reopens the thread with
/// its own recorded cwd. The guard matters for the same reason as Claude's:
/// `codex resume` on an unknown id fails the launch.
pub fn codex_session_exists(session_id: &str) -> bool {
    codex_session_file(session_id).is_some()
}

/// The rollout for exactly this Codex thread, independent of cwd or mtime.
pub(crate) fn codex_session_file(session_id: &str) -> Option<std::path::PathBuf> {
    if !plausible_session_id(session_id) {
        return None;
    }
    let root = dirs::home_dir()?.join(".codex/sessions");
    // The tree is a fixed three levels deep; walk it without a dependency.
    fn walk(dir: &Path, depth: u8, session_id: &str) -> Option<std::path::PathBuf> {
        std::fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                return (depth > 0)
                    .then(|| walk(&path, depth - 1, session_id))
                    .flatten();
            }
            let name = path.file_name()?.to_str()?;
            // `rollout-YYYY-MM-DDTHH-MM-SS-<thread-id>.jsonl`: skip the
            // 19-byte timestamp and separator, not a suffix of another id.
            let id = name
                .strip_prefix("rollout-")?
                .strip_suffix(".jsonl")?
                .get(20..)?;
            (id == session_id && path.is_file()).then_some(path)
        })
    }
    walk(&root, 3, session_id)
}

/// omp's name for a terminal, derived the way `@oh-my-pi/pi-tui`'s
/// `getTerminalId` does it when stdin is a TTY: the device path minus
/// `/dev/`, with `/` mapped to `-` (`/dev/pts/3` → `pts-3`). That name is
/// the file omp writes its breadcrumb to, so it must match byte-for-byte.
pub fn omp_terminal_id(tty: &Path) -> Option<String> {
    let s = tty.to_str()?;
    let rest = s.strip_prefix("/dev/")?;
    (!rest.is_empty()).then(|| rest.replace('/', "-"))
}

/// The session file omp most recently opened on terminal `terminal_id`, if
/// its breadcrumb says that session belongs to `worktree`.
///
/// omp keeps `~/.omp/agent/terminal-sessions/<terminal-id>` as
/// `<cwd>\n<session-file>\n` (plus a third line `fresh` for a `/new`
/// boundary not yet written to disk) so that its own `--continue` can find
/// "this terminal's last session". wsx created the terminal, so while the
/// PTY is alive the name is unique to one agent instance and the crumb is an
/// exact answer to "which session is *this* omp in?" — the only per-instance
/// identity omp exposes. The cwd line is checked against `worktree` (both
/// canonicalized) because pts numbers are recycled: a crumb left by some
/// earlier process on the same device must not be taken for this one.
///
/// The cwd check is not enough on its own: two agents in the *same* worktree
/// can inherit each other's device numbers across a restart, and a slow
/// starting omp on a peer's old pts would read as the peer until it wrote its
/// own crumb. `evidence` says how to tell this terminal's crumb from a
/// previous occupant's:
///
/// - [`CrumbEvidence::Baseline`]: what the crumb looked like the instant the
///   terminal was created (`omp_crumb_snapshot`, taken by `spawn_session`
///   before the child runs). A crumb identical to the baseline is the old
///   occupant's no matter how recent; anything else was written by this omp,
///   which rewrites the file on every session open. Exact, no clock involved.
/// - [`CrumbEvidence::NotBefore`]: for a terminal wsx did not create (a tmux
///   pane), the tmux session's creation time; a crumb older than that, with
///   a second of slack for coarse file clocks, is the old occupant's.
///
/// Returns the session file path as written, whether or not it exists yet —
/// a `fresh` crumb names a file omp will create on first output. Existence is
/// the respawn path's concern (`omp_session_exists`).
pub fn omp_breadcrumb_session_file(
    terminal_id: &str,
    worktree: &Path,
    evidence: CrumbEvidence<'_>,
) -> Option<std::path::PathBuf> {
    let current = omp_crumb_snapshot(terminal_id)?;
    match evidence {
        CrumbEvidence::Baseline(Some(base)) if *base == current => return None,
        CrumbEvidence::Baseline(_) => {}
        CrumbEvidence::NotBefore(created) => {
            if current.modified + STALE_CRUMB_SLACK < created {
                return None;
            }
        }
    }
    let mut lines = current.body.lines();
    let cwd = Path::new(lines.next()?.trim());
    let file = lines.next()?.trim();
    if file.is_empty() {
        return None;
    }
    let same_dir = match (std::fs::canonicalize(cwd), std::fs::canonicalize(worktree)) {
        (Ok(a), Ok(b)) => a == b,
        // A crumb whose cwd no longer exists cannot be this live worktree's.
        _ => false,
    };
    same_dir.then(|| std::path::PathBuf::from(file))
}

/// How `omp_breadcrumb_session_file` separates this terminal's crumb from a
/// previous occupant's. See there.
#[derive(Debug, Clone, Copy)]
pub enum CrumbEvidence<'a> {
    /// The crumb as it was when the terminal was created; `None` = absent.
    Baseline(Option<&'a OmpCrumbSnapshot>),
    /// The terminal's creation time; older crumbs are not this terminal's.
    NotBefore(std::time::SystemTime),
}

/// Slack for `CrumbEvidence::NotBefore`: file mtimes come from the kernel's
/// coarse clock and some filesystems truncate to whole seconds, so a crumb
/// written right after creation may stamp fractionally before it.
const STALE_CRUMB_SLACK: std::time::Duration = std::time::Duration::from_secs(1);

/// An omp terminal breadcrumb as read at one moment: its mtime and body.
/// Two snapshots compare equal only if the file was not rewritten between
/// them (a rewrite with identical content still bumps the mtime).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OmpCrumbSnapshot {
    pub modified: std::time::SystemTime,
    pub body: String,
}

/// omp's breadcrumb for `terminal_id` right now, or `None` if there is none
/// (or the id is not a plausible file name).
pub fn omp_crumb_snapshot(terminal_id: &str) -> Option<OmpCrumbSnapshot> {
    if terminal_id.is_empty() || terminal_id.contains(['/', '\\']) {
        return None;
    }
    let crumb = dirs::home_dir()?
        .join(".omp/agent/terminal-sessions")
        .join(terminal_id);
    let modified = std::fs::metadata(&crumb).ok()?.modified().ok()?;
    let body = std::fs::read_to_string(crumb).ok()?;
    Some(OmpCrumbSnapshot { modified, body })
}

/// True if `session_file` — the absolute path an omp breadcrumb named — is
/// still a session file on disk. `omp --resume <path>` opens it directly.
pub fn omp_session_exists(session_file: &str) -> bool {
    let p = Path::new(session_file);
    p.is_absolute() && p.extension().is_some_and(|e| e == "jsonl") && p.is_file()
}

/// A harness-reported id we are willing to splice into a file name or an
/// argv: non-empty, no path separators. Ids are opaque otherwise.
fn plausible_session_id(id: &str) -> bool {
    !id.is_empty() && !id.starts_with('-') && !id.contains(['/', '\\'])
}

/// The id shape pi's `--session-id` accepts (its `assertValidSessionId`):
/// alphanumeric, `-`, `_`, `.`, starting and ending alphanumeric. A stored
/// pin that fails this would make pi exit at startup, so the spawn path
/// mints a fresh one instead of reusing it.
pub fn pi_session_id_is_valid(id: &str) -> bool {
    let first_last_ok = id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && id
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric());
    first_last_ok
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Pi's session directory for `worktree`, or None if the path can't be
/// canonicalized. Pi stores sessions at
/// `~/.pi/agent/sessions/--<encoded-cwd>--/<ts>_<uuid>.jsonl`, where the
/// encoding is shared with the activity parser.
fn pi_session_dir(worktree: &Path) -> Option<std::path::PathBuf> {
    let abs = std::fs::canonicalize(worktree).ok()?;
    let encoded = crate::activity::pi_events::encode_cwd(&abs);
    Some(dirs::home_dir()?.join(".pi/agent/sessions").join(encoded))
}

/// omp's session directory for `worktree`, or None if the path can't be
/// canonicalized. Delegates the three-scope cwd encoding to
/// [`crate::activity::omp_events`] so the snapshot gate and the activity tail
/// can never disagree about which directory a worktree's sessions live in.
fn omp_session_dir(worktree: &Path) -> Option<std::path::PathBuf> {
    crate::activity::omp_events::session_dir(worktree)
}

/// JSONL file names directly inside `dir`. Empty when `dir` is absent.
fn jsonl_names(dir: &Path) -> std::collections::HashSet<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Default::default();
    };
    entries
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().map(|x| x == "jsonl").unwrap_or(false))
        .filter_map(|e| e.file_name().into_string().ok())
        .collect()
}

/// Record which agent sessions already exist at this worktree's path, so a
/// later "does this worktree have a prior session?" question can tell the
/// current occupant's conversations from its predecessor's.
///
/// Claude, Pi, Codex and omp all index sessions by worktree PATH, and those indexes
/// outlive the workspace: archiving removes the worktree but leaves
/// `~/.claude/projects/<encoded-path>/` (and the pi/codex equivalents) on disk.
/// wsx also recycles paths — archiving frees a slug, and the next workspace
/// drawing that slug for the same repo lands on the byte-identical
/// `<base>/<repo>/<slug>`. Without this snapshot the new workspace inherits its
/// predecessor's session index and spawns with `--continue`, resuming a
/// conversation that belongs to unrelated work.
///
/// Identity, not timing: an earlier design compared the session's file
/// timestamp against a recorded worktree-creation instant, which fails both
/// ways. The two timestamps come from different clocks (CI caught a session
/// stamped 858µs *before* the marker it was created *after*), and the slack
/// needed to absorb that reopens the hole whenever a slug is recycled inside
/// the slack window. Naming the pre-existing sessions outright has neither
/// problem: archive and recreate a slug a millisecond apart and the verdict is
/// still exact.
///
/// Written by [`crate::git::create_worktree`] the moment `git worktree add`
/// succeeds. Lives in the gitdir (`<repo>/.git/worktrees/<name>/`) rather than
/// the worktree so it never shows up in `git status`, and because
/// `git worktree remove` deletes that directory along with the worktree — so a
/// recreated worktree always starts unsnapshotted and gets a fresh one here.
///
/// An **absent** file means "no snapshot", which degrades to the pre-snapshot
/// behaviour of treating any session at the path as resumable. That is what
/// worktrees adopted via `crate::data::workspace::import_existing` want: they
/// already existed on disk, so their sessions legitimately predate the
/// registry row. An **empty** file is different and meaningful — it records
/// that the path was clean when this worktree was created.
///
/// Errors propagate rather than being swallowed: this caller knows a snapshot
/// is mandatory, and a worktree that silently missed one is a worktree the
/// session-bleed bug can still reach.
pub fn write_worktree_sessions(worktree: &Path) -> crate::error::Result<()> {
    let gitdir = resolve_gitdir(&worktree.join(".git"), worktree).ok_or_else(|| {
        crate::error::Error::Io(std::io::Error::other(format!(
            "cannot resolve gitdir for worktree {}",
            worktree.display()
        )))
    })?;
    let mut out = String::new();
    if let Some(dir) = claude_session_dir(worktree) {
        for name in jsonl_names(&dir) {
            out.push_str(&format!("claude:{name}\n"));
        }
    }
    if let Some(dir) = pi_session_dir(worktree) {
        for name in jsonl_names(&dir) {
            out.push_str(&format!("pi:{name}\n"));
        }
    }
    if let Some(dir) = omp_session_dir(worktree) {
        for name in jsonl_names(&dir) {
            out.push_str(&format!("omp:{name}\n"));
        }
    }
    if let Some(rollout) = crate::activity::codex_events::locate_session_file(worktree) {
        out.push_str(&format!("codex:{}\n", rollout.display()));
    }
    if let Some(id) = agy_last_conversation(worktree) {
        out.push_str(&format!("agy:{id}\n"));
    }
    let path = gitdir.join(WORKTREE_SESSIONS_MARKER);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, out)?;
    Ok(())
}

/// Read this worktree's session snapshot, or `None` when it was never written.
///
/// `None` means "no gate" — see [`write_worktree_sessions`] for which
/// worktrees legitimately have no snapshot.
fn read_worktree_sessions(worktree: &Path) -> Option<SessionSnapshot> {
    let path = resolve_gitdir(&worktree.join(".git"), worktree)?.join(WORKTREE_SESSIONS_MARKER);
    let contents = std::fs::read_to_string(&path).ok()?;
    let mut snap = SessionSnapshot::default();
    for line in contents.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix("claude:") {
            snap.claude.insert(name.to_string());
        } else if let Some(name) = line.strip_prefix("pi:") {
            snap.pi.insert(name.to_string());
        } else if let Some(name) = line.strip_prefix("omp:") {
            snap.omp.insert(name.to_string());
        } else if let Some(path) = line.strip_prefix("codex:") {
            snap.codex = Some(path.to_string());
        } else if let Some(id) = line.strip_prefix("agy:") {
            snap.agy = Some(id.to_string());
        }
    }
    Some(snap)
}

/// True if Claude Code has a persisted session JSONL for this worktree that
/// belongs to the *current* occupant of the path.
///
/// Claude's index is keyed on path alone and outlives the workspace, so a
/// session named in this worktree's snapshot was left by a previous occupant
/// and must not be resumed — see [`write_worktree_sessions`].
pub fn has_prior_session(worktree: &Path) -> bool {
    let Some(dir) = claude_session_dir(worktree) else {
        return false;
    };
    let snapshot = read_worktree_sessions(worktree);
    jsonl_names(&dir)
        .iter()
        .any(|name| snapshot.as_ref().is_none_or(|s| !s.has_claude(name)))
}

/// Marker recorded when wsx first spawns Hermes for a worktree.
///
/// File format (`.git/info/wsx-hermes-spawn-at`):
/// ```text
/// <start_ts>\n
/// <session_id>\n   ← optional; absent on initial write, added by cache_hermes_session_id_in_marker
/// ```
///
/// Old single-line files (timestamp only) continue to parse correctly with
/// `session_id = None`.
#[derive(Debug, Clone)]
pub(crate) struct HermesSpawnMarker {
    /// Unix epoch seconds (fractional) when wsx first spawned Hermes for this worktree.
    pub(crate) start_ts: f64,
    /// Cached session id discovered by a previous lookup. `None` until the
    /// first successful call to `latest_hermes_session_id_default`.
    pub(crate) session_id: Option<String>,
}

/// Read the spawn marker for this worktree.
/// Returns None if absent or unparseable (best-effort: silent on IO/parse errors).
pub(crate) fn read_hermes_spawn_marker(worktree: &Path) -> Option<HermesSpawnMarker> {
    let path = resolve_gitdir(&worktree.join(".git"), worktree)?.join("info/wsx-hermes-spawn-at");
    let contents = std::fs::read_to_string(&path).ok()?;
    let mut lines = contents.lines();
    let start_ts: f64 = lines.next()?.trim().parse().ok()?;
    let session_id = lines
        .next()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Some(HermesSpawnMarker {
        start_ts,
        session_id,
    })
}

/// Write a fresh spawn-timestamp marker for this worktree.
///
/// Writes only the first line (`<now>\n`). The `session_id` line is added
/// later by `cache_hermes_session_id_in_marker` once we discover which
/// session Hermes created for this spawn. Callers that want idempotent
/// behaviour must guard the call themselves (see `prepare_hermes_workspace`).
///
/// Best-effort: silent on IO error.
pub(crate) fn write_hermes_spawn_marker(worktree: &Path) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    if let Some(gitdir) = resolve_gitdir(&worktree.join(".git"), worktree) {
        let info_dir = gitdir.join("info");
        if !info_dir.exists() && std::fs::create_dir_all(&info_dir).is_err() {
            return;
        }
        let _ = std::fs::write(info_dir.join("wsx-hermes-spawn-at"), format!("{now}\n"));
    }
}

/// Update the cached session_id in the marker file, preserving the
/// original start_ts. Best-effort: silent on IO error.
fn cache_hermes_session_id_in_marker(worktree: &Path, session_id: &str) {
    let Some(existing) = read_hermes_spawn_marker(worktree) else {
        return;
    };
    if let Some(gitdir) = resolve_gitdir(&worktree.join(".git"), worktree) {
        let info_dir = gitdir.join("info");
        if !info_dir.exists() && std::fs::create_dir_all(&info_dir).is_err() {
            return;
        }
        let _ = std::fs::write(
            info_dir.join("wsx-hermes-spawn-at"),
            format!("{}\n{}\n", existing.start_ts, session_id),
        );
    }
}

/// True if pi has a persisted session JSONL for this worktree that belongs to
/// the *current* occupant of the path.
///
/// Path-keyed and worktree-outliving exactly like Claude's index, so the same
/// snapshot rule applies.
pub fn has_prior_pi_session(worktree: &Path) -> bool {
    let Some(dir) = pi_session_dir(worktree) else {
        return false;
    };
    let snapshot = read_worktree_sessions(worktree);
    jsonl_names(&dir)
        .iter()
        .any(|name| snapshot.as_ref().is_none_or(|s| !s.has_pi(name)))
}

/// True if omp has a persisted session JSONL for this worktree that belongs to
/// the *current* occupant of the path.
///
/// omp indexes by path, so it inherits the same recycled-slug hazard as Claude
/// and Pi — see [`write_worktree_sessions`].
pub fn has_prior_omp_session(worktree: &Path) -> bool {
    let Some(dir) = omp_session_dir(worktree) else {
        return false;
    };
    let snapshot = read_worktree_sessions(worktree);
    jsonl_names(&dir)
        .iter()
        .any(|name| snapshot.as_ref().is_none_or(|s| !s.has_omp(name)))
}

/// Return the most recent Hermes session ID started at or after `spawn_ts`.
/// Path-parameterized for testing; production callers use
/// `latest_hermes_session_id_default`.
///
/// `spawn_ts` is the Unix epoch (seconds, fractional) when wsx spawned
/// Hermes for the worktree of interest. The query uses a 2-second
/// look-back buffer to absorb clock skew between our marker-write time
/// and Hermes's `time.time()` call when it creates the row.
///
/// Opens the db read-only (no `immutable=1`) so the reader sees WAL-pending
/// writes from a live Hermes process. WAL mode supports concurrent
/// readers + 1 writer, so this neither blocks Hermes nor returns stale data.
fn latest_hermes_session_id(db_path: &Path, spawn_ts: f64) -> Option<String> {
    if !db_path.is_file() {
        return None;
    }
    // We open WITHOUT immutable=1 so the reader sees WAL-pending writes from
    // the live Hermes process. WAL mode allows concurrent readers + 1 writer,
    // so plain read-only access is non-blocking and returns the live view.
    // immutable=1 was a previous (wrong) choice that silently filtered out
    // WAL pages and made the dashboard show stale data.
    let uri = format!("file:{}?mode=ro", db_path.display());
    let conn = rusqlite::Connection::open_with_flags(
        &uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .ok()?;
    conn.query_row(
        "SELECT id FROM sessions WHERE started_at >= ?1 - 2.0 ORDER BY started_at DESC LIMIT 1",
        [&spawn_ts],
        |row| row.get::<_, String>(0),
    )
    .ok()
}

/// Production wrapper for `latest_hermes_session_id` that resolves
/// `~/.hermes/state.db` and reads the spawn marker for this worktree.
///
/// Uses a two-level lookup strategy:
/// 1. **Fast path**: if the marker already has a cached `session_id` and that
///    session still exists in the db, return it immediately. This avoids
///    cross-workspace pollution where the time-based query might return a
///    session from a different worktree that was started after this one.
/// 2. **Slow path**: time-based lookup via `latest_hermes_session_id`. On
///    success the result is written back into the marker so future calls use
///    the fast path. If the cached id is stale (session pruned/deleted), this
///    same slow path is used as fallback.
pub fn latest_hermes_session_id_default(worktree: &Path) -> Option<String> {
    let marker = read_hermes_spawn_marker(worktree)?;
    let db = dirs::home_dir()?.join(".hermes/state.db");

    // Fast path: cached session_id that is still alive in the db.
    if let Some(ref id) = marker.session_id {
        if session_exists(&db, id) {
            return Some(id.clone());
        }
        // Cached id is dead (session pruned/deleted); fall through to slow path.
    }

    // Slow path: time-based lookup, then cache the result for next time.
    let id = latest_hermes_session_id(&db, marker.start_ts)?;
    cache_hermes_session_id_in_marker(worktree, &id);
    Some(id)
}

/// Return true if `session_id` exists in the sessions table of `db_path`.
/// Opens the db read-only. Returns false on any IO/parse/query error.
fn session_exists(db_path: &Path, session_id: &str) -> bool {
    if !db_path.is_file() {
        return false;
    }
    let uri = format!("file:{}?mode=ro", db_path.display());
    let Ok(conn) = rusqlite::Connection::open_with_flags(
        &uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    ) else {
        return false;
    };
    conn.query_row("SELECT 1 FROM sessions WHERE id = ?1", [session_id], |_| {
        Ok(())
    })
    .is_ok()
}

/// True if a wsx-spawned Hermes session exists for this worktree.
pub fn has_prior_hermes_session(worktree: &Path) -> bool {
    latest_hermes_session_id_default(worktree).is_some()
}

/// Resolve whether a workspace has a prior session based on the agent kind.
pub fn has_prior_session_for(worktree: &Path, agent: AgentKind) -> bool {
    match agent {
        AgentKind::Claude => has_prior_session(worktree),
        AgentKind::Pi => has_prior_pi_session(worktree),
        AgentKind::Hermes => has_prior_hermes_session(worktree),
        AgentKind::Codex => has_prior_codex_session(worktree),
        AgentKind::Omp => has_prior_omp_session(worktree),
        AgentKind::Agy => has_prior_agy_session(worktree),
    }
}

/// agy's CLI state directory (`~/.gemini/antigravity-cli`).
fn agy_state_dir() -> Option<std::path::PathBuf> {
    Some(dirs::home_dir()?.join(".gemini/antigravity-cli"))
}

/// True if agy has conversation `id` on disk
/// (`~/.gemini/antigravity-cli/conversations/<id>.db`). The guard before
/// `--conversation <id>`, so a vanished conversation spawns fresh instead.
pub fn agy_conversation_exists(id: &str) -> bool {
    plausible_session_id(id)
        && agy_state_dir()
            .is_some_and(|d| d.join("conversations").join(format!("{id}.db")).is_file())
}

/// The conversation `agy -c` would resume in `worktree`: agy keeps a
/// cwd → last-conversation map in `cache/last_conversations.json`. Keys are
/// the cwd as agy saw it, so both the given and canonical forms are tried.
fn agy_last_conversation(worktree: &Path) -> Option<String> {
    let path = agy_state_dir()?.join("cache/last_conversations.json");
    let map: std::collections::HashMap<String, String> =
        serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let canonical = std::fs::canonicalize(worktree).ok();
    [Some(worktree.to_path_buf()), canonical]
        .into_iter()
        .flatten()
        .find_map(|p| map.get(p.to_string_lossy().as_ref()).cloned())
}

/// True if agy has a conversation for this worktree that belongs to the
/// *current* occupant of the path — the same path-reuse gate as Codex.
pub fn has_prior_agy_session(worktree: &Path) -> bool {
    let Some(id) = agy_last_conversation(worktree) else {
        return false;
    };
    agy_conversation_exists(&id) && read_worktree_sessions(worktree).is_none_or(|s| !s.is_agy(&id))
}

/// True if Codex has a recorded session whose `cwd` matches this worktree and
/// which belongs to the *current* occupant of the path.
///
/// Delegates to `codex_events::locate_session_file`, which scans
/// `~/.codex/sessions` for the **newest** rollout whose embedded cwd matches —
/// a cwd match is a path match, so a rollout left by a previous occupant would
/// otherwise qualify. If the newest match is still the one the snapshot
/// recorded, no session has started since this worktree was created.
///
/// Only the newest rollout is recorded, because that is all sessionx exposes.
/// The gap that leaves is narrow: were that exact rollout deleted, an older
/// one would surface and read as new. Codex prunes oldest-first, so the
/// recorded rollout outlives the ones behind it.
pub fn has_prior_codex_session(worktree: &Path) -> bool {
    let Some(rollout) = crate::activity::codex_events::locate_session_file(worktree) else {
        return false;
    };
    read_worktree_sessions(worktree).is_none_or(|s| !s.is_codex(&rollout))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::EnvGuard;

    #[test]
    fn has_prior_session_finds_jsonl() {
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        let abs = std::fs::canonicalize(work.path()).unwrap();
        let encoded = crate::activity::events::encode_cwd(&abs);
        let session_dir = home.path().join(".claude/projects").join(&encoded);
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::write(session_dir.join("abc.jsonl"), "{}").unwrap();

        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        let result = has_prior_session(work.path());
        assert!(
            result,
            "expected to find prior session at {}",
            session_dir.display()
        );
    }

    #[test]
    fn claude_session_exists_checks_the_named_file_only() {
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        let name = seed_claude_session(home.path(), work.path());
        let id = name.trim_end_matches(".jsonl");

        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        assert!(claude_session_exists(work.path(), id));
        assert!(
            !claude_session_exists(work.path(), "0000-not-there"),
            "a recorded id whose file is gone must not be resumed"
        );
        assert!(!claude_session_exists(work.path(), ""));
        assert!(
            !claude_session_exists(work.path(), "../escape"),
            "ids never carry path separators"
        );
        let other = tempfile::TempDir::new().unwrap();
        assert!(
            !claude_session_exists(other.path(), id),
            "sessions are indexed per worktree path"
        );
    }

    #[test]
    fn pi_session_exists_matches_the_id_suffix_of_a_timestamped_file() {
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        let abs = std::fs::canonicalize(work.path()).unwrap();
        let encoded = crate::activity::pi_events::encode_cwd(&abs);
        let dir = home.path().join(".pi/agent/sessions").join(encoded);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("2026-09-13T10-00-00_abc123def456.jsonl"), "{}").unwrap();

        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        assert!(pi_session_exists(work.path(), "abc123def456"));
        assert!(
            !pi_session_exists(work.path(), "abc123"),
            "prefixes don't match"
        );
        assert!(!pi_session_exists(work.path(), "zzz"));
        assert!(!pi_session_exists(work.path(), ""));
    }

    /// Write a pi session file with the given id and mtime `secs` after the
    /// epoch.
    fn seed_pi_session(home: &std::path::Path, worktree: &std::path::Path, id: &str, secs: u64) {
        let abs = std::fs::canonicalize(worktree).unwrap();
        let encoded = crate::activity::pi_events::encode_cwd(&abs);
        let dir = home.join(".pi/agent/sessions").join(encoded);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("2026-01-01T00-00-{secs:02}_{id}.jsonl"));
        std::fs::write(&path, "{}\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs))
            .unwrap();
    }

    #[test]
    fn newest_pi_session_skips_ids_other_instances_own() {
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        seed_pi_session(home.path(), work.path(), "older0000", 10);
        seed_pi_session(home.path(), work.path(), "peers0000", 40);

        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        assert_eq!(
            newest_pi_session_id(work.path(), &["peers0000".to_string()]).as_deref(),
            Some("older0000")
        );
        assert_eq!(
            newest_pi_session_id(work.path(), &[]).as_deref(),
            Some("peers0000")
        );
        let none = tempfile::TempDir::new().unwrap();
        assert_eq!(newest_pi_session_id(none.path(), &[]), None);
        // A previous occupant's session, named in the worktree snapshot, is
        // never adopted — even when it is the newest.
        snapshot(work.path(), &["pi:2026-01-01T00-00-40_peers0000.jsonl"]);
        assert_eq!(
            newest_pi_session_id(work.path(), &[]).as_deref(),
            Some("older0000")
        );
    }

    #[test]
    fn codex_session_exists_finds_the_rollout_by_thread_id() {
        let home = tempfile::TempDir::new().unwrap();
        let dir = home.path().join(".codex/sessions/2026/09/13");
        std::fs::create_dir_all(&dir).unwrap();
        let id = "01a080db-c2a2-7e92-a90a-d267ae83eb3d";
        std::fs::write(
            dir.join(format!("rollout-2026-09-13T07-51-21-{id}.jsonl")),
            "{}",
        )
        .unwrap();

        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        assert!(codex_session_exists(id));
        assert!(!codex_session_exists(
            "01a080db-c2a2-7e92-a90a-000000000000"
        ));
        assert!(!codex_session_exists("../x"));
        std::fs::remove_dir_all(home.path().join(".codex")).unwrap();
        assert!(!codex_session_exists(id), "no sessions root at all");
    }

    #[test]
    fn ids_that_look_like_options_are_rejected() {
        assert!(!claude_session_exists(Path::new("/tmp"), "-r"));
        assert!(!codex_session_exists("--last"));
        assert!(!pi_session_exists(Path::new("/tmp"), "-x"));
        assert!(pi_session_id_is_valid("0123456789abcdef0123456789abcdef"));
        assert!(pi_session_id_is_valid(
            "019e5f7e-7dfd-7136-b2f0-511f75057dc5"
        ));
        assert!(!pi_session_id_is_valid("-abc"));
        assert!(!pi_session_id_is_valid("abc."));
        assert!(!pi_session_id_is_valid("a b"));
        assert!(!pi_session_id_is_valid(""));
    }

    #[test]
    fn omp_terminal_id_mirrors_pi_tui() {
        assert_eq!(
            omp_terminal_id(Path::new("/dev/pts/3")).as_deref(),
            Some("pts-3")
        );
        assert_eq!(
            omp_terminal_id(Path::new("/dev/ttys004")).as_deref(),
            Some("ttys004")
        );
        assert_eq!(omp_terminal_id(Path::new("/dev/")), None);
        assert_eq!(omp_terminal_id(Path::new("pts/3")), None);
    }

    fn write_omp_crumb(home: &std::path::Path, terminal_id: &str, body: &str) {
        let dir = home.join(".omp/agent/terminal-sessions");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(terminal_id), body).unwrap();
    }

    #[test]
    fn omp_breadcrumb_names_the_session_when_its_cwd_is_this_worktree() {
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        let other = tempfile::TempDir::new().unwrap();
        let abs = std::fs::canonicalize(work.path()).unwrap();
        let file = home.path().join(".omp/agent/sessions/x/2026_abc.jsonl");
        write_omp_crumb(
            home.path(),
            "pts-7",
            &format!("{}\n{}\n", abs.display(), file.display()),
        );
        // A `/new` boundary: same shape plus a trailing `fresh`.
        write_omp_crumb(
            home.path(),
            "pts-8",
            &format!("{}\n{}\nfresh\n", abs.display(), file.display()),
        );
        // A crumb for a directory that has since been removed.
        write_omp_crumb(
            home.path(),
            "pts-9",
            &format!("{}/gone\n{}\n", abs.display(), file.display()),
        );

        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        let any = CrumbEvidence::Baseline(None);
        assert_eq!(
            omp_breadcrumb_session_file("pts-7", work.path(), any).as_deref(),
            Some(file.as_path())
        );
        assert_eq!(
            omp_breadcrumb_session_file("pts-8", work.path(), any).as_deref(),
            Some(file.as_path()),
            "a fresh crumb still names the file omp will write"
        );
        assert_eq!(
            omp_breadcrumb_session_file("pts-7", other.path(), any),
            None,
            "a recycled pts carrying another directory's crumb is not ours"
        );
        assert_eq!(omp_breadcrumb_session_file("pts-9", work.path(), any), None);
        assert_eq!(
            omp_breadcrumb_session_file("pts-404", work.path(), any),
            None
        );
        assert_eq!(
            omp_breadcrumb_session_file("../etc", work.path(), any),
            None
        );
    }

    #[test]
    fn omp_breadcrumb_identical_to_the_creation_baseline_is_a_previous_occupants() {
        // Same worktree, same device number, crumb written a moment before
        // this terminal existed — the case a time window cannot settle.
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        let abs = std::fs::canonicalize(work.path()).unwrap();
        write_omp_crumb(
            home.path(),
            "pts-3",
            &format!(
                "{}\n/home/x/.omp/agent/sessions/-w/peer.jsonl\n",
                abs.display()
            ),
        );
        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        let baseline = omp_crumb_snapshot("pts-3").expect("crumb present at creation");
        assert_eq!(
            omp_breadcrumb_session_file(
                "pts-3",
                work.path(),
                CrumbEvidence::Baseline(Some(&baseline))
            ),
            None,
            "unchanged since the terminal was created: not ours"
        );
        // This omp opens its own session: the crumb is rewritten.
        write_omp_crumb(
            home.path(),
            "pts-3",
            &format!(
                "{}\n/home/x/.omp/agent/sessions/-w/mine.jsonl\n",
                abs.display()
            ),
        );
        let got = omp_breadcrumb_session_file(
            "pts-3",
            work.path(),
            CrumbEvidence::Baseline(Some(&baseline)),
        );
        assert_eq!(
            got.as_deref()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str()),
            Some("mine.jsonl")
        );
        assert_eq!(omp_crumb_snapshot("pts-nope"), None);
    }

    #[test]
    fn omp_breadcrumb_older_than_the_terminal_is_a_stale_peer_crumb() {
        // Same worktree, same device number, but the crumb predates this
        // terminal: it was left by whichever agent had the pts before.
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        let abs = std::fs::canonicalize(work.path()).unwrap();
        write_omp_crumb(
            home.path(),
            "pts-3",
            &format!(
                "{}\n/home/x/.omp/agent/sessions/-w/peer.jsonl\n",
                abs.display()
            ),
        );
        let crumb = home.path().join(".omp/agent/terminal-sessions/pts-3");
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        std::fs::File::options()
            .write(true)
            .open(&crumb)
            .unwrap()
            .set_modified(old)
            .unwrap();

        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        let created = old + std::time::Duration::from_secs(60);
        let not_before = CrumbEvidence::NotBefore(created);
        assert_eq!(
            omp_breadcrumb_session_file("pts-3", work.path(), not_before),
            None
        );
        // omp on this terminal rewrites the crumb: now it is ours.
        std::fs::File::options()
            .write(true)
            .open(&crumb)
            .unwrap()
            .set_modified(created + std::time::Duration::from_secs(1))
            .unwrap();
        assert!(omp_breadcrumb_session_file("pts-3", work.path(), not_before).is_some());
        // Inside the slack (coarse clock) still counts as ours.
        std::fs::File::options()
            .write(true)
            .open(&crumb)
            .unwrap()
            .set_modified(created - std::time::Duration::from_millis(500))
            .unwrap();
        assert!(omp_breadcrumb_session_file("pts-3", work.path(), not_before).is_some());
    }

    #[test]
    fn omp_session_exists_wants_an_absolute_jsonl_on_disk() {
        let home = tempfile::TempDir::new().unwrap();
        let file = home.path().join("s.jsonl");
        assert!(!omp_session_exists(file.to_str().unwrap()));
        std::fs::write(&file, "{}").unwrap();
        assert!(omp_session_exists(file.to_str().unwrap()));
        assert!(!omp_session_exists("relative/s.jsonl"));
        let txt = home.path().join("s.txt");
        std::fs::write(&txt, "{}").unwrap();
        assert!(!omp_session_exists(txt.to_str().unwrap()));
    }

    #[test]
    fn has_prior_session_finds_jsonl_for_path_with_space() {
        // Regression: a repo whose name contains a space (e.g. "meals backend")
        // yields a worktree path with a space. The encoder must map it to '-'
        // to match the real ~/.claude/projects directory Claude writes.
        let home = tempfile::TempDir::new().unwrap();
        let parent = tempfile::TempDir::new().unwrap();
        let work = parent.path().join("meals backend");
        std::fs::create_dir_all(&work).unwrap();
        let abs = std::fs::canonicalize(&work).unwrap();
        let encoded = crate::activity::events::encode_cwd(&abs);
        let session_dir = home.path().join(".claude/projects").join(&encoded);
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::write(session_dir.join("abc.jsonl"), "{}").unwrap();

        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        assert!(
            has_prior_session(&work),
            "expected to find prior session at {}",
            session_dir.display()
        );
    }

    /// Build a fake `$HOME`-rooted Claude session index for `worktree` and
    /// drop one JSONL in it. Returns the session file's name.
    fn seed_claude_session(home: &std::path::Path, worktree: &std::path::Path) -> String {
        let abs = std::fs::canonicalize(worktree).unwrap();
        let encoded = crate::activity::events::encode_cwd(&abs);
        let dir = home.join(".claude/projects").join(&encoded);
        std::fs::create_dir_all(&dir).unwrap();
        let name = "656c166a-911b-4375-9db9-007b8456f3e3.jsonl";
        std::fs::write(dir.join(name), "{}").unwrap();
        name.to_string()
    }

    /// Write a snapshot listing `lines` verbatim, standing in for whatever the
    /// path held when the worktree was created.
    fn snapshot(worktree: &std::path::Path, lines: &[&str]) {
        let info = worktree.join(".git/info");
        std::fs::create_dir_all(&info).unwrap();
        let mut body = lines.join("\n");
        if !body.is_empty() {
            body.push('\n');
        }
        std::fs::write(info.join("wsx-worktree-sessions"), body).unwrap();
    }

    #[test]
    fn has_prior_session_ignores_a_session_named_in_the_snapshot() {
        // Regression: archiving a workspace frees its slug but leaves
        // ~/.claude/projects/<encoded-path>/ behind. A new workspace drawing
        // the same slug lands on the identical worktree path and used to
        // inherit that session index, spawning `--continue` into a stranger's
        // conversation.
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        let name = seed_claude_session(home.path(), work.path());
        snapshot(work.path(), &[&format!("claude:{name}")]);

        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        assert!(
            !has_prior_session(work.path()),
            "a session that predates the worktree must not count as a prior session"
        );
    }

    #[test]
    fn has_prior_session_keeps_a_session_absent_from_the_snapshot() {
        // The worktree was created on a clean path; this session started
        // inside its lifetime and is therefore its own.
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        snapshot(work.path(), &[]);
        seed_claude_session(home.path(), work.path());

        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        assert!(
            has_prior_session(work.path()),
            "a session started after the worktree must still resume"
        );
    }

    #[test]
    fn has_prior_session_sees_a_new_session_alongside_a_snapshotted_one() {
        // The discriminator is identity, not count: a stale session sitting
        // next to a fresh one must not mask the fresh one.
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        let stale = seed_claude_session(home.path(), work.path());
        snapshot(work.path(), &[&format!("claude:{stale}")]);
        let abs = std::fs::canonicalize(work.path()).unwrap();
        let dir = home
            .path()
            .join(".claude/projects")
            .join(crate::activity::events::encode_cwd(&abs));
        std::fs::write(dir.join("fresh-session.jsonl"), "{}").unwrap();

        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        assert!(
            has_prior_session(work.path()),
            "a session outside the snapshot must be found even beside a snapshotted one"
        );
    }

    #[test]
    fn has_prior_session_is_ungated_without_a_snapshot() {
        // Worktrees adopted via `import_existing`, and every worktree created
        // before snapshots shipped, have none. They must keep the original
        // ungated behaviour rather than silently losing resume.
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(work.path().join(".git/info")).unwrap();
        seed_claude_session(home.path(), work.path());

        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        assert!(has_prior_session(work.path()), "no snapshot means no gate");
    }

    #[test]
    fn has_prior_pi_session_ignores_a_session_named_in_the_snapshot() {
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        let abs = std::fs::canonicalize(work.path()).unwrap();
        let encoded = crate::activity::pi_events::encode_cwd(&abs);
        let dir = home.path().join(".pi/agent/sessions").join(encoded);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("1770000000_abc.jsonl"), "{}").unwrap();
        snapshot(work.path(), &["pi:1770000000_abc.jsonl"]);

        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        assert!(
            !has_prior_pi_session(work.path()),
            "pi inherits the same path-reuse hazard as claude"
        );
    }

    /// Write an omp session JSONL under `$HOME/.omp/agent/sessions` for
    /// `worktree`, using the same encoding `omp_session_dir` resolves. Returns
    /// the session directory.
    ///
    /// Computes the name through `encode_cwd` rather than hardcoding one: a
    /// `TempDir` worktree lives under the system temp root while the fake
    /// `$HOME` is a sibling temp dir, so this takes the tmp branch — but the
    /// helper stays correct if that ever changes.
    fn seed_omp_session(
        home: &std::path::Path,
        worktree: &std::path::Path,
        name: &str,
    ) -> std::path::PathBuf {
        let abs = std::fs::canonicalize(worktree).unwrap();
        let canon_home = std::fs::canonicalize(home).unwrap();
        let tmp = std::env::temp_dir();
        let tmp = std::fs::canonicalize(&tmp).unwrap_or(tmp);
        let encoded = crate::activity::omp_events::encode_cwd(&abs, &canon_home, &tmp);
        let dir = home.join(".omp/agent/sessions").join(encoded);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), "{}\n").unwrap();
        dir
    }

    /// omp indexes sessions by path, so it inherits the recycled-slug hazard
    /// that `write_worktree_sessions` exists to close: archiving frees a slug,
    /// the next workspace for the same repo lands on a byte-identical path, and
    /// a `-c` spawn would resume a stranger's conversation.
    #[test]
    fn has_prior_omp_session_ignores_a_session_named_in_the_snapshot() {
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        let dir = seed_omp_session(home.path(), work.path(), "1770000000_abc.jsonl");
        assert!(dir.is_dir());
        snapshot(work.path(), &["omp:1770000000_abc.jsonl"]);

        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        assert!(
            !has_prior_omp_session(work.path()),
            "omp inherits the same path-reuse hazard as claude and pi"
        );
    }

    #[test]
    fn has_prior_omp_session_finds_a_session_created_after_the_snapshot() {
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        seed_omp_session(home.path(), work.path(), "1770000000_old.jsonl");
        snapshot(work.path(), &["omp:1770000000_old.jsonl"]);
        seed_omp_session(home.path(), work.path(), "1770000001_new.jsonl");

        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        assert!(
            has_prior_omp_session(work.path()),
            "a session outside the snapshot is this occupant's own"
        );
    }

    /// `write_worktree_sessions` must record omp's files, or the two tests
    /// above are testing a gate that production never closes.
    #[test]
    fn write_worktree_sessions_records_omp_files() {
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(work.path().join(".git/info")).unwrap();
        seed_omp_session(home.path(), work.path(), "1770000000_abc.jsonl");

        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        write_worktree_sessions(work.path()).unwrap();
        let body =
            std::fs::read_to_string(work.path().join(".git/info/wsx-worktree-sessions")).unwrap();
        assert!(
            body.contains("omp:1770000000_abc.jsonl"),
            "snapshot must name omp sessions: {body:?}"
        );
    }

    /// Seed agy's cwd → conversation map and the conversation's db file.
    fn seed_agy_conversation(home: &std::path::Path, worktree: &std::path::Path, id: &str) {
        let state = home.join(".gemini/antigravity-cli");
        std::fs::create_dir_all(state.join("cache")).unwrap();
        std::fs::create_dir_all(state.join("conversations")).unwrap();
        let abs = std::fs::canonicalize(worktree).unwrap();
        let map = serde_json::json!({ abs.to_string_lossy(): id });
        std::fs::write(state.join("cache/last_conversations.json"), map.to_string()).unwrap();
        std::fs::write(state.join(format!("conversations/{id}.db")), "").unwrap();
    }

    #[test]
    fn has_prior_agy_session_needs_mapped_conversation_on_disk() {
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        assert!(!has_prior_agy_session(work.path()));

        seed_agy_conversation(home.path(), work.path(), "c-1");
        assert!(has_prior_agy_session(work.path()));
        assert!(agy_conversation_exists("c-1"));
        assert!(!agy_conversation_exists("../c-1"));

        std::fs::remove_file(
            home.path()
                .join(".gemini/antigravity-cli/conversations/c-1.db"),
        )
        .unwrap();
        assert!(!has_prior_agy_session(work.path()), "db gone: spawn fresh");
    }

    #[test]
    fn agy_conversation_from_a_previous_occupant_is_not_resumed() {
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(work.path().join(".git/info")).unwrap();
        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        seed_agy_conversation(home.path(), work.path(), "old");
        write_worktree_sessions(work.path()).unwrap();
        assert!(!has_prior_agy_session(work.path()));

        seed_agy_conversation(home.path(), work.path(), "new");
        assert!(has_prior_agy_session(work.path()));
    }

    /// Write a Codex rollout under `$HOME/.codex/sessions` whose embedded cwd
    /// is `worktree`, the shape `locate_session_file` matches on. Returns its
    /// absolute path.
    fn seed_codex_rollout(
        home: &std::path::Path,
        worktree: &std::path::Path,
        name: &str,
    ) -> std::path::PathBuf {
        let abs = std::fs::canonicalize(worktree).unwrap();
        let dir = home.join(".codex/sessions/2026/08/18");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("rollout-{name}.jsonl"));
        let line = format!(
            r#"{{"type":"session_meta","payload":{{"cwd":"{}"}}}}"#,
            abs.display()
        );
        std::fs::write(&path, format!("{line}\n")).unwrap();
        path
    }

    #[test]
    fn has_prior_codex_session_ignores_the_rollout_named_in_the_snapshot() {
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        let rollout = seed_codex_rollout(home.path(), work.path(), "old");
        snapshot(work.path(), &[&format!("codex:{}", rollout.display())]);

        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        assert!(
            !has_prior_codex_session(work.path()),
            "the rollout the snapshot recorded belongs to the previous occupant"
        );
    }

    #[test]
    fn has_prior_codex_session_keeps_a_rollout_absent_from_the_snapshot() {
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        let old = seed_codex_rollout(home.path(), work.path(), "old");
        snapshot(work.path(), &[&format!("codex:{}", old.display())]);
        // A newer rollout for the same cwd: this worktree's own session.
        // `locate_session_file` sorts by mtime, so make it unambiguously newer.
        let new = seed_codex_rollout(home.path(), work.path(), "new");
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&new)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(later))
            .unwrap();

        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        assert!(
            has_prior_codex_session(work.path()),
            "a rollout started after the worktree must still resume"
        );
    }

    #[test]
    fn has_prior_codex_session_is_ungated_without_a_snapshot() {
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(work.path().join(".git/info")).unwrap();
        seed_codex_rollout(home.path(), work.path(), "adopted");

        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        assert!(
            has_prior_codex_session(work.path()),
            "no snapshot means no gate for codex either"
        );
    }

    #[test]
    fn has_prior_session_returns_false_for_empty_dir() {
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        let mut env = EnvGuard::new();
        env.set("HOME", home.path());
        let result = has_prior_session(work.path());
        assert!(!result);
    }

    #[test]
    fn has_prior_hermes_session_false_when_no_marker() {
        // A brand-new tempdir has no spawn marker → no session detected.
        let tmp = tempfile::tempdir().unwrap();
        assert!(!super::has_prior_hermes_session(tmp.path()));
    }

    mod hermes_session_lookup {
        use super::latest_hermes_session_id;

        fn make_db(path: &std::path::Path) -> rusqlite::Connection {
            let conn = rusqlite::Connection::open(path).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (
                    id TEXT PRIMARY KEY,
                    source TEXT NOT NULL,
                    started_at REAL NOT NULL
                );",
            )
            .unwrap();
            conn
        }

        fn insert(conn: &rusqlite::Connection, id: &str, source: &str, started_at: f64) {
            conn.execute(
                "INSERT INTO sessions (id, source, started_at) VALUES (?1, ?2, ?3)",
                rusqlite::params![id, source, started_at],
            )
            .unwrap();
        }

        #[test]
        fn missing_db_returns_none() {
            let tmp = tempfile::tempdir().unwrap();
            let bogus = tmp.path().join("nope.db");
            assert!(latest_hermes_session_id(&bogus, 1000.0).is_none());
        }

        #[test]
        fn empty_sessions_returns_none() {
            let tmp = tempfile::tempdir().unwrap();
            let db_path = tmp.path().join("state.db");
            let _ = make_db(&db_path);
            assert!(latest_hermes_session_id(&db_path, 1000.0).is_none());
        }

        #[test]
        fn session_before_spawn_ts_returns_none() {
            let tmp = tempfile::tempdir().unwrap();
            let db_path = tmp.path().join("state.db");
            let conn = make_db(&db_path);
            insert(&conn, "old", "cli", 100.0);
            // Spawn was way later; even with -2s buffer, this row is too old.
            assert!(latest_hermes_session_id(&db_path, 1000.0).is_none());
        }

        #[test]
        fn session_after_spawn_ts_returns_id() {
            let tmp = tempfile::tempdir().unwrap();
            let db_path = tmp.path().join("state.db");
            let conn = make_db(&db_path);
            insert(&conn, "new", "cli", 1500.0);
            assert_eq!(
                latest_hermes_session_id(&db_path, 1000.0).as_deref(),
                Some("new")
            );
        }

        #[test]
        fn buffer_absorbs_small_clock_skew() {
            // Session row created 1.5s before our marker — buffer covers it.
            let tmp = tempfile::tempdir().unwrap();
            let db_path = tmp.path().join("state.db");
            let conn = make_db(&db_path);
            insert(&conn, "racy", "cli", 998.5);
            assert_eq!(
                latest_hermes_session_id(&db_path, 1000.0).as_deref(),
                Some("racy")
            );
        }

        #[test]
        fn returns_most_recent_when_multiple_match() {
            let tmp = tempfile::tempdir().unwrap();
            let db_path = tmp.path().join("state.db");
            let conn = make_db(&db_path);
            insert(&conn, "first", "cli", 1100.0);
            insert(&conn, "second", "cli", 1200.0);
            insert(&conn, "third", "cli", 1150.0);
            assert_eq!(
                latest_hermes_session_id(&db_path, 1000.0).as_deref(),
                Some("second")
            );
        }

        #[test]
        fn source_irrelevant_to_lookup() {
            // No source filtering; any row in the time range counts.
            let tmp = tempfile::tempdir().unwrap();
            let db_path = tmp.path().join("state.db");
            let conn = make_db(&db_path);
            insert(&conn, "telegram-sess", "telegram", 1500.0);
            assert_eq!(
                latest_hermes_session_id(&db_path, 1000.0).as_deref(),
                Some("telegram-sess")
            );
        }

        #[test]
        fn concurrent_writer_does_not_block_read_in_wal_mode() {
            let tmp = tempfile::tempdir().unwrap();
            let db_path = tmp.path().join("state.db");
            let writer = make_db(&db_path);
            // Switch to WAL mode (matches Hermes's real-world configuration).
            writer.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
            insert(&writer, "committed", "cli", 1000.0);
            // Start an explicit transaction that writes but doesn't commit yet.
            writer.execute_batch("BEGIN IMMEDIATE; INSERT INTO sessions (id, source, started_at) VALUES ('uncommitted', 'cli', 2000.0);").unwrap();

            // Our reader should see the committed row (the WAL pages from earlier commits
            // are visible) but NOT the uncommitted one. spawn_ts=0 sweeps everything.
            let result = latest_hermes_session_id(&db_path, 0.0);
            assert_eq!(
                result.as_deref(),
                Some("committed"),
                "expected to see committed row, not uncommitted; got: {result:?}"
            );

            writer.execute_batch("ROLLBACK;").unwrap();
        }

        #[test]
        fn reader_sees_wal_committed_writes() {
            let tmp = tempfile::tempdir().unwrap();
            let db_path = tmp.path().join("state.db");
            let writer = make_db(&db_path);
            writer.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
            // First commit goes through normal checkpoint behavior.
            insert(&writer, "first", "cli", 1000.0);
            // Subsequent commits land in WAL before checkpoint.
            insert(&writer, "second", "cli", 2000.0);
            insert(&writer, "third", "cli", 3000.0);
            // Without a manual checkpoint, "second" and "third" are WAL-pending.
            // The reader must still see them all.
            let result = latest_hermes_session_id(&db_path, 0.0);
            assert_eq!(
                result.as_deref(),
                Some("third"),
                "expected newest WAL-committed row; got: {result:?}"
            );
        }
    }

    mod worktree_sessions_snapshot {
        use crate::test_support::EnvGuard;

        #[test]
        fn write_then_read_roundtrip() {
            let home = tempfile::tempdir().unwrap();
            let tmp = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(tmp.path().join(".git/info")).unwrap();
            // One Claude session already sits at this path.
            let abs = std::fs::canonicalize(tmp.path()).unwrap();
            let dir = home
                .path()
                .join(".claude/projects")
                .join(crate::activity::events::encode_cwd(&abs));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("pre-existing.jsonl"), "{}").unwrap();

            let mut env = EnvGuard::new();
            env.set("HOME", home.path());
            super::write_worktree_sessions(tmp.path()).unwrap();
            let snap =
                super::read_worktree_sessions(tmp.path()).expect("snapshot should be present");
            assert!(
                snap.has_claude("pre-existing.jsonl"),
                "snapshot should name the session that predates the worktree"
            );
        }

        #[test]
        fn an_empty_snapshot_is_not_a_missing_one() {
            // A clean path yields an empty file, which must still read as "a
            // snapshot was taken" — otherwise every worktree created on a
            // fresh path would fall back to the ungated behaviour.
            let home = tempfile::tempdir().unwrap();
            let tmp = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(tmp.path().join(".git/info")).unwrap();

            let mut env = EnvGuard::new();
            env.set("HOME", home.path());
            super::write_worktree_sessions(tmp.path()).unwrap();
            let snap = super::read_worktree_sessions(tmp.path())
                .expect("an empty snapshot is still a snapshot");
            assert!(!snap.has_claude("anything.jsonl"));
        }

        #[test]
        fn read_returns_none_when_absent() {
            let tmp = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(tmp.path().join(".git/info")).unwrap();
            assert!(super::read_worktree_sessions(tmp.path()).is_none());
        }

        #[test]
        fn unknown_lines_are_ignored() {
            // Forward compatibility: a snapshot written by a newer wsx that
            // knows an agent this build does not must not break parsing.
            let tmp = tempfile::tempdir().unwrap();
            let info = tmp.path().join(".git/info");
            std::fs::create_dir_all(&info).unwrap();
            std::fs::write(
                info.join("wsx-worktree-sessions"),
                "claude:a.jsonl\nsomethingelse:b\n\npi:c.jsonl\n",
            )
            .unwrap();
            let snap = super::read_worktree_sessions(tmp.path()).unwrap();
            assert!(snap.has_claude("a.jsonl"));
            assert!(snap.has_pi("c.jsonl"));
        }

        #[test]
        fn write_handles_worktree_style_git_file() {
            // Real wsx shape: `.git` is a FILE pointing at
            // `<repo>/.git/worktrees/<name>`. That is where the snapshot must
            // land, since `git worktree remove` deletes that directory and so
            // guarantees a recreated worktree starts unsnapshotted.
            let home = tempfile::tempdir().unwrap();
            let tmp = tempfile::tempdir().unwrap();
            let external = tempfile::tempdir().unwrap();
            let gitdir = external.path().join("worktrees/feature-x");
            std::fs::create_dir_all(&gitdir).unwrap();
            std::fs::write(
                tmp.path().join(".git"),
                format!("gitdir: {}\n", gitdir.display()),
            )
            .unwrap();

            let mut env = EnvGuard::new();
            env.set("HOME", home.path());
            super::write_worktree_sessions(tmp.path()).unwrap();
            let marker = gitdir.join("info/wsx-worktree-sessions");
            assert!(marker.exists(), "expected snapshot at {}", marker.display());
        }

        #[test]
        fn write_errors_when_the_gitdir_cannot_be_resolved() {
            // A snapshot is mandatory for a worktree wsx creates, so an
            // unwritable one must surface rather than silently leaving the
            // worktree ungated.
            let home = tempfile::tempdir().unwrap();
            let tmp = tempfile::tempdir().unwrap();
            let mut env = EnvGuard::new();
            env.set("HOME", home.path());
            assert!(
                super::write_worktree_sessions(tmp.path()).is_err(),
                "a worktree with no .git must not report a successful snapshot"
            );
        }
    }

    mod hermes_spawn_marker {
        #[test]
        fn write_then_read_roundtrip() {
            let tmp = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(tmp.path().join(".git/info")).unwrap();
            super::write_hermes_spawn_marker(tmp.path());
            let marker =
                super::read_hermes_spawn_marker(tmp.path()).expect("marker should be present");
            // Within 60s of now (sanity check).
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs_f64();
            assert!(
                (now - marker.start_ts).abs() < 60.0,
                "marker ts {} too far from now {now}",
                marker.start_ts
            );
            assert!(
                marker.session_id.is_none(),
                "fresh marker should have no session_id"
            );
        }

        #[test]
        fn read_returns_none_when_absent() {
            let tmp = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(tmp.path().join(".git/info")).unwrap();
            assert!(super::read_hermes_spawn_marker(tmp.path()).is_none());
        }

        #[test]
        fn read_returns_none_when_unparseable() {
            let tmp = tempfile::tempdir().unwrap();
            let info = tmp.path().join(".git/info");
            std::fs::create_dir_all(&info).unwrap();
            std::fs::write(info.join("wsx-hermes-spawn-at"), "not a float\n").unwrap();
            assert!(super::read_hermes_spawn_marker(tmp.path()).is_none());
        }

        #[test]
        fn write_handles_worktree_style_git_file() {
            // `.git` is a file pointing to an external gitdir (real wsx worktree shape).
            let tmp = tempfile::tempdir().unwrap();
            let external = tempfile::tempdir().unwrap();
            let gitdir = external.path().join("worktrees/feature-x");
            std::fs::create_dir_all(&gitdir).unwrap();
            std::fs::write(
                tmp.path().join(".git"),
                format!("gitdir: {}\n", gitdir.display()),
            )
            .unwrap();
            super::write_hermes_spawn_marker(tmp.path());
            let marker = gitdir.join("info/wsx-hermes-spawn-at");
            assert!(marker.exists(), "expected marker at {}", marker.display());
        }

        #[test]
        fn read_tolerates_old_format() {
            // Old single-line format (no trailing newline, no second line) must parse
            // correctly with session_id=None.
            let tmp = tempfile::tempdir().unwrap();
            let info = tmp.path().join(".git/info");
            std::fs::create_dir_all(&info).unwrap();
            std::fs::write(info.join("wsx-hermes-spawn-at"), "1780002798.96").unwrap();
            let marker = super::read_hermes_spawn_marker(tmp.path())
                .expect("old-format marker should parse");
            assert!(
                (marker.start_ts - 1780002798.96).abs() < 0.001,
                "start_ts mismatch: {}",
                marker.start_ts
            );
            assert!(
                marker.session_id.is_none(),
                "old format should yield session_id=None"
            );
        }

        #[test]
        fn cache_session_id_preserves_start_ts() {
            let tmp = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(tmp.path().join(".git/info")).unwrap();
            // Write a marker with a specific timestamp.
            std::fs::write(tmp.path().join(".git/info/wsx-hermes-spawn-at"), "1000.0\n").unwrap();
            // Cache a session id.
            super::cache_hermes_session_id_in_marker(tmp.path(), "abc");
            let marker = super::read_hermes_spawn_marker(tmp.path())
                .expect("marker should exist after cache");
            assert!(
                (marker.start_ts - 1000.0).abs() < 0.001,
                "start_ts should be preserved; got {}",
                marker.start_ts
            );
            assert_eq!(
                marker.session_id.as_deref(),
                Some("abc"),
                "session_id should be cached"
            );
        }

        #[test]
        fn cache_session_id_no_op_when_marker_absent() {
            // tempdir with .git/info set up but no marker file.
            let tmp = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(tmp.path().join(".git/info")).unwrap();
            // Call cache — must not create the marker file.
            super::cache_hermes_session_id_in_marker(tmp.path(), "abc");
            assert!(
                !tmp.path().join(".git/info/wsx-hermes-spawn-at").exists(),
                "cache should not create marker when none exists"
            );
        }
    }
}
