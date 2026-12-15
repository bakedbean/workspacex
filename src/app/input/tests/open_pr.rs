//! `o` on the dashboard: open the selected workspace's PR.

use super::common::shared_app;
use super::*;
use crate::app::input::dashboard::selected_pr_workspace;
use crate::data::store::{NewWorkspace, Store, WorkspaceId};
use crate::ui::dashboard::sort::SortMode;
use crate::ui::modal::Modal;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::{Path, PathBuf};

/// The worktree path doesn't exist, so a test that does press `o` with a PR
/// fails to spawn `gh` instead of opening a browser.
fn app_with_workspace() -> (App, WorkspaceId) {
    let store = Store::open_in_memory().unwrap();
    let repo_id = store.add_repo(Path::new("/tmp/r"), "repo", "").unwrap();
    let ws_id = store
        .insert_workspace(&NewWorkspace {
            repo_id,
            name: "alpha",
            branch: "repo/alpha",
            worktree_path: Path::new("/nonexistent/wsx-open-pr-test"),
            yolo: false,
            agent: crate::pty::session::AgentKind::Claude,
            shared: false,
        })
        .unwrap();
    let mut app = App::new(store, PathBuf::from("/tmp/wsx-test")).unwrap();
    app.selectable = vec![
        SelectionTarget::Repo(repo_id),
        SelectionTarget::Workspace(ws_id),
    ];
    app.select_index(1);
    (app, ws_id)
}

fn press_o() -> KeyEvent {
    KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE)
}

#[test]
fn only_a_selected_workspace_with_a_pr_is_a_target() {
    let (mut app, ws_id) = app_with_workspace();
    assert_eq!(selected_pr_workspace(&app), None, "no PR yet");

    app.pr_number.insert(ws_id, 42);
    assert_eq!(selected_pr_workspace(&app), Some(ws_id));

    app.select_index(0);
    assert_eq!(selected_pr_workspace(&app), None, "repo header");
}

#[tokio::test]
async fn o_no_longer_changes_the_sort_mode() {
    let (mut app, ws_id) = app_with_workspace();
    app.pr_number.insert(ws_id, 42);
    handle_key_dashboard(&mut app, press_o()).await.unwrap();
    assert_eq!(app.dashboard.sort_mode, SortMode::Recency);
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn o_on_the_actions_card_acts_and_closes_it() {
    let (mut app, ws_id) = app_with_workspace();
    app.pr_number.insert(ws_id, 42);
    app.modal = Some(Modal::WorkspaceActions);
    handle_key_modal(&mut app, &shared_app(), press_o())
        .await
        .unwrap();
    assert!(app.modal.is_none(), "got {:?}", app.modal);
}
