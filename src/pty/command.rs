//! Per-agent command construction.
//!
//! Builds the `CommandBuilder` for each [`AgentKind`]
//! (claude/pi/hermes/codex/omp/agy)
//! from a worktree path + [`SpawnMode`], including rename system-prompt
//! rendering and the injected-prompt composition shared by the AGENTS.md and
//! Codex `-c` delivery paths. Pure functions over paths/modes — no `Session`
//! state. Re-exported from `pty::session` so the
//! spawn path and the existing call sites keep resolving the builders
//! unqualified.

use crate::pty::AgentKind;
use crate::pty::session::{SpawnMode, latest_hermes_session_id_default};
// `RenameContext` is only constructed by this module's co-located tests.
#[cfg(test)]
use crate::pty::session::RenameContext;
use portable_pty::CommandBuilder;
use std::path::Path;

/// Build a `CommandBuilder` for `claude` (or whatever `WSX_CLAUDE_BIN`
/// points to) inside `cwd`. Inherits the current process env.
///
/// When `mode` is `Fresh { rename_ctx: Some(_) }` and `WSX_RENAME_MODE` is
/// `claude` (the default), appends a system-prompt instruction directing
/// claude to rename the workspace based on the user's first message, plus
/// pre-authorizes `Bash(wsx workspace rename:*)` so the rename runs without a
/// permission prompt. When `mode` is `Continue` with a `resume_session_id`,
/// passes `--resume <id>` so claude reopens exactly that conversation;
/// without one, `--continue`, which resumes the most recent persisted
/// session for this worktree (ambiguous once two agents share it).
pub fn build_claude_command(
    cwd: &Path,
    mode: &SpawnMode,
    remote: crate::agent::remote_control::RemoteOpts,
) -> CommandBuilder {
    let bin = std::env::var("WSX_CLAUDE_BIN").unwrap_or_else(|_| "claude".to_string());
    let mut cmd = CommandBuilder::new(bin);
    cmd.cwd(cwd);
    for (k, v) in std::env::vars() {
        cmd.env(k, v);
    }

    let (doctrine, rename_prompt, custom, allow_wsx_rename, resume, skip_permissions, add_dirs) =
        match mode {
            SpawnMode::Continue {
                custom_instructions,
                doctrine,
                additional_dirs,
                yolo,
                resume_session_id,
            } => (
                doctrine.clone(),
                None,
                custom_instructions.clone(),
                false,
                Some(resume_session_id.clone()),
                *yolo,
                additional_dirs.clone(),
            ),
            SpawnMode::Fresh {
                rename_ctx,
                custom_instructions,
                doctrine,
                additional_dirs,
                yolo,
                pin_session_id: _,
            } => {
                let rename_mode =
                    std::env::var("WSX_RENAME_MODE").unwrap_or_else(|_| "claude".to_string());
                let (rp, allow) = if let Some(ctx) = rename_ctx {
                    if rename_mode == "claude" {
                        (
                            Some(render_rename_system_prompt(
                                &ctx.current_branch,
                                &ctx.branch_prefix,
                                &ctx.repo_name,
                                &ctx.current_slug,
                            )),
                            true,
                        )
                    } else {
                        (None, false)
                    }
                } else {
                    (None, false)
                };
                (
                    doctrine.clone(),
                    rp,
                    custom_instructions.clone(),
                    allow,
                    None,
                    *yolo,
                    additional_dirs.clone(),
                )
            }
        };

    for dir in &add_dirs {
        cmd.arg("--add-dir");
        cmd.arg(dir);
    }

    match resume {
        Some(Some(id)) => {
            cmd.arg("--resume");
            cmd.arg(id);
        }
        Some(None) => {
            cmd.arg("--continue");
        }
        None => {}
    }

    if skip_permissions {
        cmd.arg("--dangerously-skip-permissions");
    } else if allow_wsx_rename {
        cmd.arg("--allowedTools");
        cmd.arg("Bash(wsx workspace rename:*)");
    }

    if remote.enabled {
        cmd.arg("--remote-control");
        if remote.sandbox {
            cmd.arg("--sandbox");
        }
    }

    // Status-reporting wiring goes to the developer agents (Fresh/Continue) via
    // the harness-agnostic spawn_wiring() entry point. The wiring points at
    // the running wsx binary by absolute path so PATH differences can't break
    // the callback.
    let inject_status = matches!(mode, SpawnMode::Fresh { .. } | SpawnMode::Continue { .. });
    if inject_status {
        let wsx_bin = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("wsx"));
        if let Some(wiring) =
            crate::agent::status::for_agent(AgentKind::Claude).spawn_wiring(&wsx_bin, false)
        {
            for arg in wiring.args {
                cmd.arg(arg);
            }
        }
    }

    let parts: Vec<String> = [doctrine, rename_prompt, custom]
        .into_iter()
        .flatten()
        .collect();
    let combined = if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    };

    if let Some(prompt) = combined {
        cmd.arg("--append-system-prompt");
        cmd.arg(prompt);
    }

    cmd
}

/// Single-quote a string for embedding in a shell command shown to the
/// agent. Handles internal single quotes via the `'\''` escape so the
/// agent renders a valid `wsx workspace rename` invocation even when
/// repo names contain spaces or shell metacharacters.
fn shell_quote(s: &str) -> String {
    let escaped = s.replace('\'', r"'\''");
    format!("'{escaped}'")
}

fn render_rename_system_prompt(
    current_branch: &str,
    _branch_prefix: &str,
    repo_name: &str,
    current_slug: &str,
) -> String {
    let quoted_repo = shell_quote(repo_name);
    let quoted_slug = shell_quote(current_slug);
    format!(
        "This is a wsx-managed worktree currently checked out on a placeholder branch \
         named `{current_branch}`. The placeholder slug is `{current_slug}` (auto-generated \
         adjective+plant from the wsx workspace manager).\n\n\
         BEFORE doing the work the user asks about, on their first message: \
         run `wsx workspace rename {quoted_repo} {quoted_slug} <slug>` where `<slug>` is a \
         2-4 word lowercase kebab-case summary of what the user is asking for. \
         This command updates both the git branch and the wsx workspace registry — do \
         NOT run `git branch -m` directly, since that leaves wsx's database stale. \
         After renaming, briefly tell the user \"renamed workspace to <slug>\" on one line \
         and proceed with their actual request.\n\n\
         Constraints:\n\
         - Slug: lowercase, 2-4 words, hyphen-separated, max ~32 chars. Do NOT include the \
         branch prefix — wsx prepends it automatically.\n\
         - Don't ask for confirmation; don't add extra explanation.\n\
         - Only do this once per worktree. If the current branch is no longer \
         the placeholder `{current_branch}`, skip the rename — it's already done.\n"
    )
}

/// Build a `CommandBuilder` for `pi` (or whatever `WSX_PI_BIN`
/// points to) inside `cwd`. Inherits the current process env.
///
/// Maps wsx spawn modes to pi CLI flags:
/// - `session_extension` (any mode) → `-e <file>` plus `$WSX_BIN`, so pi
///   reports its session id back (see `agent::pi_extension`)
/// - `Fresh` with `rename_ctx` → system prompt for auto-rename
/// - `Fresh` with `pin_session_id` → `--session-id <id>`; pi creates the
///   session under that id (printing a one-line "creating a new session with
///   that id" notice), so the same flag resumes it on a later spawn.
/// - `Continue` with `resume_session_id` → `--session-id <id>` (exact)
/// - `Continue` otherwise → `--continue` (pi's most-recent-in-cwd)
///
/// `--session-id` and `--continue` are mutually exclusive in pi (it exits
/// with an error if both are given), so an id always replaces `--continue`.
///
/// Pi has no permission system, so yolo/--dangerously-skip-permissions
/// and --allowedTools are no-ops. Pi has no --add-dir or --remote-control
/// equivalents. Pi can read from any path directly.
pub fn build_pi_command(
    cwd: &Path,
    mode: &SpawnMode,
    _remote: crate::agent::remote_control::RemoteOpts,
    session_extension: Option<&Path>,
) -> CommandBuilder {
    let bin = std::env::var("WSX_PI_BIN").unwrap_or_else(|_| "pi".to_string());
    let mut cmd = CommandBuilder::new(bin);
    cmd.cwd(cwd);
    for (k, v) in std::env::vars() {
        cmd.env(k, v);
    }
    // Suppress pi's startup npm chatter and update checks.
    cmd.env("PI_OFFLINE", "1");
    cmd.env("npm_config_loglevel", "error");

    // Session identity reporting: the wsx extension (`agent::pi_extension`)
    // calls back into this very binary on every session start.
    if let Some(ext) = session_extension {
        cmd.arg("-e");
        cmd.arg(ext);
        let wsx_bin = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("wsx"));
        cmd.env(crate::agent::pi_extension::WSX_BIN_ENV, wsx_bin);
    }

    let (doctrine, rename_prompt, custom, resume, session_id) = match mode {
        SpawnMode::Continue {
            custom_instructions,
            doctrine,
            additional_dirs: _,
            yolo: _,
            resume_session_id,
        } => (
            doctrine.clone(),
            None,
            custom_instructions.clone(),
            true,
            resume_session_id.clone(),
        ),
        SpawnMode::Fresh {
            rename_ctx,
            custom_instructions,
            doctrine,
            additional_dirs: _,
            yolo: _,
            pin_session_id,
        } => {
            let rename_mode =
                std::env::var("WSX_RENAME_MODE").unwrap_or_else(|_| "claude".to_string());
            let rp = if let Some(ctx) = rename_ctx {
                if rename_mode == "claude" {
                    Some(render_rename_system_prompt_pi(
                        &ctx.current_branch,
                        &ctx.branch_prefix,
                        &ctx.repo_name,
                        &ctx.current_slug,
                    ))
                } else {
                    None
                }
            } else {
                None
            };
            (
                doctrine.clone(),
                rp,
                custom_instructions.clone(),
                false,
                pin_session_id.clone(),
            )
        }
    };

    if let Some(id) = &session_id {
        cmd.arg("--session-id");
        cmd.arg(id);
    } else if resume {
        cmd.arg("--continue");
    }
    if !resume {
        // Model selection for new pi sessions.
        //
        // Pi silently ignores `--provider` unless `--model` is also passed
        // (see pi's resolveCliModel: it short-circuits when cliModel is empty),
        // so a provider-only override goes through `--models`. Precedence:
        //   1. WSX_PI_MODEL — explicit model pattern, e.g. "claude-sonnet-4-5"
        //      or "deepseek/deepseek-v4-pro". Pi resolves via substring/exact.
        //   2. WSX_PI_PROVIDER — scope to that provider via `--models "<p>/*"`
        //      (plural `--models` accepts globs; singular `--model` does not).
        //   3. Neither set — pass no model flags so pi uses whatever model it
        //      is configured with (its own settings/default resolution).
        //
        // Empty/whitespace env var values are treated as unset — shells expand
        // `export FOO=$BAR` to "" when $BAR is unset, and we don't want to
        // emit `--model ""` (re-triggers the pi short-circuit) or `--models
        // "/*"` (malformed glob).
        let model = std::env::var("WSX_PI_MODEL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let provider = std::env::var("WSX_PI_PROVIDER")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if let Some(model) = model {
            cmd.arg("--model");
            cmd.arg(&model);
            if let Some(provider) = provider {
                cmd.arg("--provider");
                cmd.arg(&provider);
            }
        } else if let Some(provider) = provider {
            cmd.arg("--models");
            cmd.arg(format!("{provider}/*"));
        }
    }

    let parts: Vec<String> = [doctrine, rename_prompt, custom]
        .into_iter()
        .flatten()
        .collect();
    let combined = if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    };

    if let Some(prompt) = combined {
        cmd.arg("--append-system-prompt");
        cmd.arg(prompt);
    }

    cmd
}

/// Build a `CommandBuilder` for `hermes chat` (or whatever `WSX_HERMES_BIN`
/// points to) inside `cwd`. Inherits the current process env.
///
/// Maps wsx spawn modes to Hermes CLI flags:
/// - `Fresh` → bare `hermes chat`, no continue/resume.
/// - `Continue` → `--resume <id>` if a prior wsx session exists for this cwd,
///   otherwise silently launches fresh (better than bare `--continue` which
///   would resume the globally-most-recent Hermes session regardless of cwd).
///
/// Model selection uses env-var precedence:
///   1. `WSX_HERMES_MODEL` → set `HERMES_INFERENCE_MODEL` env var on the child
///      (works in all Hermes modes, unlike `--model` which is `-z/--tui` only).
///   2. `WSX_HERMES_PROVIDER` → forward as `--provider <value>` (may be a no-op
///      in classic REPL per Hermes docs; persistent provider lives in
///      `~/.hermes/config.yaml`).
///
/// `--worktree` is never emitted — wsx manages worktrees itself; passing it
/// would double-isolate.
///
/// Prompt injection (rename / custom_instructions) is handled separately by
/// `prepare_hermes_workspace`, which writes a wsx-managed block into
/// `AGENTS.md`.
pub fn build_hermes_command(
    cwd: &Path,
    mode: &SpawnMode,
    _remote: crate::agent::remote_control::RemoteOpts,
) -> CommandBuilder {
    let bin = std::env::var("WSX_HERMES_BIN").unwrap_or_else(|_| "hermes".to_string());
    let mut cmd = CommandBuilder::new(bin);
    cmd.cwd(cwd);
    for (k, v) in std::env::vars() {
        cmd.env(k, v);
    }

    cmd.arg("chat");

    // Note: we deliberately do NOT pass `--source`. Hermes's interactive chat
    // hardcodes platform="cli" at session creation, preempting both the
    // --source flag (which only affects `sessions list` filtering) and the
    // HERMES_SESSION_SOURCE env var. Per-cwd session detection is achieved
    // via the spawn-timestamp marker (see write_hermes_spawn_marker /
    // latest_hermes_session_id_default) instead.

    let (add_continue, add_yolo) = match mode {
        SpawnMode::Continue { yolo, .. } => (true, *yolo),
        SpawnMode::Fresh { yolo, .. } => (false, *yolo),
    };

    if add_continue {
        if let Some(id) = latest_hermes_session_id_default(cwd) {
            cmd.arg("--resume");
            cmd.arg(&id);
        }
        // No prior wsx session → silently launch fresh.
    }
    if add_yolo {
        cmd.arg("--yolo");
    }

    let model = std::env::var("WSX_HERMES_MODEL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let provider = std::env::var("WSX_HERMES_PROVIDER")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(m) = &model {
        cmd.env("HERMES_INFERENCE_MODEL", m);
    }
    if let Some(p) = &provider {
        cmd.arg("--provider");
        cmd.arg(p);
    }

    cmd
}

/// Pi version of the rename system prompt. Pi uses `bash` (lowercase) as its
/// tool name and has no permission system, so we don't need to
/// pre-authorize the wsx workspace rename command.
fn render_rename_system_prompt_pi(
    current_branch: &str,
    _branch_prefix: &str,
    repo_name: &str,
    current_slug: &str,
) -> String {
    let quoted_repo = shell_quote(repo_name);
    let quoted_slug = shell_quote(current_slug);
    format!(
        "This is a wsx-managed worktree currently checked out on a placeholder branch \
         named `{current_branch}`. The placeholder slug is `{current_slug}` (auto-generated \
         adjective+plant from the wsx workspace manager).\n\n\
         BEFORE doing the work the user asks about, on their first message: \
         run `wsx workspace rename {quoted_repo} {quoted_slug} <slug>` where `<slug>` is a \
         2-4 word lowercase kebab-case summary of what the user is asking for. \
         This command updates both the git branch and the wsx workspace registry — do \
         NOT run `git branch -m` directly, since that leaves wsx's database stale. \
         After renaming, briefly tell the user \"renamed workspace to <slug>\" on one line \
         and proceed with their actual request.\n\n\
         Constraints:\n\
         - Slug: lowercase, 2-4 words, hyphen-separated, max ~32 chars. Do NOT include the \
         branch prefix — wsx prepends it automatically.\n\
         - Don't ask for confirmation; don't add extra explanation.\n\
         - Only do this once per worktree. If the current branch is no longer \
         the placeholder `{current_branch}`, skip the rename — it's already done.\n"
    )
}

/// Hermes version of the rename system prompt. Today the text is identical to
/// the Pi version — Hermes has no permission system and uses plain bash, same
/// as Pi. Keep this function distinct from the Pi helper so future divergence
/// (e.g., a Hermes-specific tool naming convention) is a one-place change.
fn render_rename_system_prompt_hermes(
    current_branch: &str,
    branch_prefix: &str,
    repo_name: &str,
    current_slug: &str,
) -> String {
    render_rename_system_prompt_pi(current_branch, branch_prefix, repo_name, current_slug)
}

/// Decide what text to inject for a given spawn mode. Delivery is up to the
/// caller: `prepare_hermes_workspace` writes the result into the wsx-managed
/// block of `AGENTS.md`, while `build_codex_command` passes it via
/// `-c developer_instructions`. Returns None when nothing needs injecting.
pub(crate) fn compose_injected_prompt(mode: &SpawnMode) -> Option<String> {
    let (doctrine, rename, custom) = match mode {
        SpawnMode::Fresh {
            rename_ctx: Some(ctx),
            custom_instructions,
            doctrine,
            ..
        } => (
            doctrine.clone(),
            Some(render_rename_system_prompt_hermes(
                &ctx.current_branch,
                &ctx.branch_prefix,
                &ctx.repo_name,
                &ctx.current_slug,
            )),
            custom_instructions.clone(),
        ),
        SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions,
            doctrine,
            ..
        }
        | SpawnMode::Continue {
            custom_instructions,
            doctrine,
            ..
        } => (doctrine.clone(), None, custom_instructions.clone()),
    };

    let parts: Vec<String> = [doctrine, rename, custom].into_iter().flatten().collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

/// Encode `s` as a TOML basic string, surrounding quotes included, so it can
/// be used as the value half of a `codex -c key=value` override.
///
/// `-c` parses the value as TOML and only falls back to treating it as a raw
/// literal when parsing *fails*. A value that parses as a non-string is a hard
/// launch error (`-c developer_instructions=true` →
/// "invalid type: boolean `true`, expected a string"). Since custom
/// instructions are user-supplied, quoting is what stops a user's own text
/// from breaking their spawn.
///
/// Escapes per the TOML basic-string rules: `\` and `"`, the shorthand
/// escapes for tab/newline/carriage-return, and every other control character
/// (U+0000–U+001F, U+007F) as `\uXXXX`.
fn toml_basic_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Build a `CommandBuilder` for `codex` (or whatever `WSX_CODEX_BIN` points to)
/// inside `cwd`. Inherits the current process env.
///
/// Spawn-mode mapping:
/// - `Fresh`            → `codex`
/// - `Continue`         → `codex resume <id>` when the instance's thread id
///   is recorded (captured from `notify`), else `codex resume --last`
///   (cwd-filtered by Codex itself — ambiguous once two agents share a cwd)
///
/// `yolo` adds `--dangerously-bypass-approvals-and-sandbox`. Non-yolo dev
/// sessions pass no approval flags, inheriting Codex's interactive defaults.
/// `WSX_CODEX_MODEL` (trimmed, non-empty) adds `-m <model>`.
///
/// Codex has no `--append-system-prompt`. Instruction injection (doctrine /
/// rename / custom) rides on `-c developer_instructions=<toml string>`, which
/// Codex renders as the first developer-role message — ahead of its own
/// instructions and of the user-role message carrying AGENTS.md. A second
/// override, `project_doc_fallback_filenames=["CLAUDE.md"]`, lets Codex read a
/// repo's `CLAUDE.md` when it has no `AGENTS.md`. Nothing is written to the
/// worktree.
///
/// Both overrides are **Fresh-only**: `codex resume --last` restores the
/// session's stored config and silently ignores `-c` for these two keys
/// (verified against codex-cli 0.146.0). A resumed session already carries the
/// doctrine in its history from the Fresh spawn that created it.
///
/// Every spawn, resumed ones included, passes
/// `-c check_for_update_on_startup=false`: Codex's blocking "Update available"
/// dialog would otherwise hold an unattended agent at startup. Unlike the two
/// overrides above, this one *is* honored on `resume` (verified against
/// codex-cli 0.157.0). Users update Codex by running it outside wsx.
/// The `remote` arg is unused — wsx's RemoteOpts targets Claude's
/// `--remote-control`, which is unrelated to Codex's `--remote`.
pub fn build_codex_command(
    cwd: &Path,
    mode: &SpawnMode,
    _remote: crate::agent::remote_control::RemoteOpts,
) -> CommandBuilder {
    let bin = std::env::var("WSX_CODEX_BIN").unwrap_or_else(|_| "codex".to_string());
    let mut cmd = CommandBuilder::new(bin);
    cmd.cwd(cwd);
    for (k, v) in std::env::vars() {
        cmd.env(k, v);
    }

    // Codex's startup "Update available" dialog blocks input until answered,
    // stranding the injected brief behind it. Unlike the Fresh-only overrides
    // below, this key is honored on `resume` too, so it goes on every spawn.
    cmd.arg("-c");
    cmd.arg("check_for_update_on_startup=false");

    // Status reporting: developer sessions (Fresh/Continue) get `-c notify=...`
    // so Codex calls back into `wsx status from-notify` on agent-turn-complete.
    // `-c` is a global flag and is accepted before any subcommand (`resume`).
    if matches!(mode, SpawnMode::Fresh { .. } | SpawnMode::Continue { .. }) {
        let wsx_bin = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("wsx"));
        if let Some(wiring) =
            crate::agent::status::for_agent(AgentKind::Codex).spawn_wiring(&wsx_bin, false)
        {
            for arg in wiring.args {
                cmd.arg(arg);
            }
        }
    }

    // Instruction injection + project-doc fallback. `-c` is a global flag
    // accepted before any subcommand; Fresh emits no subcommand anyway.
    //
    // Argv-size ceiling: not the OS execve limit (Linux 128KB / macOS ~1MB)
    // but tmux — shared workspaces go through `wrap_in_tmux` (src/pty/tmux.rs),
    // which packs the whole child argv into one message (env goes via a
    // file, see `tmux_env`) capped by tmux's
    // MAX_IMSGSIZE (16384 bytes; measured `tmux new-session -d -- /bin/echo
    // <arg>` ok at ~16000 bytes, "command too long" at ~20000). The ~3KB
    // doctrine has headroom, and Claude/Pi pass the same composed prompt the
    // same way — but the next argv-borne prompt should know the real number.
    if matches!(mode, SpawnMode::Fresh { .. }) {
        if let Some(prompt) = compose_injected_prompt(mode) {
            cmd.arg("-c");
            cmd.arg(format!(
                "developer_instructions={}",
                toml_basic_string(&prompt)
            ));
        }
        cmd.arg("-c");
        cmd.arg(r#"project_doc_fallback_filenames=["CLAUDE.md"]"#);
    }

    let (resume, yolo) = match mode {
        SpawnMode::Fresh { yolo, .. } => (None, *yolo),
        SpawnMode::Continue {
            yolo,
            resume_session_id,
            ..
        } => (Some(resume_session_id.clone()), *yolo),
    };

    match resume {
        Some(Some(id)) => {
            cmd.arg("resume");
            cmd.arg(id);
        }
        Some(None) => {
            cmd.arg("resume");
            cmd.arg("--last");
        }
        None => {}
    }

    if yolo {
        cmd.arg("--dangerously-bypass-approvals-and-sandbox");
    }

    let model = std::env::var("WSX_CODEX_MODEL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(m) = model {
        cmd.arg("-m");
        cmd.arg(&m);
    }

    cmd
}

/// Build a `CommandBuilder` for `omp` (or whatever `WSX_OMP_BIN` points to)
/// inside `cwd`. Inherits the current process env.
///
/// Maps wsx spawn modes to oh-my-pi CLI flags:
/// - `Fresh`    → bare `omp`, plus `--model` when `WSX_OMP_MODEL` is set.
/// - `Continue` with `resume_session_id` → `--resume=<path>`. The value is
///   the session file wsx learned from omp's own terminal breadcrumb
///   (`app::session_harvest`); a value containing `/` makes omp open that
///   file directly, bypassing breadcrumb and newest-in-cwd lookup both.
/// - `Continue` otherwise → `-c`. omp's `SessionManager.continueRecent` falls
///   back to the newest session in the **cwd-encoded** session directory when
///   no terminal breadcrumb matches, and every wsx spawn is a fresh PTY with a
///   fresh terminal id — so a bare `-c` resumes this worktree's most recent
///   session. Exact for a lone omp agent; ambiguous once two share a worktree,
///   which is what the recorded path fixes.
///
/// Yolo maps to `--approval-mode yolo` rather than the equivalent
/// `--auto-approve` because it is the same knob as omp's persistent
/// `tools.approvalMode` setting, so a wsx yolo workspace and a user-configured
/// yolo session are visibly the same state. Non-yolo sessions pass **no**
/// approval flag at all, inheriting whatever the user configured — wsx should
/// not silently downgrade a harness's interactive defaults.
///
/// omp is the only harness besides Claude that supports both
/// `--append-system-prompt` and `--add-dir`, so instruction injection and
/// related-repo context both go through real flags — no AGENTS.md rewriting
/// (Hermes) and no `-c` config overrides (Codex).
///
/// Skills and slash commands ride on a config overlay. omp's Claude discovery
/// provider can load `~/.claude/skills/*/SKILL.md`, `~/.claude/commands/*.md`
/// and Claude marketplace plugins, but since omp 18 every Claude user-level
/// source is **off by default** (`skills.enableClaudeUser`,
/// `commands.enableClaudeUser`, and the `enabledProviders` list), which hides
/// the skills `wsx setup install-skill` writes, the user's pinned commands and
/// plugin skills like superpowers. The spawn path writes a wsx-owned overlay
/// (see `agent::omp_config`) and passes it here as `config_overlay`, emitted
/// as `--config <path>` so it applies to this run only. `None` (overlay write
/// failed) launches omp without it.
///
/// There is deliberately no `WSX_OMP_PROVIDER`: omp documents `--provider` as
/// legacy and accepts `provider/id` in `--model`, so `WSX_OMP_MODEL` covers
/// both.
pub fn build_omp_command(
    cwd: &Path,
    mode: &SpawnMode,
    _remote: crate::agent::remote_control::RemoteOpts,
    config_overlay: Option<&Path>,
) -> CommandBuilder {
    let bin = std::env::var("WSX_OMP_BIN").unwrap_or_else(|_| "omp".to_string());
    let mut cmd = CommandBuilder::new(bin);
    cmd.cwd(cwd);
    for (k, v) in std::env::vars() {
        cmd.env(k, v);
    }

    let (doctrine, rename_prompt, custom, add_dirs, resume, yolo) = match mode {
        SpawnMode::Continue {
            custom_instructions,
            doctrine,
            additional_dirs,
            yolo,
            resume_session_id,
        } => (
            doctrine.clone(),
            None,
            custom_instructions.clone(),
            additional_dirs.clone(),
            Some(resume_session_id.clone()),
            *yolo,
        ),
        SpawnMode::Fresh {
            rename_ctx,
            custom_instructions,
            doctrine,
            additional_dirs,
            yolo,
            pin_session_id: _,
        } => {
            let rename_mode =
                std::env::var("WSX_RENAME_MODE").unwrap_or_else(|_| "claude".to_string());
            let rp = match rename_ctx {
                Some(ctx) if rename_mode == "claude" => Some(render_rename_system_prompt_pi(
                    &ctx.current_branch,
                    &ctx.branch_prefix,
                    &ctx.repo_name,
                    &ctx.current_slug,
                )),
                _ => None,
            };
            (
                doctrine.clone(),
                rp,
                custom_instructions.clone(),
                additional_dirs.clone(),
                None,
                *yolo,
            )
        }
    };

    if let Some(overlay) = config_overlay {
        cmd.arg("--config");
        cmd.arg(overlay);
    }

    for dir in &add_dirs {
        cmd.arg("--add-dir");
        cmd.arg(dir);
    }

    match &resume {
        // Resume restores the session's stored model and approval config, so
        // re-asserting `--model` here would fight the session's own choice.
        // `--resume=<value>` in one token: omp splices an `=` value in as the
        // next argument itself, and a separate token could be mistaken for a
        // message if the flag were ever made optional-valued.
        Some(Some(path)) => {
            cmd.arg(format!("--resume={path}"));
        }
        Some(None) => {
            cmd.arg("-c");
        }
        None => {}
    }
    if resume.is_none()
        && let Some(model) = std::env::var("WSX_OMP_MODEL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    {
        // Empty/whitespace reads as unset: a shell expands `export FOO=$UNSET`
        // to "", and `--model ""` leaves omp with no resolvable model.
        cmd.arg("--model");
        cmd.arg(&model);
    }

    if yolo {
        cmd.arg("--approval-mode");
        cmd.arg("yolo");
    }

    let parts: Vec<String> = [doctrine, rename_prompt, custom]
        .into_iter()
        .flatten()
        .collect();
    if !parts.is_empty() {
        cmd.arg("--append-system-prompt");
        cmd.arg(parts.join("\n\n"));
    }

    cmd
}

/// Build a `CommandBuilder` for Google's Antigravity CLI (`agy`, or whatever
/// `WSX_AGY_BIN` points to) inside `cwd`. Inherits the current process env.
///
/// agy shows a modal "Do you trust this folder?" dialog in any directory not
/// under a `trustedWorkspaces` entry, and keystrokes injected there are eaten
/// by the list widget. `--settings` applies settings for this run only (never
/// saved), so trusting the worktree and its related repos there skips the
/// dialog without growing the user's persisted trust list.
///
/// Instructions (doctrine, rename hint, custom text) are not flags: agy has
/// no `--append-system-prompt`, so `prepare_agy_workspace` writes them into a
/// wsx-owned always-on rule file before the spawn.
pub fn build_agy_command(
    cwd: &Path,
    mode: &SpawnMode,
    _remote: crate::agent::remote_control::RemoteOpts,
) -> CommandBuilder {
    let bin = std::env::var("WSX_AGY_BIN").unwrap_or_else(|_| "agy".to_string());
    let mut cmd = CommandBuilder::new(bin);
    cmd.cwd(cwd);
    for (k, v) in std::env::vars() {
        cmd.env(k, v);
    }

    let (add_dirs, resume, yolo) = match mode {
        SpawnMode::Continue {
            additional_dirs,
            yolo,
            resume_session_id,
            ..
        } => (additional_dirs, Some(resume_session_id.as_deref()), *yolo),
        SpawnMode::Fresh {
            additional_dirs,
            yolo,
            ..
        } => (additional_dirs, None, *yolo),
    };

    // agy compares trust against its resolved cwd (`/var` -> `/private/var`
    // on macOS), so a symlinked spelling would leave the dialog up.
    let trusted: Vec<String> = std::iter::once(cwd)
        .chain(add_dirs.iter().map(|d| d.as_path()))
        .map(|p| {
            std::fs::canonicalize(p)
                .unwrap_or_else(|_| p.to_path_buf())
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    cmd.arg("--settings");
    cmd.arg(serde_json::json!({ "trustedWorkspaces": trusted }).to_string());

    for dir in add_dirs {
        cmd.arg("--add-dir");
        cmd.arg(dir);
    }

    match resume {
        // `-c` resumes the most recent conversation for this cwd, and starts
        // fresh when there is none, so it is safe on a never-used worktree.
        Some(Some(id)) => {
            cmd.arg("--conversation");
            cmd.arg(id);
        }
        Some(None) => {
            cmd.arg("-c");
        }
        None => {
            // A resumed conversation keeps its own model; only pick one fresh.
            if let Some(model) = std::env::var("WSX_AGY_MODEL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            {
                cmd.arg("--model");
                cmd.arg(model);
            }
        }
    }

    if yolo {
        cmd.arg("--dangerously-skip-permissions");
    }

    cmd
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::EnvGuard;
    use std::path::PathBuf;

    #[test]
    fn system_prompt_combines_rename_and_custom() {
        // The rename block only renders when WSX_RENAME_MODE is unset or
        // "claude"; hold the env lock so a parallel test setting it to "wsx"
        // can't race this assertion.
        let mut env = EnvGuard::new();
        env.remove("WSX_RENAME_MODE");
        let ctx = RenameContext {
            current_branch: "wsx/bold-fern".into(),
            branch_prefix: "wsx".into(),
            repo_name: "myrepo".into(),
            current_slug: "bold-fern".into(),
        };
        let mode = SpawnMode::Fresh {
            rename_ctx: Some(ctx),
            custom_instructions: Some("Use tabs not spaces".into()),
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        };
        let cwd = std::path::PathBuf::from(".");
        let cmd = build_claude_command(
            &cwd,
            &mode,
            crate::agent::remote_control::RemoteOpts::disabled(),
        );
        let argv = cmd.get_argv();
        let idx = argv
            .iter()
            .position(|a| a == std::ffi::OsStr::new("--append-system-prompt"))
            .expect("--append-system-prompt should be present");
        let prompt = argv
            .get(idx + 1)
            .expect("system prompt value should follow")
            .to_string_lossy();
        assert!(
            prompt.contains("wsx workspace rename 'myrepo' 'bold-fern'"),
            "rename block missing"
        );
        assert!(
            prompt.contains("Use tabs not spaces"),
            "custom instructions missing"
        );
        let rename_pos = prompt.find("wsx workspace rename").unwrap();
        let custom_pos = prompt.find("Use tabs not spaces").unwrap();
        assert!(
            custom_pos > rename_pos,
            "custom instructions must come after rename block"
        );
    }

    #[test]
    fn toml_basic_string_wraps_and_escapes() {
        assert_eq!(toml_basic_string(""), "\"\"");
        assert_eq!(toml_basic_string("hello"), "\"hello\"");
        assert_eq!(toml_basic_string("say \"hi\""), "\"say \\\"hi\\\"\"");
        assert_eq!(toml_basic_string("a\\b"), "\"a\\\\b\"");
        assert_eq!(toml_basic_string("a\nb"), "\"a\\nb\"");
        assert_eq!(toml_basic_string("a\tb"), "\"a\\tb\"");
        assert_eq!(toml_basic_string("a\rb"), "\"a\\rb\"");
        assert_eq!(toml_basic_string("a\u{1}b"), "\"a\\u0001b\"");
        assert_eq!(toml_basic_string("a\u{7f}b"), "\"a\\u007Fb\"");
    }

    /// The whole reason this helper exists: an unquoted value that parses as a
    /// TOML non-string makes `codex -c` refuse to launch with
    /// "invalid type: boolean `true`, expected a string".
    #[test]
    fn toml_basic_string_quotes_values_that_would_parse_as_non_strings() {
        assert_eq!(toml_basic_string("true"), "\"true\"");
        assert_eq!(toml_basic_string("123"), "\"123\"");
        assert_eq!(toml_basic_string("[1, 2]"), "\"[1, 2]\"");
    }

    /// Markdown doctrine text must survive verbatim apart from the escapes.
    #[test]
    fn toml_basic_string_preserves_markdown_punctuation() {
        let encoded = toml_basic_string("## Doctrine\n\n- run `wsx status set` — now");
        assert_eq!(encoded, "\"## Doctrine\\n\\n- run `wsx status set` — now\"");
    }

    #[test]
    fn continue_with_recorded_session_id_resumes_by_id_not_continue() {
        let mode = SpawnMode::Continue {
            custom_instructions: Some("Use ruff".into()),
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            resume_session_id: Some("656c166a-911b-4375-9db9-007b8456f3e3".into()),
        };
        let cwd = std::path::PathBuf::from(".");
        let cmd = build_claude_command(
            &cwd,
            &mode,
            crate::agent::remote_control::RemoteOpts::disabled(),
        );
        let argv: Vec<String> = cmd
            .get_argv()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let idx = argv
            .iter()
            .position(|a| a == "--resume")
            .expect("expected --resume");
        assert_eq!(argv[idx + 1], "656c166a-911b-4375-9db9-007b8456f3e3");
        assert!(
            !argv.iter().any(|a| a == "--continue"),
            "--resume and --continue are mutually exclusive: {argv:?}"
        );
        // Everything else Continue carries still rides along.
        assert!(argv.iter().any(|a| a == "--append-system-prompt"));
        assert!(argv.iter().any(|a| a == "--settings"));
    }

    #[test]
    fn system_prompt_continue_passes_custom_only() {
        let mode = SpawnMode::Continue {
            custom_instructions: Some("Use ruff".into()),
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            resume_session_id: None,
        };
        let cwd = std::path::PathBuf::from(".");
        let cmd = build_claude_command(
            &cwd,
            &mode,
            crate::agent::remote_control::RemoteOpts::disabled(),
        );
        let argv = cmd.get_argv();
        assert!(argv.iter().any(|a| a == std::ffi::OsStr::new("--continue")));
        let idx = argv
            .iter()
            .position(|a| a == std::ffi::OsStr::new("--append-system-prompt"))
            .expect("--append-system-prompt should be present");
        let prompt = argv.get(idx + 1).unwrap().to_string_lossy();
        assert!(prompt.contains("Use ruff"));
        assert!(
            !prompt.contains("wsx workspace rename"),
            "rename should not appear on Continue"
        );
    }

    #[test]
    fn rename_mode_pre_authorizes_wsx_workspace_rename_tool() {
        let mut env = EnvGuard::new();
        env.remove("WSX_RENAME_MODE");
        let ctx = RenameContext {
            current_branch: "wsx/bold-fern".into(),
            branch_prefix: "wsx".into(),
            repo_name: "myrepo".into(),
            current_slug: "bold-fern".into(),
        };
        let mode = SpawnMode::Fresh {
            rename_ctx: Some(ctx),
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        };
        let cwd = std::path::PathBuf::from(".");
        let cmd = build_claude_command(
            &cwd,
            &mode,
            crate::agent::remote_control::RemoteOpts::disabled(),
        );
        let argv = cmd.get_argv();
        let idx = argv
            .iter()
            .position(|a| a == std::ffi::OsStr::new("--allowedTools"))
            .expect("--allowedTools should be present when rename_ctx is set and yolo=false");
        let value = argv
            .get(idx + 1)
            .expect("value should follow --allowedTools")
            .to_string_lossy();
        assert_eq!(
            value, "Bash(wsx workspace rename:*)",
            "expected wsx-workspace-rename pre-authorization, got: {value}"
        );
    }

    #[test]
    fn system_prompt_omitted_when_nothing_to_say() {
        let mode = SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        };
        let cwd = std::path::PathBuf::from(".");
        let cmd = build_claude_command(
            &cwd,
            &mode,
            crate::agent::remote_control::RemoteOpts::disabled(),
        );
        let argv = cmd.get_argv();
        assert!(
            !argv
                .iter()
                .any(|a| a == std::ffi::OsStr::new("--append-system-prompt"))
        );
        assert!(!argv.iter().any(|a| a == std::ffi::OsStr::new("--continue")));
    }

    #[test]
    fn yolo_fresh_emits_skip_permissions() {
        let mode = SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: true,
            pin_session_id: None,
        };
        let cwd = std::path::PathBuf::from(".");
        let cmd = build_claude_command(
            &cwd,
            &mode,
            crate::agent::remote_control::RemoteOpts::disabled(),
        );
        let argv = cmd.get_argv();
        assert!(
            argv.iter()
                .any(|a| a == std::ffi::OsStr::new("--dangerously-skip-permissions")),
            "expected --dangerously-skip-permissions for yolo Fresh"
        );
    }

    #[test]
    fn yolo_continue_emits_skip_permissions() {
        let mode = SpawnMode::Continue {
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: true,
            resume_session_id: None,
        };
        let cwd = std::path::PathBuf::from(".");
        let cmd = build_claude_command(
            &cwd,
            &mode,
            crate::agent::remote_control::RemoteOpts::disabled(),
        );
        let argv = cmd.get_argv();
        assert!(argv.iter().any(|a| a == std::ffi::OsStr::new("--continue")));
        assert!(
            argv.iter()
                .any(|a| a == std::ffi::OsStr::new("--dangerously-skip-permissions")),
            "expected --dangerously-skip-permissions for yolo Continue"
        );
    }

    #[test]
    fn non_yolo_fresh_omits_skip_permissions() {
        let mode = SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        };
        let cwd = std::path::PathBuf::from(".");
        let cmd = build_claude_command(
            &cwd,
            &mode,
            crate::agent::remote_control::RemoteOpts::disabled(),
        );
        let argv = cmd.get_argv();
        assert!(
            !argv
                .iter()
                .any(|a| a == std::ffi::OsStr::new("--dangerously-skip-permissions")),
            "non-yolo Fresh must not emit skip-permissions"
        );
    }

    #[test]
    fn rename_prompt_includes_current_branch_and_prefix() {
        let p = render_rename_system_prompt("wsx/bold-fern", "wsx", "myrepo", "bold-fern");
        assert!(p.contains("`wsx/bold-fern`"));
        assert!(p.contains("wsx workspace rename 'myrepo' 'bold-fern' <slug>"));
        // No "Keep the prefix" constraint — wsx handles that automatically.
        assert!(!p.contains("Keep the `wsx/` prefix"));
    }

    #[test]
    fn rename_prompt_handles_empty_prefix() {
        let p = render_rename_system_prompt("bold-fern", "", "myrepo", "bold-fern");
        assert!(p.contains("`bold-fern`"));
        assert!(p.contains("wsx workspace rename 'myrepo' 'bold-fern' <slug>"));
    }

    #[test]
    fn render_rename_prompt_hermes_includes_branch_and_prefix() {
        let prompt = super::render_rename_system_prompt_hermes(
            "wsx/bold-fern",
            "wsx",
            "myrepo",
            "bold-fern",
        );
        assert!(prompt.contains("wsx workspace rename 'myrepo' 'bold-fern'"));
        // No "Keep the prefix" constraint — wsx handles that automatically.
        assert!(!prompt.contains("Keep the `wsx/` prefix"));
    }

    #[test]
    fn render_rename_prompt_hermes_handles_empty_prefix() {
        let prompt =
            super::render_rename_system_prompt_hermes("bold-fern", "", "myrepo", "bold-fern");
        assert!(prompt.contains("wsx workspace rename 'myrepo' 'bold-fern'"));
        assert!(
            !prompt.contains("//"),
            "prompt should not contain double-slash: {prompt}"
        );
    }

    #[test]
    fn render_rename_prompt_hermes_matches_pi_today() {
        let hermes = super::render_rename_system_prompt_hermes("wsx/x", "wsx", "myrepo", "x");
        let pi = super::render_rename_system_prompt_pi("wsx/x", "wsx", "myrepo", "x");
        assert_eq!(hermes, pi, "drift between hermes and pi rename prompts");
    }

    #[test]
    fn fresh_mode_emits_status_hooks_via_settings() {
        let cwd = PathBuf::from(".");
        let mode = SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        };
        let cmd = build_claude_command(
            &cwd,
            &mode,
            crate::agent::remote_control::RemoteOpts::disabled(),
        );
        let argv = cmd.get_argv();
        let idx = argv
            .iter()
            .position(|a| a == std::ffi::OsStr::new("--settings"))
            .expect("Fresh mode should emit --settings for status hooks");
        let value = argv
            .get(idx + 1)
            .expect("expected JSON value after --settings")
            .to_string_lossy();
        let v: serde_json::Value =
            serde_json::from_str(&value).expect("--settings value should be valid JSON");
        assert!(
            v["hooks"]["Stop"].is_array(),
            "expected hooks.Stop array, got: {v}"
        );
        assert!(
            v["hooks"]["UserPromptSubmit"].is_array(),
            "expected hooks.UserPromptSubmit array, got: {v}"
        );
        // fastMode must NOT be set for developer-agent spawns
        assert!(
            v.get("fastMode").is_none(),
            "Fresh mode must not set fastMode, got: {v}"
        );
    }

    #[test]
    fn continue_mode_emits_status_hooks_via_settings() {
        let cwd = PathBuf::from(".");
        let mode = SpawnMode::Continue {
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            resume_session_id: None,
        };
        let cmd = build_claude_command(
            &cwd,
            &mode,
            crate::agent::remote_control::RemoteOpts::disabled(),
        );
        let argv = cmd.get_argv();
        let idx = argv
            .iter()
            .position(|a| a == std::ffi::OsStr::new("--settings"))
            .expect("Continue mode should emit --settings for status hooks");
        let value = argv
            .get(idx + 1)
            .expect("expected JSON value after --settings")
            .to_string_lossy();
        let v: serde_json::Value =
            serde_json::from_str(&value).expect("--settings value should be valid JSON");
        assert!(
            v["hooks"]["Stop"].is_array(),
            "expected hooks.Stop array, got: {v}"
        );
        assert!(
            v["hooks"]["UserPromptSubmit"].is_array(),
            "expected hooks.UserPromptSubmit array, got: {v}"
        );
        // fastMode must NOT be set for developer-agent spawns
        assert!(
            v.get("fastMode").is_none(),
            "Continue mode must not set fastMode, got: {v}"
        );
    }

    #[test]
    fn build_claude_command_appends_remote_control_when_enabled() {
        let cwd = PathBuf::from(".");
        let mode = SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        };
        let opts = crate::agent::remote_control::RemoteOpts {
            enabled: true,
            sandbox: false,
        };
        let cmd = build_claude_command(&cwd, &mode, opts);
        let argv = cmd.get_argv();
        assert!(
            argv.iter()
                .any(|a| a == std::ffi::OsStr::new("--remote-control")),
            "expected --remote-control flag, argv: {argv:?}"
        );
        assert!(
            !argv.iter().any(|a| a == std::ffi::OsStr::new("--sandbox")),
            "expected no --sandbox flag, argv: {argv:?}"
        );
    }

    #[test]
    fn build_claude_command_appends_sandbox_when_enabled() {
        let cwd = PathBuf::from(".");
        let mode = SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        };
        let opts = crate::agent::remote_control::RemoteOpts {
            enabled: true,
            sandbox: true,
        };
        let cmd = build_claude_command(&cwd, &mode, opts);
        let argv = cmd.get_argv();
        assert!(
            argv.iter()
                .any(|a| a == std::ffi::OsStr::new("--remote-control"))
        );
        assert!(argv.iter().any(|a| a == std::ffi::OsStr::new("--sandbox")));
    }

    #[test]
    fn build_claude_command_omits_remote_control_when_disabled() {
        let cwd = PathBuf::from(".");
        let mode = SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        };
        let cmd = build_claude_command(
            &cwd,
            &mode,
            crate::agent::remote_control::RemoteOpts::disabled(),
        );
        let argv = cmd.get_argv();
        assert!(
            !argv
                .iter()
                .any(|a| a == std::ffi::OsStr::new("--remote-control")),
            "expected no --remote-control flag, argv: {argv:?}"
        );
        assert!(!argv.iter().any(|a| a == std::ffi::OsStr::new("--sandbox")));
    }

    #[test]
    fn build_claude_command_emits_add_dir_per_related_path() {
        let cwd = PathBuf::from("/tmp/test");
        let mode = SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![
                PathBuf::from("/work/frontend"),
                PathBuf::from("/work/marketing"),
            ],
            yolo: false,
            pin_session_id: None,
        };
        let cmd = build_claude_command(
            &cwd,
            &mode,
            crate::agent::remote_control::RemoteOpts::disabled(),
        );
        let args: Vec<String> = cmd
            .get_argv()
            .iter()
            .map(|s| s.to_string_lossy().to_string())
            .collect();
        // Two pairs of (--add-dir, <path>) in order.
        let positions: Vec<usize> = args
            .iter()
            .enumerate()
            .filter(|(_, a)| *a == "--add-dir")
            .map(|(i, _)| i)
            .collect();
        assert_eq!(
            positions.len(),
            2,
            "expected two --add-dir flags; got: {args:?}"
        );
        assert_eq!(args[positions[0] + 1], "/work/frontend");
        assert_eq!(args[positions[1] + 1], "/work/marketing");
    }

    #[test]
    fn build_claude_command_omits_add_dir_when_no_related() {
        let cwd = PathBuf::from("/tmp/test");
        let mode = SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        };
        let cmd = build_claude_command(
            &cwd,
            &mode,
            crate::agent::remote_control::RemoteOpts::disabled(),
        );
        let args: Vec<String> = cmd
            .get_argv()
            .iter()
            .map(|s| s.to_string_lossy().to_string())
            .collect();
        assert!(!args.iter().any(|a| a == "--add-dir"), "got: {args:?}");
    }

    fn pi_argv(mode: &SpawnMode) -> Vec<String> {
        let cmd = build_pi_command(
            Path::new("."),
            mode,
            crate::agent::remote_control::RemoteOpts::disabled(),
            None,
        );
        cmd.get_argv()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn pi_loads_the_session_extension_and_passes_the_wsx_binary() {
        let ext = std::path::PathBuf::from("/state/wsx/pi-session-report.ts");
        let cmd = build_pi_command(
            Path::new("."),
            &SpawnMode::Fresh {
                rename_ctx: None,
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                pin_session_id: None,
            },
            crate::agent::remote_control::RemoteOpts::disabled(),
            Some(&ext),
        );
        let argv: Vec<String> = cmd
            .get_argv()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        let i = argv.iter().position(|a| a == "-e").expect("-e");
        assert_eq!(argv[i + 1], ext.to_string_lossy());
        let has_bin = cmd
            .iter_extra_env_as_str()
            .any(|(k, v)| k == crate::agent::pi_extension::WSX_BIN_ENV && !v.is_empty());
        assert!(has_bin, "WSX_BIN must reach the extension");
        // Without an extension neither appears.
        let argv = pi_argv(&SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        });
        assert!(!argv.iter().any(|a| a == "-e"));
    }

    #[test]
    fn pi_fresh_with_pinned_id_passes_session_id_and_model_flags() {
        let mut env = EnvGuard::new();
        env.set("WSX_PI_MODEL", "claude-sonnet-4-5");
        let argv = pi_argv(&SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: Some("deadbeefcafe".into()),
        });
        let idx = argv
            .iter()
            .position(|a| a == "--session-id")
            .expect("--session-id");
        assert_eq!(argv[idx + 1], "deadbeefcafe");
        assert!(!argv.iter().any(|a| a == "--continue"), "{argv:?}");
        assert!(
            argv.iter().any(|a| a == "--model"),
            "a pinned fresh spawn is still a new session: {argv:?}"
        );
    }

    #[test]
    fn pi_continue_with_recorded_id_uses_session_id_not_continue() {
        let mut env = EnvGuard::new();
        env.set("WSX_PI_MODEL", "claude-sonnet-4-5");
        let argv = pi_argv(&SpawnMode::Continue {
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            resume_session_id: Some("deadbeefcafe".into()),
        });
        let idx = argv
            .iter()
            .position(|a| a == "--session-id")
            .expect("--session-id");
        assert_eq!(argv[idx + 1], "deadbeefcafe");
        assert!(
            !argv.iter().any(|a| a == "--continue"),
            "pi rejects --session-id together with --continue: {argv:?}"
        );
        assert!(
            !argv.iter().any(|a| a == "--model"),
            "a resume keeps the session's own model: {argv:?}"
        );
    }

    #[test]
    fn pi_continue_without_recorded_id_keeps_continue() {
        let argv = pi_argv(&SpawnMode::Continue {
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            resume_session_id: None,
        });
        assert!(argv.iter().any(|a| a == "--continue"), "{argv:?}");
        assert!(!argv.iter().any(|a| a == "--session-id"), "{argv:?}");
    }

    // All branches in one test: env vars are process-global and the function
    // reads them at call time, so splitting these into separate #[test] fns
    // would only race within ENV_LOCK anyway. EnvGuard restores values on
    // drop, so panicking assertions can't leak state into other tests.
    #[test]
    fn build_pi_command_passes_model_selection() {
        let cwd = PathBuf::from(".");
        let mode = SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        };

        let argv_of = |env: &mut EnvGuard, mode: &SpawnMode| -> Vec<String> {
            let _ = env;
            let cmd = build_pi_command(
                &cwd,
                mode,
                crate::agent::remote_control::RemoteOpts::disabled(),
                None,
            );
            cmd.get_argv()
                .iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect()
        };

        // 1. Default (no env vars) → no model flags; pi uses its own config
        {
            let mut env = EnvGuard::new();
            env.remove("WSX_PI_MODEL");
            env.remove("WSX_PI_PROVIDER");
            let argv = argv_of(&mut env, &mode);
            assert!(!argv.iter().any(|a| a == "--models"), "argv: {argv:?}");
            assert!(!argv.iter().any(|a| a == "--provider"), "argv: {argv:?}");
            assert!(!argv.iter().any(|a| a == "--model"), "argv: {argv:?}");
        }

        // 2. WSX_PI_PROVIDER set → --models "<provider>/*"
        {
            let mut env = EnvGuard::new();
            env.remove("WSX_PI_MODEL");
            env.set("WSX_PI_PROVIDER", "anthropic");
            let argv = argv_of(&mut env, &mode);
            let models_idx = argv.iter().position(|a| a == "--models").unwrap();
            assert_eq!(argv[models_idx + 1], "anthropic/*");
        }

        // 3. WSX_PI_MODEL set → --model <value>, with --provider also forwarded
        {
            let mut env = EnvGuard::new();
            env.set("WSX_PI_PROVIDER", "anthropic");
            env.set("WSX_PI_MODEL", "deepseek/deepseek-v4-pro");
            let argv = argv_of(&mut env, &mode);
            let model_idx = argv.iter().position(|a| a == "--model").unwrap();
            assert_eq!(argv[model_idx + 1], "deepseek/deepseek-v4-pro");
            let provider_idx = argv.iter().position(|a| a == "--provider").unwrap();
            assert_eq!(argv[provider_idx + 1], "anthropic");
            assert!(!argv.iter().any(|a| a == "--models"), "argv: {argv:?}");
        }

        // 4. Empty/whitespace env values → treated as unset, no model flags
        {
            let mut env = EnvGuard::new();
            env.set("WSX_PI_MODEL", "   ");
            env.set("WSX_PI_PROVIDER", "");
            let argv = argv_of(&mut env, &mode);
            assert!(!argv.iter().any(|a| a == "--models"), "argv: {argv:?}");
            assert!(!argv.iter().any(|a| a == "--model"), "argv: {argv:?}");
            assert!(!argv.iter().any(|a| a == "--provider"), "argv: {argv:?}");
        }

        // 5. Continue mode → no model/provider flags at all (pi reuses session)
        {
            let mut env = EnvGuard::new();
            env.set("WSX_PI_PROVIDER", "anthropic");
            env.set("WSX_PI_MODEL", "claude-opus-4-7");
            let cont_mode = SpawnMode::Continue {
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                resume_session_id: None,
            };
            let argv = argv_of(&mut env, &cont_mode);
            assert!(argv.iter().any(|a| a == "--continue"), "argv: {argv:?}");
            assert!(!argv.iter().any(|a| a == "--model"), "argv: {argv:?}");
            assert!(!argv.iter().any(|a| a == "--models"), "argv: {argv:?}");
            assert!(!argv.iter().any(|a| a == "--provider"), "argv: {argv:?}");
        }
    }

    mod hermes_compose {
        fn rename_ctx() -> super::RenameContext {
            super::RenameContext {
                current_branch: "wsx/bold-fern".into(),
                branch_prefix: "wsx".into(),
                repo_name: "myrepo".into(),
                current_slug: "bold-fern".into(),
            }
        }

        #[test]
        fn fresh_with_rename_returns_rename_text() {
            let mode = super::SpawnMode::Fresh {
                rename_ctx: Some(rename_ctx()),
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                pin_session_id: None,
            };
            let result = super::compose_injected_prompt(&mode).expect("expected Some");
            assert!(result.contains("wsx workspace rename 'myrepo' 'bold-fern'"));
        }

        #[test]
        fn fresh_with_rename_and_custom_combines_both() {
            let mode = super::SpawnMode::Fresh {
                rename_ctx: Some(rename_ctx()),
                custom_instructions: Some("Use ruff.".into()),
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                pin_session_id: None,
            };
            let result = super::compose_injected_prompt(&mode).expect("expected Some");
            assert!(result.contains("wsx workspace rename"));
            assert!(result.contains("Use ruff."));
            let rename_pos = result.find("wsx workspace rename").unwrap();
            let custom_pos = result.find("Use ruff.").unwrap();
            assert!(
                custom_pos > rename_pos,
                "custom should come after rename block"
            );
        }

        #[test]
        fn fresh_without_rename_returns_custom_only() {
            let mode = super::SpawnMode::Fresh {
                rename_ctx: None,
                custom_instructions: Some("Use ruff.".into()),
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                pin_session_id: None,
            };
            let result = super::compose_injected_prompt(&mode).expect("expected Some");
            assert_eq!(result, "Use ruff.");
        }

        #[test]
        fn fresh_with_nothing_returns_none() {
            let mode = super::SpawnMode::Fresh {
                rename_ctx: None,
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                pin_session_id: None,
            };
            assert!(super::compose_injected_prompt(&mode).is_none());
        }

        #[test]
        fn continue_with_custom_returns_custom() {
            let mode = super::SpawnMode::Continue {
                custom_instructions: Some("Be terse.".into()),
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                resume_session_id: None,
            };
            let result = super::compose_injected_prompt(&mode).expect("expected Some");
            assert_eq!(result, "Be terse.");
        }

        #[test]
        fn continue_without_custom_returns_none() {
            let mode = super::SpawnMode::Continue {
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                resume_session_id: None,
            };
            assert!(super::compose_injected_prompt(&mode).is_none());
        }

        #[test]
        fn hermes_prepends_doctrine_before_custom() {
            let mode = super::SpawnMode::Continue {
                custom_instructions: Some("CUSTOM_MARK".to_string()),
                doctrine: Some("DOCTRINE_MARK".to_string()),
                additional_dirs: vec![],
                yolo: false,
                resume_session_id: None,
            };
            let result = super::compose_injected_prompt(&mode).expect("expected Some");
            let dpos = result.find("DOCTRINE_MARK").expect("doctrine present");
            let cpos = result.find("CUSTOM_MARK").expect("custom present");
            assert!(dpos < cpos, "doctrine must precede custom: {result}");
            assert!(
                result.starts_with("DOCTRINE_MARK"),
                "doctrine must lead: {result}"
            );
        }
    }

    mod agy_build_command {
        fn agy_argv(mode: &super::SpawnMode) -> Vec<String> {
            super::build_agy_command(
                std::path::Path::new("/tmp/wt"),
                mode,
                crate::agent::remote_control::RemoteOpts::disabled(),
            )
            .get_argv()
            .iter()
            .map(|a| a.to_string_lossy().to_string())
            .collect()
        }

        fn fresh(yolo: bool, dirs: Vec<std::path::PathBuf>) -> super::SpawnMode {
            super::SpawnMode::Fresh {
                rename_ctx: None,
                custom_instructions: Some("CUSTOM".into()),
                doctrine: Some("DOCTRINE".into()),
                additional_dirs: dirs,
                yolo,
                pin_session_id: None,
            }
        }

        fn cont(resume: Option<&str>) -> super::SpawnMode {
            super::SpawnMode::Continue {
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                resume_session_id: resume.map(str::to_string),
            }
        }

        fn flag_value<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
            argv.windows(2)
                .find(|w| w[0] == flag)
                .map(|w| w[1].as_str())
        }

        #[test]
        fn fresh_trusts_worktree_and_related_repos_via_settings() {
            let mut env = super::EnvGuard::new();
            env.set("WSX_AGY_BIN", "agy");
            env.remove("WSX_AGY_MODEL");
            let argv = agy_argv(&fresh(false, vec!["/repos/other".into()]));
            let settings: serde_json::Value =
                serde_json::from_str(flag_value(&argv, "--settings").expect("--settings")).unwrap();
            assert_eq!(
                settings,
                serde_json::json!({"trustedWorkspaces": ["/tmp/wt", "/repos/other"]})
            );
            assert_eq!(flag_value(&argv, "--add-dir"), Some("/repos/other"));
            assert!(!argv.iter().any(|a| a == "-c" || a == "--conversation"));
            assert!(!argv.iter().any(|a| a == "--dangerously-skip-permissions"));
            assert!(!argv.iter().any(|a| a == "--model"));
            // Instructions go to the rule file, never argv.
            assert!(
                !argv
                    .iter()
                    .any(|a| a.contains("DOCTRINE") || a.contains("CUSTOM"))
            );
        }

        #[test]
        fn trusts_the_resolved_path_of_a_symlinked_worktree() {
            let mut env = super::EnvGuard::new();
            env.set("WSX_AGY_BIN", "agy");
            let tmp = tempfile::tempdir().unwrap();
            let real = tmp.path().join("real");
            std::fs::create_dir(&real).unwrap();
            let link = tmp.path().join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            let argv: Vec<String> = super::build_agy_command(
                &link,
                &fresh(false, vec![]),
                crate::agent::remote_control::RemoteOpts::disabled(),
            )
            .get_argv()
            .iter()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
            let settings: serde_json::Value =
                serde_json::from_str(flag_value(&argv, "--settings").unwrap()).unwrap();
            let want = std::fs::canonicalize(&real).unwrap();
            assert_eq!(
                settings,
                serde_json::json!({"trustedWorkspaces": [want.to_string_lossy()]})
            );
        }

        #[test]
        fn yolo_skips_permissions_and_model_env_applies_to_fresh_only() {
            let mut env = super::EnvGuard::new();
            env.set("WSX_AGY_BIN", "agy");
            env.set("WSX_AGY_MODEL", " neon ");
            let argv = agy_argv(&fresh(true, vec![]));
            assert!(argv.iter().any(|a| a == "--dangerously-skip-permissions"));
            assert_eq!(flag_value(&argv, "--model"), Some("neon"));
            let argv = agy_argv(&cont(None));
            assert!(!argv.iter().any(|a| a == "--model"), "{argv:?}");
        }

        #[test]
        fn continue_resumes_recorded_conversation_else_cwd_latest() {
            let mut env = super::EnvGuard::new();
            env.set("WSX_AGY_BIN", "agy");
            let argv = agy_argv(&cont(Some("abc-123")));
            assert_eq!(flag_value(&argv, "--conversation"), Some("abc-123"));
            assert!(!argv.iter().any(|a| a == "-c"));
            let argv = agy_argv(&cont(None));
            assert!(argv.iter().any(|a| a == "-c"), "{argv:?}");
            assert!(!argv.iter().any(|a| a == "--conversation"));
        }
    }

    mod omp_build_command {
        /// Build an omp command for `mode` with no config overlay and return
        /// its argv as lossy Strings.
        fn omp_argv(mode: &super::SpawnMode) -> Vec<String> {
            omp_argv_with_overlay(mode, None)
        }

        /// Build an omp command for `mode` with the given config overlay
        /// path and return its argv as lossy Strings.
        fn omp_argv_with_overlay(
            mode: &super::SpawnMode,
            overlay: Option<&std::path::Path>,
        ) -> Vec<String> {
            let cmd = super::build_omp_command(
                std::path::Path::new("/tmp/wt"),
                mode,
                crate::agent::remote_control::RemoteOpts::disabled(),
                overlay,
            );
            cmd.get_argv()
                .iter()
                .map(|a| a.to_string_lossy().to_string())
                .collect()
        }

        fn fresh(yolo: bool) -> super::SpawnMode {
            super::SpawnMode::Fresh {
                rename_ctx: None,
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo,
                pin_session_id: None,
            }
        }

        fn cont(yolo: bool) -> super::SpawnMode {
            super::SpawnMode::Continue {
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo,
                resume_session_id: None,
            }
        }

        #[test]
        fn fresh_is_bare_omp_with_no_approval_flags() {
            let mut env = super::EnvGuard::new();
            env.set("WSX_OMP_BIN", "omp");
            env.remove("WSX_OMP_MODEL");
            let argv = omp_argv(&fresh(false));
            assert!(
                !argv.iter().any(|a| a == "-c" || a == "--continue"),
                "fresh must not continue: {argv:?}"
            );
            assert!(
                !argv.iter().any(|a| a == "--approval-mode"),
                "a non-yolo session inherits the user's configured \
                 tools.approvalMode: {argv:?}"
            );
            assert!(
                !argv.iter().any(|a| a == "--model"),
                "no model env set: {argv:?}"
            );
            assert!(
                !argv.iter().any(|a| a == "--append-system-prompt"),
                "nothing to inject: {argv:?}"
            );
        }

        /// omp 18 hides `~/.claude` skills and commands unless the overlay
        /// re-enables them, so every spawn mode must forward it.
        #[test]
        fn config_overlay_is_passed_as_config_flag_in_every_mode() {
            let mut env = super::EnvGuard::new();
            env.set("WSX_OMP_BIN", "omp");
            env.remove("WSX_OMP_MODEL");
            let overlay = std::path::Path::new("/state/wsx/omp-config.yml");
            for mode in [fresh(false), fresh(true), cont(false), cont(true)] {
                let argv = omp_argv_with_overlay(&mode, Some(overlay));
                let i = argv
                    .iter()
                    .position(|a| a == "--config")
                    .unwrap_or_else(|| panic!("expected --config: {argv:?}"));
                assert_eq!(argv[i + 1], "/state/wsx/omp-config.yml", "{argv:?}");
                assert_eq!(
                    argv.iter().filter(|a| *a == "--config").count(),
                    1,
                    "exactly one overlay: {argv:?}"
                );
            }
        }

        /// A failed overlay write must not turn into `--config ""` or a
        /// dangling flag: omp then launches without the overlay.
        #[test]
        fn missing_config_overlay_emits_no_config_flag() {
            let mut env = super::EnvGuard::new();
            env.set("WSX_OMP_BIN", "omp");
            env.remove("WSX_OMP_MODEL");
            let argv = omp_argv(&fresh(false));
            assert!(
                !argv.iter().any(|a| a == "--config"),
                "no overlay, no flag: {argv:?}"
            );
        }

        #[test]
        fn fresh_yolo_uses_approval_mode_yolo() {
            let mut env = super::EnvGuard::new();
            env.set("WSX_OMP_BIN", "omp");
            env.remove("WSX_OMP_MODEL");
            let argv = omp_argv(&fresh(true));
            let i = argv
                .iter()
                .position(|a| a == "--approval-mode")
                .unwrap_or_else(|| panic!("expected --approval-mode: {argv:?}"));
            assert_eq!(argv[i + 1], "yolo", "{argv:?}");
        }

        #[test]
        fn continue_with_recorded_session_file_resumes_that_path() {
            let mut env = super::EnvGuard::new();
            env.set("WSX_OMP_BIN", "omp");
            env.set("WSX_OMP_MODEL", "anthropic/claude-sonnet-4-5");
            let argv = omp_argv(&super::SpawnMode::Continue {
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                resume_session_id: Some("/home/x/.omp/agent/sessions/-w/2026_abc.jsonl".into()),
            });
            assert!(
                argv.iter()
                    .any(|a| a == "--resume=/home/x/.omp/agent/sessions/-w/2026_abc.jsonl"),
                "{argv:?}"
            );
            assert!(
                !argv.iter().any(|a| a == "-c"),
                "exact path replaces -c: {argv:?}"
            );
            assert!(
                !argv.iter().any(|a| a == "--model"),
                "a resume keeps the session's own model: {argv:?}"
            );
        }

        #[test]
        fn continue_uses_dash_c() {
            let mut env = super::EnvGuard::new();
            env.set("WSX_OMP_BIN", "omp");
            env.remove("WSX_OMP_MODEL");
            let argv = omp_argv(&cont(false));
            assert!(argv.iter().any(|a| a == "-c"), "{argv:?}");
        }

        #[test]
        fn continue_yolo_still_bypasses_approvals() {
            let mut env = super::EnvGuard::new();
            env.set("WSX_OMP_BIN", "omp");
            env.remove("WSX_OMP_MODEL");
            let argv = omp_argv(&cont(true));
            assert!(argv.iter().any(|a| a == "-c"), "{argv:?}");
            let i = argv
                .iter()
                .position(|a| a == "--approval-mode")
                .unwrap_or_else(|| panic!("expected --approval-mode: {argv:?}"));
            assert_eq!(argv[i + 1], "yolo", "{argv:?}");
        }

        #[test]
        fn model_env_adds_model_flag() {
            let mut env = super::EnvGuard::new();
            env.set("WSX_OMP_BIN", "omp");
            env.set("WSX_OMP_MODEL", "anthropic/claude-opus-5");
            let argv = omp_argv(&fresh(false));
            let i = argv
                .iter()
                .position(|a| a == "--model")
                .unwrap_or_else(|| panic!("expected --model: {argv:?}"));
            assert_eq!(argv[i + 1], "anthropic/claude-opus-5", "{argv:?}");
        }

        /// `export WSX_OMP_MODEL=$UNSET` expands to "" in every POSIX shell.
        /// Emitting `--model ""` makes omp fail to resolve a model at all, so
        /// blank must read as unset.
        #[test]
        fn blank_model_env_is_treated_as_unset() {
            let mut env = super::EnvGuard::new();
            env.set("WSX_OMP_BIN", "omp");
            env.set("WSX_OMP_MODEL", "   ");
            let argv = omp_argv(&fresh(false));
            assert!(
                !argv.iter().any(|a| a == "--model"),
                "blank model env must emit no flag: {argv:?}"
            );
        }

        /// Continue restores omp's stored session config, so a model override
        /// on resume would silently fight the session's own model.
        #[test]
        fn continue_omits_the_model_flag() {
            let mut env = super::EnvGuard::new();
            env.set("WSX_OMP_BIN", "omp");
            env.set("WSX_OMP_MODEL", "anthropic/claude-opus-5");
            let argv = omp_argv(&cont(false));
            assert!(
                !argv.iter().any(|a| a == "--model"),
                "resume keeps the session's own model: {argv:?}"
            );
        }

        #[test]
        fn additional_dirs_each_get_an_add_dir_flag() {
            let mut env = super::EnvGuard::new();
            env.set("WSX_OMP_BIN", "omp");
            env.remove("WSX_OMP_MODEL");
            let argv = omp_argv(&super::SpawnMode::Fresh {
                rename_ctx: None,
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![
                    std::path::PathBuf::from("/srv/a"),
                    std::path::PathBuf::from("/srv/b"),
                ],
                yolo: false,
                pin_session_id: None,
            });
            let dirs: Vec<&String> = argv
                .iter()
                .enumerate()
                .filter(|(i, _)| *i > 0 && argv[i - 1] == "--add-dir")
                .map(|(_, a)| a)
                .collect();
            assert_eq!(dirs, vec!["/srv/a", "/srv/b"], "{argv:?}");
        }

        #[test]
        fn doctrine_rename_and_custom_compose_into_one_system_prompt() {
            let mut env = super::EnvGuard::new();
            env.set("WSX_OMP_BIN", "omp");
            env.set("WSX_RENAME_MODE", "claude");
            env.remove("WSX_OMP_MODEL");
            let argv = omp_argv(&super::SpawnMode::Fresh {
                rename_ctx: Some(super::RenameContext {
                    current_branch: "wsx/bold-fern".into(),
                    branch_prefix: "wsx".into(),
                    repo_name: "myrepo".into(),
                    current_slug: "bold-fern".into(),
                }),
                custom_instructions: Some("CUSTOM_MARK".into()),
                doctrine: Some("DOCTRINE_MARK".into()),
                additional_dirs: vec![],
                yolo: false,
                pin_session_id: None,
            });
            let i = argv
                .iter()
                .position(|a| a == "--append-system-prompt")
                .unwrap_or_else(|| panic!("expected the flag: {argv:?}"));
            let prompt = &argv[i + 1];
            assert!(
                prompt.starts_with("DOCTRINE_MARK"),
                "doctrine must lead: {prompt}"
            );
            assert!(prompt.contains("wsx workspace rename"), "{prompt}");
            assert!(prompt.contains("bold-fern"), "{prompt}");
            assert!(prompt.contains("CUSTOM_MARK"), "{prompt}");
            assert_eq!(
                argv.iter()
                    .filter(|a| *a == "--append-system-prompt")
                    .count(),
                1,
                "exactly one system-prompt flag: {argv:?}"
            );
        }

        /// `WSX_RENAME_MODE` off means wsx renames the workspace itself, so the
        /// agent must not also be told to.
        #[test]
        fn rename_prompt_is_omitted_when_rename_mode_is_not_claude() {
            let mut env = super::EnvGuard::new();
            env.set("WSX_OMP_BIN", "omp");
            env.set("WSX_RENAME_MODE", "wsx");
            env.remove("WSX_OMP_MODEL");
            let argv = omp_argv(&super::SpawnMode::Fresh {
                rename_ctx: Some(super::RenameContext {
                    current_branch: "wsx/bold-fern".into(),
                    branch_prefix: "wsx".into(),
                    repo_name: "myrepo".into(),
                    current_slug: "bold-fern".into(),
                }),
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                pin_session_id: None,
            });
            assert!(
                !argv.iter().any(|a| a == "--append-system-prompt"),
                "nothing left to inject: {argv:?}"
            );
        }
    }

    mod hermes_build_command {
        use std::ffi::OsStr;

        fn argv_strings(cmd: &portable_pty::CommandBuilder) -> Vec<String> {
            // Skip argv[0] (the binary name); callers assert on subcommand/flags.
            cmd.get_argv()
                .iter()
                .skip(1)
                .map(|s| s.to_string_lossy().into_owned())
                .collect()
        }

        fn fresh_no_rename() -> super::SpawnMode {
            super::SpawnMode::Fresh {
                rename_ctx: None,
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                pin_session_id: None,
            }
        }

        #[test]
        fn fresh_emits_chat_subcommand_only_no_source_flag() {
            // --source is never emitted: Hermes ignores it for session creation.
            let tmp = tempfile::tempdir().unwrap();
            let cmd = super::build_hermes_command(
                tmp.path(),
                &fresh_no_rename(),
                crate::agent::remote_control::RemoteOpts::disabled(),
            );
            let argv = argv_strings(&cmd);
            assert_eq!(
                argv.first().map(|s| s.as_str()),
                Some("chat"),
                "argv: {argv:?}"
            );
            assert!(
                !argv.iter().any(|a| a == "--source"),
                "--source must not be emitted; argv: {argv:?}"
            );
        }

        #[test]
        fn fresh_omits_continue_resume_and_yolo() {
            let tmp = tempfile::tempdir().unwrap();
            let cmd = super::build_hermes_command(
                tmp.path(),
                &fresh_no_rename(),
                crate::agent::remote_control::RemoteOpts::disabled(),
            );
            let argv = argv_strings(&cmd);
            assert!(!argv.iter().any(|a| a == "--continue"), "argv: {argv:?}");
            assert!(!argv.iter().any(|a| a == "--resume"), "argv: {argv:?}");
            assert!(!argv.iter().any(|a| a == "--yolo"), "argv: {argv:?}");
        }

        #[test]
        fn yolo_fresh_emits_yolo_flag() {
            let tmp = tempfile::tempdir().unwrap();
            let mode = super::SpawnMode::Fresh {
                rename_ctx: None,
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: true,
                pin_session_id: None,
            };
            let cmd = super::build_hermes_command(
                tmp.path(),
                &mode,
                crate::agent::remote_control::RemoteOpts::disabled(),
            );
            assert!(argv_strings(&cmd).iter().any(|a| a == "--yolo"));
        }

        #[test]
        fn yolo_continue_emits_yolo_flag() {
            let tmp = tempfile::tempdir().unwrap();
            let mode = super::SpawnMode::Continue {
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: true,
                resume_session_id: None,
            };
            let cmd = super::build_hermes_command(
                tmp.path(),
                &mode,
                crate::agent::remote_control::RemoteOpts::disabled(),
            );
            assert!(argv_strings(&cmd).iter().any(|a| a == "--yolo"));
        }

        #[test]
        fn no_worktree_flag_ever_emitted() {
            let tmp = tempfile::tempdir().unwrap();
            for mode in &[
                fresh_no_rename(),
                super::SpawnMode::Continue {
                    custom_instructions: None,
                    doctrine: None,
                    additional_dirs: vec![],
                    yolo: true,
                    resume_session_id: None,
                },
            ] {
                let cmd = super::build_hermes_command(
                    tmp.path(),
                    mode,
                    crate::agent::remote_control::RemoteOpts::disabled(),
                );
                let argv = argv_strings(&cmd);
                assert!(
                    !argv.iter().any(|a| a == "--worktree" || a == "-w"),
                    "should never emit --worktree; argv: {argv:?}"
                );
            }
        }

        #[test]
        fn source_never_emitted_regardless_of_path() {
            // --source is never emitted, even for paths that would previously have
            // triggered source tag emission. Session detection uses the marker file.
            let bogus = std::path::Path::new("/nonexistent/path/for/canonicalize");
            let cmd = super::build_hermes_command(
                bogus,
                &fresh_no_rename(),
                crate::agent::remote_control::RemoteOpts::disabled(),
            );
            let argv = argv_strings(&cmd);
            assert!(
                !argv.iter().any(|a| a == "--source"),
                "expected --source absent; argv: {argv:?}"
            );
            assert_eq!(argv.first().map(|s| s.as_str()), Some("chat"));
        }

        #[test]
        fn continue_without_prior_session_omits_resume() {
            let tmp = tempfile::tempdir().unwrap();
            let cwd = tempfile::tempdir().unwrap();
            let mut env = super::EnvGuard::new();
            env.set("HOME", tmp.path().to_string_lossy().as_ref());
            let mode = super::SpawnMode::Continue {
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                resume_session_id: None,
            };
            let cmd = super::build_hermes_command(
                cwd.path(),
                &mode,
                crate::agent::remote_control::RemoteOpts::disabled(),
            );
            let argv = argv_strings(&cmd);
            assert!(!argv.iter().any(|a| a == "--resume"), "argv: {argv:?}");
            assert!(!argv.iter().any(|a| a == "--continue"), "argv: {argv:?}");
        }

        #[test]
        fn continue_with_prior_session_passes_resume_id() {
            let home = tempfile::tempdir().unwrap();
            let cwd = tempfile::tempdir().unwrap();
            // Seed .git/info structure and a marker file for cwd.
            std::fs::create_dir_all(cwd.path().join(".git/info")).unwrap();
            // Write marker with timestamp 1000.0
            std::fs::write(cwd.path().join(".git/info/wsx-hermes-spawn-at"), "1000.0\n").unwrap();

            let hermes_dir = home.path().join(".hermes");
            std::fs::create_dir_all(&hermes_dir).unwrap();
            let db_path = hermes_dir.join("state.db");
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, source TEXT NOT NULL, started_at REAL NOT NULL);",
            ).unwrap();
            conn.execute(
                "INSERT INTO sessions (id, source, started_at) VALUES ('session-abc', 'cli', 1234.5);",
                [],
            ).unwrap();
            drop(conn);

            let mut env = super::EnvGuard::new();
            env.set("HOME", home.path().to_string_lossy().as_ref());
            let mode = super::SpawnMode::Continue {
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                resume_session_id: None,
            };
            let cmd = super::build_hermes_command(
                cwd.path(),
                &mode,
                crate::agent::remote_control::RemoteOpts::disabled(),
            );
            let argv = argv_strings(&cmd);
            let idx = argv
                .iter()
                .position(|a| a == "--resume")
                .expect("expected --resume");
            assert_eq!(argv[idx + 1], "session-abc");
        }

        #[test]
        fn continue_with_cached_session_id_uses_cached_value() {
            // Marker file has session_id="session-cached". DB has two sessions:
            // "session-cached" (older, started_at=1100.0) and "session-newer"
            // (newer, started_at=1500.0). The cached id must win over the newer
            // time-based result.
            let home = tempfile::tempdir().unwrap();
            let cwd = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(cwd.path().join(".git/info")).unwrap();
            // Write marker with start_ts=1000.0 AND cached session_id.
            std::fs::write(
                cwd.path().join(".git/info/wsx-hermes-spawn-at"),
                "1000.0\nsession-cached\n",
            )
            .unwrap();

            let hermes_dir = home.path().join(".hermes");
            std::fs::create_dir_all(&hermes_dir).unwrap();
            let db_path = hermes_dir.join("state.db");
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, source TEXT NOT NULL, started_at REAL NOT NULL);",
            ).unwrap();
            conn.execute(
                "INSERT INTO sessions (id, source, started_at) VALUES ('session-cached', 'cli', 1100.0);",
                [],
            ).unwrap();
            conn.execute(
                "INSERT INTO sessions (id, source, started_at) VALUES ('session-newer', 'cli', 1500.0);",
                [],
            ).unwrap();
            drop(conn);

            let mut env = super::EnvGuard::new();
            env.set("HOME", home.path().to_string_lossy().as_ref());
            let mode = super::SpawnMode::Continue {
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                resume_session_id: None,
            };
            let cmd = super::build_hermes_command(
                cwd.path(),
                &mode,
                crate::agent::remote_control::RemoteOpts::disabled(),
            );
            let argv = argv_strings(&cmd);
            let idx = argv
                .iter()
                .position(|a| a == "--resume")
                .expect("expected --resume");
            assert_eq!(
                argv[idx + 1],
                "session-cached",
                "cached id must win over time-based newer session; argv: {argv:?}"
            );
        }

        fn env_of(cmd: &portable_pty::CommandBuilder, key: &str) -> Option<String> {
            cmd.get_env(OsStr::new(key))
                .map(|v| v.to_string_lossy().into_owned())
        }

        #[test]
        fn wsx_hermes_model_env_sets_inference_model_env_on_child() {
            let tmp = tempfile::tempdir().unwrap();
            let mut env = super::EnvGuard::new();
            env.remove("HERMES_INFERENCE_MODEL");
            env.set("WSX_HERMES_MODEL", "deepseek/deepseek-v4-pro");
            env.remove("WSX_HERMES_PROVIDER");
            let cmd = super::build_hermes_command(
                tmp.path(),
                &fresh_no_rename(),
                crate::agent::remote_control::RemoteOpts::disabled(),
            );
            assert_eq!(
                env_of(&cmd, "HERMES_INFERENCE_MODEL"),
                Some("deepseek/deepseek-v4-pro".to_string())
            );
            let argv = argv_strings(&cmd);
            assert!(!argv.iter().any(|a| a == "--model"), "argv: {argv:?}");
        }

        #[test]
        fn wsx_hermes_provider_env_passes_provider_flag() {
            let tmp = tempfile::tempdir().unwrap();
            let mut env = super::EnvGuard::new();
            env.remove("WSX_HERMES_MODEL");
            env.set("WSX_HERMES_PROVIDER", "openrouter");
            let cmd = super::build_hermes_command(
                tmp.path(),
                &fresh_no_rename(),
                crate::agent::remote_control::RemoteOpts::disabled(),
            );
            let argv = argv_strings(&cmd);
            let idx = argv
                .iter()
                .position(|a| a == "--provider")
                .expect("expected --provider");
            assert_eq!(argv[idx + 1], "openrouter");
        }

        #[test]
        fn empty_model_env_treated_as_unset() {
            let tmp = tempfile::tempdir().unwrap();
            let mut env = super::EnvGuard::new();
            env.remove("HERMES_INFERENCE_MODEL");
            env.set("WSX_HERMES_MODEL", "   ");
            env.set("WSX_HERMES_PROVIDER", "");
            let cmd = super::build_hermes_command(
                tmp.path(),
                &fresh_no_rename(),
                crate::agent::remote_control::RemoteOpts::disabled(),
            );
            assert!(env_of(&cmd, "HERMES_INFERENCE_MODEL").is_none());
            let argv = argv_strings(&cmd);
            assert!(!argv.iter().any(|a| a == "--provider"), "argv: {argv:?}");
        }
    }

    // ── Batch B: shell_quote helper and rename prompt quoting ────────────────

    #[test]
    fn shell_quote_handles_internal_single_quote() {
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
    }

    #[test]
    fn render_rename_prompt_claude_shell_quotes_repo_name_with_space() {
        let prompt = render_rename_system_prompt("wsx/bold-fern", "wsx", "my repo", "bold-fern");
        assert!(
            prompt.contains("wsx workspace rename 'my repo'"),
            "expected single-quoted repo name with space; prompt: {prompt}"
        );
    }

    #[test]
    fn render_rename_prompt_pi_shell_quotes_repo_name_with_metacharacter() {
        let prompt = render_rename_system_prompt_pi("wsx/bold-fern", "wsx", "foo;bar", "bold-fern");
        assert!(
            prompt.contains("'foo;bar'"),
            "expected single-quoted repo name with metachar; prompt: {prompt}"
        );
    }

    // ── Batch C: rename prompt uses stored ws.name, not derived slug ─────────

    #[test]
    fn rename_prompt_uses_ws_name_not_derived_slug() {
        let ctx = RenameContext {
            current_branch: "OLD-PREFIX/bold-fern".into(),
            branch_prefix: "wsx".into(),
            repo_name: "myrepo".into(),
            current_slug: "actual-stored-name".into(),
        };
        let prompt = render_rename_system_prompt(
            &ctx.current_branch,
            &ctx.branch_prefix,
            &ctx.repo_name,
            &ctx.current_slug,
        );
        assert!(
            prompt.contains("wsx workspace rename 'myrepo' 'actual-stored-name' <slug>"),
            "expected stored slug in rename command; prompt: {prompt}"
        );
        assert!(
            !prompt.contains("'bold-fern'"),
            "prompt must not contain derived 'bold-fern'; prompt: {prompt}"
        );
    }

    #[test]
    fn claude_prepends_doctrine_before_custom_instructions() {
        let cwd = PathBuf::from(".");
        let mode = SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: Some("CUSTOM_MARK".to_string()),
            doctrine: Some("DOCTRINE_MARK".to_string()),
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        };
        let cmd = build_claude_command(
            &cwd,
            &mode,
            crate::agent::remote_control::RemoteOpts::disabled(),
        );
        let argv = cmd.get_argv();
        let idx = argv
            .iter()
            .position(|a| a == std::ffi::OsStr::new("--append-system-prompt"))
            .expect("expected --append-system-prompt");
        let prompt = argv.get(idx + 1).unwrap().to_string_lossy();
        let dpos = prompt.find("DOCTRINE_MARK").expect("doctrine present");
        let cpos = prompt.find("CUSTOM_MARK").expect("custom present");
        assert!(
            dpos < cpos,
            "doctrine must precede custom instructions: {prompt}"
        );
        assert!(
            prompt.starts_with("DOCTRINE_MARK"),
            "doctrine must lead: {prompt}"
        );
    }

    #[test]
    fn pi_prepends_doctrine_before_custom_instructions() {
        let cwd = PathBuf::from(".");
        let mode = SpawnMode::Continue {
            custom_instructions: Some("CUSTOM_MARK".to_string()),
            doctrine: Some("DOCTRINE_MARK".to_string()),
            additional_dirs: vec![],
            yolo: false,
            resume_session_id: None,
        };
        let cmd = build_pi_command(
            &cwd,
            &mode,
            crate::agent::remote_control::RemoteOpts::disabled(),
            None,
        );
        let argv = cmd.get_argv();
        let idx = argv
            .iter()
            .position(|a| a == std::ffi::OsStr::new("--append-system-prompt"))
            .expect("expected --append-system-prompt");
        let prompt = argv.get(idx + 1).unwrap().to_string_lossy();
        let dpos = prompt.find("DOCTRINE_MARK").expect("doctrine present");
        let cpos = prompt.find("CUSTOM_MARK").expect("custom present");
        assert!(
            dpos < cpos,
            "doctrine must precede custom instructions: {prompt}"
        );
        assert!(
            prompt.starts_with("DOCTRINE_MARK"),
            "doctrine must lead: {prompt}"
        );
    }

    /// Build a Codex command for `mode` and return its argv as lossy Strings.
    fn codex_argv(mode: &SpawnMode) -> Vec<String> {
        let cmd = build_codex_command(
            Path::new("/tmp/wt"),
            mode,
            crate::agent::remote_control::RemoteOpts::disabled(),
        );
        cmd.get_argv()
            .iter()
            .map(|a| a.to_string_lossy().to_string())
            .collect()
    }

    #[test]
    fn codex_fresh_is_bare_codex_with_no_approval_flags() {
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", "codex");
        env.remove("WSX_CODEX_MODEL");
        let argv = codex_argv(&SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        });
        assert!(
            !argv.iter().any(|a| a == "resume"),
            "fresh must not resume: {argv:?}"
        );
        assert!(
            !argv.iter().any(|a| a.starts_with("--dangerously-bypass")),
            "non-yolo must not bypass: {argv:?}"
        );
        assert!(
            !argv.iter().any(|a| a == "--ask-for-approval"),
            "dev session uses codex defaults: {argv:?}"
        );
        assert!(
            !argv.iter().any(|a| a == "-m"),
            "no model env set: {argv:?}"
        );
    }

    #[test]
    fn codex_fresh_yolo_bypasses_approvals() {
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", "codex");
        let argv = codex_argv(&SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: true,
            pin_session_id: None,
        });
        assert!(
            argv.iter()
                .any(|a| a == "--dangerously-bypass-approvals-and-sandbox"),
            "yolo must bypass: {argv:?}"
        );
    }

    #[test]
    fn codex_continue_with_recorded_thread_id_resumes_that_thread() {
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", "codex");
        let argv = codex_argv(&SpawnMode::Continue {
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            resume_session_id: Some("01a080db-c2a2-7e92-a90a-d267ae83eb3d".into()),
        });
        let idx = argv.iter().position(|a| a == "resume").expect("resume");
        assert_eq!(argv[idx + 1], "01a080db-c2a2-7e92-a90a-d267ae83eb3d");
        assert!(
            !argv.iter().any(|a| a == "--last"),
            "an exact id replaces --last: {argv:?}"
        );
    }

    #[test]
    fn codex_continue_uses_resume_last() {
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", "codex");
        let argv = codex_argv(&SpawnMode::Continue {
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            resume_session_id: None,
        });
        assert!(
            argv.iter().any(|a| a == "resume"),
            "continue must resume: {argv:?}"
        );
        assert!(
            argv.iter().any(|a| a == "--last"),
            "continue must use --last: {argv:?}"
        );
    }

    /// Codex's startup update dialog blocks the injected brief until someone
    /// answers it, so every spawn mode must disable the check — and on resume
    /// the `-c` must precede the `resume` subcommand to count as global.
    #[test]
    fn codex_every_spawn_mode_disables_startup_update_check() {
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", "codex");
        let modes = [
            SpawnMode::Fresh {
                rename_ctx: None,
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                pin_session_id: None,
            },
            SpawnMode::Continue {
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                resume_session_id: Some("01a080db-c2a2-7e92-a90a-d267ae83eb3d".into()),
            },
            SpawnMode::Continue {
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: true,
                resume_session_id: None,
            },
        ];
        for mode in &modes {
            let argv = codex_argv(mode);
            let idx = argv
                .iter()
                .position(|a| a == "check_for_update_on_startup=false")
                .unwrap_or_else(|| panic!("update check not disabled: {argv:?}"));
            assert_eq!(argv[idx - 1], "-c", "value must follow -c: {argv:?}");
            if let Some(resume) = argv.iter().position(|a| a == "resume") {
                assert!(idx < resume, "-c must precede resume: {argv:?}");
            }
        }
    }

    #[test]
    fn codex_model_env_adds_dash_m() {
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", "codex");
        env.set("WSX_CODEX_MODEL", "gpt-5.4");
        let argv = codex_argv(&SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        });
        assert!(
            argv.windows(2).any(|w| w[0] == "-m" && w[1] == "gpt-5.4"),
            "model must be passed via -m: {argv:?}"
        );
    }

    #[test]
    fn codex_fresh_injects_notify_status_wiring() {
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", "codex");
        env.remove("WSX_CODEX_MODEL");
        let argv = codex_argv(&SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        });
        assert!(
            argv.windows(2).any(|w| w[0] == "-c"
                && w[1].starts_with("notify=[")
                && w[1].contains("from-notify")),
            "argv: {argv:?}"
        );
    }

    #[test]
    fn codex_fresh_emits_developer_instructions() {
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", "codex");
        env.remove("WSX_CODEX_MODEL");
        let argv = codex_argv(&SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: Some("CUSTOM_MARK".to_string()),
            doctrine: Some("DOCTRINE_MARK".to_string()),
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        });
        let value = argv
            .iter()
            .find(|a| a.starts_with("developer_instructions="))
            .unwrap_or_else(|| panic!("no developer_instructions arg: {argv:?}"));
        assert!(
            argv.windows(2)
                .any(|w| w[0] == "-c" && w[1].starts_with("developer_instructions=")),
            "expected -c to immediately precede developer_instructions=...: argv: {argv:?}"
        );
        assert!(value.contains("DOCTRINE_MARK"), "argv: {argv:?}");
        assert!(value.contains("CUSTOM_MARK"), "argv: {argv:?}");
    }

    #[test]
    fn codex_fresh_emits_claude_md_project_doc_fallback() {
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", "codex");
        env.remove("WSX_CODEX_MODEL");
        let argv = codex_argv(&SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        });
        assert!(
            argv.windows(2)
                .any(|w| w[0] == "-c" && w[1] == r#"project_doc_fallback_filenames=["CLAUDE.md"]"#),
            "expected -c to immediately precede project_doc_fallback_filenames=...: argv: {argv:?}"
        );
    }

    /// Doctrine disabled, no rename, no custom instructions: nothing to inject, so
    /// no `developer_instructions` arg — but the CLAUDE.md fallback is
    /// unconditional on Fresh, since it is about how Codex finds project docs
    /// rather than about wsx having something to say.
    #[test]
    fn codex_fresh_without_injectable_content_omits_developer_instructions() {
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", "codex");
        env.remove("WSX_CODEX_MODEL");
        let argv = codex_argv(&SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: None,
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        });
        assert!(
            !argv
                .iter()
                .any(|a| a.starts_with("developer_instructions=")),
            "argv: {argv:?}"
        );
        assert!(
            argv.windows(2)
                .any(|w| w[0] == "-c" && w[1] == r#"project_doc_fallback_filenames=["CLAUDE.md"]"#),
            "expected -c to immediately precede project_doc_fallback_filenames=...: argv: {argv:?}"
        );
    }

    /// `codex resume --last` restores the session's stored config and silently
    /// ignores `-c` overrides for both instruction keys (verified against
    /// codex-cli 0.146.0). Emitting them on Continue would make the argv assert
    /// something untrue.
    #[test]
    fn codex_continue_omits_instruction_config() {
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", "codex");
        env.remove("WSX_CODEX_MODEL");
        let argv = codex_argv(&SpawnMode::Continue {
            custom_instructions: Some("CUSTOM_MARK".to_string()),
            doctrine: Some("DOCTRINE_MARK".to_string()),
            additional_dirs: vec![],
            yolo: false,
            resume_session_id: None,
        });
        assert!(
            !argv
                .iter()
                .any(|a| a.starts_with("developer_instructions=")),
            "argv: {argv:?}"
        );
        assert!(
            !argv
                .iter()
                .any(|a| a.starts_with("project_doc_fallback_filenames=")),
            "argv: {argv:?}"
        );
        assert!(
            !argv.iter().any(|a| a.contains("DOCTRINE_MARK")),
            "no instruction text may leak into a resume argv: {argv:?}"
        );
        assert!(
            !argv.iter().any(|a| a.contains("CUSTOM_MARK")),
            "no instruction text may leak into a resume argv: {argv:?}"
        );
    }

    /// A custom instruction of literal `true` must not reach codex as a bare TOML
    /// boolean — that is a hard launch failure, not a fallback.
    #[test]
    fn codex_developer_instructions_value_is_a_quoted_toml_string() {
        let mut env = EnvGuard::new();
        env.set("WSX_CODEX_BIN", "codex");
        env.remove("WSX_CODEX_MODEL");
        let argv = codex_argv(&SpawnMode::Fresh {
            rename_ctx: None,
            custom_instructions: Some("true".to_string()),
            doctrine: None,
            additional_dirs: vec![],
            yolo: false,
            pin_session_id: None,
        });
        assert!(
            argv.windows(2)
                .any(|w| w[0] == "-c" && w[1] == r#"developer_instructions="true""#),
            "expected -c to immediately precede developer_instructions=\"true\": argv: {argv:?}"
        );
    }
}
