//! Carrying out what a built-in detail module's action asks for: see
//! [`ModuleEffect`].

use super::{App, SharedApp};
use crate::app::input::modal::file_diff;
use crate::ui::detail_modules::{BarTarget, ModuleEffect};
use crate::ui::modal::{DiffOrigin, Modal};
use std::sync::Arc;

/// Run `effect`, asked for by module `module` in `target`'s bar. A path no
/// longer in the workspace's polled changed files does nothing.
pub(crate) fn run(
    app: &mut App,
    shared: &SharedApp,
    target: BarTarget,
    module: &str,
    effect: ModuleEffect,
) {
    let BarTarget::Workspace(ws) = target else {
        return;
    };
    let Some(worktree) = app.workspace_path(ws) else {
        return;
    };
    let base = app
        .workspaces
        .iter()
        .find(|(_, w)| w.id == ws)
        .and_then(|(rid, _)| app.repos.iter().find(|r| r.id == *rid))
        .and_then(|r| r.base_branch.clone());
    // Only lists polled against the current base, as the bar draws them.
    let Some(lists) = app
        .workspace_branch_lists
        .get(&ws)
        .filter(|l| Some(&l.base) == base.as_ref())
        .cloned()
    else {
        return;
    };
    let path = match &effect {
        ModuleEffect::OpenFileDiff { path } | ModuleEffect::EditFile { path } => path,
    };
    let Some(index) = lists.files.iter().position(|f| &f.path == path) else {
        return;
    };
    match effect {
        ModuleEffect::OpenFileDiff { .. } => file_diff::open_files(
            app,
            shared,
            ws,
            worktree,
            lists.base.clone(),
            Arc::new(lists.files.clone()),
            index,
            DiffOrigin::Module(module.to_string()),
        ),
        ModuleEffect::EditFile { .. } => {
            let file = &lists.files[index];
            if let Err(message) = crate::app::input::side_panel::edit_file(app, &worktree, file, 1)
            {
                app.modal = Some(Modal::Error { message });
            }
        }
    }
}
