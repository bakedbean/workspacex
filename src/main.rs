#![allow(clippy::arc_with_non_send_sync)]

use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::io;
use std::sync::Arc;
use tokio::sync::Mutex;
use wsx::{app, cli, config, data::store, error::Result, git};

/// Backstop for ~/.claude.json entries orphaned by code paths that
/// deleted workspaces without pruning (e.g. `repo remove` before it
/// pruned, or a crash between row delete and prune).
fn sweep_orphaned_claude_entries(store: &store::Store, worktree_base: &std::path::Path) {
    if !wsx::agent::mcp::enabled(store) {
        return;
    }
    let live: std::collections::HashSet<_> = match store.all_workspaces() {
        Ok(ws) => ws.into_iter().map(|w| w.worktree_path).collect(),
        Err(e) => {
            tracing::warn!(error = %e, "failed to list workspaces for ~/.claude.json sweep");
            return;
        }
    };
    match wsx::agent::mcp::sweep_orphaned_worktree_entries(worktree_base, &live) {
        Ok(0) => {}
        Ok(n) => tracing::info!(
            count = n,
            "pruned orphaned worktree entries from ~/.claude.json"
        ),
        Err(e) => {
            tracing::warn!(error = %e, "failed to sweep orphaned entries from ~/.claude.json")
        }
    }
}

fn install_panic_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = wsx::ui::term_modes::leave_tui_modes(
            &mut io::stdout(),
            wsx::ui::term_modes::bell_urgency_on_entry(),
        );
        // Children are killed via Drop on Session (sends SIGKILL via ChildKiller).
        default(info);
    }));
}

fn main() -> Result<()> {
    // Pane trampoline for shared workspaces: load env, then exec the agent,
    // before any runtime threads start.
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if args
        .get(1)
        .is_some_and(|a| a == wsx::pty::tmux_env::SUBCOMMAND)
    {
        let e = wsx::pty::tmux_env::run(&args[2..]);
        eprintln!("wsx {}: {e}", wsx::pty::tmux_env::SUBCOMMAND);
        std::process::exit(127);
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async_main())
}

async fn async_main() -> Result<()> {
    let dirs = config::Dirs::discover();
    dirs.ensure()?;

    // CLI path: parse args; if non-TUI, dispatch and return.
    let action = match cli::parse_args(std::env::args().collect()) {
        Ok(a) => a,
        Err(e) => {
            eprint!("{}", cli::report_cli_error(&e));
            std::process::exit(2);
        }
    };
    let select = match action {
        cli::CliAction::Tui { select } => select,
        other => {
            // Report like a parse error rather than letting `main` print
            // the Debug form (`Error: UserInput("…")`); exit 1 as before.
            if let Err(e) = cli::run_cli(other, &dirs).await {
                eprint!("{}", cli::report_cli_error(&e));
                std::process::exit(1);
            }
            return Ok(());
        }
    };

    let file_appender = tracing_appender::rolling::daily(dirs.log_dir(), "wsx.log");
    let (nb, _guard) = tracing_appender::non_blocking(file_appender);
    tracing_subscriber::fmt()
        .with_writer(nb)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    git::preflight().await?;

    let store = store::Store::open(&dirs.db_path())?;
    let worktree_base = dirs.app_dir().join("worktrees");
    std::fs::create_dir_all(&worktree_base)?;
    sweep_orphaned_claude_entries(&store, &worktree_base);
    let mut app_state = app::App::new(store, worktree_base)?;
    app_state.set_theme_path(dirs.theme_path(), wsx::util::time::now_ms_u64());
    app_state.set_modules_dir(dirs.modules_dir());
    app_state.dirs = Some(dirs.clone());
    let app = Arc::new(Mutex::new(app_state));

    if let Some((repo, slug)) = &select {
        app.lock().await.open_workspace_by_name(repo, slug);
    }

    // Tail every transcript before the first frame so rows open in their
    // real recency order instead of climbing into place as the poll reaches
    // them.
    app::prime_workspace_events(app.clone(), std::time::Duration::from_secs(2)).await;

    // Watch for git branch renames performed by claude (or the user)
    // and propagate to the wsx store. Aborts when the runtime drops.
    tokio::spawn(app::branch_drift_poll(app.clone()));
    // Keep an ssh-attached remote pane's bars in step with its host.
    tokio::spawn(app::remote_record_poll(app.clone()));
    // Keep synced workspaces' hosts up to date, and hand workspaces over.
    let syncing = tokio::spawn(app::sync::poll(app.clone(), dirs.clone()));

    #[cfg(unix)]
    let ipc_socket = {
        let path = wsx::app::ipc::socket_path_for(std::process::id());
        tokio::spawn(wsx::app::ipc::listen(app.clone(), path.clone()));
        path
    };

    install_panic_hook();

    enable_raw_mode()?;
    // Ask before touching 1042 so the exit path can put back what it found.
    // Needs raw mode, and must precede the event stream (see the fn docs).
    wsx::ui::term_modes::probe_bell_urgency();
    let mut stdout = io::stdout();
    wsx::ui::term_modes::enter_tui_modes(&mut stdout)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let result = app::run(&mut terminal, app.clone()).await;

    #[cfg(unix)]
    let _ = std::fs::remove_file(&ipc_socket);

    disable_raw_mode()?;
    wsx::ui::term_modes::leave_tui_modes(
        terminal.backend_mut(),
        wsx::ui::term_modes::bell_urgency_on_entry(),
    )?;
    terminal.show_cursor()?;

    syncing.abort();
    app::sync::on_quit(&app, &dirs).await;

    // Drop SessionManager (kills all children).
    drop(app);
    result
}
