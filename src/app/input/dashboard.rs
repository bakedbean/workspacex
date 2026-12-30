//! Key handling while the dashboard (the workspace list) has focus.
//!
//! Also the selection and fold helpers it drives, which the mouse
//! handler reuses so a click and its keyboard equivalent cannot drift.

use super::panel::{Panel, Surface};
use super::*;
use crate::app::{App, SelectionTarget, attach_workspace};
use crate::error::Result;
use crate::ui::modal::Modal;
use crossterm::event::{KeyCode, KeyModifiers};

// Test-only imports: the moved test modules access `draw_for_test`,
// `AttachedState`, `Arc`, and `Mutex` through `super::*` glob imports
// that cascade from the surrounding `tests` module.

/// Apply a scroll delta to whichever session is currently in focus.
/// `up=true` scrolls toward older content (higher offset).
pub(in crate::app::input) fn scroll_active(app: &App, rows: usize, up: bool) {
    let Some(session) = active_session(app) else {
        return;
    };
    if up {
        session.scroll_up(rows);
    } else {
        session.scroll_down(rows);
    }
}

/// Aggregate the current `StatusCounts` for one repo by classifying each
/// of its live workspaces. Used by the `z` (fold) keybinding so we can
/// look up the same default-fold state the renderer would compute.
pub(in crate::app::input) fn current_repo_counts(
    app: &App,
    rid: crate::data::store::RepoId,
) -> crate::ui::dashboard::sort::StatusCounts {
    let iter = app
        .workspaces
        .iter()
        .filter(|(r, _)| *r == rid)
        .map(|(_, w)| app.classify_status(w));
    crate::ui::dashboard::sort::StatusCounts::from_iter(iter)
}

/// Toggle the fold state of the currently focused repo on the
/// dashboard. If a workspace is focused, the repo containing it is
/// the target. Extracted from the original single-key `z` arm so the
/// `zz` chord branch can reuse it.
pub(in crate::app::input) fn toggle_focused_fold(app: &mut App) {
    if app.dashboard.focused_repo.is_some() {
        if let Some(key) = selected_focus_section(app) {
            let fold = !app.dashboard.folded_sections.contains(&key);
            set_focus_section_fold(app, key, fold);
        }
        return;
    }
    let target_rid = app.selected_repo();
    if let Some(rid) = target_rid {
        let id = rid.0 as u64;
        let counts = current_repo_counts(app, rid);
        let new_folded = match app.dashboard.folded.get(&id).copied() {
            Some(explicit) => !explicit,
            None => !crate::ui::dashboard::sort::default_fold(counts),
        };
        app.dashboard.folded.insert(id, new_folded);
    }
}

/// Move the currently selected repo one slot up (`up = true`) or down on the
/// dashboard, persisting the new order. No-op unless a repo *header* is
/// selected, and no-op at the ends of the list. Keeps the selection anchored
/// to the moved repo so repeated presses walk it into place.
pub(in crate::app::input) fn move_selected_repo(app: &mut App, up: bool) -> Result<()> {
    let Some(SelectionTarget::Repo(rid)) = app.selected_target() else {
        return Ok(());
    };
    let Some(pos) = app.repos.iter().position(|r| r.id == rid) else {
        return Ok(());
    };
    let neighbor = if up {
        pos.checked_sub(1)
    } else if pos + 1 < app.repos.len() {
        Some(pos + 1)
    } else {
        None
    };
    let Some(nb) = neighbor else { return Ok(()) };
    let nb_id = app.repos[nb].id;

    app.store.swap_repo_sort_order(rid, nb_id)?;
    app.refresh()?;

    // Anchor the cursor to the repo we just moved.
    if let Some(idx) = app
        .selectable
        .iter()
        .position(|t| *t == SelectionTarget::Repo(rid))
    {
        app.select_index(idx);
    }
    Ok(())
}

/// Open the selected workspace's PR in the browser. No-op if the workspace
/// id no longer resolves (e.g. removed between draw and click).
pub(in crate::app::input) fn open_pr_for_workspace(
    app: &App,
    ws_id: crate::data::store::WorkspaceId,
) {
    if let Some((_, ws)) = app.workspaces.iter().find(|(_, w)| w.id == ws_id) {
        crate::git::forge::open_pr_in_browser(&ws.worktree_path, &pr_selector(app, ws));
    }
}

/// What names `ws`'s PR to `gh`. The number when it's known: a review
/// workspace's branch may not be the PR's.
pub(in crate::app::input) fn pr_selector(app: &App, ws: &crate::data::store::Workspace) -> String {
    app.pr_number
        .get(&ws.id)
        .map_or_else(|| ws.branch.clone(), u32::to_string)
}

/// The selected workspace, if it has a PR. Unlike a click on a drawn PR
/// chip, a key can land on a row without one, where `gh` would only fail
/// unseen.
pub(in crate::app::input) fn selected_pr_workspace(
    app: &App,
) -> Option<crate::data::store::WorkspaceId> {
    match app.selected_target() {
        Some(SelectionTarget::Workspace(id)) if app.pr_number.contains_key(&id) => Some(id),
        _ => None,
    }
}

/// The status a click lands on in the header's `$statuses` tally, or `None`
/// if it missed every item.
pub(crate) fn status_click_target(
    app: &App,
    m: &crossterm::event::MouseEvent,
) -> Option<crate::ui::dashboard::status::Status> {
    app.dashboard_status_rects
        .iter()
        .find(|(_, r)| rect_contains(r, m))
        .map(|(s, _)| *s)
}

/// `f`: focus the dashboard on the selected row's repo, or leave the focus
/// view when already in it.
pub(in crate::app::input) fn toggle_repo_focus(app: &mut App) {
    if app.dashboard.focused_repo.is_some() {
        leave_repo_focus(app);
    } else if let Some(rid) = app.selected_repo() {
        enter_repo_focus(app, rid);
    }
}

/// Focus the dashboard on `rid`. A selected workspace in that repo stays
/// selected; any other selection (a header, a hidden group, another repo's
/// workspace) is dropped so the view starts on its first workspace.
pub(in crate::app::input) fn enter_repo_focus(app: &mut App, rid: crate::data::store::RepoId) {
    let keep = matches!(app.selected_target(), Some(SelectionTarget::Workspace(_)))
        && app.selected_repo() == Some(rid);
    if !keep {
        app.dashboard.selection = None;
        app.dashboard.selected = 0;
    }
    app.dashboard.focus_repo(rid);
}

/// Leave the focus view. The selected workspace stays selected; when its
/// repo is folded in the list, the repo's header takes the selection so the
/// highlight doesn't vanish into the fold.
pub(in crate::app::input) fn leave_repo_focus(app: &mut App) {
    let Some(rid) = app.dashboard.focused_repo.take() else {
        return;
    };
    // The next entry starts with the panel closed again; `[` / `]` between
    // repos keep it as it is.
    app.dashboard.focus_panel.close();
    let folded = match app.dashboard.folded.get(&(rid.0 as u64)).copied() {
        Some(explicit) => explicit,
        None => crate::ui::dashboard::sort::default_fold(current_repo_counts(app, rid)),
    };
    // A section header has no row on the list either.
    let on_header = matches!(
        app.selected_target(),
        None | Some(SelectionTarget::FocusSection { .. })
    );
    if folded || on_header {
        app.dashboard.selection = Some(SelectionTarget::Repo(rid));
    }
}

/// `[` / `]`: move the focus view to the previous / next repo in the saved
/// repo order, wrapping at the ends and skipping repos with no workspaces.
pub(in crate::app::input) fn cycle_repo_focus(app: &mut App, forward: bool) {
    let Some(current) = app.dashboard.focused_repo else {
        return;
    };
    // Skip repos with no workspaces; keep the current one so we know
    // where we are even if its last workspace just went away.
    let mut order: Vec<&crate::data::store::Repo> = app
        .repos
        .iter()
        .filter(|r| {
            r.id == current
                || app.workspaces.iter().any(|(rid, _)| *rid == r.id)
                || app.has_elsewhere(r)
        })
        .collect();
    order.sort_by_key(|r| (r.sort_order, r.id.0));
    let Some(pos) = order.iter().position(|r| r.id == current) else {
        return;
    };
    let n = order.len();
    let next = if forward {
        (pos + 1) % n
    } else {
        (pos + n - 1) % n
    };
    if next == pos {
        return;
    }
    let rid = order[next].id;
    enter_repo_focus(app, rid);
}

/// `}` / `{`: jump to the next section's header, or back to the
/// current section's header (then the previous one). Stops at the ends.
pub(in crate::app::input) fn jump_focus_section(app: &mut App, forward: bool) {
    if app.dashboard.focused_repo.is_none() {
        return;
    }
    let Some(cur) = app
        .selected_target()
        .and_then(|t| app.selectable.iter().position(|s| *s == t))
    else {
        return;
    };
    let starts = &app.focus_section_starts;
    // Backward: the largest start below `cur` is this section's top when
    // mid-section, the previous section's top when already on one.
    let target = if forward {
        starts.iter().copied().find(|&s| s > cur)
    } else {
        starts.iter().copied().rev().find(|&s| s < cur)
    };
    if let Some(i) = target {
        app.select_index(i);
    }
}

/// The workspace whose focus-view row a click landed on.
pub(crate) fn focus_row_click_target(
    app: &App,
    m: &crossterm::event::MouseEvent,
) -> Option<crate::data::store::WorkspaceId> {
    app.dashboard_focus_row_rects
        .iter()
        .find(|(_, r)| rect_contains(r, m))
        .map(|(id, _)| *id)
}

/// The repo whose header name a click landed on.
pub(crate) fn repo_name_click_target(
    app: &App,
    m: &crossterm::event::MouseEvent,
) -> Option<crate::data::store::RepoId> {
    app.dashboard_repo_name_rects
        .iter()
        .find(|(_, r)| rect_contains(r, m))
        .map(|(id, _)| *id)
}

/// The hidden group whose focus-view summary row a click landed on.
pub(crate) fn focus_group_click_target(
    app: &App,
    m: &crossterm::event::MouseEvent,
) -> Option<(
    crate::data::store::RepoId,
    crate::data::hide_rules::HideRule,
)> {
    app.dashboard_focus_group_rects
        .iter()
        .find(|(_, r)| rect_contains(r, m))
        .map(|(g, _)| g.clone())
}

type SectionKey = (
    crate::data::store::RepoId,
    crate::ui::dashboard::FocusSection,
);

/// The focus-view section the selection heads or sits under: the nearest
/// header above it in nav order. `None` inside the hidden-groups tail.
pub(in crate::app::input) fn selected_focus_section(app: &App) -> Option<SectionKey> {
    let cur = app.selected_target()?;
    let i = app.selectable.iter().position(|t| *t == cur)?;
    app.selectable[..=i].iter().rev().find_map(|t| match t {
        SelectionTarget::FocusSection { repo, section } => Some(Some((*repo, *section))),
        SelectionTarget::HiddenGroup { .. } | SelectionTarget::Elsewhere { .. } => Some(None),
        _ => None,
    })?
}

/// Fold or unfold a focus-view section. Folding moves the selection to its
/// header, so the cursor doesn't vanish with the rows.
pub(in crate::app::input) fn set_focus_section_fold(app: &mut App, key: SectionKey, fold: bool) {
    if fold {
        let (repo, section) = key;
        app.dashboard.folded_sections.insert(key);
        app.dashboard.selection = Some(SelectionTarget::FocusSection { repo, section });
    } else {
        app.dashboard.folded_sections.remove(&key);
    }
}

/// The focus-view section header a click landed on.
pub(crate) fn focus_section_click_target(
    app: &App,
    m: &crossterm::event::MouseEvent,
) -> Option<SectionKey> {
    app.dashboard_focus_section_rects
        .iter()
        .find(|(_, r)| rect_contains(r, m))
        .map(|(k, _)| *k)
}

/// Select a section header and fold or unfold it — a click on it.
pub(in crate::app::input) fn toggle_focus_section(app: &mut App, key: SectionKey) {
    let (repo, section) = key;
    app.dashboard.selection = Some(SelectionTarget::FocusSection { repo, section });
    let fold = !app.dashboard.folded_sections.contains(&key);
    set_focus_section_fold(app, key, fold);
}

/// Select a hidden group's row and expand or collapse it — a click on it
/// in the focus view, matching `l` / `h` on the selected row.
pub(in crate::app::input) fn toggle_focus_group(
    app: &mut App,
    group: (
        crate::data::store::RepoId,
        crate::data::hide_rules::HideRule,
    ),
) {
    let (repo, rule) = group.clone();
    app.dashboard.selection = Some(SelectionTarget::HiddenGroup { repo, rule });
    if !app.dashboard.expanded_hidden.remove(&group) {
        app.dashboard.expanded_hidden.insert(group);
    }
}

/// The side panel of the view on screen: the attached view's while
/// attached, else the dashboard's.
pub(in crate::app::input) fn active_side_panel(
    app: &mut App,
) -> &mut crate::ui::dashboard::side_panel::SidePanelState {
    match app.view {
        crate::ui::View::Attached(_) => &mut app.attached_panel,
        _ if app.dashboard.focused_repo.is_some() => &mut app.dashboard.focus_panel,
        _ => &mut app.dashboard.panel,
    }
}

/// Open the side panel of the view on screen on `tab` — `1`–`5` on the
/// dashboard, or a click on the tab in either view.
pub(in crate::app::input) fn show_panel_tab(
    app: &mut App,
    tab: crate::ui::dashboard::side_panel::PanelTab,
) {
    active_side_panel(app).show(tab);
    save_focus_tab(app);
}

/// Remember the focus view's panel tab after a change; a no-op elsewhere.
pub(in crate::app::input) fn save_focus_tab(app: &App) {
    if matches!(app.view, crate::ui::View::Dashboard) && app.dashboard.focused_repo.is_some() {
        app.dashboard.save_focus_tab(&app.store);
    }
}

/// The side-panel tab a click landed on.
pub(crate) fn panel_tab_click_target(
    app: &App,
    m: &crossterm::event::MouseEvent,
) -> Option<crate::ui::dashboard::side_panel::PanelTab> {
    app.side_panel_tab_rects
        .iter()
        .find(|(_, r)| rect_contains(r, m))
        .map(|(t, _)| *t)
}

/// Select `ws` and attach to it — a click on its row in the focus view.
pub(in crate::app::input) fn select_and_attach(
    app: &mut App,
    ws: crate::data::store::WorkspaceId,
) -> Result<()> {
    if let Some(idx) = app
        .selectable
        .iter()
        .position(|t| *t == SelectionTarget::Workspace(ws))
    {
        app.select_index(idx);
    }
    attach_workspace(app, ws)
}

/// Opens the new-workspace form, pre-filling the tag of the tag group under
/// the cursor.
fn open_new_workspace(
    app: &mut App,
    repo_id: crate::data::store::RepoId,
    yolo: bool,
    shared: bool,
) {
    app.modal = Some(Modal::NewWorkspace {
        repo_id,
        name_buffer: String::new(),
        tags_buffer: app.selected_group_tag().unwrap_or_default(),
        tags_focused: false,
        yolo,
        shared,
        agent: crate::pty::session::AgentKind::from_store(&app.store),
        notice: None,
    });
}

/// Vim-style `h` (fold) / `l` (unfold) on the focused row. Unlike
/// [`toggle_focused_fold`], this is idempotent: pressing `h` on an
/// already-folded repo leaves it folded.
pub(in crate::app::input) fn set_focused_fold(app: &mut App, fold: bool) {
    let target_rid = app.selected_repo();
    if let Some(rid) = target_rid {
        app.dashboard.folded.insert(rid.0 as u64, fold);
    }
}

/// `za` action: expand every registered repo by inserting an explicit
/// `false` in `dashboard.folded`. Overrides the renderer's
/// default-fold heuristic so even default-folded repos open.
pub(in crate::app::input) fn expand_all_repos(app: &mut App) {
    if let Some(repo) = app.dashboard.focused_repo {
        // Ungrouped, there are no sections to open.
        if app.dashboard.focus_group_by_pr {
            app.dashboard.folded_sections.retain(|(r, _)| *r != repo);
        }
        return;
    }
    for r in &app.repos {
        app.dashboard.folded.insert(r.id.0 as u64, false);
    }
}

/// `zM` action: fold every registered repo by inserting an explicit
/// `true` in `dashboard.folded`. Overrides the renderer's heuristic.
pub(in crate::app::input) fn fold_all_repos(app: &mut App) {
    if let Some(repo) = app.dashboard.focused_repo {
        if !app.dashboard.focus_group_by_pr {
            return;
        }
        // The selection's section first, so the cursor lands on its header.
        if let Some(key) = selected_focus_section(app) {
            set_focus_section_fold(app, key, true);
        }
        for s in crate::ui::dashboard::FocusSection::ALL {
            app.dashboard.folded_sections.insert((repo, s));
        }
        return;
    }
    for r in &app.repos {
        app.dashboard.folded.insert(r.id.0 as u64, true);
    }
}

/// Clamp the PM digest selection after a filter edit shrinks the card list,
/// so the selection marker never points past the visible cards.
pub(in crate::app::input) fn clamp_pm_selection(app: &mut App) {
    let count = crate::ui::pm_pane::card_count(&app.build_pm_digest());
    app.pm_digest_selected = app.pm_digest_selected.min(count.saturating_sub(1));
}

pub(in crate::app::input) async fn handle_key_dashboard(
    app: &mut App,
    k: crossterm::event::KeyEvent,
) -> Result<()> {
    // PM digest focus handling: j/k navigate the flattened card list,
    // Enter attaches to the selected workspace, Tab/Esc return focus to
    // the dashboard, q/p close the pane, and r nudges a cache refresh.
    if app.pm_visible && matches!(app.focus, crate::ui::PaneFocus::ProjectManager) {
        // Defensive: PM focus means the dashboard's z-leader cannot be
        // meaningfully consumed here. Clear it so it doesn't leak across
        // focus transitions.
        app.z_leader_pending = false;
        // Filter editing intercepts printable chars, Backspace, and Esc
        // before the single-key bindings below — while typing, letters
        // like j/k/q/p/r are filter text, not shortcuts. Arrows, Enter,
        // and Tab fall through and keep their meanings.
        if app.pm_filter.is_some() {
            match k.code {
                KeyCode::Esc => {
                    app.pm_filter = None;
                    return Ok(());
                }
                KeyCode::Backspace => {
                    if let Some(buf) = app.pm_filter.as_mut() {
                        buf.pop();
                    }
                    clamp_pm_selection(app);
                    return Ok(());
                }
                KeyCode::Char(c)
                    if !c.is_control()
                        && !k.modifiers.contains(KeyModifiers::CONTROL)
                        && !k.modifiers.contains(KeyModifiers::ALT) =>
                {
                    if let Some(buf) = app.pm_filter.as_mut() {
                        buf.push(c);
                    }
                    clamp_pm_selection(app);
                    return Ok(());
                }
                _ => {}
            }
        }
        let digest = app.build_pm_digest();
        let count = crate::ui::pm_pane::card_count(&digest);
        match k.code {
            KeyCode::Tab | KeyCode::BackTab => {
                app.cycle_focus(k.code == KeyCode::Tab);
            }
            KeyCode::Esc => {
                app.focus = crate::ui::PaneFocus::Dashboard;
            }
            KeyCode::Char('q') | KeyCode::Char('p') => {
                app.pm_visible = false;
                app.pm_filter = None;
                app.focus = crate::ui::PaneFocus::Dashboard;
            }
            KeyCode::Char('j') | KeyCode::Down => {
                app.pm_digest_selected = (app.pm_digest_selected + 1).min(count.saturating_sub(1));
            }
            KeyCode::Char('k') | KeyCode::Up => {
                app.pm_digest_selected = app.pm_digest_selected.saturating_sub(1);
            }
            KeyCode::Enter => {
                let idx = app.pm_digest_selected.min(count.saturating_sub(1));
                if let Some(card) = crate::ui::pm_pane::card_at(&digest, idx) {
                    let ws_id = card.workspace_id;
                    attach_workspace(app, ws_id)?;
                }
            }
            KeyCode::Char('r') => {
                nudge_status_refresh(app);
            }
            KeyCode::Char('/') => {
                app.pm_filter = Some(String::new());
            }
            _ => {}
        }
        return Ok(());
    }
    // DetailBarReply focus: keystrokes go to the reply input.
    if matches!(app.focus, crate::ui::PaneFocus::DetailBarReply) {
        // If the selected target is no longer a workspace (e.g.
        // refresh moved selection), auto-return focus and discard.
        if !matches!(app.selected_target(), Some(SelectionTarget::Workspace(_))) {
            app.focus = crate::ui::PaneFocus::Dashboard;
            app.dashboard.reply_draft.clear();
            return Ok(());
        }
        let consumed = handle_detail_bar_reply_key(app, k).await;
        if consumed {
            return Ok(());
        }
        // Not consumed → fall through so the dashboard handler picks up
        // the key (e.g. arrow nav). `handle_detail_bar_reply_key` has
        // already cleared the draft and reset focus when bailing out.
    }
    // Tab / Shift+Tab on the list: step through the focus ring
    // (`App::cycle_focus`).
    if matches!(app.focus, crate::ui::PaneFocus::Dashboard)
        && matches!(k.code, KeyCode::Tab | KeyCode::BackTab)
    {
        // Treat Tab as a "never mind" for any armed z-leader so it
        // doesn't unexpectedly eat the next dashboard key after the
        // user Tabs back from PM.
        app.z_leader_pending = false;
        app.cycle_focus(k.code == KeyCode::Tab);
        return Ok(());
    }
    // Filter input mode: while a filter buffer is active, intercept
    // printable chars, Backspace, and Esc so they edit the buffer
    // rather than triggering single-key shortcuts like 'n' / 'q' / '/'.
    // Navigation keys (arrows, Enter, etc.) still flow through.
    if app.dashboard.filter.is_some() {
        match k.code {
            KeyCode::Esc => {
                app.dashboard.filter = None;
                return Ok(());
            }
            KeyCode::Backspace => {
                if let Some(buf) = app.dashboard.filter.as_mut() {
                    buf.pop();
                }
                return Ok(());
            }
            KeyCode::Char(c)
                if !c.is_control()
                    && !k.modifiers.contains(KeyModifiers::CONTROL)
                    && !k.modifiers.contains(KeyModifiers::ALT) =>
            {
                if let Some(buf) = app.dashboard.filter.as_mut() {
                    buf.push(c);
                }
                return Ok(());
            }
            _ => {}
        }
    }
    // Z-leader chord. When armed by the prior `z` keypress, the next
    // key dispatches and the leader clears unconditionally. Unknown
    // follow-ups are eaten (no fall-through to the main key handler)
    // so accidental `zj` etc. don't move the selection silently.
    if app.z_leader_pending {
        app.z_leader_pending = false;
        match (k.code, k.modifiers) {
            (KeyCode::Char('z'), _) => toggle_focused_fold(app),
            // Vim `zr` / `zR` (reduce fold / open all folds).
            (KeyCode::Char('r'), _) | (KeyCode::Char('R'), _) | (KeyCode::Char('a'), _) => {
                expand_all_repos(app)
            }
            // Match bare `Char('M')` (no SHIFT guard) to match the
            // codebase convention for capital-letter binds like `G` —
            // some terminals + CapsLock report uppercase without SHIFT.
            // Also accept lowercase `m` (Vim `zm`) for muscle-memory compat.
            (KeyCode::Char('M'), _) | (KeyCode::Char('m'), _) => fold_all_repos(app),
            _ => {} // Esc, unknown key, anything else: just clear.
        }
        return Ok(());
    }
    // Ctrl-X leader for pinned-command chord (mirrors the attached
    // view's binding). The next 1..9 fires the matching chip; any
    // other follow-up — including a second Ctrl-X — just clears the
    // leader. Completion is checked BEFORE re-arming so a double
    // Ctrl-X cancels the chord instead of getting stuck armed.
    if app.leader_pending {
        app.leader_pending = false;
        match k.code {
            KeyCode::Char('a') => Panel::Agents.open(app, Surface::Dashboard)?,
            KeyCode::Char(c @ '1'..='9') => {
                let idx = (c as u8 - b'1') as usize;
                fire_chip(app, idx).await;
            }
            _ => {}
        }
        return Ok(());
    }
    if k.code == LEADER_KEY && k.modifiers.contains(KeyModifiers::CONTROL) {
        app.leader_pending = true;
        app.leader_selected = 0;
        return Ok(());
    }
    match (k.code, k.modifiers) {
        // Clears a status filter set by clicking the header tally. A typed
        // `/` filter consumed the first Esc above, so with both active the
        // needle goes first and the status second.
        (KeyCode::Esc, _) if app.dashboard.status_filter.is_some() => {
            app.dashboard.status_filter = None;
        }
        // Esc closes the side panel — before it leaves the focus view —
        // but only a panel actually on screen; with a terminal too narrow
        // to show it, Esc does what it would without the panel.
        (KeyCode::Esc, _) if active_side_panel(app).open && app.side_panel_rect.is_some() => {
            active_side_panel(app).close();
        }
        (KeyCode::Esc, _) if app.dashboard.focused_repo.is_some() => leave_repo_focus(app),
        // The side panel: `c` toggles it, `1`–`7` pick its tab and
        // `<` / `>` step through them (opening it if closed). The focus
        // view has its own, open to start with.
        (KeyCode::Char('c'), _) => active_side_panel(app).toggle(),
        // `→` moves keyboard focus into the panel (see
        // `side_panel::focused_key`), opening it on Files if need be.
        (KeyCode::Right, _) => {
            active_side_panel(app).focus();
            save_focus_tab(app);
        }
        (KeyCode::Char(c @ '1'..='7'), _) => {
            let i = c as usize - '1' as usize;
            show_panel_tab(app, crate::ui::dashboard::side_panel::PanelTab::ALL[i]);
        }
        (KeyCode::Char('>'), _) => {
            active_side_panel(app).next_tab();
            save_focus_tab(app);
        }
        (KeyCode::Char('<'), _) => {
            active_side_panel(app).prev_tab();
            save_focus_tab(app);
        }
        (KeyCode::Char('f'), _) => toggle_repo_focus(app),
        // Page the focus view, so a workspace taller than the screen can
        // be read to its end.
        (KeyCode::PageDown, _) if app.dashboard.focused_repo.is_some() => {
            let page = app.dashboard.focus_page_lines();
            app.dashboard.scroll_focus(page);
        }
        (KeyCode::PageUp, _) if app.dashboard.focused_repo.is_some() => {
            let page = app.dashboard.focus_page_lines();
            app.dashboard.scroll_focus(-page);
        }
        (KeyCode::Char('}'), _) if app.dashboard.focused_repo.is_some() => {
            jump_focus_section(app, true);
        }
        (KeyCode::Char('{'), _) if app.dashboard.focused_repo.is_some() => {
            jump_focus_section(app, false);
        }
        (KeyCode::Char('['), _) => cycle_repo_focus(app, false),
        (KeyCode::Char(']'), _) => cycle_repo_focus(app, true),
        (KeyCode::Char('q'), _) => {
            if app.in_flight.is_empty() {
                app.quit = true;
            } else {
                let creates = app
                    .in_flight
                    .values()
                    .filter(|f| f.kind == crate::data::in_flight::InFlightKind::Create)
                    .count();
                app.modal = Some(Modal::ConfirmQuit {
                    creates,
                    archives: app.in_flight.len() - creates,
                });
            }
        }
        (KeyCode::Up, _) | (KeyCode::Char('k'), _) => {
            let max = app.selectable.len().saturating_sub(1);
            let idx = if app.dashboard.selected == 0 {
                max
            } else {
                app.dashboard.selected - 1
            };
            app.select_index(idx);
            // Clear any in-flight reply draft so it can't leak to the newly
            // selected workspace (draft is tied to the workspace at the time
            // keystrokes arrived, not to wherever the cursor ends up).
            app.dashboard.reply_draft.clear();
        }
        (KeyCode::Down, _) | (KeyCode::Char('j'), _) => {
            let max = app.selectable.len().saturating_sub(1);
            let idx = if app.dashboard.selected >= max {
                0
            } else {
                app.dashboard.selected + 1
            };
            app.select_index(idx);
            // Clear any in-flight reply draft (same rationale as Up/k above).
            app.dashboard.reply_draft.clear();
        }
        (KeyCode::Char('h'), _) => {
            let (group, on_member_row) = match app.selected_target() {
                Some(SelectionTarget::HiddenGroup { repo, rule }) => (Some((repo, rule)), false),
                Some(SelectionTarget::Workspace(id)) => (app.hidden_group_of(id), true),
                _ => (None, false),
            };
            match group {
                // A collapsed group row falls through to folding the repo.
                Some(g) if app.dashboard.expanded_hidden.contains(&g) => {
                    app.dashboard.expanded_hidden.remove(&g);
                    if on_member_row {
                        let (repo, rule) = g;
                        app.dashboard.selection = Some(SelectionTarget::HiddenGroup { repo, rule });
                    }
                }
                // In the focus view `h` folds the row's PR section instead.
                _ if app.dashboard.focused_repo.is_some() => {
                    if let Some(key) = selected_focus_section(app) {
                        set_focus_section_fold(app, key, true);
                    }
                }
                _ => set_focused_fold(app, true),
            }
        }
        (KeyCode::Char('l'), _) => match app.selected_target() {
            Some(SelectionTarget::Workspace(id)) => attach_workspace(app, id)?,
            Some(SelectionTarget::Repo(_)) => set_focused_fold(app, false),
            Some(SelectionTarget::HiddenGroup { repo, rule }) => {
                app.dashboard.expanded_hidden.insert((repo, rule));
            }
            Some(SelectionTarget::FocusSection { repo, section }) => {
                set_focus_section_fold(app, (repo, section), false)
            }
            Some(SelectionTarget::Elsewhere { uuid, .. }) => app.offer_pickup_elsewhere(&uuid),
            None => {}
        },
        (KeyCode::Enter, _) | (KeyCode::Char('i'), _) => match app.selected_target() {
            Some(SelectionTarget::Workspace(id)) => attach_workspace(app, id)?,
            Some(SelectionTarget::Repo(id)) => open_new_workspace(app, id, false, false),
            Some(SelectionTarget::HiddenGroup { repo, rule }) => {
                app.dashboard.expanded_hidden.insert((repo, rule));
            }
            Some(SelectionTarget::FocusSection { repo, section }) => {
                set_focus_section_fold(app, (repo, section), false)
            }
            Some(SelectionTarget::Elsewhere { uuid, .. }) => app.offer_pickup_elsewhere(&uuid),
            None => {}
        },
        (KeyCode::Char('n'), _) | (KeyCode::Char('N'), _) => {
            // Resolve target repo from the current selection. Falls back to the
            // first repo if nothing is selected (shouldn't normally happen).
            // Capital N opens the modal in YOLO mode (claude launches with
            // --dangerously-skip-permissions on every attach).
            let yolo = matches!(k.code, KeyCode::Char('N'));
            let repo_id = app
                .selected_repo()
                .or_else(|| app.repos.first().map(|r| r.id));
            if let Some(id) = repo_id {
                open_new_workspace(app, id, yolo, false);
            }
        }
        (KeyCode::Char('S'), _) => {
            // Capital S opens the modal with shared: true (tmux-shared
            // workspace, joinable by other users on the host via `tmux
            // attach`). Mirrors the n/N pattern above.
            let repo_id = app
                .selected_repo()
                .or_else(|| app.repos.first().map(|r| r.id));
            if let Some(id) = repo_id {
                open_new_workspace(app, id, false, true);
            }
        }
        (KeyCode::Char('H'), _) => Panel::RemoteHosts.open(app, Surface::Dashboard)?,
        (KeyCode::Char('e'), _) => {
            if let Some(SelectionTarget::Workspace(id)) = app.selected_target()
                && let Some(path) = app.workspace_path(id)
            {
                let cmd = app.store.get_setting("editor_cmd").ok().flatten();
                let r = crate::commands::external::open_in_editor(&path, cmd.as_deref());
                report_external_open(app, r);
            }
        }
        (KeyCode::Char('t'), _) => {
            if let Some(SelectionTarget::Workspace(id)) = app.selected_target()
                && let Some(path) = app.workspace_path(id)
            {
                let cmd = app.store.get_setting("terminal_cmd").ok().flatten();
                let r = crate::commands::external::open_in_terminal(&path, cmd.as_deref());
                report_external_open(app, r);
            }
        }
        (KeyCode::Char('v'), _) => {
            if let Some(SelectionTarget::Workspace(id)) = app.selected_target()
                && let Some(path) = app.workspace_path(id)
            {
                let cmd = app.store.get_setting("diff_cmd").ok().flatten();
                let base = crate::git::resolve_base_branch(&path).await;
                let r = crate::commands::external::open_diff(&path, &base, cmd.as_deref());
                report_external_open(app, r);
            }
            // 'v' on a Repo header is intentionally a no-op.
        }
        (KeyCode::Char('g'), _) => {
            if let Some(SelectionTarget::Workspace(id)) = app.selected_target()
                && let Some(path) = app.workspace_path(id)
            {
                let cmd = app.store.get_setting("lazygit_cmd").ok().flatten();
                let r = crate::commands::external::open_in_lazygit(&path, cmd.as_deref());
                report_external_open(app, r);
            }
            // 'g' on a Repo header is intentionally a no-op.
        }
        (KeyCode::Char('o'), _) => {
            if let Some(id) = selected_pr_workspace(app) {
                open_pr_for_workspace(app, id);
            }
        }
        // Shift+K on a repo header moves it up one slot.
        (KeyCode::Char('K'), _) => match app.selected_target() {
            Some(SelectionTarget::Repo(_)) => move_selected_repo(app, true)?,
            _ => Panel::ProcessList.open(app, Surface::Dashboard)?,
        },
        (KeyCode::Char('J'), _) => {
            // Shift+J on a repo header moves it down one slot. On a workspace
            // it's a no-op (J is otherwise unbound on the dashboard).
            if let Some(SelectionTarget::Repo(_)) = app.selected_target() {
                move_selected_repo(app, false)?;
            }
        }
        // Sync the workspace between machines, or stop.
        (KeyCode::Char('Y'), _) => app.offer_sync_toggle(),
        (KeyCode::Char('s'), _) => Panel::RepoSettings.open(app, Surface::Dashboard)?,
        (KeyCode::Char(','), _) => Panel::GlobalSettings.open(app, Surface::Dashboard)?,
        (KeyCode::Char('b'), _) => Panel::DetailBarLayout.open(app, Surface::Dashboard)?,
        (KeyCode::Char('d'), _) => {
            if let Some(SelectionTarget::Workspace(id)) = app.selected_target()
                // A workspace with any in-flight entry (create or archive)
                // already has a live cancellation handle and/or a worktree
                // being mutated; opening the archive confirm here would let
                // a second archive spawn on top of it, and the registry
                // insert on 'y' would clobber the existing entry so the
                // still-running operation's in_flight record — and its
                // cancel handle — becomes unreachable. Refuse silently, the
                // same way `attach_is_blocked` refuses attach.
                && !app.in_flight.contains_key(&id)
                && !app.sync_job_on(id)
            {
                let name = app
                    .workspaces
                    .iter()
                    .find(|(_, w)| w.id == id)
                    .map(|(_, w)| w.name.clone());
                if let Some(name) = name {
                    app.refresh_synced();
                    app.modal = Some(Modal::ConfirmArchive {
                        workspace_id: id,
                        name,
                        back_to: app.goes_back_to(id),
                    });
                }
            }
            // 'd' on a Repo header is intentionally a no-op.
        }
        (KeyCode::Char('T'), _) => {
            // Shift+T toggles a workspace between direct and tmux-shared,
            // via a confirmation modal (running sessions restart via
            // --continue). No-op on a Repo header — sharing is per-workspace.
            if let Some(SelectionTarget::Workspace(id)) = app.selected_target()
                && let Some((_, ws)) = app.workspaces.iter().find(|(_, w)| w.id == id)
            {
                let agents = app.store.workspace_agents(id)?;
                let running_count = agents
                    .iter()
                    .filter(|inst| app.instance_is_running(inst.id))
                    .count();
                app.modal = Some(Modal::ConfirmShare {
                    workspace_id: id,
                    name: ws.name.clone(),
                    to_shared: !ws.shared,
                    running_count,
                    stopped_count: agents.len() - running_count,
                });
            }
        }
        (KeyCode::Char('r'), _)
            if app.pm_visible && matches!(app.focus, crate::ui::PaneFocus::Dashboard) =>
        {
            // Manual refresh of the PM digest: nudge the throttled pollers
            // so the next tick refetches PR/diff state. Only fires from
            // Dashboard focus; PM-focused 'r' is handled above.
            nudge_status_refresh(app);
        }
        (KeyCode::Char('G'), _) if app.dashboard.focused_repo.is_some() => {
            app.dashboard.toggle_focus_grouping(&app.store);
        }
        (KeyCode::Char('G'), _) => app.dashboard.toggle_group_mode(),
        (KeyCode::Char('O'), _) => {
            app.dashboard.cycle_sort_mode(&app.store);
        }
        (KeyCode::Char('u'), _) => {
            app.dashboard.toggle_hide_unused_repos(&app.store);
        }
        (KeyCode::Char('z'), _) => {
            app.z_leader_pending = true;
        }
        (KeyCode::Char('/'), _) => {
            app.dashboard.filter = Some(String::new());
        }
        (KeyCode::Char('?'), _) => Panel::WorkspaceActions.open(app, Surface::Dashboard)?,
        (KeyCode::Char('#'), _) => Panel::WorkspaceTags.open(app, Surface::Dashboard)?,
        (KeyCode::Char('C'), _) => Panel::NameColor.open(app, Surface::Dashboard)?,
        (KeyCode::Char('F'), _) => Panel::HideRules.open(app, Surface::Dashboard)?,
        (KeyCode::Char('p'), _) => {
            // Closing drops the filter; opening must never inherit a
            // stale one either.
            app.pm_filter = None;
            if app.pm_visible {
                app.pm_visible = false;
                app.focus = crate::ui::PaneFocus::Dashboard;
            } else {
                app.pm_visible = true;
                app.pm_digest_selected = 0;
                app.focus = crate::ui::PaneFocus::ProjectManager;
            }
        }
        _ => {}
    }
    Ok(())
}

/// The updates panel's rows in order. Returns an owned Vec so the
/// borrow of `app` ends at the call — the caller mutates `app.modal` right
/// after. Both the key handler and `app::render` must derive row order from
/// identical inputs or the selection indices drift from the drawn rows.
pub(in crate::app::input) fn panel_order(
    app: &App,
    filter: Option<&str>,
) -> Vec<crate::ui::modal::PanelRow> {
    let now_ms = crate::util::time::now_ms();
    let inputs = crate::app::render::panel_inputs(app, now_ms);
    crate::ui::modal::panel_rows(&inputs, filter)
}

/// Keep the cursor on its row across a re-order (a sort cycle, a filter
/// edit, a group expanding) rather than on its index. Falls back to clamping
/// the old index into range when the row is gone from the new order — which
/// is what a filter that hid it does.
pub(in crate::app::input) fn reselect(
    selected: Option<&crate::ui::modal::PanelRow>,
    new_order: &[crate::ui::modal::PanelRow],
    old_index: usize,
) -> usize {
    if let Some(pos) = selected.and_then(|row| new_order.iter().position(|r| r == row)) {
        return pos;
    }
    old_index.min(new_order.len().saturating_sub(1))
}
