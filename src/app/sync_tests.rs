//! The host is this machine throughout; `tests/synced_workspaces.rs` has the
//! ones with several.

use super::*;
use crate::app::types::AttachReady;
use crate::data::store::{AgentInstanceId, NewWorkspace};
use crate::data::sync::{Machine, PickupRequest, Release, WorkspaceSync, new_uuid};
use crate::pty::session::AgentKind;
use crate::pty::tmux;
use crate::test_support::EnvGuard;
use std::os::unix::fs::PermissionsExt;

const OTHER: &str = "31779d79-0e0b-42d1-afd4-67eab976c811";

struct Fx {
    app: SharedApp,
    dirs: Dirs,
    ws: WorkspaceId,
    agent: AgentInstanceId,
    link: WorkspaceSync,
    tmp: tempfile::TempDir,
    _env: EnvGuard,
}

impl Drop for Fx {
    fn drop(&mut self) {
        // `TMUX_TMPDIR` is this test's own for as long as `_env` lives.
        let _ = std::process::Command::new(tmux::tmux_bin())
            .env("TMUX_TMPDIR", self.tmp.path())
            .env_remove("TMUX")
            .arg("kill-server")
            .output();
    }
}

fn sh(dir: &std::path::Path, script: &str) {
    let out = std::process::Command::new("sh")
        .args(["-ec", script])
        .current_dir(dir)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{script}: {err}");
}

async fn fx(shared: bool) -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let script = root.join("agent.sh");
    std::fs::write(&script, "#!/bin/sh\necho AGENT_HERE\nexec sleep 60\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut env = EnvGuard::new();
    crate::test_support::tmux_exec_shim(&mut env, &root);
    env.set("TMUX_TMPDIR", &root);
    env.set("XDG_RUNTIME_DIR", &root);
    env.set("TERM", "xterm-256color");
    env.set("HOME", &root);
    env.set("WSX_CLAUDE_BIN", &script);
    sh(
        &root,
        "git init -q -b main repo; cd repo; echo 1 > f; git add f; \
         git -c user.name=t -c user.email=t@t commit -qm init; git remote add origin https://example.invalid/o/r; git worktree add -q -b w ../w",
    );

    let dirs = Dirs::for_test(&root);
    dirs.ensure().unwrap();
    let store = Store::open(&dirs.db_path()).unwrap();
    store.set_setting("mcp_mirror", "off").unwrap();
    let repo = store.add_repo(&root.join("repo"), "r", "").unwrap();
    let ws = store
        .insert_workspace(&NewWorkspace {
            repo_id: repo,
            name: "w",
            branch: "w",
            worktree_path: &root.join("w"),
            yolo: false,
            agent: AgentKind::Claude,
            shared,
        })
        .unwrap();
    store.add_primary_agent(ws, AgentKind::Claude, 1).unwrap();
    store
        .set_workspace_state(ws, WorkspaceState::Ready)
        .unwrap();
    let agent = store.primary_instance_id(ws).unwrap().unwrap();
    let me = host::this_machine(&store).unwrap();
    let link = WorkspaceSync::active(ws, new_uuid(), None, 1);
    let origin = crate::sync::origin::of(&root.join("repo")).await.unwrap();
    store.start_hosting(&link, None, &origin, "w", &me).unwrap();
    let app = App::new(store, root.clone()).unwrap();
    Fx {
        app: Arc::new(tokio::sync::Mutex::new(app)),
        dirs,
        ws,
        agent,
        link,
        tmp,
        _env: env,
    }
}

impl Fx {
    async fn start(&self) -> Arc<Session> {
        let mut g = self.app.lock().await;
        let ready = crate::app::session::ensure_workspace_session(&mut g, self.ws).unwrap();
        assert_eq!(ready, AttachReady::Ok);
        g.sessions.get(self.agent).unwrap()
    }

    async fn request(&self, wait_for_turn: bool) {
        let by = Machine {
            id: OTHER.into(),
            name: "other".into(),
        };
        let req = PickupRequest { by, wait_for_turn };
        let g = self.app.lock().await;
        g.store.request_pickup(&self.link.uuid, &req).unwrap();
    }

    async fn look(&self, sync: bool, working: bool) -> Result<bool> {
        look_after(&self.app, &self.dirs, self.ws, sync, working).await
    }

    async fn link(&self) -> WorkspaceSync {
        let g = self.app.lock().await;
        g.store.workspace_sync(self.ws).unwrap().unwrap()
    }

    async fn released(&self) -> bool {
        let g = self.app.lock().await;
        let row = g.store.hosted_sync(&self.link.uuid).unwrap().unwrap();
        row.active.is_none()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_stops_the_agent_and_releases() {
    let fx = fx(false).await;
    let agent = fx.start().await;
    fx.look(true, false).await.unwrap();
    assert!(!agent.has_exited(), "syncing doesn't disturb it");

    fx.request(true).await;
    fx.look(false, true).await.unwrap();
    assert!(!fx.released().await, "its turn isn't over");
    fx.look(false, false).await.unwrap();
    assert!(fx.released().await);
    assert!(agent.has_exited());
    let link = fx.link().await;
    assert!(!link.active && !link.leaving && link.left.is_some());

    // And no way to start it again: for a user, who is told, or a message.
    let mut g = fx.app.lock().await;
    crate::app::session::attach_workspace(&mut g, fx.ws).unwrap();
    assert!(
        matches!(&g.modal, Some(crate::ui::modal::Modal::Error { message })
        if message.contains("wsx workspace pickup r w"))
    );
    g.modal = None;
    let id = g
        .store
        .enqueue_message(fx.ws, fx.agent, None, "hi")
        .unwrap();
    g.drain_agent_messages();
    assert!(g.sessions.get(fx.agent).is_none() && g.modal.is_none());
    let mail = g.store.message_by_id(id).unwrap().unwrap();
    assert!(mail.delivered_at.is_none(), "kept for later");
    let e = crate::app::session::force_share_workspace(&mut g, fx.ws).unwrap_err();
    assert!(e.to_string().contains("not active on this machine"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_in_tmux_is_stopped_too() {
    if !tmux::is_available() {
        eprintln!("tmux not installed; skipping");
        return;
    }
    let fx = fx(true).await;
    fx.start().await;
    let name = {
        let g = fx.app.lock().await;
        let agent = g.store.workspace_agents(fx.ws).unwrap().remove(0);
        agent.session_ref.unwrap()
    };
    let mut pid = None;
    for _ in 0..80 {
        pid = tmux::pane_pid(&name);
        if pid.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let pid = pid.expect("the agent runs");
    // It was started by another dashboard, say.
    fx.app.lock().await.sessions.forget(fx.agent);
    fx.request(false).await;
    fx.look(false, false).await.unwrap();
    assert!(fx.released().await);
    assert!(!tmux::has_session(&name));
    // SAFETY: signal 0 only asks whether the process exists.
    assert_ne!(
        unsafe { libc::kill(pid, 0) },
        0,
        "gone before the last sync"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handover_that_fails_leaves_the_workspace_here() {
    let fx = fx(false).await;
    let agent = fx.start().await;
    fx.request(false).await;
    // A state that can't be synced shows before the agent is touched.
    let merge = fx.tmp.path().join("repo/.git/worktrees/w/MERGE_HEAD");
    std::fs::write(&merge, "").unwrap();
    assert!(fx.look(false, false).await.is_err());
    assert!(!agent.has_exited() && !fx.released().await);
    assert!(fx.link().await.usable());
    std::fs::remove_file(&merge).unwrap();

    // One that shows only once it was stopped.
    let store = Store::open(&fx.dirs.db_path()).unwrap();
    let ws = store.workspace_by_id(fx.ws).unwrap().unwrap();
    let stop = async || {
        stop_agents(&fx.app, &store, &ws).await?;
        std::fs::write(&merge, "")?;
        Ok(())
    };
    let mut link = fx.link().await;
    let failed = handover::hand_over(&store, &fx.dirs, &ws, &mut link, &stop).await;
    assert!(failed.is_err());
    assert!(agent.has_exited() && !fx.released().await);
    std::fs::remove_file(&merge).unwrap();
    assert!(!fx.start().await.has_exited(), "it can carry on");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handover_that_died_is_sorted_out() {
    let fx = fx(false).await;
    let store = Store::open(&fx.dirs.db_path()).unwrap();
    let ws = store.workspace_by_id(fx.ws).unwrap().unwrap();
    // Before it released, and after.
    for release in [false, true] {
        store.set_sync_leaving(fx.ws, true).unwrap();
        if release {
            let link = fx.link().await;
            crate::sync::send::send(&store, &fx.dirs, &ws, &link, Release::ToAny)
                .await
                .unwrap();
            assert!(fx.released().await);
        }
        fx.look(false, false).await.unwrap();
        assert!(fx.link().await.usable());
        assert!(!fx.released().await, "nobody else took it");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_poll_syncs_at_the_end_of_a_turn_and_answers_at_once() {
    let fx = fx(false).await;
    let agent = fx.start().await;
    let mut poll = Poll::default();
    let start = Instant::now();
    let after = |s| start + Duration::from_secs(s);
    async fn settle(poll: &mut Poll) {
        for t in poll.0.values_mut() {
            if let Some(done) = t.running.take() {
                done.await.unwrap().unwrap();
            }
        }
    }
    poll.tick(&fx.app, &fx.dirs, start).await.unwrap();
    settle(&mut poll).await;
    let first = fx.link().await.sent.expect("synced at the start");

    std::fs::write(fx.tmp.path().join("w/g"), "new").unwrap();
    {
        let g = fx.app.lock().await;
        g.store
            .set_workspace_status(fx.ws, ReportedState::Working, None, "test")
            .unwrap();
    }
    poll.tick(&fx.app, &fx.dirs, after(1)).await.unwrap();
    settle(&mut poll).await;
    assert_eq!(fx.link().await.sent.as_ref(), Some(&first));
    {
        let g = fx.app.lock().await;
        g.store
            .set_workspace_status(fx.ws, ReportedState::Done, None, "test")
            .unwrap();
    }
    poll.tick(&fx.app, &fx.dirs, after(2)).await.unwrap();
    settle(&mut poll).await;
    assert_ne!(fx.link().await.sent.as_ref(), Some(&first));

    fx.request(false).await;
    poll.tick(&fx.app, &fx.dirs, after(3)).await.unwrap();
    settle(&mut poll).await;
    assert!(fx.released().await && agent.has_exited());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dashboard_stops_its_agent_when_another_process_hands_over() {
    let fx = fx(false).await;
    let agent = fx.start().await;
    let other = Store::open(&fx.dirs.db_path()).unwrap();
    other.set_sync_leaving(fx.ws, true).unwrap();
    // That process holds the lock, so this one leaves the rest to it.
    let lock = lock::try_acquire(&fx.dirs, &fx.link.uuid).unwrap();
    let mut poll = Poll::default();
    poll.tick(&fx.app, &fx.dirs, Instant::now()).await.unwrap();
    for t in poll.0.values_mut() {
        t.running.take().unwrap().await.unwrap().unwrap();
    }
    for _ in 0..50 {
        if agent.has_exited() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(agent.has_exited());
    assert!(fx.link().await.leaving, "not this process's to clear");
    drop(lock);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_last_sync_waits_for_a_stubborn_agent_somebody_else_stopped() {
    let fx = fx(false).await;
    let ready = fx.tmp.path().join("ready");
    let script = format!(
        "#!/bin/sh\ntrap '' HUP\necho > '{}'\nwhile :; do sleep 0.1; done\n",
        ready.display()
    );
    std::fs::write(fx.tmp.path().join("agent.sh"), script).unwrap();
    let agent = fx.start().await;
    while !ready.exists() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    fx.request(false).await;
    // As the poll does when it sees the link marked before the handover gets
    // to stopping agents itself.
    stop_own_agents(&mut *fx.app.lock().await, fx.ws);
    assert!(!agent.has_exited());
    fx.look(false, false).await.unwrap();
    assert!(fx.released().await);
    assert_eq!(agent.live_pid(), None, "gone by the time it was released");
}

/// What an agent writes until it is stopped is not lost with the copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_done_while_a_refused_sync_travelled_is_saved() {
    let fx = fx(false).await;
    fx.look(true, false).await.unwrap();
    let store = Store::open(&fx.dirs.db_path()).unwrap();
    let other = Machine {
        id: OTHER.into(),
        name: "other".into(),
    };
    store.claim_sync(&fx.link.uuid, &other, Some(1)).unwrap();
    // Only the recap differs from what the host has, when it is sent.
    store
        .set_workspace_recap(fx.ws, Some("goal"), None, None, None, None, None)
        .unwrap();
    let ws = store.workspace_by_id(fx.ws).unwrap().unwrap();
    let late = fx.tmp.path().join("w/late");
    let stop = async || Ok(std::fs::write(&late, "late")?);
    let mut link = fx.link().await;
    let done = handover::sync_now(&store, &fx.dirs, &ws, &mut link, &stop).await;
    let handover::Synced::Gone(gone) = done.unwrap() else {
        panic!("still active");
    };
    let saved = gone.saved.expect("the late file is nowhere else");
    let repo = fx.tmp.path().join("repo");
    sh(&repo, &format!("git show {saved}:late"));
}

/// Another machine took over from a sync with the same code, and the final
/// one never got there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_sync_that_released_proves_a_release() {
    let fx = fx(false).await;
    fx.look(true, false).await.unwrap();
    let store = Store::open(&fx.dirs.db_path()).unwrap();
    let token = || host::poll(&store, &fx.link.uuid).unwrap().token.unwrap();
    let before = token();
    let ws = store.workspace_by_id(fx.ws).unwrap().unwrap();
    let link = fx.link().await;
    crate::sync::send::send(&store, &fx.dirs, &ws, &link, Release::ToHost)
        .await
        .unwrap();
    assert_ne!(token(), before, "same code, another sync");
}
