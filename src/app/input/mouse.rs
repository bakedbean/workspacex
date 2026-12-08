//! Mouse events: clicks, wheel, and the hit-testing that maps a cell
//! back to the pane, container, or row under the cursor.

use super::modal::remote::open_remote_host;
use super::*;
use crate::app::{App, SharedApp, attach_workspace};
use crate::ui::modal::Modal;
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

// Test-only imports: the moved test modules access `draw_for_test`,
// `AttachedState`, `Arc`, and `Mutex` through `super::*` glob imports
// that cascade from the surrounding `tests` module.

/// Whether a click landed inside `r`.
pub(in crate::app::input) fn rect_contains(
    r: &ratatui::layout::Rect,
    m: &crossterm::event::MouseEvent,
) -> bool {
    m.column >= r.x
        && m.column < r.x.saturating_add(r.width)
        && m.row >= r.y
        && m.row < r.y.saturating_add(r.height)
}

/// Returns the slot index of the detail-bar container under (col, row),
/// or None if no container rect matches.
pub(in crate::app::input) fn container_under_cursor(
    app: &App,
    col: u16,
    row: u16,
) -> Option<usize> {
    app.detail_container_rects
        .iter()
        .enumerate()
        .find_map(|(i, slot)| {
            let r = slot.as_ref()?;
            let in_rect = col >= r.x
                && col < r.x.saturating_add(r.width)
                && row >= r.y
                && row < r.y.saturating_add(r.height);
            if in_rect { Some(i) } else { None }
        })
}

/// Returns the `(session, rect)` of the attached-view pane under (col, row),
/// or None when the cursor is over chrome / no pane. Mirrors
/// `container_under_cursor`'s saturating bounds check.
pub(in crate::app::input) fn pane_under_cursor(
    app: &App,
    col: u16,
    row: u16,
) -> Option<(
    std::sync::Arc<crate::pty::session::Session>,
    ratatui::layout::Rect,
)> {
    app.attached_pane_rects.iter().find_map(|(session, r)| {
        let in_rect = col >= r.x
            && col < r.x.saturating_add(r.width)
            && row >= r.y
            && row < r.y.saturating_add(r.height);
        if in_rect {
            Some((std::sync::Arc::clone(session), *r))
        } else {
            None
        }
    })
}

/// Bump the scroll offset for container `slot` by `delta` rows. Clamped
/// to [0, u16::MAX] here; the next draw clamps further to the actual
/// content height in `render_container`.
pub(in crate::app::input) fn adjust_detail_scroll(
    app: &mut App,
    slot: usize,
    delta: u16,
    up: bool,
) {
    if slot >= app.detail_scroll_offsets.len() {
        app.detail_scroll_offsets.resize(slot + 1, 0);
    }
    let cur = app.detail_scroll_offsets[slot];
    app.detail_scroll_offsets[slot] = if up {
        cur.saturating_sub(delta)
    } else {
        cur.saturating_add(delta)
    };
}

pub(in crate::app::input) async fn handle_mouse(app: &mut App, shared: &SharedApp, m: MouseEvent) {
    if side_panel_resize(app, &m) || detail_bar_resize(app, &m) || detail_column_resize(app, &m) {
        return;
    }
    // The diff viewer covers the screen: every mouse event is its own.
    if matches!(app.modal, Some(Modal::FileDiff(..))) {
        super::modal::file_diff::mouse(app, m);
        return;
    }
    // The wheel over the side panel scrolls the panel, on whichever view
    // drew it (the dashboard or the attached view).
    if matches!(
        m.kind,
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
    ) && app.modal.is_none()
        && app.side_panel_rect.is_some_and(|r| rect_contains(&r, &m))
    {
        let up = matches!(m.kind, MouseEventKind::ScrollUp);
        active_side_panel(app).scroll_by(3, up);
        return;
    }
    // Detail-bar container scroll: consume wheel events on the Dashboard
    // view when the cursor is over a container rect. Fall through for
    // wheel events elsewhere (existing scroll_active routing).
    if matches!(
        m.kind,
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
    ) && matches!(app.view, crate::ui::View::Dashboard)
    {
        if let Some(slot) = container_under_cursor(app, m.column, m.row) {
            let up = matches!(m.kind, MouseEventKind::ScrollUp);
            adjust_detail_scroll(app, slot, 3, up);
            return;
        }
        let up = matches!(m.kind, MouseEventKind::ScrollUp);
        // In the repo focus view the wheel scrolls the rows: there is no
        // session pane on the dashboard for it to scroll instead.
        if app.dashboard.focused_repo.is_some() && app.modal.is_none() {
            app.dashboard.scroll_focus(if up { -3 } else { 3 });
            return;
        }
        // On the list, the wheel scrolls the rows apart from the selection,
        // so rows below the detail bar can be brought into view.
        if app.modal.is_none() {
            app.dashboard.scroll_list(if up { -3 } else { 3 });
            return;
        }
    }

    // Attached view: a plain wheel over a pane whose agent has mouse
    // reporting on is forwarded to that agent's PTY so it scrolls its own
    // view (notably its full-screen UI, where wsx has no scrollback).
    // Shift+wheel, panes without mouse mode, and scrolls over chrome all
    // fall through to `scroll_active` (wsx scrollback) below.
    if matches!(
        m.kind,
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
    ) && matches!(
        app.view,
        crate::ui::View::Attached(_) | crate::ui::View::AttachedRemote
    ) && !m.modifiers.contains(KeyModifiers::SHIFT)
    {
        if let Some((session, rect)) = pane_under_cursor(app, m.column, m.row) {
            let up = matches!(m.kind, MouseEventKind::ScrollUp);
            let rel_col = m.column.saturating_sub(rect.x).saturating_add(1);
            let rel_row = m.row.saturating_sub(rect.y).saturating_add(1);
            if let Some(bytes) = session.wheel_report_bytes(up, rel_col, rel_row) {
                let _ = session
                    .writer
                    .send(crate::pty::session::WriteReq::Bytes(bytes))
                    .await;
                return;
            }
        }
    }

    match m.kind {
        MouseEventKind::ScrollUp => scroll_active(app, 3, true),
        MouseEventKind::ScrollDown => scroll_active(app, 3, false),
        MouseEventKind::Down(MouseButton::Left) => {
            // A click over a panel abandons a `Ctrl-x` chord armed over it
            // (see `panel::switch`): the click may close the panel, and a
            // leader left armed would turn the next bare key into a chord.
            if app.modal.is_some() {
                app.leader_pending = false;
            }
            // If the usage-window picker is open, a click either applies the
            // option under the cursor or dismisses the picker (click-outside).
            if matches!(app.modal, Some(Modal::UsageWindowPicker { .. })) {
                if let Some(idx) = app.usage_window_option_rects.iter().position(|r| {
                    m.column >= r.x
                        && m.column < r.x.saturating_add(r.width)
                        && m.row >= r.y
                        && m.row < r.y.saturating_add(r.height)
                }) {
                    let win = crate::config::usage_window::UsageWindow::from_index(idx);
                    if let Err(e) = app
                        .store
                        .set_setting("usage_graph_window", win.as_setting())
                    {
                        tracing::warn!(error = %e, "failed to persist usage_graph_window");
                    }
                }
                app.modal = None;
                return;
            }

            // The name-color picker: a click either applies the swatch under
            // the cursor or dismisses the picker (click-outside), mirroring
            // the usage-window picker above.
            if let Some(Modal::NameColorPicker { workspace_id, .. }) = app.modal {
                let hit = app.name_color_swatch_rects.iter().find_map(|(idx, r)| {
                    let inside = m.column >= r.x
                        && m.column < r.x.saturating_add(r.width)
                        && m.row >= r.y
                        && m.row < r.y.saturating_add(r.height);
                    inside.then_some(*idx)
                });
                match hit {
                    Some(idx) => {
                        if let Err(e) = apply_name_color(app, workspace_id, Some(idx)) {
                            tracing::warn!(error = %e, "failed to apply clicked name color");
                        }
                    }
                    None => app.modal = None,
                }
                return;
            }

            // Any other open modal swallows left clicks wholesale: the click
            // rects below belong to chrome the modal is overlaying, and firing
            // them "through" it mutates state the modal assumes stable (e.g.
            // attaching mid-`RemoteListLoading`). One gate here instead of
            // per-arm checks so future click targets can't reopen the hole.
            if app.modal.is_some() {
                return;
            }

            // The attached ctrl-x menu opens in the bottom drawer, which paints
            // over the footer hints and pinned chips without being a modal.
            // Their rects are still live underneath, so a click there would
            // fire a hidden target (the ^x pill re-arms, sending a literal ^X).
            // Treat a click anywhere as click-outside: dismiss the menu.
            if app.leader_pending && matches!(app.view, crate::ui::View::Attached(_)) {
                app.leader_pending = false;
                return;
            }

            // A press on the side panel's left edge (or the gutter beside
            // it) starts dragging it to a new width.
            if app.side_panel_rect.is_some_and(|r| on_panel_edge(&r, &m)) {
                active_side_panel(app).resizing = true;
                return;
            }

            // A press on the detail bar's header or the rule under it (off
            // the header's PR chip) starts dragging the bar to a new height.
            if let Some(d) = app.detail_bar_drag
                && on_detail_bar_edge(&d.rect, &m)
                && !app.pr_link_rect.is_some_and(|(_, r)| rect_contains(&r, &m))
            {
                app.dashboard.detail_resize = Some(crate::ui::dashboard::DetailResize {
                    grab: m.row - d.rect.y,
                    from_row: m.row,
                    moved: false,
                    scope: crate::app::detail_bar_layout::bar_scope(app),
                });
                return;
            }

            // A press on a separator between detail-bar containers starts
            // dragging it sideways to share their width differently.
            if let Some((row, right)) = detail_separator_at(&app.detail_columns, &m) {
                app.dashboard.detail_column_resize =
                    Some(crate::ui::dashboard::DetailColumnResize {
                        row,
                        right,
                        from_column: m.column,
                        moved: false,
                        scope: crate::app::detail_bar_layout::bar_scope(app),
                    });
                return;
            }

            // The close button sits inside the pane rect, so it goes first.
            if let Some((path, _)) = app
                .attached_pane_close_rects
                .iter()
                .find(|(_, r)| rect_contains(r, &m))
            {
                let path = path.clone();
                if super::leader::close_split_pane(app, &path) {
                    return;
                }
            }

            if focus_pane_at(app, &m) {
                return;
            }

            // Footer keybind hint click → behave exactly like pressing the
            // printed key. The footer row doesn't overlap any other click
            // target, so this is checked first and returns early.
            if let Some(action) = app.footer_hint_rects.iter().find_map(|(r, a)| {
                let hit = m.column >= r.x
                    && m.column < r.x.saturating_add(r.width)
                    && m.row >= r.y
                    && m.row < r.y.saturating_add(r.height);
                hit.then_some(*a)
            }) {
                dispatch_footer_hint(app, action).await;
                return;
            }

            if let Some((idx, _)) = app.chip_rects.iter().copied().find(|(_, r)| {
                m.column >= r.x
                    && m.column < r.x.saturating_add(r.width)
                    && m.row >= r.y
                    && m.row < r.y.saturating_add(r.height)
            }) {
                fire_chip(app, idx).await;
            } else if let Some((idx, _)) = app.tag_chip_rects.iter().copied().find(|(_, r)| {
                m.column >= r.x
                    && m.column < r.x.saturating_add(r.width)
                    && m.row >= r.y
                    && m.row < r.y.saturating_add(r.height)
            }) {
                // A tag chip opens the body box for that tag straight away.
                if let Some(tag) = app.prompt_tags_cache.get(idx) {
                    app.modal = Some(Modal::PromptTag(crate::ui::modal::PromptTagModal::for_tag(
                        &tag.name,
                    )));
                }
            } else if app.tags_manager_rect.is_some_and(|r| {
                m.column >= r.x
                    && m.column < r.x.saturating_add(r.width)
                    && m.row >= r.y
                    && m.row < r.y.saturating_add(r.height)
            }) {
                // The manager chip is `^x <`.
                app.modal = Some(Modal::PromptTag(crate::ui::modal::PromptTagModal::pick()));
            } else if let Some((ws_id, _)) = app.attention_rects.iter().copied().find(|(_, r)| {
                m.column >= r.x
                    && m.column < r.x.saturating_add(r.width)
                    && m.row >= r.y
                    && m.row < r.y.saturating_add(r.height)
            }) {
                // Clicking an attention entry attaches to that workspace,
                // identical to `Enter` on the dashboard.
                if let Err(e) = attach_workspace(app, ws_id) {
                    tracing::warn!(error = %e, "failed to attach from attention click");
                }
            } else if app.attention_more_rect.is_some_and(|r| {
                m.column >= r.x
                    && m.column < r.x.saturating_add(r.width)
                    && m.row >= r.y
                    && m.row < r.y.saturating_add(r.height)
            }) {
                // Clicking the `… +N more` tail opens the updates panel,
                // identical to `Ctrl-x u`.
                app.modal = Some(Modal::UpdatesPanel {
                    selected: 0,
                    filter: None,
                });
            } else if let Some((inst, _)) = app.agent_chip_rects.iter().copied().find(|(_, r)| {
                m.column >= r.x
                    && m.column < r.x.saturating_add(r.width)
                    && m.row >= r.y
                    && m.row < r.y.saturating_add(r.height)
            }) {
                // Clicking an agent pill retargets the focused pane to that
                // instance, spawning its session if needed. A remote pane's
                // pill ids are positions among the host's agents instead.
                let switched = if matches!(app.view, crate::ui::View::AttachedRemote) {
                    usize::try_from(inst.0)
                        .map_err(|_| crate::error::Error::UserInput("bad agent pill".into()))
                        .and_then(|idx| crate::app::switch_remote_agent(app, idx))
                } else {
                    app.switch_focused_pane_to(inst)
                };
                if let Err(e) = switched {
                    tracing::warn!(error = %e, "failed to switch pane from agent-pill click");
                    if matches!(app.view, crate::ui::View::AttachedRemote) {
                        app.modal = Some(Modal::Error {
                            message: e.to_string(),
                        });
                    }
                }
            } else if let Some((ws_id, _)) = app.pr_link_rect.filter(|(_, r)| {
                m.column >= r.x
                    && m.column < r.x.saturating_add(r.width)
                    && m.row >= r.y
                    && m.row < r.y.saturating_add(r.height)
            }) {
                // Clicking the PR chip opens the PR in the browser.
                open_pr_for_workspace(app, ws_id);
            } else if let Some((ws_id, _)) =
                app.dashboard_pr_rects.iter().copied().find(|(_, r)| {
                    m.column >= r.x
                        && m.column < r.x.saturating_add(r.width)
                        && m.row >= r.y
                        && m.row < r.y.saturating_add(r.height)
                })
            {
                // Clicking a row's PR chip in the dashboard PR column opens
                // that PR in the browser, same as the detail-bar chip.
                open_pr_for_workspace(app, ws_id);
            } else if app
                .dashboard_unfocus_rect
                .is_some_and(|r| rect_contains(&r, &m))
            {
                // The focus view's `◂ all repos` link, same as Esc / `f`.
                leave_repo_focus(app);
            } else if let Some(&(index, _)) = app
                .side_panel_file_rects
                .iter()
                .find(|(_, r)| rect_contains(r, &m))
            {
                // A file in the side panel opens its diff.
                super::side_panel::open_file(app, shared, index);
            } else if let Some(tab) = panel_tab_click_target(app, &m) {
                // A side-panel tab shows that tab, same as `1`–`5`.
                show_panel_tab(app, tab);
            } else if let Some(key) = focus_section_click_target(app, &m) {
                // A PR-section header in the focus view folds or unfolds it.
                toggle_focus_section(app, key);
            } else if let Some(group) = focus_group_click_target(app, &m) {
                // A hidden group's row in the focus view expands or
                // collapses it.
                toggle_focus_group(app, group);
            } else if let Some(ws_id) = focus_row_click_target(app, &m) {
                // A click on a row in the focus view selects it and attaches,
                // same as Enter on the selected row.
                if let Err(e) = select_and_attach(app, ws_id) {
                    tracing::warn!(error = %e, "failed to attach from focus row click");
                }
            } else if let Some(rid) = repo_name_click_target(app, &m) {
                // A click on a repo header's name focuses that repo, same as
                // `f` on the header.
                enter_repo_focus(app, rid);
            } else if let Some((ws_id, _)) = app.procs_link_rect.filter(|(_, r)| {
                m.column >= r.x
                    && m.column < r.x.saturating_add(r.width)
                    && m.row >= r.y
                    && m.row < r.y.saturating_add(r.height)
            }) {
                // Clicking the running-process count opens the process-list
                // modal for that workspace, mirroring `K` on it.
                app.modal = Some(Modal::ProcessList {
                    workspace_id: ws_id,
                    selected: 0,
                    input: None,
                    notice: None,
                });
            } else if let Some(status) = status_click_target(app, &m) {
                // Clicking a header tally item filters the list to that
                // status; clicking the active one clears the filter.
                app.dashboard.toggle_status_filter(status);
            } else if let Some((idx, _)) = app.host_chip_rects.iter().copied().find(|(_, r)| {
                m.column >= r.x
                    && m.column < r.x.saturating_add(r.width)
                    && m.row >= r.y
                    && m.row < r.y.saturating_add(r.height)
            }) {
                // Clicking a `$hosts` chip opens that host's workspace list,
                // identical to picking it under `H`.
                if let Some(host) = app.remote_hosts_cache.get(idx).cloned() {
                    open_remote_host(app, shared, host.name, host.dest);
                }
            } else if app.usage_graph_rect.is_some_and(|r| {
                m.column >= r.x
                    && m.column < r.x.saturating_add(r.width)
                    && m.row >= r.y
                    && m.row < r.y.saturating_add(r.height)
            }) {
                // Clicking the footer activity graph opens the window picker,
                // seeded with the currently-applied window.
                let current = crate::config::usage_window::resolve(&app.store);
                app.modal = Some(Modal::UsageWindowPicker {
                    selected: current.index(),
                });
            }
        }
        _ => {}
    }
}

/// Focus the split pane under a click and take keyboard ownership back from
/// the side panel. Returns `true` (consuming the click) only when the hit
/// still resolves to a leaf of the live split tree.
fn focus_pane_at(app: &mut App, m: &MouseEvent) -> bool {
    let crate::ui::View::Attached(state) = &mut app.view else {
        return false;
    };
    let Some((path, _)) = app
        .attached_pane_focus_rects
        .iter()
        .find(|(p, r)| rect_contains(r, m) && state.tree.leaf_at(p).is_some())
    else {
        return false;
    };
    state.focus = path.clone();
    app.attached_panel.focused = false;
    true
}

/// Whether `m` is on the panel at `r`'s left edge or the gutter left of it.
fn on_panel_edge(r: &ratatui::layout::Rect, m: &MouseEvent) -> bool {
    (m.column == r.x || m.column.saturating_add(1) == r.x)
        && m.row >= r.y
        && m.row < r.y.saturating_add(r.height)
}

/// Route `m` to an in-flight side-panel drag; returns whether it was
/// consumed. Drags are input-only (the run loop coalesces events between
/// draws), so each event sets the width from its own column. A modal, a
/// view switch, a hidden panel, or a fresh press (a release lost outside
/// the terminal) cancels the drag and lets the event through.
fn side_panel_resize(app: &mut App, m: &MouseEvent) -> bool {
    if !(app.dashboard.panel.resizing
        || app.dashboard.focus_panel.resizing
        || app.attached_panel.resizing)
    {
        return false;
    }
    let rect = app.side_panel_rect;
    let live = app.modal.is_none() && active_side_panel(app).resizing;
    let (Some(r), true) = (rect, live) else {
        cancel_side_panel_resize(app);
        return false;
    };
    let release = match m.kind {
        MouseEventKind::Drag(MouseButton::Left) => false,
        MouseEventKind::Up(MouseButton::Left) => true,
        MouseEventKind::Down(_) => {
            cancel_side_panel_resize(app);
            return false;
        }
        _ => return false,
    };
    // The right edge holds still while the left one follows the pointer.
    let right = r.x.saturating_add(r.width);
    let width = active_side_panel(app).clamp_width(right.saturating_sub(m.column));
    app.dashboard.panel.width = Some(width);
    app.dashboard.focus_panel.width = Some(width);
    app.attached_panel.width = Some(width);
    if release {
        cancel_side_panel_resize(app);
        if let Err(e) = app.store.set_setting(
            crate::ui::dashboard::side_panel::WIDTH_SETTING,
            &width.to_string(),
        ) {
            tracing::warn!(error = %e, "failed to persist side_panel_width");
        }
    }
    true
}

/// Whether `m` is on the detail bar at `r`'s header row or the rule under it.
fn on_detail_bar_edge(r: &ratatui::layout::Rect, m: &MouseEvent) -> bool {
    m.row >= r.y
        && m.row <= r.y.saturating_add(1)
        && m.column >= r.x
        && m.column < r.x.saturating_add(r.width)
}

/// Route `m` to an in-flight detail-bar drag; returns whether it was
/// consumed. Like [`side_panel_resize`]: each event sets the height from
/// its own row, and a modal, a hidden bar, or a fresh press cancels it.
/// A press released without leaving its row is a click: it changes and
/// keeps nothing, so automatic sizing survives it.
fn detail_bar_resize(app: &mut App, m: &MouseEvent) -> bool {
    let Some(mut press) = app.dashboard.detail_resize else {
        return false;
    };
    // The selection moving to a bar of another scope also cancels it.
    let (Some(d), true) = (
        app.detail_bar_drag,
        app.modal.is_none() && crate::app::detail_bar_layout::bar_scope(app) == press.scope,
    ) else {
        app.dashboard.detail_resize = None;
        return false;
    };
    let release = match m.kind {
        MouseEventKind::Drag(MouseButton::Left) => false,
        MouseEventKind::Up(MouseButton::Left) => true,
        MouseEventKind::Down(_) => {
            app.dashboard.detail_resize = None;
            return false;
        }
        _ => return false,
    };
    press.moved |= m.row != press.from_row;
    app.dashboard.detail_resize = (!release).then_some(press);
    if !press.moved {
        return true;
    }
    let height = d.height_at(m.row, press.grab);
    // A repo with its own layout keeps its own height.
    let scope = press.scope;
    if let Err(e) = crate::app::detail_bar_layout::set_dragged_height(app, scope, height, release) {
        tracing::warn!(error = %e, "failed to persist the detail bar height");
    }
    true
}

/// The body row and the container right of the separator `m` is on, if
/// any. A separator sits one cell right of each column but the last,
/// spanning its rows. On a rule shared by two rows, the upper row's
/// separator wins.
fn detail_separator_at(
    rows: &[Vec<ratatui::layout::Rect>],
    m: &MouseEvent,
) -> Option<(usize, usize)> {
    rows.iter().enumerate().find_map(|(row, columns)| {
        columns
            .windows(2)
            .position(|pair| {
                let left = pair[0];
                m.column == left.x.saturating_add(left.width)
                    && m.row >= left.y
                    && m.row < left.y.saturating_add(left.height)
            })
            .map(|i| (row, i + 1))
    })
}

/// The column widths with the separator left of container `right` moved
/// to screen column `column`: only that container and the one before it
/// change, sharing their combined width, each keeping
/// [`DetailBarConfig::CONTAINER_MIN_WIDTH`] (or half the pair, if less).
///
/// [`DetailBarConfig::CONTAINER_MIN_WIDTH`]: crate::config::detail_bar_config::DetailBarConfig::CONTAINER_MIN_WIDTH
pub(in crate::app::input) fn detail_widths_at(
    columns: &[ratatui::layout::Rect],
    right: usize,
    column: u16,
) -> Option<Vec<u16>> {
    let (l, r) = (columns.get(right.checked_sub(1)?)?, columns.get(right)?);
    let pair = l.width + r.width;
    let lo = crate::config::detail_bar_config::DetailBarConfig::CONTAINER_MIN_WIDTH.min(pair / 2);
    let left = column.saturating_sub(l.x).clamp(lo, pair - lo);
    let mut widths: Vec<u16> = columns.iter().map(|c| c.width).collect();
    widths[right - 1] = left;
    widths[right] = pair - left;
    Some(widths)
}

/// Route `m` to an in-flight container-separator drag; returns whether it
/// was consumed. Like [`detail_bar_resize`]: each event sets the widths
/// from its own column, a modal, a hidden bar, or a fresh press cancels
/// it, and a press released without leaving its column is a click.
fn detail_column_resize(app: &mut App, m: &MouseEvent) -> bool {
    let Some(mut press) = app.dashboard.detail_column_resize else {
        return false;
    };
    if app.modal.is_some()
        || crate::app::detail_bar_layout::bar_scope(app) != press.scope
        || app
            .detail_columns
            .get(press.row)
            .is_none_or(|c| c.len() <= press.right)
    {
        app.dashboard.detail_column_resize = None;
        return false;
    }
    let release = match m.kind {
        MouseEventKind::Drag(MouseButton::Left) => false,
        MouseEventKind::Up(MouseButton::Left) => true,
        MouseEventKind::Down(_) => {
            app.dashboard.detail_column_resize = None;
            return false;
        }
        _ => return false,
    };
    press.moved |= m.column != press.from_column;
    app.dashboard.detail_column_resize = (!release).then_some(press);
    if !press.moved {
        return true;
    }
    let Some(row_widths) = detail_widths_at(&app.detail_columns[press.row], press.right, m.column)
    else {
        return true;
    };
    // Only the dragged row changes; other rows keep what they had. A repo
    // with its own layout keeps its own widths.
    let scope = press.scope;
    let mut widths = crate::app::detail_bar_layout::dragged_widths(app, scope).unwrap_or_default();
    if widths.len() <= press.row {
        widths.resize(press.row + 1, Vec::new());
    }
    widths[press.row] = row_widths;
    if let Err(e) = crate::app::detail_bar_layout::set_dragged_widths(app, scope, widths, release) {
        tracing::warn!(error = %e, "failed to persist the detail bar widths");
    }
    true
}

fn cancel_side_panel_resize(app: &mut App) {
    app.dashboard.panel.resizing = false;
    app.dashboard.focus_panel.resizing = false;
    app.attached_panel.resizing = false;
}
