//! `wsx mobile`: a phone-sized view of this host's repos, workspaces and
//! agent chats, for driving wsx over ssh from a mobile terminal (Termius,
//! Blink, …).
//!
//! It is a separate process from the dashboard and never takes over its
//! agents. It reads the store and the agents' transcripts directly, and
//! everything it sends — a prompt, a keystroke, a new workspace's task —
//! goes through the `agent_messages` inbox that the running dashboard
//! drains, so it works alongside a dashboard already running on the host
//! (in tmux, say), for direct and tmux-shared workspaces alike.

pub mod data;
pub mod detail;
pub mod state;
pub mod view;

use crate::config::Dirs;
use crate::data::store::Store;
use crate::error::Result;
use futures::StreamExt;
use state::{Effect, Mobile, Screen};
use std::time::{Duration, Instant};

/// How often lists, the transcript and the queue are re-read.
const REFRESH: Duration = Duration::from_millis(1500);
/// How long a toast stays up.
const TOAST_FOR: Duration = Duration::from_secs(4);

/// This host's name, for the header: which machine am I driving?
fn host_name() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .or_else(|| {
            std::process::Command::new("hostname")
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        })
        .map(|h| h.trim().split('.').next().unwrap_or("").to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "localhost".into())
}

/// Pids of running dashboards, and whether each answered the `caps` query.
type CapsCache = std::collections::HashMap<u32, bool>;

/// Re-read everything the current screen shows.
fn refresh(m: &mut Mobile, store: &Store, caps: &mut CapsCache) {
    let dashboard = crate::app::ipc::dashboard_caps(caps);
    match data::load(store, dashboard) {
        Ok(snap) => m.set_snapshot(snap),
        Err(e) => m.toast = Some(format!("refresh failed: {e}")),
    }
    refresh_chat(m, store);
}

/// Re-read the open chat's transcript, queue and screen.
fn refresh_chat(m: &mut Mobile, store: &Store) {
    let Screen::Chat(ws) = m.screen else {
        return;
    };
    let Some(row) = m.snap.workspace(ws).cloned() else {
        return;
    };
    m.feed.refresh(&row);
    if let Some(agent) = m.agent {
        m.queued = data::undelivered_to(store, agent);
        m.screen_text = data::capture_screen(&row, agent);
    }
}

/// Gather the selected workspace's detail module data in the background,
/// unless a gather is already running: its result lands on `tx`, and
/// [`land_detail`] starts the next one if the selection moved meanwhile.
fn kick_detail(
    m: &Mobile,
    store: &Store,
    registry: &crate::ui::detail_modules::Registry,
    busy: &mut bool,
    tx: &tokio::sync::mpsc::UnboundedSender<Option<detail::DetailData>>,
) {
    if *busy {
        return;
    }
    let Some(ws) = m.selected_workspace() else {
        return;
    };
    let Some(facts) = detail::Facts::load(store, ws, registry, crate::util::time::now_ms()) else {
        return;
    };
    let prev = m.detail.clone().filter(|d| d.id() == ws);
    *busy = true;
    let tx = tx.clone();
    spawn_reporting(detail::refresh(facts, prev), tx);
}

/// Run `work` in a task of its own and send what it returns, or `None`
/// when it panics, so whoever waits on `tx` always hears back.
fn spawn_reporting<T: Send + 'static>(
    work: impl std::future::Future<Output = T> + Send + 'static,
    tx: tokio::sync::mpsc::UnboundedSender<Option<T>>,
) {
    tokio::spawn(async move {
        let _ = tx.send(tokio::spawn(work).await.ok());
    });
}

/// Show a finished gather if it's still for the selected workspace.
fn land_detail(m: &mut Mobile, d: detail::DetailData) {
    if m.selected_workspace() == Some(d.id()) {
        m.detail = Some(d);
    }
}

/// What a background `wsx workspace create` reports.
type CreateResult = std::result::Result<(String, String), String>;

/// Run `wsx workspace create` as a child, so its setup script runs exactly as
/// it does from a shell and a slow setup never freezes the screen.
fn spawn_create(
    repo: String,
    name: Option<String>,
    prompt: String,
    yolo: bool,
    tx: tokio::sync::mpsc::UnboundedSender<CreateResult>,
) {
    tokio::spawn(async move {
        let result = async {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let mut cmd = tokio::process::Command::new(exe);
            cmd.args(["workspace", "create", &repo]);
            if let Some(n) = &name {
                cmd.args(["--name", n]);
            }
            if yolo {
                cmd.arg("--yolo");
            }
            cmd.args(["--prompt", &prompt]);
            cmd.stdin(std::process::Stdio::null());
            let out = cmd.output().await.map_err(|e| e.to_string())?;
            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            if !out.status.success() {
                let err = String::from_utf8_lossy(&out.stderr);
                let last = err
                    .lines()
                    .rfind(|l| !l.trim().is_empty())
                    .unwrap_or("create failed")
                    .trim()
                    .to_string();
                return Err(last);
            }
            parse_created(&stdout).ok_or_else(|| "created, but could not find it".to_string())
        }
        .await;
        let _ = tx.send(result);
    });
}

/// `(repo, slug)` from `created workspace <repo>/<slug> at <path>`.
fn parse_created(stdout: &str) -> Option<(String, String)> {
    let line = stdout
        .lines()
        .find_map(|l| l.strip_prefix("created workspace "))?;
    let target = line.split(" at ").next()?;
    let (repo, slug) = target.rsplit_once('/')?;
    Some((repo.to_string(), slug.to_string()))
}

fn apply(
    m: &mut Mobile,
    store: &Store,
    effect: Effect,
    tx: &tokio::sync::mpsc::UnboundedSender<CreateResult>,
) -> bool {
    use crate::app::ipc::DashboardCaps;
    let queued_note = |m: &Mobile| match m.snap.dashboard {
        DashboardCaps::Delivery => "",
        DashboardCaps::None => " (queued until a dashboard runs)",
        DashboardCaps::Outdated => " (an older dashboard adds a [message] header; restart it)",
    };
    match effect {
        Effect::None => {}
        Effect::Quit => return false,
        Effect::SendText { ws, agent, text } => match data::send_text(store, ws, agent, &text) {
            Ok(_) => {
                m.toast = Some(format!("sent{}", queued_note(m)));
                refresh_chat(m, store);
            }
            Err(e) => {
                // Don't lose what was typed on a phone keyboard.
                if m.draft.is_empty() {
                    m.draft = text;
                }
                m.toast = Some(format!("send failed: {e}"));
            }
        },
        // A keystroke answers what the agent shows now: queueing one for a
        // dashboard that isn't there, or that would type it in as bannered
        // text, does harm instead.
        Effect::SendKeys { .. } if m.snap.dashboard == DashboardCaps::None => {
            m.toast = Some("no dashboard is running to deliver keys".into());
        }
        Effect::SendKeys { .. } if m.snap.dashboard == DashboardCaps::Outdated => {
            m.toast = Some("the dashboard runs an older wsx; restart it to send keys".into());
        }
        Effect::SendKeys { ws, agent, bytes } => match data::send_keys(store, ws, agent, &bytes) {
            Ok(_) => {
                let label = state::KEY_BUTTONS
                    .iter()
                    .find(|(_, b)| *b == bytes)
                    .map_or(bytes.escape_debug().to_string(), |(l, _)| (*l).to_string());
                m.toast = Some(format!("pressed {label}{}", queued_note(m)));
            }
            Err(e) => m.toast = Some(format!("send failed: {e}")),
        },
        Effect::Create {
            repo,
            name,
            prompt,
            yolo,
        } => {
            m.creating = true;
            spawn_create(repo, name, prompt, yolo, tx.clone());
        }
    }
    true
}

/// Restore the terminal however we leave, panics included.
struct TermGuard;

impl Drop for TermGuard {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
        let _ = crate::ui::term_modes::leave_tui_modes(
            &mut std::io::stdout(),
            crate::ui::term_modes::bell_urgency_on_entry(),
        );
        let _ = crossterm::execute!(std::io::stdout(), crossterm::cursor::Show);
    }
}

pub async fn run(dirs: &Dirs) -> Result<()> {
    use std::io::IsTerminal;
    if !std::io::stdout().is_terminal() {
        return Err(crate::error::Error::UserInput(
            "wsx mobile needs a terminal (with ssh, pass -t)".into(),
        ));
    }
    let store = Store::open(&dirs.db_path())?;
    let host = host_name();
    let theme = crate::ui::theme::Theme::default();
    let mut caps = CapsCache::new();
    let mut m = Mobile::new(data::load(
        &store,
        crate::app::ipc::dashboard_caps(&mut caps),
    )?);
    let mut registry = crate::ui::detail_modules::Registry::new();
    crate::ui::detail_modules::register_builtins(&mut registry);
    let mut user_modules = crate::ui::detail_modules::lua::UserModules::new(dirs.modules_dir());
    user_modules.sync(&mut registry);
    let (detail_tx, mut detail_rx) =
        tokio::sync::mpsc::unbounded_channel::<Option<detail::DetailData>>();
    let mut detail_busy = false;

    crossterm::terminal::enable_raw_mode()?;
    let _guard = TermGuard;
    let mut stdout = std::io::stdout();
    crate::ui::term_modes::enter_tui_modes(&mut stdout)?;
    let mut terminal = ratatui::Terminal::new(ratatui::backend::CrosstermBackend::new(stdout))?;

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<CreateResult>();
    let mut events = crossterm::event::EventStream::new();
    let mut tick = tokio::time::interval(REFRESH);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut toast_seen: Option<(String, Instant)> = None;

    loop {
        // Toasts expire on their own.
        match (&m.toast, &toast_seen) {
            (Some(t), Some((seen, at))) if t == seen => {
                if at.elapsed() >= TOAST_FOR {
                    m.toast = None;
                    toast_seen = None;
                }
            }
            (Some(t), _) => toast_seen = Some((t.clone(), Instant::now())),
            (None, _) => toast_seen = None,
        }
        let cx = view::Ctx {
            theme: &theme,
            host: &host,
            now_ms: crate::util::time::now_ms(),
            registry: &registry,
        };
        terminal.draw(|f| view::draw(&mut m, f, &cx))?;
        let selected = m.selected_workspace();

        tokio::select! {
            _ = tick.tick() => {
                refresh(&mut m, &store, &mut caps);
                user_modules.poll(&mut registry);
                user_modules.sync(&mut registry);
                kick_detail(&m, &store, &registry, &mut detail_busy, &detail_tx);
            }
            Some(d) = detail_rx.recv() => {
                detail_busy = false;
                if let Some(d) = d {
                    land_detail(&mut m, d);
                }
                // The selection moved while that ran: gather for it now.
                if m.detail.as_ref().map(|d| d.id()) != m.selected_workspace() {
                    kick_detail(&m, &store, &registry, &mut detail_busy, &detail_tx);
                }
            }
            Some(result) = rx.recv() => {
                m.creating = false;
                match result {
                    Ok((repo, slug)) => {
                        refresh(&mut m, &store, &mut caps);
                        let found = m
                            .snap
                            .workspaces
                            .iter()
                            .find(|w| w.repo == repo && w.slug == slug)
                            .map(|w| (w.id, w.agents.first().map(|a| a.id)));
                        if let Some((ws, agent)) = found {
                            m.open_chat(ws, agent);
                            refresh_chat(&mut m, &store);
                        }
                        m.toast = Some(format!("created {slug}; the task is queued"));
                    }
                    Err(e) => m.toast = Some(e),
                }
            }
            ev = events.next() => {
                let Some(Ok(ev)) = ev else { break };
                let before = (m.screen, m.agent);
                let effect = match ev {
                    crossterm::event::Event::Key(k)
                        if k.kind != crossterm::event::KeyEventKind::Release =>
                    {
                        m.on_key(k)
                    }
                    crossterm::event::Event::Mouse(me) => m.on_mouse(me),
                    crossterm::event::Event::Paste(s) => {
                        m.on_paste(&s);
                        Effect::None
                    }
                    _ => Effect::None,
                };
                if !apply(&mut m, &store, effect, &tx) {
                    break;
                }
                if (m.screen, m.agent) != before {
                    refresh_chat(&mut m, &store);
                }
            }
        }
        // A new selection gathers at once, or as soon as a gather already
        // running reports back.
        if m.selected_workspace() != selected {
            kick_detail(&m, &store, &registry, &mut detail_busy, &detail_tx);
        }
    }
    terminal.show_cursor()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one_workspace() -> (Store, Mobile, Effect, Effect) {
        use crate::data::store::NewWorkspace;
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "x")
            .unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "w",
                branch: "w",
                worktree_path: std::path::Path::new("/nonexistent/m"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        let agent = store
            .add_primary_agent(ws, crate::pty::session::AgentKind::Claude, 1)
            .unwrap()
            .id;
        let m = Mobile::new(data::load(&store, crate::app::ipc::DashboardCaps::None).unwrap());
        let keys = Effect::SendKeys {
            ws,
            agent,
            bytes: "1".into(),
        };
        let text = Effect::SendText {
            ws,
            agent,
            text: "hello".into(),
        };
        (store, m, keys, text)
    }

    #[test]
    fn keys_need_a_dashboard_that_understands_them() {
        use crate::app::ipc::DashboardCaps;
        let (store, mut m, keys, _) = one_workspace();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        for caps in [DashboardCaps::None, DashboardCaps::Outdated] {
            m.snap.dashboard = caps;
            assert!(apply(&mut m, &store, keys.clone(), &tx));
            assert!(store.undelivered_messages().unwrap().is_empty(), "{caps:?}");
            assert!(m.toast.is_some(), "the refusal says why ({caps:?})");
        }
        m.snap.dashboard = DashboardCaps::Delivery;
        apply(&mut m, &store, keys, &tx);
        assert_eq!(store.undelivered_messages().unwrap().len(), 1);
    }

    #[test]
    fn a_failed_send_gives_the_draft_back() {
        let (store, mut m, _, text) = one_workspace();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        store
            .conn()
            .execute("DROP TABLE agent_messages", [])
            .unwrap();
        apply(&mut m, &store, text, &tx);
        assert_eq!(m.draft, "hello");
        assert!(m.toast.as_deref().unwrap().starts_with("send failed"));
    }

    #[tokio::test]
    async fn a_panicking_gather_still_reports_back() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Option<u8>>();
        spawn_reporting(async { 7 }, tx.clone());
        assert_eq!(rx.recv().await, Some(Some(7)));
        spawn_reporting(async { panic!("boom") }, tx);
        assert_eq!(rx.recv().await, Some(None));
    }

    #[test]
    fn parse_created_reads_the_create_report() {
        assert_eq!(
            parse_created("created workspace workspacex/fix-it at /x/y\nother\n"),
            Some(("workspacex".into(), "fix-it".into()))
        );
        assert_eq!(parse_created("nope"), None);
    }
}
