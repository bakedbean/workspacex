//! Keyboard focus on interactive detail bar modules: Lua modules with
//! an `actions` table. Tab moves focus through them between the
//! workspace list and the reply input; while one has focus, keys move
//! its cursor over selectable lines and run its actions.
//!
//! See `docs/superpowers/specs/2026-11-29-lua-module-actions-design.md`.

use super::{App, SelectionTarget};
use crate::ui::PaneFocus;
use crate::ui::detail_modules::cursor_index;
use crate::ui::detail_modules::lua::ActionKey;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// How long a module notice stays in the footer.
const NOTICE_MS: u64 = 5_000;

impl App {
    /// Ids of the interactive modules the selected workspace's detail
    /// bar shows, row by row, left to right and top to bottom. Empty
    /// when the selection isn't a workspace, the bar is hidden, or it
    /// only shows the reply row (repo focus). A container the bar didn't
    /// draw last time (its row dropped for lack of height, or hidden by
    /// the narrow collapse) offers no stop: its module can't show focus.
    pub(crate) fn interactive_modules(&self) -> Vec<String> {
        if !matches!(self.selected_target(), Some(SelectionTarget::Workspace(_)))
            || self.dashboard.focused_repo.is_some()
        {
            return Vec::new();
        }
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
                    .is_some_and(|m| !m.actions().is_empty())
            {
                ids.push(id.clone());
            }
        }
        ids
    }

    /// Focus the first interactive module after `after` (or the first
    /// one when `after` is `None`). Returns whether one took focus.
    pub(crate) fn focus_module_after(&mut self, after: Option<&str>) -> bool {
        let ids = self.interactive_modules();
        let next = match after {
            None => ids.first(),
            Some(cur) => ids
                .iter()
                .position(|id| id == cur)
                .and_then(|i| ids.get(i + 1)),
        };
        match next.cloned() {
            Some(id) => {
                self.detail_module_focus = Some(id);
                self.focus = PaneFocus::DetailModule;
                true
            }
            None => false,
        }
    }

    /// Send focus back to the workspace list when the focused module
    /// can't take keys any more: the bar is hidden, the selection isn't
    /// a workspace, or the module left the layout or lost its actions.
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
pub(crate) fn handle_key(app: &mut App, k: KeyEvent) -> bool {
    if k.modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        return false;
    }
    let Some(SelectionTarget::Workspace(ws)) = app.selected_target() else {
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
        KeyCode::Tab => {
            if !app.focus_module_after(Some(&id)) {
                app.detail_module_focus = None;
                app.focus = PaneFocus::DetailBarReply;
            }
            return true;
        }
        _ => {}
    }
    let Some(module) = app.registry.get(&id) else {
        app.focus = PaneFocus::Dashboard;
        return true;
    };
    let target = crate::ui::detail_modules::BarTarget::Workspace(ws);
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
            if let Err(e) = module.invoke(target, key, &lines[i].1) {
                let msg = format!("{id}: {e}");
                app.set_module_notice(msg);
            }
            return true;
        }
    };
    if let Some(i) = moved {
        app.module_cursor.insert(id, lines[i].1.clone());
    }
    true
}
