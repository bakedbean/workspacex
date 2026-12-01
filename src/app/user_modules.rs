//! Load user Lua detail bar modules from `~/.config/wsx/modules` and
//! pick up edits while wsx runs: a fingerprint check of the directory
//! once a second on the housekeeping tick, as `theme_reload` does for
//! `theme.toml`.

use super::{App, SharedApp};
use crate::ui::detail_modules::lua::{CreateRequest, ModuleEvent, UserModules};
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

impl App {
    /// What modules' actions asked for since the last call.
    fn take_module_events(&mut self) -> Vec<ModuleEvent> {
        self.user_modules
            .as_ref()
            .map(UserModules::take_events)
            .unwrap_or_default()
    }

    /// Called every tick: carry out what modules' actions asked for.
    /// Failed actions show in the footer; workspace creates start in the
    /// background, as from the new-workspace form; opens attach at once.
    pub fn handle_module_events(&mut self, shared: &SharedApp) {
        for ev in self.take_module_events() {
            match ev {
                ModuleEvent::ActionFailed { module, error } => {
                    self.set_module_notice(format!("{module}: {error}"));
                }
                ModuleEvent::Open { module, repo, name } => {
                    open_module_workspace(self, &module, &repo, &name);
                }
                ModuleEvent::Create {
                    module,
                    repo,
                    request,
                } => {
                    if let Err(e) = start_module_create(self, shared, &repo, request) {
                        self.set_module_notice(format!("{module}: {e}"));
                    }
                }
            }
        }
    }
}

/// Carry out a module's `wsx.open_workspace`: attach to the workspace, as
/// Enter on its row does, or say in the footer that it's gone. Selecting
/// its row is best effort: a filter or folded repo can leave it unlisted.
pub(crate) fn open_module_workspace(app: &mut App, module: &str, repo: &str, name: &str) {
    let id = app
        .repos
        .iter()
        .find(|r| r.name == repo)
        .and_then(|r| {
            app.workspaces
                .iter()
                .find(|(rid, w)| *rid == r.id && w.name == name)
        })
        .map(|(_, w)| w.id);
    let Some(id) = id else {
        app.set_module_notice(format!("{module}: no workspace named '{name}' in {repo}"));
        return;
    };
    app.select_workspace_by_name(repo, name);
    if let Err(e) = crate::app::session::attach_workspace(app, id) {
        app.set_module_notice(format!("{module}: couldn't open '{name}': {e}"));
    }
}

fn user_message(e: crate::error::Error) -> String {
    match e {
        crate::error::Error::UserInput(msg) => msg,
        other => other.to_string(),
    }
}

/// Start creating the workspace a module's `wsx.create_workspace` asked
/// for. Checks what it can at once and returns those errors; the git
/// check of the name and the create run in a task, which reports its own
/// errors in the footer. The prompt is queued with the row, so the primary
/// agent can start on it while setup is still running; on success the new
/// workspace is selected.
fn start_module_create(
    app: &mut App,
    shared: &SharedApp,
    repo_name: &str,
    req: CreateRequest,
) -> Result<(), String> {
    let repo = app
        .repos
        .iter()
        .find(|r| r.name == repo_name)
        .cloned()
        .ok_or_else(|| format!("wsx.create_workspace: no repo named '{repo_name}'"))?;
    let tags = crate::data::tags::normalize_all(&req.tags).map_err(user_message)?;
    let name = req
        .name
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty());
    if let Some(n) = &name {
        let taken = app
            .store
            .workspaces(repo.id)
            .map(|rows| rows.iter().any(|w| &w.name == n))
            .unwrap_or(false);
        if taken {
            return Err(format!("a workspace named '{n}' already exists"));
        }
    }
    // Settle the name now (rather than in the task) so a duplicate
    // request can be refused before either create starts.
    let final_name = name.clone().unwrap_or_else(crate::util::names::generate);
    let pending = (repo.id, final_name.clone());
    if !app.module_creates.insert(pending.clone()) {
        return Err(format!("workspace '{final_name}' is already being created"));
    }
    let prefix =
        crate::data::repo::resolve_branch_prefix(&repo, &app.store).map_err(user_message)?;
    let agent = crate::pty::session::AgentKind::from_store(&app.store);
    let base = app.worktree_base.clone();
    let shared = shared.clone();
    let prompt = req.prompt;
    tokio::spawn(async move {
        // A name the user (module) chose may not be one git accepts, or
        // its branch may exist; say why rather than leave a failed row.
        if name.is_some() {
            let checked =
                crate::data::workspace::validate_name_with_prefix(&repo.path, &prefix, &final_name)
                    .await;
            if let Err(e) = checked {
                let mut g = shared.lock().await;
                g.module_creates.remove(&pending);
                g.set_module_notice(user_message(e));
                return;
            }
        }
        let create_gen = shared.lock().await.alloc_create_gen();
        let repo_id = repo.id;
        let result = crate::data::workspace::create_with_app(
            shared.clone(),
            repo,
            Some(final_name.clone()),
            &tags,
            base,
            false,
            false,
            agent,
            prompt
                .as_deref()
                .map(|body| crate::data::workspace::StarterPrompt { body, from: None }),
            crate::data::progress::SetupProgress::shared(),
            tokio_util::sync::CancellationToken::new(),
        )
        .await;
        {
            let mut g = shared.lock().await;
            g.module_creates.remove(&pending);
            // Say why every failed create failed. Reconcile only reports
            // one with no row, and judges that by name, so it can't tell
            // this attempt from another with the same name.
            match &result {
                Ok(_) | Err(crate::error::Error::Cancelled) => {}
                Err(e) => g.set_module_notice(format!(
                    "couldn't create workspace '{final_name}': {}",
                    match e {
                        crate::error::Error::UserInput(msg) => msg.clone(),
                        other => other.to_string(),
                    }
                )),
            }
        }
        crate::app::reconcile_create_result(shared, create_gen, repo_id, final_name, result).await;
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{open_module_workspace, start_module_create};
    use crate::app::{App, SelectionTarget};
    use crate::data::store::Store;
    use crate::ui::detail_modules::lua::CreateRequest;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use tokio::sync::Mutex;

    fn git_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.email", "t@e"],
            &["config", "user.name", "t"],
            &["commit", "--allow-empty", "-q", "-m", "init"],
        ] {
            assert!(
                std::process::Command::new("git")
                    .current_dir(dir.path())
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        dir
    }

    /// A shared app with the git repo `demo`.
    async fn shared_app(repo: &std::path::Path, base: &std::path::Path) -> crate::app::SharedApp {
        let store = Store::open_in_memory().unwrap();
        crate::data::repo::add(&store, repo, "demo", "wsx")
            .await
            .unwrap();
        Arc::new(Mutex::new(App::new(store, base.to_path_buf()).unwrap()))
    }

    async fn wait_until(app: &crate::app::SharedApp, done: impl Fn(&App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if done(&*app.lock().await) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_module_create_tags_selects_and_queues_the_prompt() {
        let repo = git_repo();
        let base = tempfile::tempdir().unwrap();
        let app = shared_app(repo.path(), base.path()).await;
        {
            let mut g = app.lock().await;
            start_module_create(
                &mut g,
                &app,
                "demo",
                CreateRequest {
                    name: Some("cs-42".into()),
                    tags: vec!["Support".into()],
                    prompt: Some("look at ticket 42".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        wait_until(&app, |g| {
            g.store
                .undelivered_messages()
                .unwrap()
                .iter()
                .any(|m| m.body == "look at ticket 42")
        })
        .await;
        let g = app.lock().await;
        let ws = g
            .store
            .workspaces(g.repos[0].id)
            .unwrap()
            .into_iter()
            .find(|w| w.name == "cs-42")
            .expect("workspace created");
        assert_eq!(
            ws.tags.iter().map(|t| &**t).collect::<Vec<_>>(),
            ["support"]
        );
        assert!(g.next_mail_drain_ms.is_some(), "delivery is scheduled");
        // Selected once reconciled.
        drop(g);
        wait_until(&app, |g| {
            g.selected_target() == Some(SelectionTarget::Workspace(ws.id))
        })
        .await;
    }

    /// The demo repo's setup script waits for `gate` to exist.
    async fn gated_app(
        repo: &std::path::Path,
        base: &std::path::Path,
        gate: &std::path::Path,
        base_branch: Option<&str>,
    ) -> crate::app::SharedApp {
        let store = Store::open_in_memory().unwrap();
        store.set_setting("mcp_mirror", "off").unwrap();
        let id = crate::data::repo::add(&store, repo, "demo", "wsx")
            .await
            .unwrap();
        let script = format!("while [ ! -f '{}' ]; do sleep 0.05; done", gate.display());
        store.set_repo_setup_script(id, Some(&script)).unwrap();
        store.set_repo_base_branch(id, base_branch).unwrap();
        Arc::new(Mutex::new(App::new(store, base.to_path_buf()).unwrap()))
    }

    fn queued(g: &App, body: &str) -> Option<crate::data::messages::AgentMessage> {
        let all = g.store.undelivered_messages().unwrap();
        all.into_iter().find(|m| m.body == body)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_module_prompt_is_delivered_while_setup_still_runs() {
        let home = tempfile::tempdir().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        env.set("HOME", home.path());
        env.set(
            "WSX_CLAUDE_BIN",
            crate::test_support::cat_ignore_args_path(),
        );
        let repo = git_repo();
        let base = tempfile::tempdir().unwrap();
        let gate = home.path().join("gate");
        let app = gated_app(repo.path(), base.path(), &gate, None).await;
        let req = CreateRequest {
            name: Some("cs-8".into()),
            prompt: Some("look at ticket 8".into()),
            ..Default::default()
        };
        start_module_create(&mut *app.lock().await, &app, "demo", req).unwrap();

        let setup_running = |g: &App| {
            g.store.workspaces(g.repos[0].id).unwrap().iter().any(|w| {
                w.name == "cs-8" && w.setup_status == crate::data::store::SetupStatus::Running
            })
        };
        // Queued while setup runs, not after it.
        wait_until(&app, |g| {
            setup_running(g) && queued(g, "look at ticket 8").is_some()
        })
        .await;
        let msg = queued(&*app.lock().await, "look at ticket 8").unwrap();
        let (id, target) = (msg.id, msg.target_agent_id);
        // Delivered once the worktree exists, setup still running.
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            {
                let mut g = app.lock().await;
                g.apply_delivery_outcomes();
                let row = g.store.message_by_id(id).unwrap().unwrap();
                if row.delivered_at.is_some() {
                    assert!(row.drop_reason.is_none(), "{:?}", row.drop_reason);
                    assert!(setup_running(&g), "setup must still be running");
                    break;
                }
                g.drain_agent_messages();
                // `cat` never draws a composer to wait for.
                if let Some(sess) = g.session_for(target) {
                    sess.assume_booted
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            assert!(Instant::now() < deadline, "timed out");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        std::fs::write(&gate, "").unwrap();
        wait_until(&app, |g| g.module_creates.is_empty()).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_module_create_drops_its_prompt() {
        let home = tempfile::tempdir().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        env.set("HOME", home.path());
        env.set("WSX_CLAUDE_BIN", "/nonexistent/wsx-test-bin-does-not-exist");
        let repo = git_repo();
        let base = tempfile::tempdir().unwrap();
        // A base branch that doesn't exist fails the create after the row
        // (and its prompt) exist, before any worktree does.
        let gate = home.path().join("gate");
        let app = gated_app(repo.path(), base.path(), &gate, Some("no-such-base")).await;
        let req = CreateRequest {
            name: Some("cs-9".into()),
            prompt: Some("look at ticket 9".into()),
            ..Default::default()
        };
        start_module_create(&mut *app.lock().await, &app, "demo", req).unwrap();
        wait_until(&app, |g| g.module_creates.is_empty()).await;

        let mut g = app.lock().await;
        let ws = g.store.workspaces(g.repos[0].id).unwrap();
        assert_eq!(ws[0].state, crate::data::store::WorkspaceState::Failed);
        let id = queued(&g, "look at ticket 9")
            .expect("queued with the row")
            .id;
        g.drain_agent_messages();
        let row = g.store.message_by_id(id).unwrap().unwrap();
        assert_eq!(
            row.drop_reason.as_deref(),
            Some(crate::app::messaging::DROP_WORKTREE_MISSING)
        );
    }

    #[tokio::test]
    async fn opening_a_missing_workspace_says_so() {
        let repo = git_repo();
        let base = tempfile::tempdir().unwrap();
        let app = shared_app(repo.path(), base.path()).await;
        let mut g = app.lock().await;
        open_module_workspace(&mut g, "prs", "demo", "pr-12");
        assert_eq!(
            g.module_notice(0),
            Some("prs: no workspace named 'pr-12' in demo")
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_second_create_for_the_same_name_is_refused_while_the_first_runs() {
        let repo = git_repo();
        let base = tempfile::tempdir().unwrap();
        let app = shared_app(repo.path(), base.path()).await;
        let req = || CreateRequest {
            name: Some("cs-7".into()),
            ..Default::default()
        };
        {
            let mut g = app.lock().await;
            start_module_create(&mut g, &app, "demo", req()).unwrap();
            let e = start_module_create(&mut g, &app, "demo", req()).unwrap_err();
            assert!(e.contains("already being created"), "{e}");
        }
        wait_until(&app, |g| g.module_creates.is_empty()).await;
        let g = app.lock().await;
        let n = g
            .store
            .workspaces(g.repos[0].id)
            .unwrap()
            .iter()
            .filter(|w| w.name == "cs-7")
            .count();
        assert_eq!(n, 1);
        assert!(g.module_notice(0).is_none(), "{:?}", g.module_notice);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn bad_module_creates_are_refused_with_a_reason() {
        let repo = git_repo();
        let base = tempfile::tempdir().unwrap();
        let app = shared_app(repo.path(), base.path()).await;
        let mut g = app.lock().await;
        let req = |name: &str, tag: &str| CreateRequest {
            name: Some(name.into()),
            tags: vec![tag.into()],
            ..Default::default()
        };
        let e = start_module_create(&mut g, &app, "nope", req("a", "x")).unwrap_err();
        assert!(e.contains("no repo named 'nope'"), "{e}");
        let e = start_module_create(&mut g, &app, "demo", req("a", "not a tag!")).unwrap_err();
        assert!(e.contains("invalid tag"), "{e}");

        // A name git refuses is caught by the background check.
        start_module_create(&mut g, &app, "demo", req("bad..name", "x")).unwrap();
        drop(g);
        wait_until(&app, |g| {
            g.module_notice(0)
                .is_some_and(|n| n.contains("not a valid git branch name"))
        })
        .await;
        let g = app.lock().await;
        assert!(g.store.workspaces(g.repos[0].id).unwrap().is_empty());
    }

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
