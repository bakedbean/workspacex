//! Drawing the dashboard view: the workspace list, its columns, and
//! the detail bar pinned under it.

use super::*;
use crate::app::activity::classify_activity_with_events;
use crate::app::bell::alert_decision;
use crate::app::{App, SelectionTarget};
use crate::config::detail_bar_config::DetailBarConfig;
use crate::data::store::Store;
use crate::ui::dashboard::row::ColumnWidths;
use ratatui::layout::{Constraint, Direction, Layout};

/// The configured usage window plus its activity samples: the retained
/// hourly buckets aggregated into a fixed 24-bar, time-aligned sparkline
/// input. Shared by the dashboard footer and the attached bars — `$usage`
/// is a segment in all three bars, so both paths must derive the graph the
/// same way or the same theme would draw two different sparklines.
pub(super) fn usage_sparkline(app: &App) -> (crate::config::usage_window::UsageWindow, Vec<u32>) {
    let window = crate::config::usage_window::resolve(&app.store);
    let now_secs = crate::util::time::now_secs();
    let now_hour = now_secs - (now_secs % 3600);
    // VecDeque is non-contiguous; collect into a slice-able Vec so
    // aggregate_buckets can take it as `&[(u64, u32)]`.
    let history: Vec<(u64, u32)> = app.activity_history.iter().copied().collect();
    let activity =
        crate::ui::dashboard::sparkline::aggregate_buckets(&history, now_hour, window.hours(), 24);
    (window, activity)
}

/// The workspace list plus, when a workspace is selected, the detail bar
/// (or, for a selected repo header with a layout of its own, its bar).
pub(super) fn draw_dashboard(f: &mut ratatui::Frame, app: &mut App, area: ratatui::layout::Rect) {
    use crate::ui::dashboard;
    let selection_is_workspace =
        matches!(app.selected_target(), Some(SelectionTarget::Workspace(_)));
    let selection_is_repo = app.bar_repo_header().is_some();
    let detail_cfg = resolve_dashboard_detail_cfg(app);
    // A repo with its own layout has its own dragged sizes.
    let bar_scope = crate::app::detail_bar_layout::bar_scope(app);
    let column_weights = crate::app::detail_bar_layout::dragged_widths(app, bar_scope);
    // The repo focus view shows the full bar; too short for it, the bar
    // shrinks to its reply row rather than leaving.
    // A repo unregistered while focused ends the focus: left set, it would
    // keep the focus-only keys alive over the list.
    if let Some(rid) = app.dashboard.focused_repo
        && !app.repos.iter().any(|r| r.id == rid)
    {
        app.dashboard.focused_repo = None;
    }
    // Measured in the rows the bar shares with the list: less the footer
    // and, when it shows, the PM pane.
    let reply_only = app.dashboard.focused_repo.is_some()
        && detail_room(area.height.saturating_sub(1), app.pm_visible)
            < detail_cfg.minimum_height() + 10;
    // A repo header's bar shows once its layout holds a module; it has no
    // reply row, so a short focus view (which keeps only that) never shows it.
    let repo_bar_visible = selection_is_repo
        && !reply_only
        && detail_cfg.visible
        && detail_cfg.has_body()
        && area.height >= detail_cfg.minimum_height() + 10;
    let detail_visible = repo_bar_visible
        || selection_is_workspace
            && detail_cfg.visible
            && (reply_only || area.height >= detail_cfg.minimum_height() + 10);
    // If the bar is hidden but focus is on the reply input,
    // bounce focus back to Dashboard and drop the draft.
    if !detail_visible && matches!(app.focus, crate::ui::PaneFocus::DetailBarReply) {
        app.focus = crate::ui::PaneFocus::Dashboard;
        app.dashboard.reply_draft.clear();
    }
    app.settle_module_focus(detail_visible);
    // Carve a 1-row footer off the bottom of the full area so the
    // spec order (list / detail / pm / footer) is respected. The
    // detail and PM regions are placed ABOVE the footer row.
    let inner_area = if area.height > 1 {
        ratatui::layout::Rect {
            height: area.height - 1,
            ..area
        }
    } else {
        area
    };
    let footer_area = ratatui::layout::Rect {
        y: area.y + area.height.saturating_sub(1),
        height: 1,
        ..area
    };
    let (dashboard_area, detail_area, pm_area) = dashboard_regions(
        inner_area,
        app.pm_visible,
        detail_visible,
        &detail_cfg,
        reply_only,
        crate::app::detail_bar_layout::dragged_height(app, bar_scope),
    );
    // A full bar with a body to grow, and room to grow it in, can be
    // dragged taller or shorter by its top edge; the bounds are the ones
    // `dashboard_regions` sized it in.
    if let Some(rect) = detail_area.filter(|_| !reply_only) {
        let room = detail_room(inner_area.height, app.pm_visible);
        if let Some((min, max)) = detail_cfg.drag_bounds(room) {
            app.detail_bar_drag = Some(crate::app::DetailBarDrag { rect, min, max });
        }
    }
    let nerd_fonts = nerd_fonts_enabled(&app.store);

    // Build per-workspace inputs in V5 shape.
    let now_ms = crate::util::time::now_ms();
    let workspaces = build_workspace_items(app, &app.repos, now_ms, nerd_fonts);

    let (window, activity) = usage_sparkline(app);
    let fleet = crate::ui::bar::fleet::FleetStats::collect(app).to_vars();
    let column_widths = read_column_widths(&app.store);
    let repos = dashboard_repos(app, &app.repos);
    let hidden_repos = app.repos.len() - repos.len();
    let mut inputs = dashboard::DashboardInputs {
        repos,
        hidden_repos,
        elsewhere: app.elsewhere_items(&app.repos, now_ms),
        sync_notice: dashboard::synced::unreachable_text(&app.synced.failed),
        workspaces,
        activity: &activity,
        column_widths,
        nerd_fonts,
        fleet: &fleet,
        // Filled below, once the selection is reconciled.
        panel: None,
    };
    // Rebuild `selectable` in the V5 visible order (repos ordered
    // by persisted `sort_order`, priority-sort within repo, hide
    // folded workspaces, apply filter). Nav keys index into this Vec,
    // so it must match what the renderer emits below or the
    // selection will appear to skip rows / jump back.
    let new_selectable = dashboard::visible_targets(&inputs, &app.dashboard);
    let section_starts = dashboard::focus_section_starts(&inputs, &app.dashboard);
    // A selected row that a hide rule just swallowed lands on its group's
    // summary row rather than parking invisibly.
    if let Some(SelectionTarget::Workspace(id)) = app.dashboard.selection {
        if !new_selectable.contains(&SelectionTarget::Workspace(id)) {
            // `hidden_group_of` ignores filters, so check the group is drawn.
            let group = app
                .hidden_group_of(id)
                .map(|(repo, rule)| SelectionTarget::HiddenGroup { repo, rule })
                .filter(|g| new_selectable.contains(g));
            // Likewise a row that moved into a folded section.
            let header = || dashboard::folded_section_of(&inputs, &app.dashboard, id);
            if let Some(t) = group.or_else(header).filter(|t| new_selectable.contains(t)) {
                app.dashboard.selection = Some(t);
            }
        }
    }
    // Reconcile the durable selection against the rebuilt list every
    // frame. A temporarily-hidden target (folded repo / filter / quiet
    // repo) is PARKED on the same WorkspaceId rather than clamped onto a
    // neighbor, and restored when its row reappears. Running this
    // unconditionally (rather than only when `new_selectable` differs)
    // also drops a selection whose workspace was archived: `refresh()`
    // rebuilds `selectable` between draws, so the shape can be unchanged
    // here even though the target no longer exists.
    // Entering a focus view clears the selection; land on the first
    // workspace rather than the section header above it.
    if app.dashboard.selection.is_none() && app.dashboard.focused_repo.is_some() {
        if let Some(i) = new_selectable
            .iter()
            .position(|t| matches!(t, SelectionTarget::Workspace(_)))
        {
            app.dashboard.selected = i;
        }
    }
    let prev_selection = app.dashboard.selection.clone();
    let prev_selected = app.dashboard.selected;
    let (selection, selected) =
        dashboard::reconcile_selection(prev_selection, prev_selected, &new_selectable, |t| {
            app.selection_target_exists(t)
        });
    app.selectable = new_selectable;
    app.focus_section_starts = section_starts;
    app.dashboard.selection = selection;
    app.dashboard.selected = selected;
    // Gathered after reconciling, so a workspace a hide rule just folded
    // into its group never shows in the panel for that frame.
    let panel_state = if app.dashboard.focused_repo.is_some() {
        &app.dashboard.focus_panel
    } else {
        &app.dashboard.panel
    };
    inputs.panel = match app.dashboard.selection {
        Some(SelectionTarget::Workspace(id)) if panel_state.open => {
            side_panel_data(app, id, panel_state.tab.is_text())
        }
        _ => None,
    };
    let click_targets = dashboard::render_without_footer(
        f,
        dashboard_area,
        &inputs,
        &mut app.dashboard,
        app.tick,
        &app.theme,
        &app.bar_specs,
    );
    app.dashboard_pr_rects = click_targets.pr_chips;
    app.dashboard_status_rects = click_targets.statuses;
    app.dashboard_repo_name_rects = click_targets.repo_names;
    app.dashboard_focus_row_rects = click_targets.focus_rows;
    app.dashboard_focus_group_rects = click_targets.focus_groups;
    app.dashboard_focus_section_rects = click_targets.focus_sections;
    app.side_panel_tab_rects = click_targets.panel_tabs;
    app.side_panel_rect = click_targets.panel_area;
    app.side_panel_file_rects = click_targets.panel_files;
    app.dashboard_unfocus_rect = click_targets.unfocus;
    if let Some(pm_area) = pm_area {
        let digest = app.build_pm_digest();
        let selected = app
            .pm_digest_selected
            .min(crate::ui::pm_pane::card_count(&digest).saturating_sub(1));
        crate::ui::pm_pane::render_digest(
            f,
            pm_area,
            &digest,
            selected,
            app.focus,
            app.pm_filter.as_deref(),
            crate::util::time::now_ms(),
            &app.theme,
        );
    }
    if let (Some(detail_area), Some(SelectionTarget::Workspace(ws_id))) =
        (detail_area, app.selected_target())
    {
        if let Some((rid, ws)) = app.workspaces.iter().find(|(_, w)| w.id == ws_id) {
            if let Some(repo) = app.repos.iter().find(|r| r.id == *rid) {
                let now_ms = crate::util::time::now_ms();
                let ago_secs = workspace_age_secs(app, ws.id, now_ms);
                let status = app.classify_status(ws);
                let procs: &[crate::activity::proc::ProcInfo] = app
                    .workspace_processes
                    .get(&ws.id)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let global_pinned = app.store.get_setting("pinned_commands").ok().flatten();
                let pinned = crate::commands::pinned::resolve(
                    global_pinned.as_deref(),
                    repo.pinned_commands.as_deref(),
                );
                crate::app::reset_detail_scroll_on_target_change(
                    &mut app.detail_scroll_offsets,
                    &mut app.detail_scroll_last_target,
                    Some(crate::ui::detail_modules::BarTarget::Workspace(ws.id)),
                );
                // Built inline, not by a helper taking `&App`: the rows
                // borrow `app.workspaces` while `scroll_offsets` borrows
                // `app` mutably below. Only for a bar with a module that
                // reads them: each row's status is a store query.
                let wants_siblings = detail_cfg.containers().flatten().any(|id| {
                    app.registry
                        .get(id)
                        .is_some_and(|m| m.reads_repo_workspaces())
                });
                let repo_workspaces: Vec<crate::ui::detail_modules::RepoWorkspace<'_>> = app
                    .workspaces
                    .iter()
                    .filter(|(r, _)| wants_siblings && r == rid)
                    .map(|(_, w)| crate::ui::detail_modules::RepoWorkspace {
                        workspace: w,
                        status: app.classify_status(w),
                        pr_number: app.pr_number.get(&w.id).copied(),
                        lifecycle: app.pr_lifecycle.get(&w.id).copied(),
                        ago_secs: workspace_age_secs(app, w.id, now_ms),
                    })
                    .collect();
                let mut inputs = crate::ui::dashboard::detail::DetailInputs {
                    repo,
                    workspace: ws,
                    events: app.workspace_events.get(&ws.id),
                    recap: app.recaps.get(&ws.id),
                    procs,
                    subagents: app
                        .workspace_subagents
                        .get(&ws.id)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]),
                    usage: app
                        .workspace_events
                        .get(&ws.id)
                        .and_then(|e| app.session_usage.get(e.file_path.as_ref()?)),
                    diff: app.workspace_diff.get(&ws.id).copied(),
                    diff_per_file: app.workspace_diff_per_file.get(&ws.id),
                    git_status: app.workspace_status.get(&ws.id).copied(),
                    ahead_of_base: app.workspace_ahead_of_base.get(&ws.id).copied(),
                    // Only lists polled against the current base: a poll
                    // still in flight when the base changed must not draw
                    // the old base's commits, as the side panel guards too.
                    commits: app
                        .workspace_branch_lists
                        .get(&ws.id)
                        .filter(|l| Some(&l.base) == repo.base_branch.as_ref())
                        .map_or(&[], |l| l.commits.as_slice()),
                    files: app
                        .workspace_branch_lists
                        .get(&ws.id)
                        .filter(|l| Some(&l.base) == repo.base_branch.as_ref())
                        .map(|l| l.files.as_slice()),
                    base: repo.base_branch.as_deref(),
                    lifecycle: app.pr_lifecycle.get(&ws.id).copied(),
                    pr_title: None,
                    pr_number: app.pr_number.get(&ws.id).copied(),
                    review: app.pr_review.get(&ws.id).copied(),
                    unresolved: app.pr_unresolved.get(&ws.id).copied(),
                    status,
                    ago_secs,
                    reply_draft: &app.dashboard.reply_draft,
                    reply_focused: matches!(app.focus, crate::ui::PaneFocus::DetailBarReply),
                    events_scanned: app.workspace_events_scanned.contains(&ws.id),
                    repo_workspaces: &repo_workspaces,
                    config: &detail_cfg,
                    registry: &app.registry,
                    pinned: &pinned,
                    bar_specs: &app.bar_specs,
                    fleet: &fleet,
                    scroll_offsets: &mut app.detail_scroll_offsets,
                    column_weights: column_weights.as_deref(),
                    // Field accesses, not a method: `scroll_offsets`
                    // borrows `app` mutably alongside.
                    module_focus: matches!(app.focus, crate::ui::PaneFocus::DetailModule)
                        .then_some(app.detail_module_focus.as_deref())
                        .flatten()
                        .map(|id| crate::ui::dashboard::detail::ModuleFocus {
                            id,
                            cursor: app.module_cursor.get(id).map(String::as_str),
                        }),
                };
                let out = if reply_only {
                    let out = crate::ui::dashboard::detail::render_reply_only(
                        f,
                        detail_area,
                        &mut inputs,
                        &app.theme,
                    );
                    // No container drew, so no module offers a Tab stop.
                    app.detail_drawn_slots = Some(vec![false; detail_cfg.containers().count()]);
                    out
                } else {
                    let out = crate::ui::dashboard::detail::render(
                        f,
                        detail_area,
                        &mut inputs,
                        &app.theme,
                    );
                    // Mid-drag, the rule under the header (the drag handle)
                    // draws highlighted, as the side panel's edge does.
                    if app.dashboard.detail_resize.is_some() && detail_area.height > 1 {
                        let rule = ratatui::layout::Rect {
                            y: detail_area.y + 1,
                            height: 1,
                            ..detail_area
                        };
                        f.buffer_mut().set_style(rule, app.theme.selected_style());
                    }
                    // Likewise the separator being dragged sideways.
                    if let Some(sep) = app
                        .dashboard
                        .detail_column_resize
                        .and_then(|p| out.columns.get(p.row)?.get(p.right.wrapping_sub(1)))
                    {
                        let sep = ratatui::layout::Rect {
                            x: sep.x + sep.width,
                            width: 1,
                            ..*sep
                        };
                        f.buffer_mut().set_style(sep, app.theme.selected_style());
                    }
                    app.detail_columns = out.columns.clone();
                    app.detail_drawn_slots =
                        Some(out.container_rects.iter().map(Option::is_some).collect());
                    out
                };
                app.detail_container_rects = out.container_rects;
                app.pr_link_rect = out.pr_link_rect.map(|r| (ws.id, r));
                if !out.chip_rects.is_empty() {
                    app.chip_rects = out.chip_rects;
                    app.pinned_commands_cache = pinned;
                }
            }
        }
    }
    if let (Some(detail_area), Some(rid)) = (detail_area, app.bar_repo_header()) {
        draw_repo_bar(
            f,
            app,
            detail_area,
            rid,
            &detail_cfg,
            column_weights.as_deref(),
        );
    }
    // Render footer below detail/PM so the spec order
    // list / detail / pm / footer is respected.
    let now_ms = crate::util::time::now_ms_u64();
    let notice = app
        .theme_notice(now_ms)
        .or_else(|| app.module_notice(now_ms))
        .map(str::to_string);
    // Read each frame, like the pinned commands above, so an edit to
    // `shared_hosts` shows without a restart — but only when the theme
    // places `$hosts`, which the bundled one doesn't.
    let hosts = if crate::ui::bar::dashboard_footer_shows(&app.bar_specs, "hosts") {
        crate::commands::shared_hosts::list(&app.store).unwrap_or_default()
    } else {
        Vec::new()
    };
    let footer = dashboard::render_footer(
        f,
        footer_area,
        &activity,
        &app.theme,
        &app.bar_specs,
        window.label(),
        matches!(app.selected_target(), Some(SelectionTarget::Workspace(_))),
        selected_badge_offers_setup_log(app),
        notice.as_deref(),
        &hosts,
        &fleet,
    );
    app.usage_graph_rect = footer.graph;
    app.footer_hint_rects = footer.hints;
    app.host_chip_rects = footer.hosts;
    app.remote_hosts_cache = hosts;
}

/// Whether the selected workspace's lifecycle badge points at a setup log,
/// which is what puts the `? l  setup log` hint in the footer. The badge is
/// a two-cell glyph with nowhere to put that, and `[setup-failed]` with no
/// route to the reason is a dead end.
fn selected_badge_offers_setup_log(app: &App) -> bool {
    let Some(SelectionTarget::Workspace(ws_id)) = app.selected_target() else {
        return false;
    };
    let Some((_, ws)) = app.workspaces.iter().find(|(_, w)| w.id == ws_id) else {
        return false;
    };
    lifecycle_badge_for(
        &ws.state,
        &ws.setup_status,
        app.in_flight.get(&ws_id).map(|f| f.kind),
    )
    .is_some_and(|b| b.offers_setup_log())
}

/// Derive a row's lifecycle badge. A live `in_flight` entry always wins:
/// it proves work is running right now, whereas the persisted statuses
/// describe how the last attempt ended.
pub(crate) fn lifecycle_badge_for(
    state: &crate::data::store::WorkspaceState,
    setup_status: &crate::data::store::SetupStatus,
    in_flight: Option<crate::data::in_flight::InFlightKind>,
) -> Option<crate::ui::dashboard::row::LifecycleBadge> {
    use crate::data::in_flight::InFlightKind;
    use crate::data::store::{SetupStatus, WorkspaceState};
    use crate::ui::dashboard::row::LifecycleBadge;

    match in_flight {
        Some(InFlightKind::Create) => return Some(LifecycleBadge::Provisioning),
        Some(InFlightKind::Archive) => return Some(LifecycleBadge::Archiving),
        None => {}
    }
    match (state, setup_status) {
        (WorkspaceState::Failed, _) => Some(LifecycleBadge::NoWorktree),
        (_, SetupStatus::Failed) => Some(LifecycleBadge::SetupFailed),
        (_, SetupStatus::Cancelled) => Some(LifecycleBadge::SetupCancelled),
        // A persisted `Running` with no registry entry is crash residue that
        // `sweep_stale_running` already resolved before the first draw.
        _ => None,
    }
}

/// The side panel's data for workspace `id`: its branch, its repo's base,
/// and the commit and file lists — only lists polled against the current
/// base, so a changed Base branch never shows the old base's lists.
/// Shared by the dashboard and the attached view.
///
/// The text tabs' prose is gathered only `with_prose`, for a panel on one
/// of them: it costs a row build and copies of the prompt and recap.
pub(crate) fn side_panel_data(
    app: &App,
    id: crate::data::store::WorkspaceId,
    with_prose: bool,
) -> Option<crate::ui::dashboard::side_panel::PanelData> {
    let (rid, ws) = app.workspaces.iter().find(|(_, w)| w.id == id)?;
    let repo = app.repos.iter().find(|r| r.id == *rid)?;
    let lists = app
        .workspace_branch_lists
        .get(&id)
        .filter(|l| Some(&l.base) == repo.base_branch.as_ref())
        .cloned();
    Some(crate::ui::dashboard::side_panel::PanelData {
        workspace_id: id,
        branch: ws.branch.clone(),
        base: repo.base_branch.clone(),
        lists,
        ahead: app.workspace_ahead_of_base.get(&id).copied(),
        prose: if with_prose {
            panel_prose(app, ws)
        } else {
            Default::default()
        },
        subagents: app
            .workspace_subagents
            .get(&id)
            .cloned()
            .unwrap_or_default(),
    })
}

/// The side panel's text tabs for `ws`: its first prompt, recap and the
/// agent's latest message in full.
fn panel_prose(
    app: &App,
    ws: &crate::data::store::Workspace,
) -> crate::ui::dashboard::side_panel::PanelProse {
    use crate::ui::dashboard::column_content::ColumnBody;
    let now_ms = crate::util::time::now_ms();
    let row = build_row_inputs(app, ws, now_ms, false);
    let recap = app.recaps.get(&ws.id);
    // A blank full form falls back to the short one.
    fn text(t: &Option<String>) -> Option<&str> {
        t.as_deref().map(str::trim).filter(|t| !t.is_empty())
    }
    let field = |full: &Option<String>, short: &Option<String>| {
        text(full).or(text(short)).map(String::from)
    };
    let (goal, next, state) = recap.map_or((None, None, None), |r| {
        (
            field(&r.goal, &r.goal_short),
            field(&r.next, &r.next_short),
            field(&r.state, &r.state_short),
        )
    });
    let has_recap = goal.is_some() || next.is_some() || state.is_some();
    let events = app.workspace_events.get(&ws.id);
    let prompt = events.and_then(|e| e.first_user_text.clone());
    let chat = events.and_then(|e| e.last_assistant_text.clone());
    let recap_age = recap
        .filter(|r| r.updated_at > 0)
        .map(|r| (now_ms.saturating_sub(r.updated_at) / 1000).max(0) as u64);
    // The fallback is the initial prompt for an idle workspace; the Prompt
    // tab shows that, so it isn't passed off as something the agent said.
    let same = |a: &str, b: &str| a.split_whitespace().eq(b.split_whitespace());
    let last = match row.column.as_ref().map(|c| &c.body) {
        Some(ColumnBody::Fallback { text, .. })
            if !has_recap && !prompt.as_deref().is_some_and(|p| same(p, text)) =>
        {
            Some(text.clone())
        }
        _ => None,
    };
    crate::ui::dashboard::side_panel::PanelProse {
        prompt,
        goal,
        next,
        state,
        stale: crate::ui::dashboard::tall::stale_recap_age(recap_age, row.ago_secs),
        last,
        chat,
    }
}

/// Build one workspace's dashboard row inputs: status classification, live
/// peer agents, activity age, and the assorted per-row cache lookups the
/// renderer needs. Extracted from the per-workspace loop in `draw` so it's
/// callable directly from tests without spinning up a `TestBackend` frame.
/// Seconds since a workspace was last active, or `None` if nothing has ever
/// recorded activity for it.
///
/// Prefers whichever signal is more recent. `session.activity_ms` only exists
/// for workspaces wsx is currently attached to, so a detached workspace — and
/// every workspace right after a wsx restart — has only the event log to go
/// on. The JSONL event's own `timestamp_ms` (parsed from the line's
/// `timestamp` field) is the actual event time; deliberately NOT
/// `last_log_activity_ms`, which is the wall-clock time when wsx observed the
/// log growing and gets stamped to "now" on the first tail pass after startup,
/// which would make every workspace claim the same age from zero.
///
/// Shared by the dashboard rows and the detail bar so the two cannot report
/// different ages for the same workspace — and because the dashboard's recency
/// ordering keys off this, a row missing its age sorts as never-active.
pub(crate) fn workspace_age_secs(
    app: &App,
    ws_id: crate::data::store::WorkspaceId,
    now_ms: i64,
) -> Option<u64> {
    workspace_last_active_ms(app, ws_id).map(|last_ms| ((now_ms - last_ms).max(0) / 1000) as u64)
}

/// Epoch-ms of a workspace's last activity, or `None` if nothing has ever
/// recorded any — the signal [`workspace_age_secs`] ages. The attached
/// top bar orders on this directly: whole-second ages tie and untie as
/// the clock ticks, which would swap two quiet workspaces every second.
pub(crate) fn workspace_last_active_ms(
    app: &App,
    ws_id: crate::data::store::WorkspaceId,
) -> Option<i64> {
    let session_last_ms = app
        .primary_instance(ws_id)
        .and_then(|i| app.sessions.get(i))
        .map(|s| s.activity_ms.load(std::sync::atomic::Ordering::Relaxed) as i64)
        .unwrap_or(0);
    let event_last_ms = app
        .workspace_events
        .get(&ws_id)
        .and_then(|e| e.latest.as_ref().map(|ev| ev.timestamp_ms))
        .unwrap_or(0);
    let last_ms = session_last_ms.max(event_last_ms);
    (last_ms != 0).then_some(last_ms)
}

/// The repos the dashboard lists: every repo, or with `u`'s
/// `hide_unused_repos` on, only those with a workspace. The focused repo
/// always stays, so hiding can't drop the focus view out from under the user.
/// Nav (`visible_targets`) reads the same list, so rows and selection agree.
///
/// `repos` is `app.repos` passed separately, as in `build_workspace_items`.
pub(crate) fn dashboard_repos<'a>(
    app: &App,
    repos: &'a [crate::data::store::Repo],
) -> Vec<&'a crate::data::store::Repo> {
    repos
        .iter()
        .filter(|r| {
            !app.dashboard.hide_unused_repos
                || app.dashboard.focused_repo == Some(r.id)
                || app.workspaces.iter().any(|(rid, _)| *rid == r.id)
                || app.has_elsewhere(r)
        })
        .collect()
}

/// Every workspace as a dashboard item, in repo order. The dashboard list
/// and the workspace-updates panel both draw from this, so a row's status,
/// age, PR state and diff can't differ between the two.
///
/// `repos` is `app.repos` passed separately so the items borrow only the
/// repo list: `draw_dashboard` goes on to write other `App` fields while
/// holding them.
pub(crate) fn build_workspace_items<'a>(
    app: &App,
    repos: &'a [crate::data::store::Repo],
    now_ms: i64,
    nerd_fonts: bool,
) -> Vec<crate::ui::dashboard::WorkspaceItem<'a>> {
    let mut workspaces = Vec::new();
    for repo in repos {
        for (rid, ws) in &app.workspaces {
            if *rid != repo.id {
                continue;
            }
            let row = build_row_inputs(app, ws, now_ms, nerd_fonts);
            workspaces.push(crate::ui::dashboard::WorkspaceItem {
                repo,
                workspace_id: ws.id,
                status: row.status,
                hide: app.hide_subject_with_age(ws.id, row.ago_secs),
                // Only the focus view reads this, and only for its repo, so
                // skip cloning every recap on ordinary list frames.
                detail: if app.dashboard.focused_repo == Some(repo.id) {
                    crate::ui::dashboard::tall::WorkspaceDetail {
                        recap: app.recaps.get(&ws.id).cloned(),
                        git: app.workspace_status.get(&ws.id).copied(),
                        ahead_of_base: app.workspace_ahead_of_base.get(&ws.id).copied(),
                        base_branch: repo.base_branch.clone(),
                        first_prompt: app
                            .workspace_events
                            .get(&ws.id)
                            .and_then(|e| e.first_user_text.clone()),
                        recap_age_secs: app
                            .recaps
                            .get(&ws.id)
                            .filter(|r| r.updated_at > 0)
                            .map(|r| (now_ms.saturating_sub(r.updated_at) / 1000).max(0) as u64),
                        commit_sizes: app
                            .workspace_branch_lists
                            .get(&ws.id)
                            .map(|l| crate::ui::dashboard::tall::commit_sizes(&l.commits))
                            .unwrap_or_default(),
                        model_tokens: app.workspace_events.get(&ws.id).and_then(|e| {
                            crate::ui::detail_modules::session_summary::format_chip_model_tokens(
                                e,
                                app.usage_of(e),
                            )
                        }),
                        series: app
                            .series
                            .iter()
                            .find(|s| s.parts.iter().any(|p| p.workspace_id == ws.id))
                            .and_then(|s| {
                                crate::ui::dashboard::tall::series_slice(s, ws.id, |id| {
                                    app.pr_number
                                        .get(&id)
                                        .copied()
                                        .zip(app.pr_lifecycle.get(&id).copied())
                                })
                            }),
                    }
                } else {
                    Default::default()
                },
                row,
            });
        }
    }
    workspaces
}

pub(super) fn build_row_inputs(
    app: &App,
    ws: &crate::data::store::Workspace,
    now_ms: i64,
    nerd_fonts: bool,
) -> crate::ui::dashboard::row::RowInputs {
    let status = app.classify_status(ws);
    let session = app
        .primary_instance(ws.id)
        .and_then(|i| app.sessions.get(i));
    let secs = workspace_age_secs(app, ws.id, now_ms);
    let badge = lifecycle_badge_for(
        &ws.state,
        &ws.setup_status,
        app.in_flight.get(&ws.id).map(|f| f.kind),
    );
    let undelivered_mail = app.stuck_mail.contains(&ws.id);
    // Badge liveness: a running client in this wsx (the tmux
    // attach client) or a detached-but-alive server session
    // (from the throttled has-session sweep) both mean the
    // agent is alive in tmux right now.
    let session_running = session.as_ref().is_some_and(|s| {
        matches!(
            *s.status.read().unwrap(),
            crate::pty::session::SessionStatus::Running { .. }
        )
    });
    let shared_active = ws.shared && (session_running || app.shared_detached.contains(&ws.id));
    crate::ui::dashboard::row::RowInputs {
        agent: ws.agent,
        // Peers only, primary excluded — it renders unconditionally as
        // the rightmost bar. Order is roster order (creation time), so a
        // newly added peer lands next to the primary.
        peers: app
            .strip_instances(ws.id)
            .into_iter()
            .filter(|inst| !inst.is_primary)
            .map(|inst| crate::ui::dashboard::row::PeerIndicator {
                agent: inst.agent,
                // Exited instances were filtered by strip_instances. No
                // session/output yet is not activity; a repaint only lights
                // this identity cell, never changes the workspace status.
                active: app.peer_is_active(inst.id),
            })
            .collect(),
        status,
        branch: ws.branch.clone(),
        pr_number: app.pr_number.get(&ws.id).copied(),
        procs: app
            .workspace_processes
            .get(&ws.id)
            .map(|v| v.len() as u32)
            .unwrap_or(0),
        diff: app.workspace_diff.get(&ws.id).copied(),
        column: Some(crate::ui::dashboard::column_content::row_column(
            status,
            app.workspace_events.get(&ws.id),
            now_ms,
            app.fresh_reported_status(ws.id),
            app.recaps.get(&ws.id),
        )),
        ago_secs: secs,
        last_active_ms: workspace_last_active_ms(app, ws.id),
        selected: matches!(app.selected_target(),
            Some(SelectionTarget::Workspace(id)) if id == ws.id),
        yolo: ws.yolo,
        badge,
        undelivered_mail,
        sync: app.sync_badge(ws.id, now_ms),
        shared: ws.shared,
        shared_active,
        lifecycle: app.pr_lifecycle.get(&ws.id).copied(),
        review: app.pr_review.get(&ws.id).copied(),
        unresolved: app.pr_unresolved.get(&ws.id).copied(),
        comments: app.pr_comments.get(&ws.id).copied(),
        nerd_fonts,
        name_color: ws.name_color.map(crate::config::name_color::color),
        workspace_id: ws.id,
        has_multi_pane_layout: app.workspaces_with_multi_pane_layouts.contains(&ws.id),
        tags: ws.tags.clone(),
    }
}

/// Draw repo `rid`'s header bar into `area` and record what the mouse and
/// module focus need from it, as the workspace bar does.
fn draw_repo_bar(
    f: &mut ratatui::Frame,
    app: &mut App,
    area: ratatui::layout::Rect,
    rid: crate::data::store::RepoId,
    cfg: &DetailBarConfig,
    column_weights: Option<&[Vec<u16>]>,
) {
    let Some(repo) = app.repos.iter().find(|r| r.id == rid) else {
        return;
    };
    crate::app::reset_detail_scroll_on_target_change(
        &mut app.detail_scroll_offsets,
        &mut app.detail_scroll_last_target,
        Some(crate::ui::detail_modules::BarTarget::Repo(rid)),
    );
    let now_ms = crate::util::time::now_ms();
    let workspaces: Vec<crate::ui::detail_modules::RepoWorkspace<'_>> = app
        .workspaces
        .iter()
        .filter(|(r, _)| *r == rid)
        .map(|(_, ws)| crate::ui::detail_modules::RepoWorkspace {
            workspace: ws,
            status: app.classify_status(ws),
            pr_number: app.pr_number.get(&ws.id).copied(),
            lifecycle: app.pr_lifecycle.get(&ws.id).copied(),
            ago_secs: workspace_age_secs(app, ws.id, now_ms),
        })
        .collect();
    let mut inputs = crate::ui::dashboard::detail::RepoBarInputs {
        repo,
        workspaces: &workspaces,
        config: cfg,
        registry: &app.registry,
        scroll_offsets: &mut app.detail_scroll_offsets,
        column_weights,
        module_focus: matches!(app.focus, crate::ui::PaneFocus::DetailModule)
            .then_some(app.detail_module_focus.as_deref())
            .flatten()
            .map(|id| crate::ui::dashboard::detail::ModuleFocus {
                id,
                cursor: app.module_cursor.get(id).map(String::as_str),
            }),
    };
    let out = crate::ui::dashboard::detail::render_repo_bar(f, area, &mut inputs, &app.theme);
    if app.dashboard.detail_resize.is_some() && area.height > 1 {
        // The rule under the header is the drag handle, as on the
        // workspace bar.
        let rule = ratatui::layout::Rect {
            y: area.y + 1,
            height: 1,
            ..area
        };
        f.buffer_mut().set_style(rule, app.theme.selected_style());
    }
    if let Some(sep) = app
        .dashboard
        .detail_column_resize
        .and_then(|p| out.columns.get(p.row)?.get(p.right.wrapping_sub(1)))
    {
        let sep = ratatui::layout::Rect {
            x: sep.x + sep.width,
            width: 1,
            ..*sep
        };
        f.buffer_mut().set_style(sep, app.theme.selected_style());
    }
    app.detail_columns = out.columns;
    app.detail_drawn_slots = Some(out.container_rects.iter().map(Option::is_some).collect());
    app.detail_container_rects = out.container_rects;
}

/// Resolve the detail-bar config for the current selection. A selected
/// repo header (or, in the focus view, a selection that isn't a workspace)
/// gets its own bar's config (`repo_bar_config`, no global
/// layout). When a workspace is selected, uses its repo's override;
/// otherwise uses global-only (no repo override applies when no repo is
/// in focus).
pub(crate) fn resolve_dashboard_detail_cfg(app: &App) -> DetailBarConfig {
    if let Some(rid) = app.bar_repo_header() {
        if let Some(repo) = app.repos.iter().find(|r| r.id == rid) {
            return crate::config::detail_bar_config::resolve_repo_bar(repo);
        }
    }
    if let Some(SelectionTarget::Workspace(ws_id)) = app.selected_target() {
        if let Some((rid, _)) = app.workspaces.iter().find(|(_, w)| w.id == ws_id) {
            if let Some(repo) = app.repos.iter().find(|r| r.id == *rid) {
                return crate::config::detail_bar_config::resolve(repo, &app.store);
            }
        }
    }
    crate::config::detail_bar_config::resolve_global_only(&app.store)
}

/// Carve the dashboard area into list / detail / pm regions based on
/// whether PM is visible and whether a workspace is selected.
/// Rows the PM pane takes under the detail bar in a `total`-row area.
fn pm_height(total: u16) -> u16 {
    ((u32::from(total) * 33 / 100) as u16).max(6)
}

/// Rows the list and the detail bar share in a `total`-row area: all of
/// it, less the PM pane's when it shows.
fn detail_room(total: u16, pm_visible: bool) -> u16 {
    if pm_visible {
        total.saturating_sub(pm_height(total))
    } else {
        total
    }
}

pub(super) fn dashboard_regions(
    area: ratatui::layout::Rect,
    pm_visible: bool,
    detail_visible: bool,
    detail_cfg: &DetailBarConfig,
    reply_only: bool,
    chosen_detail_h: Option<u16>,
) -> (
    ratatui::layout::Rect,
    Option<ratatui::layout::Rect>,
    Option<ratatui::layout::Rect>,
) {
    let pm_h = pm_height(area.height);
    let detail_h = if reply_only {
        crate::ui::dashboard::detail::reply_only_height(detail_cfg)
    } else {
        detail_cfg.height_for(detail_room(area.height, pm_visible), chosen_detail_h)
    };
    match (pm_visible, detail_visible) {
        (false, false) => (area, None, None),
        (false, true) => {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(0), Constraint::Length(detail_h)])
                .split(area);
            (chunks[0], Some(chunks[1]), None)
        }
        (true, false) => {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
                .split(area);
            (chunks[0], None, Some(chunks[1]))
        }
        (true, true) => {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Min(0),
                    Constraint::Length(detail_h),
                    Constraint::Length(pm_h),
                ])
                .split(area);
            (chunks[0], Some(chunks[1]), Some(chunks[2]))
        }
    }
}

/// Resolve the dashboard's user-tunable column widths from settings,
/// clamped to safe min/max. Unset or unparseable values fall back to the
/// defaults (28 / 16).
pub(super) fn read_column_widths(store: &Store) -> ColumnWidths {
    use crate::ui::dashboard::row::{ColumnWidths, DEFAULT_BRANCH_WIDTH, DEFAULT_PR_WIDTH};
    let branch = store
        .get_setting("dashboard_branch_width")
        .ok()
        .flatten()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_BRANCH_WIDTH);
    let pr = store
        .get_setting("dashboard_pr_width")
        .ok()
        .flatten()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_PR_WIDTH);
    ColumnWidths::clamped(branch, pr)
}

#[cfg(test)]
mod layout_indicator_cache_tests {
    use super::*;
    use std::path::PathBuf;

    #[tokio::test]
    async fn app_refresh_populates_layout_indicator_cache_from_store() {
        use crate::data::store::{NewWorkspace, Store};
        use crate::ui::split::{SplitDirection, SplitTree};
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "x")
            .unwrap();
        let a = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "a",
                branch: "x/a",
                worktree_path: std::path::Path::new("/tmp/r/a"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        let ta = crate::ui::split::AttachTarget {
            workspace_id: a,
            instance: crate::data::store::AgentInstanceId(a.0),
        };
        let mut pair = SplitTree::Leaf(ta);
        pair.split(&[], SplitDirection::Vertical, ta);
        store.set_workspace_layout(a, &pair, &[1]).unwrap();
        let mut app = App::new(store, PathBuf::from("/tmp/wsx-test")).unwrap();
        assert!(
            app.workspaces_with_multi_pane_layouts.contains(&a),
            "cache should contain anchor with multi-pane layout"
        );
        // Replace with a single-pane layout — should drop from the cache after refresh.
        app.store
            .set_workspace_layout(a, &SplitTree::Leaf(ta), &[])
            .unwrap();
        app.refresh().unwrap();
        assert!(
            !app.workspaces_with_multi_pane_layouts.contains(&a),
            "single-pane layouts should not appear in the cache"
        );
    }
}

#[cfg(test)]
mod selection_anchoring_tests {
    //! Integration tests driving the real `draw` → `reconcile_selection`
    //! wiring through ratatui's `TestBackend`. These exercise the fold →
    //! park → restore cycle and the archive fallback that the pure
    //! `reconcile_selection` unit tests cannot reach (the behavior lives in
    //! the per-frame render wiring, not the pure function).
    use super::*;
    use crate::data::store::{NewWorkspace, RepoId, Store, WorkspaceId};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::path::{Path, PathBuf};

    fn app_with_two_workspaces() -> (App, RepoId, WorkspaceId, WorkspaceId) {
        let store = Store::open_in_memory().unwrap();
        let repo = store.add_repo(Path::new("/tmp/r"), "r", "x").unwrap();
        let mk = |name: &str, branch: &str, wt: &str| {
            store
                .insert_workspace(&NewWorkspace {
                    repo_id: repo,
                    name,
                    branch,
                    worktree_path: Path::new(wt),
                    yolo: false,
                    agent: crate::pty::session::AgentKind::Claude,
                    shared: false,
                })
                .unwrap()
        };
        let a = mk("a", "x/a", "/tmp/r/a");
        let b = mk("b", "x/b", "/tmp/r/b");
        let app = App::new(store, PathBuf::from("/tmp/wsx-test")).unwrap();
        (app, repo, a, b)
    }

    fn draw_once(app: &mut App) {
        let backend = TestBackend::new(120, 40);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| super::draw_for_test(f, app)).unwrap();
    }

    /// Select B, fold its repo so B's row vanishes from the list. Selection
    /// must stay anchored to B (parked) across frames rather than jumping to a
    /// neighbor, then restore — with the highlight index pointing back at B —
    /// when the repo is expanded again. This is the #168 regression guard.
    #[test]
    fn selection_parks_on_folded_workspace_and_restores() {
        let (mut app, repo, _a, b) = app_with_two_workspaces();
        let repo_key = repo.0 as u64;

        // Force the repo expanded so both workspace rows are selectable, then
        // select B.
        app.dashboard.folded.insert(repo_key, false);
        draw_once(&mut app);
        let idx = app
            .selectable
            .iter()
            .position(|t| *t == SelectionTarget::Workspace(b))
            .expect("B selectable while expanded");
        app.select_index(idx);
        draw_once(&mut app);
        assert_eq!(app.selected_target(), Some(SelectionTarget::Workspace(b)));

        // Fold the repo: B's row disappears. Selection must PARK on B.
        app.dashboard.folded.insert(repo_key, true);
        draw_once(&mut app);
        assert_eq!(
            app.selected_target(),
            Some(SelectionTarget::Workspace(b)),
            "selection parked on B while its row is hidden"
        );
        // Steady state: another frame must not drift the parked selection.
        draw_once(&mut app);
        assert_eq!(
            app.selected_target(),
            Some(SelectionTarget::Workspace(b)),
            "selection stays parked across frames"
        );

        // Expand again: B reappears, selection restored AND the nav cursor
        // resolves back to B's row.
        app.dashboard.folded.insert(repo_key, false);
        draw_once(&mut app);
        assert_eq!(app.selected_target(), Some(SelectionTarget::Workspace(b)));
        assert_eq!(
            app.selectable.get(app.dashboard.selected).cloned(),
            Some(SelectionTarget::Workspace(b)),
            "highlight index restored to B"
        );
    }

    /// When the selected workspace is deleted (archive flow calls
    /// `delete_workspace` then `refresh`), selection must fall back to a live
    /// target and never keep pointing at the gone workspace.
    #[test]
    fn selection_falls_back_when_selected_workspace_archived() {
        let (mut app, repo, _a, b) = app_with_two_workspaces();
        let repo_key = repo.0 as u64;

        app.dashboard.folded.insert(repo_key, false);
        draw_once(&mut app);
        let idx = app
            .selectable
            .iter()
            .position(|t| *t == SelectionTarget::Workspace(b))
            .expect("B selectable while expanded");
        app.select_index(idx);
        draw_once(&mut app);
        assert_eq!(app.selected_target(), Some(SelectionTarget::Workspace(b)));

        // Delete B and refresh, exactly as the archive flow does.
        app.store.delete_workspace(b).unwrap();
        app.refresh().unwrap();
        app.dashboard.folded.insert(repo_key, false);
        draw_once(&mut app);

        let sel = app.selected_target();
        assert!(sel.is_some(), "selection falls back to a live target");
        assert_ne!(
            sel,
            Some(SelectionTarget::Workspace(b)),
            "selection no longer points at the deleted workspace"
        );
        assert!(
            app.selection_target_exists(sel.unwrap()),
            "fallback target actually exists"
        );
    }
}

#[cfg(test)]
mod cold_start_bell_tests {
    //! The bell loop's cold-start suppression must key on "did this
    //! workspace exist when wsx started", not on wall-clock elapsed
    //! since startup — the first JSONL scan of each workspace is queued
    //! behind the sequential 2s poll loop (git status, diff stats, a
    //! `gh` network call per workspace), so with many workspaces the
    //! first observation of later ones lands long after any fixed
    //! window and used to ring once per already-waiting workspace.
    use crate::app::App;
    use crate::data::store::{NewWorkspace, Store, WorkspaceId};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::path::{Path, PathBuf};

    fn draw_once(app: &mut App) {
        let backend = TestBackend::new(120, 40);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| super::draw_for_test(f, app)).unwrap();
    }

    /// Simulate the tail loop's first successful scan of a workspace
    /// whose agent is already waiting: mark it scanned and give it an
    /// events entry that classifies as `Complete` (a user interrupt is
    /// the smallest fixture that derives an alertable StoppedKind).
    fn first_scan_sees_complete(app: &mut App, id: WorkspaceId) {
        let evt = crate::activity::events::WorkspaceEvents {
            last_user_interrupted: true,
            ..Default::default()
        };
        app.workspace_events.insert(id, evt);
        app.workspace_events_scanned.insert(id);
    }

    #[test]
    fn startup_workspace_stays_silent_even_when_first_scan_is_slow() {
        let store = Store::open_in_memory().unwrap();
        let repo = store.add_repo(Path::new("/tmp/r"), "r", "x").unwrap();
        let a = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "a",
                branch: "x/a",
                worktree_path: Path::new("/tmp/r/a"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        // Workspace exists BEFORE App::new — it was present at startup.
        // No time manipulation: suppression is identity-based, so this
        // holds however long the first scan takes.
        let mut app = App::new(store, PathBuf::from("/tmp/wsx-test")).unwrap();
        first_scan_sees_complete(&mut app, a);
        draw_once(&mut app);
        assert!(
            app.pending_bells.is_empty(),
            "first observation of a startup workspace must not ring, however late the scan"
        );
        assert!(
            app.workspace_needs_attention.contains(&a),
            "visual attention marker still surfaces"
        );
    }

    #[test]
    fn workspace_created_after_startup_rings_on_first_observation() {
        let store = Store::open_in_memory().unwrap();
        let mut app = App::new(store, PathBuf::from("/tmp/wsx-test")).unwrap();
        // Workspace appears AFTER startup (created / imported mid-session).
        let b = app.test_workspace("fresh");
        first_scan_sees_complete(&mut app, b);
        draw_once(&mut app);
        assert_eq!(
            app.pending_bells.len(),
            1,
            "an already-alertable workspace that appears mid-session must ring"
        );
    }
}

#[cfg(test)]
mod build_row_inputs_tests {
    //! Exercises `build_row_inputs` directly rather than through a
    //! `TestBackend` frame — it's the extracted per-workspace loop body from
    //! `draw`, so calling it needs only an `App` and a `Workspace`, not a
    //! full render pass. `test_workspace` / `test_spawn_session` are the
    //! `pub(crate)` fixture helpers from `app::strip_instances_tests`.
    use super::*;
    use crate::pty::session::{AgentKind, SessionStatus};

    fn test_app() -> App {
        let store = crate::data::store::Store::open_in_memory().unwrap();
        App::new(store, std::path::PathBuf::from("/tmp/wsx-test")).unwrap()
    }

    /// `build_row_inputs` takes `&Workspace`, not a `WorkspaceId` — look the
    /// row up from `app.workspaces` the same way `draw`'s loop does.
    fn row_inputs(
        app: &App,
        ws: crate::data::store::WorkspaceId,
    ) -> crate::ui::dashboard::row::RowInputs {
        let (_, workspace) = app
            .workspaces
            .iter()
            .find(|(_, w)| w.id == ws)
            .expect("workspace present after refresh");
        build_row_inputs(app, workspace, crate::util::time::now_ms(), true)
    }

    #[test]
    fn row_animates_while_a_peer_works_after_the_primary_finishes() {
        use crate::activity::events::{StopReason, WorkspaceEvents};
        use crate::ui::dashboard::{row, status::Status};
        use std::sync::atomic::Ordering;

        let mut app = test_app();
        let ws = app.test_workspace("peer-activity");
        let primary = app
            .store
            .add_primary_agent(ws, AgentKind::Claude, 1)
            .unwrap();
        // Same-kind peers must be distinguished by instance, not agent kind.
        let peer = app
            .store
            .add_workspace_agent(ws, AgentKind::Claude)
            .unwrap();
        app.refresh().unwrap();
        app.test_spawn_session(primary.id, SessionStatus::Running { pid: 1 });
        app.test_spawn_session(peer.id, SessionStatus::Running { pid: 2 });
        app.workspace_events.insert(
            ws,
            WorkspaceEvents {
                last_stop_reason: Some(StopReason::EndTurn),
                last_completed_turn_text: Some("Primary result".into()),
                ..Default::default()
            },
        );
        let theme = crate::ui::theme::Theme::wsx();
        let session = app.sessions.get(peer.id).unwrap();
        assert_eq!(row_inputs(&app, ws).status, Status::Complete);
        let initial_line = row::render(
            &row_inputs(&app, ws),
            row::ColumnWidths::default().with_agent(2),
            0,
            &theme,
            160,
        );
        assert_eq!(initial_line.spans[0].content, "▎");

        session
            .activity_ms
            .store(crate::util::time::now_ms_u64(), Ordering::Relaxed);
        let inputs = row_inputs(&app, ws);
        assert_eq!(inputs.status, Status::Complete);
        for (tick, glyph) in [(0, '⠋'), (1, '⠙')] {
            let line = row::render(
                &inputs,
                row::ColumnWidths::default().with_agent(2),
                tick,
                &theme,
                160,
            );
            assert_eq!(line.spans[0].content, glyph.to_string());
            assert!(line.spans.iter().any(|span| span.content.contains('✓')));
            assert!(
                line.spans
                    .iter()
                    .any(|span| span.content.contains("Primary result"))
            );
        }
        let sections = crate::ui::dashboard::by_attention::partition(
            vec![crate::ui::dashboard::by_attention::FlatRow {
                repo_name: "peer-activity".into(),
                row: inputs,
            }],
            vec![],
        );
        assert!(sections.working.is_empty());
        assert_eq!(sections.recent.len(), 1);

        // The peer cell stops animating when output leaves the active window.
        session
            .activity_ms
            .store(crate::util::time::now_ms_u64() - 2_000, Ordering::Relaxed);
        assert_eq!(row_inputs(&app, ws).status, Status::Complete);
        let quiet_line = row::render(
            &row_inputs(&app, ws),
            row::ColumnWidths::default().with_agent(2),
            0,
            &theme,
            160,
        );
        assert_eq!(quiet_line.spans[0].content, "▎");

        // Recent output cannot keep an exited peer active.
        session
            .activity_ms
            .store(crate::util::time::now_ms_u64(), Ordering::Relaxed);
        *session.status.write().unwrap() = SessionStatus::Exited { code: 0 };
        let exited_line = row::render(
            &row_inputs(&app, ws),
            row::ColumnWidths::default().with_agent(2),
            0,
            &theme,
            160,
        );
        assert_eq!(exited_line.spans[0].content, " ");
    }

    #[test]
    fn peer_activity_does_not_hide_a_primary_question() {
        use crate::activity::events::{StopReason, WorkspaceEvents};
        use crate::ui::dashboard::status::Status;

        let mut app = test_app();
        let ws = app.test_workspace("peer-question");
        app.store
            .add_primary_agent(ws, AgentKind::Claude, 1)
            .unwrap();
        let peer = app.store.add_workspace_agent(ws, AgentKind::Codex).unwrap();
        app.refresh().unwrap();
        app.test_spawn_session(peer.id, SessionStatus::Running { pid: 2 });
        app.sessions.get(peer.id).unwrap().activity_ms.store(
            crate::util::time::now_ms_u64(),
            std::sync::atomic::Ordering::Relaxed,
        );
        assert_eq!(row_inputs(&app, ws).status, Status::Idle);
        app.workspace_events.insert(
            ws,
            WorkspaceEvents {
                last_stop_reason: Some(StopReason::EndTurn),
                last_assistant_text: Some("Which approach?".into()),
                ..Default::default()
            },
        );
        assert_eq!(row_inputs(&app, ws).status, Status::Question);
        let line = crate::ui::dashboard::row::render(
            &row_inputs(&app, ws),
            crate::ui::dashboard::row::ColumnWidths::default().with_agent(2),
            0,
            &crate::ui::theme::Theme::wsx(),
            160,
        );
        assert_eq!(line.spans[0].content, "⠋");
        assert_eq!(
            line.spans[0].style.fg,
            crate::ui::theme::Theme::wsx()
                .agent_style(AgentKind::Codex)
                .fg,
        );
        assert!(line.spans.iter().any(|span| span.content.contains('?')));
    }

    /// A workspace with no live PTY — detached, or every workspace right
    /// after a wsx restart — still has a real last-activity time recorded in
    /// its event log. The row must report it: `ago_secs` is the dashboard's
    /// recency sort key, so sourcing it from the session alone would drop
    /// every cold workspace into the never-active bucket and leave a blocked
    /// one unpinnable.
    #[test]
    fn row_age_comes_from_the_event_log_when_no_session_is_running() {
        let mut app = test_app();
        let ws = app.test_workspace("cold");
        app.store
            .add_primary_agent(ws, AgentKind::Claude, 1)
            .unwrap();
        app.refresh().unwrap();
        let now = crate::util::time::now_ms();
        app.workspace_events.insert(
            ws,
            crate::activity::events::WorkspaceEvents {
                latest: Some(crate::activity::events::EventSnapshot {
                    kind: crate::activity::events::EventKind::AssistantText,
                    display: "asked you something".into(),
                    timestamp_ms: now - 90_000,
                }),
                ..Default::default()
            },
        );

        let ago = row_inputs(&app, ws).ago_secs;
        assert!(
            matches!(ago, Some(secs) if (85..=95).contains(&secs)),
            "expected ~90s from the event log, got {ago:?}"
        );
    }

    /// The live session is the fresher signal whenever it has one — the event
    /// log lags it.
    #[test]
    fn row_age_prefers_the_session_over_an_older_event() {
        let mut app = test_app();
        let ws = app.test_workspace("live");
        let primary = app
            .store
            .add_primary_agent(ws, AgentKind::Claude, 1)
            .unwrap();
        app.refresh().unwrap();
        app.test_spawn_session(primary.id, SessionStatus::Running { pid: 1 });
        let now = crate::util::time::now_ms();
        if let Some(inst) = app.primary_instance(ws)
            && let Some(session) = app.sessions.get(inst)
        {
            session
                .activity_ms
                .store((now - 5_000) as u64, std::sync::atomic::Ordering::Relaxed);
        }
        app.workspace_events.insert(
            ws,
            crate::activity::events::WorkspaceEvents {
                latest: Some(crate::activity::events::EventSnapshot {
                    kind: crate::activity::events::EventKind::AssistantText,
                    display: "older".into(),
                    timestamp_ms: now - 600_000,
                }),
                ..Default::default()
            },
        );

        let ago = row_inputs(&app, ws).ago_secs;
        assert!(
            matches!(ago, Some(secs) if secs <= 10),
            "expected the ~5s session time to win, got {ago:?}"
        );
    }

    #[test]
    fn row_peers_exclude_the_primary_and_dead_agents() {
        let mut app = test_app();
        let ws = app.test_workspace("multi");
        let primary = app
            .store
            .add_primary_agent(ws, AgentKind::Claude, 1)
            .unwrap();
        let live_peer = app.store.add_workspace_agent(ws, AgentKind::Codex).unwrap();
        let dead_peer = app.store.add_workspace_agent(ws, AgentKind::Pi).unwrap();
        app.refresh().unwrap();
        app.test_spawn_session(primary.id, SessionStatus::Running { pid: 1 });
        app.test_spawn_session(live_peer.id, SessionStatus::Running { pid: 2 });
        app.test_spawn_session(dead_peer.id, SessionStatus::Exited { code: 0 });

        let peers: Vec<_> = row_inputs(&app, ws)
            .peers
            .iter()
            .map(|peer| peer.agent)
            .collect();
        assert_eq!(
            peers,
            vec![AgentKind::Codex],
            "primary and dead peer excluded"
        );
    }

    #[test]
    fn row_peers_include_registered_peers_with_no_session_after_a_restart() {
        let mut app = test_app();
        let ws = app.test_workspace("restarted");
        app.store
            .add_primary_agent(ws, AgentKind::Claude, 1)
            .unwrap();
        app.store.add_workspace_agent(ws, AgentKind::Codex).unwrap();
        app.refresh().unwrap();
        // No sessions at all: this is the state right after a wsx restart,
        // where the previous process killed every PTY on quit but the roster
        // rows survive in the DB.
        let peers: Vec<_> = row_inputs(&app, ws)
            .peers
            .iter()
            .map(|peer| peer.agent)
            .collect();
        assert_eq!(
            peers,
            vec![AgentKind::Codex],
            "a registered peer with no session this run still gets a bar"
        );
    }

    #[test]
    fn row_peers_are_empty_when_the_workspace_was_never_attached() {
        let mut app = test_app();
        let ws = app.test_workspace("cold");
        app.store
            .add_primary_agent(ws, AgentKind::Claude, 1)
            .unwrap();
        app.refresh().unwrap();
        // No sessions spawned at all.
        assert!(row_inputs(&app, ws).peers.is_empty());
    }
}

/// Re-classify every workspace's activity and commit the result: the
/// `workspace_activity` map, the needs-attention set, and any bells to ring.
/// Called from `draw()` for every view — the attached view's top bar and the
/// terminal bell depend on this running while you are attached, not only
/// while the dashboard is on screen.
pub(super) fn refresh_activity(app: &mut App) {
    let notifications_on = notifications_enabled(&app.store);
    let now_ms = crate::util::time::now_ms();
    // Commit the new activity states. Fires the bell on:
    //   - transition from any non-alertable state into
    //     AwaitingAnswer / Complete / Awaiting / Stalled,
    //   - transition between two different alertable states
    //     (e.g. Complete -> Awaiting when a permission prompt
    //     arrives while the user hasn't yet replied to the prior
    //     end_turn).
    // Activity is not recorded — and the bell is not considered —
    // until the tail loop has scanned the workspace's JSONL at
    // least once (see `workspace_events_scanned`). Without that
    // gate the classifier flickers from a provisional Active to
    // a real AwaitingAnswer/Complete the instant events arrive,
    // which would ring on cold start for every already-waiting
    // workspace. Once scanned, the first observation still skips
    // the bell (see `alert_decision`) so the visual marker can
    // surface alertable state without making noise. Does NOT
    // re-fire while an alertable state persists across polls.
    //
    // Keeps the legacy `ActivityState` vocabulary (via
    // `classify_activity_with_events`) for the bell pipeline —
    // the V5 `Status` enum is for display only and would lose the
    // `Active`/`Off`/`Awaiting` distinctions `alert_decision`
    // depends on.
    for (_rid, ws) in &app.workspaces {
        let session = app
            .primary_instance(ws.id)
            .and_then(|i| app.sessions.get(i));
        let running = session.as_ref().is_some_and(|s| {
            matches!(
                *s.status.read().unwrap(),
                crate::pty::session::SessionStatus::Running { .. }
            )
        });
        let secs = session.as_ref().map(|s| s.idle_secs().unwrap_or(0));
        let awaiting = app.awaiting_permission(ws.id).is_some();
        let stopped_kind = app
            .workspace_events
            .get(&ws.id)
            .and_then(crate::app::derive_stopped_kind);
        let stalled = app
            .workspace_events
            .get(&ws.id)
            .is_some_and(|e| e.is_stalled(now_ms, 60_000));
        let activity =
            classify_activity_with_events(secs, running, awaiting, stopped_kind, stalled);
        if app.workspace_events_scanned.contains(&ws.id) {
            let prev = app.workspace_activity.get(&ws.id).copied();
            let startup_workspace = app.startup_workspace_ids.contains(&ws.id);
            let (mark_attention, fire_bell) =
                alert_decision(prev, activity, notifications_on, startup_workspace);
            if mark_attention {
                app.workspace_needs_attention.insert(ws.id);
            }
            if fire_bell {
                app.pending_bells.push(activity);
            }
            app.workspace_activity.insert(ws.id, activity);
        }
    }
}

/// `selected_badge_offers_setup_log` — which selections put the
/// `? l  setup log` hint in the footer.
#[cfg(test)]
mod setup_log_hint_tests {
    use super::*;
    use crate::data::in_flight::InFlight;
    use crate::data::progress::SetupProgress;
    use crate::data::store::{NewWorkspace, SetupStatus, WorkspaceState};

    fn app_with_workspace() -> (App, crate::data::store::WorkspaceId) {
        let store = Store::open_in_memory().unwrap();
        let repo_id = store
            .add_repo(std::path::Path::new("/tmp/r"), "repo", "")
            .unwrap();
        let ws_id = store
            .insert_workspace(&NewWorkspace {
                repo_id,
                name: "alpha",
                branch: "repo/alpha",
                worktree_path: std::path::Path::new("."),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        let mut app = App::new(store, std::path::PathBuf::from("/tmp/wsx-test")).unwrap();
        app.refresh().unwrap();
        app.selectable = vec![SelectionTarget::Workspace(ws_id)];
        app.select_index(0);
        (app, ws_id)
    }

    /// The point of the hint: a `[setup-failed]` workspace is exactly the one
    /// whose user needs to be told the log exists.
    #[test]
    fn a_failed_setup_offers_its_log() {
        let (mut app, ws_id) = app_with_workspace();
        app.store
            .set_setup_status(ws_id, SetupStatus::Failed)
            .unwrap();
        app.refresh().unwrap();
        assert!(selected_badge_offers_setup_log(&app));
    }

    #[test]
    fn a_healthy_workspace_gets_no_hint() {
        let (mut app, ws_id) = app_with_workspace();
        app.store.set_setup_status(ws_id, SetupStatus::Ok).unwrap();
        app.refresh().unwrap();
        assert!(
            !selected_badge_offers_setup_log(&app),
            "no badge, nothing to point at"
        );
    }

    /// A create still running has a live tail to offer, so the hint shows
    /// while it provisions too.
    #[test]
    fn work_in_flight_offers_its_live_tail() {
        let (mut app, ws_id) = app_with_workspace();
        app.in_flight.insert(
            ws_id,
            InFlight::create(
                SetupProgress::shared(),
                tokio_util::sync::CancellationToken::new(),
            ),
        );
        assert!(selected_badge_offers_setup_log(&app));
    }

    /// A worktree that was never created never reached the setup phase, so
    /// there is no log and the hint would be a dead end.
    #[test]
    fn a_missing_worktree_offers_nothing() {
        let (mut app, ws_id) = app_with_workspace();
        app.store
            .set_workspace_state(ws_id, WorkspaceState::Failed)
            .unwrap();
        app.refresh().unwrap();
        assert!(!selected_badge_offers_setup_log(&app));
    }

    #[test]
    fn a_repo_header_selection_offers_nothing() {
        let (mut app, _) = app_with_workspace();
        let repo_id = app.repos[0].id;
        app.selectable = vec![SelectionTarget::Repo(repo_id)];
        app.select_index(0);
        assert!(!selected_badge_offers_setup_log(&app));
    }
}

#[cfg(test)]
mod repo_bar_tests {
    use super::*;
    use crate::data::store::{NewWorkspace, Store};
    use crate::ui::detail_modules::{DetailContext, DetailModule, ModuleScope, RepoContext};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::text::Line;
    use std::path::{Path, PathBuf};

    /// A repo-header module that names the repo and counts its workspaces.
    struct RepoModule;
    impl DetailModule for RepoModule {
        fn id(&self) -> &str {
            "repo_mod"
        }
        fn title(&self) -> &str {
            "REPO MOD"
        }
        fn scope(&self) -> ModuleScope {
            ModuleScope::Repo
        }
        fn lines(&self, _ctx: &DetailContext<'_>, _width: u16) -> Vec<Line<'static>> {
            Vec::new()
        }
        fn repo_lines_and_ids(
            &self,
            ctx: &RepoContext<'_>,
            _width: u16,
        ) -> (Vec<Line<'static>>, Vec<(usize, String)>) {
            let line = format!("hello {} has {}", ctx.repo.name, ctx.workspaces.len());
            (vec![Line::from(line)], Vec::new())
        }
    }

    fn app() -> (
        App,
        crate::data::store::RepoId,
        crate::data::store::WorkspaceId,
    ) {
        let store = Store::open_in_memory().unwrap();
        let repo = store.add_repo(Path::new("/tmp/r"), "demo", "x").unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "a",
                branch: "x/a",
                worktree_path: Path::new("/tmp/r/a"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        let mut app = App::new(store, PathBuf::from("/tmp/wsx-test")).unwrap();
        app.registry.register(Box::new(RepoModule));
        app.dashboard.folded.insert(repo.0 as u64, false);
        (app, repo, ws)
    }

    fn draw(app: &mut App) -> String {
        let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
        term.draw(|f| super::super::draw_for_test(f, app)).unwrap();
        let buf = term.backend().buffer().clone();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn select(app: &mut App, target: SelectionTarget) {
        draw(app);
        let idx = app.selectable.iter().position(|t| *t == target).unwrap();
        app.select_index(idx);
    }

    fn set_repo_bar(app: &mut App, repo: crate::data::store::RepoId, raw: &str) {
        app.store.set_repo_bar_config(repo, Some(raw)).unwrap();
        app.refresh().unwrap();
    }

    #[test]
    fn a_repo_header_without_its_own_layout_shows_no_bar() {
        let (mut app, repo, _) = app();
        select(&mut app, SelectionTarget::Repo(repo));
        let screen = draw(&mut app);
        assert!(!screen.contains("REPO MOD"), "{screen}");
        assert!(app.detail_container_rects.is_empty());
        assert!(app.detail_bar_drag.is_none());

        // A layout of only empty containers still draws nothing.
        set_repo_bar(&mut app, repo, r#"{"containers":[[]]}"#);
        let screen = draw(&mut app);
        assert!(app.detail_container_rects.is_empty(), "{screen}");
    }

    #[test]
    fn a_repo_header_with_modules_shows_its_own_bar() {
        let (mut app, repo, _) = app();
        set_repo_bar(&mut app, repo, r#"{"containers":[["repo_mod"]]}"#);
        select(&mut app, SelectionTarget::Repo(repo));
        let screen = draw(&mut app);
        assert!(screen.contains("REPO MOD"), "{screen}");
        assert!(screen.contains("hello demo has 1"), "{screen}");
        assert!(screen.contains("demo · 1 workspace"), "{screen}");
        assert_eq!(app.detail_container_rects.iter().flatten().count(), 1);
        assert!(app.detail_bar_drag.is_some(), "the bar can be dragged");
        assert_eq!(
            crate::app::detail_bar_layout::bar_scope(&app),
            crate::app::detail_bar_layout::LayoutScope::RepoHeader(repo)
        );
    }

    /// In the focus view, a selection that isn't a workspace (a section
    /// header) shows the focused repo's own bar.
    #[test]
    fn a_focus_view_section_header_shows_the_repo_bar() {
        let (mut app, repo, _) = app();
        set_repo_bar(&mut app, repo, r#"{"containers":[["repo_mod"]]}"#);
        app.dashboard.focus_repo(repo);
        draw(&mut app);
        let idx = app
            .selectable
            .iter()
            .position(|t| matches!(t, SelectionTarget::FocusSection { .. }))
            .expect("a section header");
        app.select_index(idx);
        let screen = draw(&mut app);
        assert!(screen.contains("REPO MOD"), "{screen}");
        assert!(screen.contains("hello demo has 1"), "{screen}");
        assert_eq!(
            crate::app::detail_bar_layout::bar_scope(&app),
            crate::app::detail_bar_layout::LayoutScope::RepoHeader(repo)
        );
        assert_eq!(
            app.bar_target(),
            Some(crate::ui::detail_modules::BarTarget::Repo(repo))
        );
    }

    /// A workspace in the focus view keeps the workspace bar.
    #[test]
    fn a_focus_view_workspace_keeps_its_own_bar() {
        let (mut app, repo, ws) = app();
        set_repo_bar(&mut app, repo, r#"{"containers":[["repo_mod"]]}"#);
        app.dashboard.focus_repo(repo);
        select(&mut app, SelectionTarget::Workspace(ws));
        let screen = draw(&mut app);
        assert!(!screen.contains("REPO MOD"), "{screen}");
        assert!(screen.contains("SESSION SUMMARY"), "{screen}");
    }

    #[test]
    fn workspaces_keep_their_own_bar() {
        let (mut app, repo, ws) = app();
        set_repo_bar(&mut app, repo, r#"{"containers":[["repo_mod"]]}"#);
        select(&mut app, SelectionTarget::Workspace(ws));
        let screen = draw(&mut app);
        assert!(!screen.contains("REPO MOD"), "{screen}");
        assert!(screen.contains("SESSION SUMMARY"), "{screen}");
    }

    #[test]
    fn a_workspace_module_in_a_repo_bar_says_it_does_not_fit() {
        let (mut app, repo, _) = app();
        set_repo_bar(&mut app, repo, r#"{"containers":[["repo_mod"],["git"]]}"#);
        select(&mut app, SelectionTarget::Repo(repo));
        let screen = draw(&mut app);
        assert!(screen.contains("only for workspaces"), "{screen}");
    }

    #[test]
    fn repo_bar_sizes_are_its_own() {
        use crate::app::detail_bar_layout::{
            LayoutScope, dragged_height, set_dragged_height, set_dragged_widths,
        };
        let (mut app, repo, _) = app();
        set_repo_bar(&mut app, repo, r#"{"containers":[["repo_mod"],[]]}"#);
        let scope = LayoutScope::RepoHeader(repo);
        set_dragged_height(&mut app, scope, 14, true).unwrap();
        set_dragged_widths(&mut app, scope, vec![vec![3, 1]], true).unwrap();
        app.refresh().unwrap();
        let r = app.repos.iter().find(|r| r.id == repo).unwrap();
        assert_eq!(r.repo_bar_height, Some(14));
        assert_eq!(r.repo_bar_widths.as_deref(), Some("3,1"));
        assert_eq!(r.detail_bar_height, None);
        assert_eq!(r.detail_bar_widths, None);
        assert_eq!(dragged_height(&app, LayoutScope::Global), None);
        assert_eq!(dragged_height(&app, scope), Some(14));
    }
}
