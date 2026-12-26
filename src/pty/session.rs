#![allow(clippy::collapsible_if, clippy::arc_with_non_send_sync)]

use crate::error::{Error, Result};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::mpsc;
use vt100::Parser;

// `AgentKind` now lives in its own leaf module; re-export it so the many
// `crate::pty::session::AgentKind` call sites across the codebase keep working.
pub use crate::pty::agent_kind::AgentKind;

// Prior-session detection + Hermes marker/sqlite plumbing now live in
// `session_detect`. Re-export the public surface so external callers
// (`crate::pty::session::has_prior_session_for`, …) and this file's spawn /
// command builders keep resolving the names unqualified.
#[cfg(test)]
pub use crate::pty::session_detect::pi_session_dir_for_test;
pub use crate::pty::session_detect::{
    CrumbEvidence, OmpCrumbSnapshot, agy_conversation_exists, claude_session_exists,
    codex_session_exists, newest_pi_session_id, omp_breadcrumb_session_file, omp_crumb_snapshot,
    omp_session_exists, omp_terminal_id, pi_session_exists, pi_session_id_is_valid,
};
pub(crate) use crate::pty::session_detect::{
    claude_session_dir, claude_session_file, codex_session_file, pi_session_file,
};
pub use crate::pty::session_detect::{
    has_prior_codex_session, has_prior_hermes_session, has_prior_pi_session, has_prior_session,
    has_prior_session_for, latest_hermes_session_id_default, write_worktree_sessions,
};

// Per-agent command construction now lives in `command`; the builders are
// called by `spawn_session` below.
pub use crate::pty::command::{
    build_agy_command, build_claude_command, build_codex_command, build_hermes_command,
    build_omp_command, build_pi_command,
};

// AGENTS.md / git-exclude / spawn-prep plumbing now lives in `workspace_prep`;
// `prepare_*_workspace` are called by `spawn_session` below.
pub(crate) use crate::pty::workspace_prep::{
    prepare_agy_workspace, prepare_codex_workspace, prepare_hermes_workspace,
};

/// True if `err`'s `Display` output looks like portable-pty's
/// "binary not found on PATH" error.
///
/// Why string-matching: portable-pty constructs these errors with
/// `anyhow::bail!` and plain strings; there is no `io::Error` in the
/// chain to detect via `io::ErrorKind::NotFound`. We match against
/// the three message patterns portable-pty 0.9.0 produces in
/// `src/cmdbuilder.rs::CommandBuilder::search_path`:
///
/// - `"because it does not exist"` — cwd-relative path missing
/// - `"doesn't exist on the filesystem"` — absolute path missing
/// - `"No viable candidates found in PATH"` — PATH search exhausted
///
/// A fourth path — `"Unable to resolve the PATH"`, fired when the
/// `PATH` env var is entirely missing — is INTENTIONALLY excluded:
/// that is a system misconfiguration, not a "binary not found"
/// situation, and should surface as `Error::Pty` so the user sees
/// the real cause.
///
/// If portable-pty is bumped past 0.9.0, re-verify these patterns.
/// The `spawn_session_returns_agent_binary_missing_for_unknown_path`
/// test guards the cwd-relative branch.
fn is_binary_not_found(err: &dyn std::fmt::Display) -> bool {
    let msg = err.to_string();
    msg.contains("because it does not exist")
        || msg.contains("doesn't exist on the filesystem")
        || msg.contains("No viable candidates found in PATH")
}

/// Resolve the binary name we will attempt to spawn for `agent`, honoring
/// the `WSX_<AGENT>_BIN` env-var seam used by tests.
fn resolved_binary(agent: AgentKind) -> String {
    let env_var = match agent {
        AgentKind::Claude => "WSX_CLAUDE_BIN",
        AgentKind::Pi => "WSX_PI_BIN",
        AgentKind::Hermes => "WSX_HERMES_BIN",
        AgentKind::Codex => "WSX_CODEX_BIN",
        AgentKind::Omp => "WSX_OMP_BIN",
        AgentKind::Agy => "WSX_AGY_BIN",
    };
    std::env::var(env_var).unwrap_or_else(|_| agent.default_binary().to_string())
}

/// The binary `agent` would be spawned with, if it can't be found: an
/// explicit path that isn't a file, or a bare name on no `PATH` entry.
/// `None` means a spawn can at least find it.
///
/// Lets a caller that can't spawn anything itself (`wsx agent send`) predict
/// the `Error::AgentBinaryMissing` the dashboard would hit, from the same
/// `WSX_<AGENT>_BIN` resolution the spawn uses.
pub fn missing_agent_binary(agent: AgentKind) -> Option<String> {
    locate_agent_binary(agent)
        .is_none()
        .then(|| resolved_binary(agent))
}

/// Best guess at the file a spawn of `agent` runs: the explicit path, or
/// the first `PATH` entry holding the bare name (executable bit unchecked).
/// Symlinks are not resolved.
pub fn locate_agent_binary(agent: AgentKind) -> Option<std::path::PathBuf> {
    let bin = resolved_binary(agent);
    let path = Path::new(&bin);
    if path.components().count() > 1 {
        return path.is_file().then(|| path.to_path_buf());
    }
    let dirs = std::env::var_os("PATH")?;
    std::env::split_paths(&dirs)
        .filter(|d| !d.as_os_str().is_empty())
        .map(|d| d.join(&bin))
        .find(|p| p.is_file())
}

#[derive(Default)]
pub struct PromptCapture {
    buffer: String,
    pub done: bool,
}

#[derive(Debug, Clone)]
pub enum SessionStatus {
    Running { pid: u32 },
    Exited { code: i32 },
}

/// One item on a session's write channel.
///
/// The channel is shared by every writer into the PTY — keystrokes from an
/// attached pane, resize sequences, injected peer mail — so a *shared* progress
/// signal can't tell one writer's bytes from another's. `Acked` carries a
/// one-shot the writer task fires only after this item's own `write_all`
/// succeeds, and drops (without firing) if the write fails or the task exits.
/// That makes the answer specific to the bytes the caller cares about.
pub enum WriteReq {
    Bytes(Vec<u8>),
    Acked(Vec<u8>, tokio::sync::oneshot::Sender<()>),
}

pub struct Session {
    pub parser: Arc<Mutex<Parser>>,
    pub writer: mpsc::Sender<WriteReq>,
    pub status: Arc<RwLock<SessionStatus>>,
    pub activity_ms: Arc<AtomicU64>,
    /// Which agent backs this session. Drives input quirks like how an
    /// injected message is submitted (see `submit_writes`).
    pub agent: AgentKind,
    /// Rows back from live tail. 0 = live. The render path calls
    /// `parser.set_scrollback(offset)` before reading `parser.screen()`,
    /// so vt100 clamps to whatever scrollback actually exists.
    pub scrollback_offset: std::sync::atomic::AtomicUsize,
    /// Whether this session's output currently reaches the screen.
    ///
    /// Backgrounded sessions keep running and keep parsing — detaching only
    /// flips the view — but nothing on the dashboard is derived from a parser
    /// (`pty::render::render_screen` has exactly one caller, in `ui::attached`).
    /// Without this gate a hidden agent's output would signal the render loop
    /// and drive full-rate redraws that cannot show any of it.
    ///
    /// Written by the render path each frame rather than by attach/detach
    /// handlers: "what did we just draw" is self-correcting, whereas mirroring
    /// every view transition is a bookkeeping problem that fails open.
    pub visible: Arc<std::sync::atomic::AtomicBool>,
    // Wrapped in Mutex so Session is Sync — required because App is held in
    // an Arc<tokio::sync::Mutex<App>> that gets passed to `tokio::spawn` for
    // the branch-drift poller.
    master: Mutex<Box<dyn MasterPty + Send>>,
    killer: Mutex<Box<dyn portable_pty::ChildKiller + Send + Sync>>,
    pub prompt: Arc<Mutex<PromptCapture>>,
    /// When this session's PTY was created.
    ///
    /// `send_text_when_settled` refuses to inject into a session younger than
    /// `SPAWN_SETTLE_MS`, which is the belt to `ready_for_input`'s braces. A
    /// screen predicate can only report what has been painted, and a cold agent
    /// can paint a composer and then take it away again: a real codex capture
    /// paints its composer at t=112ms and replaces it with the directory-trust
    /// dialog at t=346ms, and text injected into that gap is eaten by the
    /// dialog that arrives after it. The floor holds the whole draw-then-replace
    /// window shut, and it is the only cover hermes has at all.
    pub(crate) spawned_at: std::time::Instant,
    /// The slave device of this session's PTY (`/dev/pts/N`), when the
    /// platform reports one. This is the terminal the agent sees as its
    /// stdin, so it is also the key under which omp files its per-terminal
    /// session breadcrumb — see `app::session_harvest`. For a tmux-wrapped
    /// session it names the attach client's terminal, not the agent's pane;
    /// `agent_terminal` resolves the pane instead, so go through that.
    pub(crate) tty_name: Option<std::path::PathBuf>,
    /// For a direct omp session: what its terminal's breadcrumb looked like
    /// the instant the PTY was created, before omp could have written one.
    /// `None` when no crumb existed then (or for other kinds). A crumb that
    /// still matches this is a previous occupant's, however recent.
    pub(crate) crumb_baseline: Mutex<Option<OmpCrumbSnapshot>>,
    /// Wall-clock twin of `spawned_at`, for comparing against file mtimes
    /// (an `Instant` cannot be).
    pub(crate) spawned_at_system: std::time::SystemTime,
    /// For a tmux-wrapped session: the pane's terminal device and the tmux
    /// session's creation time, resolved lazily on first need and cached (a
    /// pane's tty never changes). `None` until resolved.
    pub(crate) pane_terminal: Mutex<Option<(std::path::PathBuf, std::time::SystemTime)>>,
    /// When set, this session's child is a tmux attach client and the agent
    /// lives in the tmux server under this session name. `kill()`/`Drop` kill
    /// only the client (agent survives — the shared-workspace persistence
    /// contract); `kill_backend()` also kills the server session.
    pub tmux_session: Option<String>,
    /// Writes `write_when_booted` is holding until the agent boots, in order.
    held_writes: tokio::sync::Mutex<std::collections::VecDeque<Vec<u8>>>,
    /// Test-only: treat this session as booted, for `cat` stand-ins that never
    /// draw a composer.
    #[cfg(test)]
    pub(crate) assume_booted: std::sync::atomic::AtomicBool,
}

impl Session {
    /// The terminal the agent in this session reads from, and when that
    /// terminal came into existence: for a direct child, this PTY's device
    /// and spawn time; for a tmux-wrapped session, the pane's device and the
    /// tmux session's creation time, resolved through tmux on first call and
    /// cached. `None` when neither can be determined.
    ///
    /// The distinction matters for anything keyed by terminal — omp's
    /// per-terminal breadcrumb, for one: under tmux, `tty_name` is only the
    /// attach client's terminal, which the agent never sees.
    pub(crate) fn agent_terminal(&self) -> Option<(std::path::PathBuf, std::time::SystemTime)> {
        match &self.tmux_session {
            None => self
                .tty_name
                .clone()
                .map(|tty| (tty, self.spawned_at_system)),
            Some(name) => {
                let mut cached = self.pane_terminal.lock().unwrap();
                if cached.is_none() {
                    *cached = crate::pty::tmux::pane_terminal(name);
                }
                cached.clone()
            }
        }
    }

    /// Whole seconds since this session last produced PTY output, or `None`
    /// when no output has been observed yet (`activity_ms == 0`). Callers that
    /// treat "idle-unknown" the same as "idle 0s" can `.unwrap_or(0)`; callers
    /// that must distinguish unknown from fresh output keep the `None`.
    pub fn idle_secs(&self) -> Option<u64> {
        let last = self.activity_ms.load(Ordering::Relaxed);
        if last == 0 {
            return None;
        }
        Some(crate::util::time::now_ms_u64().saturating_sub(last) / 1000)
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        // Floor both dimensions to >=1. A pane area can collapse to 0 on a tiny
        // terminal (ratatui's `Min(1)` yields 0 when chrome eats all the rows),
        // and `vt100::Grid::set_size` computes `size.rows - 1`, which underflows
        // and panics at 0. Guards both the background resize sweep and the
        // attached render path, which can hit the same case.
        let cols = cols.max(1);
        let rows = rows.max(1);
        self.master
            .lock()
            .unwrap()
            .resize(PtySize {
                cols,
                rows,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| Error::Pty(format!("resize: {e}")))?;
        self.parser.lock().unwrap().set_size(rows, cols);
        Ok(())
    }

    /// Send SIGKILL (or platform equivalent) to the child process.
    /// Idempotent; safe to call multiple times.
    pub fn kill(&self) {
        let _ = self.killer.lock().unwrap().kill();
    }

    /// Let a tmux-backed session go without touching its agent. Needed before
    /// the last drop: portable-pty types a newline and Ctrl-D as its writer
    /// drops, which a client still attached passes on to the agent.
    pub(crate) async fn detach_tmux_client(&self) {
        let Some(tty) = self.tmux_session.as_ref().and(self.tty_name.as_deref()) else {
            return;
        };
        crate::pty::tmux::detach_client(tty);
        for _ in 0..30 {
            if matches!(*self.status.read().unwrap(), SessionStatus::Exited { .. }) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    /// Kill the child (attach client) AND, for tmux-backed sessions, the tmux
    /// session holding the agent. Explicit user intent — "kill this agent".
    pub fn kill_backend(&self) {
        self.kill();
        if let Some(name) = &self.tmux_session {
            crate::pty::tmux::kill_session(name);
        }
    }

    pub fn scroll_up(&self, rows: usize) {
        use std::sync::atomic::Ordering;
        let cur = self.scrollback_offset.load(Ordering::Relaxed);
        self.scrollback_offset
            .store(cur.saturating_add(rows), Ordering::Relaxed);
    }

    pub fn scroll_down(&self, rows: usize) {
        use std::sync::atomic::Ordering;
        let cur = self.scrollback_offset.load(Ordering::Relaxed);
        self.scrollback_offset
            .store(cur.saturating_sub(rows), Ordering::Relaxed);
    }

    pub fn scroll_to_live(&self) {
        self.scrollback_offset
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// Insert `text` into the agent's composer unsubmitted (see
    /// `insert_writes`). Returns whether the write reached the PTY: `false`
    /// when the writer channel is closed (the agent has exited) or the
    /// acknowledgement times out, so callers can avoid recording a use that
    /// never landed.
    pub async fn insert_text(&self, text: &str) -> bool {
        self.scroll_to_live();
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        if self
            .writer
            .send(WriteReq::Acked(insert_writes(self.agent, text), ack_tx))
            .await
            .is_err()
        {
            return false;
        }
        await_ack(ack_rx, WRITE_ACK_TIMEOUT_MS).await
    }

    /// Write raw keystrokes (a digit, Esc, an arrow) to the agent's terminal
    /// right away: no readiness wait, no bracketed paste, no submitting CR.
    /// This is how a remote answers a menu or permission prompt, which is
    /// exactly when `wait_until_settled` would refuse (codex hides its cursor
    /// at a dialog). Returns whether the write reached the PTY.
    pub async fn send_keys(&self, bytes: &[u8]) -> bool {
        self.scroll_to_live();
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        if self
            .writer
            .send(WriteReq::Acked(bytes.to_vec(), ack_tx))
            .await
            .is_err()
        {
            return false;
        }
        await_ack(ack_rx, WRITE_ACK_TIMEOUT_MS).await
    }

    /// Encode a wheel event for the inner program when it has mouse reporting
    /// enabled. Returns `None` when mouse mode is off, in which case the caller
    /// should fall back to wsx's own scrollback. `col`/`row` are 1-based cell
    /// coordinates relative to the pane the cursor is over.
    pub fn wheel_report_bytes(&self, up: bool, col: u16, row: u16) -> Option<Vec<u8>> {
        let p = self.parser.lock().unwrap();
        let screen = p.screen();
        if matches!(screen.mouse_protocol_mode(), vt100::MouseProtocolMode::None) {
            return None;
        }
        // Wheel-up = button 64, wheel-down = 65 (press-only -> trailing `M`).
        let cb: u16 = if up { 64 } else { 65 };
        match screen.mouse_protocol_encoding() {
            vt100::MouseProtocolEncoding::Sgr => {
                Some(format!("\x1b[<{cb};{col};{row}M").into_bytes())
            }
            // Default + Utf8: fall back to the legacy X10 single-byte triplet.
            // Proper Utf8 mode would wrap coords as UTF-8 codepoints, but no
            // agent in practice requests Utf8 (they use SGR), so that complexity
            // isn't worth it. Clamp to 223 so `32 + coord` fits in a byte; a
            // cursor past column 223 on a Utf8-mode terminal yields a slightly
            // wrong position, which beats a malformed escape sequence.
            _ => {
                let c = col.min(223) as u8;
                let r = row.min(223) as u8;
                Some(vec![0x1b, b'[', b'M', 32 + cb as u8, 32 + c, 32 + r])
            }
        }
    }

    pub fn is_scrolled(&self) -> bool {
        self.scrollback_offset
            .load(std::sync::atomic::Ordering::Relaxed)
            > 0
    }

    pub fn capture_char(&self, c: char) {
        let mut p = self.prompt.lock().unwrap();
        if !p.done && p.buffer.chars().count() < 200 {
            p.buffer.push(c);
        }
    }

    pub fn capture_backspace(&self) {
        let mut p = self.prompt.lock().unwrap();
        if !p.done {
            p.buffer.pop();
        }
    }

    /// Take the captured prompt and mark capture as done. Returns None if
    /// already taken or buffer is empty/whitespace.
    pub fn take_first_prompt(&self) -> Option<String> {
        let mut p = self.prompt.lock().unwrap();
        if p.done {
            return None;
        }
        let text = std::mem::take(&mut p.buffer);
        if text.trim().is_empty() {
            None // don't latch — let next Enter try again
        } else {
            p.done = true;
            Some(text)
        }
    }

    /// Whether the agent has drawn a composer that will keep typed input and
    /// is past the spawn floor. False for a cold-spawned session still booting.
    pub fn accepts_input_now(&self) -> bool {
        #[cfg(test)]
        if self.assume_booted.load(Ordering::Relaxed) {
            return true;
        }
        let ready = {
            let parser = self.parser.lock().unwrap();
            ready_for_input(self.agent, parser.screen())
        };
        ready && self.spawned_at.elapsed() >= std::time::Duration::from_millis(SPAWN_SETTLE_MS)
    }

    /// The agent process (or tmux client) if it still runs. Unlike
    /// `has_exited` this doesn't wait for the reader thread to have noticed.
    pub(crate) fn live_pid(&self) -> Option<i32> {
        let SessionStatus::Running { pid } = *self.status.read().unwrap() else {
            return None;
        };
        // SAFETY: `info` is a plain struct for waitid to fill in. WNOWAIT
        // leaves the exit status to the reader thread's `wait`.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        let rc = unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, flags) };
        // An error means that it isn't, or no longer, a child of ours.
        (rc == 0 && info.si_signo == 0).then_some(pid as i32)
    }

    /// Wait for the agent to exit after `kill`, which only sends SIGHUP: one
    /// that ignores that for `grace` gets SIGKILL. Whether it is gone.
    pub(crate) async fn wait_killed(&self, grace: std::time::Duration) -> bool {
        let start = std::time::Instant::now();
        let mut forced = false;
        while let Some(pid) = self.live_pid() {
            if start.elapsed() >= grace {
                if forced {
                    return false;
                }
                // SAFETY: a child that wasn't reaped yet, so the pid is its.
                unsafe { libc::kill(pid, libc::SIGKILL) };
                forced = true;
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                continue;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        true
    }

    /// Whether the agent process has exited.
    pub fn has_exited(&self) -> bool {
        matches!(*self.status.read().unwrap(), SessionStatus::Exited { .. })
    }

    /// Wait until the agent has produced output, accepts input, and has been
    /// quiet for `quiet_ms`. False when `timeout_ms` elapses or the agent exits
    /// first.
    pub async fn wait_until_settled(&self, quiet_ms: u64, timeout_ms: u64) -> bool {
        let start = std::time::Instant::now();
        let timeout = std::time::Duration::from_millis(timeout_ms);
        loop {
            if start.elapsed() >= timeout || self.has_exited() {
                return false;
            }
            #[cfg(test)]
            if self.assume_booted.load(Ordering::Relaxed) {
                return true;
            }
            let last = self.activity_ms.load(Ordering::Relaxed);
            // A quiet window alone only means "no bytes moved recently", which
            // during a fresh agent boot is also true in the pauses *before* the
            // agent can accept input. `ready_for_input` adds the missing
            // "the composer exists" half of the condition, and the spawn floor
            // covers the case where the composer is there and about to be
            // replaced by a modal (see `Session::spawned_at`).
            if last > 0 && self.accepts_input_now() && now_ms().saturating_sub(last) >= quiet_ms {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// Write `bytes` now if the agent accepts input and nothing is held, else
    /// hold them (in order) until it does, so a write to a cold-spawned session
    /// isn't eaten by its startup screen clear. Also holds for a live agent
    /// whose composer is hidden (a modal). Returns before a held write lands;
    /// held writes are retried until the agent exits, then dropped.
    pub async fn write_when_booted(
        self: &Arc<Self>,
        bytes: Vec<u8>,
        quiet_ms: u64,
        timeout_ms: u64,
    ) {
        let mut held = self.held_writes.lock().await;
        if held.is_empty() && self.accepts_input_now() {
            let _ = self.writer.send(WriteReq::Bytes(bytes)).await;
            return;
        }
        held.push_back(bytes);
        if held.len() > 1 {
            return; // a drainer is already waiting
        }
        drop(held);
        let session = Arc::clone(self);
        tokio::spawn(async move {
            while !session.wait_until_settled(quiet_ms, timeout_ms).await {
                if session.has_exited() || session.writer.is_closed() {
                    tracing::warn!("write_when_booted: agent exited before it was ready");
                    session.held_writes.lock().await.clear();
                    return;
                }
                tracing::warn!("write_when_booted: agent still not ready; holding writes");
            }
            // Held across the sends so a later write can't overtake the queue.
            let mut held = session.held_writes.lock().await;
            while let Some(bytes) = held.pop_front() {
                let _ = session.writer.send(WriteReq::Bytes(bytes)).await;
            }
        });
    }

    /// Write `text` (with a trailing `\r`) to the PTY after the activity
    /// stream has been quiet for `quiet_ms` milliseconds following some
    /// output. If the overall window of `timeout_ms` elapses without ever
    /// seeing both output AND a quiet window, log a warning and return
    /// without writing.
    ///
    /// Used to gate the PM auto-summary message on claude having finished
    /// rendering its banner + input prompt.
    #[must_use = "a false return means nothing was written; the caller must not \
                  treat the message as delivered"]
    pub async fn send_text_when_settled(&self, text: &str, quiet_ms: u64, timeout_ms: u64) -> bool {
        if !self.wait_until_settled(quiet_ms, timeout_ms).await {
            tracing::warn!(
                text = %text,
                "send_text_when_settled: timed out waiting for PTY to settle"
            );
            return false;
        }
        // Inject the text and the submitting CR as two writes (see
        // `submit_writes` for the per-agent byte shapes). The CR is
        // a separate write so the agent's TUI sees it as a distinct
        // Enter rather than part of the typed/pasted text.
        //
        // A send only fails when the writer task has dropped the
        // receiver, which it does as soon as a PTY write errors —
        // i.e. the agent is gone. Report that as "not written" so
        // the message stays queued rather than being acked into a
        // dead terminal. A failed `body` also means the CR is
        // pointless, so give up on the pair together.
        let (body, enter) = submit_writes(self.agent, text);
        if self.writer.send(WriteReq::Bytes(body)).await.is_err() {
            tracing::warn!(
                text = %text,
                "send_text_when_settled: PTY writer is gone; not written"
            );
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        // Only the CR is acked. The channel is FIFO with a single
        // consumer that stops on the first write failure, so the CR
        // having been written proves the body ahead of it was too —
        // one one-shot per injection rather than two.
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        if self
            .writer
            .send(WriteReq::Acked(enter, ack_tx))
            .await
            .is_err()
        {
            tracing::warn!(
                text = %text,
                "send_text_when_settled: PTY writer died before the \
                 submitting CR; not written"
            );
            return false;
        }
        if !await_ack(ack_rx, WRITE_ACK_TIMEOUT_MS).await {
            tracing::warn!(
                text = %text,
                "send_text_when_settled: queued bytes never reached the \
                 terminal; not written"
            );
            return false;
        }
        true
    }
}

/// How long a freshly spawned session is held ineligible for injection, no
/// matter what its screen shows.
///
/// Sized off real cold-boot captures: codex hands its screen to the
/// directory-trust dialog at t=346ms, so anything under that leaves the
/// draw-then-replace window open, and pi has not started its TUI at all before
/// ~2.2s (its screen predicate, not this floor, is what covers pi). 1500ms
/// clears codex's window with room to spare while costing a cold delivery at
/// most a second and a half out of the 120s `DELIVERY_TIMEOUT_MS` budget.
const SPAWN_SETTLE_MS: u64 = 1_500;

/// How long an injection waits for the writer task to push its queued bytes
/// through `write_all`. Generous: the writer only stalls behind a blocked PTY,
/// and the alternative to waiting is a false claim of delivery.
const WRITE_ACK_TIMEOUT_MS: u64 = 5_000;

/// Wait for the writer task's acknowledgement that one specific write reached
/// the terminal.
///
/// Three outcomes, all decisive for THAT write: the ack arrives (`write_all`
/// succeeded), the sender is dropped (the write failed or the task exited), or
/// nothing happens before the timeout (a wedged writer, bytes still queued).
async fn await_ack(rx: tokio::sync::oneshot::Receiver<()>, timeout_ms: u64) -> bool {
    matches!(
        tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), rx).await,
        Ok(Ok(()))
    )
}

/// Whether `agent`'s TUI has drawn an input composer that will actually keep
/// what we type into it.
///
/// Every signal below was read off a real cold boot captured through
/// `vt100::Parser` (the `tests/fixtures/agent-boot` blobs are cuts of those
/// captures), not guessed from the agents' source.
///
/// - **Claude** sets terminal modes for ~400ms before switching to the
///   alternate screen and clearing it (`ESC[?1049h ESC[2J`). Text injected in
///   that window goes into a terminal with no composer and is wiped by the
///   clear — measured as a real, load-dependent message loss (roughly 1 in 3
///   injections on a loaded machine). The alternate screen being up is the
///   signal that the composer exists.
/// - **Codex** renders inline and never emits `ESC[?1049h`, so it needs its own
///   signal: see `codex_ready`.
/// - **Pi** also renders inline: see `pi_ready`.
/// - **omp** renders inline too, and spends its first ~557ms painting a
///   welcome splash into a screen with no composer at all. See `omp_ready`.
/// - **agy** spends its first ~650ms on an alternate-screen sign-in splash,
///   then paints its composer inline. See `agy_ready`.
/// - **Hermes** has no signal here, and that is a gap, not a decision — the
///   binary is not installed on the machine this was investigated on, so there
///   was no cold boot to read a marker off, and inventing one from guesswork is
///   worse than admitting the hole. Hermes therefore relies on the
///   `SPAWN_SETTLE_MS` floor in `send_text_when_settled` alone. Anyone with a
///   hermes install should capture a boot and give it a real predicate here.
pub(crate) fn ready_for_input(agent: AgentKind, screen: &vt100::Screen) -> bool {
    match agent {
        AgentKind::Claude => screen.alternate_screen(),
        AgentKind::Codex => codex_ready(screen),
        AgentKind::Pi => pi_ready(screen),
        AgentKind::Hermes => true,
        AgentKind::Agy => agy_ready(screen),
        AgentKind::Omp => omp_ready(screen),
    }
}

/// The glyph codex puts at the head of its composer row.
const CODEX_PROMPT: char = '\u{203a}'; // ›

/// Codex is ready when its composer row is drawn AND the cursor is visible.
///
/// Both halves are load-bearing, because codex draws the same `›` marker in
/// two very different places. Its composer row is `› Ask Codex to do anything`
/// (or `› <whatever is typed>`); its directory-trust dialog — the modal a cold
/// codex shows in a directory it has not been trusted in before — marks the
/// selected list row the same way, as `› 1. Yes, continue`. Keystrokes sent at
/// that dialog are discarded by the list widget and the submitting CR answers
/// the prompt, so the message is silently gone while every write and ack
/// succeeds.
///
/// The cursor separates the two: a focused text field shows it, the trust
/// dialog hides it (`ESC[?25l`). Measured on a real cold boot: the trust dialog
/// holds the screen with the cursor hidden for as long as nobody answers it,
/// and the quiet window that opens on top of it is 467ms — comfortably past
/// `DELIVERY_QUIET_MS`. In the composer state, by contrast, the cursor stays
/// visible throughout boot and through a whole streaming turn.
fn codex_ready(screen: &vt100::Screen) -> bool {
    if screen.hide_cursor() {
        return false;
    }
    let (rows, cols) = screen.size();
    (0..rows).any(|row| {
        screen
            .contents_between(row, 0, row, cols)
            .trim_start()
            .starts_with(CODEX_PROMPT)
    })
}

/// omp is ready when its composer frame is drawn and the cursor is visible.
///
/// Read off a real cold boot (`tests/fixtures/agent-boot/omp-*.bin`). omp
/// renders inline — it never emits `ESC[?1049h`, so Claude's alternate-screen
/// signal does not apply. Its boot goes: terminal setup into an empty screen,
/// then at t=557ms a welcome splash (logo, tips, recent sessions) painted with
/// the cursor *hidden* and nothing at all in the bottom half of the screen, and
/// only in the next read the composer — a two-row box pinned to the bottom,
/// `╭── <model · dir · branch · context> ──╮` over `╰─ <input> ─╯`, with the
/// cursor visible.
///
/// The signal is that adjacent frame pair in the bottom half, matched on
/// box-drawing corners rather than on any of omp's wording, so a copy change
/// cannot silently turn this into a race. The bottom-half restriction keeps a
/// box inside rendered markdown from counting, and requiring the pair to be
/// adjacent keeps the splash's own bottom border (`╰───┴───╯`, which is in the
/// bottom half once the splash scrolls up) from matching on its own.
///
/// The visible-cursor half is **defensive, not measured**: no omp modal was
/// captured, so unlike codex — whose trust dialog was caught red-handed marking
/// its selected row with the composer's own glyph — there is no observed dialog
/// this excludes. It is here because a focused text field shows the cursor and
/// a list widget generally does not, and the failure mode it guards against
/// (text acked into a modal that discards it) is silent. If someone captures an
/// omp dialog that draws a bottom-pinned frame with the cursor up, this
/// predicate needs revisiting.
fn omp_ready(screen: &vt100::Screen) -> bool {
    if screen.hide_cursor() {
        return false;
    }
    let (rows, cols) = screen.size();
    let min_width = usize::from(cols / 2).max(1);
    let framed = |row: u16, open: char, close: char| {
        let line = screen.contents_between(row, 0, row, cols);
        let t = line.trim();
        t.chars().count() >= min_width && t.starts_with(open) && t.ends_with(close)
    };
    (rows / 2..rows.saturating_sub(1))
        .any(|row| framed(row, '\u{256d}', '\u{256e}') && framed(row + 1, '\u{2570}', '\u{256f}'))
}

/// agy is ready when its composer is drawn inline with the cursor visible.
///
/// Read off a real cold boot (`tests/fixtures/agent-boot/agy-*.bin`, agy
/// 1.5.18). agy opens on the alternate screen with the cursor hidden for a
/// sign-in spinner (t=300–899ms), then leaves it (`ESC[?1049l`) and paints
/// its composer inline: an input row starting `>` between two full-width
/// `─` rules, the status line under them. Its directory-trust dialog is also
/// on the alternate screen with the cursor hidden, and marks its selected row
/// with the same `>`; the hidden cursor is what rejects both, even though the
/// spawn's `--settings` trust normally keeps that dialog away.
///
/// The alternate screen itself is deliberately not checked: a shared
/// workspace views agy through `tmux attach`, whose client holds the outer
/// alternate screen for the whole session, so the check would never pass.
///
/// Matched on the rule–input–rule shape around the cursor's row rather than
/// wording: agy paints the composer near the top of a tall terminal, and
/// anchoring on the cursor keeps rules inside rendered markdown from counting.
fn agy_ready(screen: &vt100::Screen) -> bool {
    if screen.hide_cursor() {
        return false;
    }
    let (rows, cols) = screen.size();
    let min_run = usize::from(cols / 2).max(1);
    let line = |row: u16| screen.contents_between(row, 0, row, cols);
    let rule = |row: u16| {
        let l = line(row);
        let t = l.trim();
        t.chars().count() >= min_run && t.chars().all(|c| c == '\u{2500}')
    };
    let (row, _) = screen.cursor_position();
    row >= 1
        && row + 1 < rows
        && rule(row - 1)
        && line(row).trim_start().starts_with('>')
        && rule(row + 1)
}

/// Pi is ready when the chrome around its composer is on screen.
///
/// Pi brackets its input row between two full-width horizontal rules and puts
/// its status line underneath, and it paints all of that in one burst when the
/// TUI takes over. Before that it is a plain inline program printing startup
/// lines (npm notices, the loaded-resources banner) into a terminal with no
/// composer at all — and on a real capture there is a **1626ms** quiet window
/// in that phase, over four times `DELIVERY_QUIET_MS`.
///
/// Matching the rules rather than any of pi's wording keeps this from turning
/// into a race against pi's copy. The bottom-half restriction is what keeps a
/// horizontal rule inside rendered markdown from counting.
fn pi_ready(screen: &vt100::Screen) -> bool {
    let (rows, cols) = screen.size();
    let min_run = usize::from(cols / 2).max(1);
    (rows / 2..rows)
        .filter(|&row| {
            let line = screen.contents_between(row, 0, row, cols);
            let rule = line.trim();
            rule.chars().count() >= min_run && rule.chars().all(|c| c == '\u{2500}')
        })
        .count()
        >= 2
}

#[cfg(test)]
impl Session {
    /// Build a `Session` for tests that only need a directly-chosen
    /// `status`, without spawning a child process or requiring a Tokio
    /// runtime (unlike `spawn_session`/`spawn_command_session`, which start a
    /// reader thread and a Tokio writer task). `master` gets a real OS pty
    /// pair — cheap, since nothing is spawned into it — and `killer` gets a
    /// no-op stand-in; neither is exercised by tests that construct a
    /// session this way, they only read `status`.
    fn fake(status: SessionStatus) -> Session {
        Self::fake_for(AgentKind::Claude, status)
    }

    /// `fake`, tagged with a specific agent kind.
    fn fake_for(agent: AgentKind, status: SessionStatus) -> Session {
        #[derive(Debug)]
        struct NoopKiller;
        impl portable_pty::ChildKiller for NoopKiller {
            fn kill(&mut self) -> std::io::Result<()> {
                Ok(())
            }
            fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
                Box::new(NoopKiller)
            }
        }

        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("openpty for fake test session");
        let (tx, _rx) = mpsc::channel::<WriteReq>(1);
        let tty_name = pair.master.tty_name();
        Session {
            spawned_at: std::time::Instant::now(),
            spawned_at_system: std::time::SystemTime::now(),
            pane_terminal: Mutex::new(None),
            crumb_baseline: Mutex::new(None),
            tty_name,
            parser: Arc::new(Mutex::new(Parser::new(24, 80, 1000))),
            writer: tx,
            status: Arc::new(RwLock::new(status)),
            activity_ms: Arc::new(AtomicU64::new(0)),
            agent,
            scrollback_offset: std::sync::atomic::AtomicUsize::new(0),
            visible: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            master: Mutex::new(pair.master),
            killer: Mutex::new(Box::new(NoopKiller)),
            prompt: Arc::new(Mutex::new(PromptCapture::default())),
            tmux_session: None,
            held_writes: Default::default(),
            assume_booted: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

/// Build the two writes used to inject `text` into an agent and submit it:
/// `(body, enter)`, sent as separate writes by `send_text_when_settled`.
///
/// Codex's input parser does paste-burst detection: a multi-byte chunk that
/// arrives in one `read()` is treated as a paste, and a trailing CR folded into
/// that same chunk becomes a literal newline in the composer rather than an
/// Enter — so the message lands as an unsubmitted multi-line draft. This bites
/// the first message to a freshly-spawned Codex (and any time the body and CR
/// writes coalesce under load), which is exactly the "sat there until I pressed
/// Enter myself" symptom. Wrapping the body in a bracketed paste
/// (`ESC[200~ … ESC[201~`) makes the paste boundary explicit in the byte
/// stream, so the following CR is an unambiguous Enter even when the two writes
/// arrive in a single read.
///
/// Claude needs the same wrapper for a different reason: size. The PTY hands
/// Claude Code a multi-KB body as several ~1 KB reads (macOS raw-queue chunks)
/// that all land in one event-loop tick, and its input layer classifies each
/// ≥800-char read as a paste of its own, keeping only the last one — the
/// message arrives as its final fragment with no banner. Measured against
/// Claude Code 2.1.273: a 3277-byte body written plain arrived as its last
/// 211 bytes, while the same body between paste markers arrived whole and
/// submitted on the following CR (a short one did too). Inside the markers
/// Claude Code's tokenizer accumulates everything into a single paste however
/// the kernel slices it — which is also the shape Claude Code's own PTY reply
/// path writes. Pi and Hermes submit fine on a plain `text` + CR, so they keep
/// the simpler form and are untouched. The whole-body guarantee is for text:
/// a body that itself contains a literal `ESC[201~` closes the paste early
/// (the markers are not escaped, here or in `insert_writes`), and the plain
/// form was never control-safe either. Live checks of this path live in
/// `docs/manual-tests/agent-send-long-body.md`.
///
/// agy takes the wrapper too, measured over a real PTY against agy 1.5.18: a
/// ~4 KB body between paste markers arrived whole and submitted on the CR,
/// while the same body written plain stalled the composer. agy renders a
/// paste inline as text, not as a placeholder.
///
/// omp is the one where the wrapper would actively hurt, and it was checked
/// rather than assumed. Its editor runs its own `BracketedPasteHandler` and
/// turns a payload it accepts as a paste into a `[Paste #N]` marker, so
/// wrapping a wsx message would replace the body with a placeholder. Measured
/// against a live omp v17.4.0 over a real PTY: a three-line body written plain,
/// then CR as a separate write, arrived intact and submitted — the agent
/// answered it.
pub(crate) fn submit_writes(agent: AgentKind, text: &str) -> (Vec<u8>, Vec<u8>) {
    let enter = b"\r".to_vec();
    match agent {
        AgentKind::Codex | AgentKind::Claude | AgentKind::Agy => {
            let mut body = Vec::with_capacity(text.len() + 12);
            body.extend_from_slice(b"\x1b[200~");
            body.extend_from_slice(text.as_bytes());
            body.extend_from_slice(b"\x1b[201~");
            (body, enter)
        }
        AgentKind::Pi | AgentKind::Hermes | AgentKind::Omp => (text.as_bytes().to_vec(), enter),
    }
}

/// The single write used to drop `text` into an agent's composer WITHOUT
/// submitting it (the prompt-tag insert). Wrapped in a bracketed paste for
/// every agent so embedded newlines stay newlines rather than reading as
/// Enter. omp renders an accepted paste as a `[Paste #N]` placeholder in its
/// editor, which should be acceptable here — the text still submits when
/// the user presses Enter — and is preferable to plain `\n`, which its
/// editor treats as submit. The live omp check is the manual test in
/// `docs/manual-tests/prompt-tags.md`; if it disagrees, this is the one
/// place to give omp a different shape.
pub(crate) fn insert_writes(_agent: AgentKind, text: &str) -> Vec<u8> {
    let mut body = Vec::with_capacity(text.len() + 12);
    body.extend_from_slice(b"\x1b[200~");
    body.extend_from_slice(text.as_bytes());
    body.extend_from_slice(b"\x1b[201~");
    body
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.killer.lock().unwrap().kill();
    }
}

/// Context the claude-mode auto-rename system prompt needs to address the
/// worktree by branch name. Passed into `build_claude_command` only when
/// the workspace name is still a generated slug.
#[derive(Debug, Clone)]
pub struct RenameContext {
    pub current_branch: String,
    pub branch_prefix: String, // empty if no prefix
    pub repo_name: String,     // wsx repo name (used by `wsx workspace rename <repo> ...`)
    pub current_slug: String,  // wsx workspace name (the stored slug, e.g., "patient-larkspur")
}

/// How to spawn the claude process for a workspace.
#[derive(Debug, Clone)]
pub enum SpawnMode {
    /// Brand-new session. Apply rename system prompt if context provided.
    /// `yolo` adds `--dangerously-skip-permissions`.
    Fresh {
        rename_ctx: Option<RenameContext>,
        custom_instructions: Option<String>,
        /// Process doctrine to inject ahead of rename/custom content.
        /// `build_spawn_info` populates this in production via
        /// `crate::agent::doctrine::resolve_effective_doctrine`. `None` means "inject
        /// no doctrine" — a real production state when the operator disables it
        /// (`process_doctrine` set to `off`/`none`/`disabled`), as well as the
        /// default in tests. It is never a placeholder to be filled in later.
        doctrine: Option<String>,
        additional_dirs: Vec<std::path::PathBuf>,
        yolo: bool,
        /// A harness session id minted by wsx for this instance, for harnesses
        /// that accept one up front (pi: `--session-id`). Lets a later respawn
        /// resume by the same id. Ignored by builders whose harness assigns
        /// its own ids (Claude, Codex: those are captured from hooks instead).
        pin_session_id: Option<String>,
    },
    /// Resume a prior session in this worktree. With `resume_session_id`
    /// set, resume exactly that harness session (Claude: `--resume <id>`);
    /// otherwise the harness's own "most recent in this cwd" (Claude:
    /// `--continue`). `yolo` adds `--dangerously-skip-permissions`.
    Continue {
        custom_instructions: Option<String>,
        doctrine: Option<String>,
        additional_dirs: Vec<std::path::PathBuf>,
        yolo: bool,
        /// The instance's own recorded session, when known and still on
        /// disk (`app::spawn::recorded_resume_id`): a session id for Claude,
        /// Codex and pi, a session file path for omp. Hermes has none and
        /// keeps its cwd-wide resume.
        resume_session_id: Option<String>,
    },
}

/// Resolve `<worktree>/.git` to the real gitdir, following a worktree-style
/// `.git` file if necessary. Returns None on missing or unparseable input.
///
/// Shared hub helper: `pty::session_detect` (Hermes spawn markers) and the
/// AGENTS.md / git-exclude plumbing below both resolve the gitdir through this.
pub(crate) fn resolve_gitdir(dot_git: &Path, worktree: &Path) -> Option<std::path::PathBuf> {
    let meta = std::fs::metadata(dot_git).ok()?;
    if meta.is_dir() {
        return Some(dot_git.to_path_buf());
    }
    if !meta.is_file() {
        return None;
    }
    let contents = std::fs::read_to_string(dot_git).ok()?;
    let line = contents.lines().next()?;
    let rest = line.strip_prefix("gitdir:")?.trim();
    let path = std::path::PathBuf::from(rest);
    if path.is_absolute() {
        Some(path)
    } else {
        Some(worktree.join(path))
    }
}

/// Identity of the workspace+instance a spawned agent belongs to, surfaced to
/// the child process as `WSX_WORKSPACE_ID` / `WSX_AGENT_INSTANCE_ID` so the
/// agent's `wsx agent send` can address peers and identify itself.
#[derive(Debug, Clone, Copy)]
pub struct SpawnIdentity {
    pub workspace_id: i64,
    pub instance_id: i64,
}

// Threading the tmux session name into the spawn path adds an eighth input
// past clippy's default; bundling these into a params struct would not improve
// clarity, matching the same allowance on `SessionManager::spawn`.
#[allow(clippy::too_many_arguments)]
pub fn spawn_session(
    cwd: &Path,
    cols: u16,
    rows: u16,
    mode: SpawnMode,
    remote: crate::agent::remote_control::RemoteOpts,
    agent: AgentKind,
    identity: Option<SpawnIdentity>,
    tmux: Option<&str>,
) -> Result<Session> {
    // portable-pty and `tmux new-session -c` both fall back to `$HOME` for a
    // cwd that is not a directory, which would start the agent outside any
    // worktree while its system prompt says it is in one. Refuse before
    // anything, including the hermes/codex preparation below, touches it.
    if !cwd.is_dir() {
        return Err(Error::WorktreeMissing(cwd.to_path_buf()));
    }
    let mut child_cmd = match agent {
        AgentKind::Claude => build_claude_command(cwd, &mode, remote),
        AgentKind::Pi => {
            let ext = crate::agent::pi_extension::ensure_extension_default();
            build_pi_command(cwd, &mode, remote, ext.as_deref())
        }
        AgentKind::Hermes => {
            prepare_hermes_workspace(cwd, &mode);
            build_hermes_command(cwd, &mode, remote)
        }
        AgentKind::Codex => {
            prepare_codex_workspace(cwd, &mode);
            build_codex_command(cwd, &mode, remote)
        }
        AgentKind::Omp => {
            let overlay = crate::agent::omp_config::ensure_overlay_default();
            build_omp_command(cwd, &mode, remote, overlay.as_deref())
        }
        AgentKind::Agy => {
            prepare_agy_workspace(cwd, &mode);
            build_agy_command(cwd, &mode, remote)
        }
    };
    if let Some(id) = identity {
        child_cmd.env("WSX_WORKSPACE_ID", id.workspace_id.to_string());
        child_cmd.env("WSX_AGENT_INSTANCE_ID", id.instance_id.to_string());
    }
    let reportable = resolved_binary(agent);
    spawn_command_session(child_cmd, cols, rows, agent, reportable, tmux)
}

/// Agent-agnostic spawn path: opens a PTY, optionally wraps the command in
/// tmux, spawns it, and wires up the parser / reader thread / writer task into
/// a [`Session`]. `spawn_session` builds a per-agent command and delegates
/// here; other callers (e.g. remote `ssh -t … tmux attach`) can pass an
/// arbitrary [`CommandBuilder`] directly.
///
/// `agent` is inert plumbing: it only tags the returned `Session`, driving
/// render/paste quirks via [`submit_writes`]. Remote sessions never paste
/// through `submit_writes`, so such callers pass a benign default
/// (`AgentKind::Claude`).
///
/// `reportable_binary` is the binary name surfaced in an
/// [`Error::AgentBinaryMissing`] when the spawn fails because the command is
/// not found. It is decoupled from `agent` on purpose: `spawn_session` passes
/// the resolved agent binary, while the remote attach passes `ssh` (the binary
/// it actually execs), so a missing *local* `ssh` isn't misreported as the
/// agent it would eventually reach.
pub fn spawn_command_session(
    child_cmd: CommandBuilder,
    cols: u16,
    rows: u16,
    agent: AgentKind,
    reportable_binary: String,
    tmux: Option<&str>,
) -> Result<Session> {
    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            cols,
            rows,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| Error::Pty(format!("openpty: {e}")))?;

    let child_cmd = match tmux {
        Some(name) => {
            if !crate::pty::tmux::is_available() {
                return Err(Error::AgentBinaryMissing(crate::pty::tmux::tmux_bin()));
            }
            crate::pty::tmux::spawn_window_size_fixup(name.to_string());
            crate::pty::tmux::wrap_in_tmux(&child_cmd, name)
                .map_err(|e| Error::Pty(format!("tmux env file: {e}")))?
        }
        None => child_cmd,
    };
    let mut child = pair.slave.spawn_command(child_cmd).map_err(|e| {
        if is_binary_not_found(&e) {
            Error::AgentBinaryMissing(reportable_binary)
        } else {
            Error::Pty(format!("spawn: {e}"))
        }
    })?;
    let spawned_at = std::time::Instant::now();
    let spawned_at_system = std::time::SystemTime::now();
    let tty_name = pair.master.tty_name();
    // Snapshot omp's breadcrumb for this device NOW, before the child has
    // run: anything still matching it later is a previous occupant's, and
    // anything different was written by this omp (see `app::session_harvest`).
    let crumb_baseline = match (agent, tmux, tty_name.as_deref()) {
        (AgentKind::Omp, None, Some(tty)) => {
            omp_terminal_id(tty).and_then(|id| omp_crumb_snapshot(&id))
        }
        _ => None,
    };
    drop(pair.slave);

    let killer = child.clone_killer();
    let pid = child.process_id().unwrap_or(0);
    let parser = Arc::new(Mutex::new(Parser::new(rows, cols, 1000)));
    let status = Arc::new(RwLock::new(SessionStatus::Running { pid }));
    let activity_ms = Arc::new(AtomicU64::new(0));

    let (tx, mut rx) = mpsc::channel::<WriteReq>(64);

    // Reader thread (blocking I/O on PTY master clone).
    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| Error::Pty(format!("clone reader: {e}")))?;
    let parser_r = parser.clone();
    let activity_r = activity_ms.clone();
    let status_r = status.clone();
    let visible = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let visible_r = visible.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    parser_r.lock().unwrap().process(&buf[..n]);
                    activity_r.store(now_ms(), Ordering::Relaxed);
                    // Tell the render loop the screen moved — but only if this
                    // session is actually on screen. A backgrounded agent keeps
                    // producing output that no frame can display, and signalling
                    // for it would hold the loop at full redraw rate showing
                    // nothing new. See `Session::visible` and `pty::wake`.
                    if visible_r.load(Ordering::Relaxed) {
                        crate::pty::wake::output_wake().notify();
                    }
                }
                Err(_) => break,
            }
        }
        // Wait for child exit so we can capture the exit code.
        if let Ok(exit) = child.wait() {
            let code = exit.exit_code() as i32;
            *status_r.write().unwrap() = SessionStatus::Exited { code };
        } else {
            *status_r.write().unwrap() = SessionStatus::Exited { code: -1 };
        }
    });

    // Writer task on tokio.
    let mut writer = pair
        .master
        .take_writer()
        .map_err(|e| Error::Pty(format!("take writer: {e}")))?;
    tokio::spawn(async move {
        while let Some(req) = rx.recv().await {
            let (bytes, ack) = match req {
                WriteReq::Bytes(b) => (b, None),
                WriteReq::Acked(b, tx) => (b, Some(tx)),
            };
            if writer.write_all(&bytes).is_err() {
                // `ack` drops here without firing, and so do the acks of every
                // item still queued behind us once `rx` drops — each waiter
                // learns its own bytes never made it.
                break;
            }
            let _ = writer.flush();
            if let Some(tx) = ack {
                let _ = tx.send(());
            }
        }
    });

    let prompt = Arc::new(Mutex::new(PromptCapture::default()));

    Ok(Session {
        spawned_at,
        spawned_at_system,
        pane_terminal: Mutex::new(None),
        crumb_baseline: Mutex::new(crumb_baseline),
        tty_name,
        parser,
        writer: tx,
        status,
        activity_ms,
        agent,
        scrollback_offset: std::sync::atomic::AtomicUsize::new(0),
        visible,
        master: Mutex::new(pair.master),
        killer: Mutex::new(killer),
        prompt,
        tmux_session: tmux.map(str::to_string),
        held_writes: Default::default(),
        #[cfg(test)]
        assume_booted: std::sync::atomic::AtomicBool::new(false),
    })
}

fn now_ms() -> u64 {
    crate::util::time::now_ms_u64()
}

pub struct SessionManager {
    sessions: HashMap<crate::data::store::AgentInstanceId, Arc<Session>>,
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionManager {
    pub fn new() -> Self {
        Self {
            sessions: HashMap::new(),
        }
    }

    // Spawning a session genuinely needs all these inputs; bundling them into a
    // params struct would not improve clarity here.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        &mut self,
        id: crate::data::store::AgentInstanceId,
        workspace_id: crate::data::store::WorkspaceId,
        cwd: &Path,
        cols: u16,
        rows: u16,
        mode: SpawnMode,
        remote: crate::agent::remote_control::RemoteOpts,
        agent: AgentKind,
        tmux: Option<&str>,
    ) -> Result<Arc<Session>> {
        if let Some(s) = self.sessions.get(&id) {
            if matches!(*s.status.read().unwrap(), SessionStatus::Running { .. }) {
                return Ok(s.clone());
            }
            // Otherwise fall through and respawn.
        }
        let identity = Some(SpawnIdentity {
            workspace_id: workspace_id.0,
            instance_id: id.0,
        });
        let session = Arc::new(spawn_session(
            cwd, cols, rows, mode, remote, agent, identity, tmux,
        )?);
        self.sessions.insert(id, session.clone());
        Ok(session)
    }

    /// Every live entry, in no particular order.
    pub fn iter(
        &self,
    ) -> impl Iterator<Item = (crate::data::store::AgentInstanceId, &Arc<Session>)> {
        self.sessions.iter().map(|(id, s)| (*id, s))
    }

    pub fn get(&self, id: crate::data::store::AgentInstanceId) -> Option<Arc<Session>> {
        self.sessions.get(&id).cloned()
    }

    /// Test-only: register a fake session under `id` with a directly-chosen
    /// `status`, bypassing the real spawn path entirely (no process, no
    /// Tokio runtime needed — see `Session::fake`). `sessions` is private,
    /// so tests that need to control an instance's `SessionStatus` (e.g.
    /// `App::strip_instances` exit filtering) have no other way to
    /// populate this map.
    #[cfg(test)]
    pub fn insert_fake_session(
        &mut self,
        id: crate::data::store::AgentInstanceId,
        status: SessionStatus,
    ) {
        self.sessions.insert(id, Arc::new(Session::fake(status)));
    }

    /// `insert_fake_session` for a specific agent kind.
    #[cfg(test)]
    pub fn insert_fake_session_for(
        &mut self,
        id: crate::data::store::AgentInstanceId,
        agent: AgentKind,
        status: SessionStatus,
    ) -> Arc<Session> {
        let s = Arc::new(Session::fake_for(agent, status));
        self.sessions.insert(id, s.clone());
        s
    }

    pub fn remove(&mut self, id: crate::data::store::AgentInstanceId) {
        if let Some(s) = self.sessions.remove(&id) {
            s.kill_backend();
        }
    }

    /// Drop the entry without touching its backend: a tmux session that
    /// outlived its exited client stays alive, so a respawn reattaches to it.
    pub fn forget(&mut self, id: crate::data::store::AgentInstanceId) {
        self.sessions.remove(&id);
    }

    /// Resize every backgrounded running session to `cols × rows` (the
    /// projected single-pane size). Sessions in `visible` are skipped: the
    /// attached render path already keeps those sized every frame, and resizing
    /// one would clip the frame the user is looking at. See
    /// `crate::app::resize_sync` for why this sweep exists.
    pub fn resize_backgrounded(
        &self,
        cols: u16,
        rows: u16,
        visible: &std::collections::HashSet<crate::data::store::AgentInstanceId>,
    ) {
        for (id, session) in &self.sessions {
            let running = matches!(
                *session.status.read().unwrap(),
                SessionStatus::Running { .. }
            );
            // Resize only running, non-visible sessions: the render path keeps
            // visible panes sized, and resizing one would clip the frame in view.
            if running && !visible.contains(id) {
                let _ = session.resize(cols, rows);
            }
        }
    }

    /// Mark exactly the sessions in `visible` as on-screen, and every other as
    /// backgrounded. Only visible sessions signal the render loop when they
    /// produce output — see [`Session::visible`].
    ///
    /// Driven from the render path each frame so it tracks whatever was
    /// actually drawn, rather than mirroring every view transition by hand.
    pub fn sync_visibility(
        &self,
        visible: &std::collections::HashSet<crate::data::store::AgentInstanceId>,
    ) {
        for (id, session) in &self.sessions {
            session
                .visible
                .store(visible.contains(id), Ordering::Relaxed);
        }
    }

    pub fn kill_all(&mut self) {
        for s in self.sessions.values() {
            s.kill();
        }
        self.sessions.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::EnvGuard;
    use std::path::PathBuf;
    use std::time::Duration;

    /// Serializes the tests that assert on the process-wide `output_wake`.
    /// A *visible* session in one test signals the same singleton another test
    /// is waiting on, which would let a negative assertion fail spuriously.
    /// Sessions default to backgrounded, so only these tests can interfere.
    static WAKE_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Kills a private tmux server on scope exit, so a mid-test panic (a failed
    /// assert) can't leak a running server inside the isolated `TMUX_TMPDIR`.
    /// Holds the tmpdir path directly and passes it explicitly, so it works
    /// regardless of `EnvGuard`'s env-restoration order. Best-effort:
    /// `kill-server` errors (e.g. no server ever started) are ignored.
    struct TmuxServerGuard {
        tmpdir: PathBuf,
    }

    impl Drop for TmuxServerGuard {
        fn drop(&mut self) {
            let _ = std::process::Command::new(crate::pty::tmux::tmux_bin())
                .env("TMUX_TMPDIR", &self.tmpdir)
                .env_remove("TMUX")
                .env_remove("TMUX_PANE")
                .args(["kill-server"])
                .output();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn spawn_command_session_runs_arbitrary_command_through_pty() {
        let mut cmd = portable_pty::CommandBuilder::new("/bin/sh");
        cmd.args(["-c", "printf remote-hello; sleep 5"]);
        cmd.cwd("/tmp");
        let session =
            spawn_command_session(cmd, 80, 24, AgentKind::Claude, "claude".to_string(), None)
                .unwrap();
        let mut seen = false;
        for _ in 0..50 {
            if session
                .parser
                .lock()
                .unwrap()
                .screen()
                .contents()
                .contains("remote-hello")
            {
                seen = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        session.kill();
        assert!(seen, "PTY must deliver the command's output");
        assert!(session.tmux_session.is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn spawn_and_echo() {
        // Substitute the agent binary with a wrapper that ignores args and cats
        // stdin. Codex Fresh now injects `-c notify=...` for status reporting,
        // which bare `cat` would reject, so we can't use `cat_path()` directly.
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", crate::test_support::cat_ignore_args_path());
        let cwd = PathBuf::from(".");
        let s = spawn_session(
            &cwd,
            80,
            24,
            SpawnMode::Fresh {
                rename_ctx: None,
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                pin_session_id: None,
            },
            crate::agent::remote_control::RemoteOpts::disabled(),
            AgentKind::Codex,
            None,
            None,
        )
        .unwrap();
        s.writer
            .send(WriteReq::Bytes(b"hello\n".to_vec()))
            .await
            .unwrap();
        // Give cat a moment to echo and the reader to process.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let screen = s.parser.lock().unwrap().screen().contents();
        assert!(screen.contains("hello"), "screen contents: {screen:?}");
    }

    /// A large bracketed paste must reach the child byte-for-byte in one
    /// piece. This guards the wsx -> PTY hop specifically: `write_all` loops
    /// over partial writes and the pty applies backpressure rather than
    /// dropping, so neither marker can be lost to a short write. If this ever
    /// regresses, an agent sees the pasted newlines as Enter and submits a
    /// partial prompt.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn large_bracketed_paste_reaches_child_intact() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("probe.bin");
        // `stty raw -echo` so the tty line discipline doesn't mangle the
        // payload (canonical mode would apply MAX_CANON limits and erase
        // processing). `cat` then dumps stdin verbatim to the file.
        //
        // The destination travels in the environment rather than interpolated
        // into the script, so a $TMPDIR containing spaces or shell
        // metacharacters can't redirect the output somewhere else and fail the
        // test for a reason that has nothing to do with paste handling.
        let mut cmd = CommandBuilder::new("sh");
        cmd.arg("-c");
        cmd.arg("stty raw -echo; cat > \"$WSX_PROBE_OUT\"");
        cmd.env("WSX_PROBE_OUT", &out);
        cmd.cwd(std::env::current_dir().unwrap());
        let s =
            spawn_command_session(cmd, 80, 24, AgentKind::Claude, "sh".to_string(), None).unwrap();
        // Let `stty raw` finish before writing, otherwise we race the shell.
        tokio::time::sleep(Duration::from_millis(500)).await;

        let para = "x".repeat(200);
        let content = (0..40)
            .map(|i| format!("paragraph {i} {para}"))
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut payload = Vec::new();
        payload.extend_from_slice(b"\x1b[200~");
        payload.extend_from_slice(content.as_bytes());
        payload.extend_from_slice(b"\x1b[201~");
        let expected = payload.clone();
        // One send: the whole payload goes to the writer task as a single Vec.
        s.writer.send(WriteReq::Bytes(payload)).await.unwrap();

        // Poll until the file stops growing.
        let mut last = 0usize;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let n = std::fs::metadata(&out)
                .map(|m| m.len() as usize)
                .unwrap_or(0);
            if n == expected.len() || (n > 0 && n == last) {
                break;
            }
            last = n;
        }
        let got = std::fs::read(&out).unwrap_or_default();
        assert!(
            got.windows(6).any(|w| w == b"\x1b[200~"),
            "start marker missing from what the child received"
        );
        assert!(
            got.windows(6).any(|w| w == b"\x1b[201~"),
            "end marker missing from what the child received"
        );
        assert_eq!(
            got.len(),
            expected.len(),
            "child did not receive the whole payload"
        );
        assert_eq!(got, expected, "payload corrupted in transit");
    }

    /// Spawn a `cat` stand-in that boots like Claude, recording its input.
    fn spawn_probe_session(out: &std::path::Path) -> Arc<Session> {
        let mut cmd = CommandBuilder::new("sh");
        cmd.arg("-c");
        cmd.arg("stty raw -echo; printf '\\033[?1049h'; cat > \"$WSX_PROBE_OUT\"");
        cmd.env("WSX_PROBE_OUT", out);
        cmd.cwd(std::env::current_dir().unwrap());
        Arc::new(
            spawn_command_session(cmd, 80, 24, AgentKind::Claude, "claude".to_string(), None)
                .unwrap(),
        )
    }

    async fn await_probe(out: &std::path::Path, want: &[u8], secs: u64) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
        loop {
            let got = std::fs::read(out).unwrap_or_default();
            if got == want {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "got {got:?}, want {want:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// A write made once the agent is ready must not overtake one still held
    /// for its boot.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn write_when_booted_keeps_fifo_across_the_boot_edge() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("probe.bin");
        let s = spawn_probe_session(&out);
        // A quiet window longer than the spawn floor keeps the first write
        // held after the agent starts accepting input.
        s.write_when_booted(b"first".to_vec(), 3_000, 6_000).await;
        while !s.accepts_input_now() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        s.write_when_booted(b"second".to_vec(), 3_000, 6_000).await;
        await_probe(&out, b"firstsecond", 8).await;
        s.kill();
    }

    /// A held write outlives a wait round that times out while the agent is
    /// still alive.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn write_when_booted_survives_a_timed_out_wait_round() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("probe.bin");
        let s = spawn_probe_session(&out);
        // Each round ends well inside the spawn floor.
        s.write_when_booted(b"late".to_vec(), 100, 200).await;
        await_probe(&out, b"late", 5).await;
        s.kill();
    }

    /// An agent that exits before it is ready must release its held writes and
    /// the session, rather than keep a drainer polling it forever.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn write_when_booted_releases_an_agent_that_exits_unready() {
        let mut cmd = CommandBuilder::new("sh");
        cmd.arg("-c");
        cmd.arg("exit 3");
        cmd.cwd(std::env::current_dir().unwrap());
        let s = Arc::new(
            spawn_command_session(cmd, 80, 24, AgentKind::Claude, "claude".to_string(), None)
                .unwrap(),
        );
        // A wait round far longer than the test, so only exit detection ends it.
        s.write_when_booted(b"orphan".to_vec(), 100, 60_000).await;
        let weak = Arc::downgrade(&s);
        drop(s);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while weak.upgrade().is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "drainer still holds a session whose agent exited"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// A dashboard write to a cold-spawned agent must wait for it to boot:
    /// Claude clears its screen on startup and eats anything typed earlier.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn write_when_booted_holds_bytes_until_a_cold_agent_is_ready() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("probe.bin");
        let mut cmd = CommandBuilder::new("sh");
        cmd.arg("-c");
        cmd.arg("stty raw -echo; printf '\\033[?1049h'; cat > \"$WSX_PROBE_OUT\"");
        cmd.env("WSX_PROBE_OUT", &out);
        cmd.cwd(std::env::current_dir().unwrap());
        let s = Arc::new(
            spawn_command_session(cmd, 80, 24, AgentKind::Claude, "claude".to_string(), None)
                .unwrap(),
        );
        assert!(!s.accepts_input_now(), "a fresh spawn is inside the floor");

        s.write_when_booted(b"hello\r".to_vec(), 200, 6_000).await;
        tokio::time::sleep(std::time::Duration::from_millis(SPAWN_SETTLE_MS / 2)).await;
        let early = std::fs::read(&out).unwrap_or_default();
        assert!(early.is_empty(), "written while booting: {early:?}");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let got = std::fs::read(&out).unwrap_or_default();
            if got == b"hello\r" {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "never written: {got:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(s.accepts_input_now());
        s.kill();
    }

    /// The regression behind "a long `wsx agent send` arrives as its tail with
    /// no banner": a ~3.5 KB multi-paragraph delivery to Claude must reach the
    /// child as ONE bracketed paste — banner first, body byte-for-byte — and
    /// then a separate CR. This drives the real delivery entry point
    /// (`send_text_when_settled`, not the writer directly) so the agent byte
    /// shape chosen by `submit_writes` is what is under test.
    ///
    /// Measured against Claude Code 2.1.273 over a real macOS PTY: the same
    /// body written plain arrived as its last 211 bytes (3277 − 3 × 1022 —
    /// three full raw-queue reads lost), while the bracketed form arrived
    /// whole and submitted.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn long_claude_delivery_arrives_whole_banner_first() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("probe.bin");
        // `cat` stands in for the agent: raw mode so the line discipline
        // passes bytes through, and the alternate-screen switch so
        // `ready_for_input` sees what it looks for on a booted Claude.
        let mut cmd = CommandBuilder::new("sh");
        cmd.arg("-c");
        cmd.arg("stty raw -echo; printf '\\033[?1049h'; cat > \"$WSX_PROBE_OUT\"");
        cmd.env("WSX_PROBE_OUT", &out);
        cmd.cwd(std::env::current_dir().unwrap());
        let s = spawn_command_session(cmd, 80, 24, AgentKind::Claude, "claude".to_string(), None)
            .unwrap();

        let para = "lorem ipsum ".repeat(20);
        let body = (0..14)
            .map(|i| format!("paragraph {i}: {para}"))
            .collect::<Vec<_>>()
            .join("\n\n");
        let banner = crate::app::messaging::delivery_banner(1, Some("codex"), &body);
        assert!(banner.len() > 3_000, "body must span several PTY reads");

        assert!(
            s.send_text_when_settled(&banner, 200, 6_000).await,
            "a ready, settled PTY must report the write"
        );

        let mut expected = Vec::new();
        expected.extend_from_slice(b"\x1b[200~");
        expected.extend_from_slice(banner.as_bytes());
        expected.extend_from_slice(b"\x1b[201~\r");
        // Poll until the whole payload is on disk or the deadline passes.
        // Not "until the file stops growing": the CR ack proves the bytes
        // reached the PTY, not that cat has written them out, and a 100 ms
        // scheduling pause mid-file would otherwise read as a short payload.
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let n = std::fs::metadata(&out)
                .map(|m| m.len() as usize)
                .unwrap_or(0);
            if n >= expected.len() {
                break;
            }
        }
        let got = std::fs::read(&out).unwrap_or_default();
        assert!(
            got.starts_with(
                b"\x1b[200~[message #1 from codex; reply with: wsx agent reply 1 <message>]\n"
            ),
            "delivery must open a bracketed paste with the banner: {:?}",
            String::from_utf8_lossy(&got[..got.len().min(40)])
        );
        assert_eq!(
            got, expected,
            "child did not receive the whole banner + body"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resize_to_zero_rows_is_floored_and_does_not_panic() {
        // A terminal short enough that the projected pane height collapses to 0
        // (≤3 rows) must not crash the vt100 parser: `Grid::set_size` computes
        // `size.rows - 1`, which underflows and panics in debug at rows=0.
        // `Session::resize` floors both dimensions to >=1 to guard this — for
        // both the background sweep and the pre-existing attached render path.
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", crate::test_support::cat_ignore_args_path());
        let cwd = PathBuf::from(".");
        let s = spawn_session(
            &cwd,
            80,
            24,
            SpawnMode::Fresh {
                rename_ctx: None,
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                pin_session_id: None,
            },
            crate::agent::remote_control::RemoteOpts::disabled(),
            AgentKind::Codex,
            None,
            None,
        )
        .unwrap();
        s.resize(80, 0).unwrap();
        let (rows, cols) = s.parser.lock().unwrap().screen().size();
        assert_eq!((rows, cols), (1, 80), "rows floored to 1, cols preserved");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resize_backgrounded_resizes_hidden_sessions_and_skips_visible() {
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", crate::test_support::cat_ignore_args_path());
        let cwd = PathBuf::from(".");
        let fresh = || SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        };
        let mut sm = SessionManager::new();
        let hidden = sm
            .spawn(
                crate::data::store::AgentInstanceId(1),
                crate::data::store::WorkspaceId(1),
                &cwd,
                80,
                24,
                fresh(),
                crate::agent::remote_control::RemoteOpts::disabled(),
                AgentKind::Codex,
                None,
            )
            .unwrap();
        let visible_session = sm
            .spawn(
                crate::data::store::AgentInstanceId(2),
                crate::data::store::WorkspaceId(2),
                &cwd,
                80,
                24,
                fresh(),
                crate::agent::remote_control::RemoteOpts::disabled(),
                AgentKind::Codex,
                None,
            )
            .unwrap();

        let visible: std::collections::HashSet<crate::data::store::AgentInstanceId> =
            [crate::data::store::AgentInstanceId(2)]
                .into_iter()
                .collect();
        sm.resize_backgrounded(100, 40, &visible);

        assert_eq!(
            hidden.parser.lock().unwrap().screen().size(),
            (40, 100),
            "hidden running session resized to the projected size"
        );
        assert_eq!(
            visible_session.parser.lock().unwrap().screen().size(),
            (24, 80),
            "visible session left untouched — the render path owns it"
        );
    }

    // Validates the contract under test (portable-pty rejects a missing
    // binary at spawn time) directly, without driving the env-var seam.
    // Env-var-driven tests in this file use `EnvGuard` from
    // `test_support` to serialize against sibling tests across the crate
    // that mutate the same process-global vars; see
    // `spawn_session_returns_agent_binary_missing_for_unknown_path` for an
    // example.
    #[test]
    fn missing_binary_returns_pty_error() {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                cols: 80,
                rows: 24,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("openpty");
        let cmd = CommandBuilder::new("/no/such/binary/wsx-test");
        let result = pair.slave.spawn_command(cmd);
        assert!(
            result.is_err(),
            "spawn_command must error when the binary doesn't exist"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn kill_all_terminates_child() {
        // Use AgentKind::Codex with an arg-ignoring wrapper that execs cat,
        // because Codex Fresh/Continue now injects `-c notify=...` for status
        // reporting which bare `cat` would reject. The wrapper preserves the
        // behavior we rely on: cat stays alive reading stdin so we can verify
        // kill_all actually terminates it.
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", crate::test_support::cat_ignore_args_path());
        let cwd = std::path::PathBuf::from(".");
        let mut mgr = SessionManager::new();
        let id = crate::data::store::AgentInstanceId(1);
        let ws_id = crate::data::store::WorkspaceId(1);
        let session = mgr
            .spawn(
                id,
                ws_id,
                &cwd,
                80,
                24,
                SpawnMode::Fresh {
                    rename_ctx: None,
                    custom_instructions: None,
                    doctrine: None,
                    additional_dirs: vec![],
                    yolo: false,
                    pin_session_id: None,
                },
                crate::agent::remote_control::RemoteOpts::disabled(),
                AgentKind::Codex,
                None,
            )
            .unwrap();
        // cat reads stdin forever — the spawn stays alive so we can verify
        // kill_all actually terminates it.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(matches!(
            *session.status.read().unwrap(),
            SessionStatus::Running { .. }
        ));
        mgr.kill_all();
        // Give the reader thread time to observe the kill and update status.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            matches!(
                *session.status.read().unwrap(),
                SessionStatus::Exited { .. }
            ),
            "expected Exited after kill_all, got {:?}",
            *session.status.read().unwrap()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn empty_enter_does_not_latch_prompt_capture() {
        // Codex stub: use an arg-ignoring wrapper that execs cat, because
        // Codex Fresh/Continue now injects `-c notify=...` for status reporting
        // which bare `cat` would reject. The wrapper starts cat cleanly.
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", crate::test_support::cat_ignore_args_path());
        let cwd = std::path::PathBuf::from(".");
        let session = spawn_session(
            &cwd,
            80,
            24,
            SpawnMode::Fresh {
                rename_ctx: None,
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                pin_session_id: None,
            },
            crate::agent::remote_control::RemoteOpts::disabled(),
            AgentKind::Codex,
            None,
            None,
        )
        .unwrap();

        // First "Enter" before typing — must NOT latch.
        assert!(session.take_first_prompt().is_none());

        // Now type and submit — must capture and return.
        for c in "hello!".chars() {
            session.capture_char(c);
        }
        assert_eq!(session.take_first_prompt().as_deref(), Some("hello!"));

        // After a successful take, further calls latch correctly.
        session.capture_char('x');
        assert!(session.take_first_prompt().is_none());
    }

    #[test]
    fn submit_writes_wraps_codex_in_bracketed_paste() {
        // Codex folds a coalesced "<text>\r" into its composer (paste-burst
        // detection), so the body must be wrapped in a bracketed paste and the
        // CR kept as a separate, unambiguous Enter.
        let (body, enter) = submit_writes(AgentKind::Codex, "[message from claude]\nreview pls");
        assert_eq!(
            body,
            b"\x1b[200~[message from claude]\nreview pls\x1b[201~".to_vec()
        );
        assert_eq!(enter, b"\r".to_vec());
    }

    #[test]
    fn submit_writes_wraps_claude_in_bracketed_paste() {
        // A plain multi-KB body reaches Claude Code as several ~1 KB PTY
        // reads, and its composer keeps only the last of a same-tick burst of
        // paste-sized reads (see `submit_writes`). The markers make the whole
        // body one paste however the kernel slices it.
        let (body, enter) = submit_writes(AgentKind::Claude, "[message from codex]\nreview pls");
        assert_eq!(
            body,
            b"\x1b[200~[message from codex]\nreview pls\x1b[201~".to_vec()
        );
        assert_eq!(enter, b"\r".to_vec());
    }

    #[test]
    fn submit_writes_wraps_agy_in_bracketed_paste() {
        // Measured: a ~4 KB plain body stalled agy's composer; pasted it
        // arrived whole and submitted on the separate CR.
        let (body, enter) = submit_writes(AgentKind::Agy, "hello\nworld");
        assert_eq!(body, b"\x1b[200~hello\nworld\x1b[201~".to_vec());
        assert_eq!(enter, b"\r".to_vec());
    }

    #[test]
    fn submit_writes_keeps_other_agents_plain() {
        // Pi/Hermes/omp submit on a plain text + CR; no bracketed paste so
        // their proven-working behavior is untouched. omp additionally must
        // NOT be wrapped: its editor would render the payload as `[Paste #N]`.
        for agent in [AgentKind::Pi, AgentKind::Hermes, AgentKind::Omp] {
            let (body, enter) = submit_writes(agent, "hello\nworld");
            assert_eq!(body, b"hello\nworld".to_vec(), "agent {agent:?}");
            assert_eq!(enter, b"\r".to_vec(), "agent {agent:?}");
        }
    }

    #[test]
    fn insert_writes_wraps_every_agent_in_a_bracketed_paste_without_a_cr() {
        // An insert must land in the composer unsubmitted with its newlines
        // intact. Bracketed paste is how every harness distinguishes a
        // pasted newline from Enter, so the wrapper is unconditional here
        // (unlike `submit_writes`, which needs the CR to read as Enter).
        for agent in AgentKind::ALL {
            let bytes = insert_writes(agent, "<t>\nbody\n</t>");
            assert_eq!(
                bytes,
                b"\x1b[200~<t>\nbody\n</t>\x1b[201~".to_vec(),
                "{agent:?}"
            );
            assert!(!bytes.ends_with(b"\r"));
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn insert_text_reports_failure_when_the_writer_is_gone() {
        // `Session::fake` drops its receiver, which is the same closed-channel
        // state as an exited agent; a lost insert must not read as delivered
        // (the caller bumps the use count only on `true`).
        let s = Session::fake(SessionStatus::Running { pid: 1 });
        assert!(!s.insert_text("<t>\nx\n</t>").await);
    }

    /// A cut of a real cold boot, captured off a PTY and replayed here through
    /// the same parser the delivery path reads. See `tests/fixtures/agent-boot`.
    macro_rules! boot_fixture {
        ($name:literal) => {
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/agent-boot/",
                $name
            ))
        };
    }

    #[test]
    fn claude_is_not_ready_mid_boot_and_is_ready_once_its_composer_paints() {
        // Real capture: 490ms of terminal setup, then the alternate screen.
        let mut p = Parser::new(24, 80, 1000);
        p.process(boot_fixture!("claude-preboot.bin"));
        assert!(
            !ready_for_input(AgentKind::Claude, p.screen()),
            "pre-alt-screen claude must not be considered ready"
        );
        p.process(boot_fixture!("claude-composer.bin"));
        assert!(
            ready_for_input(AgentKind::Claude, p.screen()),
            "claude is ready once the alternate screen is up"
        );
    }

    #[test]
    fn codex_is_not_ready_mid_boot_and_is_ready_once_its_composer_paints() {
        // Real capture: codex emits terminal setup and nothing else until it
        // paints its whole frame, composer row included, at t=112ms.
        let mut p = Parser::new(24, 80, 1000);
        p.process(boot_fixture!("codex-preboot.bin"));
        assert!(
            !ready_for_input(AgentKind::Codex, p.screen()),
            "codex with nothing painted yet must not be considered ready"
        );
        p.process(boot_fixture!("codex-composer.bin"));
        assert!(
            ready_for_input(AgentKind::Codex, p.screen()),
            "codex is ready once its composer row is drawn"
        );
    }

    #[test]
    fn codex_is_not_ready_while_its_directory_trust_dialog_holds_the_screen() {
        // The regression. Real capture of a cold codex in a directory it has
        // not been trusted in: it paints a composer, then replaces it with the
        // trust dialog and sits there. The old unconditional `true` called that
        // ready, so a message injected into the 467ms quiet window on top of it
        // was eaten by the list widget while wsx marked the row delivered.
        let mut p = Parser::new(24, 80, 1000);
        p.process(boot_fixture!("codex-trust-dialog.bin"));
        let screen = p.screen().contents();
        assert!(
            screen.contains("Do you trust the contents of this directory?"),
            "fixture should end on the trust dialog: {screen:?}"
        );
        assert!(
            screen.contains("\u{203a} 1. Yes, continue"),
            "the dialog marks its selected row with the same glyph as the \
             composer, which is why the cursor half of the check matters: \
             {screen:?}"
        );
        assert!(
            !ready_for_input(AgentKind::Codex, p.screen()),
            "a modal that discards keystrokes is not a composer"
        );
    }

    #[test]
    fn pi_is_not_ready_mid_boot_and_is_ready_once_its_composer_paints() {
        // Real capture: pi prints startup lines into a bare terminal — with a
        // 1626ms quiet window in there, four times DELIVERY_QUIET_MS — before
        // its TUI takes the screen at t=2188ms.
        let mut p = Parser::new(24, 80, 1000);
        p.process(boot_fixture!("pi-preboot.bin"));
        assert!(
            !ready_for_input(AgentKind::Pi, p.screen()),
            "pi before its TUI exists must not be considered ready"
        );
        p.process(boot_fixture!("pi-composer.bin"));
        assert!(
            ready_for_input(AgentKind::Pi, p.screen()),
            "pi is ready once the chrome around its composer is drawn"
        );
    }

    #[test]
    fn omp_is_not_ready_mid_boot_and_is_ready_once_its_composer_paints() {
        // Real capture: omp paints its welcome splash at t=557ms with the
        // cursor hidden and an entirely empty bottom half, and only in the
        // very next read draws the composer frame. Text injected at the splash
        // has no composer to land in.
        let mut p = Parser::new(24, 80, 1000);
        p.process(boot_fixture!("omp-preboot.bin"));
        let screen = p.screen().contents();
        assert!(
            screen.contains("Welcome back!"),
            "fixture should end on the splash: {screen:?}"
        );
        assert!(
            !ready_for_input(AgentKind::Omp, p.screen()),
            "a splash with no composer is not a composer"
        );
        p.process(boot_fixture!("omp-composer.bin"));
        assert!(
            ready_for_input(AgentKind::Omp, p.screen()),
            "omp is ready once its composer frame is drawn"
        );
    }

    #[test]
    fn agy_is_not_ready_mid_boot_and_is_ready_once_its_composer_paints() {
        // Real capture: agy holds the alternate screen with the cursor hidden
        // for a sign-in spinner, then drops back and paints its composer
        // inline at t=949ms.
        let mut p = Parser::new(24, 80, 1000);
        p.process(boot_fixture!("agy-preboot.bin"));
        assert!(
            !ready_for_input(AgentKind::Agy, p.screen()),
            "agy's sign-in splash has no composer"
        );
        p.process(boot_fixture!("agy-composer.bin"));
        assert!(
            ready_for_input(AgentKind::Agy, p.screen()),
            "agy is ready once its rule-input-rule composer is drawn"
        );

        // Seen through `tmux attach` (shared workspaces) the same composer
        // sits on the outer alternate screen; it is still a composer.
        let mut p = Parser::new(24, 80, 1000);
        // agy's own `ESC[?1049l` never reaches the tmux client's screen.
        let inline = boot_fixture!("agy-composer.bin");
        let leave = b"\x1b[?1049l";
        let at = inline
            .windows(leave.len())
            .position(|w| w == leave)
            .unwrap();
        p.process(b"\x1b[?1049h");
        p.process(&inline[..at]);
        p.process(&inline[at + leave.len()..]);
        assert!(p.screen().alternate_screen());
        assert!(ready_for_input(AgentKind::Agy, p.screen()));
    }

    #[test]
    fn agy_is_ready_when_its_composer_paints_near_the_top_of_a_tall_terminal() {
        // Real 60x100 capture: agy paints its composer just below the banner,
        // at rows 11-13, not in the bottom half.
        let mut p = Parser::new(60, 100, 1000);
        p.process(boot_fixture!("agy-composer-tall.bin"));
        assert!(ready_for_input(AgentKind::Agy, p.screen()));
    }

    #[test]
    fn agy_ignores_a_quoted_block_between_rules_away_from_the_cursor() {
        // Markdown in the transcript can render rule / `> quote` / rule; only
        // the row holding the cursor is the composer.
        let mut p = Parser::new(24, 80, 1000);
        let rule = "\u{2500}".repeat(80);
        p.process(format!("{rule}\r\n> quoted\r\n{rule}\r\n\r\nworking...").as_bytes());
        assert!(!ready_for_input(AgentKind::Agy, p.screen()));
    }

    #[test]
    fn agy_is_not_ready_while_its_trust_dialog_holds_the_screen() {
        // Real capture of agy in an untrusted directory (no `--settings`).
        let mut p = Parser::new(24, 80, 1000);
        p.process(boot_fixture!("agy-trust-dialog.bin"));
        let screen = p.screen().contents();
        assert!(
            screen.contains("Do you trust the contents of this project?")
                && screen.contains("> Yes, I trust this folder"),
            "fixture should end on the trust dialog: {screen:?}"
        );
        assert!(!ready_for_input(AgentKind::Agy, p.screen()));
    }

    #[test]
    fn hermes_has_no_screen_signal_and_leans_on_the_spawn_floor() {
        // Not an endorsement of `true` — an acknowledged hole. Hermes was not
        // installed on the machine this was investigated on, so there was no
        // cold boot to read a marker off. It is covered only by the
        // SPAWN_SETTLE_MS floor until someone with a hermes install captures a
        // boot and gives it a real predicate. This test exists so that change
        // is a deliberate edit rather than a silent one.
        let p = Parser::new(24, 80, 1000);
        assert!(ready_for_input(AgentKind::Hermes, p.screen()));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn await_ack_succeeds_when_the_writer_acknowledges_this_write() {
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            let _ = tx.send(());
        });
        assert!(await_ack(rx, 2_000).await);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn await_ack_fails_when_the_writer_drops_without_acknowledging() {
        // The writer task drops the ack sender when `write_all` fails or the
        // task exits, so a receive error is the signal that THESE bytes never
        // reached the terminal — no shared counter another writer could
        // satisfy on our behalf.
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            drop(tx);
        });
        assert!(!await_ack(rx, 2_000).await);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn await_ack_fails_when_the_writer_never_answers() {
        let (_tx, rx) = tokio::sync::oneshot::channel::<()>();
        assert!(!await_ack(rx, 200).await);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn send_text_when_settled_reports_failure_when_the_pty_is_gone() {
        // The writer task breaks out of its loop as soon as `write_all` fails
        // (agent exited, PTY closed), which drops the receiver and closes the
        // channel. Reporting success there would mark a message delivered that
        // never reached anything — the exact loss this whole path exists to
        // prevent. `Session::fake` drops its receiver at construction, which is
        // the same closed-channel state.
        let s = Session::fake(SessionStatus::Running { pid: 1 });
        // Make the session look ready and settled so the write is attempted:
        // alternate screen up (claude's readiness signal) and output long past.
        s.parser.lock().unwrap().process(b"\x1b[?1049h\x1b[2J");
        s.activity_ms
            .store(now_ms().saturating_sub(10_000), Ordering::Relaxed);

        assert!(
            !s.send_text_when_settled("lost", 400, 2_000).await,
            "a closed writer channel means nothing was written"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn send_text_when_settled_writes_after_quiet_window() {
        // Use AgentKind::Codex with an arg-ignoring wrapper that execs cat,
        // because Codex Fresh/Continue now injects `-c notify=...` for status
        // reporting which bare `cat` would reject. The wrapper preserves the
        // behavior this timing test requires: cat stays alive and echoes stdin
        // cleanly.
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", crate::test_support::cat_ignore_args_path());
        let cwd = PathBuf::from(".");
        let s = spawn_session(
            &cwd,
            80,
            24,
            SpawnMode::Fresh {
                rename_ctx: None,
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                pin_session_id: None,
            },
            crate::agent::remote_control::RemoteOpts::disabled(),
            AgentKind::Codex,
            None,
            None,
        )
        .unwrap();
        // Prime cat with some output so activity_ms is populated, then let it
        // settle. The primed line carries codex's composer glyph because cat
        // has to stand in for a ready screen as well as a settled one:
        // `ready_for_input` now looks for that row (see `codex_ready`).
        s.writer
            .send(WriteReq::Bytes("\u{203a} prime\n".as_bytes().to_vec()))
            .await
            .unwrap();
        // The helper waits for the quiet window, then writes the payload.
        // With cat, the payload echoes back into the screen buffer.
        assert!(
            s.send_text_when_settled("AUTO_MSG", 200, 6_000).await,
            "a settled PTY must report that the write happened"
        );
        // Read off the session's own clock rather than one started here. The
        // gate is relative to `spawned_at`, and spawning plus priming has
        // already burned some of the floor by this line, so timing from here
        // would race how long that took rather than assert the invariant.
        assert!(
            s.spawned_at.elapsed() >= Duration::from_millis(SPAWN_SETTLE_MS),
            "the write must not beat the spawn floor: session age {:?}",
            s.spawned_at.elapsed()
        );
        // Allow cat to echo.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let screen = s.parser.lock().unwrap().screen().contents();
        assert!(screen.contains("AUTO_MSG"), "screen contents: {screen:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn send_text_when_settled_refuses_a_session_younger_than_the_spawn_floor() {
        // Ready and settled is not enough on its own. A cold agent can paint a
        // composer and then replace it with a modal that eats what we typed
        // (codex does exactly that, at t=112ms and t=346ms respectively), and a
        // screen predicate cannot see a dialog that has not arrived yet. Inside
        // SPAWN_SETTLE_MS the answer is "not written" regardless of the screen,
        // so the message stays queued instead of being acked into the void.
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", crate::test_support::cat_ignore_args_path());
        let cwd = PathBuf::from(".");
        let s = spawn_session(
            &cwd,
            80,
            24,
            SpawnMode::Fresh {
                rename_ctx: None,
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                pin_session_id: None,
            },
            crate::agent::remote_control::RemoteOpts::disabled(),
            AgentKind::Codex,
            None,
            None,
        )
        .unwrap();
        // Everything except the floor says "go": a composer row on screen and
        // output that stopped long ago.
        s.parser
            .lock()
            .unwrap()
            .process("\u{203a} Ask Codex to do anything".as_bytes());
        s.activity_ms
            .store(now_ms().saturating_sub(10_000), Ordering::Relaxed);
        assert!(
            ready_for_input(s.agent, s.parser.lock().unwrap().screen()),
            "the screen predicate should be satisfied, leaving the floor as \
             the only thing holding the injection back"
        );

        let timeout_ms = SPAWN_SETTLE_MS / 2;
        assert!(
            !s.send_text_when_settled("TOO_SOON", 200, timeout_ms).await,
            "an injection inside the spawn floor must report that nothing was \
             written"
        );
        s.kill();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn send_text_when_settled_times_out_when_no_output() {
        // cat with no input produces no spontaneous output, so activity_ms
        // stays 0 and the quiet-window condition is never met.
        // Use AgentKind::Codex with an arg-ignoring wrapper that execs cat,
        // because Codex Fresh/Continue now injects `-c notify=...` for status
        // reporting which bare `cat` would reject. The wrapper preserves the
        // behavior this timing test requires: cat stays alive and fully silent.
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", crate::test_support::cat_ignore_args_path());
        let cwd = PathBuf::from(".");
        let s = spawn_session(
            &cwd,
            80,
            24,
            SpawnMode::Fresh {
                rename_ctx: None,
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                pin_session_id: None,
            },
            crate::agent::remote_control::RemoteOpts::disabled(),
            AgentKind::Codex,
            None,
            None,
        )
        .unwrap();
        // Do NOT send any input — cat stays silent, activity_ms never gets set.
        let start = std::time::Instant::now();
        assert!(
            !s.send_text_when_settled("NEVER_SENT", 200, 500).await,
            "a timed-out settle must report that nothing was written, so the \
             caller can retry instead of marking the message delivered"
        );
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(450), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(1500), "{elapsed:?}");
        s.kill();
    }

    /// Construct a real PTY-backed Session for scrollback unit tests. Uses
    /// an arg-ignoring wrapper that execs `cat` as the child so spawn succeeds
    /// without the agent on the path. The wrapper is needed because Codex
    /// Fresh/Continue now injects `-c notify=...` for status reporting which
    /// bare `cat` would reject. The `EnvGuard` is only needed for the spawn
    /// syscall itself — `WSX_CODEX_BIN` is read by the parent at
    /// command-build time, not by the spawned cat — so dropping it before the
    /// test body returns is safe.
    fn spawn_for_test() -> Session {
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", crate::test_support::cat_ignore_args_path());
        let cwd = PathBuf::from(".");
        spawn_session(
            &cwd,
            80,
            24,
            SpawnMode::Fresh {
                rename_ctx: None,
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                pin_session_id: None,
            },
            crate::agent::remote_control::RemoteOpts::disabled(),
            AgentKind::Codex,
            None,
            None,
        )
        .expect("spawn_session for scrollback test")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn wheel_report_none_when_mouse_mode_off() {
        let s = spawn_for_test();
        assert!(s.wheel_report_bytes(true, 5, 10).is_none());
        s.kill();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn wheel_report_sgr_when_sgr_mode() {
        let s = spawn_for_test();
        {
            let mut p = s.parser.lock().unwrap();
            p.process(b"\x1b[?1000h\x1b[?1006h"); // mouse on + SGR encoding
        }
        assert_eq!(
            s.wheel_report_bytes(true, 5, 10),
            Some(b"\x1b[<64;5;10M".to_vec())
        );
        assert_eq!(
            s.wheel_report_bytes(false, 5, 10),
            Some(b"\x1b[<65;5;10M".to_vec())
        );
        s.kill();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn wheel_report_x10_when_default_encoding() {
        let s = spawn_for_test();
        {
            let mut p = s.parser.lock().unwrap();
            p.process(b"\x1b[?1000h"); // mouse on, default (non-SGR) encoding
        }
        // up=64 -> 32+64=96; col 1 -> 33; row 1 -> 33
        assert_eq!(
            s.wheel_report_bytes(true, 1, 1),
            Some(vec![0x1b, b'[', b'M', 96, 33, 33])
        );
        s.kill();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_scroll_offset_starts_at_zero() {
        let s = spawn_for_test();
        assert_eq!(
            s.scrollback_offset
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        assert!(!s.is_scrolled());
        s.kill();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_scroll_up_advances_offset() {
        let s = spawn_for_test();
        s.scroll_up(5);
        assert_eq!(
            s.scrollback_offset
                .load(std::sync::atomic::Ordering::Relaxed),
            5
        );
        assert!(s.is_scrolled());
        s.kill();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_scroll_down_is_saturating() {
        let s = spawn_for_test();
        s.scroll_up(3);
        s.scroll_down(10);
        assert_eq!(
            s.scrollback_offset
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        s.kill();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_scroll_to_live_zeroes_offset() {
        let s = spawn_for_test();
        s.scroll_up(42);
        s.scroll_to_live();
        assert_eq!(
            s.scrollback_offset
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        assert!(!s.is_scrolled());
        s.kill();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn scrollback_offset_reveals_older_content_via_set_scrollback() {
        let s = spawn_for_test();
        // Feed enough output to overflow the 24-row screen so vt100 moves
        // rows into the scrollback buffer.
        {
            let mut p = s.parser.lock().unwrap();
            for i in 0..200 {
                p.process(format!("line {i}\r\n").as_bytes());
            }
        }
        // Live view shows the latest line.
        {
            let mut p = s.parser.lock().unwrap();
            p.set_scrollback(0);
            let live = p.screen().contents();
            assert!(live.contains("line 199"), "live should show latest: {live}");
        }
        // After scrolling back, set_scrollback should reveal older lines.
        s.scroll_up(150);
        {
            let mut p = s.parser.lock().unwrap();
            p.set_scrollback(
                s.scrollback_offset
                    .load(std::sync::atomic::Ordering::Relaxed),
            );
            let scrolled = p.screen().contents();
            assert!(
                !scrolled.contains("line 199"),
                "scrolled view must not include latest: {scrolled}"
            );
        }
        s.kill();
    }

    #[test]
    fn agent_kind_helpers_match_existing_strings() {
        use super::AgentKind;
        assert_eq!(AgentKind::ALL.len(), 6);
        assert!(AgentKind::ALL.contains(&AgentKind::Claude));
        assert!(AgentKind::ALL.contains(&AgentKind::Pi));
        assert!(AgentKind::ALL.contains(&AgentKind::Hermes));
        assert!(AgentKind::ALL.contains(&AgentKind::Codex));
        assert!(AgentKind::ALL.contains(&AgentKind::Omp));
        assert!(AgentKind::ALL.contains(&AgentKind::Agy));

        assert_eq!(AgentKind::Claude.display_name(), "claude");
        assert_eq!(AgentKind::Pi.display_name(), "pi");
        assert_eq!(AgentKind::Hermes.display_name(), "hermes");
        assert_eq!(AgentKind::Codex.display_name(), "codex");
        assert_eq!(AgentKind::Omp.display_name(), "omp");
        assert_eq!(AgentKind::Agy.display_name(), "agy");

        assert_eq!(AgentKind::Claude.default_binary(), "claude");
        assert_eq!(AgentKind::Pi.default_binary(), "pi");
        assert_eq!(AgentKind::Hermes.default_binary(), "hermes");
        assert_eq!(AgentKind::Codex.default_binary(), "codex");
        assert_eq!(AgentKind::Omp.default_binary(), "omp");
        assert_eq!(AgentKind::Agy.default_binary(), "agy");

        for k in AgentKind::ALL {
            assert_eq!(AgentKind::from_str_or_default(Some(k.store_value())), k);
        }

        assert_eq!(
            AgentKind::from_str_or_default(None),
            AgentKind::Claude,
            "None input must default to Claude — store.rs relies on this"
        );
    }

    /// oh-my-pi (`omp`, @oh-my-pi/pi-coding-agent) and pi (`pi`,
    /// @earendil-works/pi-coding-agent) are separate harnesses that are both
    /// installed on real machines. A store value of "pi" must never resolve to
    /// Omp, and vice versa — a swap here silently spawns the wrong binary.
    #[test]
    fn omp_and_pi_are_distinct_kinds() {
        use super::AgentKind;
        assert_eq!(AgentKind::from_str_or_default(Some("omp")), AgentKind::Omp);
        assert_eq!(AgentKind::from_str_or_default(Some("pi")), AgentKind::Pi);
        assert_ne!(AgentKind::Omp, AgentKind::Pi);
        assert_eq!(AgentKind::Omp.store_value(), "omp");
    }

    #[test]
    fn spawn_session_returns_agent_binary_missing_for_unknown_path() {
        let mut env = EnvGuard::new();
        env.set("WSX_CLAUDE_BIN", "/nonexistent/wsx-test-bin-does-not-exist");
        let cwd = PathBuf::from(".");
        let result = spawn_session(
            &cwd,
            80,
            24,
            SpawnMode::Fresh {
                rename_ctx: None,
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                pin_session_id: None,
            },
            crate::agent::remote_control::RemoteOpts::disabled(),
            AgentKind::Claude,
            None,
            None,
        );
        let err = match result {
            Err(e) => e,
            Ok(_) => panic!("spawn should fail when binary is missing"),
        };
        match err {
            Error::AgentBinaryMissing(binary) => {
                assert_eq!(binary, "/nonexistent/wsx-test-bin-does-not-exist");
            }
            other => panic!("expected AgentBinaryMissing, got {other:?}"),
        }
    }

    /// A worktree that is gone (never created, or deleted by hand) must not
    /// spawn the agent in `$HOME` on either path: direct, where portable-pty
    /// falls back silently, or shared, where `tmux new-session -c` does.
    #[test]
    fn spawn_session_refuses_a_missing_worktree_on_both_paths() {
        // Binaries that cannot be found, so a spawn that got past the guard
        // fails as AgentBinaryMissing instead of launching a real agent.
        let mut env = EnvGuard::new();
        env.set("WSX_CLAUDE_BIN", "/nonexistent/wsx-test-bin-does-not-exist");
        env.set("WSX_TMUX_BIN", "/nonexistent/wsx-test-tmux-does-not-exist");
        let root = tempfile::TempDir::new().unwrap();
        let cwd = root.path().join("gone");
        for tmux in [None, Some("wsx-test-missing-worktree")] {
            let result = spawn_session(
                &cwd,
                80,
                24,
                SpawnMode::Fresh {
                    rename_ctx: None,
                    custom_instructions: None,
                    doctrine: None,
                    additional_dirs: vec![],
                    yolo: false,
                    pin_session_id: None,
                },
                crate::agent::remote_control::RemoteOpts::disabled(),
                AgentKind::Claude,
                None,
                tmux,
            );
            match result {
                Err(Error::WorktreeMissing(path)) => assert_eq!(path, cwd),
                Err(other) => panic!("tmux={tmux:?}: expected WorktreeMissing, got {other:?}"),
                Ok(_) => panic!("tmux={tmux:?}: spawn must refuse a missing worktree"),
            }
        }
    }

    #[test]
    fn spawn_command_session_reports_the_passed_binary_name_on_missing_command() {
        // `attach_remote` runs ssh via this path and passes `ssh_bin()`, so a
        // missing *local* ssh must report "ssh", not the agent it would reach.
        // Drive that decoupling directly: a nonexistent command with an explicit
        // reportable name must surface that exact name in AgentBinaryMissing.
        let cmd = CommandBuilder::new("/no/such/dir/ssh-test-bin-missing");
        let result =
            spawn_command_session(cmd, 80, 24, AgentKind::Claude, "ssh-test-bin".into(), None);
        let err = match result {
            Err(e) => e,
            Ok(_) => panic!("spawn should fail when the command is missing"),
        };
        match err {
            Error::AgentBinaryMissing(binary) => assert_eq!(
                binary, "ssh-test-bin",
                "must report the reportable_binary, not the AgentKind default"
            ),
            other => panic!("expected AgentBinaryMissing(\"ssh-test-bin\"), got {other:?}"),
        }
    }

    /// End-to-end proof that the reader thread signals the renderer. Without
    /// this edge the render loop has no way to learn output arrived, which is
    /// what forced the 16ms poll-by-redrawing tick.
    ///
    /// Asserts existence, not exclusivity: `output_wake()` is process-wide, so
    /// a stray signal from another test could only mask a regression here, not
    /// invent a failure.
    #[tokio::test]
    async fn reader_thread_signals_the_render_loop_on_output() {
        let _serialized = WAKE_TEST_LOCK.lock().await;
        // The child must outlive the read. A command that exits immediately
        // (`echo hello`) races the reader: once the last slave fd closes, the
        // master can surface EOF ahead of buffered output on macOS, so the
        // reader breaks out before it ever parses — and signals nothing.
        // Sleeping holds the slave open until the assertion is done.
        // Drain any permit left by another test's session BEFORE spawning: the
        // wake is process-wide, and a stale permit would let this pass without
        // our own reader ever signalling. Draining after the spawn would eat
        // our own signal instead.
        let _ = tokio::time::timeout(
            Duration::from_millis(50),
            crate::pty::wake::output_wake().wait(),
        )
        .await;

        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg("echo hello; sleep 30");
        // Every production caller sets cwd explicitly. Without it the child
        // inherits the test binary's ambient working directory, which made this
        // spawn fail with ENOENT under parallel load.
        cmd.cwd("/");
        let session = spawn_command_session(cmd, 80, 24, AgentKind::Claude, "sh".into(), None)
            .expect("/bin/sh should spawn");
        // Sessions start backgrounded and only signal once a frame has drawn
        // them; the render path normally does this via `sync_visibility`.
        session.visible.store(true, Ordering::Relaxed);

        let woken = tokio::time::timeout(
            Duration::from_secs(10),
            crate::pty::wake::output_wake().wait(),
        )
        .await;

        // Reap before asserting, so a failure can't leak the sleeping child.
        session.kill();
        woken.expect("PTY output must wake the render loop");
    }

    /// The other half of the gate: a running but hidden session must not pull
    /// the render loop awake. This is what keeps a backgrounded agent from
    /// holding the whole TUI at full redraw rate to display nothing.
    #[tokio::test]
    async fn a_backgrounded_session_does_not_wake_the_render_loop() {
        let _serialized = WAKE_TEST_LOCK.lock().await;
        let _ = tokio::time::timeout(
            Duration::from_millis(50),
            crate::pty::wake::output_wake().wait(),
        )
        .await;

        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg("while :; do echo tick; sleep 0.05; done");
        cmd.cwd("/");
        let session = spawn_command_session(cmd, 80, 24, AgentKind::Claude, "sh".into(), None)
            .expect("/bin/sh should spawn");
        // Left backgrounded on purpose — no `visible.store(true)`.

        let woken = tokio::time::timeout(
            Duration::from_millis(500),
            crate::pty::wake::output_wake().wait(),
        )
        .await;

        session.kill();
        assert!(
            woken.is_err(),
            "a hidden session streaming output must not signal the renderer"
        );
    }

    #[test]
    fn sync_visibility_marks_only_the_listed_sessions() {
        let mut mgr = SessionManager::new();
        let on = crate::data::store::AgentInstanceId(1);
        let off = crate::data::store::AgentInstanceId(2);
        mgr.insert_fake_session(on, SessionStatus::Running { pid: 1 });
        mgr.insert_fake_session(off, SessionStatus::Running { pid: 2 });

        let visible: std::collections::HashSet<_> = [on].into_iter().collect();
        mgr.sync_visibility(&visible);

        assert!(
            mgr.get(on).unwrap().visible.load(Ordering::Relaxed),
            "an on-screen session must signal the render loop"
        );
        assert!(
            !mgr.get(off).unwrap().visible.load(Ordering::Relaxed),
            "a backgrounded session must not"
        );
    }

    #[test]
    fn sync_visibility_clears_a_session_that_went_backgrounded() {
        // Detaching leaves the session running; it must stop signalling, or a
        // hidden agent holds the loop at full redraw rate showing nothing.
        let mut mgr = SessionManager::new();
        let id = crate::data::store::AgentInstanceId(1);
        mgr.insert_fake_session(id, SessionStatus::Running { pid: 1 });

        mgr.sync_visibility(&[id].into_iter().collect());
        assert!(mgr.get(id).unwrap().visible.load(Ordering::Relaxed));

        mgr.sync_visibility(&std::collections::HashSet::new());
        assert!(
            !mgr.get(id).unwrap().visible.load(Ordering::Relaxed),
            "visibility must be revoked, not just granted"
        );
    }

    #[test]
    fn a_freshly_spawned_session_starts_backgrounded() {
        // Fails closed: a session signals only once a frame has actually drawn
        // it, so a spawn cannot leak wakes before it is on screen.
        let mut mgr = SessionManager::new();
        let id = crate::data::store::AgentInstanceId(1);
        mgr.insert_fake_session(id, SessionStatus::Running { pid: 1 });
        assert!(!mgr.get(id).unwrap().visible.load(Ordering::Relaxed));
    }

    #[test]
    fn spawn_identity_env_vars_set_on_command_when_present() {
        let mut cmd = CommandBuilder::new("dummy");
        let identity = Some(SpawnIdentity {
            workspace_id: 42,
            instance_id: 7,
        });
        if let Some(id) = identity {
            cmd.env("WSX_WORKSPACE_ID", id.workspace_id.to_string());
            cmd.env("WSX_AGENT_INSTANCE_ID", id.instance_id.to_string());
        }
        assert_eq!(
            cmd.get_env("WSX_WORKSPACE_ID").and_then(|v| v.to_str()),
            Some("42"),
        );
        assert_eq!(
            cmd.get_env("WSX_AGENT_INSTANCE_ID")
                .and_then(|v| v.to_str()),
            Some("7"),
        );
    }

    #[test]
    fn spawn_identity_env_vars_absent_when_none() {
        let mut env = EnvGuard::new();
        env.remove("WSX_WORKSPACE_ID");
        env.remove("WSX_AGENT_INSTANCE_ID");

        let mut cmd = CommandBuilder::new("dummy");
        let identity: Option<SpawnIdentity> = None;
        if let Some(id) = identity {
            cmd.env("WSX_WORKSPACE_ID", id.workspace_id.to_string());
            cmd.env("WSX_AGENT_INSTANCE_ID", id.instance_id.to_string());
        }
        assert!(
            cmd.get_env("WSX_WORKSPACE_ID").is_none(),
            "WSX_WORKSPACE_ID must not be set for PM session"
        );
        assert!(
            cmd.get_env("WSX_AGENT_INSTANCE_ID").is_none(),
            "WSX_AGENT_INSTANCE_ID must not be set for PM session"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn codex_spawn_and_echo() {
        // Use an arg-ignoring wrapper that execs cat, because Codex
        // Fresh/Continue now injects `-c notify=...` for status reporting
        // which bare `cat` would reject. The wrapper preserves the echo
        // behavior this test relies on.
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", crate::test_support::cat_ignore_args_path());
        let cwd = PathBuf::from(".");
        let s = spawn_session(
            &cwd,
            80,
            24,
            SpawnMode::Fresh {
                rename_ctx: None,
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                pin_session_id: None,
            },
            crate::agent::remote_control::RemoteOpts::disabled(),
            AgentKind::Codex,
            None,
            None,
        )
        .unwrap();
        s.writer
            .send(WriteReq::Bytes(b"hello-codex\n".to_vec()))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let screen = s.parser.lock().unwrap().screen().contents();
        assert!(screen.contains("hello-codex"), "screen: {screen:?}");
    }

    /// Shared-session persistence semantics against a real, private tmux server.
    /// Skips when tmux is absent. TMUX_TMPDIR isolation keeps the user's tmux
    /// server untouched.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shared_session_survives_client_kill_and_dies_on_kill_backend() {
        if !crate::pty::tmux::is_available() {
            eprintln!("tmux not installed; skipping");
            return;
        }
        let tmpdir = tempfile::tempdir().unwrap();
        let _server_guard = TmuxServerGuard {
            tmpdir: tmpdir.path().to_path_buf(),
        };
        let mut env = EnvGuard::new();
        env.set("TMUX_TMPDIR", tmpdir.path().to_str().unwrap());
        crate::test_support::tmux_exec_shim(&mut env, tmpdir.path());
        // The tmux client refuses to start without a usable TERM, and CI
        // runners (GitHub ubuntu-latest) leave it unset or "dumb".
        env.set("TERM", "xterm-256color");
        // WSX_CLAUDE_BIN must point at a real script: `/bin/sh` would receive the
        // claude CLI args and reject them. Write a wrapper that ignores args and
        // sleeps so the tmux window keeps a live child.
        let script = tmpdir.path().join("fake-agent.sh");
        std::fs::write(&script, "#!/bin/sh\nsleep 30\n").unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        env.set("WSX_CLAUDE_BIN", script.to_str().unwrap());

        let name = "wsx-test-shared";
        let mode = SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        };
        let session = spawn_session(
            tmpdir.path(),
            80,
            24,
            mode,
            crate::agent::remote_control::RemoteOpts::disabled(),
            AgentKind::Claude,
            None,
            Some(name),
        )
        .unwrap();
        // Server-side session appears (client connect is async; poll briefly).
        let mut alive = false;
        for _ in 0..50 {
            if crate::pty::tmux::has_session(name) {
                alive = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(alive, "tmux session was never created");

        // Kill the CLIENT (quit-wsx semantics): backend must survive.
        session.kill();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            crate::pty::tmux::has_session(name),
            "agent died with the client"
        );

        // kill_backend (explicit-kill semantics): backend must die.
        session.kill_backend();
        let mut gone = false;
        for _ in 0..50 {
            if !crate::pty::tmux::has_session(name) {
                gone = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(gone, "kill_backend left the tmux session running");
    }

    /// Pins the `-A` attach-not-duplicate contract: respawning against a
    /// tmux session name that's already alive on the server must reattach
    /// the new client to the existing agent, never spin up a second one.
    /// Same TMUX_TMPDIR isolation as the survive/kill test above.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shared_session_respawn_reattaches_instead_of_duplicating() {
        if !crate::pty::tmux::is_available() {
            eprintln!("tmux not installed; skipping");
            return;
        }
        let tmpdir = tempfile::tempdir().unwrap();
        let _server_guard = TmuxServerGuard {
            tmpdir: tmpdir.path().to_path_buf(),
        };
        let mut env = EnvGuard::new();
        env.set("TMUX_TMPDIR", tmpdir.path().to_str().unwrap());
        crate::test_support::tmux_exec_shim(&mut env, tmpdir.path());
        // The tmux client refuses to start without a usable TERM, and CI
        // runners (GitHub ubuntu-latest) leave it unset or "dumb".
        env.set("TERM", "xterm-256color");
        // Heartbeat script (instead of a bare `sleep`) so we can prove the
        // *reattached* client actually receives bytes from the still-running
        // agent, not just that the tmux session survives. Bounded to ~120
        // beats so a leaked child can't run forever if the guard is bypassed.
        let script = tmpdir.path().join("fake-agent.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\nfor i in $(seq 1 120); do echo beat; sleep 1; done\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        env.set("WSX_CLAUDE_BIN", script.to_str().unwrap());

        let name = "wsx-test-reattach";
        let mode = || SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        };

        let s1 = spawn_session(
            tmpdir.path(),
            80,
            24,
            mode(),
            crate::agent::remote_control::RemoteOpts::disabled(),
            AgentKind::Claude,
            None,
            Some(name),
        )
        .unwrap();
        let mut alive = false;
        for _ in 0..50 {
            if crate::pty::tmux::has_session(name) {
                alive = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(alive, "tmux session was never created");

        // Kill only the client (quit-wsx semantics) — the agent keeps running
        // in the tmux server, same as a user quitting wsx on a shared session.
        s1.kill();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            crate::pty::tmux::has_session(name),
            "agent died with the client"
        );

        // Respawn against the SAME session name: `-A` must attach to the
        // still-running server session rather than creating a second one.
        let s2 = spawn_session(
            tmpdir.path(),
            80,
            24,
            mode(),
            crate::agent::remote_control::RemoteOpts::disabled(),
            AgentKind::Claude,
            None,
            Some(name),
        )
        .unwrap();

        // Poll: the reattached client's parser eventually receives bytes from
        // the pre-existing agent (its heartbeat), proving it attached to the
        // live server session instead of a fresh, silent one.
        let mut saw_beat = false;
        for _ in 0..50 {
            let screen = s2.parser.lock().unwrap().screen().contents();
            if screen.contains("beat") {
                saw_beat = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(saw_beat, "reattached client never saw agent output");

        // Exactly one tmux session named `name` exists — no duplicate was
        // spun up by the second spawn. Scrub TMUX/TMUX_PANE like
        // `tmux::tmux_cmd()` does, so this targets the isolated test server
        // even if the test happens to run inside a tmux session itself.
        let ls = std::process::Command::new(crate::pty::tmux::tmux_bin())
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .args(["ls", "-F", "#{session_name}"])
            .output()
            .unwrap();
        let listing = String::from_utf8_lossy(&ls.stdout);
        let matches = listing.lines().filter(|l| *l == name).count();
        assert_eq!(
            matches, 1,
            "expected exactly one session {name:?}, got:\n{listing}"
        );

        s2.kill_backend();
        let mut gone = false;
        for _ in 0..50 {
            if !crate::pty::tmux::has_session(name) {
                gone = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(gone, "kill_backend left the tmux session running");
    }
}
