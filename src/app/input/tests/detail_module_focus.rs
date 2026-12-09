//! Keyboard focus on interactive Lua detail bar modules.

use super::*;
use crate::app::input::tests::common::shared_app;
use crate::data::store::{NewWorkspace, Store, WorkspaceState};
use crate::ui::PaneFocus;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const TICKETS: &str = r#"
return {
  title = "TICKETS",
  interval = 3600,
  render = function(ctx)
    return {
      "open tickets",
      { id = "t1", "first ticket" },
      { id = "t2", "second ticket" },
      { id = "t3", "third ticket" },
    }
  end,
  actions = {
    enter = { label = "start", run = function(ctx, id) error("ran " .. id) end },
  },
}
"#;

const PLAIN: &str = r#"return { render = function() return { { id = "x", "plain" } } end }"#;

fn press(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn screen(term: &Terminal<TestBackend>) -> String {
    let buf = term.backend().buffer();
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// An app with one selected workspace, the modules `tickets` (with an
/// action) and `plain` (without) loaded, and a bar laid out as
/// `[plain, tickets] [agents]`.
struct Fixture {
    app: App,
    term: Terminal<TestBackend>,
    _dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let store = Store::open_in_memory().unwrap();
        let repo_id = store
            .add_repo(std::path::Path::new("/tmp/r"), "repo", "")
            .unwrap();
        let id = store
            .insert_workspace(&NewWorkspace {
                repo_id,
                name: "alpha",
                branch: "repo/alpha",
                worktree_path: std::path::Path::new("/tmp/wsx-test/alpha"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        store
            .set_workspace_state(id, WorkspaceState::Ready)
            .unwrap();
        store
            .set_setting(
                "detail_bar_config",
                r#"{"containers": [["plain", "tickets"], ["agents"]]}"#,
            )
            .unwrap();
        let mut app = App::new(store, PathBuf::from("/tmp/wsx-test")).unwrap();
        app.dashboard.folded.insert(repo_id.0 as u64, false);
        let idx = app
            .selectable
            .iter()
            .position(|t| matches!(t, SelectionTarget::Workspace(_)))
            .unwrap();
        app.select_index(idx);

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tickets.lua"), TICKETS).unwrap();
        std::fs::write(dir.path().join("plain.lua"), PLAIN).unwrap();
        app.set_modules_dir(dir.path().to_path_buf());
        let term = Terminal::new(TestBackend::new(120, 50)).unwrap();
        let mut fx = Self {
            app,
            term,
            _dir: dir,
        };
        // Wait for both loads, then for `tickets` to render once.
        fx.until(|fx| {
            fx.app
                .registry
                .get("tickets")
                .is_some_and(|m| !m.actions().is_empty())
                && fx.app.registry.get("plain").is_some()
        });
        fx.until(|fx| screen(&fx.term).contains("third ticket"));
        fx
    }

    fn draw(&mut self) {
        let app = &mut self.app;
        self.term
            .draw(|f| crate::app::render::draw_for_test(f, app))
            .unwrap();
    }

    /// Poll loads and draw until `done`.
    fn until(&mut self, done: impl Fn(&Self) -> bool) {
        self.until_with(done, |_| {});
    }

    /// [`until`](Self::until), running `each` on the app every round.
    fn until_with(&mut self, done: impl Fn(&Self) -> bool, mut each: impl FnMut(&mut App)) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            each(&mut self.app);
            self.app
                .user_modules
                .as_mut()
                .unwrap()
                .poll(&mut self.app.registry);
            self.draw();
            if done(self) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out (focus {:?}, notice {:?}):\n{}",
                self.app.focus,
                self.app.module_notice,
                screen(&self.term)
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    async fn key(&mut self, code: KeyCode) {
        dispatch_key(&mut self.app, &shared_app(), press(code))
            .await
            .unwrap();
    }

    /// Whether `text` is drawn in the selected-line style.
    fn highlighted(&self, text: &str) -> bool {
        let sel = self.app.theme.selected_style();
        let buf = self.term.backend().buffer();
        let s = screen(&self.term);
        let (y, line) = s
            .lines()
            .enumerate()
            .find(|(_, l)| l.contains(text))
            .unwrap_or_else(|| panic!("{text:?} not on screen:\n{s}"));
        let x = line[..line.find(text).unwrap()].chars().count() as u16;
        let cell = &buf[(x, y as u16)];
        sel.bg.is_some_and(|bg| cell.bg == bg)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tab_focuses_interactive_modules_before_the_reply_input() {
    let mut fx = Fixture::new();
    fx.key(KeyCode::Tab).await;
    assert!(matches!(fx.app.focus, PaneFocus::DetailModule));
    // `plain` has no actions, so it's skipped.
    assert_eq!(fx.app.detail_module_focus.as_deref(), Some("tickets"));
    fx.draw();
    let s = screen(&fx.term);
    assert!(s.contains("TICKETS  ⏎ start · esc"), "{s}");

    fx.key(KeyCode::Tab).await;
    assert!(matches!(fx.app.focus, PaneFocus::DetailBarReply));
    assert_eq!(fx.app.detail_module_focus, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_module_placed_twice_is_one_tab_stop() {
    let mut fx = Fixture::new();
    fx.app
        .store
        .set_setting(
            "detail_bar_config",
            r#"{"containers": [["tickets"], ["agents", "tickets"]]}"#,
        )
        .unwrap();
    fx.key(KeyCode::Tab).await;
    assert_eq!(fx.app.detail_module_focus.as_deref(), Some("tickets"));
    fx.key(KeyCode::Tab).await;
    assert!(matches!(fx.app.focus, PaneFocus::DetailBarReply));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_selected_line_scrolls_into_view_below_another_module() {
    let mut fx = Fixture::new();
    std::fs::write(
        fx._dir.path().join("long.lua"),
        r#"return {
            interval = 3600,
            render = function()
                local t = {}
                for i = 1, 60 do t[i] = { id = "r" .. i, "row " .. i .. " end" } end
                return t
            end,
            actions = { enter = function() end },
        }"#,
    )
    .unwrap();
    fx.app
        .store
        .set_setting(
            "detail_bar_config",
            r#"{"containers": [["plain", "long"]]}"#,
        )
        .unwrap();
    let modules = fx.app.user_modules.as_mut().unwrap();
    modules.sync(&mut fx.app.registry);
    fx.until(|fx| screen(&fx.term).contains("row 1 end"));
    fx.key(KeyCode::Tab).await;
    assert_eq!(fx.app.detail_module_focus.as_deref(), Some("long"));
    fx.key(KeyCode::Char('G')).await;
    fx.draw();
    assert!(fx.highlighted("row 60 end"), "{}", screen(&fx.term));
    fx.key(KeyCode::Char('g')).await;
    fx.draw();
    assert!(fx.highlighted("row 1 end"), "{}", screen(&fx.term));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn j_and_k_move_over_selectable_lines_only() {
    let mut fx = Fixture::new();
    fx.key(KeyCode::Tab).await;
    fx.draw();
    assert!(fx.highlighted("first ticket"));
    assert!(!fx.highlighted("open tickets"));
    fx.key(KeyCode::Char('j')).await;
    fx.key(KeyCode::Down).await;
    fx.key(KeyCode::Char('j')).await;
    assert_eq!(
        fx.app.module_cursor.get("tickets").map(String::as_str),
        Some("t3")
    );
    fx.draw();
    assert!(fx.highlighted("third ticket"));
    assert!(!fx.highlighted("first ticket"));
    fx.key(KeyCode::Char('k')).await;
    fx.key(KeyCode::Char('g')).await;
    assert_eq!(
        fx.app.module_cursor.get("tickets").map(String::as_str),
        Some("t1")
    );
    fx.key(KeyCode::Char('G')).await;
    assert_eq!(
        fx.app.module_cursor.get("tickets").map(String::as_str),
        Some("t3")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn other_keys_are_swallowed_and_esc_returns_focus() {
    let mut fx = Fixture::new();
    fx.key(KeyCode::Tab).await;
    // `n` would open the new-workspace form on the dashboard.
    fx.key(KeyCode::Char('n')).await;
    assert!(fx.app.modal.is_none());
    assert!(matches!(fx.app.focus, PaneFocus::DetailModule));
    fx.key(KeyCode::Esc).await;
    assert!(matches!(fx.app.focus, PaneFocus::Dashboard));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failing_action_shows_its_error_in_the_footer() {
    let mut fx = Fixture::new();
    let shared = std::sync::Arc::new(tokio::sync::Mutex::new(
        App::new(
            Store::open_in_memory().unwrap(),
            PathBuf::from("/tmp/wsx-test"),
        )
        .unwrap(),
    ));
    fx.key(KeyCode::Tab).await;
    fx.key(KeyCode::Char('j')).await;
    fx.key(KeyCode::Enter).await;
    fx.until_with(
        |fx| screen(&fx.term).contains("tickets: tickets.lua:14: ran t2"),
        |app| app.handle_module_events(&shared),
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn focus_returns_to_the_list_when_the_module_leaves_the_layout() {
    let mut fx = Fixture::new();
    fx.key(KeyCode::Tab).await;
    fx.app
        .store
        .set_setting("detail_bar_config", r#"{"containers": [["agents"]]}"#)
        .unwrap();
    fx.draw();
    assert!(matches!(fx.app.focus, PaneFocus::Dashboard));
}

/// A module in a row the bar has no height for offers no Tab stop, and
/// loses focus when its row drops out; dragging the bar taller brings
/// the stop back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_row_dropped_for_height_offers_no_tab_stop() {
    let mut fx = Fixture::new();
    // Tickets focused in the one-row layout first.
    fx.key(KeyCode::Tab).await;
    assert_eq!(fx.app.detail_module_focus.as_deref(), Some("tickets"));
    // Seven rows of `plain` above `tickets`: more 3-line rows than the
    // bar's automatic height (at most `max_rows`) has room for.
    let mut rows = vec![r#"[["plain"]]"#; 7];
    rows.push(r#"[["tickets"]]"#);
    let cfg = format!(r#"{{"rows": [{}]}}"#, rows.join(", "));
    fx.app.store.set_setting("detail_bar_config", &cfg).unwrap();
    fx.draw();
    fx.draw();
    assert!(!screen(&fx.term).contains("TICKETS"));
    assert!(matches!(fx.app.focus, PaneFocus::Dashboard));
    fx.key(KeyCode::Tab).await;
    assert!(matches!(fx.app.focus, PaneFocus::DetailBarReply));
    fx.key(KeyCode::Esc).await;

    // A bar dragged tall enough for every row shows it again.
    fx.app.dashboard.detail_height = Some(30);
    fx.draw();
    assert!(screen(&fx.term).contains("TICKETS"));
    fx.app.focus = PaneFocus::Dashboard;
    fx.key(KeyCode::Tab).await;
    assert_eq!(fx.app.detail_module_focus.as_deref(), Some("tickets"));
}

const REPO_TICKETS: &str = r#"
return {
  title = "REPO TICKETS",
  scope = "repo",
  interval = 3600,
  render = function(ctx)
    return {
      ctx.kind .. " " .. ctx.repo.name .. " has " .. #ctx.workspaces,
      { id = "r1", "repo ticket one" },
      { id = "r2", "repo ticket two" },
    }
  end,
  actions = {
    enter = { label = "go", run = function(ctx, id) error("ran " .. ctx.kind .. " " .. id) end },
  },
}
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repo_header_bar_takes_focus_and_runs_actions_with_the_repo_ctx() {
    let mut fx = Fixture::new();
    std::fs::write(fx._dir.path().join("repo_tickets.lua"), REPO_TICKETS).unwrap();
    let modules = fx.app.user_modules.as_mut().unwrap();
    modules.sync(&mut fx.app.registry);
    let repo = fx.app.repos[0].id;
    fx.app
        .store
        .set_repo_bar_config(
            repo,
            Some(r#"{"containers": [["repo_tickets"], ["tickets"]]}"#),
        )
        .unwrap();
    fx.app.refresh().unwrap();
    let idx = fx
        .app
        .selectable
        .iter()
        .position(|t| *t == SelectionTarget::Repo(repo))
        .unwrap();
    fx.app.select_index(idx);
    fx.until(|fx| screen(&fx.term).contains("repo ticket two"));
    let s = screen(&fx.term);
    assert!(s.contains("repo repo has 1"), "{s}");
    // `tickets` is a workspace module: it only leaves a note here.
    assert!(s.contains("only for workspaces"), "{s}");

    fx.key(KeyCode::Tab).await;
    assert!(matches!(fx.app.focus, PaneFocus::DetailModule));
    assert_eq!(fx.app.detail_module_focus.as_deref(), Some("repo_tickets"));
    fx.key(KeyCode::Char('j')).await;
    fx.draw();
    assert!(fx.highlighted("repo ticket two"));

    let shared = std::sync::Arc::new(tokio::sync::Mutex::new(
        App::new(
            Store::open_in_memory().unwrap(),
            PathBuf::from("/tmp/wsx-test"),
        )
        .unwrap(),
    ));
    fx.key(KeyCode::Enter).await;
    fx.until_with(
        |fx| screen(&fx.term).contains("ran repo r2"),
        |app| app.handle_module_events(&shared),
    );

    // Past the last module there is no reply input: back to the list,
    // or on to the PM pane when it shows.
    fx.app.pm_visible = false;
    fx.key(KeyCode::Tab).await;
    assert!(matches!(fx.app.focus, PaneFocus::Dashboard));
    assert_eq!(fx.app.detail_module_focus, None);
    fx.app.pm_visible = true;
    fx.key(KeyCode::Tab).await;
    assert!(matches!(fx.app.focus, PaneFocus::DetailModule));
    fx.key(KeyCode::Tab).await;
    assert!(matches!(fx.app.focus, PaneFocus::ProjectManager));
    // Shift+Tab from PM skips the reply input a repo bar doesn't have.
    fx.key(KeyCode::BackTab).await;
    assert_eq!(fx.app.detail_module_focus.as_deref(), Some("repo_tickets"));
    fx.key(KeyCode::BackTab).await;
    assert!(matches!(fx.app.focus, PaneFocus::Dashboard));
}

const BOTH: &str = r#"
return {
  title = "BOTH",
  scope = "both",
  interval = 3600,
  render = function(ctx)
    local who = ctx.kind == "repo" and ctx.repo.name or ctx.workspace.name
    return { { id = ctx.kind, "for " .. ctx.kind .. " " .. who } }
  end,
  actions = {
    enter = function(ctx, id) error("ran " .. ctx.kind .. " " .. id) end,
  },
}
"#;

/// A module that fits both bars renders, and acts, for whichever bar it
/// is in, with separate state for each.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_both_scoped_module_follows_the_bar_it_is_in() {
    let mut fx = Fixture::new();
    std::fs::write(fx._dir.path().join("both.lua"), BOTH).unwrap();
    let modules = fx.app.user_modules.as_mut().unwrap();
    modules.sync(&mut fx.app.registry);
    let repo = fx.app.repos[0].id;
    fx.app
        .store
        .set_setting("detail_bar_config", r#"{"containers": [["both"]]}"#)
        .unwrap();
    fx.app
        .store
        .set_repo_bar_config(repo, Some(r#"{"containers": [["both"]]}"#))
        .unwrap();
    fx.app.refresh().unwrap();
    fx.until(|fx| screen(&fx.term).contains("for workspace alpha"));

    let header = fx
        .app
        .selectable
        .iter()
        .position(|t| *t == SelectionTarget::Repo(repo))
        .unwrap();
    fx.app.select_index(header);
    fx.until(|fx| screen(&fx.term).contains("for repo repo"));
    assert!(!screen(&fx.term).contains("for workspace alpha"));

    let shared = std::sync::Arc::new(tokio::sync::Mutex::new(
        App::new(
            Store::open_in_memory().unwrap(),
            PathBuf::from("/tmp/wsx-test"),
        )
        .unwrap(),
    ));
    fx.key(KeyCode::Tab).await;
    assert_eq!(fx.app.detail_module_focus.as_deref(), Some("both"));
    fx.key(KeyCode::Enter).await;
    fx.until_with(
        |fx| screen(&fx.term).contains("ran repo repo"),
        |app| app.handle_module_events(&shared),
    );
    fx.key(KeyCode::Esc).await;

    // Back on the workspace, its own render (and action) is used.
    let ws = fx
        .app
        .selectable
        .iter()
        .position(|t| matches!(t, SelectionTarget::Workspace(_)))
        .unwrap();
    fx.app.select_index(ws);
    fx.until(|fx| screen(&fx.term).contains("for workspace alpha"));
    fx.key(KeyCode::Tab).await;
    assert_eq!(fx.app.detail_module_focus.as_deref(), Some("both"));
    fx.key(KeyCode::Enter).await;
    fx.until_with(
        |fx| screen(&fx.term).contains("ran workspace workspace"),
        |app| app.handle_module_events(&shared),
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shift_tab_walks_the_tab_stops_backwards() {
    let mut fx = Fixture::new();
    fx.app.pm_visible = true;
    // List → PM, wrapping backwards.
    fx.key(KeyCode::BackTab).await;
    assert!(matches!(fx.app.focus, PaneFocus::ProjectManager));
    fx.key(KeyCode::BackTab).await;
    assert!(matches!(fx.app.focus, PaneFocus::DetailBarReply));
    fx.key(KeyCode::BackTab).await;
    assert!(matches!(fx.app.focus, PaneFocus::DetailModule));
    assert_eq!(fx.app.detail_module_focus.as_deref(), Some("tickets"));
    fx.key(KeyCode::BackTab).await;
    assert!(matches!(fx.app.focus, PaneFocus::Dashboard));
    assert_eq!(fx.app.detail_module_focus, None);
}
