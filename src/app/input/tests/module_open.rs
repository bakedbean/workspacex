//! `wsx.open_workspace` as the dashboard carries it out.

use super::common::*;
use super::*;
use crate::app::user_modules::open_module_workspace;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn draw(app: &mut App) {
    let mut term = Terminal::new(TestBackend::new(160, 40)).unwrap();
    term.draw(|f| crate::app::render::draw_for_test(f, app))
        .unwrap();
}

#[tokio::test]
async fn a_workspace_the_filter_excludes_still_opens() {
    let mut app = test_app_with_two_ready_workspaces();
    app.refresh().unwrap();
    app.dashboard.filter = Some("second".into());
    draw(&mut app);
    open_module_workspace(&mut app, "prs", "repo", "first");
    // The fixture's worktree doesn't exist, so the attach stops at the
    // missing-worktree modal: proof it was tried rather than refused.
    assert_eq!(app.module_notice(0), None);
    assert!(app.modal.is_some(), "attach was attempted");
}

#[tokio::test]
async fn a_missing_workspace_is_reported() {
    let mut app = test_app_with_two_ready_workspaces();
    app.refresh().unwrap();
    open_module_workspace(&mut app, "prs", "repo", "gone");
    assert_eq!(
        app.module_notice(0),
        Some("prs: no workspace named 'gone' in repo")
    );
}
