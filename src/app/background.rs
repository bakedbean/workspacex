// background — extracted from src/app.rs (see docs/superpowers/specs/2026-05-25-app-rs-refactor-design.md)

#[cfg(test)]
use crate::app::App;
use crate::app::SharedApp;
use crate::data::store::WorkspaceId;
use crate::git::forge::PrLookup;

/// Tail each recorded agent instance for `id`, keeping primary events in
/// `App::workspace_events` and peers in `App::agent_events`. Shared by
/// `branch_drift_poll` (the periodic 2s poll) and the detach handlers
/// (which spawn this immediately on return-to-dashboard so the detail bar
/// reflects the just-detached session without waiting for the next tick).
///
/// Callers pass `worktree_path` + `ws_agent` directly so this helper
/// doesn't have to walk `App::workspaces` (O(n) lookup that would make
/// the poll's per-tick work O(n²) over the workspace list).
///
/// Lock-ordering: snapshot path/offset under brief locks, do the file
/// I/O without the lock held, then re-acquire to commit the update.
///
/// Concurrent-tail safety: this helper can race with itself (the periodic
/// poll's awaited call and a detach-driven spawn for the same workspace
/// can interleave). The commit block re-checks `evt.file_path` and
/// `evt.byte_offset` against the values seen at snapshot time and skips
/// the update if either has changed — the winning tail already absorbed
/// the bytes we read, so applying our update on top would double-count
/// events and tool-use metrics. The next periodic tick picks up anything
/// past the newer offset.
pub async fn tail_workspace_events(
    app: SharedApp,
    id: crate::data::store::WorkspaceId,
    worktree_path: std::path::PathBuf,
    ws_agent: crate::pty::session::AgentKind,
) {
    // Read the store, not the render cache: hooks can record a new session
    // identity before the next App::refresh.
    let roster = {
        let g = app.lock().await;
        let Ok(roster) = g.store.workspace_agents(id) else {
            return;
        };
        roster
    };
    if roster.is_empty() {
        // Retain the legacy entrypoint for workspaces without instance rows.
        tail_instance_events(&app, id, &worktree_path, ws_agent, None, &roster).await;
    } else {
        for instance in &roster {
            tail_instance_events(
                &app,
                id,
                &worktree_path,
                instance.agent,
                Some(instance),
                &roster,
            )
            .await;
        }
    }
}

/// How many workspaces the priming pass reads at once. The reads run on
/// the blocking pool; the cap keeps a big fleet from parsing dozens of
/// large transcripts at the same moment.
const PRIME_CONCURRENCY: usize = 16;

/// Read every workspace's session transcripts once, concurrently, before
/// the first frame. The dashboard's recency sort keys on the transcript's
/// last event, so until a workspace has been tailed it sorts as "never
/// active" — left to the poll loop, rows would climb into place one at a
/// time as it reached them. Transcripts are local files, so this is
/// milliseconds per workspace.
///
/// Bounded by `budget`: whatever hasn't finished by then keeps running
/// detached (dropping a `JoinHandle` doesn't cancel the task) and lands on
/// a later frame. A detached tail racing the poll loop's own tail is safe —
/// see the concurrent-tail note on [`tail_workspace_events`].
pub async fn prime_workspace_events(app: SharedApp, budget: std::time::Duration) {
    use futures::StreamExt;
    let targets: Vec<_> = {
        let g = app.lock().await;
        g.workspaces
            .iter()
            .map(|(_, w)| (w.id, w.worktree_path.clone(), w.agent))
            .collect()
    };
    let count = targets.len();
    let work = tokio::spawn(async move {
        futures::stream::iter(targets)
            .for_each_concurrent(PRIME_CONCURRENCY, |(id, path, agent)| {
                tail_workspace_events(app.clone(), id, path, agent)
            })
            .await
    });
    if tokio::time::timeout(budget, work).await.is_err() {
        tracing::info!(
            workspaces = count,
            budget_ms = budget.as_millis() as u64,
            "transcript priming overran its budget; finishing in the background"
        );
    }
}

async fn tail_instance_events(
    app: &SharedApp,
    id: WorkspaceId,
    worktree_path: &std::path::Path,
    agent: crate::pty::session::AgentKind,
    instance: Option<&crate::data::agents::AgentInstance>,
    roster: &[crate::data::agents::AgentInstance],
) {
    let peer_id = instance.filter(|i| !i.is_primary).map(|i| i.id);
    // Snapshot before locating/reading the file. Never clone event histories.
    let (snapshot_file, snapshot_offset) = {
        let g = app.lock().await;
        let evt = match peer_id {
            Some(peer) => g.agent_events.get(&peer),
            None => g.workspace_events.get(&id),
        };
        evt.map(|evt| (evt.file_path.clone(), evt.byte_offset))
            .unwrap_or((None, 0))
    };
    // Locating and parsing are synchronous — directory walks, and a full
    // read of the file on a first tail — so they run on the blocking pool.
    // On a runtime worker they would stall its timers and every other task
    // scheduled there, which on a cold start is the whole dashboard.
    let worktree = worktree_path.to_path_buf();
    let owned_instance = instance.cloned();
    let same_kind_count = roster.iter().filter(|i| i.agent == agent).count();
    let snapshot_for_read = snapshot_file.clone();
    let read = tokio::task::spawn_blocking(move || {
        let current_file = if !worktree.exists() {
            None
        } else if let Some(instance) = &owned_instance {
            crate::activity::locate_instance_session_file(instance, &worktree, same_kind_count)
        } else {
            crate::activity::locate_session_file_for(agent, &worktree)
        };
        // The byte we actually tail from: reuse the prior offset only when
        // the snapshot's file matches the current session file; otherwise
        // start fresh (file rotated, first observation, etc.).
        let tail_from = match (snapshot_for_read.as_ref(), current_file.as_ref()) {
            (Some(p), Some(c)) if p == c => snapshot_offset,
            _ => 0,
        };
        let tail_result = current_file
            .as_ref()
            .map(|file| crate::activity::tail_session_for(agent, file, tail_from));
        (current_file, tail_from, tail_result)
    })
    .await;
    // A panicked read leaves the cache as it was; the next tick retries.
    let Ok((current_file, tail_from, tail_result)) = read else {
        return;
    };
    let mut g = app.lock().await;
    // Session hooks and roster changes can land while file I/O is running.
    // Recheck identity AND singleton eligibility before committing or clearing.
    // A newer recorded identity must never receive an older session's stats.
    if !g
        .store
        .workspace_agents(id)
        .is_ok_and(|current| current == roster)
    {
        return;
    }
    let cached = match peer_id {
        Some(peer) => g.agent_events.get(&peer),
        None => g.workspace_events.get(&id),
    };
    let still_at_snapshot = match cached {
        Some(evt) => evt.file_path == snapshot_file && evt.byte_offset == snapshot_offset,
        None => snapshot_file.is_none() && snapshot_offset == 0,
    };
    if !still_at_snapshot {
        return;
    }
    let Some(file) = current_file else {
        // Missing pinned files and ambiguous unpinned instances must not keep
        // model/usage from the session they used to resolve.
        // Keep primary initialization sticky so PTY/permission activity can
        // still advance after a previously scanned transcript disappears.
        if let Some(peer) = peer_id {
            g.agent_events.remove(&peer);
        } else {
            g.workspace_events.remove(&id);
        }
        return;
    };
    let Some(Ok(update)) = tail_result else {
        // Preserve an unchanged session on transient read errors (including
        // Hermes virtual paths), but never show the previous identity's usage.
        if snapshot_file.as_ref() != Some(&file) {
            if let Some(peer) = peer_id {
                g.agent_events.remove(&peer);
            } else {
                g.workspace_events.remove(&id);
            }
        }
        return;
    };
    let evt = match peer_id {
        Some(peer) => g.agent_events.entry(peer).or_default(),
        None => g.workspace_events.entry(id).or_default(),
    };
    crate::activity::apply_tail_update(evt, file, tail_from, update);
    // Only a successful primary scan opens the cold-start activity gate.
    // Once initialized, keep tracking transitions even if this transcript
    // later disappears, becomes ambiguous, or fails to read after replacement.
    if peer_id.is_none() {
        g.workspace_events_scanned.insert(id);
    }
}

#[cfg(test)]
mod instance_event_tests {
    use super::*;
    use crate::app::activity::ActivityState;
    use crate::data::store::{AgentInstanceId, NewWorkspace, Store};
    use crate::pty::session::{AgentKind, SessionStatus};
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use tokio::sync::Mutex;

    const TRANSCRIPT: &str = include_str!("../../tests/fixtures/omp-session.jsonl");

    fn setup(
        worktree: &Path,
    ) -> (
        SharedApp,
        WorkspaceId,
        AgentInstanceId,
        AgentInstanceId,
        PathBuf,
        PathBuf,
    ) {
        let store = Store::open_in_memory().unwrap();
        let repo_id = store.add_repo(worktree, "events", "").unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id,
                name: "events",
                branch: "events",
                worktree_path: worktree,
                yolo: false,
                agent: AgentKind::Omp,
                shared: false,
            })
            .unwrap();
        let primary = store.add_primary_agent(ws, AgentKind::Omp, 0).unwrap();
        let peer = store.add_workspace_agent(ws, AgentKind::Omp).unwrap();
        let primary_file = worktree.join("primary.jsonl");
        let peer_file = worktree.join("peer.jsonl");
        std::fs::write(&primary_file, TRANSCRIPT).unwrap();
        std::fs::write(
            &peer_file,
            TRANSCRIPT
                .replace("gpt-5.6-sol", "peer-model")
                .replace("\"input\":357", "\"input\":1000"),
        )
        .unwrap();
        store
            .set_instance_agent_session(primary.id, primary_file.to_str().unwrap())
            .unwrap();
        store
            .set_instance_agent_session(peer.id, peer_file.to_str().unwrap())
            .unwrap();
        let app = App::new(store, worktree.to_path_buf()).unwrap();
        (
            Arc::new(Mutex::new(app)),
            ws,
            primary.id,
            peer.id,
            primary_file,
            peer_file,
        )
    }

    fn assistant_record(model: &str, tokens: u64, tool: &str) -> String {
        // Keep the real harness envelope and usage schema, varying only the
        // observable signals needed to distinguish sessions and new batches.
        let mut record = TRANSCRIPT
            .lines()
            .rev()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .find(|record| record["message"]["role"] == "assistant")
            .unwrap();
        record["message"]["model"] = model.into();
        record["message"]["usage"]["input"] = tokens.into();
        record["message"]["usage"]["cacheRead"] = 0.into();
        record["message"]["usage"]["cacheWrite"] = 0.into();
        record["message"]["content"] = serde_json::json!([{
            "type": "toolCall",
            "id": format!("{model}-{tool}"),
            "name": tool,
            "arguments": {}
        }]);
        format!("{record}\n")
    }

    fn append(path: &Path, record: &str) {
        std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(record.as_bytes())
            .unwrap();
    }

    fn draw_once(app: &mut App) {
        let backend = ratatui::backend::TestBackend::new(120, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| crate::app::render::draw_for_test(frame, app))
            .unwrap();
    }

    /// A prompt wsx delivers as a bracketed paste reaches the dashboard
    /// without Claude Code's `<pasted_content>` wrapper, whatever the agent.
    #[tokio::test]
    async fn first_user_text_drops_the_pasted_content_wrapper() {
        let dir = tempfile::TempDir::new().unwrap();
        let (app, ws, _, _, primary_file, _) = setup(dir.path());
        let wrapped = "\n\n<pasted_content id=\"6022\">\nReview PR #41\n\nThen report back.\n</pasted_content id=\"6022\">\n";
        let transcript = TRANSCRIPT.replace(
            "Run the bash command 'echo hello from omp' and then tell me what it printed.",
            serde_json::to_string(wrapped).unwrap().trim_matches('\"'),
        );
        assert_ne!(transcript, TRANSCRIPT);
        std::fs::write(&primary_file, transcript).unwrap();
        tail_workspace_events(app.clone(), ws, dir.path().into(), AgentKind::Omp).await;
        let g = app.lock().await;
        assert_eq!(
            g.workspace_events[&ws].first_user_text.as_deref(),
            Some("Review PR #41\n\nThen report back.")
        );
    }

    /// Subagents are gathered from every Claude session in the workspace —
    /// the primary's and each peer's — and the entry goes once none run.
    #[tokio::test]
    async fn subagents_merge_across_claude_instances_and_clear_when_done() {
        let dir = tempfile::TempDir::new().unwrap();
        let worktree = dir.path();
        let store = Store::open_in_memory().unwrap();
        let repo_id = store.add_repo(worktree, "subs", "").unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id,
                name: "subs",
                branch: "subs",
                worktree_path: worktree,
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        store.add_primary_agent(ws, AgentKind::Claude, 0).unwrap();
        let peer = store.add_workspace_agent(ws, AgentKind::Claude).unwrap();
        let app: SharedApp = Arc::new(Mutex::new(App::new(store, worktree.to_path_buf()).unwrap()));
        let agent = |session: &str, id: &str, desc: &str| {
            let file = worktree.join(format!("{session}.jsonl"));
            std::fs::write(&file, "").unwrap();
            let subs = crate::activity::subagents::subagents_dir(&file);
            std::fs::create_dir_all(&subs).unwrap();
            let meta = subs.join(format!("agent-{id}.meta.json"));
            std::fs::write(&meta, serde_json::json!({"description": desc}).to_string()).unwrap();
            (file, meta)
        };
        let (primary_file, primary_meta) = agent("primary", "p1", "from primary");
        let (peer_file, peer_meta) = agent("peer", "q1", "from peer");
        {
            let mut g = app.lock().await;
            let events = |f: &Path| crate::activity::events::WorkspaceEvents {
                file_path: Some(f.to_path_buf()),
                ..Default::default()
            };
            g.workspace_events.insert(ws, events(&primary_file));
            g.agent_events.insert(peer.id, events(&peer_file));
        }
        refresh_subagents(&app, ws, AgentKind::Claude).await;
        {
            let g = app.lock().await;
            let mut got: Vec<&str> = g.workspace_subagents[&ws]
                .iter()
                .map(|s| s.description.as_str())
                .collect();
            got.sort();
            assert_eq!(got, ["from peer", "from primary"]);
        }
        // A peer whose session exited has no subagents left, whatever its
        // meta files say.
        app.lock()
            .await
            .sessions
            .insert_fake_session(peer.id, SessionStatus::Exited { code: 0 });
        refresh_subagents(&app, ws, AgentKind::Claude).await;
        {
            let g = app.lock().await;
            let got: Vec<&str> = g.workspace_subagents[&ws]
                .iter()
                .map(|s| s.description.as_str())
                .collect();
            assert_eq!(got, ["from primary"]);
        }
        let _ = peer_meta;
        std::fs::write(&primary_meta, r#"{"finished": true}"#).unwrap();
        refresh_subagents(&app, ws, AgentKind::Claude).await;
        assert!(!app.lock().await.workspace_subagents.contains_key(&ws));
    }

    /// Each Claude session's total is its own, covers finished subagents,
    /// and outlives the session's process.
    #[tokio::test]
    async fn session_usage_is_per_session_and_includes_subagents() {
        let dir = tempfile::TempDir::new().unwrap();
        let worktree = dir.path();
        let store = Store::open_in_memory().unwrap();
        let repo_id = store.add_repo(worktree, "usage", "").unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id,
                name: "usage",
                branch: "usage",
                worktree_path: worktree,
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        store.add_primary_agent(ws, AgentKind::Claude, 0).unwrap();
        let peer = store.add_workspace_agent(ws, AgentKind::Claude).unwrap();
        let app: SharedApp = Arc::new(Mutex::new(App::new(store, worktree.to_path_buf()).unwrap()));
        let reply = |id: &str, output: u64| {
            let usage = serde_json::json!({"output_tokens": output});
            let v = serde_json::json!({"type": "assistant", "message": {"id": id, "usage": usage}});
            format!("{v}\n")
        };
        let primary_file = worktree.join("primary.jsonl");
        let peer_file = worktree.join("peer.jsonl");
        std::fs::write(&primary_file, reply("m1", 10)).unwrap();
        std::fs::write(&peer_file, reply("p1", 7)).unwrap();
        let subs = crate::activity::subagents::subagents_dir(&primary_file);
        std::fs::create_dir_all(&subs).unwrap();
        std::fs::write(subs.join("agent-a.jsonl"), reply("s1", 500)).unwrap();
        std::fs::write(subs.join("agent-a.meta.json"), r#"{"finished": true}"#).unwrap();
        let mut g = app.lock().await;
        let events = |f: &Path| crate::activity::events::WorkspaceEvents {
            file_path: Some(f.to_path_buf()),
            ..Default::default()
        };
        g.workspace_events.insert(ws, events(&primary_file));
        g.agent_events.insert(peer.id, events(&peer_file));
        g.sessions
            .insert_fake_session(peer.id, SessionStatus::Exited { code: 0 });
        drop(g);
        refresh_session_usage(&app, ws, AgentKind::Claude).await;
        let g = app.lock().await;
        let primary = g.usage_of(&g.workspace_events[&ws]).unwrap();
        assert_eq!(primary.main.total(), 10);
        assert_eq!(primary.subagents.total(), 500);
        let peer = g.usage_of(&g.agent_events[&peer.id]).unwrap();
        assert_eq!(peer.combined().total(), 7);
    }

    /// Codex totals are kept for the primary and peers alike, and agents
    /// whose spending isn't tracked get none.
    #[tokio::test]
    async fn session_usage_covers_codex_and_skips_untracked_agents() {
        let dir = tempfile::TempDir::new().unwrap();
        let worktree = dir.path();
        let store = Store::open_in_memory().unwrap();
        let repo_id = store.add_repo(worktree, "usage", "").unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id,
                name: "usage",
                branch: "usage",
                worktree_path: worktree,
                yolo: false,
                agent: AgentKind::Codex,
                shared: false,
            })
            .unwrap();
        store.add_primary_agent(ws, AgentKind::Codex, 0).unwrap();
        let codex = store.add_workspace_agent(ws, AgentKind::Codex).unwrap();
        let pi = store.add_workspace_agent(ws, AgentKind::Pi).unwrap();
        let app: SharedApp = Arc::new(Mutex::new(App::new(store, worktree.to_path_buf()).unwrap()));
        let log = |name: &str, input: u64| {
            let v = serde_json::json!({"type": "token_usage_record", "payload": {
                "thread_id": name, "response_id": "r1",
                "usage": {"input_tokens": input, "output_tokens": 1}}});
            let path = worktree.join(name);
            std::fs::write(&path, format!("{v}\n")).unwrap();
            crate::activity::events::WorkspaceEvents {
                file_path: Some(path),
                ..Default::default()
            }
        };
        let mut g = app.lock().await;
        g.workspace_events.insert(ws, log("primary", 10));
        g.agent_events.insert(codex.id, log("codex", 20));
        g.agent_events.insert(pi.id, log("pi", 30));
        drop(g);
        refresh_session_usage(&app, ws, AgentKind::Codex).await;
        let g = app.lock().await;
        let total = |e| g.usage_of(e).map(|u| u.combined().total());
        assert_eq!(total(&g.workspace_events[&ws]), Some(11));
        assert_eq!(total(&g.agent_events[&codex.id]), Some(21));
        assert_eq!(total(&g.agent_events[&pi.id]), None);
    }

    /// A scan that fails keeps the last good list rather than reporting
    /// that nothing runs.
    #[tokio::test]
    async fn a_failed_subagent_scan_keeps_the_last_list() {
        let dir = tempfile::TempDir::new().unwrap();
        let worktree = dir.path();
        let store = Store::open_in_memory().unwrap();
        let repo_id = store.add_repo(worktree, "subs", "").unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id,
                name: "subs",
                branch: "subs",
                worktree_path: worktree,
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        store.add_primary_agent(ws, AgentKind::Claude, 0).unwrap();
        let app: SharedApp = Arc::new(Mutex::new(App::new(store, worktree.to_path_buf()).unwrap()));
        let file = worktree.join("sess.jsonl");
        std::fs::write(&file, "").unwrap();
        let subs = crate::activity::subagents::subagents_dir(&file);
        std::fs::create_dir_all(&subs).unwrap();
        std::fs::write(
            subs.join("agent-a1.meta.json"),
            r#"{"description": "kept"}"#,
        )
        .unwrap();
        app.lock().await.workspace_events.insert(
            ws,
            crate::activity::events::WorkspaceEvents {
                file_path: Some(file.clone()),
                ..Default::default()
            },
        );
        refresh_subagents(&app, ws, AgentKind::Claude).await;
        assert_eq!(app.lock().await.workspace_subagents[&ws].len(), 1);
        // The subagents path turns unlistable.
        std::fs::remove_dir_all(&subs).unwrap();
        std::fs::write(&subs, "not a directory").unwrap();
        refresh_subagents(&app, ws, AgentKind::Claude).await;
        assert_eq!(
            app.lock().await.workspace_subagents[&ws][0].description,
            "kept"
        );
    }

    /// The priming pass must leave every workspace scanned with its last
    /// event in hand, so the first frame can sort by real recency.
    #[tokio::test]
    async fn prime_scans_every_workspace_before_returning() {
        let dir = tempfile::TempDir::new().unwrap();
        let (app, ws, _, peer, _, _) = setup(dir.path());
        prime_workspace_events(app.clone(), std::time::Duration::from_secs(5)).await;
        let g = app.lock().await;
        assert!(g.workspace_events_scanned.contains(&ws));
        assert!(g.workspace_events[&ws].latest.is_some());
        assert!(g.agent_events.contains_key(&peer));
    }

    /// An overrun budget returns control to the caller without cancelling
    /// the reads: they finish detached and still initialize the workspace.
    #[tokio::test]
    async fn prime_past_its_budget_keeps_reading_in_the_background() {
        let dir = tempfile::TempDir::new().unwrap();
        let (app, ws, _, _, _, _) = setup(dir.path());
        prime_workspace_events(app.clone(), std::time::Duration::ZERO).await;
        let mut scanned = false;
        for _ in 0..50 {
            if app.lock().await.workspace_events_scanned.contains(&ws) {
                scanned = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(scanned, "detached priming never finished");
    }

    #[tokio::test]
    async fn same_kind_instances_accumulate_independently_without_duplicate_polls() {
        let dir = tempfile::TempDir::new().unwrap();
        let (app, ws, _, peer, primary_file, peer_file) = setup(dir.path());
        // The passed workspace kind must not override the actual instance roster.
        tail_workspace_events(app.clone(), ws, dir.path().into(), AgentKind::Claude).await;
        {
            let g = app.lock().await;
            let primary_events = &g.workspace_events[&ws];
            let peer_events = &g.agent_events[&peer];
            assert_eq!(primary_events.model_id.as_deref(), Some("gpt-5.6-sol"));
            assert_eq!(primary_events.context_tokens, Some(16_485));
            assert_eq!(peer_events.model_id.as_deref(), Some("peer-model"));
            assert_eq!(peer_events.context_tokens, Some(17_128));
            assert_eq!(primary_events.log.len(), 4);
            assert_eq!(peer_events.log.len(), 4);
            assert!(g.workspace_events_scanned.contains(&ws));
        }
        append(
            &primary_file,
            &assistant_record("primary-next", 33_000, "bash"),
        );
        append(&peer_file, &assistant_record("peer-next", 44_000, "read"));
        tokio::join!(
            tail_workspace_events(app.clone(), ws, dir.path().into(), AgentKind::Omp),
            tail_workspace_events(app.clone(), ws, dir.path().into(), AgentKind::Omp),
        );
        tail_workspace_events(app.clone(), ws, dir.path().into(), AgentKind::Omp).await;
        let g = app.lock().await;
        let primary_events = &g.workspace_events[&ws];
        let peer_events = &g.agent_events[&peer];
        assert_eq!(primary_events.log.len(), 5);
        assert_eq!(peer_events.log.len(), 5);
        assert_eq!(primary_events.model_id.as_deref(), Some("primary-next"));
        assert_eq!(primary_events.context_tokens, Some(33_000));
        assert_eq!(peer_events.model_id.as_deref(), Some("peer-next"));
        assert_eq!(peer_events.context_tokens, Some(44_000));
    }

    #[tokio::test]
    async fn peer_rollover_and_missing_identity_reset_only_that_instance() {
        let dir = tempfile::TempDir::new().unwrap();
        let (app, ws, _, peer, _, _) = setup(dir.path());
        tail_workspace_events(app.clone(), ws, dir.path().into(), AgentKind::Omp).await;
        let replacement = dir.path().join("replacement.jsonl");
        std::fs::write(
            &replacement,
            assistant_record("replacement", 55_000, "read"),
        )
        .unwrap();
        {
            let g = app.lock().await;
            g.store
                .set_instance_agent_session(peer, replacement.to_str().unwrap())
                .unwrap();
            // Deliberately do not refresh: the recorded identity leads the
            // dashboard's cached agent_roster.
        }
        tail_workspace_events(app.clone(), ws, dir.path().into(), AgentKind::Omp).await;
        {
            let g = app.lock().await;
            let events = &g.agent_events[&peer];
            assert_eq!(events.model_id.as_deref(), Some("replacement"));
            assert_eq!(events.context_tokens, Some(55_000));
            assert!(events.first_user_text.is_none());
        }
        // Rewind the same path: old context and model must reset too.
        std::fs::write(&replacement, "{}\n").unwrap();
        tail_workspace_events(app.clone(), ws, dir.path().into(), AgentKind::Omp).await;
        {
            let g = app.lock().await;
            let events = &g.agent_events[&peer];
            assert_eq!(events.context_tokens, None);
            assert_eq!(events.model_id, None);
        }
        std::fs::write(
            &replacement,
            assistant_record("replacement", 55_000, "read"),
        )
        .unwrap();
        tail_workspace_events(app.clone(), ws, dir.path().into(), AgentKind::Omp).await;
        std::fs::remove_file(&replacement).unwrap();
        tail_workspace_events(app.clone(), ws, dir.path().into(), AgentKind::Omp).await;
        let g = app.lock().await;
        assert!(!g.agent_events.contains_key(&peer));
        assert_eq!(
            g.workspace_events[&ws].model_id.as_deref(),
            Some("gpt-5.6-sol")
        );
        assert_eq!(g.workspace_events[&ws].context_tokens, Some(16_485));
        assert_eq!(g.workspace_events[&ws].log.len(), 4);
        assert!(g.workspace_events_scanned.contains(&ws));
    }

    #[tokio::test]
    async fn model_variant_id_merges_like_model_id_some_overwrites_none_keeps() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = tempfile::TempDir::new().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        env.set("HOME", home.path());
        let (app, ws, _, _, _, _) = setup(dir.path());
        // A Claude peer: only the Claude parser surfaces the model attachment,
        // and its pinned session resolves under ~/.claude/projects/<cwd>/.
        let abs = std::fs::canonicalize(dir.path()).unwrap();
        let claude_dir = home
            .path()
            .join(".claude/projects")
            .join(crate::activity::events::encode_cwd(&abs));
        std::fs::create_dir_all(&claude_dir).unwrap();
        let claude_file = claude_dir.join("variant-session.jsonl");
        let att = r#"{"attachment":{"type":"model","identity":{"modelId":"claude-opus-5[1m]","marketingName":"Opus 5 (1M context)","knowledgeCutoff":"May 2026"},"text":"x"},"type":"attachment","timestamp":"2026-09-15T13:11:57.747Z"}"#;
        let asst = |model: &str| {
            format!(
                r#"{{"type":"assistant","timestamp":"2026-09-15T13:12:00.000Z","message":{{"model":"{model}","usage":{{"input_tokens":1,"cache_creation_input_tokens":0,"cache_read_input_tokens":9}},"content":[{{"type":"text","text":"hi"}}]}}}}"#
            )
        };
        std::fs::write(&claude_file, format!("{att}\n{}\n", asst("claude-opus-5"))).unwrap();
        let claude = {
            let mut g = app.lock().await;
            let id = g
                .store
                .add_workspace_agent(ws, AgentKind::Claude)
                .unwrap()
                .id;
            g.store
                .set_instance_agent_session(id, "variant-session")
                .unwrap();
            // The tailer reads the cached roster; pick up the new peer.
            g.agent_roster = g.store.all_workspace_agents().unwrap();
            id
        };
        tail_workspace_events(app.clone(), ws, dir.path().into(), AgentKind::Omp).await;
        {
            let g = app.lock().await;
            let events = &g.agent_events[&claude];
            assert_eq!(events.model_id.as_deref(), Some("claude-opus-5"));
            assert_eq!(
                events.model_variant_id.as_deref(),
                Some("claude-opus-5[1m]")
            );
        }
        // A later batch with no attachment updates model_id but must keep
        // the previously seen variant (None never overwrites a prior Some).
        append(&claude_file, &format!("{}\n", asst("claude-sonnet-5")));
        tail_workspace_events(app.clone(), ws, dir.path().into(), AgentKind::Omp).await;
        let g = app.lock().await;
        let events = &g.agent_events[&claude];
        assert_eq!(events.model_id.as_deref(), Some("claude-sonnet-5"));
        assert_eq!(
            events.model_variant_id.as_deref(),
            Some("claude-opus-5[1m]")
        );
    }

    #[tokio::test]
    async fn codex_peer_tail_carries_model_context_tokens_and_window() {
        let dir = tempfile::TempDir::new().unwrap();
        let home = tempfile::TempDir::new().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        env.set("HOME", home.path());
        let (app, ws, _, _, _, _) = setup(dir.path());
        // A codex peer pinned by thread id resolves under ~/.codex/sessions/
        // and reports its own window size, which no Claude/pi log carries.
        let codex_dir = home.path().join(".codex/sessions/2026/09/15");
        std::fs::create_dir_all(&codex_dir).unwrap();
        let codex_file = codex_dir.join("rollout-2026-09-15T15-24-08-codex-thread.jsonl");
        let turn = r#"{"timestamp":"2026-09-15T19:24:15.105Z","type":"turn_context","payload":{"turn_id":"t1","cwd":"/x","model":"gpt-6-astra"}}"#;
        let count = r#"{"timestamp":"2026-09-15T19:26:02.009Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":74254,"cached_input_tokens":73728,"output_tokens":177,"total_tokens":74431},"model_context_window":258400}}}"#;
        std::fs::write(&codex_file, format!("{turn}\n{count}\n")).unwrap();
        let codex = {
            let mut g = app.lock().await;
            let id = g
                .store
                .add_workspace_agent(ws, AgentKind::Codex)
                .unwrap()
                .id;
            g.store
                .set_instance_agent_session(id, "codex-thread")
                .unwrap();
            g.agent_roster = g.store.all_workspace_agents().unwrap();
            id
        };
        tail_workspace_events(app.clone(), ws, dir.path().into(), AgentKind::Omp).await;
        let g = app.lock().await;
        let events = &g.agent_events[&codex];
        assert_eq!(events.model_id.as_deref(), Some("gpt-6-astra"));
        assert_eq!(events.context_tokens, Some(74_254));
        assert_eq!(events.context_window, Some(258_400));
    }

    #[tokio::test]
    async fn missing_primary_does_not_mark_workspace_scanned_from_peer_events() {
        let dir = tempfile::TempDir::new().unwrap();
        let (app, ws, primary, peer, _, _) = setup(dir.path());
        app.lock()
            .await
            .store
            .set_instance_agent_session(primary, dir.path().join("missing.jsonl").to_str().unwrap())
            .unwrap();
        tail_workspace_events(app.clone(), ws, dir.path().into(), AgentKind::Omp).await;
        let mut g = app.lock().await;
        assert!(!g.workspace_events.contains_key(&ws));
        g.test_spawn_session(primary, SessionStatus::Running { pid: 1 });
        draw_once(&mut g);
        assert!(!g.workspace_activity.contains_key(&ws));
        assert!(!g.workspace_needs_attention.contains(&ws));
        assert!(g.pending_bells.is_empty());
        assert_eq!(
            g.agent_events[&peer].model_id.as_deref(),
            Some("peer-model")
        );
        assert_eq!(g.agent_events[&peer].context_tokens, Some(17_128));
        assert_eq!(g.agent_events[&peer].log.len(), 4);
    }

    #[tokio::test]
    async fn missing_primary_after_scan_keeps_activity_and_attention_live() {
        let dir = tempfile::TempDir::new().unwrap();
        let (app, ws, primary, _, _, _) = setup(dir.path());
        tail_workspace_events(app.clone(), ws, dir.path().into(), AgentKind::Omp).await;
        {
            let mut g = app.lock().await;
            g.test_spawn_session(primary, SessionStatus::Running { pid: 1 });
            draw_once(&mut g);
            assert_eq!(g.workspace_events[&ws].context_tokens, Some(16_485));
            assert_eq!(g.workspace_activity[&ws], ActivityState::Complete);
            assert!(g.workspace_needs_attention.remove(&ws));
            assert!(
                g.pending_bells.is_empty(),
                "cold-start completion is silent"
            );
            g.store
                .set_instance_agent_session(
                    primary,
                    dir.path().join("missing.jsonl").to_str().unwrap(),
                )
                .unwrap();
        }
        tail_workspace_events(app.clone(), ws, dir.path().into(), AgentKind::Omp).await;
        let mut g = app.lock().await;
        assert!(
            g.workspace_events
                .get(&ws)
                .and_then(|events| events.context_tokens)
                .is_none(),
            "missing primary must not retain old usage or borrow peer usage"
        );
        let session = g.sessions.get(primary).unwrap();
        session.activity_ms.store(
            crate::util::time::now_ms() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
        draw_once(&mut g);
        assert_eq!(g.workspace_activity[&ws], ActivityState::Active);
        assert!(!g.workspace_needs_attention.contains(&ws));

        let session = g.sessions.get(primary).unwrap();
        session.activity_ms.store(
            (crate::util::time::now_ms() - 10_000) as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
        draw_once(&mut g);
        assert_eq!(g.workspace_activity[&ws], ActivityState::Idle);

        // A fresh primary permission signal must still reach the alert loop,
        // without another successful transcript scan reopening its gate.
        g.workspace_events
            .entry(ws)
            .or_default()
            .pending_tool_uses
            .insert("permission".into(), ("bash".into(), 0));
        draw_once(&mut g);
        assert_eq!(g.workspace_activity[&ws], ActivityState::Awaiting);
        assert!(g.workspace_needs_attention.contains(&ws));
        assert_eq!(g.pending_bells, vec![ActivityState::Awaiting]);
        draw_once(&mut g);
        assert_eq!(g.pending_bells, vec![ActivityState::Awaiting]);
    }

    #[tokio::test]
    async fn unreadable_primary_replacement_keeps_activity_live_without_stale_usage() {
        let dir = tempfile::TempDir::new().unwrap();
        let (app, ws, primary, _, _, _) = setup(dir.path());
        tail_workspace_events(app.clone(), ws, dir.path().into(), AgentKind::Omp).await;
        let replacement = dir.path().join("unreadable.jsonl");
        std::fs::write(&replacement, [0xff, b'\n']).unwrap();
        {
            let mut g = app.lock().await;
            draw_once(&mut g);
            assert_eq!(g.workspace_activity[&ws], ActivityState::Complete);
            g.store
                .set_instance_agent_session(primary, replacement.to_str().unwrap())
                .unwrap();
        }
        tail_workspace_events(app.clone(), ws, dir.path().into(), AgentKind::Omp).await;
        let mut g = app.lock().await;
        assert!(
            g.workspace_events
                .get(&ws)
                .and_then(|events| events.context_tokens)
                .is_none()
        );
        draw_once(&mut g);
        assert_eq!(g.workspace_activity[&ws], ActivityState::Off);
    }

    #[tokio::test]
    async fn stale_roster_cannot_commit_after_recorded_identity_changes() {
        let dir = tempfile::TempDir::new().unwrap();
        let (app, ws, _, peer, _, _) = setup(dir.path());
        let roster = app.lock().await.store.workspace_agents(ws).unwrap();
        let instance = roster.iter().find(|i| i.id == peer).unwrap();
        app.lock()
            .await
            .store
            .set_instance_agent_session(peer, dir.path().join("missing.jsonl").to_str().unwrap())
            .unwrap();
        // Models a tail whose identity snapshot predates a session hook.
        tail_instance_events(
            &app,
            ws,
            dir.path(),
            instance.agent,
            Some(instance),
            &roster,
        )
        .await;
        assert!(!app.lock().await.agent_events.contains_key(&peer));
    }

    #[tokio::test]
    async fn unchanged_hermes_identity_keeps_summary_when_database_tail_fails() {
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        env.set("HOME", home.path());
        std::fs::create_dir_all(home.path().join(".hermes")).unwrap();
        let db = rusqlite::Connection::open(home.path().join(".hermes/state.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, started_at REAL);
             INSERT INTO sessions VALUES ('current', 100);
             CREATE TABLE messages (
                 id INTEGER, session_id TEXT, role TEXT, content TEXT,
                 tool_call_id TEXT, tool_calls TEXT, tool_name TEXT,
                 timestamp REAL, finish_reason TEXT
             );
             INSERT INTO messages VALUES
                 (1, 'current', 'assistant', 'Completed work', NULL, NULL, NULL, 100, 'stop');",
        )
        .unwrap();
        std::fs::create_dir_all(work.path().join(".git/info")).unwrap();
        std::fs::write(
            work.path().join(".git/info/wsx-hermes-spawn-at"),
            "100\ncurrent\n",
        )
        .unwrap();
        let store = Store::open_in_memory().unwrap();
        let repo_id = store.add_repo(work.path(), "hermes", "").unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id,
                name: "hermes",
                branch: "hermes",
                worktree_path: work.path(),
                yolo: false,
                agent: AgentKind::Hermes,
                shared: false,
            })
            .unwrap();
        store.add_primary_agent(ws, AgentKind::Hermes, 0).unwrap();
        let app = Arc::new(Mutex::new(App::new(store, work.path().into()).unwrap()));
        tail_workspace_events(app.clone(), ws, work.path().into(), AgentKind::Hermes).await;
        assert_eq!(
            app.lock().await.workspace_events[&ws]
                .last_assistant_text
                .as_deref(),
            Some("Completed work"),
        );

        // Discovery still resolves the same virtual session, but its message
        // query fails. An I/O error must not erase the last successful summary.
        db.execute_batch("DROP TABLE messages").unwrap();
        tail_workspace_events(app.clone(), ws, work.path().into(), AgentKind::Hermes).await;
        let g = app.lock().await;
        assert_eq!(
            g.workspace_events
                .get(&ws)
                .and_then(|e| e.last_assistant_text.as_deref()),
            Some("Completed work"),
        );
        assert!(g.workspace_events_scanned.contains(&ws));
    }
}

/// Periodically check each live workspace's current git branch against
/// the DB; if claude (or a user) renamed it, update name + branch in the
/// store. Runs forever; cheap when nothing has drifted.
pub async fn branch_drift_poll(app: SharedApp) {
    branch_drift_poll_with(app, |path, lookup| async move {
        crate::git::forge::fetch_workspace_pr(&path, &lookup).await
    })
    .await
}

/// How many workspaces the local loop refreshes at once. Each one costs a
/// handful of git subprocesses plus a transcript read, so an unbounded
/// fan-out would spike the process count on a large fleet.
const LOCAL_POLL_CONCURRENCY: usize = 8;

/// How many PR fetches run at once. Each is several `gh` network round
/// trips; more than a few in flight risks GitHub's secondary rate limit.
const PR_POLL_CONCURRENCY: usize = 4;

/// How often the local loop runs a workspace's git half (branch drift,
/// status, diff). Ticks in between only tail the agent transcript. Focused
/// workspaces skip the throttle and refresh every tick.
const LOCAL_GIT_POLL_MS: i64 = 5_000;

/// [`branch_drift_poll`] with the PR fetch injected, so tests can drive the
/// loop without a remote and without `gh`. Modelled on the liveness
/// injection in `commands::shared::shared_list_records`: production passes
/// `crate::git::forge::fetch_workspace_pr`, tests pass a closure that answers
/// from a table keyed by branch.
///
/// The closure takes owned `(worktree, lookup)` rather than references so
/// the returned future doesn't have to borrow from the loop body.
///
/// Two loops run side by side: [`local_poll`] for everything answered from
/// disk (branch drift, git status, diff, transcripts, processes), and
/// [`pr_poll`] for the `gh` calls. Kept apart so a slow network round trip
/// for one workspace never holds up the local refresh of the rest — before
/// the split, a cold start with N workspaces took N × the `gh` latency to
/// reach the last one.
pub async fn branch_drift_poll_with<F, Fut>(app: SharedApp, fetch_pr: F)
where
    F: Fn(std::path::PathBuf, PrLookup) -> Fut,
    Fut: std::future::Future<Output = crate::error::Result<Option<crate::git::forge::PrStatus>>>,
{
    tokio::join!(local_poll(app.clone()), pr_poll(app, fetch_pr));
}

/// One workspace as both poll loops see it, snapshotted under a brief lock.
struct PollTarget {
    id: WorkspaceId,
    path: std::path::PathBuf,
    lookup: PrLookup,
    prefix: String,
    base_branch: Option<String>,
    agent: crate::pty::session::AgentKind,
    /// See `App::poll_dormant`.
    dormant: bool,
    /// Selected on the dashboard or in an attached pane.
    focused: bool,
    /// Local loop only: skip the git work and refresh just the agent tail.
    agent_only: bool,
}

fn poll_targets(g: &crate::app::App) -> Vec<PollTarget> {
    let view = g.poll_view();
    g.workspaces
        .iter()
        .filter_map(|(_, w)| {
            let repo = g.repos.iter().find(|r| r.id == w.repo_id)?;
            let prefix =
                crate::data::repo::resolve_branch_prefix(repo, &g.store).unwrap_or_default();
            Some(PollTarget {
                focused: view.focused.contains(&w.id),
                id: w.id,
                path: w.worktree_path.clone(),
                lookup: PrLookup::of(w),
                prefix,
                base_branch: repo.base_branch.clone(),
                agent: w.agent,
                dormant: g.poll_dormant(&view, w, repo),
                agent_only: false,
            })
        })
        .collect()
}

/// The local loop's targets. A dormant workspace that already has a git
/// snapshot skips the git work, and keeps its agent tail only while a session
/// runs there, plus one pass after it exits. Others get the git work once per
/// `LOCAL_GIT_POLL_MS` (every tick while focused) and the agent tail always.
fn local_targets(g: &mut crate::app::App, now_ms: i64) -> Vec<PollTarget> {
    let mut live_now = std::collections::HashSet::new();
    let targets: Vec<PollTarget> = poll_targets(g)
        .into_iter()
        .filter_map(|mut t| {
            // Recorded for every target, so a session that exits on the pass
            // its workspace turns dormant still gets the trailing tail.
            let live = g.session_live(t.id);
            if live {
                live_now.insert(t.id);
            }
            let snapshot = g.workspace_status.contains_key(&t.id);
            if t.dormant && snapshot {
                t.agent_only = true;
                return (live || g.dormant_tail_live.contains(&t.id)).then_some(t);
            }
            let git_due = t.focused
                || !snapshot
                || g.git_last_poll_ms
                    .get(&t.id)
                    .is_none_or(|last| now_ms.saturating_sub(*last) >= LOCAL_GIT_POLL_MS);
            t.agent_only = !git_due;
            Some(t)
        })
        .collect();
    for t in targets.iter().filter(|t| !t.agent_only) {
        g.git_last_poll_ms.insert(t.id, now_ms);
    }
    g.dormant_tail_live = live_now;
    targets
}

/// A 2s ticker that never fires missed ticks back to back: after a slow
/// pass the overdue tick fires once, and the next one is due a full period
/// after that.
fn poll_interval() -> tokio::time::Interval {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(2));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    interval
}

async fn local_poll(app: SharedApp) {
    use futures::StreamExt;
    let mut interval = poll_interval();
    loop {
        interval.tick().await;
        let targets = local_targets(&mut *app.lock().await, crate::util::time::now_ms());
        futures::stream::iter(targets)
            .for_each_concurrent(LOCAL_POLL_CONCURRENCY, |t| refresh_local(app.clone(), t))
            .await;

        // Per-workspace process scan. Throttled to once per 10 s globally —
        // lsof returns everything in a single call, so we don't pay per-workspace.
        let should_scan = {
            let g = app.lock().await;
            let now_ms = crate::util::time::now_ms();
            now_ms.saturating_sub(g.last_proc_scan_ms) >= 10_000
        };
        if should_scan {
            let procs = crate::activity::proc::scan().await;
            let worktrees: Vec<(crate::data::store::WorkspaceId, std::path::PathBuf)> = {
                let g = app.lock().await;
                g.workspaces
                    .iter()
                    .map(|(_, w)| (w.id, w.worktree_path.clone()))
                    .collect()
            };
            let worktree_refs: Vec<(crate::data::store::WorkspaceId, &std::path::Path)> = worktrees
                .iter()
                .map(|(id, path)| (*id, path.as_path()))
                .collect();
            let bucketed = crate::activity::proc::bucket_by_worktree(&procs, &worktree_refs);
            let now_ms = crate::util::time::now_ms();
            let mut g = app.lock().await;
            g.workspace_processes = bucketed;
            g.last_proc_scan_ms = now_ms;
        }
    }
}

/// One workspace's local refresh: branch drift, git status, diff stats and
/// the transcript tail. No network.
async fn refresh_local(app: SharedApp, t: PollTarget) {
    let PollTarget {
        id,
        path,
        lookup: PrLookup {
            branch: db_branch, ..
        },
        prefix,
        base_branch,
        agent: ws_agent,
        dormant: _,
        focused: _,
        agent_only,
    } = t;
    if !path.exists() {
        return;
    }
    if agent_only {
        tail_workspace_events(app.clone(), id, path, ws_agent).await;
        refresh_subagents(&app, id, ws_agent).await;
        refresh_session_usage(&app, id, ws_agent).await;
        return;
    }

    // 1) Branch drift.
    if let Ok(current) = crate::git::current_branch(&path).await {
        if current != db_branch && current != "HEAD" {
            let new_name = if prefix.is_empty() {
                current.clone()
            } else {
                let strip = format!("{}/", prefix.trim_end_matches('/'));
                current.strip_prefix(&strip).unwrap_or(&current).to_string()
            };
            let mut g = app.lock().await;
            let _ = g.store.rename_workspace(id, &new_name);
            let _ = g.store.set_workspace_branch(id, &current);
            let _ = g.refresh();
            // Invalidate cached PR state — the new branch may have a
            // different (or no) PR. Clearing the throttle stamp makes the
            // PR loop's next tick poll immediately. A fetch for the old
            // branch already in flight is discarded on landing — see
            // `pr_poll`.
            forget_pr_state(&mut g, id);
            // New branch → different ancestry from `base_branch`,
            // so the cached diff and its throttle stamp are
            // stale. Drop them to force a fresh poll.
            g.workspace_diff.remove(&id);
            g.workspace_diff_per_file.remove(&id);
            g.workspace_ahead_of_base.remove(&id);
            g.workspace_branch_lists.remove(&id);
            g.diff_last_poll_ms.remove(&id);
            g.git_last_poll_ms.remove(&id);
            // Everything below works from the snapshot taken before the
            // rename. Skip the rest; the throttle stamps were cleared
            // above, so the next tick (2s) re-snapshots and refreshes
            // everything for real.
            return;
        }
    }

    // 2) Workspace status — refresh the cache for this workspace.
    if let Ok(status) = crate::git::workspace_status(&path).await {
        let mut g = app.lock().await;
        g.workspace_status.insert(id, status);
    }

    // 2b) Diff stats vs. base branch (for dashboard +N/-M column).
    //     Throttled to once per 10s per workspace: running
    //     `git diff --shortstat <base>...HEAD` on every 2s tick
    //     is wasteful on large repos and the column doesn't need
    //     sub-10s freshness.
    if let Some(base) = base_branch.as_deref() {
        let now_ms = crate::util::time::now_ms();
        let should_poll = {
            let g = app.lock().await;
            g.diff_last_poll_ms
                .get(&id)
                .map(|t| now_ms.saturating_sub(*t) >= 10_000)
                .unwrap_or(true)
        };
        if should_poll {
            {
                let mut g = app.lock().await;
                g.diff_last_poll_ms.insert(id, now_ms);
            }
            if let Some(diff) = crate::git::workspace_diff_stats(&path, base).await {
                let mut g = app.lock().await;
                g.workspace_diff.insert(id, diff);
            }
            let ahead = crate::git::commits_ahead_of(&path, base).await;
            // Only a branch with commits ahead has any to list; skip the
            // log for the common idle case.
            let commits = match ahead {
                Some(0) => Some(Vec::new()),
                Some(_) => match crate::git::branch_commits(&path, base).await {
                    Some(mut commits) => {
                        let n = crate::ui::dashboard::tall::DIFF_BARS;
                        if let Some(recent) = crate::git::recent_commit_stats(&path, base, n).await
                        {
                            crate::git::attach_stats(&mut commits, &recent);
                        }
                        Some(commits)
                    }
                    None => None,
                },
                None => None,
            };
            let files = crate::git::branch_changed_files(&path, base).await;
            let mut g = app.lock().await;
            if let Some(ahead) = ahead {
                g.workspace_ahead_of_base.insert(id, ahead);
            }
            if let Some(files) = &files {
                g.workspace_diff_per_file
                    .insert(id, crate::git::per_file_stats(files));
            }
            // Keep the lists only when this refresh fully succeeded: a
            // failure (say, a base that doesn't resolve) must not leave the
            // previous base's lists showing as current.
            match (commits, files) {
                (Some(commits), Some(files)) => {
                    g.workspace_branch_lists.insert(
                        id,
                        std::sync::Arc::new(crate::git::BranchLists::new(base, commits, files)),
                    );
                }
                _ => {
                    g.workspace_branch_lists.remove(&id);
                }
            }
        }
    }

    // 3) Tail agent session JSONL for events.
    //    Extracted into `tail_workspace_events` so detach handlers
    //    can trigger an immediate refresh on return-to-dashboard
    //    without waiting for the next poll tick. Path/agent are
    //    passed from the snapshot above so the helper doesn't
    //    re-walk `App::workspaces` (would make this loop O(n²)).
    tail_workspace_events(app.clone(), id, path, ws_agent).await;

    // 4) Running Claude subagents, from beside the transcripts the tail
    //    just resolved.
    refresh_subagents(&app, id, ws_agent).await;

    // 5) Tokens the Claude and Codex sessions have spent.
    refresh_session_usage(&app, id, ws_agent).await;
}

/// Drop everything known about `id`'s PR, so the PR loop's next tick fetches
/// it afresh.
fn forget_pr_state(g: &mut crate::app::App, id: WorkspaceId) {
    g.pr_lifecycle.remove(&id);
    g.pr_number.remove(&id);
    g.pr_review.remove(&id);
    g.pr_unresolved.remove(&id);
    g.pr_comments.remove(&id);
    g.pr_last_poll_ms.remove(&id);
    g.pr_last_lookup.remove(&id);
    g.pr_no_pr_streak.remove(&id);
    g.pr_no_pr_refs.remove(&id);
    // The persisted row too, not just these in-memory maps:
    // `wsx waybar menu-entries` and `wsx menubar plugin` are separate
    // short-lived processes that render from scm_cache alone, so a verdict
    // left behind there keeps claiming the OLD PR is approved — under the
    // new branch's name — until a later poll happens to overwrite it.
    let _ = g.store.clear_scm_pr(id);
}

/// Bring the token totals of workspace `id`'s Claude and Codex sessions up
/// to date.
/// Exited sessions keep theirs: what was spent stays spent. A scan that
/// fails leaves the last total in place.
async fn refresh_session_usage(
    app: &SharedApp,
    id: WorkspaceId,
    ws_agent: crate::pty::session::AgentKind,
) {
    use crate::activity::token_usage::{LogFormat, scan};
    let files: Vec<(LogFormat, std::path::PathBuf)> = {
        let g = app.lock().await;
        let roster = g.agent_roster.get(&id).map(Vec::as_slice).unwrap_or(&[]);
        let primary_kind = roster
            .iter()
            .find(|i| i.is_primary)
            .map_or(ws_agent, |p| p.agent);
        let primary = (primary_kind, g.workspace_events.get(&id));
        let peers = roster
            .iter()
            .filter(|i| !i.is_primary)
            .map(|i| (i.agent, g.agent_events.get(&i.id)));
        std::iter::once(primary)
            .chain(peers)
            .filter_map(|(kind, e)| Some((LogFormat::of(kind)?, e?.file_path.clone()?)))
            .collect()
    };
    if files.is_empty() {
        return;
    }
    let scanned = tokio::task::spawn_blocking(move || {
        files
            .into_iter()
            .filter_map(|(format, f)| match scan(format, &f) {
                Ok(usage) => Some((f, usage)),
                Err(e) => {
                    tracing::debug!(path = %f.display(), error = %e, "token usage scan failed; keeping the last total");
                    None
                }
            })
            .collect::<Vec<_>>()
    })
    .await;
    let Ok(scanned) = scanned else { return };
    app.lock().await.session_usage.extend(scanned);
}

/// Rescan the subagents of every Claude session in workspace `id`. The
/// session files come from the tail's caches: the primary's in
/// `workspace_events`, each peer's in `agent_events`. An instance whose
/// session has exited has no subagents left, whatever its files say. A
/// scan that fails leaves the last good list in place.
async fn refresh_subagents(
    app: &SharedApp,
    id: WorkspaceId,
    ws_agent: crate::pty::session::AgentKind,
) {
    use crate::pty::session::{AgentKind, SessionStatus};
    let files: Vec<std::path::PathBuf> = {
        let g = app.lock().await;
        let exited = |inst: crate::data::store::AgentInstanceId| {
            g.sessions.get(inst).is_some_and(|s| {
                matches!(
                    *s.status
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                    SessionStatus::Exited { .. }
                )
            })
        };
        let roster = g.agent_roster.get(&id).map(Vec::as_slice).unwrap_or(&[]);
        let primary_live_claude = match roster.iter().find(|i| i.is_primary) {
            Some(p) => p.agent == AgentKind::Claude && !exited(p.id),
            None => ws_agent == AgentKind::Claude,
        };
        let primary = primary_live_claude
            .then(|| {
                g.workspace_events
                    .get(&id)
                    .and_then(|e| e.file_path.clone())
            })
            .flatten();
        let peers = roster
            .iter()
            .filter(|i| !i.is_primary && i.agent == AgentKind::Claude && !exited(i.id))
            .filter_map(|i| g.agent_events.get(&i.id).and_then(|e| e.file_path.clone()));
        primary.into_iter().chain(peers).collect()
    };
    let scanned = if files.is_empty() {
        Ok(Vec::new())
    } else {
        let now_ms = crate::util::time::now_ms();
        let scan = tokio::task::spawn_blocking(move || {
            let mut all = Vec::new();
            for f in &files {
                all.extend(crate::activity::subagents::scan(f, now_ms)?);
            }
            all.sort_by_key(|s| s.started_ms);
            Ok::<_, std::io::Error>(all)
        })
        .await;
        match scan {
            Ok(result) => result,
            Err(e) => Err(std::io::Error::other(e)),
        }
    };
    let scanned = match scanned {
        Ok(scanned) => scanned,
        Err(e) => {
            tracing::debug!(workspace = id.0, error = %e, "subagent scan failed; keeping the last list");
            return;
        }
    };
    let mut g = app.lock().await;
    if scanned.is_empty() {
        g.workspace_subagents.remove(&id);
    } else {
        g.workspace_subagents.insert(id, scanned);
    }
}

/// PR lifecycle for every workspace, throttled to once per 30s each — `gh`
/// is a network call, so it doesn't run every tick. A branch with no PR
/// backs off further; see [`pr_poll_interval_ms`]. The selected workspace
/// goes first so the row you're looking at fills in soonest.
async fn pr_poll<F, Fut>(app: SharedApp, fetch_pr: F)
where
    F: Fn(std::path::PathBuf, PrLookup) -> Fut,
    Fut: std::future::Future<Output = crate::error::Result<Option<crate::git::forge::PrStatus>>>,
{
    use futures::StreamExt;
    let mut interval = poll_interval();
    loop {
        interval.tick().await;
        let now_ms = crate::util::time::now_ms();
        let probes = ref_probe_targets(&*app.lock().await, now_ms);
        futures::stream::iter(probes)
            .for_each_concurrent(PR_POLL_CONCURRENCY, |t| {
                let app = app.clone();
                async move {
                    let refs = pr_refs(&t.path, &t.lookup).await;
                    record_ref_probe(&mut *app.lock().await, t.id, &t.lookup, refs, now_ms);
                }
            })
            .await;
        let mut due = pr_targets(&*app.lock().await, now_ms);
        // Filesystem checks stay outside the lock the render loop needs.
        due.retain(|t| t.path.exists());
        futures::stream::iter(due)
            .for_each_concurrent(PR_POLL_CONCURRENCY, |t| {
                let app = app.clone();
                let fetch_pr = &fetch_pr;
                async move {
                    // Claimed when the slot opens, not when the pass began:
                    // a row that waited its turn behind slow fetches is
                    // stamped with when it actually went out, so it isn't
                    // due again the moment the pass ends.
                    let (started_ms, maybe_no_pr) = {
                        let mut g = app.lock().await;
                        let Some(started) = claim_pr_poll(&mut g, t.id, &t.lookup, t.focused)
                        else {
                            return;
                        };
                        let lc = g.pr_lifecycle.get(&t.id);
                        (
                            started,
                            lc.is_none_or(|lc| *lc == crate::git::forge::BranchLifecycle::NoPr),
                        )
                    };
                    // Read before the fetch, so a push racing it moves the
                    // refs past this baseline rather than into it.
                    let refs = if maybe_no_pr || t.lookup.review {
                        pr_refs(&t.path, &t.lookup).await
                    } else {
                        None
                    };
                    // Ok(None) → leave any existing cached value alone;
                    // better than clobbering a previously-known state on a
                    // transient network error.
                    if let Ok(Some(status)) = fetch_pr(t.path.clone(), t.lookup.clone()).await {
                        // Before the commit, so a push just ahead of this
                        // fetch resets the streak instead of extending it.
                        if (status.lifecycle == crate::git::forge::BranchLifecycle::NoPr
                            || t.lookup.review)
                            && let Some(refs) = refs
                        {
                            record_no_pr_refs(
                                &mut *app.lock().await,
                                t.id,
                                &t.lookup,
                                refs,
                                started_ms,
                            );
                        }
                        commit_pr_status(&app, t.id, &t.lookup, status, started_ms).await;
                    } else if t.lookup.review {
                        // Not answered yet, so a dormant row must stay due.
                        app.lock().await.pr_last_lookup.remove(&t.id);
                    }
                }
            })
            .await;
        // Settling only keeps number + lifecycle, so skip the review probes.
        let basic = |path: std::path::PathBuf, n: String| async move {
            crate::git::forge::fetch_pr_status_basic(&path, &n).await
        };
        settle_archived_parts(&app, &basic, now_ms).await;
    }
}

/// How `id`'s PR is found right now, or `None` once the workspace is gone.
fn current_lookup(g: &crate::app::App, id: WorkspaceId) -> Option<PrLookup> {
    g.workspaces
        .iter()
        .find(|(_, w)| w.id == id)
        .map(|(_, w)| PrLookup::of(w))
}

/// Whether `id`'s PR was last fetched by a different lookup, as when it has
/// since been tagged or untagged `review`.
fn lookup_changed(g: &crate::app::App, id: WorkspaceId, lookup: &PrLookup) -> bool {
    g.pr_last_lookup.get(&id).is_some_and(|last| last != lookup)
}

/// What has to move before a known result is worth re-asking early: the
/// branch's remote-tracking refs and, for a review workspace, the checked-out
/// commit, since checking a PR out pushes nothing. An ordinary workspace is
/// only re-asked early about having no PR; a review one about any result, as
/// the next checkout can be of another PR.
async fn pr_refs(path: &std::path::Path, lookup: &PrLookup) -> Option<String> {
    let mut refs = crate::git::remote_branch_refs(path, &lookup.branch).await?;
    if lookup.review {
        refs.push_str(&crate::git::head_commit(path).await.ok()?);
    }
    Some(refs)
}

/// Baseline for [`record_ref_probe`]: `id`'s remote-tracking refs as read
/// just before a fetch that found no PR, or any fetch for a review workspace
/// (see [`pr_refs`]). Refs that moved since the previous
/// baseline drop the streak, so this miss counts as the first.
fn record_no_pr_refs(
    g: &mut crate::app::App,
    id: WorkspaceId,
    lookup: &PrLookup,
    refs: String,
    now_ms: i64,
) {
    if current_lookup(g, id).as_ref() == Some(lookup) {
        if g.pr_no_pr_refs.get(&id).is_some_and(|p| p.refs != refs) {
            g.pr_no_pr_streak.remove(&id);
        }
        g.pr_no_pr_refs.insert(
            id,
            crate::app::NoPrRefs {
                refs,
                probed_ms: now_ms,
            },
        );
    }
}

/// The workspaces due a PR fetch, selected one first. A dormant workspace
/// keeps its known PR state; one with none yet is fetched once. A dormant
/// review workspace is also fetched once per run: its state was read back
/// from `scm_cache`, which doesn't say what lookup it answers, and the tag or
/// name may have changed while no dashboard was running.
fn pr_targets(g: &crate::app::App, now_ms: i64) -> Vec<PollTarget> {
    let selected = g.selected_target();
    let mut due: Vec<PollTarget> = poll_targets(g)
        .into_iter()
        .filter(|t| {
            lookup_changed(g, t.id, &t.lookup)
                || (pr_poll_due(g, t.id, t.focused, now_ms)
                    && !(t.dormant
                        && g.pr_lifecycle.contains_key(&t.id)
                        && (!t.lookup.review || g.pr_last_lookup.contains_key(&t.id))))
        })
        .collect();
    due.sort_by_key(|t| selected != Some(crate::app::SelectionTarget::Workspace(t.id)));
    due
}

/// Fetch archived series parts' PRs by number until they're merged or
/// closed, so a slice archived before its merge was polled still settles.
async fn settle_archived_parts<F, Fut>(app: &SharedApp, fetch_pr: &F, now_ms: i64)
where
    F: Fn(std::path::PathBuf, String) -> Fut,
    Fut: std::future::Future<Output = crate::error::Result<Option<crate::git::forge::PrStatus>>>,
{
    use futures::StreamExt;
    let due: Vec<crate::data::series::UnsettledPart> = {
        let mut g = app.lock().await;
        let parts = g.store.unsettled_archived_parts().unwrap_or_default();
        parts
            .into_iter()
            .filter(|p| {
                let key = (p.series_id, p.part);
                let due = g
                    .series_settle_last_ms
                    .get(&key)
                    .is_none_or(|last| now_ms.saturating_sub(*last) >= PR_POLL_INTERVAL_MS);
                if due {
                    g.series_settle_last_ms.insert(key, now_ms);
                }
                due
            })
            .collect()
    };
    futures::stream::iter(due.into_iter().filter(|p| p.repo_path.exists()))
        .for_each_concurrent(PR_POLL_CONCURRENCY, |p| async move {
            if let Ok(Some(status)) = fetch_pr(p.repo_path.clone(), p.pr_number.to_string()).await {
                let mut g = app.lock().await;
                if g.store.set_part_pr(p.series_id, p.part, &status).is_ok() {
                    // In-process writes don't bump data_version, so reload here.
                    g.series = g.store.all_series().unwrap_or_default();
                }
            }
        })
        .await;
}

/// How long a workspace's PR state is trusted before it is fetched again.
const PR_POLL_INTERVAL_MS: i64 = 30_000;

/// Ceiling for the doubling interval of a branch that keeps finding no PR.
/// Also the worst-case pickup delay for a PR whose push moved no
/// remote-tracking ref here (pushed from another clone).
const NO_PR_POLL_MAX_MS: i64 = 300_000;

/// The PR poll interval for `id`: doubles per consecutive no-PR result up to
/// [`NO_PR_POLL_MAX_MS`], except while focused.
fn pr_poll_interval_ms(g: &crate::app::App, id: WorkspaceId, focused: bool) -> i64 {
    let streak = g.pr_no_pr_streak.get(&id).copied().unwrap_or(0);
    if focused || streak == 0 {
        return PR_POLL_INTERVAL_MS;
    }
    PR_POLL_INTERVAL_MS
        .saturating_mul(1 << streak.min(16))
        .min(NO_PR_POLL_MAX_MS)
}

fn pr_poll_due(g: &crate::app::App, id: WorkspaceId, focused: bool, now_ms: i64) -> bool {
    let interval = pr_poll_interval_ms(g, id, focused);
    g.pr_last_poll_ms
        .get(&id)
        .is_none_or(|last| now_ms.saturating_sub(*last) >= interval)
}

/// The backed-off no-PR workspaces whose remote-tracking refs are due a
/// local re-read: unfocused, not yet due a fetch, and unprobed for a base
/// interval. Dormant review workspaces too, whatever PR they have, since
/// nothing else would notice another PR being checked out there.
/// See [`record_ref_probe`].
fn ref_probe_targets(g: &crate::app::App, now_ms: i64) -> Vec<PollTarget> {
    poll_targets(g)
        .into_iter()
        .filter(|t| {
            if t.dormant {
                return t.lookup.review;
            }
            !t.focused
                && g.pr_no_pr_streak.contains_key(&t.id)
                && !pr_poll_due(g, t.id, false, now_ms)
        })
        .filter(|t| {
            g.pr_no_pr_refs
                .get(&t.id)
                .is_some_and(|p| now_ms.saturating_sub(p.probed_ms) >= PR_POLL_INTERVAL_MS)
        })
        .collect()
}

/// Record a re-read of `id`'s remote-tracking refs. Refs that moved since
/// the last no-PR fetch mean a push, so the backoff is dropped and the
/// workspace is due a fetch at the base interval. A review workspace may now
/// have another PR checked out, so what's known is dropped with it.
fn record_ref_probe(
    g: &mut crate::app::App,
    id: WorkspaceId,
    lookup: &PrLookup,
    refs: Option<String>,
    now_ms: i64,
) {
    if current_lookup(g, id).as_ref() != Some(lookup) {
        return;
    }
    let Some(probe) = g.pr_no_pr_refs.get_mut(&id) else {
        return;
    };
    probe.probed_ms = now_ms;
    if refs.is_some_and(|r| r != probe.refs) {
        if lookup.review {
            forget_pr_state(g, id);
            return;
        }
        g.pr_no_pr_refs.remove(&id);
        g.pr_no_pr_streak.remove(&id);
    }
}

/// Stamp `id`'s PR fetch as starting now, if it is still due and still on
/// `branch`, and return the stamp. `None` means another path fetched it
/// since the pass took its snapshot, or the workspace is gone, or drift
/// moved it off `branch` while it queued. That last case must not stamp:
/// drift cleared the throttle so the next tick fetches the new branch at
/// once, and a stamp here would push that back a full interval for a fetch
/// `commit_pr_status` would only discard.
fn claim_pr_poll(
    g: &mut crate::app::App,
    id: WorkspaceId,
    lookup: &PrLookup,
    focused: bool,
) -> Option<i64> {
    if current_lookup(g, id).as_ref() != Some(lookup) {
        return None;
    }
    if lookup_changed(g, id, lookup) {
        // What's cached is the answer to a different question.
        forget_pr_state(g, id);
    }
    let now_ms = crate::util::time::now_ms();
    if !pr_poll_due(g, id, focused, now_ms) {
        return None;
    }
    g.pr_last_poll_ms.insert(id, now_ms);
    g.pr_last_lookup.insert(id, lookup.clone());
    Some(now_ms)
}

async fn commit_pr_status(
    app: &SharedApp,
    id: WorkspaceId,
    fetched: &PrLookup,
    status: crate::git::forge::PrStatus,
    now_ms: i64,
) {
    let mut g = app.lock().await;
    // The local loop may have renamed the branch while this fetch was in
    // flight. Committing it would file the old branch's PR under the new
    // name and undo the drift invalidation — drop it; the cleared throttle
    // stamp has the next tick fetch for the new branch.
    if current_lookup(&g, id).as_ref() != Some(fetched) {
        return;
    }
    g.pr_lifecycle.insert(id, status.lifecycle);
    if status.lifecycle == crate::git::forge::BranchLifecycle::NoPr {
        *g.pr_no_pr_streak.entry(id).or_insert(0) += 1;
    } else {
        g.pr_no_pr_streak.remove(&id);
        if !fetched.review {
            g.pr_no_pr_refs.remove(&id);
        }
    }
    match status.number {
        Some(n) => {
            g.pr_number.insert(id, n);
        }
        None => {
            g.pr_number.remove(&id);
        }
    }
    // Removed, not left alone, when the verdict is gone: a new commit on a
    // protected branch dismisses an approval, and a stale tick would claim
    // the PR is still ready to merge.
    match status.review {
        Some(d) => {
            g.pr_review.insert(id, d);
        }
        None => {
            g.pr_review.remove(&id);
        }
    }
    // Same removal rule as the verdict: a probe that couldn't answer must
    // not leave a stale count behind.
    match status.unresolved {
        Some(n) => {
            g.pr_unresolved.insert(id, n);
        }
        None => {
            g.pr_unresolved.remove(&id);
        }
    }
    match status.comments {
        Some(n) => {
            g.pr_comments.insert(id, n);
        }
        None => {
            g.pr_comments.remove(&id);
        }
    }
    // Write-through so `wsx waybar menu-entries` (a separate short-lived
    // process) sees PR state without calling gh.
    let _ = g.store.upsert_scm_pr(id, &status, now_ms / 1000);
}

#[cfg(test)]
mod pr_commit_tests {
    use super::*;
    use crate::git::forge::{BranchLifecycle, PrStatus};
    use std::sync::Arc;
    use tokio::sync::Mutex;

    /// The lookup of an untagged workspace on `branch`.
    fn on(branch: &str) -> PrLookup {
        PrLookup::new("", branch, &[] as &[&str])
    }

    fn open_pr(number: u32) -> PrStatus {
        PrStatus {
            lifecycle: BranchLifecycle::PrOpen,
            number: Some(number),
            url: None,
            review: None,
            unresolved: None,
            comments: None,
        }
    }

    /// A row is stamped when its fetch goes out, and is not due again for
    /// the full interval — even when its pass started long before.
    #[tokio::test]
    async fn a_claim_stamps_the_row_and_holds_it_for_the_interval() {
        let store = crate::data::store::Store::open_in_memory().unwrap();
        let mut app = crate::app::App::new(store, "/tmp/wsx-test".into()).unwrap();
        let ws = app.test_workspace("claimed");

        let started = claim_pr_poll(&mut app, ws, &on("wsx/claimed"), false)
            .expect("a never-polled row is due");
        assert_eq!(app.pr_last_poll_ms.get(&ws), Some(&started));
        assert!(claim_pr_poll(&mut app, ws, &on("wsx/claimed"), false).is_none());
        assert!(!pr_poll_due(
            &app,
            ws,
            false,
            started + PR_POLL_INTERVAL_MS - 1
        ));
        assert!(pr_poll_due(&app, ws, false, started + PR_POLL_INTERVAL_MS));
    }

    /// A row that drifted while it queued is not claimed for its old
    /// branch, and is left unstamped so the new branch is fetched next tick.
    #[tokio::test]
    async fn a_drifted_row_is_not_claimed_or_stamped() {
        let store = crate::data::store::Store::open_in_memory().unwrap();
        let mut app = crate::app::App::new(store, "/tmp/wsx-test".into()).unwrap();
        let ws = app.test_workspace("drifted");

        assert!(claim_pr_poll(&mut app, ws, &on("wsx/old-name"), false).is_none());
        assert!(!app.pr_last_poll_ms.contains_key(&ws));
        assert!(claim_pr_poll(&mut app, ws, &on("wsx/drifted"), false).is_some());
    }

    /// The PR loop runs beside the local loop, so a fetch can still be in
    /// flight when drift renames the branch. Landing it would file the old
    /// branch's PR under the new name; it must be dropped instead.
    #[tokio::test]
    async fn a_fetch_for_a_superseded_branch_is_dropped() {
        let store = crate::data::store::Store::open_in_memory().unwrap();
        let mut app = crate::app::App::new(store, "/tmp/wsx-test".into()).unwrap();
        let ws = app.test_workspace("drifted");
        let app = Arc::new(Mutex::new(app));

        commit_pr_status(&app, ws, &on("wsx/old-name"), open_pr(7), 0).await;
        assert!(!app.lock().await.pr_number.contains_key(&ws));

        commit_pr_status(&app, ws, &on("wsx/drifted"), open_pr(8), 0).await;
        assert_eq!(app.lock().await.pr_number.get(&ws), Some(&8));
    }

    /// Tagging a workspace `review` changes which PR it is about: it is due
    /// at once, and nothing from the old lookup survives or lands late.
    #[tokio::test]
    async fn tagging_review_drops_the_old_answer_and_refetches() {
        let store = crate::data::store::Store::open_in_memory().unwrap();
        let mut app = crate::app::App::new(store, "/tmp/wsx-test".into()).unwrap();
        let ws = app.test_workspace("pr-12");
        let before = on("wsx/pr-12");
        let started = claim_pr_poll(&mut app, ws, &before, false).unwrap();
        // Merged, so dormant: the change must wake it.
        app.pr_lifecycle.insert(ws, BranchLifecycle::PrMerged);
        app.pr_number.insert(ws, 3);
        assert!(pr_targets(&app, started + PR_POLL_INTERVAL_MS).is_empty());

        app.store.add_workspace_tag(ws, "review").unwrap();
        app.refresh().unwrap();
        let targets = pr_targets(&app, started);
        assert_eq!(targets.len(), 1);
        let lookup = targets[0].lookup.clone();
        assert_eq!((lookup.review, lookup.number), (true, Some(12)));

        assert!(claim_pr_poll(&mut app, ws, &lookup, false).is_some());
        assert!(!app.pr_number.contains_key(&ws), "old PR forgotten");
        assert!(pr_targets(&app, started).is_empty(), "claimed");

        let app = Arc::new(Mutex::new(app));
        commit_pr_status(&app, ws, &before, open_pr(3), 0).await;
        assert!(!app.lock().await.pr_number.contains_key(&ws));
        commit_pr_status(&app, ws, &lookup, open_pr(12), 0).await;
        assert_eq!(app.lock().await.pr_number.get(&ws), Some(&12));
    }

    /// A `review` workspace merged into dormancy, with the cursor elsewhere,
    /// as a fresh start reads it back from `scm_cache`.
    fn seeded_merged_review(name: &str) -> (crate::app::App, WorkspaceId) {
        let dir = std::path::PathBuf::from("/tmp/wsx-test");
        let store = crate::data::store::Store::open_in_memory().unwrap();
        let mut app = crate::app::App::new(store, dir).unwrap();
        let ws = app.test_workspace(name);
        app.store.add_workspace_tag(ws, "review").unwrap();
        let merged = PrStatus {
            lifecycle: BranchLifecycle::PrMerged,
            ..open_pr(3)
        };
        app.store.upsert_scm_pr(ws, &merged, 1).unwrap();
        app.refresh().unwrap();
        // Seeding skips a workspace whose worktree is gone.
        app.workspaces[0].1.worktree_path = std::env::temp_dir();
        app.seed_from_scm_cache();
        assert_eq!(app.pr_number.get(&ws), Some(&3));
        (app, ws)
    }

    #[tokio::test]
    async fn a_merged_review_row_from_the_cache_is_fetched_once_per_run() {
        let (mut app, ws) = seeded_merged_review("pr-12");
        let lookup = pr_targets(&app, 0)
            .pop()
            .expect("due despite dormancy")
            .lookup;
        let at = claim_pr_poll(&mut app, ws, &lookup, false).unwrap();
        assert!(pr_targets(&app, at + PR_POLL_INTERVAL_MS).is_empty());
    }

    #[tokio::test]
    async fn checking_out_another_pr_wakes_a_merged_review_workspace() {
        let (mut app, ws) = seeded_merged_review("looking");
        let lookup = current_lookup(&app, ws).unwrap();
        let at = claim_pr_poll(&mut app, ws, &lookup, false).unwrap();
        record_no_pr_refs(&mut app, ws, &lookup, "aaa".into(), at);
        let app = Arc::new(Mutex::new(app));
        let merged = PrStatus {
            lifecycle: BranchLifecycle::PrMerged,
            ..open_pr(10)
        };
        commit_pr_status(&app, ws, &lookup, merged, at).await;

        let mut g = app.lock().await;
        let at = at + PR_POLL_INTERVAL_MS;
        assert_eq!(ref_probe_targets(&g, at).len(), 1);
        record_ref_probe(&mut g, ws, &lookup, Some("aaa".into()), at);
        assert!(pr_targets(&g, at).is_empty(), "same commit stays dormant");
        record_ref_probe(&mut g, ws, &lookup, Some("bbb".into()), at);
        assert!(!g.pr_number.contains_key(&ws));
        assert_eq!(pr_targets(&g, at).len(), 1);
    }
}

#[cfg(test)]
mod external_change_polling_tests {
    use super::*;
    use crate::data::store::{NewWorkspace, Store};

    /// Simulates the bug from issue #70: the dashboard process is holding a
    /// snapshot of workspaces; a separate process (e.g. `wsx workspace
    /// create` driven by Claude during a related-repos flow) writes a new
    /// workspace to the same DB. `poll_external_changes` must pick it up.
    #[test]
    fn poll_external_changes_pulls_in_workspace_added_by_other_process() {
        let dir = tempfile::TempDir::new().unwrap();
        let db = dir.path().join("wsx.db");

        // The "TUI" process: opens the store, starts the App.
        let store_tui = Store::open(&db).unwrap();
        let repo_id = store_tui
            .add_repo(std::path::Path::new("/work/backend"), "backend", "")
            .unwrap();
        let mut app = App::new(store_tui, std::path::PathBuf::from("/tmp/wsx-poll-test")).unwrap();
        assert!(app.workspaces.is_empty(), "no workspaces at startup");

        // The "CLI" process: separate connection, writes a new workspace.
        let store_cli = Store::open(&db).unwrap();
        store_cli
            .insert_workspace(&NewWorkspace {
                repo_id,
                name: "from-cli",
                branch: "backend/from-cli",
                worktree_path: std::path::Path::new("/wt/from-cli"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();

        // Back in the TUI: the next tick polls and must pick the new row up.
        let changed = app.poll_external_changes();
        assert!(changed, "external commit should trigger a refresh");
        assert_eq!(app.workspaces.len(), 1);
        assert_eq!(app.workspaces[0].1.name, "from-cli");

        // And a second poll with no further writes must be a no-op so we
        // don't churn refresh every tick.
        assert!(
            !app.poll_external_changes(),
            "idle poll must not trigger refresh"
        );
    }
}

#[cfg(test)]
mod series_settle_tests {
    use super::*;
    use crate::data::store::{NewWorkspace, Store};
    use crate::git::forge::{BranchLifecycle, PrStatus};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Mutex;

    fn pr(lifecycle: BranchLifecycle, n: u32) -> PrStatus {
        PrStatus {
            lifecycle,
            number: Some(n),
            url: None,
            review: None,
            unresolved: None,
            comments: None,
        }
    }

    /// An app whose series has archived part 1 (PR #10 in `first`) and
    /// live part 2. The repo dir is real so the existence check passes.
    fn app_with_archived_part(first: BranchLifecycle) -> (SharedApp, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        let repo = store.add_repo(dir.path(), "r", "x").unwrap();
        let ws = |name: &str| {
            store
                .insert_workspace(&NewWorkspace {
                    repo_id: repo,
                    name,
                    branch: &format!("x/{name}"),
                    worktree_path: &dir.path().join(name),
                    yolo: false,
                    agent: crate::pty::session::AgentKind::Claude,
                    shared: false,
                })
                .unwrap()
        };
        let (a, b) = (ws("a"), ws("b"));
        store.continue_series(a, b).unwrap();
        store.upsert_scm_pr(a, &pr(first, 10), 1).unwrap();
        store.delete_workspace(a).unwrap();
        let app = crate::app::App::new(store, "/tmp/wsx-test".into()).unwrap();
        (Arc::new(Mutex::new(app)), dir)
    }

    fn part1(app: &crate::app::App) -> Option<BranchLifecycle> {
        app.series[0].parts[0].pr_lifecycle
    }

    #[tokio::test]
    async fn archived_open_part_settles_to_merged() {
        let (app, _dir) = app_with_archived_part(BranchLifecycle::PrOpen);
        let fetch = |_p: std::path::PathBuf, branch: String| async move {
            assert_eq!(branch, "10", "fetched by PR number");
            Ok(Some(pr(BranchLifecycle::PrMerged, 10)))
        };
        settle_archived_parts(&app, &fetch, 1_000_000).await;
        let g = app.lock().await;
        assert!(g.store.unsettled_archived_parts().unwrap().is_empty());
        assert_eq!(
            part1(&g),
            Some(BranchLifecycle::PrMerged),
            "App.series reloaded"
        );
    }

    #[tokio::test]
    async fn settled_parts_are_not_fetched() {
        let (app, _dir) = app_with_archived_part(BranchLifecycle::PrMerged);
        let fetch = |_p: std::path::PathBuf, _b: String| async move {
            panic!("a settled part must not be fetched");
            #[allow(unreachable_code)]
            Ok(None)
        };
        settle_archived_parts(&app, &fetch, 1_000_000).await;
    }

    #[tokio::test]
    async fn settle_is_throttled() {
        let (app, _dir) = app_with_archived_part(BranchLifecycle::PrOpen);
        let calls = Arc::new(AtomicUsize::new(0));
        let fetch = |_p: std::path::PathBuf, _b: String| {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            }
        };
        settle_archived_parts(&app, &fetch, 1_000_000).await;
        settle_archived_parts(&app, &fetch, 1_000_000 + PR_POLL_INTERVAL_MS - 1).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        settle_archived_parts(&app, &fetch, 1_000_000 + PR_POLL_INTERVAL_MS).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn failed_fetch_leaves_snapshot() {
        let (app, _dir) = app_with_archived_part(BranchLifecycle::PrOpen);
        let fetch = |_p: std::path::PathBuf, _b: String| async move {
            Err(crate::error::Error::Git("offline".into()))
        };
        settle_archived_parts(&app, &fetch, 1_000_000).await;
        let g = app.lock().await;
        assert_eq!(part1(&g), Some(BranchLifecycle::PrOpen));
        assert_eq!(g.store.unsettled_archived_parts().unwrap().len(), 1);
    }
}

#[cfg(test)]
mod dormancy_tests {
    use super::*;
    use crate::app::SelectionTarget;
    use crate::data::hide_rules::{HideRule, HideRules};
    use crate::git::forge::BranchLifecycle;
    use crate::pty::session::SessionStatus;

    fn app() -> crate::app::App {
        let store = crate::data::store::Store::open_in_memory().unwrap();
        crate::app::App::new(store, "/tmp/wsx-test".into()).unwrap()
    }

    fn ids(targets: &[PollTarget]) -> Vec<WorkspaceId> {
        targets.iter().map(|t| t.id).collect()
    }

    /// `ws` with a git snapshot and a merged PR, cursor elsewhere.
    fn merged(app: &mut crate::app::App, name: &str) -> WorkspaceId {
        let ws = app.test_workspace(name);
        app.workspace_status.insert(ws, Default::default());
        app.pr_lifecycle.insert(ws, BranchLifecycle::PrMerged);
        ws
    }

    #[tokio::test]
    async fn merged_workspace_sleeps_until_the_cursor_lands_on_it() {
        let mut app = app();
        let ws = merged(&mut app, "done");
        assert!(local_targets(&mut app, 0).is_empty());
        assert!(pr_targets(&app, 0).is_empty());

        app.dashboard.selection = Some(SelectionTarget::Workspace(ws));
        assert_eq!(ids(&local_targets(&mut app, 0)), vec![ws]);
        assert_eq!(ids(&pr_targets(&app, 0)), vec![ws]);
    }

    #[tokio::test]
    async fn dormant_workspace_still_gets_a_first_snapshot() {
        let mut app = app();
        let ws = merged(&mut app, "fresh");
        app.workspace_status.remove(&ws);
        let targets = local_targets(&mut app, 0);
        assert_eq!(ids(&targets), vec![ws]);
        assert!(!targets[0].agent_only);
    }

    #[tokio::test]
    async fn collapsed_hidden_group_sleeps_until_expanded() {
        let mut app = app();
        let ws = app.test_workspace("parked");
        app.workspace_status.insert(ws, Default::default());
        app.pr_lifecycle.insert(ws, BranchLifecycle::PrOpen);
        let rule = HideRule::tag("parked");
        let repo = app.workspaces[0].0;
        app.repos[0].hide_rules = HideRules::parse(Some("tag:parked"));
        app.workspaces[0].1.tags = vec!["parked".into()];
        assert!(local_targets(&mut app, 0).is_empty());
        assert!(pr_targets(&app, 0).is_empty());

        app.dashboard.filter = Some("park".into());
        assert_eq!(
            ids(&pr_targets(&app, 0)),
            vec![ws],
            "a filter shows hidden rows"
        );
        app.dashboard.filter = None;

        app.modal = Some(crate::ui::modal::Modal::UpdatesPanel {
            selected: 0,
            filter: Some("park".into()),
        });
        assert_eq!(
            ids(&pr_targets(&app, 0)),
            vec![ws],
            "so does the updates panel's"
        );
        app.modal = None;

        app.dashboard.expanded_hidden.insert((repo, rule));
        assert_eq!(ids(&local_targets(&mut app, 0)), vec![ws]);
        assert_eq!(ids(&pr_targets(&app, 0)), vec![ws]);
    }

    #[tokio::test]
    async fn dormant_workspace_tails_its_agent_while_live_and_once_after() {
        let mut app = app();
        let ws = merged(&mut app, "agent");
        let inst = app
            .store
            .add_workspace_agent(ws, crate::pty::session::AgentKind::Claude)
            .unwrap();
        app.refresh().unwrap();
        app.workspace_status.insert(ws, Default::default());
        app.pr_lifecycle.insert(ws, BranchLifecycle::PrMerged);
        app.test_spawn_session(inst.id, SessionStatus::Running { pid: 2 });

        let targets = local_targets(&mut app, 0);
        assert_eq!(ids(&targets), vec![ws]);
        assert!(targets[0].agent_only);

        *app.sessions.get(inst.id).unwrap().status.write().unwrap() =
            SessionStatus::Exited { code: 0 };
        assert_eq!(
            ids(&local_targets(&mut app, 0)),
            vec![ws],
            "trailing pass after exit"
        );
        assert!(local_targets(&mut app, 0).is_empty());
    }

    #[tokio::test]
    async fn any_attached_pane_wakes_its_workspace() {
        let mut app = app();
        let ws = merged(&mut app, "split");
        let inst = app
            .store
            .add_workspace_agent(ws, crate::pty::session::AgentKind::Claude)
            .unwrap();
        app.view = crate::ui::View::Attached(crate::ui::AttachedState::single(
            crate::ui::split::AttachTarget {
                workspace_id: ws,
                instance: inst.id,
            },
        ));
        assert_eq!(ids(&pr_targets(&app, 0)), vec![ws]);
    }

    /// A session that exits on the pass its workspace turns dormant still
    /// gets the trailing tail.
    #[tokio::test]
    async fn exit_while_losing_focus_still_gets_the_trailing_tail() {
        let mut app = app();
        let ws = merged(&mut app, "leaving");
        let inst = app
            .store
            .add_workspace_agent(ws, crate::pty::session::AgentKind::Claude)
            .unwrap();
        app.refresh().unwrap();
        app.workspace_status.insert(ws, Default::default());
        app.pr_lifecycle.insert(ws, BranchLifecycle::PrMerged);
        app.test_spawn_session(inst.id, SessionStatus::Running { pid: 2 });
        app.dashboard.selection = Some(SelectionTarget::Workspace(ws));
        let targets = local_targets(&mut app, 0);
        assert!(!targets[0].agent_only, "focused: full refresh");

        app.dashboard.selection = None;
        *app.sessions.get(inst.id).unwrap().status.write().unwrap() =
            SessionStatus::Exited { code: 0 };
        let targets = local_targets(&mut app, 0);
        assert_eq!(ids(&targets), vec![ws]);
        assert!(targets[0].agent_only);
        assert!(local_targets(&mut app, 0).is_empty());
    }
}

#[cfg(test)]
mod git_cadence_tests {
    use super::*;
    use crate::app::SelectionTarget;

    fn app() -> crate::app::App {
        let store = crate::data::store::Store::open_in_memory().unwrap();
        crate::app::App::new(store, "/tmp/wsx-test".into()).unwrap()
    }

    /// Whether the pass at `now_ms` runs `ws`'s git half; panics if `ws`
    /// isn't polled at all.
    fn git_due(app: &mut crate::app::App, ws: WorkspaceId, now_ms: i64) -> bool {
        let targets = local_targets(app, now_ms);
        let t = targets.iter().find(|t| t.id == ws).expect("polled");
        !t.agent_only
    }

    #[tokio::test]
    async fn unfocused_workspace_runs_git_every_five_seconds_and_tails_every_tick() {
        let mut app = app();
        let ws = app.test_workspace("bg");
        app.workspace_status.insert(ws, Default::default());
        let due: Vec<bool> = [0, 2_000, 4_000, 6_000, 8_000, 10_000, 12_000]
            .into_iter()
            .map(|t| git_due(&mut app, ws, t))
            .collect();
        assert_eq!(due, [true, false, false, true, false, false, true]);
    }

    #[tokio::test]
    async fn focused_workspace_runs_git_every_tick() {
        let mut app = app();
        let ws = app.test_workspace("here");
        app.workspace_status.insert(ws, Default::default());
        app.dashboard.selection = Some(SelectionTarget::Workspace(ws));
        assert!(
            [0, 2_000, 4_000]
                .into_iter()
                .all(|t| git_due(&mut app, ws, t))
        );

        // Leaving it starts the 5s clock from its last git pass.
        app.dashboard.selection = None;
        assert!(!git_due(&mut app, ws, 6_000));
        assert!(git_due(&mut app, ws, 9_000));
    }

    #[tokio::test]
    async fn cursor_landing_refreshes_on_the_next_tick() {
        let mut app = app();
        let ws = app.test_workspace("land");
        app.workspace_status.insert(ws, Default::default());
        assert!(git_due(&mut app, ws, 0));
        app.dashboard.selection = Some(SelectionTarget::Workspace(ws));
        assert!(git_due(&mut app, ws, 2_000));
    }

    #[tokio::test]
    async fn workspace_without_a_snapshot_runs_git_every_tick() {
        let mut app = app();
        let ws = app.test_workspace("new");
        assert!(git_due(&mut app, ws, 0));
        assert!(git_due(&mut app, ws, 2_000));
    }

    /// Branch drift, detach and the digest's manual refresh clear the stamp.
    #[tokio::test]
    async fn cleared_stamp_refreshes_on_the_next_tick() {
        let mut app = app();
        let ws = app.test_workspace("drift");
        app.workspace_status.insert(ws, Default::default());
        assert!(git_due(&mut app, ws, 0));
        app.git_last_poll_ms.remove(&ws);
        assert!(git_due(&mut app, ws, 2_000));

        crate::app::session::schedule_detach_refresh(&mut app, [ws]);
        assert!(git_due(&mut app, ws, 4_000));
    }
}

#[cfg(test)]
mod no_pr_backoff_tests {
    use super::*;
    use crate::app::SelectionTarget;
    use crate::git::forge::{BranchLifecycle, PrStatus};
    use std::sync::Arc;
    use tokio::sync::Mutex;

    /// The lookup of an untagged workspace on `branch`.
    fn on(branch: &str) -> PrLookup {
        PrLookup::new("", branch, &[] as &[&str])
    }

    fn status(lifecycle: BranchLifecycle) -> PrStatus {
        PrStatus {
            lifecycle,
            number: (lifecycle != BranchLifecycle::NoPr).then_some(7),
            url: None,
            review: None,
            unresolved: None,
            comments: None,
        }
    }

    fn shared(name: &str) -> (SharedApp, WorkspaceId) {
        let store = crate::data::store::Store::open_in_memory().unwrap();
        let mut app = crate::app::App::new(store, "/tmp/wsx-test".into()).unwrap();
        let ws = app.test_workspace(name);
        (Arc::new(Mutex::new(app)), ws)
    }

    /// Commit a poll result stamped at `at`, as `pr_poll` would.
    async fn poll_at(app: &SharedApp, ws: WorkspaceId, branch: &str, lc: BranchLifecycle, at: i64) {
        app.lock().await.pr_last_poll_ms.insert(ws, at);
        commit_pr_status(app, ws, &on(branch), status(lc), at).await;
    }

    /// The gap until the row is next due, scanning in 1s steps from `from`.
    fn next_due_gap(g: &crate::app::App, from: i64) -> i64 {
        (0..=NO_PR_POLL_MAX_MS / 1000)
            .map(|s| s * 1000)
            .find(|gap| !pr_targets(g, from + gap).is_empty())
            .expect("due within the cap")
    }

    #[tokio::test]
    async fn no_pr_branch_backs_off_doubling_up_to_the_cap() {
        let (app, ws) = shared("nopr");
        let mut gaps = Vec::new();
        let mut at = 1_000_000;
        for _ in 0..6 {
            poll_at(&app, ws, "wsx/nopr", BranchLifecycle::NoPr, at).await;
            let gap = next_due_gap(&*app.lock().await, at);
            gaps.push(gap);
            at += gap;
        }
        assert_eq!(
            gaps,
            vec![60_000, 120_000, 240_000, 300_000, 300_000, 300_000]
        );
    }

    #[tokio::test]
    async fn finding_a_pr_restores_the_base_interval() {
        let (app, ws) = shared("opened");
        for i in 0..4 {
            poll_at(&app, ws, "wsx/opened", BranchLifecycle::NoPr, i * 1_000_000).await;
        }
        poll_at(&app, ws, "wsx/opened", BranchLifecycle::PrOpen, 5_000_000).await;
        let g = app.lock().await;
        assert!(!g.pr_no_pr_streak.contains_key(&ws));
        assert_eq!(next_due_gap(&g, 5_000_000), PR_POLL_INTERVAL_MS);
    }

    #[tokio::test]
    async fn cursor_polls_a_no_pr_workspace_at_the_base_interval() {
        let (app, ws) = shared("looked");
        for i in 0..5 {
            poll_at(&app, ws, "wsx/looked", BranchLifecycle::NoPr, i * 1_000_000).await;
        }
        let mut g = app.lock().await;
        let at = 4_000_000 + PR_POLL_INTERVAL_MS;
        assert!(pr_targets(&g, at).is_empty());
        g.dashboard.selection = Some(SelectionTarget::Workspace(ws));
        assert_eq!(pr_targets(&g, at).len(), 1);
        assert!(claim_pr_poll(&mut g, ws, &on("wsx/looked"), true).is_some());
    }

    /// `ws` backed off after `streak` no-PR fetches, the last at `at`,
    /// with `refs` as its remote-tracking baseline.
    fn backed_off(g: &mut crate::app::App, ws: WorkspaceId, streak: u32, at: i64, refs: &str) {
        g.pr_last_poll_ms.insert(ws, at);
        g.pr_lifecycle.insert(ws, BranchLifecycle::NoPr);
        g.pr_no_pr_streak.insert(ws, streak);
        record_no_pr_refs(g, ws, &on(&branch_of(g, ws)), refs.into(), at);
    }

    fn branch_of(g: &crate::app::App, ws: WorkspaceId) -> String {
        g.workspaces
            .iter()
            .find(|(_, w)| w.id == ws)
            .unwrap()
            .1
            .branch
            .clone()
    }

    #[tokio::test]
    async fn moved_remote_refs_end_the_backoff() {
        let (app, ws) = shared("pushed");
        let mut g = app.lock().await;
        backed_off(&mut g, ws, 4, 0, "");
        let at = PR_POLL_INTERVAL_MS;
        assert!(ref_probe_targets(&g, at - 1).is_empty());
        assert_eq!(ref_probe_targets(&g, at).len(), 1);

        // Unchanged refs keep the backoff, and the next re-read waits a base interval.
        record_ref_probe(&mut g, ws, &on("wsx/pushed"), Some(String::new()), at);
        assert!(pr_targets(&g, at).is_empty());
        assert!(ref_probe_targets(&g, at + PR_POLL_INTERVAL_MS - 1).is_empty());

        // A push created the remote-tracking ref: fetch now.
        let at = at + PR_POLL_INTERVAL_MS;
        record_ref_probe(
            &mut g,
            ws,
            &on("wsx/pushed"),
            Some("abc refs/remotes/origin/wsx/pushed".into()),
            at,
        );
        assert!(!g.pr_no_pr_streak.contains_key(&ws));
        assert_eq!(pr_targets(&g, at).len(), 1);
    }

    /// A push just before an already-due fetch that still finds no PR
    /// restarts the backoff rather than extending it at the cap.
    #[tokio::test]
    async fn a_push_absorbed_by_a_due_fetch_restarts_the_backoff() {
        let (app, ws) = shared("racing");
        backed_off(&mut *app.lock().await, ws, 6, 0, "");
        let at = NO_PR_POLL_MAX_MS;
        assert!(
            ref_probe_targets(&*app.lock().await, at).is_empty(),
            "due, so not re-read"
        );
        record_no_pr_refs(
            &mut *app.lock().await,
            ws,
            &on("wsx/racing"),
            "b refs/remotes/origin/wsx/racing".into(),
            at,
        );
        poll_at(&app, ws, "wsx/racing", BranchLifecycle::NoPr, at).await;
        assert_eq!(next_due_gap(&*app.lock().await, at), 60_000);
    }

    #[tokio::test]
    async fn a_failed_or_drifted_re_read_keeps_the_backoff() {
        let (app, ws) = shared("kept");
        let mut g = app.lock().await;
        backed_off(&mut g, ws, 4, 0, "");
        record_ref_probe(&mut g, ws, &on("wsx/kept"), None, PR_POLL_INTERVAL_MS);
        record_ref_probe(
            &mut g,
            ws,
            &on("wsx/old"),
            Some("moved".into()),
            PR_POLL_INTERVAL_MS,
        );
        assert_eq!(g.pr_no_pr_streak.get(&ws), Some(&4));
    }

    #[tokio::test]
    async fn focused_or_unbacked_workspaces_are_not_re_read() {
        let (app, ws) = shared("plain");
        let mut g = app.lock().await;
        assert!(ref_probe_targets(&g, 10 * PR_POLL_INTERVAL_MS).is_empty());
        backed_off(&mut g, ws, 4, 0, "");
        g.dashboard.selection = Some(SelectionTarget::Workspace(ws));
        assert!(ref_probe_targets(&g, PR_POLL_INTERVAL_MS).is_empty());
    }

    #[tokio::test]
    async fn finding_a_pr_drops_the_refs_baseline() {
        let (app, ws) = shared("found");
        backed_off(&mut *app.lock().await, ws, 2, 0, "");
        poll_at(&app, ws, "wsx/found", BranchLifecycle::PrDraft, 1_000).await;
        assert!(!app.lock().await.pr_no_pr_refs.contains_key(&ws));
    }
}
