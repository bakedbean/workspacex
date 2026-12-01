//! Writes from the detail-bar layout editor (`b` on the dashboard).
//!
//! The editor changes one layout (`rows`): the selected repo's own
//! override when it sets one, else the global `detail_bar_config`. Every
//! edit is saved immediately, so the bar behind the drawer follows along.
//!
//! Only the layout is rewritten: a single row under `containers`, the
//! key versions before rows read, and a stack under `rows`, dropping
//! whichever of the two the layout doesn't use. Other fields, including
//! any this version doesn't know, are kept as stored.
//!
//! The dragged sizes follow the layout: a repo with its own layout keeps
//! its own height and column widths (`repos.detail_bar_height` and
//! `repos.detail_bar_widths`); every other repo shares the global
//! `detail_bar_height` and `detail_bar_widths` settings. Row and
//! container edits reshape the widths of the scope they edit.
//!
//! A repo header's bar is a third kind of scope ([`LayoutScope::RepoHeader`]):
//! always the repo's own, with no global layout behind it, stored in
//! `repos.repo_bar_config` / `repo_bar_height` / `repo_bar_widths`.

use super::App;
use crate::config::detail_bar_config::{DetailBarConfig, DetailBarOverride};
use crate::config::detail_bar_layout::Rows;
use crate::data::store::RepoId;
use crate::error::{Error, Result};
use serde_json::{Map, Value};

/// Which stored layout the editor writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutScope {
    Global,
    /// A repo whose `detail_bar_config` override sets `rows` (or the
    /// legacy `containers`).
    Repo(RepoId),
    /// A repo header's own bar (`repos.repo_bar_config`), separate from
    /// the workspace bar.
    RepoHeader(RepoId),
}

/// How a layout edit reshapes the dragged column widths, so a column
/// keeps its size when its neighbours change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WidthsEdit {
    Keep,
    /// A container was inserted into `row` at index `at`.
    Insert {
        row: usize,
        at: usize,
    },
    /// The container at index `at` of `row` was removed.
    Remove {
        row: usize,
        at: usize,
    },
    /// Containers `a` and `b` of `row` traded places.
    Swap {
        row: usize,
        a: usize,
        b: usize,
    },
    /// A row was inserted at this index.
    InsertRow(usize),
    /// The row at this index was removed.
    RemoveRow(usize),
    /// These two rows traded places.
    SwapRows(usize, usize),
    /// The layout was replaced wholesale (reset): forget the widths.
    Clear,
}

/// Where `repo`'s layout and dragged sizes live: the repo itself when its
/// override sets a layout, else the global settings.
pub(crate) fn scope_of(app: &App, repo: Option<RepoId>) -> LayoutScope {
    match repo.and_then(|id| app.repos.iter().find(|r| r.id == id)) {
        Some(repo)
            if repo_override(repo.detail_bar_config.as_deref())
                .rows
                .is_some() =>
        {
            LayoutScope::Repo(repo.id)
        }
        _ => LayoutScope::Global,
    }
}

/// The scope of the bar the dashboard shows: a selected repo header's
/// own bar, else the selected workspace's repo, or global when no
/// workspace is selected (as `resolve_dashboard_detail_cfg` resolves the
/// config).
pub(crate) fn bar_scope(app: &App) -> LayoutScope {
    if let Some(id) = app.bar_repo_header() {
        return LayoutScope::RepoHeader(id);
    }
    let repo = match app.selected_target() {
        Some(crate::app::SelectionTarget::Workspace(ws)) => app
            .workspaces
            .iter()
            .find(|(_, w)| w.id == ws)
            .map(|(rid, _)| *rid),
        _ => None,
    };
    scope_of(app, repo)
}

/// The kind of bar `scope` lays out, for filtering the module menu.
pub(crate) fn bar_kind(scope: LayoutScope) -> crate::ui::detail_modules::BarKind {
    match scope {
        LayoutScope::RepoHeader(_) => crate::ui::detail_modules::BarKind::Repo,
        LayoutScope::Global | LayoutScope::Repo(_) => crate::ui::detail_modules::BarKind::Workspace,
    }
}

/// The layout the editor should open on for `repo` (the selection's
/// repo, if any), and where it is stored.
pub(crate) fn layout_for(app: &App, repo: Option<RepoId>) -> (LayoutScope, Rows) {
    let scope = scope_of(app, repo);
    (scope, stored_layout(app, scope))
}

/// The editor's title for `scope`: `global`, or `repo <name>`.
pub(crate) fn scope_label(app: &App, scope: LayoutScope) -> String {
    match scope {
        LayoutScope::Global => "global".to_string(),
        LayoutScope::Repo(id) => {
            repo_of(app, id).map_or_else(|| "repo".to_string(), |r| format!("repo {}", r.name))
        }
        LayoutScope::RepoHeader(id) => repo_of(app, id).map_or_else(
            || "repo header".to_string(),
            |r| format!("repo header {}", r.name),
        ),
    }
}

fn repo_of(app: &App, id: RepoId) -> Option<&crate::data::store::Repo> {
    app.repos.iter().find(|r| r.id == id)
}

/// The bar height dragged in `scope`, if any.
pub(crate) fn dragged_height(app: &App, scope: LayoutScope) -> Option<u16> {
    match scope {
        LayoutScope::Global => app.dashboard.detail_height,
        LayoutScope::Repo(id) => repo_of(app, id).and_then(|r| r.detail_bar_height),
        LayoutScope::RepoHeader(id) => repo_of(app, id).and_then(|r| r.repo_bar_height),
    }
}

/// The column widths dragged in `scope`, one list per row, if any.
pub(crate) fn dragged_widths(app: &App, scope: LayoutScope) -> Option<Vec<Vec<u16>>> {
    match scope {
        LayoutScope::Global => app.dashboard.detail_widths.clone(),
        LayoutScope::Repo(id) => repo_of(app, id)
            .and_then(|r| r.detail_bar_widths.as_deref())
            .and_then(DetailBarConfig::parse_row_widths),
        LayoutScope::RepoHeader(id) => repo_of(app, id)
            .and_then(|r| r.repo_bar_widths.as_deref())
            .and_then(DetailBarConfig::parse_row_widths),
    }
}

/// Show `height` as `scope`'s dragged bar height, and store it when
/// `persist` (a drag stores only on release).
pub(crate) fn set_dragged_height(
    app: &mut App,
    scope: LayoutScope,
    height: u16,
    persist: bool,
) -> Result<()> {
    match scope {
        LayoutScope::Global => {
            app.dashboard.detail_height = Some(height);
            if persist {
                app.store
                    .set_setting(DetailBarConfig::HEIGHT_SETTING, &height.to_string())?;
            }
        }
        LayoutScope::Repo(id) => {
            let Some(repo) = app.repos.iter_mut().find(|r| r.id == id) else {
                return Ok(());
            };
            repo.detail_bar_height = Some(height);
            if persist {
                app.store.set_repo_detail_bar_height(id, Some(height))?;
            }
        }
        LayoutScope::RepoHeader(id) => {
            let Some(repo) = app.repos.iter_mut().find(|r| r.id == id) else {
                return Ok(());
            };
            repo.repo_bar_height = Some(height);
            if persist {
                app.store.set_repo_bar_height(id, Some(height))?;
            }
        }
    }
    Ok(())
}

/// Show `widths` as `scope`'s dragged column widths (trailing empty rows
/// trimmed; none left forgets them), and store them when `persist`.
pub(crate) fn set_dragged_widths(
    app: &mut App,
    scope: LayoutScope,
    mut widths: Vec<Vec<u16>>,
    persist: bool,
) -> Result<()> {
    while widths.last().is_some_and(Vec::is_empty) {
        widths.pop();
    }
    let raw = (!widths.is_empty()).then(|| DetailBarConfig::format_row_widths(&widths));
    match scope {
        LayoutScope::Global => {
            app.dashboard.detail_widths = (!widths.is_empty()).then_some(widths);
            if persist {
                let setting = DetailBarConfig::WIDTHS_SETTING;
                match &raw {
                    Some(raw) => app.store.set_setting(setting, raw)?,
                    None => app.store.delete_setting(setting)?,
                }
            }
        }
        LayoutScope::Repo(id) => {
            let Some(repo) = app.repos.iter_mut().find(|r| r.id == id) else {
                return Ok(());
            };
            repo.detail_bar_widths = raw;
            if persist {
                app.store
                    .set_repo_detail_bar_widths(id, repo.detail_bar_widths.as_deref())?;
            }
        }
        LayoutScope::RepoHeader(id) => {
            let Some(repo) = app.repos.iter_mut().find(|r| r.id == id) else {
                return Ok(());
            };
            repo.repo_bar_widths = raw;
            if persist {
                app.store
                    .set_repo_bar_widths(id, repo.repo_bar_widths.as_deref())?;
            }
        }
    }
    Ok(())
}

/// The layout stored for `scope` now, as the bar resolves it. The
/// editor re-reads this after a failed save, so it never shows a layout
/// that differs from what is stored.
pub(crate) fn stored_layout(app: &App, scope: LayoutScope) -> Rows {
    match scope {
        // Read the repo from the store, not `app.repos`: the save that
        // failed may have written the repo and then failed to reload it.
        LayoutScope::Repo(id) => {
            let fresh = app.store.repos().ok();
            let repos = fresh.as_ref().unwrap_or(&app.repos);
            match repos.iter().find(|r| r.id == id) {
                Some(repo) => crate::config::detail_bar_config::resolve(repo, &app.store).rows,
                None => crate::config::detail_bar_config::resolve_global_only(&app.store).rows,
            }
        }
        LayoutScope::Global => {
            crate::config::detail_bar_config::resolve_global_only(&app.store).rows
        }
        // An empty layout opens as one empty container, so the editor has
        // somewhere to put the first module.
        LayoutScope::RepoHeader(id) => {
            let fresh = app.store.repos().ok();
            let repos = fresh.as_ref().unwrap_or(&app.repos);
            let rows = repos
                .iter()
                .find(|r| r.id == id)
                .map(|r| crate::config::detail_bar_config::resolve_repo_bar(r).rows)
                .unwrap_or_default();
            if rows.is_empty() {
                crate::config::detail_bar_config::empty_repo_bar_rows()
            } else {
                rows
            }
        }
    }
}

/// Store `rows` in `scope`, and reshape the saved column widths by
/// `widths`. Refuses to overwrite stored JSON that doesn't parse as an
/// object, rather than replacing a hand edit with defaults.
pub(crate) fn save_layout(
    app: &mut App,
    scope: LayoutScope,
    rows: &Rows,
    widths: WidthsEdit,
) -> Result<()> {
    let mut rows = rows.clone();
    for row in &mut rows {
        row.truncate(crate::config::detail_bar_layout::MAX_CONTAINERS);
    }
    let layout = crate::config::detail_bar_config::LayoutKey::of(&rows);
    match scope {
        LayoutScope::Global => {
            let stored = app.store.get_setting("detail_bar_config")?;
            let raw = with_layout::<DetailBarConfig>(
                stored.as_deref(),
                &layout,
                "wsx config edit detail_bar_config",
            )?;
            app.store.set_setting("detail_bar_config", &raw)?;
        }
        LayoutScope::Repo(id) => {
            let stored = app
                .repos
                .iter()
                .find(|r| r.id == id)
                .and_then(|r| r.detail_bar_config.clone());
            let raw = with_layout::<DetailBarOverride>(stored.as_deref(), &layout, REPO_FIX)?;
            app.store.set_repo_detail_bar_config(id, Some(&raw))?;
            app.repos = app.store.repos()?;
        }
        LayoutScope::RepoHeader(id) => {
            let stored = repo_of(app, id).and_then(|r| r.repo_bar_config.clone());
            let raw = with_layout::<DetailBarOverride>(stored.as_deref(), &layout, REPO_BAR_FIX)?;
            app.store.set_repo_bar_config(id, Some(&raw))?;
            app.repos = app.store.repos()?;
        }
    }
    reshape_widths(app, scope, widths, &rows)
}

/// Give `repo` its own layout, starting from a copy of the global layout
/// and the global dragged sizes, in one write. Returns the layout it now
/// has.
pub(crate) fn fork_layout(app: &mut App, repo: RepoId) -> Result<Rows> {
    let mut rows = stored_layout(app, LayoutScope::Global);
    for row in &mut rows {
        row.truncate(crate::config::detail_bar_layout::MAX_CONTAINERS);
    }
    let height = dragged_height(app, LayoutScope::Global);
    let widths =
        dragged_widths(app, LayoutScope::Global).map(|w| DetailBarConfig::format_row_widths(&w));
    let stored = repo_of(app, repo).and_then(|r| r.detail_bar_config.clone());
    let layout = crate::config::detail_bar_config::LayoutKey::of(&rows);
    let raw = with_layout::<DetailBarOverride>(stored.as_deref(), &layout, REPO_FIX)?;
    let saved = app
        .store
        .set_repo_detail_bar(repo, Some(&raw), height, widths.as_deref());
    reload_repos(app);
    saved?;
    Ok(rows)
}

/// Drop `repo`'s own layout and its dragged sizes, in one write, so it
/// shows the global layout again; other fields of its override are kept.
/// Returns the global layout.
pub(crate) fn drop_layout(app: &mut App, repo: RepoId) -> Result<Rows> {
    let stored = repo_of(app, repo).and_then(|r| r.detail_bar_config.clone());
    let raw = without_layout(stored.as_deref())?;
    let saved = app
        .store
        .set_repo_detail_bar(repo, raw.as_deref(), None, None);
    reload_repos(app);
    saved?;
    Ok(stored_layout(app, LayoutScope::Global))
}

/// Re-read `app.repos` from the store, keeping the cache on failure.
pub(crate) fn reload_repos(app: &mut App) {
    match app.store.repos() {
        Ok(repos) => app.repos = repos,
        Err(e) => tracing::warn!(error = %e, "failed to reload repos"),
    }
}

/// Where to repair a repo override the editor can't parse.
const REPO_FIX: &str = "the repo's detail_bar_config (s on the dashboard)";
/// Where to repair a repo header bar config the editor can't parse.
const REPO_BAR_FIX: &str = "the repo's repo_bar_config (s on the dashboard)";

/// A repo override `stored` with its layout (`rows`, `containers`)
/// removed: `None` when nothing else is left.
fn without_layout(stored: Option<&str>) -> Result<Option<String>> {
    let mut obj = match stored.map(str::trim).filter(|s| !s.is_empty()) {
        None => return Ok(None),
        Some(raw) => match serde_json::from_str::<Value>(raw) {
            Ok(Value::Object(obj)) => obj,
            _ => {
                return Err(Error::UserInput(format!(
                    "the stored detail_bar_config isn't a valid JSON object; fix it with {REPO_FIX}"
                )));
            }
        },
    };
    obj.remove("containers");
    obj.remove("rows");
    if obj.is_empty() {
        return Ok(None);
    }
    let value = Value::Object(obj);
    if let Err(e) = serde_json::from_value::<DetailBarOverride>(value.clone()) {
        return Err(Error::UserInput(format!(
            "the stored detail_bar_config is invalid ({e}); fix it with {REPO_FIX}"
        )));
    }
    serde_json::to_string_pretty(&value)
        .map(Some)
        .map_err(|e| Error::UserInput(format!("detail_bar_config: {e}")))
}

/// `stored` (a JSON object, or nothing) with its layout replaced by
/// `layout` (under `containers` or `rows`, the other key dropped),
/// pretty-printed. `fix` names where to repair JSON that isn't an object.
///
/// `T` is the typed config the renderer reads this JSON as; the result
/// must parse as it, or the bar would ignore the edit (a bad known field
/// elsewhere in the object).
fn with_layout<T: serde::de::DeserializeOwned>(
    stored: Option<&str>,
    layout: &crate::config::detail_bar_config::LayoutKey,
    fix: &str,
) -> Result<String> {
    use crate::config::detail_bar_config::LayoutKey;
    let (key, value) = match layout {
        LayoutKey::Containers(c) => ("containers", serde_json::to_value(c)),
        LayoutKey::Rows(r) => ("rows", serde_json::to_value(r)),
    };
    let value = value.map_err(|e| Error::UserInput(format!("detail_bar_config: {e}")))?;
    let mut obj = match stored.map(str::trim).filter(|s| !s.is_empty()) {
        None => Map::new(),
        Some(raw) => match serde_json::from_str::<Value>(raw) {
            Ok(Value::Object(obj)) => obj,
            _ => {
                return Err(Error::UserInput(format!(
                    "the stored detail_bar_config isn't a valid JSON object; fix it with {fix}"
                )));
            }
        },
    };
    obj.remove("containers");
    obj.remove("rows");
    obj.insert(key.into(), value);
    let value = Value::Object(obj);
    if let Err(e) = serde_json::from_value::<T>(value.clone()) {
        return Err(Error::UserInput(format!(
            "the stored detail_bar_config is invalid ({e}); fix it with {fix}"
        )));
    }
    serde_json::to_string_pretty(&value)
        .map_err(|e| Error::UserInput(format!("detail_bar_config: {e}")))
}

/// A repo's stored override; malformed JSON reads as empty, as the
/// renderer treats it.
fn repo_override(raw: Option<&str>) -> DetailBarOverride {
    raw.and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default()
}

/// Apply `edit` to the dragged widths. A row's widths that already don't
/// match its containers before a container edit are left alone (the bar
/// shares that row evenly anyway).
fn reshape_widths(app: &mut App, scope: LayoutScope, edit: WidthsEdit, rows: &Rows) -> Result<()> {
    if edit == WidthsEdit::Clear {
        return set_dragged_widths(app, scope, Vec::new(), true);
    }
    let Some(mut widths) = dragged_widths(app, scope) else {
        return Ok(());
    };
    let before = widths.clone();
    match edit {
        WidthsEdit::Keep | WidthsEdit::Clear => {}
        WidthsEdit::Insert { row, at } => {
            if let Some(w) = row_mut(&mut widths, rows, row, 1) {
                let avg = w.iter().map(|&x| u32::from(x)).sum::<u32>() / w.len().max(1) as u32;
                w.insert(at.min(w.len()), (avg as u16).max(1));
            }
        }
        WidthsEdit::Remove { row, at } => {
            if let Some(w) = row_mut(&mut widths, rows, row, -1) {
                w.remove(at);
            }
        }
        WidthsEdit::Swap { row, a, b } => {
            if let Some(w) = row_mut(&mut widths, rows, row, 0) {
                w.swap(a, b);
            }
        }
        WidthsEdit::InsertRow(at) => {
            if at <= widths.len() {
                widths.insert(at, Vec::new());
            }
        }
        WidthsEdit::RemoveRow(at) => {
            if at < widths.len() {
                widths.remove(at);
            }
        }
        WidthsEdit::SwapRows(a, b) => {
            let need = a.max(b) + 1;
            if widths.len() < need {
                widths.resize(need, Vec::new());
            }
            widths.swap(a, b);
        }
    }
    if widths == before {
        return Ok(());
    }
    set_dragged_widths(app, scope, widths, true)
}

/// Row `row`'s widths, when they describe it as it was before `delta`
/// containers were added to it (removed, when negative).
fn row_mut<'w>(
    widths: &'w mut [Vec<u16>],
    rows: &Rows,
    row: usize,
    delta: isize,
) -> Option<&'w mut Vec<u16>> {
    let now = rows.get(row).map_or(0, Vec::len);
    let was = now.checked_add_signed(-delta)?;
    widths
        .get_mut(row)
        .filter(|w| !w.is_empty() && w.len() == was)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::store::Store;
    use std::path::PathBuf;

    fn app() -> (App, RepoId) {
        let store = Store::open_in_memory().unwrap();
        let rid = store
            .add_repo(std::path::Path::new("/tmp/r"), "repo", "")
            .unwrap();
        (
            App::new(store, PathBuf::from("/tmp/wsx-test")).unwrap(),
            rid,
        )
    }

    /// A one-row layout.
    fn layout(spec: &[&[&str]]) -> Rows {
        vec![
            spec.iter()
                .map(|c| c.iter().map(|s| s.to_string()).collect())
                .collect(),
        ]
    }

    #[test]
    fn opens_on_global_default_without_overrides() {
        let (app, rid) = app();
        let (scope, rows) = layout_for(&app, Some(rid));
        assert_eq!(scope, LayoutScope::Global);
        assert_eq!(rows, DetailBarConfig::default().rows);
    }

    #[test]
    fn repo_override_without_rows_still_edits_global() {
        let (mut app, rid) = app();
        app.store
            .set_repo_detail_bar_config(rid, Some(r#"{"visible": false}"#))
            .unwrap();
        app.refresh().unwrap();
        assert_eq!(layout_for(&app, Some(rid)).0, LayoutScope::Global);
    }

    #[test]
    fn global_save_keeps_other_fields() {
        let (mut app, _) = app();
        app.store
            .set_setting("detail_bar_config", r#"{"bottom_rule": false}"#)
            .unwrap();
        let l = layout(&[&["agents"], &[]]);
        save_layout(&mut app, LayoutScope::Global, &l, WidthsEdit::Keep).unwrap();
        let cfg = crate::config::detail_bar_config::resolve_global_only(&app.store);
        assert_eq!(cfg.rows, l);
        assert!(!cfg.bottom_rule);
    }

    #[test]
    fn repo_save_writes_only_the_override() {
        let (mut app, rid) = app();
        app.store
            .set_repo_detail_bar_config(
                rid,
                Some(r#"{"containers": [["processes"]], "visible": false}"#),
            )
            .unwrap();
        app.refresh().unwrap();
        let (scope, rows) = layout_for(&app, Some(rid));
        assert_eq!(scope, LayoutScope::Repo(rid));
        assert_eq!(rows, layout(&[&["processes"]]));

        let l = layout(&[&["processes", "agents"]]);
        save_layout(&mut app, scope, &l, WidthsEdit::Keep).unwrap();
        let repo = app.repos.iter().find(|r| r.id == rid).unwrap();
        let ovr: DetailBarOverride =
            serde_json::from_str(repo.detail_bar_config.as_deref().unwrap()).unwrap();
        assert_eq!(ovr.rows, Some(l));
        assert_eq!(ovr.visible, Some(false));
        assert!(
            app.store
                .get_setting("detail_bar_config")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn container_edits_reshape_matching_widths() {
        let (mut app, _) = app();
        app.dashboard.detail_widths = Some(vec![vec![30, 10, 20]]);
        let four = layout(&[&[], &[], &[], &[]]);
        save_layout(
            &mut app,
            LayoutScope::Global,
            &four,
            WidthsEdit::Insert { row: 0, at: 1 },
        )
        .unwrap();
        assert_eq!(
            app.dashboard.detail_widths,
            Some(vec![vec![30, 20, 10, 20]])
        );

        let mut three = four.clone();
        three[0].pop();
        save_layout(
            &mut app,
            LayoutScope::Global,
            &three,
            WidthsEdit::Remove { row: 0, at: 0 },
        )
        .unwrap();
        assert_eq!(app.dashboard.detail_widths, Some(vec![vec![20, 10, 20]]));

        save_layout(
            &mut app,
            LayoutScope::Global,
            &three,
            WidthsEdit::Swap { row: 0, a: 0, b: 1 },
        )
        .unwrap();
        assert_eq!(app.dashboard.detail_widths, Some(vec![vec![10, 20, 20]]));
        assert_eq!(
            app.store
                .get_setting(DetailBarConfig::WIDTHS_SETTING)
                .unwrap()
                .as_deref(),
            Some("10,20,20")
        );
    }

    #[test]
    fn repo_edits_reshape_the_repo_widths_only() {
        let (mut app, rid) = app();
        app.store
            .set_repo_detail_bar_config(rid, Some(r#"{"containers": [[], []]}"#))
            .unwrap();
        app.store
            .set_repo_detail_bar(
                rid,
                Some(r#"{"containers": [[], []]}"#),
                Some(12),
                Some("3,1"),
            )
            .unwrap();
        app.refresh().unwrap();
        app.dashboard.detail_widths = Some(vec![vec![1, 1]]);
        let scope = LayoutScope::Repo(rid);

        let three = layout(&[&[], &[], &[]]);
        save_layout(
            &mut app,
            scope,
            &three,
            WidthsEdit::Insert { row: 0, at: 2 },
        )
        .unwrap();
        assert_eq!(dragged_widths(&app, scope), Some(vec![vec![3, 1, 2]]));
        let repo = app.repos.iter().find(|r| r.id == rid).unwrap();
        assert_eq!(repo.detail_bar_widths.as_deref(), Some("3,1,2"));
        assert_eq!(repo.detail_bar_height, Some(12), "the height is kept");
        assert_eq!(app.dashboard.detail_widths, Some(vec![vec![1, 1]]));

        save_layout(&mut app, scope, &three, WidthsEdit::Clear).unwrap();
        assert_eq!(dragged_widths(&app, scope), None);
        assert_eq!(app.dashboard.detail_widths, Some(vec![vec![1, 1]]));
    }

    #[test]
    fn fork_copies_the_global_layout_and_sizes_and_drop_undoes_it() {
        let (mut app, rid) = app();
        let global = layout(&[&["agents"], &["git"]]);
        save_layout(&mut app, LayoutScope::Global, &global, WidthsEdit::Keep).unwrap();
        set_dragged_height(&mut app, LayoutScope::Global, 15, true).unwrap();
        set_dragged_widths(&mut app, LayoutScope::Global, vec![vec![2, 1]], true).unwrap();
        app.store
            .set_repo_detail_bar_config(rid, Some(r#"{"visible": false}"#))
            .unwrap();
        app.refresh().unwrap();

        assert_eq!(fork_layout(&mut app, rid).unwrap(), global);
        let repo_scope = LayoutScope::Repo(rid);
        assert_eq!(scope_of(&app, Some(rid)), repo_scope);
        assert_eq!(stored_layout(&app, repo_scope), global);
        assert_eq!(dragged_height(&app, repo_scope), Some(15));
        assert_eq!(dragged_widths(&app, repo_scope), Some(vec![vec![2, 1]]));

        // The repo's edits stay its own.
        let own = layout(&[&["processes"]]);
        save_layout(&mut app, repo_scope, &own, WidthsEdit::Clear).unwrap();
        assert_eq!(stored_layout(&app, LayoutScope::Global), global);
        assert_eq!(
            dragged_widths(&app, LayoutScope::Global),
            Some(vec![vec![2, 1]])
        );

        assert_eq!(drop_layout(&mut app, rid).unwrap(), global);
        assert_eq!(scope_of(&app, Some(rid)), LayoutScope::Global);
        let repo = app.repos.iter().find(|r| r.id == rid).unwrap();
        let ovr: DetailBarOverride =
            serde_json::from_str(repo.detail_bar_config.as_deref().unwrap()).unwrap();
        assert_eq!(ovr.visible, Some(false), "other fields are kept");
        assert_eq!(ovr.rows, None);
        assert_eq!(repo.detail_bar_height, None);
        assert_eq!(repo.detail_bar_widths, None);
    }

    #[test]
    fn the_repo_bar_drawer_field_validates_and_forgets_sizes_without_a_layout() {
        use crate::app::RepoSettingField::RepoBarConfig as Field;
        use crate::app::repo_setting::apply_repo_setting;
        let (mut app, rid) = app();
        let load = |app: &App| {
            let repos = app.store.repos().unwrap();
            repos.into_iter().find(|r| r.id == rid).unwrap()
        };
        apply_repo_setting(&mut app, rid, Field, r#"{"containers": [["m"], []]}"#).unwrap();
        app.refresh().unwrap();
        let scope = LayoutScope::RepoHeader(rid);
        set_dragged_height(&mut app, scope, 12, true).unwrap();
        set_dragged_widths(&mut app, scope, vec![vec![2, 1]], true).unwrap();
        assert_eq!(load(&app).repo_bar_height, Some(12));
        // The workspace bar's columns are untouched.
        assert_eq!(load(&app).detail_bar_config, None);
        assert_eq!(load(&app).detail_bar_height, None);

        let err = apply_repo_setting(&mut app, rid, Field, "{not json").unwrap_err();
        assert!(err.to_string().contains("repo_bar_config"), "{err}");
        assert_eq!(load(&app).repo_bar_height, Some(12));

        apply_repo_setting(&mut app, rid, Field, r#"{"bottom_rule": false}"#).unwrap();
        let r = load(&app);
        assert_eq!(
            r.repo_bar_config.as_deref(),
            Some(r#"{"bottom_rule": false}"#)
        );
        assert_eq!((r.repo_bar_height, r.repo_bar_widths), (None, None));

        apply_repo_setting(&mut app, rid, Field, "").unwrap();
        assert_eq!(load(&app).repo_bar_config, None);
    }

    #[test]
    fn the_drawer_forgets_sizes_when_the_layout_goes() {
        use crate::app::RepoSettingField::DetailBarConfig as Field;
        use crate::app::repo_setting::apply_repo_setting;
        let (mut app, rid) = app();
        let sizes = |app: &App| {
            let repo = app.store.repos().unwrap();
            let r = repo.iter().find(|r| r.id == rid).unwrap();
            (r.detail_bar_height, r.detail_bar_widths.clone())
        };
        fork_layout(&mut app, rid).unwrap();
        let scope = LayoutScope::Repo(rid);
        set_dragged_height(&mut app, scope, 13, true).unwrap();
        set_dragged_widths(&mut app, scope, vec![vec![2, 1, 1]], true).unwrap();

        // Editing a field beside the layout keeps the sizes.
        apply_repo_setting(
            &mut app,
            rid,
            Field,
            r#"{"containers": [[], [], []], "visible": true}"#,
        )
        .unwrap();
        assert_eq!(sizes(&app), (Some(13), Some("2,1,1".into())));

        // Removing the layout by hand forgets them.
        apply_repo_setting(&mut app, rid, Field, r#"{"visible": true}"#).unwrap();
        assert_eq!(sizes(&app), (None, None));

        // So does clearing the override (d in the drawer).
        app.store.set_repo_detail_bar_height(rid, Some(9)).unwrap();
        apply_repo_setting(&mut app, rid, Field, "").unwrap();
        assert_eq!(sizes(&app), (None, None));
        assert_eq!(app.store.repos().unwrap()[0].detail_bar_config, None);
    }

    #[test]
    fn fork_refuses_malformed_json_and_stays_global() {
        let (mut app, rid) = app();
        app.store
            .set_repo_detail_bar_config(rid, Some("[1, 2]"))
            .unwrap();
        app.refresh().unwrap();
        assert!(fork_layout(&mut app, rid).is_err());
        assert_eq!(scope_of(&app, Some(rid)), LayoutScope::Global);
        let repo = app.repos.iter().find(|r| r.id == rid).unwrap();
        assert_eq!(repo.detail_bar_config.as_deref(), Some("[1, 2]"));
    }

    #[test]
    fn dragging_one_size_never_clobbers_the_other() {
        let (mut app, rid) = app();
        fork_layout(&mut app, rid).unwrap();
        let scope = LayoutScope::Repo(rid);
        set_dragged_widths(&mut app, scope, vec![vec![2, 1, 1]], true).unwrap();
        // A refresh mid-drag replaces the cached repo, then the height
        // drag is released.
        set_dragged_height(&mut app, scope, 11, false).unwrap();
        app.refresh().unwrap();
        set_dragged_height(&mut app, scope, 12, true).unwrap();
        let repos = app.store.repos().unwrap();
        let repo = repos.iter().find(|r| r.id == rid).unwrap();
        assert_eq!(repo.detail_bar_height, Some(12));
        assert_eq!(repo.detail_bar_widths.as_deref(), Some("2,1,1"));
    }

    #[test]
    fn dropping_a_layout_only_override_clears_it() {
        let (mut app, rid) = app();
        fork_layout(&mut app, rid).unwrap();
        drop_layout(&mut app, rid).unwrap();
        let repo = app.repos.iter().find(|r| r.id == rid).unwrap();
        assert_eq!(repo.detail_bar_config, None);
    }

    #[test]
    fn save_keeps_fields_it_does_not_know() {
        let (mut app, _) = app();
        app.store
            .set_setting(
                "detail_bar_config",
                r#"{"bottom_rule": false, "future_field": {"x": 1}}"#,
            )
            .unwrap();
        let l = layout(&[&["agents"]]);
        save_layout(&mut app, LayoutScope::Global, &l, WidthsEdit::Keep).unwrap();
        let raw = app.store.get_setting("detail_bar_config").unwrap().unwrap();
        let v: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["future_field"]["x"], 1);
        assert_eq!(v["bottom_rule"], false);
        assert_eq!(v["containers"], serde_json::json!([["agents"]]));
    }

    #[test]
    fn malformed_stored_json_is_not_overwritten() {
        let (mut app, rid) = app();
        app.store
            .set_setting("detail_bar_config", "{not json")
            .unwrap();
        let l = layout(&[&["agents"]]);
        let err = save_layout(&mut app, LayoutScope::Global, &l, WidthsEdit::Keep).unwrap_err();
        assert!(err.to_string().contains("wsx config edit"), "{err}");
        assert_eq!(
            app.store
                .get_setting("detail_bar_config")
                .unwrap()
                .as_deref(),
            Some("{not json")
        );
        // What the editor falls back to is what the bar shows: defaults.
        assert_eq!(
            stored_layout(&app, LayoutScope::Global),
            DetailBarConfig::default().rows
        );

        app.store
            .set_repo_detail_bar_config(rid, Some("[1, 2]"))
            .unwrap();
        app.refresh().unwrap();
        assert!(save_layout(&mut app, LayoutScope::Repo(rid), &l, WidthsEdit::Keep).is_err());
    }

    #[test]
    fn invalid_known_fields_are_not_saved_over() {
        let (mut app, rid) = app();
        let l = layout(&[&["agents"]]);
        app.store
            .set_setting("detail_bar_config", r#"{"visible": "bad"}"#)
            .unwrap();
        let err = save_layout(&mut app, LayoutScope::Global, &l, WidthsEdit::Keep).unwrap_err();
        assert!(err.to_string().contains("invalid"), "{err}");
        assert_eq!(
            app.store
                .get_setting("detail_bar_config")
                .unwrap()
                .as_deref(),
            Some(r#"{"visible": "bad"}"#)
        );

        let bad = r#"{"containers": [["processes"]], "visible": "bad"}"#;
        app.store
            .set_repo_detail_bar_config(rid, Some(bad))
            .unwrap();
        app.refresh().unwrap();
        assert!(save_layout(&mut app, LayoutScope::Repo(rid), &l, WidthsEdit::Keep).is_err());
        let repo = app
            .store
            .repos()
            .unwrap()
            .into_iter()
            .find(|r| r.id == rid)
            .unwrap();
        assert_eq!(repo.detail_bar_config.as_deref(), Some(bad));
    }

    #[test]
    fn stored_layout_reads_the_repo_from_the_store() {
        let (mut app, rid) = app();
        app.refresh().unwrap();
        // The store has moved on; the cached `app.repos` hasn't.
        app.store
            .set_repo_detail_bar_config(rid, Some(r#"{"containers": [["agents"]]}"#))
            .unwrap();
        assert_eq!(
            stored_layout(&app, LayoutScope::Repo(rid)),
            layout(&[&["agents"]])
        );
    }

    #[test]
    fn clear_forgets_the_widths() {
        let (mut app, _) = app();
        app.store
            .set_setting(DetailBarConfig::WIDTHS_SETTING, "1,2")
            .unwrap();
        app.dashboard.detail_widths = Some(vec![vec![1, 2]]);
        let l = DetailBarConfig::default().rows;
        save_layout(&mut app, LayoutScope::Global, &l, WidthsEdit::Clear).unwrap();
        assert_eq!(app.dashboard.detail_widths, None);
        assert!(
            app.store
                .get_setting(DetailBarConfig::WIDTHS_SETTING)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn stale_widths_are_left_alone() {
        let (mut app, _) = app();
        app.dashboard.detail_widths = Some(vec![vec![1, 2]]);
        let l = layout(&[&[], &[], &[], &[]]);
        save_layout(
            &mut app,
            LayoutScope::Global,
            &l,
            WidthsEdit::Insert { row: 0, at: 0 },
        )
        .unwrap();
        assert_eq!(app.dashboard.detail_widths, Some(vec![vec![1, 2]]));
    }

    /// A stack saves as `rows`; back to one row, it saves as `containers`
    /// again, so versions before rows read it.
    #[test]
    fn save_switches_between_containers_and_rows() {
        let (mut app, _) = app();
        app.store
            .set_setting("detail_bar_config", r#"{"containers": [["agents"]]}"#)
            .unwrap();
        let mut l = layout(&[&["agents"]]);
        l.push(vec![vec!["processes".to_string()]]);
        save_layout(&mut app, LayoutScope::Global, &l, WidthsEdit::Keep).unwrap();
        let raw = app.store.get_setting("detail_bar_config").unwrap().unwrap();
        let v: Value = serde_json::from_str(&raw).unwrap();
        assert!(v.get("containers").is_none(), "{raw}");
        assert_eq!(
            crate::config::detail_bar_config::resolve_global_only(&app.store).rows,
            l
        );
        l.pop();
        save_layout(&mut app, LayoutScope::Global, &l, WidthsEdit::Keep).unwrap();
        let raw = app.store.get_setting("detail_bar_config").unwrap().unwrap();
        let v: Value = serde_json::from_str(&raw).unwrap();
        assert!(v.get("rows").is_none(), "{raw}");
        assert_eq!(v["containers"], serde_json::json!([["agents"]]));
    }

    #[test]
    fn row_edits_reshape_per_row_widths() {
        let (mut app, _) = app();
        app.dashboard.detail_widths = Some(vec![vec![3, 1], vec![1, 2, 3]]);
        let two = |a: usize, b: usize| -> Rows { vec![vec![Vec::new(); a], vec![Vec::new(); b]] };
        // A container added to row 1 widens only row 1.
        let l = two(2, 4);
        save_layout(
            &mut app,
            LayoutScope::Global,
            &l,
            WidthsEdit::Insert { row: 1, at: 3 },
        )
        .unwrap();
        assert_eq!(
            app.dashboard.detail_widths,
            Some(vec![vec![3, 1], vec![1, 2, 3, 2]])
        );
        // A new row on top shifts the saved rows down with their rows.
        let mut l3 = l.clone();
        l3.insert(0, vec![Vec::new()]);
        save_layout(&mut app, LayoutScope::Global, &l3, WidthsEdit::InsertRow(0)).unwrap();
        assert_eq!(
            app.dashboard.detail_widths,
            Some(vec![vec![], vec![3, 1], vec![1, 2, 3, 2]])
        );
        assert_eq!(
            app.store
                .get_setting(DetailBarConfig::WIDTHS_SETTING)
                .unwrap()
                .as_deref(),
            Some(";3,1;1,2,3,2")
        );
        save_layout(&mut app, LayoutScope::Global, &l, WidthsEdit::RemoveRow(2)).unwrap();
        save_layout(
            &mut app,
            LayoutScope::Global,
            &l,
            WidthsEdit::SwapRows(0, 1),
        )
        .unwrap();
        assert_eq!(app.dashboard.detail_widths, Some(vec![vec![3, 1]]));
    }
}
