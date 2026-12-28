//! The prompt from stage to stage, by its keys. Jobs are answered by the
//! tests; `tests/synced_workspaces.rs` runs real ones between machines.

use super::*;
use crate::app::SharedApp;
use crate::app::input::handle_event;
use crate::commands::sync::{Listed, Listing};
use crate::config::Dirs;
use crate::data::store::{NewWorkspace, ReportedState, WorkspaceState};
use crate::data::sync::{Machine, WorkspaceSync};
use crate::pty::session::AgentKind;
use crate::sync::host::Heard;
use crate::sync::pickup::{Edited, NoAnswer};
use crate::test_support::EnvGuard;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;

const UUID: &str = "31779d79-0e0b-42d1-afd4-67eab976c811";

struct Fx {
    app: App,
    shared: SharedApp,
    ws: WorkspaceId,
    tmp: tempfile::TempDir,
    _env: EnvGuard,
}

/// `feat`, a copy of what the unreachable `mini` hosts, is selected.
fn fx() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let mut env = EnvGuard::new();
    // Nothing here may reach a real machine.
    env.set("WSX_SSH_BIN", "/bin/false");
    let dirs = Dirs::for_test(tmp.path());
    dirs.ensure().unwrap();
    let store = Store::open(&dirs.db_path()).unwrap();
    store.set_setting("shared_hosts", "mini=m@mini").unwrap();
    let repo = store.add_repo(Path::new("/tmp/r"), "r", "").unwrap();
    let ws = store
        .insert_workspace(&NewWorkspace {
            repo_id: repo,
            name: "feat",
            branch: "feat",
            worktree_path: &tmp.path().join("feat"),
            yolo: false,
            agent: AgentKind::Claude,
            shared: false,
        })
        .unwrap();
    store
        .set_workspace_state(ws, WorkspaceState::Ready)
        .unwrap();
    let mut app = App::new(store, tmp.path().into()).unwrap();
    app.dirs = Some(dirs);
    app.refresh().unwrap();
    app.dashboard.selection = Some(SelectionTarget::Workspace(ws));
    let other = App::new(Store::open_in_memory().unwrap(), tmp.path().into()).unwrap();
    let mut fx = Fx {
        app,
        shared: Arc::new(tokio::sync::Mutex::new(other)),
        ws,
        tmp,
        _env: env,
    };
    fx.link(Some("mini"), false);
    fx
}

fn row(active: Option<&str>, agent: Option<ReportedState>) -> Hosted {
    Hosted {
        uuid: UUID.into(),
        origin: "o".into(),
        slug: "feat".into(),
        epoch: 4,
        active: active.map(|name| Machine {
            id: format!("id of {name}"),
            name: name.into(),
        }),
        returned: false,
        token: None,
        work: None,
        head: None,
        synced_at: Some(now_ms() - 240_000),
        request: None,
        archived_at: None,
        seen: Some(Heard {
            ago_ms: 1_000,
            agent: agent.map(|a| a.as_str().into()),
        }),
    }
}

fn no_answer() -> Done {
    Done::PickedUp(Err(Stopped::NoAnswer(NoAnswer {
        machine: "laptop".into(),
        slug: "feat".into(),
        epoch: 4,
        synced_at: Some(now_ms() - 300_000),
        waited: Duration::from_secs(30),
    })))
}

impl Fx {
    fn link(&mut self, host: Option<&str>, active: bool) {
        let mut link = WorkspaceSync::active(self.ws, UUID.into(), host.map(Into::into), 3);
        link.active = active;
        self.app.store.put_workspace_sync(&link).unwrap();
        self.app.refresh_synced();
    }

    async fn press(&mut self, code: KeyCode) {
        let key = Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        handle_event(&mut self.app, &self.shared, key)
            .await
            .unwrap();
    }

    /// Put the running job aside and answer in its place.
    fn answer(&mut self, done: Result<Done>) {
        let (tx, rx) = oneshot::channel();
        self.app.sync_job.as_mut().expect("a job runs").done = rx;
        assert!(tx.send(done).is_ok());
        self.app.poll_sync_job();
    }

    fn stage(&self) -> &Stage {
        match &self.app.modal {
            Some(Modal::Sync(p)) => &p.stage,
            other => panic!("no sync prompt: {other:?}"),
        }
    }

    fn error(&self) -> &str {
        match &self.app.modal {
            Some(Modal::Error { message }) => message,
            other => panic!("no error: {other:?}"),
        }
    }

    /// How the running pickup goes about it.
    fn how(&self) -> (Option<i64>, bool) {
        match self.app.sync_job.as_ref().expect("a job runs").kind {
            Kind::Pickup {
                take_over,
                wait_for_turn,
            } => (take_over, wait_for_turn),
            _ => panic!("not a pickup"),
        }
    }

    /// As far as the question, with the agent there doing `agent`.
    async fn ask(&mut self, agent: Option<ReportedState>) {
        self.press(KeyCode::Enter).await;
        assert!(matches!(self.stage(), Stage::Checking));
        self.answer(Ok(Done::Checked(Box::new(row(Some("laptop"), agent)))));
        assert!(matches!(self.stage(), Stage::Ask(_)));
    }
}

#[tokio::test]
async fn enter_asks_before_it_picks_up() {
    let mut fx = fx();
    fx.ask(Some(ReportedState::Done)).await;
    fx.press(KeyCode::Char('w')).await;
    assert!(matches!(fx.stage(), Stage::Ask(_)), "no turn to wait for");
    fx.press(KeyCode::Char('n')).await;
    assert!(fx.app.modal.is_none() && fx.app.sync_job.is_none());

    fx.ask(Some(ReportedState::Done)).await;
    fx.press(KeyCode::Char('y')).await;
    assert!(matches!(fx.stage(), Stage::PickingUp { .. }));
    assert_eq!(fx.how(), (None, false));
}

#[tokio::test]
async fn mid_turn_the_user_picks_when() {
    let mut fx = fx();
    fx.ask(Some(ReportedState::Working)).await;
    fx.press(KeyCode::Char('w')).await;
    assert_eq!(fx.how(), (None, true));
    fx.answer(Ok(no_answer()));
    fx.press(KeyCode::Char('w')).await;
    assert_eq!(fx.how(), (None, true), "keeps waiting for the same");
}

#[tokio::test]
async fn without_an_answer_keep_waiting_or_take_over_as_shown() {
    let mut fx = fx();
    fx.ask(None).await;
    fx.press(KeyCode::Char('y')).await;
    fx.answer(Ok(no_answer()));
    let Some(Modal::Sync(p)) = &fx.app.modal else {
        panic!()
    };
    let (_, text, keys) = p.view('*');
    assert!(text.contains("Its last sync was 5m ago"), "{text}");
    assert_eq!(
        keys.iter().map(|k| k.0).collect::<Vec<_>>(),
        ["w", "t", "esc"]
    );
    fx.press(KeyCode::Char('y')).await;
    assert!(
        matches!(fx.stage(), Stage::NoAnswer { .. }),
        "y is no answer"
    );

    fx.press(KeyCode::Char('t')).await;
    assert_eq!(fx.how(), (Some(4), false), "at the epoch shown");
    // Edits here are asked about next, and the choice made is kept.
    fx.answer(Ok(Done::PickedUp(Err(Stopped::Edited(Edited {
        slug: "feat".into(),
        path: "/x".into(),
        saved: "refs/wsx/saved".into(),
    })))));
    assert!(matches!(fx.stage(), Stage::Edited { .. }));
    fx.press(KeyCode::Char('r')).await;
    assert_eq!(fx.how(), (Some(4), false));
}

#[tokio::test]
async fn esc_cancels_while_asking_and_only_hides_after() {
    let mut fx = fx();
    fx.ask(None).await;
    fx.press(KeyCode::Char('y')).await;
    let asking = Step::Asking {
        machine: "laptop".into(),
        slug: "feat".into(),
    };
    let step = fx.app.sync_job.as_ref().unwrap().step.clone();
    let cancel = fx.app.sync_job.as_ref().unwrap().cancel.clone();
    // The job itself, which can't get anywhere, must not answer first.
    let (_tx, rx) = oneshot::channel();
    fx.app.sync_job.as_mut().unwrap().done = rx;

    *step.lock().unwrap() = Some(Step::Fetching);
    fx.app.poll_sync_job();
    fx.press(KeyCode::Char('H')).await;
    assert!(
        matches!(fx.stage(), Stage::PickingUp { .. }),
        "keeps every key"
    );
    fx.press(KeyCode::Esc).await;
    assert!(fx.app.modal.is_none() && !cancel.is_cancelled());
    fx.app.poll_sync_job();
    assert!(fx.app.modal.is_none(), "stays hidden");
    assert!(fx.app.sync_job_on(fx.ws));
    fx.press(KeyCode::Char('d')).await;
    assert!(fx.app.modal.is_none(), "not archived under it");

    // Asking for it again shows it.
    fx.press(KeyCode::Enter).await;
    *step.lock().unwrap() = Some(asking);
    fx.app.poll_sync_job();
    fx.press(KeyCode::Esc).await;
    assert!(cancel.is_cancelled());
    fx.answer(Ok(Done::PickedUp(Err(Stopped::Other(Error::Cancelled)))));
    assert!(fx.app.modal.is_none() && fx.app.sync_job.is_none());
}

#[tokio::test]
async fn what_comes_of_a_hidden_job_waits_its_turn() {
    let mut fx = fx();
    fx.ask(None).await;
    fx.press(KeyCode::Char('y')).await;
    *fx.app.sync_job.as_ref().unwrap().step.lock().unwrap() = Some(Step::Fetching);
    fx.app.modal = Some(Modal::WorkspaceActions);
    fx.answer(Err(Error::UserInput("host mini (m@mini): gone".into())));
    assert!(matches!(fx.app.modal, Some(Modal::WorkspaceActions)));
    fx.press(KeyCode::Esc).await;
    fx.app.poll_sync_job();
    assert!(fx.error().contains("feat was not picked up: host mini"));
}

/// Through ssh, which fails here.
#[tokio::test]
async fn an_unreachable_host_is_named() {
    let mut fx = fx();
    fx.press(KeyCode::Enter).await;
    for _ in 0..200 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        fx.app.poll_sync_job();
        if fx.app.sync_job.is_none() {
            break;
        }
    }
    let e = fx.error();
    assert!(
        e.contains("feat can't be picked up: host mini (m@mini)"),
        "{e}"
    );
}

#[tokio::test]
async fn a_stale_copy_is_archived_only_when_told_to() {
    let mut fx = fx();
    fx.press(KeyCode::Enter).await;
    let mut archived = row(None, None);
    archived.archived_at = Some(1);
    fx.answer(Ok(Done::Checked(Box::new(archived.clone()))));
    assert!(matches!(fx.stage(), Stage::Stale { why, .. } if why == "it was archived on mini"));
    fx.press(KeyCode::Char('n')).await;
    assert!(fx.app.modal.is_none() && fx.app.in_flight.is_empty());

    // Once it is listed as archived, there is nothing to ask the host.
    fx.app.synced.update(Listing {
        workspaces: vec![Listed {
            host: Some("mini".into()),
            repo: Some("r".into()),
            active_here: false,
            hosted: archived,
        }],
        failed: vec![],
        answered: vec!["mini".into()],
    });
    fx.press(KeyCode::Enter).await;
    assert!(matches!(fx.stage(), Stage::Stale { .. }));
    assert!(fx.app.in_flight.is_empty());
    fx.press(KeyCode::Char('y')).await;
    assert!(fx.app.in_flight.contains_key(&fx.ws));
    assert!(fx.tmp.path().exists());
}

#[tokio::test]
async fn the_toggle_asks_or_says_why_not() {
    let mut fx = fx();
    let toggle = KeyCode::Char('Y');

    // Active nowhere near here.
    fx.press(toggle).await;
    assert_eq!(fx.error(), "It is hosted on mini; turn sync off there.");
    fx.press(KeyCode::Esc).await;

    // Active here, and mini is gone for good.
    fx.link(Some("mini"), true);
    fx.app.store.set_setting("shared_hosts", "").unwrap();
    fx.press(toggle).await;
    assert!(matches!(fx.stage(), Stage::ConfirmOn));
    fx.press(KeyCode::Char('n')).await;

    fx.link(None, false);
    fx.press(toggle).await;
    assert!(fx.error().contains("Pick it up here first"));
    fx.press(KeyCode::Esc).await;

    fx.link(None, true);
    fx.press(toggle).await;
    assert!(matches!(fx.stage(), Stage::ConfirmOff { .. }));
    assert!(fx.app.sync_job.is_none(), "nothing happens unasked");
    fx.press(KeyCode::Char('y')).await;
    assert!(matches!(fx.stage(), Stage::Switching { on: false }));
    fx.answer(Ok(Done::Switched("sync is off for feat".into())));
    assert!(matches!(fx.stage(), Stage::Report(t) if t.contains("is off")));
    fx.press(KeyCode::Enter).await;

    fx.app.store.delete_workspace_sync(fx.ws).unwrap();
    fx.press(toggle).await;
    assert!(matches!(fx.stage(), Stage::ConfirmOn));
}

/// From the `Ctrl-x` menu it is about the attached workspace, whatever is
/// selected on the dashboard, and the user stays attached.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_attached_menu_toggles_sync() {
    let mut fx = fx();
    fx._env.set(
        "WSX_CLAUDE_BIN",
        crate::test_support::cat_ignore_args_path(),
    );
    fx.app.store.delete_workspace_sync(fx.ws).unwrap();
    let target = crate::app::input::test_target(&fx.app, fx.ws);
    fx.app
        .sessions
        .spawn(
            target.instance,
            fx.ws,
            Path::new("."),
            80,
            24,
            crate::pty::session::SpawnMode::Fresh {
                rename_ctx: None,
                custom_instructions: None,
                doctrine: None,
                additional_dirs: vec![],
                yolo: false,
                pin_session_id: None,
            },
            crate::agent::remote_control::RemoteOpts::disabled(),
            AgentKind::Claude,
            None,
        )
        .unwrap();
    fx.app.view = View::Attached(crate::ui::AttachedState::single(target));
    fx.app.dashboard.selection = None;

    // By its letter, then by its row in the menu.
    let row = crate::ui::attached::nav_menu_items(false)
        .iter()
        .position(|i| i.glyph == "Y")
        .expect("the menu lists it");
    for by_letter in [true, false] {
        let leader = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
        handle_event(&mut fx.app, &fx.shared, Event::Key(leader))
            .await
            .unwrap();
        if by_letter {
            fx.press(KeyCode::Char('Y')).await;
            assert!(matches!(fx.stage(), Stage::ConfirmOn));
            fx.press(KeyCode::Char('n')).await;
        } else {
            for _ in 0..row {
                fx.press(KeyCode::Down).await;
            }
            fx.press(KeyCode::Enter).await;
            assert!(matches!(fx.stage(), Stage::ConfirmOn));
        }
    }
    fx.press(KeyCode::Char('y')).await;
    assert!(matches!(fx.stage(), Stage::Switching { on: true }));
    fx.answer(Ok(Done::Switched("sync is on for feat".into())));
    assert!(matches!(fx.stage(), Stage::Report(t) if t.contains("is on")));
    fx.press(KeyCode::Enter).await;
    assert!(fx.app.modal.is_none());
    assert!(matches!(fx.app.view, View::Attached(_)));
}

#[tokio::test]
async fn quitting_cancels_a_pickup() {
    let mut fx = fx();
    fx.ask(None).await;
    fx.press(KeyCode::Char('y')).await;
    let mut job = fx.app.sync_job.take().unwrap();
    let (tx, rx) = oneshot::channel();
    job.done = rx;
    let cancel = job.cancel.clone();
    tokio::spawn(async move {
        cancel.cancelled().await;
        let _ = tx.send(Err(Error::Cancelled));
    });
    tokio::time::timeout(Duration::from_secs(2), on_quit(Some(job)))
        .await
        .expect("it doesn't wait for more than the withdrawal");
}
