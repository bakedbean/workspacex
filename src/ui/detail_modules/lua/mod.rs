//! User-defined detail bar modules written in Lua, loaded from
//! `~/.config/wsx/modules/*.lua`.
//!
//! See `docs/superpowers/specs/2026-11-28-lua-detail-modules-design.md`.

mod context;
mod runtime;
mod spans;
mod worker;

use super::{BarTarget, DetailContext, DetailModule, ModuleScope, Registry, RepoContext};
use context::Snapshot;
use ratatui::text::{Line, Span};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use worker::{Loading, Worker};

pub use runtime::{ActionDef, ActionKey, CreateRequest, ModuleRequest};
pub use worker::ModuleEvent;

/// How long a file may take to load before it is shown as failed. The
/// Lua part is cut off by the runtime's load budget well before this;
/// this catches a load stuck outside Lua.
const LOAD_TIMEOUT: Duration = Duration::from_secs(5);

/// A loaded Lua module.
#[derive(Debug)]
pub struct LuaModule {
    id: String,
    title: String,
    description: String,
    interval: Duration,
    actions: Vec<ActionDef>,
    scope: ModuleScope,
    worker: Worker,
}

impl DetailModule for LuaModule {
    fn reads_repo_workspaces(&self) -> bool {
        true
    }

    fn actions(&self) -> &[ActionDef] {
        &self.actions
    }
    fn scope(&self) -> ModuleScope {
        self.scope
    }
    fn selectable(&self, target: BarTarget) -> Vec<(usize, String)> {
        self.worker.selectable(target)
    }
    fn invoke(
        &self,
        target: BarTarget,
        key: ActionKey,
        id: &str,
    ) -> Result<Option<crate::ui::detail_modules::ModuleEffect>, String> {
        // Lua's requests go through the worker's outbox instead.
        self.worker.invoke(target, key, id).map(|()| None)
    }
    fn repo_lines_and_ids(
        &self,
        ctx: &RepoContext<'_>,
        width: u16,
    ) -> (Vec<Line<'static>>, Vec<(usize, String)>) {
        let fingerprint = context::repo_fingerprint(ctx);
        let cached = self.worker.view(
            BarTarget::Repo(ctx.repo.id),
            width,
            fingerprint,
            self.interval,
            || Snapshot::from_repo_ctx(ctx),
        );
        outcome_lines(cached.map(|c| c.outcome), width, ctx.theme)
    }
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
        self.lines_and_ids(ctx, width).0
    }
    fn lines_and_ids(
        &self,
        ctx: &DetailContext<'_>,
        width: u16,
    ) -> (Vec<Line<'static>>, Vec<(usize, String)>) {
        // `view` holds its lock only to copy the entry out; styling
        // happens here, unlocked. The fingerprint is cheap (no
        // allocation) and lets a change in the dashboard's data trigger a
        // render before `interval` is up.
        let fingerprint = context::fingerprint(ctx);
        let cached = self.worker.view(
            BarTarget::Workspace(ctx.workspace.id),
            width,
            fingerprint,
            self.interval,
            || Snapshot::from_ctx(ctx),
        );
        outcome_lines(cached.map(|c| c.outcome), width, ctx.theme)
    }
}

/// A cached render as lines and selectable ids: `…` while the first
/// render runs, the error when it failed.
fn outcome_lines(
    outcome: Option<worker::Outcome>,
    width: u16,
    theme: &crate::ui::theme::Theme,
) -> (Vec<Line<'static>>, Vec<(usize, String)>) {
    match outcome {
        None => (loading_lines(theme), Vec::new()),
        Some(Ok(r)) => (spans::to_lines(&r.body, theme), r.ids.clone()),
        Some(Err(msg)) => (error_lines(&msg, width, theme), Vec::new()),
    }
}

/// A module file that is still loading (`error: None`) or failed to
/// load. It stays in the registry so the module keeps its place in the
/// bar and the layout editor, and a load error shows instead of the
/// module silently disappearing.
#[derive(Debug)]
pub struct PlaceholderModule {
    id: String,
    title: String,
    description: String,
    error: Option<String>,
}

impl PlaceholderModule {
    fn loading(id: &str, path: &Path) -> Self {
        Self {
            id: id.to_string(),
            title: id.to_uppercase(),
            description: format!("loading {}", path.display()),
            error: None,
        }
    }

    fn broken(id: &str, path: &Path, error: String) -> Self {
        tracing::warn!(path = %path.display(), error = %error, "lua detail module failed to load");
        Self {
            id: id.to_string(),
            title: id.to_uppercase(),
            description: format!("failed to load {}", path.display()),
            error: Some(error),
        }
    }
}

impl DetailModule for PlaceholderModule {
    fn id(&self) -> &str {
        &self.id
    }
    /// The file's scope isn't known until it loads; show the placeholder
    /// (and its load error) in either bar.
    fn scope(&self) -> ModuleScope {
        ModuleScope::Both
    }
    fn repo_lines_and_ids(
        &self,
        ctx: &RepoContext<'_>,
        width: u16,
    ) -> (Vec<Line<'static>>, Vec<(usize, String)>) {
        let lines = match &self.error {
            None => loading_lines(ctx.theme),
            Some(e) => error_lines(e, width, ctx.theme),
        };
        (lines, Vec::new())
    }
    fn title(&self) -> &str {
        &self.title
    }
    fn description(&self) -> &str {
        &self.description
    }
    fn lines(&self, ctx: &DetailContext<'_>, width: u16) -> Vec<Line<'static>> {
        match &self.error {
            None => loading_lines(ctx.theme),
            Some(e) => error_lines(e, width, ctx.theme),
        }
    }
}

fn loading_lines(theme: &crate::ui::theme::Theme) -> Vec<Line<'static>> {
    vec![Line::from(Span::styled("…", theme.dim_style()))]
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

/// Read a module file. Runs on the module's thread, so a slow
/// filesystem can't stall the UI.
fn read_source(path: &Path) -> Result<String, String> {
    let meta =
        std::fs::metadata(path).map_err(|e| format!("can't read {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > runtime::MAX_SOURCE {
        return Err(format!(
            "{} is larger than {} KiB",
            path.display(),
            runtime::MAX_SOURCE / 1024
        ));
    }
    std::fs::read_to_string(path).map_err(|e| format!("can't read {}: {e}", path.display()))
}

type Fingerprint = (SystemTime, u64);

fn fingerprint(path: &Path) -> Option<Fingerprint> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

#[derive(Debug)]
struct Tracked {
    fingerprint: Option<Fingerprint>,
    /// The id this file holds in the registry, or `None` when it was
    /// skipped because its id was taken.
    id: Option<String>,
    /// A load in progress. Its result replaces whatever the file has
    /// registered now (a placeholder, or the previous version of the
    /// module, which keeps running until then).
    loading: Option<Loading>,
}

/// The user modules directory and what has been loaded from it.
///
/// Nothing here runs Lua or reads module files on the calling (UI)
/// thread: [`sync`](Self::sync) only lists the directory and stats files,
/// then starts loads on the modules' own threads, and
/// [`poll`](Self::poll) collects finished loads without blocking.
#[derive(Debug)]
pub struct UserModules {
    dir: PathBuf,
    files: HashMap<PathBuf, Tracked>,
    /// Every module's thread sends its actions' requests here.
    events_tx: std::sync::mpsc::Sender<ModuleEvent>,
    events_rx: std::sync::mpsc::Receiver<ModuleEvent>,
}

impl UserModules {
    pub fn new(dir: PathBuf) -> Self {
        let (events_tx, events_rx) = std::sync::mpsc::channel();
        Self {
            dir,
            files: HashMap::new(),
            events_tx,
            events_rx,
        }
    }

    /// What modules' actions asked for since the last call. Never blocks.
    pub fn take_events(&self) -> Vec<ModuleEvent> {
        self.events_rx.try_iter().collect()
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Bring `reg` in line with the directory: start loading new and
    /// changed files, and unregister modules whose file is gone. A file
    /// whose id is taken (by a built-in or another file) is skipped and
    /// logged, and picked up later if the id frees up. When the directory
    /// can't be read (other than not existing), nothing changes. Returns
    /// whether the registry changed.
    pub fn sync(&mut self, reg: &mut Registry) -> bool {
        let mut present: Vec<PathBuf> = match std::fs::read_dir(&self.dir) {
            Ok(rd) => rd
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "lua") && p.is_file())
                .collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                tracing::warn!(dir = %self.dir.display(), error = %e, "can't read lua modules directory");
                return false;
            }
        };
        present.sort();
        let mut changed = false;

        // Removals first, so an id a deleted file held is free for
        // another file below in the same pass.
        let gone: Vec<PathBuf> = self
            .files
            .keys()
            .filter(|p| !present.contains(p))
            .cloned()
            .collect();
        for path in gone {
            if let Some(Tracked { id: Some(id), .. }) = self.files.remove(&path) {
                reg.unregister(&id);
                tracing::info!(id = %id, "lua detail module removed");
                changed = true;
            }
        }

        for path in present {
            let fp = fingerprint(&path);
            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy())
                .unwrap_or_default();
            let id = id_from_stem(&stem);
            let ours = self
                .files
                .get(&path)
                .is_some_and(|t| t.id.as_deref() == Some(id.as_str()));
            let taken = !ours && (id.is_empty() || reg.contains(&id));
            if let Some(t) = self.files.get(&path) {
                // Unchanged, and either loaded or still blocked: nothing
                // to do. A skipped file whose id freed up falls through.
                if t.fingerprint == fp && (t.id.is_some() || taken) {
                    continue;
                }
            }
            if taken {
                tracing::warn!(
                    path = %path.display(),
                    id = %id,
                    "lua detail module skipped: its id is already taken"
                );
                self.files.insert(
                    path,
                    Tracked {
                        fingerprint: fp,
                        id: None,
                        loading: None,
                    },
                );
                continue;
            }
            if !ours {
                reg.register(Box::new(PlaceholderModule::loading(&id, &path)));
                changed = true;
            }
            let read_path = path.clone();
            let loading =
                Worker::start(&id, move || read_source(&read_path), self.events_tx.clone());
            self.files.insert(
                path,
                Tracked {
                    fingerprint: fp,
                    id: Some(id),
                    loading: Some(loading),
                },
            );
        }
        changed
    }

    /// Register the modules whose loads have finished, and show loads
    /// that have run past [`LOAD_TIMEOUT`] as failed. Never blocks.
    /// Returns whether the registry changed.
    pub fn poll(&mut self, reg: &mut Registry) -> bool {
        let mut changed = false;
        for (path, t) in self.files.iter_mut() {
            let (Some(loading), Some(id)) = (&t.loading, &t.id) else {
                continue;
            };
            let module: Box<dyn DetailModule> = match loading.poll() {
                Some(Ok((def, worker))) => {
                    tracing::info!(id = %id, "lua detail module loaded");
                    Box::new(LuaModule {
                        id: id.clone(),
                        title: def.title.unwrap_or_else(|| id.to_uppercase()),
                        description: def.description,
                        interval: def.interval,
                        actions: def.actions,
                        scope: def.scope,
                        worker,
                    })
                }
                Some(Err(e)) => Box::new(PlaceholderModule::broken(id, path, e)),
                None if loading.elapsed() > LOAD_TIMEOUT => Box::new(PlaceholderModule::broken(
                    id,
                    path,
                    "the module took too long to load".into(),
                )),
                None => continue,
            };
            // Replacing a module drops its old worker, which ends that
            // thread once any render in progress finishes.
            reg.register(module);
            t.loading = None;
            changed = true;
        }
        changed
    }

    /// Whether any load is still in progress.
    #[cfg(test)]
    fn loading(&self) -> bool {
        self.files.values().any(|t| t.loading.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::detail_modules::register_builtins;
    use crate::ui::detail_modules::tests_helpers::stub_context;
    use std::time::Instant;

    /// Sync, then poll until every load has finished.
    fn settle(um: &mut UserModules, reg: &mut Registry) {
        um.sync(reg);
        let deadline = Instant::now() + Duration::from_secs(10);
        while um.loading() {
            um.poll(reg);
            assert!(Instant::now() < deadline, "loads never finished");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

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

    const OK: &str = "return { render = function() return {} end }";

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
        settle(&mut um, &mut reg);
        assert_eq!(reg.get("hello").unwrap().title(), "HI");
        assert_eq!(body(&reg, "hello"), ["one"]);
        assert_eq!(reg.ids().count(), 1);
        // Nothing changed: nothing reloads.
        assert!(!um.sync(&mut reg));
        assert!(!um.loading());

        // A changed file (different length) reloads; the old version
        // stays registered until the new one is ready.
        std::fs::write(
            &file,
            r#"return { title = "HI", render = function() return { "two!" } end }"#,
        )
        .unwrap();
        um.sync(&mut reg);
        assert_eq!(reg.get("hello").unwrap().title(), "HI");
        settle(&mut um, &mut reg);
        assert_eq!(body(&reg, "hello"), ["two!"]);

        std::fs::remove_file(&file).unwrap();
        assert!(um.sync(&mut reg));
        assert!(reg.get("hello").is_none());
    }

    #[test]
    fn sync_never_waits_on_slow_loads() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a", "b", "c"] {
            std::fs::write(dir.path().join(format!("{name}.lua")), "while true do end").unwrap();
        }
        let mut reg = Registry::new();
        let mut um = UserModules::new(dir.path().to_path_buf());
        let started = Instant::now();
        assert!(um.sync(&mut reg));
        um.poll(&mut reg);
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "sync blocked for {:?}",
            started.elapsed()
        );
        // Placeholders hold the ids while the loads run.
        assert_eq!(body_now(&reg, "a"), ["…"]);
        settle(&mut um, &mut reg);
        for id in ["a", "b", "c"] {
            let lines = body(&reg, id);
            assert!(lines.concat().contains("too long"), "{lines:?}");
        }
    }

    fn body_now(reg: &Registry, id: &str) -> Vec<String> {
        reg.get(id)
            .unwrap()
            .lines(&stub_context(), 40)
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn a_broken_file_registers_its_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("oops.lua"), "return {").unwrap();
        let mut reg = Registry::new();
        settle(&mut UserModules::new(dir.path().to_path_buf()), &mut reg);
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
        // Deleting the skipped file must not unregister the built-in,
        // and forgets the file.
        std::fs::remove_file(dir.path().join("git.lua")).unwrap();
        um.sync(&mut reg);
        assert!(reg.get("git").is_some());
        assert!(um.files.is_empty());
    }

    #[test]
    fn a_skipped_file_takes_over_when_the_id_frees_up() {
        let dir = tempfile::tempdir().unwrap();
        // Both normalise to `a_b`; `a-b.lua` sorts first and wins.
        std::fs::write(dir.path().join("a-b.lua"), OK).unwrap();
        std::fs::write(
            dir.path().join("a_b.lua"),
            r#"return { title = "SECOND", render = function() return {} end }"#,
        )
        .unwrap();
        let mut reg = Registry::new();
        let mut um = UserModules::new(dir.path().to_path_buf());
        settle(&mut um, &mut reg);
        assert_eq!(reg.get("a_b").unwrap().title(), "A_B");

        std::fs::remove_file(dir.path().join("a-b.lua")).unwrap();
        settle(&mut um, &mut reg);
        assert_eq!(reg.get("a_b").unwrap().title(), "SECOND");
        assert_eq!(um.files.len(), 1);
    }

    #[test]
    fn a_missing_directory_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let mut reg = Registry::new();
        assert!(!UserModules::new(dir.path().join("nope")).sync(&mut reg));
        assert_eq!(reg.ids().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_directory_keeps_the_modules() {
        use std::os::unix::fs::PermissionsExt;
        // Root ignores directory permissions.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let modules = dir.path().join("modules");
        std::fs::create_dir(&modules).unwrap();
        std::fs::write(modules.join("keep.lua"), OK).unwrap();
        let mut reg = Registry::new();
        let mut um = UserModules::new(modules.clone());
        settle(&mut um, &mut reg);
        assert!(reg.get("keep").is_some());

        std::fs::set_permissions(&modules, std::fs::Permissions::from_mode(0o000)).unwrap();
        let changed = um.sync(&mut reg);
        std::fs::set_permissions(&modules, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!changed);
        assert!(reg.get("keep").is_some());
    }
}
