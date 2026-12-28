//! Integration tests using ratatui's TestBackend. Exercise the full
//! V5 render path against the design fixture.

use super::*;
use crate::data::store::{Repo, RepoId, WorkspaceId};
use crate::pty::session::AgentKind;
use crate::ui::dashboard::column_content::{ColumnBody, ColumnEmphasis, RowColumn};
use crate::ui::dashboard::fixture;
use crate::ui::dashboard::layout::GroupMode;
use crate::ui::dashboard::row::MAX_AGENT_WIDTH;
use crate::ui::dashboard::sort::SortMode;
use crate::ui::theme::Theme;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use std::path::PathBuf;

fn fake_repo(id: i64, name: &str, path: &str) -> Repo {
    Repo {
        id: RepoId(id),
        name: name.to_string(),
        path: PathBuf::from(path),
        branch_prefix: String::new(),
        custom_instructions: None,
        setup_script: None,
        archive_script: None,
        pinned_commands: None,
        related_repos: None,
        base_branch: None,
        detail_bar_config: None,
        detail_bar_height: None,
        detail_bar_widths: None,
        repo_bar_config: None,
        repo_bar_height: None,
        repo_bar_widths: None,
        hide_rules: Default::default(),
        created_at: 0,
        sort_order: 0,
    }
}

fn build_inputs<'a>(
    fixtures: &'a [fixture::FixtureRepo],
    repos: &'a [Repo],
) -> (Vec<&'a Repo>, Vec<WorkspaceItem<'a>>) {
    let mut wsks: Vec<WorkspaceItem<'a>> = Vec::new();
    for (repo, fr) in repos.iter().zip(fixtures.iter()) {
        for (i, w) in fr.workspaces.iter().enumerate() {
            let id = WorkspaceId((repo.id.0 * 100) + i as i64);
            wsks.push(WorkspaceItem {
                detail: Default::default(),
                repo,
                workspace_id: id,
                status: w.status,
                hide: Default::default(),
                row: row::RowInputs {
                    agent: crate::pty::session::AgentKind::Claude,
                    peers: Vec::new(),
                    status: w.status,
                    branch: w.branch.clone(),
                    pr_number: None,
                    procs: w.procs,
                    diff: Some(crate::git::DiffStats {
                        added: w.diff_added,
                        removed: w.diff_removed,
                    }),
                    column: w.last_message.clone().map(|t| RowColumn {
                        token: "idle".to_string(),
                        reported: false,
                        body: ColumnBody::Fallback {
                            text: t,
                            emphasis: ColumnEmphasis::Dim,
                        },
                    }),
                    ago_secs: w.ago_secs,
                    last_active_ms: None,
                    selected: false,
                    yolo: false,
                    badge: None,
                    undelivered_mail: false,
                    sync: None,
                    shared: false,
                    shared_active: false,
                    lifecycle: None,
                    review: None,
                    unresolved: None,
                    comments: None,
                    nerd_fonts: false,
                    name_color: None,
                    workspace_id: id,
                    has_multi_pane_layout: false,
                    tags: Vec::new(),
                },
            });
        }
    }
    (repos.iter().collect(), wsks)
}

fn render_to_strings(group: GroupMode) -> Vec<String> {
    let specs = crate::config::theme_file::bundled_default(&Theme::wsx());
    render_to_strings_with(group, &specs)
}

fn render_to_strings_with(
    group: GroupMode,
    specs: &crate::config::theme_file::BarSpecs,
) -> Vec<String> {
    let fixtures = fixture::repos();
    let repos: Vec<Repo> = fixtures
        .iter()
        .enumerate()
        .map(|(i, r)| fake_repo(i as i64 + 1, &r.name, &r.path))
        .collect();
    let (repo_refs, workspaces) = build_inputs(&fixtures, &repos);
    let activity: Vec<u32> = (0..24).collect();
    let inputs = DashboardInputs {
        repos: repo_refs,
        workspaces,
        activity: &activity,
        column_widths: row::ColumnWidths::default(),
        nerd_fonts: false,
        fleet: crate::ui::bar::fleet::empty(),
        panel: None,
        hidden_repos: 0,
        elsewhere: Vec::new(),
        sync_notice: None,
    };
    let mut state = DashboardState {
        group_mode: group,
        ..Default::default()
    };
    let theme = Theme::wsx();
    let backend = TestBackend::new(160, 40);
    let mut term = Terminal::new(backend).unwrap();
    term.draw(|f| render(f, f.area(), &inputs, &mut state, 0, &theme, specs))
        .unwrap();
    let buf = term.backend().buffer().clone();
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect()
}

/// Render `render_without_footer` with every fixture workspace given an open
/// PR, and assert each returned PR-chip rect lands exactly on the chip text
/// painted in the buffer. Shared by the per-group-mode and scrolled tests.
fn assert_pr_rects_match_buffer(group: GroupMode, height: u16, select_last: bool) {
    let fixtures = fixture::repos();
    let repos: Vec<Repo> = fixtures
        .iter()
        .enumerate()
        .map(|(i, r)| fake_repo(i as i64 + 1, &r.name, &r.path))
        .collect();
    let (repo_refs, mut workspaces) = build_inputs(&fixtures, &repos);
    for w in &mut workspaces {
        w.row.lifecycle = Some(crate::git::forge::BranchLifecycle::PrOpen);
        w.row.pr_number = Some(100 + w.workspace_id.0 as u32);
    }
    // One chipless row: its workspace must not get a click rect.
    let no_pr_id = workspaces[0].workspace_id;
    workspaces[0].row.lifecycle = None;
    workspaces[0].row.pr_number = None;
    let last_id = workspaces.last().unwrap().workspace_id;
    let activity: Vec<u32> = (0..24).collect();
    let inputs = DashboardInputs {
        repos: repo_refs,
        workspaces,
        activity: &activity,
        column_widths: row::ColumnWidths::default(),
        nerd_fonts: false,
        fleet: crate::ui::bar::fleet::empty(),
        panel: None,
        hidden_repos: 0,
        elsewhere: Vec::new(),
        sync_notice: None,
    };
    let mut state = DashboardState {
        group_mode: group,
        ..Default::default()
    };
    if select_last {
        // Selecting the last row forces the list to scroll on a short
        // terminal, so the rects must survive a non-zero list offset.
        state.selection = Some(SelectionTarget::Workspace(last_id));
    }
    let theme = Theme::wsx();
    let specs = crate::config::theme_file::bundled_default(&theme);
    let backend = TestBackend::new(160, height);
    let mut term = Terminal::new(backend).unwrap();
    let mut rects: Vec<(WorkspaceId, Rect)> = Vec::new();
    term.draw(|f| {
        rects = render_without_footer(f, f.area(), &inputs, &mut state, 0, &theme, &specs).pr_chips
    })
    .unwrap();
    let buf = term.backend().buffer().clone();
    assert!(!rects.is_empty(), "chip rects returned ({group:?})");
    assert!(
        !rects.iter().any(|(id, _)| *id == no_pr_id),
        "a chipless row must not be clickable ({group:?})"
    );
    for (ws_id, r) in &rects {
        let text: String = (r.x..r.x + r.width)
            .map(|x| buf[(x, r.y)].symbol().to_string())
            .collect();
        let expected = format!("⏺ #{} open", 100 + ws_id.0);
        assert_eq!(
            text, expected,
            "rect for workspace {ws_id:?} must cover its chip ({group:?})"
        );
    }
    if select_last {
        assert!(
            state.list_state.offset() > 0,
            "short terminal + last-row selection should scroll the list"
        );
        assert!(
            rects.iter().any(|(id, _)| *id == last_id),
            "the scrolled-to row's chip must be clickable"
        );
    }
}

#[test]
fn pr_chip_rects_land_on_rendered_chips_in_both_group_modes() {
    assert_pr_rects_match_buffer(GroupMode::Repo, 40, false);
    assert_pr_rects_match_buffer(GroupMode::Attention, 40, false);
}

#[test]
fn pr_chip_rects_survive_list_scroll() {
    assert_pr_rects_match_buffer(GroupMode::Repo, 12, true);
}

/// A theme written before `$statuses` existed keeps the tally on its own
/// row, so upgrading doesn't silently take it away.
#[test]
fn header_without_statuses_keeps_the_strip_row() {
    let src = "[dashboard_header]\nformat = \"$brand      $group(   $sort)(  $filter)\"\n";
    let specs = crate::config::theme_file::resolve(
        crate::config::theme_file::ThemeFile::parse(src).unwrap(),
        &Theme::wsx(),
    )
    .unwrap();
    let lines = render_to_strings_with(GroupMode::Repo, &specs);
    assert!(lines[0].contains("group: repo attention"), "{lines:?}");
    assert!(!lines[0].contains("question"), "{lines:?}");
    assert!(lines[1].starts_with("? 2 question"), "strip row: {lines:?}");
}

#[test]
fn by_repo_render_includes_chrome_statuses_and_a_repo_header() {
    let lines = render_to_strings(GroupMode::Repo);
    let joined = lines.join("\n");
    // The bundled header places `$statuses`, so the tally rides on the
    // top line and the strip row below it is not drawn.
    assert!(
        lines[0].starts_with("▌ workspace x    ? 2 question"),
        "{joined}"
    );
    assert!(lines[1].trim().is_empty(), "no strip row: {joined}");
    // wsx header: name right-justified, path left-justified after it.
    assert!(
        joined.contains("/home/eben/workspace/wsx"),
        "wsx repo header: {joined}"
    );
    assert!(
        joined.contains("theme-tokens"),
        "stalled workspace row: {joined}"
    );
}

#[test]
fn footer_row_paints_chip_bg_but_no_bar_bg() {
    // End-to-end check: after the whole render path runs, the bottom row
    // (the footer) must contain the chip background (bg_soft fills the
    // cells behind each key chord) and must NOT contain any bg_alt
    // bar-bg fill — the footer chrome blends flat with the main bg.
    let fixtures = fixture::repos();
    let repos: Vec<Repo> = fixtures
        .iter()
        .enumerate()
        .map(|(i, r)| fake_repo(i as i64 + 1, &r.name, &r.path))
        .collect();
    let (repo_refs, workspaces) = build_inputs(&fixtures, &repos);
    let activity: Vec<u32> = (0..24).collect();
    let inputs = DashboardInputs {
        repos: repo_refs,
        workspaces,
        activity: &activity,
        column_widths: row::ColumnWidths::default(),
        nerd_fonts: false,
        fleet: crate::ui::bar::fleet::empty(),
        panel: None,
        hidden_repos: 0,
        elsewhere: Vec::new(),
        sync_notice: None,
    };
    let mut state = DashboardState::default();
    let theme = Theme::wsx();
    let specs = crate::config::theme_file::bundled_default(&theme);
    let backend = TestBackend::new(160, 40);
    let mut term = Terminal::new(backend).unwrap();
    term.draw(|f| render(f, f.area(), &inputs, &mut state, 0, &theme, &specs))
        .unwrap();
    let buf = term.backend().buffer();
    let footer_y = buf.area.height - 1;
    let mut saw_bar = false;
    let mut saw_chip = false;
    for x in 0..buf.area.width {
        match buf[(x, footer_y)].bg {
            b if b == theme.bg_alt => saw_bar = true,
            b if b == theme.bg_soft => saw_chip = true,
            _ => {}
        }
    }
    assert!(
        !saw_bar,
        "footer row should NOT contain bg_alt bar-bg cells"
    );
    assert!(saw_chip, "footer row should contain bg_soft chip-bg cells");
}

#[test]
fn by_attention_render_emits_section_headers() {
    let lines = render_to_strings(GroupMode::Attention);
    let joined = lines.join("\n");
    assert!(joined.contains("◆ NEEDS ATTENTION"), "{joined}");
    assert!(joined.contains("● WORKING"), "{joined}");
    assert!(joined.contains("✓ RECENT"), "{joined}");
    assert!(joined.contains("  QUIET REPOS"), "{joined}");
    assert!(
        joined.contains("wsx/bakedbean/theme-tokens")
            || joined.contains("wsx/bakedbean/repo-overview"),
        "flat row repo/branch format"
    );
}

#[test]
fn render_sets_list_state_to_selected_workspace_index() {
    let fixtures = fixture::repos();
    let repos: Vec<Repo> = fixtures
        .iter()
        .enumerate()
        .map(|(i, r)| fake_repo(i as i64 + 1, &r.name, &r.path))
        .collect();
    let (repo_refs, workspaces) = build_inputs(&fixtures, &repos);
    let target = workspaces
        .iter()
        .find(|w| w.row.branch == "bakedbean/theme-tokens")
        .map(|w| crate::app::SelectionTarget::Workspace(w.workspace_id))
        .unwrap();
    let activity: Vec<u32> = vec![1; 24];
    let inputs = DashboardInputs {
        repos: repo_refs,
        workspaces,
        activity: &activity,
        column_widths: row::ColumnWidths::default(),
        nerd_fonts: false,
        fleet: crate::ui::bar::fleet::empty(),
        panel: None,
        hidden_repos: 0,
        elsewhere: Vec::new(),
        sync_notice: None,
    };
    let mut state = DashboardState {
        group_mode: GroupMode::Repo,
        selection: Some(target),
        ..Default::default()
    };
    let theme = Theme::wsx();
    let specs = crate::config::theme_file::bundled_default(&theme);
    let backend = TestBackend::new(160, 40);
    let mut term = Terminal::new(backend).unwrap();
    term.draw(|f| render(f, f.area(), &inputs, &mut state, 0, &theme, &specs))
        .unwrap();
    assert!(
        state.list_state.selected().is_some(),
        "list_state should have a selected index when selection is set"
    );
}

#[test]
fn selected_workspace_row_renders_with_thicker_gutter() {
    // End-to-end: when a workspace is selected, the rendered buffer for
    // that row's status gutter (column 1, immediately right of the
    // per-agent identity bar in column 0) must be `▍` (thicker bar).
    // Other rows keep the thin `▎` gutter. This guards against the wiring
    // regressing independently of row::render unit tests.
    let fixtures = fixture::repos();
    let repos: Vec<Repo> = fixtures
        .iter()
        .enumerate()
        .map(|(i, r)| fake_repo(i as i64 + 1, &r.name, &r.path))
        .collect();
    let (repo_refs, workspaces) = build_inputs(&fixtures, &repos);
    let target_id = workspaces
        .iter()
        .find(|w| w.row.branch == "bakedbean/theme-tokens")
        .map(|w| w.workspace_id)
        .unwrap();
    let target = crate::app::SelectionTarget::Workspace(target_id);
    let activity: Vec<u32> = vec![1; 24];
    let inputs = DashboardInputs {
        repos: repo_refs,
        workspaces,
        activity: &activity,
        column_widths: row::ColumnWidths::default(),
        nerd_fonts: false,
        fleet: crate::ui::bar::fleet::empty(),
        panel: None,
        hidden_repos: 0,
        elsewhere: Vec::new(),
        sync_notice: None,
    };
    let mut state = DashboardState {
        group_mode: GroupMode::Repo,
        selection: Some(target),
        ..Default::default()
    };
    let theme = Theme::wsx();
    let specs = crate::config::theme_file::bundled_default(&theme);
    let backend = TestBackend::new(160, 40);
    let mut term = Terminal::new(backend).unwrap();
    term.draw(|f| render(f, f.area(), &inputs, &mut state, 0, &theme, &specs))
        .unwrap();
    let buf = term.backend().buffer().clone();
    let mut saw_thick = 0;
    for y in 0..buf.area.height {
        let gutter_cell = buf[(1, y)].symbol().to_string();
        if gutter_cell == "▍" {
            saw_thick += 1;
        }
    }
    assert_eq!(
        saw_thick, 1,
        "exactly one row should render the thick selection gutter"
    );
}

#[test]
fn visible_targets_by_repo_matches_render_order() {
    use crate::app::SelectionTarget;
    let fixtures = fixture::repos();
    let mut repos: Vec<Repo> = fixtures
        .iter()
        .enumerate()
        .map(|(i, r)| fake_repo(i as i64 + 1, &r.name, &r.path))
        .collect();
    // Give every repo a DISTINCT, deliberately out-of-input-order
    // `sort_order` so the expected render/nav order differs from the
    // fixture input order. Without this, all fixtures share sort_order==0
    // and a cross-repo ordering regression would slip through unnoticed.
    // Reversing the input index yields a unique key per repo whose
    // ascending sort is the *reverse* of the fixture/input order.
    let n = repos.len() as i64;
    for (i, repo) in repos.iter_mut().enumerate() {
        repo.sort_order = (n - 1 - i as i64) * 10;
    }
    let (repo_refs, workspaces) = build_inputs(&fixtures, &repos);
    // Map workspace branch → workspace_id so we can assert on rows.
    let id_for: std::collections::HashMap<String, crate::data::store::WorkspaceId> = workspaces
        .iter()
        .map(|w| (w.row.branch.clone(), w.workspace_id))
        .collect();
    let activity: Vec<u32> = vec![1; 24];
    let inputs = DashboardInputs {
        repos: repo_refs,
        workspaces,
        activity: &activity,
        column_widths: row::ColumnWidths::default(),
        nerd_fonts: false,
        fleet: crate::ui::bar::fleet::empty(),
        panel: None,
        hidden_repos: 0,
        elsewhere: Vec::new(),
        sync_notice: None,
    };
    let state = DashboardState {
        group_mode: GroupMode::Repo,
        // Pinned explicitly: the intra-repo assertions below are about
        // status-priority ordering, which is no longer the default.
        sort_mode: SortMode::Status,
        ..Default::default()
    };
    let targets = visible_targets(&inputs, &state);

    // ---- Cross-repo ordering (the lockstep this test guards) ----
    // The nav builder (`visible_targets`) and the renderer
    // (`render_by_repo` -> `by_repo::order_repos`) must emit repo headers
    // in the SAME order, namely ascending by persisted `sort_order`.
    // Repos were assigned distinct, reversed sort_order above, so the
    // expected order is the reverse of the fixture/input order — proving
    // both paths actually sort and don't just echo input order.
    let nav_repo_order: Vec<RepoId> = targets
        .iter()
        .filter_map(|t| match t {
            SelectionTarget::Repo(id) => Some(*id),
            _ => None,
        })
        .collect();
    // Reproduce the renderer's repo ordering via the exact function it
    // uses (`by_repo::order_repos`), built from the same `inputs.repos`.
    let mut render_views: Vec<crate::ui::dashboard::by_repo::RepoView<'_>> = inputs
        .repos
        .iter()
        .map(|r| crate::ui::dashboard::by_repo::RepoView {
            id: r.id.0 as u64,
            name: &r.name,
            path: r.path.to_string_lossy().into_owned(),
            counts: Default::default(),
            expanded: true,
            sort_order: r.sort_order,
            workspaces: Vec::new(),
            hidden: Vec::new(),
            elsewhere: Vec::new(),
            nerd_fonts: false,
        })
        .collect();
    crate::ui::dashboard::by_repo::order_repos(&mut render_views);
    let render_repo_order: Vec<RepoId> = render_views.iter().map(|v| RepoId(v.id as i64)).collect();
    // Expected: repos sorted ascending by the sort_order we injected,
    // which is the reverse of input order.
    let mut expected_order: Vec<RepoId> = inputs.repos.iter().map(|r| r.id).collect();
    expected_order.sort_by_key(|id| {
        inputs
            .repos
            .iter()
            .find(|r| r.id == *id)
            .unwrap()
            .sort_order
    });
    assert_eq!(
        nav_repo_order, render_repo_order,
        "nav and render must agree on cross-repo ordering"
    );
    assert_eq!(
        nav_repo_order, expected_order,
        "both paths must order repos ascending by sort_order"
    );
    // Sanity: the chosen sort_order really does reorder repos (so the
    // assertions above are not trivially satisfied by input order).
    let input_order: Vec<RepoId> = inputs.repos.iter().map(|r| r.id).collect();
    assert_ne!(
        nav_repo_order, input_order,
        "fixture must exercise a non-trivial reordering"
    );

    // ---- Intra-repo workspace ordering (unchanged) ----
    // Within the 'wsx' repo, workspaces should appear in status-priority
    // order (theme-tokens=Stalled first, then repo-overview=Question,
    // list-virtualization=Waiting, tech-stack-question=Complete).
    let wsx_repo_id = inputs.repos.iter().find(|r| r.name == "wsx").unwrap().id;
    let wsx_header_pos = targets
        .iter()
        .position(|t| matches!(t, SelectionTarget::Repo(id) if *id == wsx_repo_id))
        .expect("wsx header present");
    // Expect: header, then 4 workspaces in priority order.
    assert_eq!(
        targets[wsx_header_pos + 1],
        SelectionTarget::Workspace(id_for["bakedbean/theme-tokens"]),
        "stalled first"
    );
    assert_eq!(
        targets[wsx_header_pos + 2],
        SelectionTarget::Workspace(id_for["bakedbean/repo-overview"]),
        "question second"
    );
}

/// The renderer and the nav-index builder walk a shared flat index, so a row
/// the renderer draws third must be the nav builder's third target. Under
/// recency ordering the sort key is richer (pin, then age bucket, then name),
/// giving the two paths more room to disagree — so check the real rendered
/// row order against the real nav order rather than a hand-written sequence.
#[test]
fn visible_targets_matches_rendered_row_order_under_recency() {
    use crate::app::SelectionTarget;
    let fixtures = fixture::repos();
    let repos: Vec<Repo> = fixtures
        .iter()
        .enumerate()
        .map(|(i, r)| fake_repo(i as i64 + 1, &r.name, &r.path))
        .collect();
    let (repo_refs, workspaces) = build_inputs(&fixtures, &repos);
    let branch_for: std::collections::HashMap<crate::data::store::WorkspaceId, String> = workspaces
        .iter()
        .map(|w| (w.workspace_id, w.row.branch.clone()))
        .collect();
    let activity: Vec<u32> = vec![1; 24];
    let inputs = DashboardInputs {
        repos: repo_refs,
        workspaces,
        activity: &activity,
        column_widths: row::ColumnWidths::default(),
        nerd_fonts: false,
        fleet: crate::ui::bar::fleet::empty(),
        panel: None,
        hidden_repos: 0,
        elsewhere: Vec::new(),
        sync_notice: None,
    };
    let mut state = DashboardState {
        group_mode: GroupMode::Repo,
        sort_mode: SortMode::Recency,
        // Every repo expanded, so every row is both drawn and navigable.
        folded: inputs
            .repos
            .iter()
            .map(|r| (r.id.0 as u64, false))
            .collect(),
        ..Default::default()
    };

    let nav_branches: Vec<String> = visible_targets(&inputs, &state)
        .iter()
        .filter_map(|t| match t {
            SelectionTarget::Workspace(id) => Some(branch_for[id].clone()),
            _ => None,
        })
        .collect();

    let theme = Theme::wsx();
    let specs = crate::config::theme_file::bundled_default(&theme);
    let mut term = Terminal::new(TestBackend::new(160, 60)).unwrap();
    term.draw(|f| render(f, f.area(), &inputs, &mut state, 0, &theme, &specs))
        .unwrap();
    let buf = term.backend().buffer().clone();
    let lines: Vec<String> = (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect();
    // The branch column truncates long names with an ellipsis, so match on a
    // prefix short enough to survive it. Every fixture branch is unique at
    // this length, which the uniqueness assertion below pins down.
    const PREFIX: usize = 20;
    let mut all_branches: Vec<String> = branch_for.values().cloned().collect();
    all_branches.sort();
    let rendered_branches: Vec<String> = lines
        .iter()
        .filter_map(|line| {
            let hits: Vec<&String> = all_branches
                .iter()
                .filter(|b| line.contains(&b[..b.len().min(PREFIX)]))
                .collect();
            assert!(hits.len() < 2, "ambiguous branch prefixes in {line:?}");
            hits.first().map(|b| (*b).clone())
        })
        .collect();

    assert!(
        !rendered_branches.is_empty(),
        "fixture must render at least one workspace row"
    );
    assert_eq!(
        nav_branches, rendered_branches,
        "nav order must match the order rows are painted in"
    );
    // Guard the ordering itself, not just the agreement: within wsx, the
    // freshly blocked rows pin above the newer-but-unblocked ones.
    let wsx_rows: Vec<&String> = nav_branches
        .iter()
        .filter(|b| b.starts_with("bakedbean/"))
        .collect();
    assert_eq!(
        wsx_rows,
        vec![
            "bakedbean/repo-overview",       // Question, 29s  — pinned
            "bakedbean/theme-tokens",        // Stalled, 17m   — pinned
            "bakedbean/tech-stack-question", // Complete, 34s
            "bakedbean/list-virt",           // Waiting, 2m
        ]
    );
}

#[test]
fn repo_order_breaks_sort_order_ties_by_id_in_lockstep() {
    use crate::app::SelectionTarget;
    // Two repos deliberately share a sort_order (a tie that could only arise
    // from a manual DB edit). The immutable id tiebreaker must produce a total,
    // deterministic order — ascending id within the tie — and the nav builder
    // (`visible_targets`) must agree with the renderer (`order_repos`) exactly.
    // Ids/input order are arranged so the correct output is NOT the input
    // order, so the assertions can't pass by accident.
    let mut repos = [
        fake_repo(3, "gamma", "/tmp/g"),
        fake_repo(1, "alpha", "/tmp/a"),
        fake_repo(2, "beta", "/tmp/b"),
    ];
    repos[0].sort_order = 5; // gamma (id 3)
    repos[1].sort_order = 5; // alpha (id 1) — ties gamma
    repos[2].sort_order = 1; // beta  (id 2)

    let activity: Vec<u32> = vec![0; 24];
    let inputs = DashboardInputs {
        repos: repos.iter().collect(),
        workspaces: Vec::new(),
        activity: &activity,
        column_widths: row::ColumnWidths::default(),
        nerd_fonts: false,
        fleet: crate::ui::bar::fleet::empty(),
        panel: None,
        hidden_repos: 0,
        elsewhere: Vec::new(),
        sync_notice: None,
    };
    let state = DashboardState {
        group_mode: GroupMode::Repo,
        ..Default::default()
    };

    // Total order ascending by (sort_order, id): beta(1,2), alpha(5,1), gamma(5,3).
    let expected = vec![RepoId(2), RepoId(1), RepoId(3)];

    let targets = visible_targets(&inputs, &state);
    let nav: Vec<RepoId> = targets
        .iter()
        .filter_map(|t| match t {
            SelectionTarget::Repo(id) => Some(*id),
            _ => None,
        })
        .collect();

    let mut views: Vec<crate::ui::dashboard::by_repo::RepoView<'_>> = inputs
        .repos
        .iter()
        .map(|r| crate::ui::dashboard::by_repo::RepoView {
            id: r.id.0 as u64,
            name: &r.name,
            path: r.path.to_string_lossy().into_owned(),
            counts: Default::default(),
            expanded: true,
            sort_order: r.sort_order,
            workspaces: Vec::new(),
            hidden: Vec::new(),
            elsewhere: Vec::new(),
            nerd_fonts: false,
        })
        .collect();
    crate::ui::dashboard::by_repo::order_repos(&mut views);
    let render: Vec<RepoId> = views.iter().map(|v| RepoId(v.id as i64)).collect();

    assert_eq!(nav, expected, "nav breaks sort_order ties by ascending id");
    assert_eq!(
        render, expected,
        "render breaks sort_order ties by ascending id"
    );
    assert_eq!(nav, render, "nav and render agree under a sort_order tie");
}

fn base_row() -> row::RowInputs {
    row::RowInputs {
        agent: crate::pty::session::AgentKind::Claude,
        peers: Vec::new(),
        status: crate::ui::dashboard::status::Status::Idle,
        branch: "bb/some-branch".to_string(),
        pr_number: None,
        procs: 0,
        diff: None,
        column: None,
        ago_secs: None,
        last_active_ms: None,
        selected: false,
        yolo: false,
        badge: None,
        undelivered_mail: false,
        sync: None,
        shared: false,
        shared_active: false,
        lifecycle: None,
        review: None,
        unresolved: None,
        comments: None,
        nerd_fonts: false,
        name_color: None,
        workspace_id: WorkspaceId(1),
        has_multi_pane_layout: false,
        tags: Vec::new(),
    }
}

fn item_with_column<'a>(repo: &'a Repo, column: Option<RowColumn>) -> WorkspaceItem<'a> {
    WorkspaceItem {
        detail: Default::default(),
        repo,
        workspace_id: WorkspaceId(1),
        status: crate::ui::dashboard::status::Status::Idle,
        hide: Default::default(),
        row: row::RowInputs {
            column,
            ..base_row()
        },
    }
}

#[test]
fn matches_filter_matches_status_token() {
    let repo = fake_repo(1, "repo", "/tmp/repo");
    let item = item_with_column(
        &repo,
        Some(RowColumn {
            token: "working".into(),
            reported: false,
            body: ColumnBody::Empty,
        }),
    );
    assert!(matches_filter(&item, "work"));
    assert!(!matches_filter(&item, "blocked"));
}

#[test]
fn matches_filter_matches_recap_segments() {
    let repo = fake_repo(1, "repo", "/tmp/repo");
    let seg = |t: &str| column_content::RecapSegment {
        text: t.into(),
        authored: true,
        full: None,
    };
    let item = item_with_column(
        &repo,
        Some(RowColumn {
            token: "idle".into(),
            reported: false,
            body: ColumnBody::Recap {
                segments: vec![
                    seg("Audit V2 invoices"),
                    column_content::RecapSegment {
                        full: Some("chasing the rounding regression".into()),
                        ..seg("fix drift calc")
                    },
                ],
            },
        }),
    );
    assert!(
        matches_filter(&item, "rounding"),
        "full text behind a short form matches"
    );
    assert!(matches_filter(&item, "drift"));
    assert!(matches_filter(&item, "audit"));
    assert!(!matches_filter(&item, "nonexistent"));
}

#[test]
fn matches_filter_matches_tags_by_substring_and_hash_exactly() {
    let repo = fake_repo(1, "repo", "/tmp/repo");
    let mut item = item_with_column(&repo, None);
    item.row.tags = vec!["parked".into()];
    item.row.branch = "spike-x".into();
    assert!(matches_filter(&item, "park"));
    assert!(matches_filter(&item, "#parked"));
    assert!(matches_filter(&item, "#Parked"));
    assert!(!matches_filter(&item, "#park"), "# is exact");
    assert!(!matches_filter(&item, "#spike"), "# skips branch");
    assert!(matches_filter(&item, "spike"), "plain still hits branch");
}

#[test]
fn matches_filter_matches_fallback_text_and_branch() {
    let repo = fake_repo(1, "repo", "/tmp/repo");
    let item = item_with_column(
        &repo,
        Some(RowColumn {
            token: "idle".into(),
            reported: false,
            body: ColumnBody::Fallback {
                text: "migrate auth flow".into(),
                emphasis: ColumnEmphasis::Dim,
            },
        }),
    );
    assert!(matches_filter(&item, "auth"));
    assert!(matches_filter(&item, "some-branch"));
    let bare = item_with_column(&repo, None);
    assert!(!matches_filter(&bare, "anything"));
}

// ---- derived_agent_width fixtures ----

fn row_with_peers(n: usize) -> RowInputs {
    let mut r = base_row();
    r.peers = vec![
        row::PeerIndicator {
            agent: AgentKind::Codex,
            active: false
        };
        n
    ];
    r
}

/// Build a full `DashboardInputs` from the shared design fixture, leaked to
/// `'static` so tests can own it directly (mirrors `render_to_strings`'
/// construction but hands the caller the `DashboardInputs` itself instead of
/// rendering it immediately).
fn fixture_dashboard_inputs() -> DashboardInputs<'static> {
    let fixtures: &'static [fixture::FixtureRepo] = Box::leak(fixture::repos().into_boxed_slice());
    let repos: Vec<Repo> = fixtures
        .iter()
        .enumerate()
        .map(|(i, r)| fake_repo(i as i64 + 1, &r.name, &r.path))
        .collect();
    let repos: &'static [Repo] = Box::leak(repos.into_boxed_slice());
    let (repo_refs, workspaces) = build_inputs(fixtures, repos);
    let activity: &'static [u32] = Box::leak(vec![0u32; 24].into_boxed_slice());
    DashboardInputs {
        repos: repo_refs,
        workspaces,
        activity,
        column_widths: row::ColumnWidths::default(),
        nerd_fonts: false,
        fleet: crate::ui::bar::fleet::empty(),
        panel: None,
        hidden_repos: 0,
        elsewhere: Vec::new(),
        sync_notice: None,
    }
}

/// Same as `fixture_dashboard_inputs`, but every workspace has an open PR so
/// every row renders a clickable PR chip.
fn fixture_dashboard_inputs_with_pr() -> DashboardInputs<'static> {
    let mut inputs = fixture_dashboard_inputs();
    for w in inputs.workspaces.iter_mut() {
        w.row.lifecycle = Some(crate::git::forge::BranchLifecycle::PrOpen);
        w.row.pr_number = Some(100 + w.workspace_id.0 as u32);
    }
    inputs
}

fn give_workspace_peers(inputs: &mut DashboardInputs<'_>, index: usize, n: usize) {
    inputs.workspaces[index].row.peers = vec![
        row::PeerIndicator {
            agent: AgentKind::Codex,
            active: false
        };
        n
    ];
}

/// Render a single `ListItem` through a 1-row `TestBackend` and read the
/// buffer back as a string, so tests can assert on exactly what a flat list
/// index will paint on screen.
fn item_text(item: &ratatui::widgets::ListItem<'static>) -> String {
    let backend = TestBackend::new(160, 1);
    let mut term = Terminal::new(backend).unwrap();
    term.draw(|f| {
        let list = List::new(vec![item.clone()]);
        f.render_widget(list, f.area());
    })
    .unwrap();
    let buf = term.backend().buffer().clone();
    (0..buf.area.width)
        .map(|x| buf[(x, 0)].symbol().to_string())
        .collect()
}

#[test]
fn derived_agent_width_is_one_when_no_workspace_has_peers() {
    let rows = [row_with_peers(0), row_with_peers(0)];
    assert_eq!(derived_agent_width(rows.iter()), 1);
}

#[test]
fn derived_agent_width_takes_the_max_across_rows() {
    let rows = [row_with_peers(0), row_with_peers(2), row_with_peers(1)];
    assert_eq!(derived_agent_width(rows.iter()), 3);
}

#[test]
fn derived_agent_width_clamps_to_the_cap() {
    let rows = [row_with_peers(9)];
    assert_eq!(derived_agent_width(rows.iter()), MAX_AGENT_WIDTH);
}

#[test]
fn derived_agent_width_of_nothing_is_one() {
    let rows: Vec<RowInputs> = Vec::new();
    assert_eq!(derived_agent_width(rows.iter()), 1);
}

#[test]
fn folded_repos_do_not_widen_the_strip() {
    // A peer-heavy workspace inside a collapsed repo is not drawn, so
    // it must not tax the recap column of the rows that ARE drawn. Fold
    // ONLY the peer-heavy repo, leaving another repo expanded, so the
    // assertion actually distinguishes "folded rows excluded from the
    // derivation" from "folded rows counted" — every workspace has a PR
    // chip (so chips is non-empty either way) and the visible chip's x
    // must land exactly where it would at the default (unwidened) width.
    let mut inputs = fixture_dashboard_inputs_with_pr();
    give_workspace_peers(&mut inputs, 0, 3);
    let folded_repo_id = inputs.workspaces[0].repo.id;
    let mut state = DashboardState::default();
    state.folded.insert(folded_repo_id.0 as u64, true);
    let (items, chips, _) = render_by_repo(&inputs, &mut state, 0, 160, &Theme::wsx());
    assert!(!chips.is_empty(), "other repos still render rows");
    let (ws_id, flat_idx, (x, _w)) = chips[0];
    let rendered = item_text(&items[flat_idx]);
    assert_eq!(
        rendered.chars().position(|c| c == '⏺'),
        Some(x as usize),
        "hit span must match where the chip actually rendered:\n  {rendered:?}"
    );
    let visible_row = &inputs
        .workspaces
        .iter()
        .find(|w| w.workspace_id == ws_id)
        .unwrap()
        .row;
    let (x_unwidened, _) =
        row::pr_chip_hit_span(visible_row, row::ColumnWidths::default()).unwrap();
    assert_eq!(
        x, x_unwidened,
        "the folded repo's 3 peers must not widen the strip for a visible row"
    );
}

#[test]
fn chip_hit_spans_use_the_widened_strip() {
    // The regression this task exists to prevent: hit spans computed at
    // the unwidened width while rows render at the widened one.
    let mut inputs = fixture_dashboard_inputs_with_pr();
    give_workspace_peers(&mut inputs, 0, 2);
    let mut state = DashboardState::default();
    let (items, chips, _) = render_by_repo(&inputs, &mut state, 0, 160, &Theme::wsx());
    let (ws_id, flat_idx, (x, _w)) = chips[0];
    let rendered = item_text(&items[flat_idx]);
    assert_eq!(
        rendered.chars().position(|c| c == '⏺'),
        Some(x as usize),
        "hit span must match where the chip actually rendered:\n  {rendered:?}"
    );
    // Prove the derived width actually reaches the render, not just that
    // both consumers happen to agree at whatever (possibly unwidened)
    // width they were both given. 2 peers + primary = 3 live agents, one
    // more cell than the default width of 1, so every chip — including
    // rows with no peers of their own — must sit 2 columns further right
    // than it would at the unwidened default.
    let row_for_chip = &inputs
        .workspaces
        .iter()
        .find(|w| w.workspace_id == ws_id)
        .unwrap()
        .row;
    let (x_default, _) = row::pr_chip_hit_span(row_for_chip, row::ColumnWidths::default()).unwrap();
    assert_eq!(
        x,
        x_default + 2,
        "derived width must reach the render: a 3-wide strip shifts every chip 2 columns"
    );
}

/// Renders a dashboard whose row list comes back empty, and returns the body
/// text. `repos` drives which empty state applies.
fn render_empty_body(repos: &[Repo], group: GroupMode, filter: Option<&str>) -> String {
    let repo_refs: Vec<&Repo> = repos.iter().collect();
    let activity: Vec<u32> = (0..24).collect();
    let inputs = DashboardInputs {
        repos: repo_refs,
        workspaces: Vec::new(),
        activity: &activity,
        column_widths: row::ColumnWidths::default(),
        nerd_fonts: false,
        fleet: crate::ui::bar::fleet::empty(),
        panel: None,
        hidden_repos: 0,
        elsewhere: Vec::new(),
        sync_notice: None,
    };
    let mut state = DashboardState {
        group_mode: group,
        filter: filter.map(str::to_string),
        ..Default::default()
    };
    let theme = Theme::wsx();
    let specs = crate::config::theme_file::bundled_default(&theme);
    let mut term = Terminal::new(TestBackend::new(160, 12)).unwrap();
    term.draw(|f| render(f, f.area(), &inputs, &mut state, 0, &theme, &specs))
        .unwrap();
    let buf = term.backend().buffer().clone();
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// An empty body must say why it is empty. The two causes need opposite
/// responses — clear the filter, or register a repo — so they must not share
/// a message.
#[test]
fn empty_body_distinguishes_no_repos_from_a_filter_that_hid_everything() {
    let none: Vec<Repo> = Vec::new();
    for group in [GroupMode::Repo, GroupMode::Attention] {
        let body = render_empty_body(&none, group, None);
        assert!(
            body.contains("(no repos · run wsx repo add <path>)"),
            "{group:?} with no repos should name the remedy:\n{body}"
        );
    }

    let one = vec![fake_repo(1, "alpha", "/tmp/alpha")];
    let filtered = render_empty_body(&one, GroupMode::Attention, Some("zzz"));
    assert!(
        filtered.contains("(no matching workspaces)"),
        "a filter that hid every row must not read as 'no repos':\n{filtered}"
    );
    assert!(
        !filtered.contains("no repos"),
        "a filter that hid every row must not read as 'no repos':\n{filtered}"
    );
}

/// The remedy is only correct while there genuinely are no repos: a
/// registered repo always draws something (its header, or a QUIET REPOS row),
/// so the empty-body message must never appear alongside one.
#[test]
fn a_registered_repo_never_shows_the_empty_body_message() {
    let one = vec![fake_repo(1, "alpha", "/tmp/alpha")];
    for group in [GroupMode::Repo, GroupMode::Attention] {
        let body = render_empty_body(&one, group, None);
        assert!(
            body.contains("alpha"),
            "{group:?} should draw the repo:\n{body}"
        );
        assert!(
            !body.contains("no repos"),
            "{group:?} has a repo, so the empty-body message is wrong:\n{body}"
        );
    }
}

// ---- ordered_sections: the one ordering both the nav index and the
// workspace-updates panel are built on ----

#[test]
fn ordered_sections_by_repo_emits_every_repo_in_sort_order_with_rows_ordered() {
    let fixtures = fixture::repos();
    let mut repos: Vec<Repo> = fixtures
        .iter()
        .enumerate()
        .map(|(i, r)| fake_repo(i as i64 + 1, &r.name, &r.path))
        .collect();
    // Reverse the persisted order so the expected output differs from the
    // input order — an echo of input order must not pass.
    let n = repos.len() as i64;
    for (i, repo) in repos.iter_mut().enumerate() {
        repo.sort_order = (n - 1 - i as i64) * 10;
    }
    // One extra repo with no workspaces: by-repo still emits its section
    // (the dashboard draws its header), the panel is what skips it.
    let mut empty = fake_repo(99, "empty", "/tmp/empty");
    empty.sort_order = -1;
    repos.push(empty);
    let (repo_refs, workspaces) = build_inputs(&fixtures, &repos[..fixtures.len()]);
    let mut repo_refs = repo_refs;
    repo_refs.push(&repos[repos.len() - 1]);

    let sections = ordered_sections(
        &repo_refs,
        &workspaces,
        GroupMode::Repo,
        SortMode::Recency,
        sort::BLOCKED_PIN_MAX_AGE_DEFAULT_SECS,
    );

    // Sections come out ascending by sort_order: the empty repo (-1) first,
    // then the fixtures reversed.
    let kinds: Vec<SectionKind> = sections.iter().map(|s| s.kind.clone()).collect();
    let mut expected_repo_ids: Vec<RepoId> = vec![RepoId(99)];
    expected_repo_ids.extend((1..=fixtures.len() as i64).rev().map(RepoId));
    assert_eq!(
        kinds,
        expected_repo_ids
            .iter()
            .map(|id| SectionKind::Repo(*id))
            .collect::<Vec<_>>()
    );
    assert!(
        sections[0].workspace_ids.is_empty(),
        "empty repo has no rows"
    );

    // Within each repo the rows are in `order_workspaces` order under the
    // requested sort mode — the same comparator the renderer uses.
    for s in &sections[1..] {
        let SectionKind::Repo(rid) = s.kind else {
            unreachable!()
        };
        let mut rows: Vec<row::RowInputs> = workspaces
            .iter()
            .filter(|w| w.repo.id == rid)
            .map(|w| w.row.clone())
            .collect();
        sort::order_workspaces(
            &mut rows,
            SortMode::Recency,
            sort::BLOCKED_PIN_MAX_AGE_DEFAULT_SECS,
        );
        let expected: Vec<WorkspaceId> = rows.iter().map(|r| r.workspace_id).collect();
        assert_eq!(s.workspace_ids, expected, "rows of repo {rid:?}");
        assert_eq!(
            s.counts.total() as usize,
            expected.len(),
            "counts cover the section's rows"
        );
    }
}

#[test]
fn ordered_sections_by_attention_emits_non_empty_sections_in_urgency_order() {
    use crate::ui::dashboard::status::Status;
    let repos = [
        fake_repo(1, "alpha", "/tmp/a"),
        fake_repo(2, "beta", "/tmp/b"),
    ];
    let mk = |repo: &'static Repo, id: i64, status: Status, ago: Option<u64>| {
        let mut row = base_row();
        row.status = status;
        row.ago_secs = ago;
        row.workspace_id = WorkspaceId(id);
        row.branch = format!("ws-{id}");
        WorkspaceItem {
            detail: Default::default(),
            repo,
            workspace_id: WorkspaceId(id),
            status,
            hide: Default::default(),
            row,
        }
    };
    // Leak so the items can borrow with 'static; test-only.
    let repos: &'static [Repo] = Box::leak(Box::new(repos));
    // alpha is ALL idle — the dashboard folds it into QUIET REPOS, but the
    // pure ordering keeps its rows in IDLE; the caller decides what to hide.
    let workspaces = vec![
        mk(&repos[0], 10, Status::Idle, Some(500)),
        mk(&repos[0], 11, Status::Idle, Some(50)),
        mk(&repos[1], 20, Status::Thinking, Some(5)),
        mk(&repos[1], 21, Status::Question, Some(60)),
        mk(&repos[1], 22, Status::Stalled, Some(10)),
    ];
    let sections = ordered_sections(
        &repos.iter().collect::<Vec<_>>(),
        &workspaces,
        GroupMode::Attention,
        SortMode::Recency,
        sort::BLOCKED_PIN_MAX_AGE_DEFAULT_SECS,
    );
    let kinds: Vec<SectionKind> = sections.iter().map(|s| s.kind.clone()).collect();
    assert_eq!(
        kinds,
        vec![
            SectionKind::Attention(AttentionSection::NeedsAttention),
            SectionKind::Attention(AttentionSection::Working),
            SectionKind::Attention(AttentionSection::Idle),
        ],
        "RECENT is empty and so is skipped"
    );
    // NEEDS ATTENTION: priority desc (stalled outranks question).
    assert_eq!(
        sections[0].workspace_ids,
        vec![WorkspaceId(22), WorkspaceId(21)]
    );
    assert_eq!(sections[1].workspace_ids, vec![WorkspaceId(20)]);
    // IDLE: most recent first, alpha's rows kept.
    assert_eq!(
        sections[2].workspace_ids,
        vec![WorkspaceId(11), WorkspaceId(10)]
    );
}

#[test]
fn footer_shows_a_theme_notice_instead_of_hints() {
    let theme = Theme::wsx();
    let specs = crate::config::theme_file::bundled_default(&theme);
    let backend = TestBackend::new(80, 1);
    let mut term = Terminal::new(backend).unwrap();
    let mut out = None;
    term.draw(|f| {
        out = Some(render_footer(
            f,
            f.area(),
            &[],
            &theme,
            &specs,
            "24h",
            true,
            false,
            Some("theme.toml: [pr].format: col 3: unknown `$nope`"),
            &[],
            crate::ui::bar::fleet::empty(),
        ));
    })
    .unwrap();
    let out = out.unwrap();
    assert!(out.graph.is_none());
    assert!(out.hints.is_empty());
    assert!(out.hosts.is_empty());
    let buf = term.backend().buffer();
    let row: String = (0..80).map(|x| buf[(x, 0)].symbol().to_string()).collect();
    assert!(row.starts_with("theme.toml: [pr].format"), "{row:?}");
    assert_eq!(buf[(0, 0)].fg, theme.err);
}

mod hide_rules {
    use super::*;
    use crate::data::hide_rules::{HideRule, HideRules, PrCriterion};
    use crate::git::forge::BranchLifecycle::{self, *};

    const MERGED: HideRule = HideRule::Pr(PrCriterion::Merged);
    const NO_PR: HideRule = HideRule::Pr(PrCriterion::NoPr);

    fn item<'a>(
        repo: &'a Repo,
        id: i64,
        branch: &str,
        lc: Option<BranchLifecycle>,
    ) -> WorkspaceItem<'a> {
        WorkspaceItem {
            detail: Default::default(),
            repo,
            workspace_id: WorkspaceId(id),
            status: Status::Idle,
            hide: HideSubject {
                lifecycle: lc,
                ..Default::default()
            },
            row: row::RowInputs {
                agent: AgentKind::Claude,
                peers: Vec::new(),
                status: Status::Idle,
                branch: branch.to_string(),
                pr_number: None,
                procs: 0,
                diff: None,
                column: None,
                ago_secs: Some(id as u64),
                last_active_ms: None,
                selected: false,
                yolo: false,
                badge: None,
                undelivered_mail: false,
                sync: None,
                shared: false,
                shared_active: false,
                lifecycle: lc,
                review: None,
                unresolved: None,
                comments: None,
                nerd_fonts: false,
                name_color: None,
                workspace_id: WorkspaceId(id),
                has_multi_pane_layout: false,
                tags: Vec::new(),
            },
        }
    }

    fn repo_with(rules: &str) -> Repo {
        let mut r = fake_repo(1, "wsx", "/r/wsx");
        r.hide_rules = HideRules::parse(Some(rules));
        r
    }

    /// open-pr and unknown-pr visible; two merged and one no-PR hidden.
    fn items(repo: &Repo) -> Vec<WorkspaceItem<'_>> {
        vec![
            item(repo, 1, "open-pr", Some(PrOpen)),
            item(repo, 2, "merged-a", Some(PrMerged)),
            item(repo, 3, "merged-b", Some(PrMerged)),
            item(repo, 4, "no-pr", Some(NoPr)),
            item(repo, 5, "unknown-pr", None),
        ]
    }

    fn inputs<'a>(repo: &'a Repo, ws: Vec<WorkspaceItem<'a>>) -> DashboardInputs<'a> {
        DashboardInputs {
            repos: vec![repo],
            workspaces: ws,
            activity: &[],
            column_widths: row::ColumnWidths::default(),
            nerd_fonts: false,
            fleet: crate::ui::bar::fleet::empty(),
            panel: None,
            hidden_repos: 0,
            elsewhere: Vec::new(),
            sync_notice: None,
        }
    }

    fn draw(inputs: &DashboardInputs<'_>, state: &mut DashboardState) -> String {
        let theme = Theme::wsx();
        let specs = crate::config::theme_file::bundled_default(&theme);
        let mut term = Terminal::new(TestBackend::new(160, 30)).unwrap();
        term.draw(|f| render(f, f.area(), inputs, state, 0, &theme, &specs))
            .unwrap();
        let buf = term.backend().buffer().clone();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn line_with<'s>(screen: &'s str, needle: &str) -> &'s str {
        screen
            .lines()
            .find(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("no line with {needle:?}"))
    }

    #[test]
    fn by_repo_hides_matching_rows_and_draws_one_summary_row_per_rule() {
        let repo = repo_with("pr:merged,pr:none");
        let inputs = inputs(&repo, items(&repo));
        let screen = draw(&inputs, &mut DashboardState::default());
        assert!(screen.contains("open-pr"));
        assert!(
            !screen.contains("merged-a")
                && !screen.contains("merged-b")
                && !screen.contains("no-pr ")
        );
        assert!(line_with(&screen, "merged").contains("2 hidden"));
        assert!(line_with(&screen, "no PR").contains("1 hidden"));
    }

    #[test]
    fn unknown_lifecycle_row_stays_visible() {
        let repo = repo_with("pr:merged,pr:none,pr:open");
        let inputs = inputs(&repo, items(&repo));
        assert!(draw(&inputs, &mut DashboardState::default()).contains("unknown-pr"));
    }

    #[test]
    fn header_counts_cover_visible_rows_only() {
        let repo = repo_with("pr:merged,pr:none");
        let inputs = inputs(&repo, items(&repo));
        let screen = draw(&inputs, &mut DashboardState::default());
        assert!(line_with(&screen, "/r/wsx").contains("2 ws"));
    }

    fn tag<'a>(mut it: WorkspaceItem<'a>, t: &str) -> WorkspaceItem<'a> {
        it.hide.tags.push(std::sync::Arc::from(t));
        it
    }

    #[test]
    fn tag_rule_hides_into_a_hash_group() {
        let repo = repo_with("tag:parked");
        let mut ws = items(&repo);
        ws[0] = tag(item(&repo, 1, "open-pr", Some(PrOpen)), "parked");
        let screen = draw(&inputs(&repo, ws), &mut DashboardState::default());
        assert!(!screen.contains("open-pr"));
        let group = line_with(&screen, "#parked");
        assert!(group.contains("1 hidden"));
        assert!(!group.contains('\u{2387}'), "no branch glyph: {group:?}");
    }

    #[test]
    fn tag_rule_wins_over_pr_rule_in_dashboard() {
        let repo = repo_with("pr:merged,tag:merged");
        let tagged = |repo| {
            let mut ws = items(repo);
            ws[1] = tag(item(repo, 2, "merged-a", Some(PrMerged)), "merged");
            ws
        };
        let t = visible_targets(&inputs(&repo, tagged(&repo)), &DashboardState::default());
        let rid = RepoId(1);
        let tag_group = SelectionTarget::HiddenGroup {
            repo: rid,
            rule: HideRule::tag("merged"),
        };
        let pr_group = SelectionTarget::HiddenGroup {
            repo: rid,
            rule: MERGED,
        };
        let ti = t.iter().position(|x| *x == tag_group).expect("tag group");
        let pi = t.iter().position(|x| *x == pr_group).expect("pr group");
        assert!(ti < pi, "tag groups render first: {t:?}");
        let screen = draw(
            &inputs(&repo, tagged(&repo)),
            &mut DashboardState::default(),
        );
        assert!(
            screen.lines().any(|l| l.contains("#merged  ·  1 hidden")),
            "{screen}"
        );
        assert!(
            screen
                .lines()
                .any(|l| l.contains("merged  ·  1 hidden") && !l.contains('#')),
            "merged-b stays in the PR group: {screen}"
        );
    }

    #[test]
    fn visible_targets_list_group_rows_after_visible_rows() {
        let repo = repo_with("pr:merged,pr:none");
        let inputs = inputs(&repo, items(&repo));
        let t = visible_targets(&inputs, &DashboardState::default());
        let rid = RepoId(1);
        assert_eq!(&t[0], &SelectionTarget::Repo(rid));
        assert_eq!(t.len(), 5, "{t:?}"); // header, 2 visible, 2 groups
        assert_eq!(
            t[3],
            SelectionTarget::HiddenGroup {
                repo: rid,
                rule: MERGED
            }
        );
        assert_eq!(
            t[4],
            SelectionTarget::HiddenGroup {
                repo: rid,
                rule: NO_PR
            }
        );
    }

    #[test]
    fn expanded_group_shows_its_rows_and_makes_them_selectable() {
        let repo = repo_with("pr:merged,pr:none");
        let inputs = inputs(&repo, items(&repo));
        let mut state = DashboardState::default();
        state.expanded_hidden.insert((RepoId(1), MERGED));
        let t = visible_targets(&inputs, &state);
        let g = t
            .iter()
            .position(|x| {
                *x == SelectionTarget::HiddenGroup {
                    repo: RepoId(1),
                    rule: MERGED,
                }
            })
            .unwrap();
        let mut after = t[g + 1..g + 3].to_vec();
        after.sort_by_key(|x| format!("{x:?}"));
        assert_eq!(
            after,
            vec![
                SelectionTarget::Workspace(WorkspaceId(2)),
                SelectionTarget::Workspace(WorkspaceId(3))
            ]
        );
        let screen = draw(&inputs, &mut state);
        assert!(screen.contains("merged-a") && screen.contains("merged-b"));
        assert!(!screen.contains("no-pr "), "other groups stay collapsed");
    }

    /// Lines between an open group's last row and the next group's label,
    /// and between that label and the one above when both are folded.
    fn assert_open_group_is_spaced(mode: GroupMode) {
        let repo = repo_with("pr:merged,pr:none");
        let inputs = inputs(&repo, items(&repo));
        let mut state = DashboardState {
            group_mode: mode,
            ..Default::default()
        };
        let y = |s: &str, n: &str| s.lines().position(|l| l.contains(n)).unwrap();
        let folded = draw(&inputs, &mut state);
        assert_eq!(
            y(&folded, "no PR  ·  1 hidden"),
            y(&folded, "merged  ·  2 hidden") + 1,
            "{folded}"
        );
        state.expanded_hidden.insert((RepoId(1), MERGED));
        let open = draw(&inputs, &mut state);
        let next = y(&open, "no PR  ·  1 hidden");
        assert_eq!(next, y(&open, "merged  ·  2 hidden") + 4, "{open}");
        assert_eq!(open.lines().nth(next - 1).unwrap().trim(), "", "{open}");
    }

    #[test]
    fn by_repo_open_group_is_spaced_from_the_next() {
        assert_open_group_is_spaced(GroupMode::Repo);
    }

    #[test]
    fn attention_open_group_is_spaced_from_the_next() {
        assert_open_group_is_spaced(GroupMode::Attention);
    }

    /// The repo's own spacer already follows its last group.
    #[test]
    fn by_repo_last_open_group_adds_no_second_spacer() {
        let repo = repo_with("pr:merged");
        let other = Repo {
            id: RepoId(2),
            name: "other".into(),
            path: "/r/other".into(),
            sort_order: 1,
            ..repo.clone()
        };
        let mut inputs = inputs(&repo, items(&repo));
        inputs.repos.push(&other);
        let mut state = DashboardState::default();
        state.expanded_hidden.insert((RepoId(1), MERGED));
        let s = draw(&inputs, &mut state);
        let y = |n: &str| s.lines().position(|l| l.contains(n)).unwrap();
        let last = y("merged-a").max(y("merged-b"));
        assert_eq!(y("/r/other"), last + 2, "{s}");
    }

    #[test]
    fn active_filter_bypasses_hide_rules() {
        let repo = repo_with("pr:merged,pr:none");
        let inputs = inputs(&repo, items(&repo));
        let mut state = DashboardState {
            filter: Some("merged".into()),
            ..Default::default()
        };
        let screen = draw(&inputs, &mut state);
        assert!(screen.contains("merged-a"));
        assert!(!screen.contains("hidden"));
        assert!(
            !visible_targets(&inputs, &state)
                .iter()
                .any(|t| matches!(t, SelectionTarget::HiddenGroup { .. }))
        );
    }

    #[test]
    fn all_hidden_repo_keeps_header_and_summary_rows() {
        let repo = repo_with("pr:merged");
        let ws = vec![item(&repo, 2, "merged-a", Some(PrMerged))];
        let inputs = inputs(&repo, ws);
        let t = visible_targets(&inputs, &DashboardState::default());
        assert_eq!(
            t,
            vec![
                SelectionTarget::Repo(RepoId(1)),
                SelectionTarget::HiddenGroup {
                    repo: RepoId(1),
                    rule: MERGED
                },
            ]
        );
        let screen = draw(&inputs, &mut DashboardState::default());
        assert!(
            line_with(&screen, "/r/wsx").contains('▾'),
            "header expanded"
        );
        assert!(line_with(&screen, "merged").contains("1 hidden"));
    }

    #[test]
    fn attention_view_lists_hidden_groups_in_their_own_section() {
        let repo = repo_with("pr:merged,pr:none");
        let inputs = inputs(&repo, items(&repo));
        let mut state = DashboardState {
            group_mode: GroupMode::Attention,
            ..Default::default()
        };
        let screen = draw(&inputs, &mut state);
        assert!(screen.contains("HIDDEN"));
        assert!(line_with(&screen, "wsx · ").contains("2 hidden"));
        assert!(!screen.contains("merged-a"));
        let t = visible_targets(&inputs, &state);
        assert_eq!(
            t.iter()
                .filter(|x| matches!(x, SelectionTarget::HiddenGroup { .. }))
                .count(),
            2
        );
    }

    #[test]
    fn all_hidden_repo_is_not_quiet() {
        let repo = repo_with("pr:merged");
        let inputs = inputs(&repo, vec![item(&repo, 2, "merged-a", Some(PrMerged))]);
        let mut state = DashboardState {
            group_mode: GroupMode::Attention,
            ..Default::default()
        };
        let screen = draw(&inputs, &mut state);
        assert!(!screen.contains("QUIET REPOS"), "{screen}");
        assert!(screen.contains("HIDDEN"));
    }

    #[test]
    fn attention_expanded_group_rows_are_selectable() {
        let repo = repo_with("pr:merged");
        let inputs = inputs(&repo, items(&repo));
        let mut state = DashboardState {
            group_mode: GroupMode::Attention,
            ..Default::default()
        };
        state.expanded_hidden.insert((RepoId(1), MERGED));
        let t = visible_targets(&inputs, &state);
        assert!(t.contains(&SelectionTarget::Workspace(WorkspaceId(2))));
        assert!(draw(&inputs, &mut state).contains("merged-a"));
    }

    /// Text of the lines painted with the selection highlight.
    fn highlighted_lines(inputs: &DashboardInputs<'_>, state: &mut DashboardState) -> Vec<String> {
        let theme = Theme::wsx();
        let specs = crate::config::theme_file::bundled_default(&theme);
        let mut term = Terminal::new(TestBackend::new(160, 30)).unwrap();
        term.draw(|f| render(f, f.area(), inputs, state, 0, &theme, &specs))
            .unwrap();
        let buf = term.backend().buffer().clone();
        let bg = theme.selected_bg_style().bg;
        (0..buf.area.height)
            .filter(|&y| y > 0 && (0..buf.area.width).any(|x| buf[(x, y)].bg == bg.unwrap()))
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect()
    }

    /// The selection highlight must land on the row `visible_targets` names.
    fn assert_lockstep(mode: GroupMode) {
        let repo = repo_with("pr:merged,pr:none");
        let inputs = inputs(&repo, items(&repo));
        let mut state = DashboardState {
            group_mode: mode,
            ..Default::default()
        };
        state.expanded_hidden.insert((RepoId(1), MERGED));
        for (target, needle) in [
            (
                SelectionTarget::HiddenGroup {
                    repo: RepoId(1),
                    rule: MERGED,
                },
                "merged  ·  2 hidden",
            ),
            (
                SelectionTarget::HiddenGroup {
                    repo: RepoId(1),
                    rule: NO_PR,
                },
                "no PR  ·  1 hidden",
            ),
            (SelectionTarget::Workspace(WorkspaceId(2)), "merged-a"),
            (SelectionTarget::Workspace(WorkspaceId(3)), "merged-b"),
        ] {
            assert!(visible_targets(&inputs, &state).contains(&target));
            state.selection = Some(target.clone());
            let hl = highlighted_lines(&inputs, &mut state);
            assert_eq!(hl.len(), 1, "{target:?}: {hl:?}");
            assert!(hl[0].contains(needle), "{target:?}: {hl:?}");
            assert!(state.list_state.selected().is_some());
        }
    }

    #[test]
    fn by_repo_selection_highlight_matches_visible_targets() {
        assert_lockstep(GroupMode::Repo);
    }

    #[test]
    fn attention_selection_highlight_matches_visible_targets() {
        assert_lockstep(GroupMode::Attention);
    }

    fn with_status(mut it: WorkspaceItem<'_>, s: Status) -> WorkspaceItem<'_> {
        it.status = s;
        it.row.status = s;
        it
    }

    /// open-pr asks a question, merged-a (hidden by a rule) asks too,
    /// no-pr is thinking, the rest are idle.
    fn mixed(repo: &Repo) -> Vec<WorkspaceItem<'_>> {
        let mut ws = items(repo);
        ws[0] = with_status(ws[0].clone(), Status::Question);
        ws[1] = with_status(ws[1].clone(), Status::Question);
        ws[3] = with_status(ws[3].clone(), Status::Thinking);
        ws
    }

    fn shown_workspaces(t: &[SelectionTarget]) -> Vec<WorkspaceId> {
        let mut ids: Vec<WorkspaceId> = t
            .iter()
            .filter_map(|x| match x {
                SelectionTarget::Workspace(id) => Some(*id),
                _ => None,
            })
            .collect();
        ids.sort_by_key(|id| id.0);
        ids
    }

    /// A status filter shows exactly that status's rows — hidden-rule rows
    /// included, so the list agrees with the header tally that counted them.
    #[test]
    fn status_filter_keeps_only_that_status_in_both_views() {
        let repo = repo_with("pr:merged,pr:none");
        let inputs = inputs(&repo, mixed(&repo));
        for group in [GroupMode::Repo, GroupMode::Attention] {
            let mut state = DashboardState {
                group_mode: group,
                status_filter: Some(Status::Question),
                ..Default::default()
            };
            let t = visible_targets(&inputs, &state);
            assert_eq!(
                shown_workspaces(&t),
                [WorkspaceId(1), WorkspaceId(2)],
                "{group:?}: {t:?}"
            );
            let screen = draw(&inputs, &mut state);
            assert!(
                screen.contains("open-pr") && screen.contains("merged-a"),
                "{group:?}:\n{screen}"
            );
            for gone in ["merged-b", "no-pr ", "unknown-pr", "hidden"] {
                assert!(
                    !screen.contains(gone),
                    "{group:?} shows {gone:?}:\n{screen}"
                );
            }
        }
    }

    /// The typed needle and the clicked status both apply.
    #[test]
    fn status_filter_combines_with_the_text_filter() {
        let repo = repo_with("pr:merged,pr:none");
        let inputs = inputs(&repo, mixed(&repo));
        let state = DashboardState {
            filter: Some("merged".into()),
            status_filter: Some(Status::Question),
            ..Default::default()
        };
        assert_eq!(
            shown_workspaces(&visible_targets(&inputs, &state)),
            [WorkspaceId(2)]
        );
    }

    /// By attention folds an all-idle repo into QUIET REPOS, which renders
    /// no rows. Filtering to idle must still list the idle rows.
    #[test]
    fn idle_status_filter_lists_rows_instead_of_a_quiet_repo() {
        let repo = repo_with("");
        let inputs = inputs(&repo, items(&repo));
        let mut state = DashboardState {
            group_mode: GroupMode::Attention,
            status_filter: Some(Status::Idle),
            ..Default::default()
        };
        assert_eq!(shown_workspaces(&visible_targets(&inputs, &state)).len(), 5);
        let screen = draw(&inputs, &mut state);
        assert!(!screen.contains("QUIET"), "{screen}");
        assert!(screen.contains("unknown-pr"), "{screen}");
    }

    /// The header hands back one click rect per tally item, on the header
    /// row and over that item's label, whatever the list shows.
    #[test]
    fn render_returns_a_rect_per_header_status() {
        let repo = repo_with("pr:merged,pr:none");
        let inputs = inputs(&repo, mixed(&repo));
        let theme = Theme::wsx();
        let specs = crate::config::theme_file::bundled_default(&theme);
        let mut state = DashboardState {
            status_filter: Some(Status::Stalled),
            ..Default::default()
        };
        let mut term = Terminal::new(TestBackend::new(160, 30)).unwrap();
        let mut out = ListClickTargets::default();
        term.draw(|f| {
            out = render_without_footer(f, f.area(), &inputs, &mut state, 0, &theme, &specs)
        })
        .unwrap();
        let buf = term.backend().buffer().clone();
        let statuses: Vec<Status> = out.statuses.iter().map(|(s, _)| *s).collect();
        assert_eq!(
            statuses,
            [
                Status::Question,
                Status::Stalled,
                Status::Thinking,
                Status::Idle
            ],
            "the tally counts every row, even with the list filtered empty, \
             and keeps the active status at zero"
        );
        for (status, r) in &out.statuses {
            assert_eq!(r.y, 0);
            let text: String = (r.x..r.x + r.width)
                .map(|x| buf[(x, 0)].symbol().to_string())
                .collect();
            assert!(text.ends_with(status.label()), "{status:?}: {text:?}");
        }
    }

    /// A theme that leaves `$statuses` off the header gets the strip row
    /// instead, which offers no click targets.
    #[test]
    fn the_fallback_strip_row_is_not_clickable() {
        let src = "[dashboard_header]\nformat = \"$brand(  $filter)\"\n";
        let theme = Theme::wsx();
        let specs = crate::config::theme_file::resolve(
            crate::config::theme_file::ThemeFile::parse(src).unwrap(),
            &theme,
        )
        .unwrap();
        let repo = repo_with("");
        let inputs = inputs(&repo, mixed(&repo));
        let mut state = DashboardState::default();
        let mut term = Terminal::new(TestBackend::new(160, 30)).unwrap();
        let mut out = ListClickTargets::default();
        term.draw(|f| {
            out = render_without_footer(f, f.area(), &inputs, &mut state, 0, &theme, &specs)
        })
        .unwrap();
        let buf = term.backend().buffer().clone();
        let strip: String = (0..40).map(|x| buf[(x, 1)].symbol().to_string()).collect();
        assert!(
            strip.starts_with("? 2 question"),
            "strip row drawn: {strip:?}"
        );
        assert!(out.statuses.is_empty(), "{:?}", out.statuses);
    }

    /// A status with no rows left reads as a filter that hid everything.
    #[test]
    fn status_filter_with_no_matches_says_so() {
        let repo = repo_with("");
        let inputs = inputs(&repo, items(&repo));
        let mut state = DashboardState {
            group_mode: GroupMode::Attention,
            status_filter: Some(Status::Stalled),
            ..Default::default()
        };
        let screen = draw(&inputs, &mut state);
        assert!(screen.contains("(no matching workspaces)"), "{screen}");
    }
}

#[test]
fn parse_show_tags_normalizes_dedupes_and_skips_invalid() {
    let tags = parse_show_tags(" Support, ops support\n#bad,,");
    let names: Vec<&str> = tags.iter().map(|t| &**t).collect();
    assert_eq!(names, ["support", "ops"]);
}

/// The wheel scrolls the list past a selection near its top without moving
/// the selection, and moving the selection hands scrolling back to it.
#[test]
fn wheel_scrolls_the_list_apart_from_the_selection() {
    let fixtures = fixture::repos();
    let repos: Vec<Repo> = fixtures
        .iter()
        .enumerate()
        .map(|(i, r)| fake_repo(i as i64 + 1, &r.name, &r.path))
        .collect();
    let (repo_refs, workspaces) = build_inputs(&fixtures, &repos);
    let first_id = workspaces[0].workspace_id;
    let last_id = workspaces.last().unwrap().workspace_id;
    let activity: Vec<u32> = (0..24).collect();
    let inputs = DashboardInputs {
        repos: repo_refs,
        workspaces,
        activity: &activity,
        column_widths: row::ColumnWidths::default(),
        nerd_fonts: false,
        fleet: crate::ui::bar::fleet::empty(),
        panel: None,
        hidden_repos: 0,
        elsewhere: Vec::new(),
        sync_notice: None,
    };
    let mut state = DashboardState {
        selection: Some(SelectionTarget::Workspace(first_id)),
        ..Default::default()
    };
    let theme = Theme::wsx();
    let specs = crate::config::theme_file::bundled_default(&theme);
    let mut term = Terminal::new(TestBackend::new(160, 12)).unwrap();
    let mut draw = |state: &mut DashboardState| {
        term.draw(|f| {
            render_without_footer(f, f.area(), &inputs, state, 0, &theme, &specs);
        })
        .unwrap();
    };
    draw(&mut state);
    assert_eq!(state.list_state.offset(), 0);

    // Far past the end: clamped so the last item sits on the bottom row.
    state.scroll_list(1000);
    draw(&mut state);
    let max = state.list_state.offset();
    assert!(max > 0, "the list scrolls on a short terminal");
    assert_eq!(state.list_scroll, Some(max), "the clamp is kept");
    assert_eq!(
        state.selection,
        Some(SelectionTarget::Workspace(first_id)),
        "scrolling leaves the selection alone"
    );

    state.scroll_list(-1);
    draw(&mut state);
    assert_eq!(state.list_state.offset(), max - 1, "scrolls back up");

    // A new selection ends the free scroll; the list follows it.
    state.selection = Some(SelectionTarget::Workspace(last_id));
    state.scroll_list(-1000);
    state.selection = Some(SelectionTarget::Workspace(first_id));
    draw(&mut state);
    assert_eq!(state.list_scroll, None);
    let sel = state.list_state.selected().unwrap();
    assert_eq!(
        state.list_state.offset(),
        sel,
        "scrolling up to the selection puts it on the top row"
    );
}

#[test]
fn max_list_offset_stops_at_the_last_item() {
    assert_eq!(max_list_offset(&[1, 1, 1], 5), 0, "everything fits");
    assert_eq!(
        max_list_offset(&[2, 1, 1, 1], 3),
        1,
        "last items fill the area"
    );
    assert_eq!(max_list_offset(&[1, 1, 4], 3), 2, "an oversized last item");
    assert_eq!(max_list_offset(&[], 3), 0);
}

/// A selection made after a wheel scroll but before the next frame is not
/// swallowed by the next wheel tick: the list still follows it.
#[test]
fn wheel_after_an_unrendered_selection_change_follows_the_selection() {
    let mut state = DashboardState {
        selection: Some(SelectionTarget::Workspace(WorkspaceId(1))),
        ..Default::default()
    };
    state.scroll_list(3);
    state.selection = Some(SelectionTarget::Workspace(WorkspaceId(2)));
    state.scroll_list(3);
    assert_eq!(state.list_scroll, None);
}

// ---- synced workspaces ----

fn elsewhere(repo: i64, slug: &str) -> synced::ElsewhereItem {
    synced::ElsewhereItem {
        repo: RepoId(repo),
        uuid: format!("uuid-{slug}"),
        slug: slug.into(),
        badge: synced::SyncBadge::On(Some("laptop".into())),
        ago_secs: Some(240),
    }
}

fn draw(inputs: &DashboardInputs<'_>, state: &mut DashboardState, w: u16, h: u16) -> Vec<String> {
    let theme = Theme::wsx();
    let specs = crate::config::theme_file::bundled_default(&theme);
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| render(f, f.area(), inputs, state, 0, &theme, &specs))
        .unwrap();
    let buf = term.backend().buffer().clone();
    (0..h)
        .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}

/// In each view the cursor lands on the row that is drawn as selected, also
/// on what comes after the workspaces without a copy here.
#[test]
fn rows_for_other_machines_are_drawn_where_the_cursor_finds_them() {
    let mut inputs = fixture_dashboard_inputs();
    inputs.elsewhere = vec![elsewhere(1, "far-one"), elsewhere(2, "far-two")];
    for (group, focused) in [
        (GroupMode::Repo, None),
        (GroupMode::Attention, None),
        (GroupMode::Repo, Some(RepoId(1))),
    ] {
        let mut state = DashboardState {
            group_mode: group,
            focused_repo: focused,
            ..Default::default()
        };
        let targets = visible_targets(&inputs, &state);
        let far: Vec<&SelectionTarget> = targets
            .iter()
            .filter(|t| matches!(t, SelectionTarget::Elsewhere { .. }))
            .collect();
        assert_eq!(far.len(), if focused.is_some() { 1 } else { 2 });
        for (target, slug) in far.into_iter().zip(["far-one", "far-two"]) {
            state.selection = Some(target.clone());
            let lines = draw(&inputs, &mut state, 160, 60);
            let line = lines.iter().find(|l| l.contains(slug)).unwrap();
            assert!(line.contains("on laptop"), "{line}");
            assert!(line.contains("synced 4m ago"), "{line}");
            assert!(line.contains('▍'), "selected in {group:?}: {line}");
            assert_eq!(lines.iter().filter(|l| l.contains('▍')).count(), 1);
        }
        // The highlight of a row that comes later.
        let after = targets
            .iter()
            .skip_while(|t| !matches!(t, SelectionTarget::Elsewhere { .. }))
            .find_map(|t| match t {
                SelectionTarget::Workspace(id) => Some(*id),
                _ => None,
            });
        if let Some(id) = after {
            state.selection = Some(SelectionTarget::Workspace(id));
            let branch = &inputs.workspaces.iter().find(|w| w.workspace_id == id);
            let branch = &branch.unwrap().row.branch;
            let lines = draw(&inputs, &mut state, 160, 60);
            let lit = highlighted(&inputs, &mut state);
            assert_eq!(lit.len(), 1, "{lit:?}");
            assert!(lines[lit[0]].contains(branch.as_str()), "{}", lines[lit[0]]);
        }
    }
}

/// The lines the list highlights as selected.
fn highlighted(inputs: &DashboardInputs<'_>, state: &mut DashboardState) -> Vec<usize> {
    let theme = Theme::wsx();
    let specs = crate::config::theme_file::bundled_default(&theme);
    let mut term = Terminal::new(TestBackend::new(160, 60)).unwrap();
    term.draw(|f| {
        render(f, f.area(), inputs, state, 0, &theme, &specs);
    })
    .unwrap();
    let bg = theme.selected_bg_style().bg;
    let buf = term.backend().buffer();
    (0..60)
        .filter(|&y| Some(buf[(100, y)].bg) == bg)
        .map(usize::from)
        .collect()
}

#[test]
fn filters_apply_to_workspaces_on_other_machines() {
    let mut inputs = fixture_dashboard_inputs();
    inputs.elsewhere = vec![elsewhere(1, "far-one"), elsewhere(2, "far-two")];
    let count = |state: &DashboardState| {
        let targets = visible_targets(&inputs, state).into_iter();
        targets
            .filter(|t| matches!(t, SelectionTarget::Elsewhere { .. }))
            .count()
    };
    let mut state = DashboardState {
        group_mode: GroupMode::Attention,
        ..Default::default()
    };
    for (needle, n) in [("TWO", 1), ("laptop", 2), ("nothing", 0)] {
        state.filter = Some(needle.into());
        assert_eq!(count(&state), n, "{needle}");
    }
    state.filter = None;
    state.status_filter = Some(Status::Idle);
    assert_eq!(count(&state), 0, "they have no status");
}

#[test]
fn a_repo_with_nothing_but_workspaces_elsewhere_opens() {
    let repos: &'static [Repo] = Box::leak(Box::new([fake_repo(1, "lonely", "/x")]));
    let mut inputs = fixture_dashboard_inputs();
    inputs.repos = repos.iter().collect();
    inputs.workspaces.clear();
    inputs.elsewhere = vec![elsewhere(1, "far-one")];
    let mut state = DashboardState::default();
    let lines = draw(&inputs, &mut state, 80, 20);
    let line = lines.iter().find(|l| l.contains("far-one")).unwrap();
    assert!(line.contains("on laptop"), "at 80 columns: {line:?}");
}

#[test]
fn badges_are_on_the_row_at_any_width() {
    use synced::SyncBadge::*;
    let theme = Theme::wsx();
    for (badge, wide) in [
        (Synced, "synced"),
        (Pending(Some("4m".into())), "sync pending 4m"),
        (On(Some("laptop".into())), "on laptop"),
        (Diverged, "diverged"),
    ] {
        let mut r = base_row();
        r.sync = Some(badge);
        for width in [160, 80] {
            let line = row::render(&r, row::ColumnWidths::default(), 0, &theme, width);
            let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            let shown: String = wide
                .chars()
                .take(if width == 80 { 8 } else { 99 })
                .collect();
            assert!(text.contains(&shown), "{width}: {text}");
            assert!(
                crate::ui::text::display_width(&text) <= width,
                "{width}: {text}"
            );
        }
    }
}

#[test]
fn a_synced_row_has_an_icon_left_of_its_branch() {
    use synced::SyncBadge::*;
    let theme = Theme::wsx();
    let draw = |r: &row::RowInputs, widths| {
        let line = row::render(r, widths, 0, &theme, 160);
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        let icon = line.spans.iter().find(|s| s.content == "⇄ ");
        (text, icon.map(|s| s.style))
    };
    let widths = row::ColumnWidths::default();
    let mut r = base_row();
    let (plain, icon) = draw(&r, widths);
    assert_eq!(icon, None, "{plain}");

    r.shared = true;
    for (badge, style) in [
        (Synced, theme.status_style(status::Status::Complete)),
        (Pending(None), theme.warn_style()),
        (On(None), theme.header_style()),
        (Diverged, theme.err_style()),
    ] {
        r.sync = Some(badge);
        let (text, icon) = draw(&r, widths);
        assert!(text.contains("◇ ⇄ ⎇ "), "{text}");
        assert_eq!(icon, Some(style), "{text}");
        assert_eq!(
            crate::ui::text::display_width(&text),
            crate::ui::text::display_width(&plain)
        );
    }

    // It gives way where the other badges fill the branch column.
    r.badge = Some(row::LifecycleBadge::SetupFailed);
    r.undelivered_mail = true;
    let narrow = row::ColumnWidths::clamped(row::MIN_BRANCH_WIDTH, row::DEFAULT_PR_WIDTH);
    let (text, icon) = draw(&r, narrow);
    assert_eq!(icon, None, "{text}");
}

/// A long name is cut to the room there is, and the age stays.
#[test]
fn a_long_machine_name_keeps_most_of_its_badge() {
    let mut r = base_row();
    r.ago_secs = Some(240);
    r.sync = Some(synced::SyncBadge::On(Some(
        "sjc22-be108-d5e8f-example".into(),
    )));
    let line = row::render(&r, row::ColumnWidths::default(), 0, &Theme::wsx(), 120);
    let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    assert!(text.contains("on sjc22-be108-"), "{text}");
    assert!(text.contains("4m"), "{text}");
    assert!(crate::ui::text::display_width(&text) <= 120, "{text}");
}

#[test]
fn a_host_that_could_not_be_listed_is_named() {
    let mut inputs = fixture_dashboard_inputs();
    let fail = |n: &str| (n.to_string(), format!("host {n} (u@{n}): no route\nmore"));
    inputs.sync_notice = synced::unreachable_text(&[fail("mini")]);
    let mut state = DashboardState::default();
    let lines = draw(&inputs, &mut state, 80, 24);
    let shown = lines
        .iter()
        .any(|l| l.contains("host mini (u@mini): no route"));
    assert!(shown, "{lines:#?}");
    assert_eq!(
        synced::unreachable_text(&[fail("mini"), fail("studio")]).unwrap(),
        "synced workspaces: no answer from mini, studio"
    );
    assert_eq!(synced::unreachable_text(&[]), None);
}
