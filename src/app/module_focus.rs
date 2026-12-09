//! Keyboard focus on interactive detail bar modules: Lua modules with
//! an `actions` table. Tab moves focus through them between the
//! workspace list and the reply input (a repo header's bar has no reply
//! input, so there Tab goes on to the PM pane, or back to the list); while one has focus, keys
//! move its cursor over selectable lines and run its actions.
//!
//! See `docs/superpowers/specs/2026-11-29-lua-module-actions-design.md`.

use super::{App, SelectionTarget, SharedApp};
use crate::ui::PaneFocus;
use crate::ui::detail_modules::lua::ActionKey;
use crate::ui::detail_modules::{BarTarget, cursor_index};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Clone, PartialEq)]
enum FocusStop {
    Dashboard,
    Module(String),
    Reply,
    Pm,
}

/// How long a module notice stays in the footer.
const NOTICE_MS: u64 = 5_000;

impl App {
    /// What the shown detail bar is for: the selected workspace, or the
    /// selected repo header (whose bar shows only once it has modules).
    pub(crate) fn bar_target(&self) -> Option<BarTarget> {
        if let Some(SelectionTarget::Workspace(ws)) = self.selected_target() {
            return Some(BarTarget::Workspace(ws));
        }
        self.bar_repo_header().map(BarTarget::Repo)
    }

    /// Ids of the interactive modules the selection's detail bar shows
    /// (a workspace's, or a repo header's), row by row, left to right and
    /// top to bottom. Empty when nothing with a bar is selected, the bar
    /// is hidden, or it only shows the reply row (a short focus view). A
    /// container the bar didn't draw last time (its row dropped for lack
    /// of height, or hidden by the narrow collapse) offers no stop: its
    /// module can't show focus. A module that doesn't fit the bar offers
    /// none either: it draws only a note there.
    pub(crate) fn interactive_modules(&self) -> Vec<String> {
        let Some(target) = self.bar_target() else {
            return Vec::new();
        };
        let cfg = crate::app::render::resolve_dashboard_detail_cfg(self);
        if !cfg.visible {
            return Vec::new();
        }
        let drawn = |slot: usize| {
            self.detail_drawn_slots
                .as_ref()
                .is_none_or(|d| d.get(slot).copied().unwrap_or(true))
        };
        let mut ids: Vec<String> = Vec::new();
        let visible = cfg
            .containers()
            .enumerate()
            .filter(|(slot, _)| drawn(*slot))
            .flat_map(|(_, c)| c);
        for id in visible {
            // A module placed twice is one Tab stop: focus is by id, so a
            // second stop would find the first again and trap Tab.
            if !ids.contains(id)
                && self
                    .registry
                    .get(id)
                    .is_some_and(|m| !m.actions().is_empty() && m.scope().fits(target.kind()))
            {
                ids.push(id.clone());
            }
        }
        ids
    }

    /// The dashboard's Tab stops in order: the list, the bar's
    /// interactive modules, the reply input (workspace bar only), then
    /// the PM pane when shown. Shift+Tab walks the same ring backwards.
    fn focus_stops(&self) -> Vec<FocusStop> {
        let mut stops = vec![FocusStop::Dashboard];
        stops.extend(
            self.interactive_modules()
                .into_iter()
                .map(FocusStop::Module),
        );
        let is_workspace = matches!(self.selected_target(), Some(SelectionTarget::Workspace(_)));
        if is_workspace && crate::app::render::resolve_dashboard_detail_cfg(self).visible {
            stops.push(FocusStop::Reply);
        }
        if self.pm_visible {
            stops.push(FocusStop::Pm);
        }
        stops
    }

    /// Move focus one Tab stop forward or back. A focus that's no longer
    /// a stop (its module left the bar) counts as the list.
    pub(crate) fn cycle_focus(&mut self, forward: bool) {
        let stops = self.focus_stops();
        let cur = match self.focus {
            PaneFocus::Dashboard => None,
            PaneFocus::DetailModule => self.detail_module_focus.clone().map(FocusStop::Module),
            PaneFocus::DetailBarReply => Some(FocusStop::Reply),
            PaneFocus::ProjectManager => Some(FocusStop::Pm),
        };
        let i = cur
            .and_then(|c| stops.iter().position(|s| *s == c))
            .unwrap_or(0);
        let n = stops.len();
        let next = if forward {
            (i + 1) % n
        } else {
            (i + n - 1) % n
        };
        self.detail_module_focus = None;
        self.focus = match stops[next].clone() {
            FocusStop::Dashboard => PaneFocus::Dashboard,
            FocusStop::Module(id) => {
                self.detail_module_focus = Some(id);
                PaneFocus::DetailModule
            }
            FocusStop::Reply => PaneFocus::DetailBarReply,
            FocusStop::Pm => PaneFocus::ProjectManager,
        };
    }

    /// Send focus back to the workspace list when the focused module
    /// can't take keys any more: the bar is hidden, the selection has no
    /// bar, or the module left the layout or lost its actions.
    pub(crate) fn settle_module_focus(&mut self, detail_visible: bool) {
        if !matches!(self.focus, PaneFocus::DetailModule) {
            return;
        }
        let still = detail_visible
            && self
                .detail_module_focus
                .as_ref()
                .is_some_and(|id| self.interactive_modules().contains(id));
        if !still {
            self.focus = PaneFocus::Dashboard;
            self.detail_module_focus = None;
        }
    }

    pub(crate) fn set_module_notice(&mut self, msg: String) {
        let until = crate::util::time::now_ms_u64() + NOTICE_MS;
        self.module_notice = Some((msg, until));
    }

    /// The module notice to show in the footer, if one is still live.
    pub fn module_notice(&self, now_ms: u64) -> Option<&str> {
        self.module_notice
            .as_ref()
            .filter(|(_, until)| now_ms < *until)
            .map(|(m, _)| m.as_str())
    }
}

/// Handle a key while a module has focus. Returns `false` for keys the
/// dashboard should handle instead (Ctrl and Alt chords); every other
/// key is consumed, so a stray letter can't start a dashboard command.
pub(crate) fn handle_key(app: &mut App, shared: &SharedApp, k: KeyEvent) -> bool {
    if k.modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        return false;
    }
    let Some(target) = app.bar_target() else {
        app.focus = PaneFocus::Dashboard;
        return true;
    };
    let Some(id) = app.detail_module_focus.clone() else {
        app.focus = PaneFocus::Dashboard;
        return true;
    };
    match k.code {
        KeyCode::Esc => {
            app.focus = PaneFocus::Dashboard;
            app.detail_module_focus = None;
            return true;
        }
        KeyCode::Tab | KeyCode::BackTab => {
            app.cycle_focus(k.code == KeyCode::Tab);
            return true;
        }
        _ => {}
    }
    let Some(module) = app.registry.get(&id) else {
        app.focus = PaneFocus::Dashboard;
        return true;
    };
    let lines = module.selectable(target);
    let cur = cursor_index(&lines, app.module_cursor.get(&id).map(String::as_str));
    let last = lines.len().saturating_sub(1);
    let moved = match k.code {
        KeyCode::Char('j') | KeyCode::Down => cur.map(|i| (i + 1).min(last)),
        KeyCode::Char('k') | KeyCode::Up => cur.map(|i| i.saturating_sub(1)),
        KeyCode::Char('g') | KeyCode::Home => cur.map(|_| 0),
        KeyCode::Char('G') | KeyCode::End => cur.map(|_| last),
        code => {
            let key = match code {
                KeyCode::Enter => ActionKey::Enter,
                KeyCode::Char(c) => ActionKey::Char(c),
                _ => return true,
            };
            if !module.actions().iter().any(|a| a.key == key) {
                return true;
            }
            // No selectable line: nothing to act on.
            let Some(i) = cur else {
                return true;
            };
            match module.invoke(target, key, &lines[i].1) {
                Ok(Some(effect)) => {
                    crate::app::module_effect::run(app, shared, target, &id, effect)
                }
                Ok(None) => {}
                Err(e) => {
                    let msg = format!("{id}: {e}");
                    app.set_module_notice(msg);
                }
            }
            return true;
        }
    };
    if let Some(i) = moved {
        app.module_cursor.insert(id, lines[i].1.clone());
    }
    true
}
