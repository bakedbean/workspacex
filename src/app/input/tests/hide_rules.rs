//! Hidden-group expand/collapse, selection fallback, and the `F` picker.

use super::common::*;
use super::*;
use crate::data::hide_rules::{HideRule, HideRules, PrCriterion};
use crate::git::forge::BranchLifecycle;
use crossterm::event::KeyModifiers;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

const MERGED: HideRule = HideRule::Pr(PrCriterion::Merged);

/// One repo hiding merged PRs; `first` is merged, `second` open.
fn app_with_merged_hidden() -> (
    App,
    crate::data::store::RepoId,
    Vec<crate::data::store::WorkspaceId>,
) {
    let mut app = test_app_with_two_ready_workspaces();
    app.refresh().unwrap();
    let repo = app.repos[0].id;
    app.store
        .set_repo_hide_rules(repo, &HideRules::parse(Some("pr:merged")))
        .unwrap();
    app.refresh().unwrap();
    let ids: Vec<_> = app.workspaces.iter().map(|(_, w)| w.id).collect();
    app.pr_lifecycle.insert(ids[0], BranchLifecycle::PrMerged);
    app.pr_lifecycle.insert(ids[1], BranchLifecycle::PrOpen);
    (app, repo, ids)
}

fn draw(app: &mut App) {
    let mut term = Terminal::new(TestBackend::new(160, 40)).unwrap();
    term.draw(|f| crate::app::render::draw_for_test(f, app))
        .unwrap();
}

fn select(app: &mut App, t: SelectionTarget) {
    let idx = app
        .selectable
        .iter()
        .position(|x| *x == t)
        .expect("target visible");
    app.select_index(idx);
}

#[tokio::test]
async fn enter_expands_and_h_collapses_a_hidden_group() {
    let (mut app, repo, ids) = app_with_merged_hidden();
    draw(&mut app);
    let group = SelectionTarget::HiddenGroup { repo, rule: MERGED };
    select(&mut app, group.clone());
    press_key(&mut app, KeyCode::Enter).await;
    assert!(app.dashboard.expanded_hidden.contains(&(repo, MERGED)));
    draw(&mut app);
    assert!(app.selectable.contains(&SelectionTarget::Workspace(ids[0])));

    select(&mut app, SelectionTarget::Workspace(ids[0]));
    press(&mut app, 'h', KeyModifiers::NONE).await;
    assert!(!app.dashboard.expanded_hidden.contains(&(repo, MERGED)));
    assert_eq!(
        app.selected_target(),
        Some(group),
        "h lands on the group row"
    );
}

#[tokio::test]
async fn h_on_collapsed_group_row_folds_the_repo() {
    let (mut app, repo, _) = app_with_merged_hidden();
    draw(&mut app);
    select(
        &mut app,
        SelectionTarget::HiddenGroup { repo, rule: MERGED },
    );
    press(&mut app, 'h', KeyModifiers::NONE).await;
    assert_eq!(app.dashboard.folded.get(&(repo.0 as u64)), Some(&true));
}

#[tokio::test]
async fn l_expands_a_hidden_group() {
    let (mut app, repo, _) = app_with_merged_hidden();
    draw(&mut app);
    select(
        &mut app,
        SelectionTarget::HiddenGroup { repo, rule: MERGED },
    );
    press(&mut app, 'l', KeyModifiers::NONE).await;
    assert!(app.dashboard.expanded_hidden.contains(&(repo, MERGED)));
}

#[tokio::test]
async fn selected_workspace_falls_back_to_its_group_row_when_hidden() {
    let (mut app, repo, ids) = app_with_merged_hidden();
    app.pr_lifecycle.insert(ids[0], BranchLifecycle::PrOpen);
    draw(&mut app);
    select(&mut app, SelectionTarget::Workspace(ids[0]));
    app.pr_lifecycle.insert(ids[0], BranchLifecycle::PrMerged); // PR merges
    draw(&mut app);
    assert_eq!(
        app.selected_target(),
        Some(SelectionTarget::HiddenGroup { repo, rule: MERGED })
    );
}

#[tokio::test]
async fn select_by_name_reveals_hidden_group() {
    let (mut app, repo, ids) = app_with_merged_hidden();
    draw(&mut app);
    assert!(app.select_workspace_by_name("repo", "first"));
    assert!(app.dashboard.expanded_hidden.contains(&(repo, MERGED)));
    draw(&mut app);
    assert_eq!(
        app.selected_target(),
        Some(SelectionTarget::Workspace(ids[0]))
    );
    assert!(app.selectable.contains(&SelectionTarget::Workspace(ids[0])));
}

#[tokio::test]
async fn select_by_name_refuses_hidden_workspace_the_filter_excludes() {
    let (mut app, _, ids) = app_with_merged_hidden();
    app.dashboard.filter = Some("second".into());
    draw(&mut app);
    assert!(!app.select_workspace_by_name("repo", "first"));
    draw(&mut app);
    assert_ne!(
        app.selected_target(),
        Some(SelectionTarget::Workspace(ids[0]))
    );
}

async fn open_picker(app: &mut App) {
    draw(app);
    let repo = app.repos[0].id;
    select(app, SelectionTarget::Repo(repo));
    press(app, 'F', KeyModifiers::NONE).await;
}

fn count_of(rows: &[(HideRule, usize)], rule: &HideRule) -> usize {
    rows.iter()
        .find(|(r, _)| r == rule)
        .map(|(_, n)| *n)
        .expect("row present")
}

#[tokio::test]
async fn f_opens_picker_for_selected_repo_with_counts() {
    let (mut app, repo, _) = app_with_merged_hidden();
    open_picker(&mut app).await;
    let Some(crate::ui::modal::Modal::HideRules {
        repo_id,
        rows,
        rules,
        ..
    }) = &app.modal
    else {
        panic!("expected HideRules modal, got {:?}", app.modal);
    };
    assert_eq!(*repo_id, repo);
    assert_eq!(count_of(rows, &MERGED), 1, "one merged workspace");
    assert!(rules.contains(&MERGED));
}

#[tokio::test]
async fn space_toggles_and_persists() {
    let (mut app, repo, _) = app_with_merged_hidden();
    open_picker(&mut app).await;
    let shared = shared_app();
    crate::app::input::modal::handle_key_modal(&mut app, &shared, key(KeyCode::Char(' ')))
        .await
        .unwrap();
    let stored = app
        .store
        .repos()
        .unwrap()
        .into_iter()
        .find(|r| r.id == repo)
        .unwrap();
    assert!(
        !stored.hide_rules.contains(&MERGED),
        "space on row 0 toggles merged off"
    );
    assert!(
        matches!(app.modal, Some(crate::ui::modal::Modal::HideRules { .. })),
        "picker stays open"
    );
}

#[tokio::test]
async fn toggling_rule_off_forgets_expansion() {
    let (mut app, repo, _) = app_with_merged_hidden();
    app.dashboard.expanded_hidden.insert((repo, MERGED));
    open_picker(&mut app).await;
    let shared = shared_app();
    crate::app::input::modal::handle_key_modal(&mut app, &shared, key(KeyCode::Char(' ')))
        .await
        .unwrap();
    assert!(!app.dashboard.expanded_hidden.contains(&(repo, MERGED)));
}

#[tokio::test]
async fn esc_closes_picker() {
    let (mut app, _, _) = app_with_merged_hidden();
    open_picker(&mut app).await;
    let shared = shared_app();
    crate::app::input::modal::handle_key_modal(&mut app, &shared, key(KeyCode::Esc))
        .await
        .unwrap();
    assert!(app.modal.is_none());
}

const NO_PR: HideRule = HideRule::Pr(PrCriterion::NoPr);

/// One repo hiding no-PR workspaces; both start with no PR and no activity,
/// created long enough ago that creation no longer counts as recent.
fn app_with_no_pr_hidden() -> (
    App,
    crate::data::store::RepoId,
    Vec<crate::data::store::WorkspaceId>,
) {
    let mut app = test_app_with_two_ready_workspaces();
    app.refresh().unwrap();
    let repo = app.repos[0].id;
    app.store
        .set_repo_hide_rules(repo, &HideRules::parse(Some("pr:none")))
        .unwrap();
    app.refresh().unwrap();
    let stale_ms = (crate::data::hide_rules::NO_PR_RECENT_DAYS as i64 + 1) * 86_400_000;
    for (_, w) in &mut app.workspaces {
        w.created_at = crate::util::time::now_ms() - stale_ms;
    }
    let ids: Vec<_> = app.workspaces.iter().map(|(_, w)| w.id).collect();
    for id in &ids {
        app.pr_lifecycle.insert(*id, BranchLifecycle::NoPr);
    }
    (app, repo, ids)
}

fn report_working(app: &mut App, ws: crate::data::store::WorkspaceId) {
    app.pushed_status.insert(
        ws,
        crate::data::store::ReportedStatus {
            state: crate::data::store::ReportedState::Working,
            message: None,
            source: "test".into(),
            reported_at: crate::util::time::now_ms(),
        },
    );
}

#[tokio::test]
async fn no_pr_workspace_with_uncommitted_changes_stays_visible() {
    let (mut app, repo, ids) = app_with_no_pr_hidden();
    app.workspace_status.insert(
        ids[0],
        crate::git::WorkspaceStatus {
            modified: 1,
            ..Default::default()
        },
    );
    draw(&mut app);
    assert!(app.selectable.contains(&SelectionTarget::Workspace(ids[0])));
    assert_eq!(app.hidden_group_of(ids[1]), Some((repo, NO_PR)));
}

#[tokio::test]
async fn newly_created_no_pr_workspace_stays_visible() {
    let (mut app, repo, ids) = app_with_no_pr_hidden();
    let now = crate::util::time::now_ms();
    for (_, w) in &mut app.workspaces {
        if w.id == ids[0] {
            w.created_at = now;
        }
    }
    draw(&mut app);
    assert!(app.selectable.contains(&SelectionTarget::Workspace(ids[0])));
    assert_eq!(app.hidden_group_of(ids[1]), Some((repo, NO_PR)));
}

#[tokio::test]
async fn no_pr_workspace_with_commits_ahead_of_base_stays_visible() {
    let (mut app, _, ids) = app_with_no_pr_hidden();
    // Pushed and clean: nothing ahead of upstream, no line diff.
    app.workspace_status.insert(ids[0], Default::default());
    app.workspace_ahead_of_base.insert(ids[0], 1);
    draw(&mut app);
    assert!(app.selectable.contains(&SelectionTarget::Workspace(ids[0])));
}

#[tokio::test]
async fn picker_counts_only_hideable_no_pr_workspaces() {
    let (mut app, _, ids) = app_with_no_pr_hidden();
    report_working(&mut app, ids[0]);
    open_picker(&mut app).await;
    let Some(crate::ui::modal::Modal::HideRules { rows, .. }) = &app.modal else {
        panic!("expected HideRules modal, got {:?}", app.modal);
    };
    assert_eq!(count_of(rows, &NO_PR), 1, "the working one isn't counted");
}

#[tokio::test]
async fn selection_follows_a_workspace_that_leaves_the_hidden_group() {
    let (mut app, repo, ids) = app_with_no_pr_hidden();
    app.dashboard.expanded_hidden.insert((repo, NO_PR));
    draw(&mut app);
    select(&mut app, SelectionTarget::Workspace(ids[0]));
    report_working(&mut app, ids[0]); // agent starts working
    draw(&mut app);
    assert_eq!(app.hidden_group_of(ids[0]), None);
    assert_eq!(
        app.selected_target(),
        Some(SelectionTarget::Workspace(ids[0]))
    );
    assert_eq!(
        app.selectable[app.dashboard.selected],
        SelectionTarget::Workspace(ids[0])
    );
}

#[tokio::test]
async fn tagged_workspace_hides_under_tag_rule() {
    let mut app = test_app_with_two_ready_workspaces();
    app.refresh().unwrap();
    let repo = app.repos[0].id;
    let ids: Vec<_> = app.workspaces.iter().map(|(_, w)| w.id).collect();
    app.store.add_workspace_tag(ids[0], "parked").unwrap();
    app.store
        .set_repo_hide_rules(repo, &HideRules::parse(Some("tag:parked")))
        .unwrap();
    app.refresh().unwrap();
    draw(&mut app);
    assert!(!app.selectable.contains(&SelectionTarget::Workspace(ids[0])));
    assert_eq!(
        app.hidden_group_of(ids[0]),
        Some((repo, HideRule::tag("parked")))
    );
    assert!(app.selectable.contains(&SelectionTarget::Workspace(ids[1])));
}

#[test]
fn top_bar_follows_hide_rules_except_shown_tags() {
    let mut app = test_app_with_two_ready_workspaces();
    app.refresh().unwrap();
    let repo = app.repos[0].id;
    let ids: Vec<_> = app.workspaces.iter().map(|(_, w)| w.id).collect();
    app.store.add_workspace_tag(ids[0], "support").unwrap();
    app.store
        .set_repo_hide_rules(repo, &HideRules::parse(Some("tag:support,pr:merged")))
        .unwrap();
    app.refresh().unwrap();
    assert!(app.hidden_from_top_bar(ids[0]));
    assert!(!app.hidden_from_top_bar(ids[1]));

    app.store
        .set_setting(crate::ui::dashboard::TOP_BAR_SHOW_TAGS_SETTING, "Support")
        .unwrap();
    app.dashboard.load_ordering_prefs(&app.store);
    assert!(
        !app.hidden_from_top_bar(ids[0]),
        "shown tag wins over tag rule"
    );
    app.pr_lifecycle.insert(ids[0], BranchLifecycle::PrMerged);
    assert!(app.hidden_from_top_bar(ids[0]), "PR rules still apply");
}

fn picker_rows(app: &App) -> Vec<(HideRule, usize)> {
    let Some(crate::ui::modal::Modal::HideRules { rows, .. }) = &app.modal else {
        panic!("expected HideRules modal, got {:?}", app.modal);
    };
    rows.clone()
}

#[tokio::test]
async fn picker_lists_global_tags_first_with_per_repo_counts() {
    let (mut app, _, ids) = app_with_merged_hidden();
    app.store.add_workspace_tag(ids[0], "parked").unwrap();
    // A tag used only in another repo is still offered.
    let other = app
        .store
        .add_repo(std::path::Path::new("/tmp/o"), "other", "")
        .unwrap();
    let ow = app
        .store
        .insert_workspace(&crate::data::store::NewWorkspace {
            repo_id: other,
            name: "o",
            branch: "o",
            worktree_path: std::path::Path::new("/tmp/wsx-o"),
            yolo: false,
            agent: crate::pty::session::AgentKind::Claude,
            shared: false,
        })
        .unwrap();
    app.store.add_workspace_tag(ow, "ui").unwrap();
    app.refresh().unwrap();
    open_picker(&mut app).await;
    let rows = picker_rows(&app);
    assert_eq!(rows[0], (HideRule::tag("parked"), 1));
    assert_eq!(
        rows[1],
        (HideRule::tag("ui"), 0),
        "counts are this repo only"
    );
    assert_eq!(rows[2].0, MERGED);
}

#[tokio::test]
async fn stale_tag_rule_is_listed_with_zero_count() {
    let (mut app, repo, _) = app_with_merged_hidden();
    app.store
        .set_repo_hide_rules(repo, &HideRules::parse(Some("tag:gone,pr:merged")))
        .unwrap();
    app.refresh().unwrap();
    open_picker(&mut app).await;
    assert_eq!(picker_rows(&app)[0], (HideRule::tag("gone"), 0));
}

#[tokio::test]
async fn space_on_tag_row_toggles_tag_rule() {
    let (mut app, repo, ids) = app_with_merged_hidden();
    app.store.add_workspace_tag(ids[1], "parked").unwrap();
    app.refresh().unwrap();
    open_picker(&mut app).await;
    let shared = shared_app();
    crate::app::input::modal::handle_key_modal(&mut app, &shared, key(KeyCode::Char(' ')))
        .await
        .unwrap();
    let stored = app
        .store
        .repos()
        .unwrap()
        .into_iter()
        .find(|r| r.id == repo)
        .unwrap();
    assert!(stored.hide_rules.contains(&HideRule::tag("parked")));
}

#[tokio::test]
async fn picker_cursor_reaches_the_last_pr_row_past_tag_rows() {
    let (mut app, _, ids) = app_with_merged_hidden();
    app.store.add_workspace_tag(ids[1], "parked").unwrap();
    app.refresh().unwrap();
    open_picker(&mut app).await;
    let shared = shared_app();
    for _ in 0..20 {
        crate::app::input::modal::handle_key_modal(&mut app, &shared, key(KeyCode::Down))
            .await
            .unwrap();
    }
    let Some(crate::ui::modal::Modal::HideRules { selected, rows, .. }) = &app.modal else {
        panic!();
    };
    assert_eq!(*selected, rows.len() - 1);
    assert_eq!(rows.len(), 7, "one tag row plus six PR rows");
}

#[tokio::test]
async fn drawer_keys_replace_each_other_and_toggle_their_own_card() {
    use crate::ui::modal::Modal;
    let (mut app, _, ids) = app_with_merged_hidden();
    draw(&mut app);
    select(&mut app, SelectionTarget::Workspace(ids[1]));
    let shared = shared_app();
    let modal_key = async |app: &mut App, c: char| {
        crate::app::input::modal::handle_key_modal(app, &shared, key(KeyCode::Char(c)))
            .await
            .unwrap();
    };
    press(&mut app, 'F', KeyModifiers::NONE).await;
    assert!(matches!(app.modal, Some(Modal::HideRules { .. })));
    modal_key(&mut app, '?').await;
    assert!(matches!(app.modal, Some(Modal::WorkspaceActions)));
    modal_key(&mut app, 'F').await;
    assert!(matches!(app.modal, Some(Modal::HideRules { .. })));
    modal_key(&mut app, 's').await;
    assert!(matches!(app.modal, Some(Modal::RepoSettings { .. })));
    modal_key(&mut app, 's').await;
    assert!(app.modal.is_none(), "a card's own key closes it");
}

#[tokio::test]
async fn drawer_key_that_opens_nothing_keeps_the_open_card() {
    let (mut app, _, _) = app_with_merged_hidden();
    open_picker(&mut app).await;
    let shared = shared_app();
    // `?` needs a workspace row; on the repo header it opens nothing.
    crate::app::input::modal::handle_key_modal(&mut app, &shared, key(KeyCode::Char('?')))
        .await
        .unwrap();
    assert!(matches!(
        app.modal,
        Some(crate::ui::modal::Modal::HideRules { .. })
    ));
}

#[tokio::test]
async fn own_drawer_key_closes_after_selection_moves_off_its_target() {
    use crate::ui::modal::Modal;
    let (mut app, repo, ids) = app_with_merged_hidden();
    draw(&mut app);
    select(&mut app, SelectionTarget::Workspace(ids[1]));
    press(&mut app, '?', KeyModifiers::NONE).await;
    assert!(matches!(app.modal, Some(Modal::WorkspaceActions)));
    // The card lets the selection move underneath; `?` would not open on a
    // repo header, but it must still close the card it opened.
    select(&mut app, SelectionTarget::Repo(repo));
    let shared = shared_app();
    crate::app::input::modal::handle_key_modal(&mut app, &shared, key(KeyCode::Char('?')))
        .await
        .unwrap();
    assert!(app.modal.is_none());
}

/// The updates panel's group row folds the dashboard's own state: Enter
/// opens it (its rows join the panel), `h` on a member closes it and lands
/// the cursor back on the group.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn updates_panel_expands_and_collapses_a_hidden_group() {
    use crate::ui::modal::{Modal, PanelRow};
    let (mut app, repo, ids) = app_with_merged_hidden();
    let shared = Arc::new(Mutex::new(
        App::new(
            crate::data::store::Store::open_in_memory().unwrap(),
            std::path::PathBuf::from("/tmp/wsx-test"),
        )
        .unwrap(),
    ));
    let group = PanelRow::HiddenGroup { repo, rule: MERGED };
    let order = super::super::dashboard::panel_order(&app, None);
    assert_eq!(order, vec![PanelRow::Workspace(ids[1]), group.clone()]);
    app.modal = Some(Modal::UpdatesPanel {
        selected: 1,
        filter: None,
    });
    let key = |code| crossterm::event::KeyEvent::new(code, KeyModifiers::NONE);

    handle_key_modal(&mut app, &shared, key(KeyCode::Enter))
        .await
        .unwrap();
    assert!(app.dashboard.expanded_hidden.contains(&(repo, MERGED)));
    assert_eq!(
        super::super::dashboard::panel_order(&app, None),
        vec![
            PanelRow::Workspace(ids[1]),
            group.clone(),
            PanelRow::Workspace(ids[0])
        ]
    );
    assert!(matches!(
        app.modal,
        Some(Modal::UpdatesPanel { selected: 1, .. })
    ));

    app.modal = Some(Modal::UpdatesPanel {
        selected: 2,
        filter: None,
    });
    handle_key_modal(&mut app, &shared, key(KeyCode::Char('h')))
        .await
        .unwrap();
    assert!(!app.dashboard.expanded_hidden.contains(&(repo, MERGED)));
    assert!(
        matches!(app.modal, Some(Modal::UpdatesPanel { selected: 1, .. })),
        "h lands on the group row"
    );
}

/// `v`/`s` need a workspace: on a group row they leave the panel and its
/// cursor alone; `Enter` on an expanded group folds it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn updates_panel_group_row_ignores_splits_and_enter_toggles() {
    use crate::ui::modal::Modal;
    let (mut app, repo, _) = app_with_merged_hidden();
    let shared = Arc::new(Mutex::new(
        App::new(
            crate::data::store::Store::open_in_memory().unwrap(),
            std::path::PathBuf::from("/tmp/wsx-test"),
        )
        .unwrap(),
    ));
    let key = |code| crossterm::event::KeyEvent::new(code, KeyModifiers::NONE);
    for ch in ['v', 's'] {
        app.modal = Some(Modal::UpdatesPanel {
            selected: 1,
            filter: None,
        });
        handle_key_modal(&mut app, &shared, key(KeyCode::Char(ch)))
            .await
            .unwrap();
        assert!(
            matches!(app.modal, Some(Modal::UpdatesPanel { selected: 1, .. })),
            "{ch} keeps the panel open on the group row"
        );
    }
    app.dashboard.expanded_hidden.insert((repo, MERGED));
    handle_key_modal(&mut app, &shared, key(KeyCode::Enter))
        .await
        .unwrap();
    assert!(!app.dashboard.expanded_hidden.contains(&(repo, MERGED)));
    assert!(matches!(
        app.modal,
        Some(Modal::UpdatesPanel { selected: 1, .. })
    ));
}

/// `ids[0]` carries `parked` and `spike`, hidden by `tag:parked`; `ids[1]` is visible.
fn app_with_tag_hidden() -> (
    App,
    crate::data::store::RepoId,
    Vec<crate::data::store::WorkspaceId>,
) {
    let mut app = test_app_with_two_ready_workspaces();
    app.refresh().unwrap();
    let repo = app.repos[0].id;
    let ids: Vec<_> = app.workspaces.iter().map(|(_, w)| w.id).collect();
    app.store.add_workspace_tag(ids[0], "parked").unwrap();
    app.store.add_workspace_tag(ids[0], "spike").unwrap();
    app.store
        .set_repo_hide_rules(repo, &HideRules::parse(Some("tag:parked")))
        .unwrap();
    app.refresh().unwrap();
    (app, repo, ids)
}

fn new_workspace_tags(app: &App) -> &str {
    match &app.modal {
        Some(Modal::NewWorkspace { tags_buffer, .. }) => tags_buffer,
        other => panic!("expected new-workspace modal, got {other:?}"),
    }
}

#[tokio::test]
async fn new_workspace_on_tag_group_row_inherits_the_tag() {
    for key in ['n', 'N', 'S'] {
        let (mut app, repo, _) = app_with_tag_hidden();
        draw(&mut app);
        select(
            &mut app,
            SelectionTarget::HiddenGroup {
                repo,
                rule: HideRule::tag("parked"),
            },
        );
        press(&mut app, key, KeyModifiers::NONE).await;
        assert_eq!(new_workspace_tags(&app), "parked", "key {key}");
        let Some(Modal::NewWorkspace {
            yolo,
            shared,
            tags_focused,
            ..
        }) = app.modal
        else {
            unreachable!()
        };
        assert_eq!((yolo, shared), (key == 'N', key == 'S'), "key {key}");
        assert!(!tags_focused, "typing still goes to the name");
    }
}

#[tokio::test]
async fn new_workspace_on_tag_group_member_inherits_only_the_group_tag() {
    let (mut app, repo, ids) = app_with_tag_hidden();
    app.dashboard
        .expanded_hidden
        .insert((repo, HideRule::tag("parked")));
    draw(&mut app);
    select(&mut app, SelectionTarget::Workspace(ids[0]));
    press(&mut app, 'n', KeyModifiers::NONE).await;
    assert_eq!(new_workspace_tags(&app), "parked");
}

#[tokio::test]
async fn new_workspace_outside_a_tag_group_starts_untagged() {
    let (mut app, repo, ids) = app_with_tag_hidden();
    draw(&mut app);
    select(&mut app, SelectionTarget::Workspace(ids[1]));
    press(&mut app, 'n', KeyModifiers::NONE).await;
    assert_eq!(new_workspace_tags(&app), "", "visible workspace");

    app.modal = None;
    select(&mut app, SelectionTarget::Repo(repo));
    press(&mut app, 'n', KeyModifiers::NONE).await;
    assert_eq!(new_workspace_tags(&app), "", "repo header");
}

#[tokio::test]
async fn new_workspace_in_a_pr_group_starts_untagged() {
    let (mut app, repo, ids) = app_with_merged_hidden();
    app.store.add_workspace_tag(ids[0], "spike").unwrap();
    app.refresh().unwrap();
    app.pr_lifecycle.insert(ids[0], BranchLifecycle::PrMerged);
    app.dashboard.expanded_hidden.insert((repo, MERGED));
    draw(&mut app);
    select(
        &mut app,
        SelectionTarget::HiddenGroup { repo, rule: MERGED },
    );
    press(&mut app, 'n', KeyModifiers::NONE).await;
    assert_eq!(new_workspace_tags(&app), "", "group row");

    app.modal = None;
    select(&mut app, SelectionTarget::Workspace(ids[0]));
    press(&mut app, 'n', KeyModifiers::NONE).await;
    assert_eq!(new_workspace_tags(&app), "", "member row");
}

#[tokio::test]
async fn new_workspace_ignores_the_group_under_a_status_filter() {
    // A status filter lists hidden rows flat, so the row isn't in a group.
    let (mut app, _, ids) = app_with_tag_hidden();
    app.dashboard.status_filter = Some(crate::ui::dashboard::status::Status::Idle);
    draw(&mut app);
    select(&mut app, SelectionTarget::Workspace(ids[0]));
    press(&mut app, 'n', KeyModifiers::NONE).await;
    assert_eq!(new_workspace_tags(&app), "");
}

#[tokio::test]
async fn the_dashboard_records_which_workspaces_it_sees_in_progress() {
    let (mut app, _, ids) = app_with_no_pr_hidden();
    report_working(&mut app, ids[0]);
    app.record_hide_in_progress();
    let recorded = app.store.workspace_hide_in_progress().unwrap();
    assert_eq!(recorded.get(&ids[0]), Some(&true));
    assert_eq!(recorded.get(&ids[1]), Some(&false));

    // A change is written on the next pass; an unchanged one isn't rewritten.
    app.workspace_ahead_of_base.insert(ids[1], 2);
    app.store
        .set_workspace_hide_in_progress(ids[0], false)
        .unwrap();
    app.record_hide_in_progress();
    let recorded = app.store.workspace_hide_in_progress().unwrap();
    assert_eq!(recorded.get(&ids[1]), Some(&true));
    assert_eq!(
        recorded.get(&ids[0]),
        Some(&false),
        "an unchanged verdict is not written again"
    );
}
