//! The detail-bar layout editor (`b` on the dashboard).

use super::common::*;
use super::*;
use crate::config::detail_bar_config::{DetailBarConfig, Rows, resolve_global_only};
use crate::data::store::Store;
use crate::ui::modal::Modal;
use crossterm::event::{KeyEvent, KeyModifiers};
use std::path::PathBuf;

fn app() -> App {
    App::new(
        Store::open_in_memory().unwrap(),
        PathBuf::from("/tmp/wsx-test"),
    )
    .unwrap()
}

async fn open(app: &mut App) {
    handle_key_dashboard(app, KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE))
        .await
        .unwrap();
}

async fn press(app: &mut App, code: KeyCode) {
    let shared = shared_app();
    handle_key_modal(app, &shared, KeyEvent::new(code, KeyModifiers::NONE))
        .await
        .unwrap();
}

async fn press_all(app: &mut App, keys: &str) {
    for c in keys.chars() {
        press(app, KeyCode::Char(c)).await;
    }
}

fn editor(app: &App) -> &crate::ui::modal::LayoutEditor {
    match &app.modal {
        Some(Modal::DetailBarLayout(ed)) => ed,
        other => panic!("editor not open: {other:?}"),
    }
}

fn stored(app: &App) -> Rows {
    resolve_global_only(&app.store).rows
}

/// A one-row layout.
fn ids(spec: &[&[&str]]) -> Rows {
    vec![row(spec)]
}

fn row(spec: &[&[&str]]) -> Vec<Vec<String>> {
    spec.iter()
        .map(|c| c.iter().map(|s| s.to_string()).collect())
        .collect()
}

#[tokio::test]
async fn b_opens_on_the_current_layout_and_closes_again() {
    let mut app = app();
    open(&mut app).await;
    assert_eq!(editor(&app).rows, DetailBarConfig::default().rows);
    assert_eq!(editor(&app).scope_label, "global");
    press(&mut app, KeyCode::Char('b')).await;
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn menu_adds_a_module_to_the_focused_container_and_saves_it() {
    let mut app = app();
    open(&mut app).await;
    // Container 2, then open the menu and walk to AGENTS (5th entry).
    press(&mut app, KeyCode::Char('l')).await;
    press(&mut app, KeyCode::Char('a')).await;
    press_all(&mut app, "jjjj").await;
    press(&mut app, KeyCode::Enter).await;
    let want = ids(&[
        &["session_summary"],
        &["recent_chat", "agents"],
        &["processes", "recent_files"],
    ]);
    assert_eq!(editor(&app).rows, want);
    assert_eq!(stored(&app), want);
    // The menu stays open so several modules can be added in a row.
    assert_eq!(editor(&app).menu, Some(4));
    // Enter again toggles it back out.
    press(&mut app, KeyCode::Enter).await;
    assert_eq!(stored(&app), DetailBarConfig::default().rows);
    press(&mut app, KeyCode::Esc).await;
    assert_eq!(editor(&app).menu, None);
}

#[tokio::test]
async fn menu_moves_a_module_placed_elsewhere() {
    let mut app = app();
    open(&mut app).await;
    press(&mut app, KeyCode::Char('l')).await;
    press(&mut app, KeyCode::Char('a')).await;
    press(&mut app, KeyCode::Enter).await; // SESSION SUMMARY, from container 1
    assert_eq!(
        stored(&app),
        ids(&[
            &[],
            &["recent_chat", "session_summary"],
            &["processes", "recent_files"]
        ])
    );
}

#[tokio::test]
async fn d_removes_the_highlighted_module() {
    let mut app = app();
    open(&mut app).await;
    press_all(&mut app, "llj").await; // container 3, recent_files
    press(&mut app, KeyCode::Char('d')).await;
    assert_eq!(
        stored(&app),
        ids(&[&["session_summary"], &["recent_chat"], &["processes"]])
    );
    assert_eq!(editor(&app).cursor, (0, 2, 0));
}

#[tokio::test]
async fn shift_keys_rearrange_modules() {
    let mut app = app();
    open(&mut app).await;
    press_all(&mut app, "llj").await; // recent_files
    press(&mut app, KeyCode::Char('K')).await; // above processes
    press(&mut app, KeyCode::Char('H')).await; // into container 2
    assert_eq!(
        stored(&app),
        ids(&[
            &["session_summary"],
            &["recent_files", "recent_chat"],
            &["processes"]
        ])
    );
    assert_eq!(editor(&app).cursor, (0, 1, 0));
}

#[tokio::test]
async fn containers_can_be_added_swapped_and_removed() {
    let mut app = app();
    open(&mut app).await;
    press(&mut app, KeyCode::Char('n')).await;
    assert_eq!(stored(&app)[0].len(), 4);
    assert_eq!(editor(&app).cursor, (0, 1, 0));
    press(&mut app, KeyCode::Char('n')).await;
    assert_eq!(
        editor(&app).notice.as_deref(),
        Some("a row holds at most 4 containers")
    );
    press(&mut app, KeyCode::Char('>')).await;
    assert_eq!(
        stored(&app),
        ids(&[
            &["session_summary"],
            &["recent_chat"],
            &[],
            &["processes", "recent_files"]
        ])
    );
    press(&mut app, KeyCode::Char('X')).await;
    assert_eq!(stored(&app), DetailBarConfig::default().rows);
}

#[tokio::test]
async fn reset_restores_the_default_layout() {
    let mut app = app();
    app.store
        .set_setting("detail_bar_config", r#"{"containers": [["agents"]]}"#)
        .unwrap();
    open(&mut app).await;
    assert_eq!(editor(&app).rows, ids(&[&["agents"]]));
    press(&mut app, KeyCode::Char('X')).await;
    assert_eq!(
        editor(&app).notice.as_deref(),
        Some("a row needs one container; D deletes the row")
    );
    press(&mut app, KeyCode::Char('r')).await;
    assert_eq!(stored(&app), DetailBarConfig::default().rows);
}

#[tokio::test]
async fn repo_with_layout_override_edits_that_override() {
    let mut app = app();
    let rid = app
        .store
        .add_repo(std::path::Path::new("/tmp/r"), "demo", "")
        .unwrap();
    app.store
        .set_repo_detail_bar_config(rid, Some(r#"{"containers": [["processes"]]}"#))
        .unwrap();
    select_new_workspace(&mut app, rid);
    open(&mut app).await;
    assert_eq!(editor(&app).scope_label, "repo demo");
    press(&mut app, KeyCode::Char('d')).await;
    let repo = app.repos.iter().find(|r| r.id == rid).unwrap();
    let cfg = crate::config::detail_bar_config::resolve(repo, &app.store);
    assert_eq!(cfg.rows, ids(&[&[]]));
    // The global layout is untouched.
    assert!(
        app.store
            .get_setting("detail_bar_config")
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn menu_toggle_clears_duplicates_of_a_module() {
    let mut app = app();
    app.store
        .set_setting(
            "detail_bar_config",
            r#"{"containers": [["agents", "agents"], ["agents"]]}"#,
        )
        .unwrap();
    open(&mut app).await;
    press(&mut app, KeyCode::Char('a')).await;
    press_all(&mut app, "jjjj").await; // AGENTS
    press(&mut app, KeyCode::Enter).await; // in container 1: toggles out
    assert_eq!(stored(&app), ids(&[&[], &[]]));
}

#[tokio::test]
async fn failed_save_shows_the_stored_layout() {
    let mut app = app();
    app.store
        .set_setting("detail_bar_config", "{broken")
        .unwrap();
    open(&mut app).await;
    press(&mut app, KeyCode::Char('d')).await;
    let ed = editor(&app);
    assert!(
        ed.notice.as_deref().unwrap().contains("could not save"),
        "{:?}",
        ed.notice
    );
    assert_eq!(ed.rows, DetailBarConfig::default().rows);
    assert_eq!(
        app.store
            .get_setting("detail_bar_config")
            .unwrap()
            .as_deref(),
        Some("{broken")
    );
}

#[tokio::test]
async fn reset_forgets_dragged_widths() {
    let mut app = app();
    app.dashboard.detail_widths = Some(vec![vec![5, 1, 1]]);
    open(&mut app).await;
    press(&mut app, KeyCode::Char('r')).await;
    assert_eq!(app.dashboard.detail_widths, None);
}

#[tokio::test]
async fn rows_can_be_added_filled_moved_and_deleted() {
    let mut app = app();
    open(&mut app).await;
    // A row below the default one, with the cursor on its container.
    press(&mut app, KeyCode::Char('o')).await;
    assert_eq!(editor(&app).cursor, (1, 0, 0));
    let default_row = DetailBarConfig::default().rows[0].clone();
    assert_eq!(stored(&app), vec![default_row.clone(), row(&[&[]])]);
    // A second container in the new row, and AGENTS into it.
    press(&mut app, KeyCode::Char('n')).await;
    press(&mut app, KeyCode::Char('a')).await;
    press_all(&mut app, "jjjj").await;
    press(&mut app, KeyCode::Enter).await;
    press(&mut app, KeyCode::Esc).await;
    assert_eq!(
        stored(&app),
        vec![default_row.clone(), row(&[&[], &["agents"]])]
    );
    // `[` lifts the row above the default one, `]` puts it back.
    press(&mut app, KeyCode::Char('[')).await;
    assert_eq!(
        stored(&app),
        vec![row(&[&[], &["agents"]]), default_row.clone()]
    );
    assert_eq!(editor(&app).cursor.0, 0);
    press(&mut app, KeyCode::Char(']')).await;
    // D deletes it, modules and all; the last row stays.
    press(&mut app, KeyCode::Char('D')).await;
    assert_eq!(stored(&app), DetailBarConfig::default().rows);
    press(&mut app, KeyCode::Char('D')).await;
    assert_eq!(
        editor(&app).notice.as_deref(),
        Some("the bar needs one row")
    );
}

#[tokio::test]
async fn cursor_and_modules_cross_rows_vertically() {
    let mut app = app();
    app.store
        .set_setting(
            "detail_bar_config",
            r#"{"rows": [[["session_summary"], ["recent_chat"]], [["processes"]]]}"#,
        )
        .unwrap();
    open(&mut app).await;
    // Down from container 2's only module steps into row 2.
    press_all(&mut app, "lj").await;
    assert_eq!(editor(&app).cursor, (1, 0, 0));
    press(&mut app, KeyCode::Char('k')).await;
    assert_eq!(editor(&app).cursor, (0, 0, 0));
    // J at the bottom of a container carries the module into the row below.
    press(&mut app, KeyCode::Char('J')).await;
    assert_eq!(
        stored(&app),
        vec![
            row(&[&[], &["recent_chat"]]),
            row(&[&["session_summary", "processes"]]),
        ]
    );
    assert_eq!(editor(&app).cursor, (1, 0, 0));
}

#[tokio::test]
async fn legacy_containers_open_as_one_row_and_save_as_rows() {
    let mut app = app();
    app.store
        .set_setting("detail_bar_config", r#"{"containers": [["agents"]]}"#)
        .unwrap();
    open(&mut app).await;
    assert_eq!(editor(&app).rows, ids(&[&["agents"]]));
    press(&mut app, KeyCode::Char('o')).await;
    let raw = app.store.get_setting("detail_bar_config").unwrap().unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert!(v.get("containers").is_none(), "{raw}");
    assert_eq!(v["rows"], serde_json::json!([[["agents"]], [[]]]));
}

/// Add a Ready workspace `w` to repo `rid` and select it.
fn select_new_workspace(app: &mut App, rid: crate::data::store::RepoId) {
    use crate::data::store::{NewWorkspace, WorkspaceState};
    let ws = app
        .store
        .insert_workspace(&NewWorkspace {
            repo_id: rid,
            name: "w",
            branch: "demo/w",
            worktree_path: &PathBuf::from("/tmp/wsx-test/w"),
            yolo: false,
            agent: crate::pty::session::AgentKind::Claude,
            shared: false,
        })
        .unwrap();
    app.store
        .set_workspace_state(ws, WorkspaceState::Ready)
        .unwrap();
    app.refresh().unwrap();
    let idx = app
        .selectable
        .iter()
        .position(|t| *t == SelectionTarget::Workspace(ws))
        .unwrap();
    app.select_index(idx);
}

/// An app with one repo `demo` and its header selected.
fn app_with_repo_header() -> (App, crate::data::store::RepoId) {
    let mut app = app();
    let rid = app
        .store
        .add_repo(std::path::Path::new("/tmp/r"), "demo", "")
        .unwrap();
    app.refresh().unwrap();
    let idx = app
        .selectable
        .iter()
        .position(|t| matches!(t, SelectionTarget::Repo(r) if *r == rid))
        .unwrap();
    app.select_index(idx);
    (app, rid)
}

/// An app with one repo `demo`, a workspace in it selected.
fn app_with_repo() -> (App, crate::data::store::RepoId) {
    let (mut app, rid) = app_with_repo_header();
    select_new_workspace(&mut app, rid);
    (app, rid)
}

/// A module for a repo header's bar.
struct RepoModule;
impl crate::ui::detail_modules::DetailModule for RepoModule {
    fn id(&self) -> &str {
        "repo_mod"
    }
    fn title(&self) -> &str {
        "REPO MOD"
    }
    fn scope(&self) -> crate::ui::detail_modules::ModuleScope {
        crate::ui::detail_modules::ModuleScope::Repo
    }
    fn lines(
        &self,
        _ctx: &crate::ui::detail_modules::DetailContext<'_>,
        _width: u16,
    ) -> Vec<ratatui::text::Line<'static>> {
        Vec::new()
    }
}

#[tokio::test]
async fn b_on_a_repo_header_edits_its_own_empty_layout() {
    let (mut app, rid) = app_with_repo_header();
    app.registry.register(Box::new(RepoModule));
    open(&mut app).await;
    assert_eq!(editor(&app).scope_label, "repo header demo");
    assert_eq!(
        editor(&app).scope,
        crate::app::detail_bar_layout::LayoutScope::RepoHeader(rid)
    );
    assert_eq!(editor(&app).rows, ids(&[&[]]));

    // The menu offers only modules that fit a repo header: the repo
    // module is its first (and only) entry.
    press(&mut app, KeyCode::Char('a')).await;
    press(&mut app, KeyCode::Enter).await;
    let repo = app.repos.iter().find(|r| r.id == rid).unwrap();
    let cfg = crate::config::detail_bar_config::resolve_repo_bar(repo);
    assert_eq!(cfg.rows, ids(&[&["repo_mod"]]));
    assert!(cfg.has_body());
    // Neither the workspace layout nor the repo's override changed.
    assert_eq!(repo.detail_bar_config, None);
    assert!(
        app.store
            .get_setting("detail_bar_config")
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_repo_header_layout_has_no_r_toggle_and_resets_to_empty() {
    let (mut app, rid) = app_with_repo_header();
    app.registry.register(Box::new(RepoModule));
    open(&mut app).await;
    press(&mut app, KeyCode::Char('a')).await;
    press(&mut app, KeyCode::Enter).await;
    press(&mut app, KeyCode::Esc).await;

    press(&mut app, KeyCode::Char('R')).await;
    assert!(
        editor(&app)
            .notice
            .as_deref()
            .unwrap()
            .contains("always its own")
    );
    assert_eq!(editor(&app).scope_label, "repo header demo");

    press(&mut app, KeyCode::Char('r')).await;
    assert_eq!(editor(&app).rows, ids(&[&[]]));
    let repo = app.repos.iter().find(|r| r.id == rid).unwrap();
    assert!(!crate::config::detail_bar_config::resolve_repo_bar(repo).has_body());
}

#[tokio::test]
async fn the_repo_header_menu_says_when_no_module_fits() {
    let (mut app, _) = app_with_repo_header();
    open(&mut app).await;
    press(&mut app, KeyCode::Char('a')).await;
    let ed = editor(&app).clone();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 20)).unwrap();
    term.draw(|f| {
        crate::ui::modal::render_detail_bar_layout(f, f.area(), &ed, &app.registry, &app.theme);
    })
    .unwrap();
    let text: String = term
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(text.contains("No modules fit this bar yet"), "{text}");
    assert!(!text.contains("SESSION SUMMARY"), "{text}");
}

fn repo_rows(app: &App, rid: crate::data::store::RepoId) -> Rows {
    let repo = app.repos.iter().find(|r| r.id == rid).unwrap();
    crate::config::detail_bar_config::resolve(repo, &app.store).rows
}

#[tokio::test]
async fn r_gives_the_repo_its_own_layout_and_r_twice_drops_it() {
    let (mut app, rid) = app_with_repo();
    open(&mut app).await;
    assert_eq!(editor(&app).scope_label, "global");

    press(&mut app, KeyCode::Char('R')).await;
    assert_eq!(editor(&app).scope_label, "repo demo");
    assert_eq!(
        editor(&app).scope,
        crate::app::detail_bar_layout::LayoutScope::Repo(rid)
    );
    assert_eq!(repo_rows(&app, rid), DetailBarConfig::default().rows);

    // Edits now land on the repo alone.
    press(&mut app, KeyCode::Char('d')).await;
    assert_ne!(repo_rows(&app, rid), DetailBarConfig::default().rows);
    assert_eq!(stored(&app), DetailBarConfig::default().rows);

    // One R asks; another key cancels.
    press(&mut app, KeyCode::Char('R')).await;
    assert!(
        editor(&app)
            .notice
            .as_deref()
            .unwrap()
            .contains("press R again")
    );
    press(&mut app, KeyCode::Char('j')).await;
    press(&mut app, KeyCode::Char('R')).await;
    assert_eq!(editor(&app).scope_label, "repo demo", "still the repo's");

    press(&mut app, KeyCode::Char('R')).await;
    assert_eq!(editor(&app).scope_label, "global");
    assert_eq!(editor(&app).rows, stored(&app));
    let repo = app.repos.iter().find(|r| r.id == rid).unwrap();
    assert_eq!(repo.detail_bar_config, None);
}

#[tokio::test]
async fn r_without_a_repo_explains_itself() {
    let mut app = app();
    open(&mut app).await;
    press(&mut app, KeyCode::Char('R')).await;
    assert_eq!(editor(&app).scope_label, "global");
    assert!(
        editor(&app)
            .notice
            .as_deref()
            .unwrap()
            .contains("select a repo")
    );
}
