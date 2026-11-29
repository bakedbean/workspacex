//! Load user Lua detail bar modules from `~/.config/wsx/modules` and
//! pick up edits while wsx runs: a fingerprint check of the directory
//! once a second on the housekeeping tick, as `theme_reload` does for
//! `theme.toml`.

use super::App;
use crate::ui::detail_modules::lua::UserModules;
use std::path::PathBuf;

/// Ticks between directory checks: 8 × 125 ms = 1 s.
const CHECK_EVERY_TICKS: u32 = 8;

impl App {
    /// Point the app at its modules directory and start loading what's
    /// there. Loads run on the modules' own threads; each module shows
    /// `…` until the tick picks up its result.
    pub fn set_modules_dir(&mut self, dir: PathBuf) {
        let mut modules = UserModules::new(dir);
        modules.sync(&mut self.registry);
        self.user_modules = Some(modules);
    }

    /// Called every tick: registers modules whose loads finished, and
    /// once a second rescans the directory for new, changed and deleted
    /// files. Neither step blocks on Lua or on reading module files.
    pub fn maybe_reload_modules(&mut self) {
        let Some(modules) = self.user_modules.as_mut() else {
            return;
        };
        modules.poll(&mut self.registry);
        if self.tick.is_multiple_of(CHECK_EVERY_TICKS) {
            modules.sync(&mut self.registry);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::app::App;
    use crate::data::store::Store;

    #[test]
    fn modules_load_at_start_and_reload_on_the_tick() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::new(Store::open_in_memory().unwrap(), dir.path().join("wt")).unwrap();
        let modules = dir.path().join("modules");
        std::fs::create_dir(&modules).unwrap();
        std::fs::write(
            modules.join("first.lua"),
            "return { render = function() return {} end }",
        )
        .unwrap();
        app.set_modules_dir(modules.clone());
        assert!(app.registry.get("first").is_some());

        std::fs::write(
            modules.join("second.lua"),
            "return { render = function() return {} end }",
        )
        .unwrap();
        app.tick = 1;
        app.maybe_reload_modules();
        assert!(
            app.registry.get("second").is_none(),
            "only checks once a second"
        );
        app.tick = 8;
        app.maybe_reload_modules();
        assert!(app.registry.get("second").is_some());
    }
}
