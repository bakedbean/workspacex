//! Keys for the `b` detail-bar layout editor. Every edit goes through
//! [`apply`], which saves it before the editor shows it, so the editor
//! never displays a layout that isn't stored.

use crate::app::App;
use crate::app::detail_bar_layout::{
    LayoutScope, WidthsEdit, bar_kind, drop_layout, fork_layout, save_layout, scope_label,
    scope_of, stored_layout,
};
use crate::config::detail_bar_config::DetailBarConfig;
use crate::config::detail_bar_layout::{self as ops, Pos, Rows};
use crate::ui::modal::{LayoutEditor, Modal};
use crossterm::event::{KeyCode, KeyEvent};

pub(in crate::app::input) fn keys(app: &mut App, k: KeyEvent, mut ed: LayoutEditor) {
    ed.notice = None;
    let confirming = std::mem::take(&mut ed.confirm_drop);
    ed.cursor = ops::clamp(&ed.rows, ed.cursor);
    let close = match ed.menu {
        Some(sel) => menu_keys(app, k, &mut ed, sel),
        None if k.code == KeyCode::Char('R') => {
            toggle_scope(app, &mut ed, confirming);
            false
        }
        None => layout_keys(app, k, &mut ed),
    };
    app.modal = (!close).then_some(Modal::DetailBarLayout(ed));
}

/// Keys over the layout. Returns `true` to close the editor.
fn layout_keys(app: &mut App, k: KeyEvent, ed: &mut LayoutEditor) -> bool {
    let (row, col, slot) = ed.cursor;
    let cols = ed.rows[row].len();
    let len = ed.rows[row][col].len();
    match k.code {
        KeyCode::Esc => return true,
        KeyCode::Left | KeyCode::Char('h') => {
            ed.cursor = ops::clamp(&ed.rows, (row, col.saturating_sub(1), slot));
        }
        KeyCode::Right | KeyCode::Char('l') => {
            ed.cursor = ops::clamp(&ed.rows, (row, (col + 1).min(cols - 1), slot));
        }
        // Up and down walk the container, then step into the row above
        // (onto its last module) or below (onto its first).
        KeyCode::Up | KeyCode::Char('k') => {
            ed.cursor = match slot.checked_sub(1) {
                Some(s) => (row, col, s),
                None if row > 0 => ops::clamp(&ed.rows, (row - 1, col, usize::MAX)),
                None => ed.cursor,
            };
        }
        KeyCode::Down | KeyCode::Char('j') => {
            ed.cursor = if slot + 1 < len {
                (row, col, slot + 1)
            } else if row + 1 < ed.rows.len() {
                ops::clamp(&ed.rows, (row + 1, col, 0))
            } else {
                ed.cursor
            };
        }
        KeyCode::Char('a') | KeyCode::Enter => ed.menu = Some(0),
        KeyCode::Char('d' | 'x') | KeyCode::Delete | KeyCode::Backspace => {
            apply(app, ed, WidthsEdit::Keep, "nothing to remove here", |r| {
                ops::remove(r, (row, col, slot))
            });
        }
        KeyCode::Char('H') => apply(app, ed, WidthsEdit::Keep, "", |r| {
            ops::shift(r, (row, col, slot), true)
        }),
        KeyCode::Char('L') => apply(app, ed, WidthsEdit::Keep, "", |r| {
            ops::shift(r, (row, col, slot), false)
        }),
        KeyCode::Char('K') => apply(app, ed, WidthsEdit::Keep, "", |r| {
            ops::reorder(r, (row, col, slot), true)
        }),
        KeyCode::Char('J') => apply(app, ed, WidthsEdit::Keep, "", |r| {
            ops::reorder(r, (row, col, slot), false)
        }),
        KeyCode::Char(dir @ ('<' | '>')) => {
            let left = dir == '<';
            let other = if left { col.wrapping_sub(1) } else { col + 1 };
            let widths = WidthsEdit::Swap {
                row,
                a: col,
                b: other,
            };
            apply(app, ed, widths, "", |r| {
                ops::swap_container(r, row, col, left).map(|to| (row, to, slot))
            });
        }
        KeyCode::Char('n') => {
            let msg = format!("a row holds at most {} containers", ops::MAX_CONTAINERS);
            let widths = WidthsEdit::Insert { row, at: col + 1 };
            apply(app, ed, widths, &msg, |r| {
                ops::add_container(r, row, col).map(|to| (row, to, 0))
            });
        }
        KeyCode::Char('X') => {
            let widths = WidthsEdit::Remove { row, at: col };
            let msg = "a row needs one container; D deletes the row";
            apply(app, ed, widths, msg, |r| {
                ops::remove_container(r, row, col).map(|to| (row, to, 0))
            });
        }
        KeyCode::Char(c @ ('o' | 'O')) => {
            let above = c == 'O';
            let at = if above { row } else { row + 1 };
            apply(app, ed, WidthsEdit::InsertRow(at), "", |r| {
                Some((ops::add_row(r, row, above), 0, 0))
            });
        }
        KeyCode::Char('D') => {
            apply(
                app,
                ed,
                WidthsEdit::RemoveRow(row),
                "the bar needs one row",
                |r| ops::remove_row(r, row).map(|to| (to, col, 0)),
            );
        }
        KeyCode::Char(c @ ('[' | ']')) => {
            let up = c == '[';
            let other = if up { row.wrapping_sub(1) } else { row + 1 };
            apply(app, ed, WidthsEdit::SwapRows(row, other), "", |r| {
                ops::swap_row(r, row, up).map(|to| (to, col, slot))
            });
        }
        KeyCode::Char('r') => {
            // A repo header's bar has no default modules: reset empties it.
            let default = match ed.scope {
                LayoutScope::RepoHeader(_) => {
                    crate::config::detail_bar_config::empty_repo_bar_rows()
                }
                LayoutScope::Global | LayoutScope::Repo(_) => DetailBarConfig::default().rows,
            };
            apply(app, ed, WidthsEdit::Clear, "", |r| {
                *r = default;
                Some((0, 0, 0))
            });
        }
        _ => {}
    }
    false
}

/// `R`: give the selection's repo its own layout (a copy of the global
/// one), or, pressed twice in repo scope, drop it and edit the global
/// layout again.
fn toggle_scope(app: &mut App, ed: &mut LayoutEditor, confirming: bool) {
    if let LayoutScope::RepoHeader(_) = ed.scope {
        ed.notice = Some("a repo header's layout is always its own".into());
        return;
    }
    let Some((repo, name)) = ed.repo.clone() else {
        ed.notice = Some("select a repo or workspace to give it its own layout".into());
        return;
    };
    let result = match ed.scope {
        LayoutScope::Global => fork_layout(app, repo).map(|rows| {
            ed.notice = Some(format!("{name} has its own layout now"));
            (LayoutScope::Repo(repo), rows)
        }),
        LayoutScope::Repo(_) if !confirming => {
            ed.confirm_drop = true;
            ed.notice = Some(format!(
                "press R again to drop {name}'s layout and use the global one"
            ));
            return;
        }
        LayoutScope::Repo(_) => drop_layout(app, repo).map(|rows| {
            ed.notice = Some(format!("{name} uses the global layout again"));
            (LayoutScope::Global, rows)
        }),
        LayoutScope::RepoHeader(_) => return,
    };
    match result {
        Ok((scope, rows)) => {
            ed.scope = scope;
            ed.scope_label = scope_label(app, scope);
            ed.rows = rows;
            ed.cursor = ops::clamp(&ed.rows, ed.cursor);
        }
        Err(e) => {
            ed.notice = Some(format!("could not change {name}'s layout: {e}"));
            ed.scope = scope_of(app, Some(repo));
            ed.scope_label = scope_label(app, ed.scope);
            ed.rows = stored_layout(app, ed.scope);
            ed.cursor = ops::clamp(&ed.rows, ed.cursor);
        }
    }
}

/// Keys over the module menu. Returns `true` to close the editor.
fn menu_keys(app: &mut App, k: KeyEvent, ed: &mut LayoutEditor, sel: usize) -> bool {
    let ids: Vec<String> = app
        .registry
        .ids_for(bar_kind(ed.scope))
        .map(str::to_string)
        .collect();
    let Some(id) = ids.get(sel).map(String::as_str) else {
        ed.menu = None;
        return false;
    };
    let (row, col, _) = ed.cursor;
    match k.code {
        KeyCode::Esc | KeyCode::Char('a') => ed.menu = None,
        KeyCode::Up | KeyCode::Char('k') => ed.menu = Some(sel.saturating_sub(1)),
        KeyCode::Down | KeyCode::Char('j') => ed.menu = Some((sel + 1).min(ids.len() - 1)),
        // Toggle the module in the focused container: add it (moving it
        // from another container), or take it out if it's already here.
        KeyCode::Enter | KeyCode::Char(' ') => match ops::find(&ed.rows, id) {
            Some((r, c, _)) if (r, c) == (row, col) => {
                let cursor = ed.cursor;
                apply(app, ed, WidthsEdit::Keep, "", |rows| {
                    ops::remove_id(rows, id).then_some(cursor)
                });
            }
            _ => apply(app, ed, WidthsEdit::Keep, "", |rows| {
                ops::place(rows, id, (row, col))
            }),
        },
        KeyCode::Char('d' | 'x') | KeyCode::Delete | KeyCode::Backspace => {
            let cursor = ed.cursor;
            apply(
                app,
                ed,
                WidthsEdit::Keep,
                "that module isn't in the bar",
                |rows| ops::remove_id(rows, id).then_some(cursor),
            );
        }
        _ => {}
    }
    false
}

/// Run `edit` on a copy of the layout and save the result; on success
/// the editor takes the new layout and the cursor `edit` returned (and
/// on failure, whatever layout is stored). An
/// edit returning `None` doesn't apply: `refused` (when not empty)
/// becomes the notice and nothing is saved.
fn apply(
    app: &mut App,
    ed: &mut LayoutEditor,
    widths: WidthsEdit,
    refused: &str,
    edit: impl FnOnce(&mut Rows) -> Option<Pos>,
) {
    let mut next = ed.rows.clone();
    let Some(cursor) = edit(&mut next) else {
        if !refused.is_empty() {
            ed.notice = Some(refused.to_string());
        }
        return;
    };
    if next == ed.rows && widths == WidthsEdit::Keep {
        ed.cursor = cursor;
        return;
    }
    match save_layout(app, ed.scope, &next, widths) {
        Ok(()) => {
            ed.rows = next;
            ed.cursor = ops::clamp(&ed.rows, cursor);
        }
        // Part of the save may have landed (the layout, but not the
        // widths): show what is stored, not what was intended.
        Err(e) => {
            let target = match ed.scope {
                LayoutScope::Global => "global".to_string(),
                LayoutScope::Repo(_) | LayoutScope::RepoHeader(_) => ed.scope_label.clone(),
            };
            ed.notice = Some(format!("could not save the {target} layout: {e}"));
            ed.rows = stored_layout(app, ed.scope);
            ed.cursor = ops::clamp(&ed.rows, ed.cursor);
        }
    }
}
