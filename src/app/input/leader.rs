//! The `Ctrl-x` leader chord: the second keystroke after the prefix.

use super::panel::{Panel, Surface};
use super::*;
use crate::app::{App, save_layout_for, schedule_detach_refresh};
use crate::error::Result;
use crate::ui::View;
use crate::ui::split::{Arrow, CloseOutcome};
use crossterm::event::KeyCode;

// Test-only imports: the moved test modules access `draw_for_test`,
// `AttachedState`, `Arc`, and `Mutex` through `super::*` glob imports
// that cascade from the surrounding `tests` module.

/// Close the split pane at `path`, keeping the remaining panes' sessions
/// running; the focused pane keeps focus unless it was the one closed.
/// Returns `false` (no-op) when `path` isn't a leaf of a multi-pane view.
pub(in crate::app::input) fn close_split_pane(app: &mut App, path: &[usize]) -> bool {
    let View::Attached(state) = &mut app.view else {
        return false;
    };
    let Some(closed) = state.tree.leaf_at(path) else {
        return false;
    };
    if state.leaf_count() < 2 {
        return false;
    }
    // Closing one leaf keeps the others' depth-first order, so the focused
    // pane is found again by rank (targets can repeat across panes).
    let paths = state.tree.leaf_paths();
    let rank = |p: &[usize]| paths.iter().position(|q| q == p);
    let kept_rank = match (rank(&state.focus), rank(path)) {
        (Some(f), Some(c)) if f != c => Some(f - usize::from(c < f)),
        _ => None,
    };
    state.focus = path.to_vec();
    let empty = matches!(state.close_focused(), CloseOutcome::Empty);
    if let Some(p) = kept_rank.and_then(|r| state.tree.leaf_paths().get(r).cloned()) {
        state.focus = p;
    }
    // Paths shift once a pane closes; drop hit rects until the next draw so a
    // second click can't land on a renumbered pane.
    app.attached_pane_close_rects.clear();
    app.attached_pane_focus_rects.clear();
    // If another pane shares the closed pane's workspace this refresh is
    // redundant but harmless (at most one extra poll).
    schedule_detach_refresh(app, [closed.workspace_id]);
    if empty {
        app.view = View::Dashboard;
    }
    true
}

/// Fire a single attached-view leader action for `k` (already-armed leader).
/// Extracted so both the letter-accelerator path and the overlay's Enter path
/// dispatch through identical code. Caller clears `leader_pending` first.
pub(in crate::app::input) async fn dispatch_leader_action(
    app: &mut App,
    target: crate::ui::split::AttachTarget,
    k: crossterm::event::KeyEvent,
) -> Result<()> {
    let id = target.workspace_id;
    let session = match app.sessions.get(target.instance) {
        Some(s) => s,
        None => {
            app.view = View::Dashboard;
            return Ok(());
        }
    };
    match k.code {
        KeyCode::Char('d') => {
            // In multi-pane mode, close just the focused pane; the
            // other panes' sessions keep running. Detach to dashboard
            // only when the last pane closes.
            if let View::Attached(state) = &app.view
                && state.leaf_count() > 1
            {
                let focus = state.focus.clone();
                close_split_pane(app, &focus);
                return Ok(());
            }
            let leaves: Vec<_> = match &app.view {
                View::Attached(state) => state.leaves().iter().map(|t| t.workspace_id).collect(),
                _ => Vec::new(),
            };
            schedule_detach_refresh(app, leaves);
            app.view = View::Dashboard;
            Ok(())
        }
        KeyCode::Char('D') => {
            // Shift-D: persist the current (intact) pane layout under its anchor
            // before detaching, so re-attaching restores the same arrangement.
            // Unlike plain `d` — which tears panes down without touching the
            // saved layout — this is the explicit "remember this layout" detach.
            if let View::Attached(state) = &app.view {
                save_layout_for(app, state.clone());
            }
            let leaves: Vec<_> = match &app.view {
                View::Attached(state) => state.leaves().iter().map(|t| t.workspace_id).collect(),
                _ => Vec::new(),
            };
            schedule_detach_refresh(app, leaves);
            app.view = View::Dashboard;
            Ok(())
        }
        KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down => {
            let arrow = match k.code {
                KeyCode::Left => Arrow::Left,
                KeyCode::Right => Arrow::Right,
                KeyCode::Up => Arrow::Up,
                KeyCode::Down => Arrow::Down,
                _ => unreachable!(),
            };
            if let View::Attached(state) = &mut app.view {
                state.focus_direction(arrow);
            }
            Ok(())
        }
        KeyCode::Char('x') => {
            // Send a literal Ctrl-x (0x18) to claude.
            session.scroll_to_live();
            let _ = session
                .writer
                .send(crate::pty::session::WriteReq::Bytes(vec![0x18]))
                .await;
            Ok(())
        }
        KeyCode::Char('u') => Panel::Updates.open(app, Surface::Attached(id)),
        KeyCode::Char('a') => Panel::Agents.open(app, Surface::Attached(id)),
        KeyCode::Char('e') => {
            if let Some(path) = app.workspace_path(id) {
                let cmd = app.store.get_setting("editor_cmd").ok().flatten();
                let r = crate::commands::external::open_in_editor(&path, cmd.as_deref());
                report_external_open(app, r);
            }
            Ok(())
        }
        KeyCode::Char('t') => {
            if let Some(path) = app.workspace_path(id) {
                let cmd = app.store.get_setting("terminal_cmd").ok().flatten();
                let r = crate::commands::external::open_in_terminal(&path, cmd.as_deref());
                report_external_open(app, r);
            }
            Ok(())
        }
        KeyCode::Char('v') => {
            if let Some(path) = app.workspace_path(id) {
                let cmd = app.store.get_setting("diff_cmd").ok().flatten();
                let base = crate::git::resolve_base_branch(&path).await;
                let r = crate::commands::external::open_diff(&path, &base, cmd.as_deref());
                report_external_open(app, r);
            }
            Ok(())
        }
        KeyCode::Char('g') => {
            if let Some(path) = app.workspace_path(id) {
                let cmd = app.store.get_setting("lazygit_cmd").ok().flatten();
                let r = crate::commands::external::open_in_lazygit(&path, cmd.as_deref());
                report_external_open(app, r);
            }
            Ok(())
        }
        KeyCode::Char('k') => Panel::ProcessList.open(app, Surface::Attached(id)),
        // Prompt tag: pick an XML tag, type a body, insert it unsubmitted.
        KeyCode::Char('<') => Panel::PromptTag.open(app, Surface::Attached(id)),
        KeyCode::Char('#') => Panel::WorkspaceTags.open(app, Surface::Attached(id)),
        KeyCode::Char('R') => Panel::Recap.open(app, Surface::Attached(id)),
        // Sync the workspace between machines, or stop; `Y` as on the dashboard.
        KeyCode::Char('Y') => {
            app.offer_sync_toggle_of(id);
            Ok(())
        }
        // The commits / files side panel: `c` toggles it, `C` switches its
        // tab (opening it if closed).
        KeyCode::Char('c') => {
            app.attached_panel.toggle();
            Ok(())
        }
        KeyCode::Char('C') => {
            app.attached_panel.next_tab();
            Ok(())
        }
        // `f` opens the panel on Files with keyboard focus in the list;
        // bare keys then move through the files until focus goes back.
        KeyCode::Char('f') => {
            app.attached_panel.focus_files();
            Ok(())
        }
        KeyCode::Char(c @ '1'..='9') => {
            let idx = (c as u8 - b'1') as usize;
            if let Some(cmd) = app.pinned_commands_cache.get(idx) {
                let bytes = cmd.pty_bytes(session.agent);
                session.scroll_to_live();
                let _ = session
                    .writer
                    .send(crate::pty::session::WriteReq::Bytes(bytes))
                    .await;
            }
            Ok(())
        }
        // Fallback: any other leftover letter may be an agent switch key
        // from the chip row's agent pills. Matched against the same
        // `agent_switch_keys` pool the renderer used, so the displayed key
        // equals the bound key. Placed last so it never shadows the
        // specific arms above (the pool excludes all of them).
        KeyCode::Char(c) => {
            let agents = app.store.workspace_agents(id).unwrap_or_default();
            if agents.len() > 1 {
                let keys = crate::ui::attached::agent_switch_keys(agents.len());
                if let Some(idx) = keys.iter().position(|k| *k == c) {
                    app.switch_focused_pane_to(agents[idx].id)?;
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Resolve the worktree for `workspace_id`, build a per-launch log path under the
/// wsx log dir, and spawn `command` there as a background process. Returns a
/// one-line notice (success with the log path, or an error) for the modal.
pub(in crate::app::input) fn launch_workspace_command(
    app: &App,
    workspace_id: crate::data::store::WorkspaceId,
    command: &str,
) -> String {
    let Some(worktree) = app
        .workspaces
        .iter()
        .find(|(_, w)| w.id == workspace_id)
        .map(|(_, w)| w.worktree_path.clone())
    else {
        return "error: workspace not found".to_string();
    };
    let now_ms = crate::util::time::now_ms_u64();
    let log_dir = crate::config::Dirs::discover().log_dir();
    let log_path = crate::commands::external::background_log_path(&log_dir, workspace_id.0, now_ms);
    match crate::commands::external::spawn_background_command(&worktree, command, &log_path) {
        Ok(()) => format!("\u{25B6} started \u{2192} {}", log_path.display()),
        Err(e) => format!("error: {e}"),
    }
}
