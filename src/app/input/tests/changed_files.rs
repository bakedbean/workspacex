//! The `changed_files` detail module: Tab focuses it, and its keys open
//! the diff viewer and the editor.

use super::common::*;
use super::repo_focus::branch_lists;
use super::*;
use crate::data::store::{Store, WorkspaceId};
use crate::ui::PaneFocus;
use crate::ui::modal::{DiffOrigin, FileDiffModal, Modal};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use std::path::PathBuf;

/// The dashboard list with `a` selected, its bar holding only
/// `changed_files`, and `src/alpha.rs` and `src/zeta.rs` cached as `a`'s
/// changed files against `origin/main`.
fn app() -> (App, WorkspaceId) {
    let store = Store::open_in_memory().unwrap();
    let ids = seed_workspaces(&store, &["a", "b"]);
    store
        .set_setting(
            "detail_bar_config",
            r#"{"containers": [["changed_files"]]}"#,
        )
        .unwrap();
    let mut app = App::new(store, PathBuf::from("/tmp/wsx-test")).unwrap();
    app.view = crate::ui::View::Dashboard;
    app.refresh().unwrap();
    let repo = app.repos.iter().find(|r| r.name == "repo").unwrap().id;
    app.store
        .set_repo_base_branch(repo, Some("origin/main"))
        .unwrap();
    app.refresh().unwrap();
    app.workspace_branch_lists
        .insert(ids[0], branch_lists("origin/main"));
    app.dashboard.selection = Some(SelectionTarget::Workspace(ids[0]));
    (app, ids[0])
}

fn draw(app: &mut App) {
    let mut term = Terminal::new(TestBackend::new(140, 50)).unwrap();
    term.draw(|f| crate::app::render::draw_for_test(f, app))
        .unwrap();
}

async fn key(app: &mut App, code: KeyCode) {
    dispatch_key(app, &shared_app(), KeyEvent::new(code, KeyModifiers::NONE))
        .await
        .unwrap();
    draw(app);
}

fn diff_modal(app: &App) -> Option<&FileDiffModal> {
    match &app.modal {
        Some(Modal::FileDiff(m)) => Some(m),
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tab_focuses_changed_files_and_enter_opens_the_diff() {
    let (mut app, ws) = app();
    draw(&mut app);
    key(&mut app, KeyCode::Tab).await;
    assert_eq!(app.focus, PaneFocus::DetailModule);
    assert_eq!(app.detail_module_focus.as_deref(), Some("changed_files"));
    key(&mut app, KeyCode::Char('j')).await;
    key(&mut app, KeyCode::Enter).await;
    let m = diff_modal(&app).expect("diff viewer open");
    assert_eq!((m.workspace_id, m.index), (ws, 1));
    assert_eq!(m.file().unwrap().path, "src/zeta.rs");
    assert_eq!(m.base, "origin/main");
    assert_eq!(m.origin, DiffOrigin::Module("changed_files".into()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn brackets_in_a_module_opened_viewer_move_the_module_cursor() {
    let (mut app, _) = app();
    draw(&mut app);
    key(&mut app, KeyCode::Tab).await;
    key(&mut app, KeyCode::Char('j')).await;
    key(&mut app, KeyCode::Enter).await;
    key(&mut app, KeyCode::Char('[')).await;
    assert_eq!(diff_modal(&app).unwrap().index, 0);
    assert_eq!(
        app.module_cursor.get("changed_files").map(String::as_str),
        Some("src/alpha.rs")
    );
    assert_eq!(
        app.dashboard.panel.file_cursor, 0,
        "the side panel's untouched"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enter_on_a_path_gone_from_the_lists_does_nothing() {
    let (mut app, ws) = app();
    draw(&mut app);
    key(&mut app, KeyCode::Tab).await;
    key(&mut app, KeyCode::Char('j')).await;
    // The agent reverts src/zeta.rs after the last draw.
    let mut lists = (*branch_lists("origin/main")).clone();
    lists.files.retain(|f| f.path != "src/zeta.rs");
    app.workspace_branch_lists
        .insert(ws, std::sync::Arc::new(lists));
    dispatch_key(
        &mut app,
        &shared_app(),
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .await
    .unwrap();
    assert!(
        app.modal.is_none(),
        "{:?}",
        app.modal.as_ref().map(|_| "modal")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn o_on_a_deleted_file_explains_itself() {
    let (mut app, _) = app();
    draw(&mut app);
    key(&mut app, KeyCode::Tab).await;
    key(&mut app, KeyCode::Char('o')).await;
    match &app.modal {
        Some(Modal::Error { message }) => {
            assert!(message.contains("deleted on this branch"), "{message}")
        }
        _ => panic!("expected an error card"),
    }
}
