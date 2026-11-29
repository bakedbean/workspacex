//! User-defined detail bar modules written in Lua, loaded from
//! `~/.config/wsx/modules/*.lua`.
//!
//! See `docs/superpowers/specs/2026-11-28-lua-detail-modules-design.md`.

mod context;
mod runtime;
mod spans;
mod worker;

use super::{DetailContext, DetailModule, Registry};
use context::Snapshot;
use ratatui::text::{Line, Span};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use worker::Worker;

/// A loaded Lua module.
#[derive(Debug)]
pub struct LuaModule {
    id: String,
    title: String,
    description: String,
    interval: Duration,
    worker: Worker,
}

impl DetailModule for LuaModule {
    fn id(&self) -> &str {
        &self.id
    }
    fn title(&self) -> &str {
        &self.title
    }
    fn description(&self) -> &str {
        &self.description
    }
    fn lines(&self, ctx: &DetailContext<'_>, width: u16) -> Vec<Line<'static>> {
        self.worker.view(
            ctx.workspace.id,
            width,
            self.interval,
            || Snapshot::from_ctx(ctx),
            |entry| match entry.map(|e| &e.outcome) {
                None => vec![Line::from(Span::styled("…", ctx.theme.dim_style()))],
                Some(Ok(body)) => spans::to_lines(body, ctx.theme),
                Some(Err(msg)) => error_lines(msg, width, ctx.theme),
            },
        )
    }
}

/// A module file that failed to load. It stays in the registry so the
/// error shows in the bar and the layout editor rather than the module
/// silently disappearing.
#[derive(Debug)]
pub struct BrokenModule {
    id: String,
    title: String,
    description: String,
    error: String,
}

impl DetailModule for BrokenModule {
    fn id(&self) -> &str {
        &self.id
    }
    fn title(&self) -> &str {
        &self.title
    }
    fn description(&self) -> &str {
        &self.description
    }
    fn lines(&self, ctx: &DetailContext<'_>, width: u16) -> Vec<Line<'static>> {
        error_lines(&self.error, width, ctx.theme)
    }
}

/// `msg` in the error style, hard-wrapped to `width` (the container
/// doesn't wrap).
fn error_lines(msg: &str, width: u16, theme: &crate::ui::theme::Theme) -> Vec<Line<'static>> {
    let text = format!("error: {msg}");
    let chars: Vec<char> = text.chars().collect();
    chars
        .chunks(usize::from(width.max(1)))
        .map(|c| {
            Line::from(Span::styled(
                c.iter().collect::<String>(),
                theme.err_style(),
            ))
        })
        .collect()
}

/// A module id from a file stem: lowercase, with anything outside
/// `[a-z0-9_]` turned into `_` (so `ci-status.lua` is `ci_status`).
pub fn id_from_stem(stem: &str) -> String {
    stem.chars()
        .map(|c| {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Load the module file at `path` as module `id`.
pub fn load_file(path: &Path, id: &str) -> Box<dyn DetailModule> {
    let fallback_title = id.to_uppercase();
    let broken = |error: String| -> Box<dyn DetailModule> {
        tracing::warn!(path = %path.display(), error = %error, "lua detail module failed to load");
        Box::new(BrokenModule {
            id: id.to_string(),
            title: fallback_title.clone(),
            description: format!("failed to load {}", path.display()),
            error,
        })
    };
    let source = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => return broken(format!("can't read {}: {e}", path.display())),
    };
    match Worker::spawn(id, source) {
        Ok((def, worker)) => Box::new(LuaModule {
            id: id.to_string(),
            title: def.title.unwrap_or_else(|| fallback_title.clone()),
            description: def.description,
            interval: def.interval,
            worker,
        }),
        Err(e) => broken(e),
    }
}

type Fingerprint = (SystemTime, u64);

fn fingerprint(path: &Path) -> Option<Fingerprint> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

#[derive(Debug)]
struct Loaded {
    fingerprint: Option<Fingerprint>,
    /// The id this file registered, or `None` when it was skipped
    /// because its id was taken.
    id: Option<String>,
}

/// The user modules directory and what has been loaded from it.
#[derive(Debug)]
pub struct UserModules {
    dir: PathBuf,
    files: HashMap<PathBuf, Loaded>,
}

impl UserModules {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            files: HashMap::new(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Bring `reg` in line with the directory: load new files, reload
    /// changed ones, and unregister modules whose file is gone. A file
    /// whose id is already taken (by a built-in or another file) is
    /// skipped and logged. Returns whether anything changed.
    pub fn sync(&mut self, reg: &mut Registry) -> bool {
        let mut present: Vec<PathBuf> = std::fs::read_dir(&self.dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| p.extension().is_some_and(|x| x == "lua") && p.is_file())
                    .collect()
            })
            .unwrap_or_default();
        present.sort();
        let mut changed = false;

        let gone: Vec<PathBuf> = self
            .files
            .keys()
            .filter(|p| !present.contains(p))
            .cloned()
            .collect();
        for path in gone {
            if let Some(Loaded { id: Some(id), .. }) = self.files.remove(&path) {
                reg.unregister(&id);
                tracing::info!(id = %id, "lua detail module removed");
                changed = true;
            }
        }

        for path in present {
            let fp = fingerprint(&path);
            if self.files.get(&path).is_some_and(|l| l.fingerprint == fp) {
                continue;
            }
            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy())
                .unwrap_or_default();
            let id = id_from_stem(&stem);
            let ours = self
                .files
                .get(&path)
                .is_some_and(|l| l.id.as_deref() == Some(id.as_str()));
            if !ours && (id.is_empty() || reg.contains(&id)) {
                tracing::warn!(
                    path = %path.display(),
                    id = %id,
                    "lua detail module skipped: its id is already taken"
                );
                self.files.insert(
                    path,
                    Loaded {
                        fingerprint: fp,
                        id: None,
                    },
                );
                continue;
            }
            // Replacing the module drops its old worker, which ends that
            // thread once any render in progress finishes.
            reg.register(load_file(&path, &id));
            tracing::info!(id = %id, "lua detail module loaded");
            self.files.insert(
                path,
                Loaded {
                    fingerprint: fp,
                    id: Some(id),
                },
            );
            changed = true;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::detail_modules::register_builtins;
    use crate::ui::detail_modules::tests_helpers::stub_context;
    use std::time::Instant;

    fn body(reg: &Registry, id: &str) -> Vec<String> {
        let ctx = stub_context();
        let m = reg.get(id).expect("module registered");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let lines: Vec<String> = m
                .lines(&ctx, 40)
                .iter()
                .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
                .collect();
            if lines != ["…"] {
                return lines;
            }
            assert!(Instant::now() < deadline, "module never rendered");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn ids_come_from_file_stems() {
        assert_eq!(id_from_stem("ci-status"), "ci_status");
        assert_eq!(id_from_stem("Todo_2"), "todo_2");
    }

    #[test]
    fn sync_loads_reloads_and_removes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("hello.lua");
        std::fs::write(
            &file,
            r#"return { title = "HI", render = function() return { "one" } end }"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("notes.txt"), "ignored").unwrap();

        let mut reg = Registry::new();
        let mut um = UserModules::new(dir.path().to_path_buf());
        assert!(um.sync(&mut reg));
        assert_eq!(reg.get("hello").unwrap().title(), "HI");
        assert_eq!(body(&reg, "hello"), ["one"]);
        // Nothing changed: nothing reloads.
        assert!(!um.sync(&mut reg));

        // A changed file (different length) reloads.
        std::fs::write(
            &file,
            r#"return { title = "HI", render = function() return { "two!" } end }"#,
        )
        .unwrap();
        assert!(um.sync(&mut reg));
        assert_eq!(body(&reg, "hello"), ["two!"]);

        std::fs::remove_file(&file).unwrap();
        assert!(um.sync(&mut reg));
        assert!(reg.get("hello").is_none());
    }

    #[test]
    fn a_broken_file_registers_its_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("oops.lua"), "return {").unwrap();
        let mut reg = Registry::new();
        UserModules::new(dir.path().to_path_buf()).sync(&mut reg);
        let lines = body(&reg, "oops");
        assert!(lines[0].starts_with("error: "), "{lines:?}");
        assert_eq!(reg.get("oops").unwrap().title(), "OOPS");
    }

    #[test]
    fn builtin_ids_are_not_overridden() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("git.lua"),
            r#"return { title = "MINE", render = function() return {} end }"#,
        )
        .unwrap();
        let mut reg = Registry::new();
        register_builtins(&mut reg);
        let mut um = UserModules::new(dir.path().to_path_buf());
        assert!(!um.sync(&mut reg));
        assert_eq!(reg.get("git").unwrap().title(), "GIT");
        // Deleting the skipped file must not unregister the built-in.
        std::fs::remove_file(dir.path().join("git.lua")).unwrap();
        um.sync(&mut reg);
        assert!(reg.get("git").is_some());
    }

    #[test]
    fn a_missing_directory_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = Registry::new();
        assert!(!UserModules::new(dir.path().join("nope")).sync(&mut reg));
        assert_eq!(reg.ids().count(), 0);
    }
}
