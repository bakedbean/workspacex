//! Drawing an attached view: the local split tree of PTY panes, the
//! ssh-attached remote pane, and the leader-key nav overlay.

use super::*;
use crate::app::App;
use crate::commands::pinned::PinnedCommand;
use crate::data::store::AgentInstanceId;
use crate::git::DiffStats;
use crate::pty::session::AgentKind;
use crate::ui::attached::ChipPr;
use crate::ui::bar::AgentPill;
use crate::ui::detail_modules::session_summary::ChipModelTokens;
use crate::ui::updates_bar::AttentionItems;

/// Everything the attached bars need from `App`, gathered once per frame.
struct AttachedData {
    repo: String,
    name: String,
    agent: Option<AgentKind>,
    pinned: Vec<PinnedCommand>,
    /// Prompt tags, most-used first (`tags::load` sorts them).
    tags: Vec<crate::commands::tags::PromptTag>,
    /// The focused workspace's tags; empty for a remote pane.
    workspace_tags: Vec<std::sync::Arc<str>>,
    procs: u32,
    diff: Option<DiffStats>,
    pr: Option<ChipPr>,
    model_tokens: Option<ChipModelTokens>,
    agents: Vec<AgentPill>,
    active_agent: Option<AgentInstanceId>,
    version: &'static str,
    window_label: &'static str,
    activity: Vec<u32>,
    fleet: crate::ui::bar::segment::SegmentMap,
}

impl AttachedData {
    fn inputs<'a>(
        &'a self,
        attention: Option<AttentionItems>,
    ) -> crate::ui::bar::AttachedInputs<'a> {
        crate::ui::bar::AttachedInputs {
            repo: &self.repo,
            name: &self.name,
            version: self.version,
            window_label: self.window_label,
            activity: &self.activity,
            agent: self.agent,
            attention,
            pinned: &self.pinned,
            tags: &self.tags,
            workspace_tags: &self.workspace_tags,
            procs: self.procs,
            diff: self.diff,
            pr: self.pr,
            model_tokens: self.model_tokens.clone(),
            agents: &self.agents,
            active_agent: self.active_agent,
            fleet: &self.fleet,
        }
    }
}

/// Gather the local split view's bar inputs for `focused` — the
/// `AttachTarget` at the split tree's focus path, which is also the
/// "active agent" identity for the chip row's agent pill (the pane at that
/// same path is exactly what `state.layout` would later report focused).
fn gather_local(app: &App, focused: crate::ui::split::AttachTarget) -> AttachedData {
    let focused_id = focused.workspace_id;
    let (repo, name): (String, String) = app
        .workspaces
        .iter()
        .find(|(_, w)| w.id == focused_id)
        .map(|(_, w)| {
            let repo_name = app
                .repos
                .iter()
                .find(|r| r.id == w.repo_id)
                .map(|r| r.name.clone())
                .unwrap_or_default();
            (repo_name, w.name.clone())
        })
        .unwrap_or_default();
    let workspace = app
        .workspaces
        .iter()
        .find(|(_, w)| w.id == focused_id)
        .map(|(_, w)| w);

    // Pinned commands resolve against the FOCUSED pane's workspace.
    let global_pinned = app.store.get_setting("pinned_commands").ok().flatten();
    let repo_pinned = app
        .workspaces
        .iter()
        .find(|(_, w)| w.id == focused_id)
        .and_then(|(_, w)| {
            app.repos
                .iter()
                .find(|r| r.id == w.repo_id)
                .and_then(|r| r.pinned_commands.clone())
        });
    let pinned = crate::commands::pinned::resolve(global_pinned.as_deref(), repo_pinned.as_deref());

    // PR chip for the focused pane's workspace, drawn right-justified on
    // the chip row. Same `(lifecycle, number)` source the dashboard
    // detail header uses, so the chip text and click behaviour match.
    let pr = app.pr_number.get(&focused_id).copied().and_then(|n| {
        app.pr_lifecycle.get(&focused_id).copied().map(|lc| ChipPr {
            lifecycle: lc,
            number: n,
            review: app.pr_review.get(&focused_id).copied(),
            unresolved: app.pr_unresolved.get(&focused_id).copied(),
        })
    });

    // Diff stats for the focused pane, drawn just left of the PR chip.
    // Same `app.workspace_diff` cache the dashboard `+N −N` cell reads,
    // so the chip-row count matches the dashboard and refreshes on the
    // same 10s diff poll as the agent makes commits.
    let diff = app.workspace_diff.get(&focused_id).copied();

    // Running-process count for the focused workspace, drawn in the chip
    // row's flush-right block. Same `app.workspace_processes`
    // map the dashboard row/detail bar count, so the chip-row `● Np`
    // matches them and refreshes on the same process-rescan tick.
    let procs = app
        .workspace_processes
        .get(&focused_id)
        .map(|v| v.len() as u32)
        .unwrap_or(0);

    let instances = app.store.workspace_agents(focused_id).unwrap_or_default();
    // The identity bar wears the FOCUSED agent's kind, not the workspace's
    // primary one — a peer of another kind gets its own glyph and color.
    let agent = instances
        .iter()
        .find(|instance| instance.id == focused.instance)
        .map(|instance| instance.agent)
        .or_else(|| workspace.map(|w| w.agent));
    // Usage belongs to the focused agent, not its workspace. Only the primary
    // shares the dashboard's event cache; an untracked peer must not borrow it.
    let focused_events = if instances
        .iter()
        .any(|instance| instance.id == focused.instance && instance.is_primary)
    {
        app.workspace_events.get(&focused_id)
    } else {
        app.agent_events.get(&focused.instance)
    };
    let model_tokens = focused_events.and_then(|e| {
        crate::ui::detail_modules::session_summary::format_chip_model_tokens(e, app.usage_of(e))
    });

    // Build the agent pill list for the chip row's flush-right block. Only
    // shown when the focused workspace has more than its primary agent.
    let agents: Vec<AgentPill> = if instances.len() > 1 {
        // Keys cap at 10 (see `agent_switch_keys`); agents past the
        // pool get `None` so they still render and stay clickable
        // rather than being silently dropped by a `zip`.
        let keys = crate::ui::attached::agent_switch_keys(instances.len());
        instances
            .into_iter()
            .enumerate()
            .map(|(i, inst)| {
                // Same liveness the dashboard row animates: the primary by
                // workspace status, a peer by its own PTY output.
                let busy = if inst.is_primary {
                    workspace.is_some_and(|ws| app.is_live(ws))
                } else {
                    app.peer_is_active(inst.id)
                };
                AgentPill {
                    id: inst.id,
                    kind: inst.agent,
                    label: inst.label(),
                    key: keys.get(i).copied(),
                    spinner: busy.then(|| crate::ui::dashboard::spinner::frame(app.tick)),
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    // `$version` / `$usage` are available in the attached bars too (the
    // bundled default doesn't use them there). The sparkline comes from the
    // same helper the dashboard footer uses, so a theme that shows it in
    // both places draws one graph, not two.
    let (usage_window, usage_activity) = super::dashboard::usage_sparkline(app);

    AttachedData {
        repo,
        name,
        agent,
        pinned,
        tags: crate::commands::tags::load(&app.store).unwrap_or_default(),
        workspace_tags: workspace.map(|w| w.tags.clone()).unwrap_or_default(),
        procs,
        diff,
        pr,
        model_tokens,
        agents,
        active_agent: Some(focused.instance),
        version: env!("CARGO_PKG_VERSION"),
        window_label: usage_window.label(),
        activity: usage_activity,
        fleet: crate::ui::bar::fleet::FleetStats::collect(app).to_vars(),
    }
}

/// Gather the ssh-attached remote pane's bar inputs. A remote attach is
/// just an `ssh -t … tmux attach` PTY stream, so the host never ships the
/// workspace's live process/diff/model stats — those stay off. But some
/// chip-row elements ARE reachable locally and worth showing:
///   - the GLOBAL pinned commands (`resolve(global, None)`): they
///     dispatch by writing bytes into the focused PTY, which here
///     is the ssh hop into the remote tmux, so they drive the
///     remote agent just like a local pane. Repo-scoped pins are
///     skipped — we don't know the remote workspace's repo config.
///   - the PR chip and workspace tags, recovered from the retained
///     `remote_list` record whose agent owns the tmux session we attached
///     to (the same `lifecycle`/`pr_number` the H picker colors by).
///   - the repo and workspace names, the attached agent's kind, and a pill
///     per live agent on the workspace, from that same record. The record
///     is refreshed while attached, so an agent added on the host shows up.
fn gather_remote(app: &App, label: &str) -> AttachedData {
    let global_pinned = app.store.get_setting("pinned_commands").ok().flatten();
    let pinned = crate::commands::pinned::resolve(global_pinned.as_deref(), None);
    let record = crate::app::attached_remote_record(app);
    let pr = record.and_then(|rec| {
        // The shared-workspace wire contract carries no
        // review verdict, so a remote pane's chip stays
        // unmarked rather than claiming "not gated".
        rec.pr_number.and_then(|n| {
            rec.lifecycle.map(|lc| ChipPr {
                lifecycle: lc,
                number: n,
                review: None,
                unresolved: None,
            })
        })
    });
    let workspace_tags = record
        .map(|rec| {
            rec.tags
                .iter()
                .map(|t| std::sync::Arc::from(t.as_str()))
                .collect()
        })
        .unwrap_or_default();
    let attached_tmux = app.remote_target.as_ref().map(|t| t.tmux.as_str());
    let switchable = record
        .map(crate::app::remote_switchable_agents)
        .unwrap_or_default();
    let agent = switchable
        .iter()
        .find(|a| a.tmux_session.as_deref() == attached_tmux)
        .map(|a| AgentKind::from_str_or_default(Some(&a.agent)));
    // The remote workspace's agents, as the host last listed them. The ids
    // are positions in `switchable`, not local instance ids: the switch key
    // and a pill click map them back through `App::remote_pill_sessions`. Shown, as locally, only
    // once there is more than one; the host sends no liveness, so no spinner.
    let (agents, active_agent) = if switchable.len() > 1 {
        let keys = crate::ui::attached::agent_switch_keys(switchable.len());
        let pills = switchable
            .iter()
            .enumerate()
            .map(|(i, a)| AgentPill {
                id: AgentInstanceId(i as i64),
                kind: AgentKind::from_str_or_default(Some(&a.agent)),
                label: a.label.clone(),
                key: keys.get(i).copied(),
                spinner: None,
            })
            .collect();
        let active = switchable
            .iter()
            .position(|a| a.tmux_session.as_deref() == attached_tmux)
            .map(|i| AgentInstanceId(i as i64));
        (pills, active)
    } else {
        (Vec::new(), None)
    };
    let (usage_window, usage_activity) = super::dashboard::usage_sparkline(app);
    AttachedData {
        repo: record.map(|r| r.repo.clone()).unwrap_or_default(),
        name: record
            .map(|r| r.workspace.clone())
            .unwrap_or_else(|| label.to_string()),
        agent,
        pinned,
        tags: crate::commands::tags::load(&app.store).unwrap_or_default(),
        workspace_tags,
        procs: 0,
        diff: None,
        pr,
        model_tokens: None,
        agents,
        active_agent,
        version: env!("CARGO_PKG_VERSION"),
        window_label: usage_window.label(),
        // Same precedent as `activity` above: these are the local fleet's
        // stats — the remote attach carries no visibility into its own side.
        activity: usage_activity,
        fleet: crate::ui::bar::fleet::FleetStats::collect(app).to_vars(),
    }
}

/// The tmux sessions behind the `pills` agent pills `gather_remote` built, in
/// pill order; empty when it drew none.
fn remote_pill_sessions(app: &App, pills: usize) -> Vec<String> {
    if pills == 0 {
        return Vec::new();
    }
    crate::app::attached_remote_record(app)
        .map(|rec| {
            crate::app::remote_switchable_agents(rec)
                .into_iter()
                .filter_map(|a| a.tmux_session.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// The local split tree of attached PTY panes.
pub(super) fn draw_attached(f: &mut ratatui::Frame, app: &mut App, area: ratatui::layout::Rect) {
    use crate::ui::attached;
    let crate::ui::View::Attached(state) = &app.view else {
        return;
    };
    // If any leaf's session has gone away (e.g. workspace was
    // archived from elsewhere), bounce back to dashboard. Matches
    // the previous single-pane fallback at handle_key_attached.
    if state
        .leaves()
        .iter()
        .any(|t| app.sessions.get(t.instance).is_none())
    {
        app.leader_pending = false;
        app.view = crate::ui::View::Dashboard;
        return;
    }
    let focused_target = match state.focused_target() {
        Some(t) => t,
        None => {
            app.leader_pending = false;
            app.view = crate::ui::View::Dashboard;
            return;
        }
    };
    let focused_id = focused_target.workspace_id;

    let data = gather_local(app, focused_target);

    let (info_area, separator_area, pane_area, chip_area) =
        attached::layout_chrome(area, !app.theme_active);

    // The side panel takes the right of the panes when open and there's
    // room, for the focused pane's workspace; the panes (and their PTYs)
    // get the rest.
    let panel_data = if app.attached_panel.open {
        super::dashboard::side_panel_data(app, focused_id, app.attached_panel.tab.is_text())
    } else {
        None
    };
    let (pane_area, panel) =
        app.attached_panel
            .carve(f, pane_area, panel_data.as_ref(), &app.theme);

    let crate::ui::split::LayoutResult { panes, dividers } = state.layout(pane_area);
    let multi_pane = panes.len() > 1;
    let pane_focus_rects: Vec<_> = if multi_pane {
        panes
            .iter()
            .map(|(_, path, rect)| (path.clone(), *rect))
            .collect()
    } else {
        Vec::new()
    };
    let pane_close_rects: Vec<_> = pane_focus_rects
        .iter()
        .filter_map(|(path, rect)| Some((path.clone(), attached::close_button_rect(*rect)?)))
        .collect();

    // Resize each session's PTY to its pane area (minus title row when multi-pane).
    for (target, _path, rect) in &panes {
        if let Some(session) = app.sessions.get(target.instance) {
            attached::resize_pane(&session, *rect, multi_pane);
        }
    }

    // Build PaneSpec list. Use owned sessions + labels to keep
    // them alive while rendering. The leaf carries the agent instance
    // directly; resolve the session from it and the label/agent kind
    // from the instance (falling back to the workspace name + agent).
    let pane_data: Vec<PaneData> = panes
        .into_iter()
        .filter_map(|(target, path, rect)| {
            let session = app.session_for(target.instance)?;
            let instance = app
                .store
                .workspace_agents_by_id(target.instance)
                .ok()
                .flatten();
            let ws = app
                .workspaces
                .iter()
                .find(|(_, w)| w.id == target.workspace_id)
                .map(|(_, w)| w);
            let (label, agent) = match (instance, ws) {
                (Some(inst), Some(w)) => (pane_title(&w.name, &inst.label()), Some(inst.agent)),
                (Some(inst), None) => (inst.label(), Some(inst.agent)),
                (None, Some(w)) => (w.name.clone(), Some(w.agent)),
                (None, None) => Default::default(),
            };
            let focused = path == state.focus;
            Some((session, label, rect, focused, agent))
        })
        .collect();
    let specs: Vec<crate::ui::attached::PaneSpec<'_>> = pane_data
        .iter()
        .map(|(s, l, r, f, a)| crate::ui::attached::PaneSpec {
            session: s,
            label: l.as_str(),
            rect: *r,
            focused: *f,
            agent: *a,
        })
        .collect();

    // The attention items share whichever attached bar the theme actually
    // places `$attention` in, so measure that bar's chrome from its real
    // format (a probe render) rather than assuming the stock
    // `▎ label   ` prefix — under a custom format, or a theme that moves
    // `$attention` to the bottom bar or a `right_format`, the items would
    // otherwise overrun the bar and be clipped along with their clicks.
    // Built last because the probe needs the same segment data the real
    // render gets: any of them can appear in either bar. Both bars share
    // one width, so `area.width` below is correct for whichever bar wins.
    let attention = if matches!(
        app.modal,
        Some(crate::ui::modal::Modal::UpdatesPanel { .. })
    ) {
        None
    } else {
        crate::ui::bar::fit_attention(
            &app.bar_specs,
            &app.theme,
            data.inputs(None),
            info_area.width,
            |max_width| compute_attention_items(app, Some(focused_id), max_width),
        )
    };

    let out = attached::render_panes(
        f,
        &specs,
        &dividers,
        info_area,
        separator_area,
        chip_area,
        &app.bar_specs,
        &data.repo,
        &data.name,
        data.version,
        data.window_label,
        &data.activity,
        data.agent,
        attention,
        &data.pinned,
        &data.tags,
        &data.workspace_tags,
        data.procs,
        data.diff,
        data.pr,
        data.model_tokens.clone(),
        &data.agents,
        data.active_agent,
        &data.fleet,
        &app.theme,
    );
    app.chip_rects = out.chip_rects;
    app.pr_link_rect = out.pr_link_rect.map(|r| (focused_id, r));
    app.procs_link_rect = out.procs_link_rect.map(|r| (focused_id, r));
    app.attention_rects = out.attention_rects;
    app.attention_more_rect = out.attention_more_rect;
    app.usage_graph_rect = out.usage_graph_rect;
    app.attached_pane_rects = out.pane_rects;
    app.attached_pane_focus_rects = pane_focus_rects;
    app.attached_pane_close_rects = pane_close_rects;
    app.agent_chip_rects = out.agent_chip_rects;
    app.footer_hint_rects = out.footer_hint_rects;
    app.pinned_commands_cache = data.pinned;
    app.tag_chip_rects = out.tag_chip_rects;
    app.tags_manager_rect = out.tags_manager_rect;
    app.prompt_tags_cache = data.tags;
    app.side_panel_tab_rects = panel.tabs;
    app.side_panel_rect = panel.area;
    app.side_panel_file_rects = panel.files;
}

/// A split pane's title: the workspace name, then the agent instance label,
/// so every pane names its workspace whether or not it is focused.
fn pane_title(workspace: &str, agent_label: &str) -> String {
    format!("{workspace} · {agent_label}")
}

/// The single full-screen pane of an ssh-attached remote workspace.
pub(super) fn draw_attached_remote(
    f: &mut ratatui::Frame,
    app: &mut App,
    area: ratatui::layout::Rect,
) {
    use crate::ui::attached;
    if let Some(session) = app.remote.as_ref() {
        let label = app
            .remote_target
            .as_ref()
            .map(|t| format!("{}/{}", t.host_name, t.tmux))
            .unwrap_or_else(|| "remote".to_string());
        let data = gather_remote(app, &label);
        let (info_area, separator_area, pane_area, chip_area) =
            attached::layout_chrome(area, !app.theme_active);
        attached::resize_pane(session, pane_area, false);
        let specs = [crate::ui::attached::PaneSpec {
            session,
            label: &label,
            rect: pane_area,
            focused: true,
            agent: None,
        }];
        let out = attached::render_panes(
            f,
            &specs,
            &[],
            info_area,
            separator_area,
            chip_area,
            &app.bar_specs,
            &data.repo,
            &data.name,
            data.version,
            data.window_label,
            &data.activity,
            data.agent,
            None,
            &data.pinned,
            &data.tags,
            &data.workspace_tags,
            data.procs,
            data.diff,
            data.pr,
            data.model_tokens.clone(),
            &data.agents,
            data.active_agent,
            &data.fleet,
            &app.theme,
        );
        app.attached_pane_rects = out.pane_rects;
        app.footer_hint_rects = out.footer_hint_rects;
        app.chip_rects = out.chip_rects;
        app.usage_graph_rect = out.usage_graph_rect;
        app.pinned_commands_cache = data.pinned;
        app.tag_chip_rects = out.tag_chip_rects;
        app.tags_manager_rect = out.tags_manager_rect;
        app.prompt_tags_cache = data.tags;
        app.agent_chip_rects = out.agent_chip_rects;
        app.remote_pill_sessions = remote_pill_sessions(app, data.agents.len());
        // The PR chip renders but isn't clickable: opening a PR keys off a
        // local WorkspaceId we don't have for a remote workspace, so
        // `out.pr_link_rect` is deliberately dropped. The other hit-test
        // state the remote frame doesn't populate (pr/procs/agent/
        // attention rects) is already reset by `draw()` at frame start, so
        // no stale target from a prior local Attached frame survives here.
    } else {
        // ssh client went away; bounce to dashboard on next event.
        app.leader_pending = false;
        app.view = crate::ui::View::Dashboard;
    }
}

/// One attached pane's render inputs: session, label, rect, focus flag,
/// and the workspace's coding agent (`None` when the agent kind can't be
/// resolved).
pub(super) type PaneData = (
    std::sync::Arc<crate::pty::session::Session>,
    String,
    ratatui::layout::Rect,
    bool,
    Option<crate::pty::session::AgentKind>,
);

/// Render the Ctrl-x navigation overlay when the leader is armed in an
/// attached view. Keyed off `leader_pending`, so letter accelerators and the
/// overlay share one state. Context (single vs multi-pane) selects the item
/// list.
pub(super) fn draw_attached_nav_overlay(
    f: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    app: &App,
) {
    // Keys go to an open modal before the leader, so a leader still pending
    // under one is stale: drawing the menu would cover the modal.
    if !app.leader_pending || app.modal.is_some() {
        return;
    }
    let (items, pinned_hint) = match &app.view {
        crate::ui::View::Attached(state) => (
            crate::ui::attached::nav_menu_items(state.leaf_count() > 1),
            !app.pinned_commands_cache.is_empty(),
        ),
        crate::ui::View::AttachedRemote => (
            crate::ui::attached::remote_nav_menu_items(),
            !app.pinned_commands_cache.is_empty(),
        ),
        crate::ui::View::Dashboard => return,
    };
    crate::ui::attached::render_nav_overlay(
        f,
        area,
        &items,
        app.leader_selected,
        pinned_hint,
        &app.theme,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::events::WorkspaceEvents;
    use crate::data::store::Store;
    use crate::pty::session::SessionStatus;
    use crate::ui::split::AttachTarget;
    use crate::ui::{AttachedState, View};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn footer(app: &mut App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(200, 24)).unwrap();
        terminal.draw(|f| draw_attached(f, app, f.area())).unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.width)
            .map(|x| buffer[(x, buffer.area.height - 1)].symbol())
            .collect()
    }

    #[test]
    fn attached_footer_tracks_agent_switches_and_split_focus() {
        let mut app = App::new(
            Store::open_in_memory().unwrap(),
            std::path::PathBuf::from("/tmp/wsx-test"),
        )
        .unwrap();
        let workspace_id = app.test_workspace("footer-untracked");
        let primary = app
            .store
            .add_primary_agent(workspace_id, AgentKind::Claude, 1)
            .unwrap()
            .id;
        let peer = app
            .store
            .add_workspace_agent(workspace_id, AgentKind::Claude)
            .unwrap();
        app.test_spawn_session(primary, SessionStatus::Running { pid: 1 });
        app.test_spawn_session(peer.id, SessionStatus::Running { pid: 2 });
        app.workspace_events.insert(
            workspace_id,
            WorkspaceEvents {
                model_id: Some("claude-opus-4-8".into()),
                context_tokens: Some(45_000),
                ..Default::default()
            },
        );
        app.view = View::Attached(AttachedState::single(AttachTarget {
            workspace_id,
            instance: primary,
        }));
        let primary_footer = footer(&mut app);
        assert!(primary_footer.contains("opus 4.8"), "{primary_footer}");
        assert!(primary_footer.contains("45k/200k"), "{primary_footer}");

        app.switch_focused_pane_to(peer.id).unwrap();
        let peer_footer = footer(&mut app);
        assert!(!peer_footer.contains("opus 4.8"), "{peer_footer}");
        assert!(!peer_footer.contains("45k/200k"), "{peer_footer}");

        app.agent_events.insert(
            peer.id,
            WorkspaceEvents {
                model_id: Some("claude-sonnet-4-5".into()),
                context_tokens: Some(90_000),
                ..Default::default()
            },
        );
        let peer_footer = footer(&mut app);
        assert!(peer_footer.contains("sonnet 4.5"), "{peer_footer}");
        assert!(peer_footer.contains("90k/200k"), "{peer_footer}");
        assert!(!peer_footer.contains("opus 4.8"), "{peer_footer}");

        // Splitting focuses the new pane. Both agents remain visible, but the
        // shared footer must follow focus rather than the workspace or first leaf.
        let View::Attached(state) = &mut app.view else {
            panic!("expected attached view");
        };
        state.split(
            crate::ui::split::SplitDirection::Horizontal,
            AttachTarget {
                workspace_id,
                instance: primary,
            },
        );
        let primary_footer = footer(&mut app);
        assert!(primary_footer.contains("opus 4.8"), "{primary_footer}");
        assert!(primary_footer.contains("45k/200k"), "{primary_footer}");
        assert!(!primary_footer.contains("sonnet 4.5"), "{primary_footer}");

        app.switch_focused_pane_to(peer.id).unwrap();
        let peer_footer = footer(&mut app);
        assert!(peer_footer.contains("sonnet 4.5"), "{peer_footer}");
        assert!(peer_footer.contains("90k/200k"), "{peer_footer}");
        assert!(!peer_footer.contains("45k/200k"), "{peer_footer}");

        let codex = app
            .store
            .add_workspace_agent(workspace_id, AgentKind::Codex)
            .unwrap();
        app.test_spawn_session(codex.id, SessionStatus::Running { pid: 3 });
        app.agent_events.insert(
            codex.id,
            WorkspaceEvents {
                model_id: Some("gpt-5-codex".into()),
                context_tokens: Some(77_000),
                ..Default::default()
            },
        );
        app.switch_focused_pane_to(codex.id).unwrap();
        let codex_footer = footer(&mut app);
        assert!(codex_footer.contains("gpt-5-codex"), "{codex_footer}");
        assert!(codex_footer.contains("77k"), "{codex_footer}");
        assert!(!codex_footer.contains("90k/200k"), "{codex_footer}");
    }

    #[test]
    fn split_titles_name_the_workspace_on_every_pane() {
        let mut app = App::new(
            Store::open_in_memory().unwrap(),
            std::path::PathBuf::from("/tmp/wsx-test"),
        )
        .unwrap();
        let workspace_id = app.test_workspace("title-ws");
        let primary = app
            .store
            .add_primary_agent(workspace_id, AgentKind::Claude, 1)
            .unwrap()
            .id;
        let peer = app
            .store
            .add_workspace_agent(workspace_id, AgentKind::Codex)
            .unwrap()
            .id;
        app.test_spawn_session(primary, SessionStatus::Running { pid: 1 });
        app.test_spawn_session(peer, SessionStatus::Running { pid: 2 });
        let mut state = AttachedState::single(AttachTarget {
            workspace_id,
            instance: primary,
        });
        state.split(
            crate::ui::split::SplitDirection::Horizontal,
            AttachTarget {
                workspace_id,
                instance: peer,
            },
        );
        app.view = View::Attached(state);

        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        terminal
            .draw(|f| draw_attached(f, &mut app, f.area()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let titles: Vec<String> = app
            .attached_pane_focus_rects
            .iter()
            .map(|(_, r)| {
                (r.x..r.x + r.width)
                    .map(|x| buffer[(x, r.y)].symbol())
                    .collect()
            })
            .collect();
        assert_eq!(titles.len(), 2);
        assert!(titles[0].contains("title-ws · claude"), "{}", titles[0]);
        assert!(titles[1].contains("title-ws · codex"), "{}", titles[1]);
        for t in &titles {
            assert!(t.ends_with(" ✕ "), "close button flush right: {t:?}");
        }
        assert_eq!(app.attached_pane_close_rects.len(), 2);
    }

    #[test]
    fn agent_bar_follows_the_focused_agents_kind() {
        let mut app = App::new(
            Store::open_in_memory().unwrap(),
            std::path::PathBuf::from("/tmp/wsx-test"),
        )
        .unwrap();
        let workspace_id = app.test_workspace("agent-bar-kind");
        let primary = app
            .store
            .add_primary_agent(workspace_id, AgentKind::Claude, 1)
            .unwrap()
            .id;
        let codex = app
            .store
            .add_workspace_agent(workspace_id, AgentKind::Codex)
            .unwrap()
            .id;
        let target = |instance| AttachTarget {
            workspace_id,
            instance,
        };
        assert_eq!(
            gather_local(&app, target(primary)).agent,
            Some(AgentKind::Claude)
        );
        assert_eq!(
            gather_local(&app, target(codex)).agent,
            Some(AgentKind::Codex)
        );
    }
}
