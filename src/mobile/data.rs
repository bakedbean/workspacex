//! What `wsx mobile` shows, read straight from the store and the agents'
//! transcripts on this host. Nothing here talks to the running dashboard:
//! sends go through the `agent_messages` inbox, which the dashboard drains.

use crate::activity::events::{EventKind, EventSnapshot};
use crate::app::ipc::DashboardCaps;
use crate::data::agents::AgentInstance;
use crate::data::messages::{AgentMessage, Delivery, MessageScope};
use crate::data::store::{
    AgentInstanceId, RepoId, ReportedState, ReportedStatus, Store, WorkspaceId,
};
use crate::error::Result;
use std::collections::VecDeque;
use std::path::PathBuf;

/// One repo on the first screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRow {
    pub id: RepoId,
    pub name: String,
    pub workspaces: usize,
    /// Workspaces whose agent reported `blocked`: waiting on you.
    pub blocked: usize,
    /// Workspaces whose agent is mid-turn.
    pub working: usize,
}

/// One workspace on a repo's screen.
#[derive(Debug, Clone)]
pub struct WorkspaceRow {
    pub id: WorkspaceId,
    pub repo_id: RepoId,
    pub repo: String,
    pub slug: String,
    pub worktree: PathBuf,
    pub shared: bool,
    pub status: Option<ReportedStatus>,
    /// The recap's short state line, else its short goal.
    pub recap: Option<String>,
    /// `(lifecycle, number)` from the cached PR poll.
    pub pr: Option<(String, Option<u32>)>,
    /// Primary first.
    pub agents: Vec<AgentInstance>,
    /// From the cached PR poll; `None` until polled.
    pub lifecycle: Option<crate::git::forge::BranchLifecycle>,
    /// The repo hide rule that keeps this row in a folded group, as on the dashboard.
    pub hidden: Option<crate::data::hide_rules::HideRule>,
}

/// Everything the list screens draw, from one pass over the store.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub repos: Vec<RepoRow>,
    pub workspaces: Vec<WorkspaceRow>,
    /// Whether a dashboard is running here to deliver what we queue, and
    /// whether it understands verbatim text and raw keys.
    pub dashboard: DashboardCaps,
    /// The dashboard's `dashboard_focus_group_by_pr` setting: section rows by PR state.
    pub group_by_pr: bool,
}

impl Snapshot {
    pub fn dashboard_running(&self) -> bool {
        self.dashboard != DashboardCaps::None
    }

    pub fn workspaces_in(&self, repo: RepoId) -> Vec<&WorkspaceRow> {
        self.workspaces
            .iter()
            .filter(|w| w.repo_id == repo)
            .collect()
    }

    pub fn workspace(&self, id: WorkspaceId) -> Option<&WorkspaceRow> {
        self.workspaces.iter().find(|w| w.id == id)
    }

    pub fn repo(&self, id: RepoId) -> Option<&RepoRow> {
        self.repos.iter().find(|r| r.id == id)
    }
}

/// Order on a repo's screen: what needs you, then what is moving, then the
/// rest; newest report first within each.
pub fn state_rank(s: Option<&ReportedStatus>) -> u8 {
    match s.map(|s| s.state) {
        Some(ReportedState::Blocked) => 0,
        Some(ReportedState::Working) | Some(ReportedState::Busy) => 1,
        Some(ReportedState::Waiting) => 2,
        Some(ReportedState::Done) => 3,
        None => 4,
    }
}

pub fn load(store: &Store, dashboard: DashboardCaps) -> Result<Snapshot> {
    let repos = crate::data::repo::list(store)?;
    let statuses = store.all_workspace_status()?;
    let recaps = store.all_workspace_recaps()?;
    let mut agents = store.all_workspace_agents()?;
    let scm = store.all_scm_cache()?;
    let hide = crate::data::hide_rules::stored_facts(store, crate::util::time::now_ms())?;
    let mut snap = Snapshot {
        dashboard,
        group_by_pr: crate::config::settings::toggle_on(
            store,
            crate::ui::dashboard::FOCUS_GROUP_BY_PR_SETTING,
        ),
        ..Default::default()
    };
    for r in &repos {
        let mut rows: Vec<WorkspaceRow> = store
            .workspaces(r.id)?
            .into_iter()
            .map(|w| {
                let recap = recaps.get(&w.id).and_then(|c| {
                    c.state_short
                        .clone()
                        .or_else(|| c.goal_short.clone())
                        .filter(|s| !s.trim().is_empty())
                });
                let pr = scm.get(&w.id).and_then(|c| {
                    Some((
                        crate::data::scm_cache::lifecycle_to_str(c.pr_lifecycle?).to_string(),
                        c.pr_number,
                    ))
                });
                let status = statuses.get(&w.id).cloned();
                let lifecycle = scm.get(&w.id).and_then(|c| c.pr_lifecycle);
                let hidden = hide
                    .get(&w.id)
                    // The dashboard's recorded in-progress already folds in fresh reports
                    // and live sessions; a stored report here may be stale.
                    .and_then(|f| f.classify(lifecycle, false, w.tags.clone()));
                WorkspaceRow {
                    id: w.id,
                    repo_id: r.id,
                    repo: r.name.clone(),
                    slug: w.name.clone(),
                    worktree: w.worktree_path.clone(),
                    shared: w.shared,
                    status,
                    recap,
                    pr,
                    agents: agents.remove(&w.id).unwrap_or_default(),
                    lifecycle,
                    hidden,
                }
            })
            .collect();
        rows.sort_by(|a, b| {
            state_rank(a.status.as_ref())
                .cmp(&state_rank(b.status.as_ref()))
                .then_with(|| {
                    let at = |w: &WorkspaceRow| w.status.as_ref().map_or(0, |s| s.reported_at);
                    at(b).cmp(&at(a))
                })
                .then_with(|| a.slug.cmp(&b.slug))
        });
        let count = |st: &[ReportedState]| {
            rows.iter()
                .filter(|w| w.status.as_ref().is_some_and(|s| st.contains(&s.state)))
                .count()
        };
        snap.repos.push(RepoRow {
            id: r.id,
            name: r.name.clone(),
            workspaces: rows.len(),
            blocked: count(&[ReportedState::Blocked]),
            working: count(&[ReportedState::Working, ReportedState::Busy]),
        });
        snap.workspaces.extend(rows);
    }
    // Repos with workspaces first, otherwise in registration order: a phone
    // screen shouldn't open on a page of empty repos, and a stable order keeps
    // the row numbers from shifting under a thumb.
    snap.repos.sort_by_key(|r| r.workspaces == 0);
    Ok(snap)
}

/// How much of a transcript a chat reads when it opens. A long session's
/// file runs to tens of megabytes, and parsing all of it on the UI thread
/// would freeze the screen just to show the last few turns.
const INITIAL_TAIL_BYTES: u64 = 2 * 1024 * 1024;

/// Where to start reading `file` so that at most `cap` bytes are parsed:
/// the start of the first whole line in its last `cap` bytes. 0 for a short
/// file, and for Hermes, whose "file" is a database row, not JSONL.
fn initial_offset(kind: crate::pty::session::AgentKind, file: &std::path::Path, cap: u64) -> u64 {
    use std::io::{Read, Seek, SeekFrom};
    if kind == crate::pty::session::AgentKind::Hermes {
        return 0;
    }
    let Ok(mut f) = std::fs::File::open(file) else {
        return 0;
    };
    let Ok(len) = f.metadata().map(|m| m.len()) else {
        return 0;
    };
    if len <= cap {
        return 0;
    }
    let start = len - cap;
    if f.seek(SeekFrom::Start(start)).is_err() {
        return 0;
    }
    // Skip the partial line the cut lands in.
    let mut buf = [0u8; 64 * 1024];
    let mut pos = start;
    loop {
        let Ok(n) = f.read(&mut buf) else { return 0 };
        if n == 0 {
            return len;
        }
        if let Some(i) = buf[..n].iter().position(|b| *b == b'\n') {
            return pos + i as u64 + 1;
        }
        pos += n as u64;
    }
}

/// The most events a feed keeps; older ones scroll off.
const FEED_CAP: usize = 300;

/// One agent's transcript, tailed incrementally like the dashboard's detail
/// bar does.
#[derive(Debug, Default)]
pub struct ChatFeed {
    pub agent: Option<AgentInstanceId>,
    file: Option<PathBuf>,
    offset: u64,
    pub events: VecDeque<EventSnapshot>,
    /// The latest assistant message in full (events carry a truncated line).
    pub last_assistant_text: Option<String>,
    /// The question the agent is waiting on you to answer, if any.
    pub pending_question: Option<String>,
    /// What the agent is doing right now (`Bash: cargo test`), mid-turn.
    pub current_action: Option<String>,
    /// No transcript could be found for this agent (yet).
    pub missing: bool,
    /// Tool calls started and not yet resolved: id → (name, started ms).
    pending_tools: std::collections::HashMap<String, (String, i64)>,
}

/// Tools that ask the user a question rather than run something.
const QUESTION_TOOLS: &[&str] = &["AskUserQuestion", "ExitPlanMode"];

/// How long a tool call must sit unresolved before it reads as a permission
/// prompt, the dashboard's threshold.
const PERMISSION_STALE_MS: i64 = 3_000;

impl ChatFeed {
    pub fn for_agent(agent: AgentInstanceId) -> Self {
        Self {
            agent: Some(agent),
            ..Default::default()
        }
    }

    /// Read whatever the agent wrote since the last refresh.
    pub fn refresh(&mut self, ws: &WorkspaceRow) {
        let Some(inst) = self
            .agent
            .and_then(|id| ws.agents.iter().find(|a| a.id == id))
        else {
            self.missing = true;
            return;
        };
        let same_kind = ws.agents.iter().filter(|a| a.agent == inst.agent).count();
        let file = if ws.worktree.exists() {
            crate::activity::locate_instance_session_file(inst, &ws.worktree, same_kind)
        } else {
            None
        };
        let Some(file) = file else {
            self.missing = self.events.is_empty();
            return;
        };
        self.missing = false;
        if self.file.as_ref() != Some(&file) {
            self.reset();
            self.file = Some(file.clone());
            self.offset = initial_offset(inst.agent, &file, INITIAL_TAIL_BYTES);
        }
        let Ok(update) = crate::activity::tail_session_for(inst.agent, &file, self.offset) else {
            return;
        };
        if update.reset_from_zero {
            self.reset();
            self.file = Some(file);
        }
        self.offset = update.new_offset;
        for e in update.events {
            if e.kind == EventKind::Other {
                continue;
            }
            if self.events.len() == FEED_CAP {
                self.events.pop_front();
            }
            self.events.push_back(e);
        }
        if let Some(t) = update.last_assistant_text {
            self.last_assistant_text = Some(t);
        }
        if let Some(sr) = update.last_stop_reason {
            if sr.is_awaiting_user() {
                self.current_action = None;
            }
        }
        if let Some(a) = update.current_action {
            self.current_action = Some(a);
        }
        for (id, name, ts) in update.tool_use_starts {
            self.pending_tools.insert(id, (name, ts));
        }
        for id in update.tool_use_resolves {
            self.pending_tools.remove(&id);
        }
        // Adopt a freshly asked question; drop it once no question tool is
        // pending (it was answered), as the dashboard does.
        if let Some(q) = update.pending_question_text {
            self.pending_question = Some(q);
        }
        if !self
            .pending_tools
            .values()
            .any(|(n, _)| QUESTION_TOOLS.contains(&n.as_str()))
        {
            self.pending_question = None;
        }
    }

    /// The tool an agent has been stuck on long enough to be waiting for
    /// permission, if any. Subagent dispatches run for minutes legitimately,
    /// so they never count.
    pub fn pending_permission(&self, now_ms: i64) -> Option<&str> {
        self.pending_tools
            .values()
            .filter(|(n, ts)| {
                !QUESTION_TOOLS.contains(&n.as_str())
                    && n != "Agent"
                    && n != "Task"
                    && now_ms - ts >= PERMISSION_STALE_MS
            })
            .min_by_key(|(_, ts)| *ts)
            .map(|(n, _)| n.as_str())
    }

    fn reset(&mut self) {
        let agent = self.agent;
        *self = Self {
            agent,
            ..Default::default()
        };
    }
}

/// Messages queued to `agent` that have not reached it: still in the inbox,
/// or retired undelivered. Oldest first.
pub fn undelivered_to(store: &Store, agent: AgentInstanceId) -> Vec<AgentMessage> {
    store
        .list_messages(MessageScope::To(agent), true, 5)
        .unwrap_or_default()
}

/// Queue `text` for `agent`, to be typed in and submitted as is.
pub fn send_text(
    store: &Store,
    ws: WorkspaceId,
    agent: AgentInstanceId,
    text: &str,
) -> Result<i64> {
    store.enqueue_message_as(ws, agent, None, text, Delivery::Verbatim)
}

/// Queue raw keystrokes for `agent`.
pub fn send_keys(
    store: &Store,
    ws: WorkspaceId,
    agent: AgentInstanceId,
    bytes: &str,
) -> Result<i64> {
    store.enqueue_message_as(ws, agent, None, bytes, Delivery::Keys)
}

/// The agent's terminal as tmux shows it, for a shared workspace whose
/// agent is live. `None` for a direct workspace: its terminal lives inside
/// the dashboard process, out of reach.
pub fn capture_screen(ws: &WorkspaceRow, agent: AgentInstanceId) -> Option<String> {
    if !ws.shared {
        return None;
    }
    let name = ws
        .agents
        .iter()
        .find(|a| a.id == agent)?
        .session_ref
        .clone()?;
    crate::pty::tmux::capture_pane(&name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::store::{NewWorkspace, Store};
    use crate::pty::session::AgentKind;

    fn ws(store: &Store, repo: RepoId, name: &str) -> WorkspaceId {
        let wt = std::path::PathBuf::from(format!("/nonexistent/wsx-mobile/{name}"));
        let id = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name,
                branch: name,
                worktree_path: &wt,
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        store.add_primary_agent(id, AgentKind::Claude, 1).unwrap();
        id
    }

    #[test]
    fn load_orders_blocked_first_and_counts_per_repo() {
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "x")
            .unwrap();
        let done = ws(&store, repo, "done");
        let blocked = ws(&store, repo, "blocked");
        let working = ws(&store, repo, "working");
        let _quiet = ws(&store, repo, "quiet");
        for (id, st) in [
            (done, ReportedState::Done),
            (blocked, ReportedState::Blocked),
            (working, ReportedState::Working),
        ] {
            store.set_workspace_status(id, st, None, "agent").unwrap();
        }

        let snap = load(&store, DashboardCaps::None).unwrap();
        let order: Vec<&str> = snap.workspaces.iter().map(|w| w.slug.as_str()).collect();
        assert_eq!(order, ["blocked", "working", "done", "quiet"]);
        assert_eq!(snap.repos.len(), 1);
        assert_eq!(snap.repos[0].workspaces, 4);
        let empty = store
            .add_repo(std::path::Path::new("/tmp/e"), "empty", "x")
            .unwrap();
        let other = store
            .add_repo(std::path::Path::new("/tmp/o"), "other", "x")
            .unwrap();
        ws(&store, other, "o1");
        let names: Vec<String> = load(&store, DashboardCaps::None)
            .unwrap()
            .repos
            .into_iter()
            .map(|r| r.name)
            .collect();
        assert_eq!(names, ["r", "other", "empty"], "{empty:?}");
        assert_eq!(snap.repos[0].blocked, 1);
        assert_eq!(snap.repos[0].working, 1);
        assert_eq!(snap.workspaces[0].agents.len(), 1, "agents are attached");
    }

    #[test]
    fn load_classifies_hidden_rows() {
        use crate::data::hide_rules::{HideRule, HideRules, PrCriterion};
        use crate::git::forge::{BranchLifecycle, PrStatus};
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "x")
            .unwrap();
        store
            .set_repo_hide_rules(repo, &HideRules::parse(Some("tag:parked,pr:merged")))
            .unwrap();
        let parked = ws(&store, repo, "parked");
        store.add_workspace_tag(parked, "parked").unwrap();
        let merged = ws(&store, repo, "merged");
        let pr = PrStatus {
            lifecycle: BranchLifecycle::PrMerged,
            number: Some(1),
            url: None,
            review: None,
            unresolved: None,
            comments: None,
        };
        store.upsert_scm_pr(merged, &pr, 1).unwrap();
        let unpolled = ws(&store, repo, "unpolled");

        let snap = load(&store, DashboardCaps::None).unwrap();
        let row = |id| snap.workspace(id).unwrap();
        assert_eq!(row(parked).hidden, Some(HideRule::tag("parked")));
        assert_eq!(row(merged).hidden, Some(HideRule::Pr(PrCriterion::Merged)));
        assert_eq!(row(merged).lifecycle, Some(BranchLifecycle::PrMerged));
        assert_eq!(row(unpolled).hidden, None);
        assert_eq!(row(unpolled).lifecycle, None);
    }

    #[test]
    fn a_stale_report_does_not_override_a_recorded_idle() {
        use crate::data::hide_rules::{HideRule, HideRules, PrCriterion};
        use crate::git::forge::{BranchLifecycle, PrStatus};
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "x")
            .unwrap();
        store
            .set_repo_hide_rules(repo, &HideRules::parse(Some("pr:none")))
            .unwrap();
        let w = ws(&store, repo, "old");
        let pr = PrStatus {
            lifecycle: BranchLifecycle::NoPr,
            number: None,
            url: None,
            review: None,
            unresolved: None,
            comments: None,
        };
        store.upsert_scm_pr(w, &pr, 1).unwrap();
        store
            .set_workspace_status(w, ReportedState::Working, None, "agent")
            .unwrap();
        store
            .conn()
            .execute("UPDATE workspaces SET created_at = 1 WHERE id = ?1", [w.0])
            .unwrap();
        let hidden = |store: &Store| {
            load(store, DashboardCaps::None)
                .unwrap()
                .workspace(w)
                .unwrap()
                .hidden
                .clone()
        };
        assert_eq!(hidden(&store), None, "never recorded counts as busy");
        store.set_workspace_hide_in_progress(w, false).unwrap();
        assert_eq!(hidden(&store), Some(HideRule::Pr(PrCriterion::NoPr)));
    }

    #[test]
    fn load_reads_group_by_pr_setting() {
        let store = Store::open_in_memory().unwrap();
        assert!(load(&store, DashboardCaps::None).unwrap().group_by_pr);
        store
            .set_setting(crate::ui::dashboard::FOCUS_GROUP_BY_PR_SETTING, "off")
            .unwrap();
        assert!(!load(&store, DashboardCaps::None).unwrap().group_by_pr);
    }

    #[test]
    fn initial_offset_reads_only_the_tail_from_a_line_start() {
        use crate::pty::session::AgentKind;
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("s.jsonl");
        std::fs::write(&file, "aaaa\nbbbb\ncccc\n").unwrap();
        assert_eq!(
            initial_offset(AgentKind::Claude, &file, 100),
            0,
            "short file"
        );
        // The last 7 bytes are "b\ncccc\n": skip the partial "b" line.
        assert_eq!(initial_offset(AgentKind::Claude, &file, 7), 10);
        assert_eq!(initial_offset(AgentKind::Hermes, &file, 7), 0);
    }

    #[test]
    fn sends_queue_verbatim_text_and_raw_keys() {
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "x")
            .unwrap();
        let w = ws(&store, repo, "w");
        let agent = store.primary_instance_id(w).unwrap().unwrap();
        send_text(&store, w, agent, "hello").unwrap();
        send_keys(&store, w, agent, "\x1b").unwrap();
        let q = undelivered_to(&store, agent);
        assert_eq!(q.len(), 2);
        assert_eq!(q[0].delivery, Delivery::Verbatim);
        assert_eq!(q[1].delivery, Delivery::Keys);
        assert_eq!(q[1].body, "\x1b");
    }

    #[test]
    fn feed_tails_a_claude_transcript() {
        let tmp = tempfile::tempdir().unwrap();
        let mut env = crate::test_support::EnvGuard::new();
        env.set("HOME", tmp.path());
        let wt = tmp.path().join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        let abs = std::fs::canonicalize(&wt).unwrap();
        let dir = tmp
            .path()
            .join(".claude/projects")
            .join(crate::activity::events::encode_cwd(&abs));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("s.jsonl");
        let user = r#"{"type":"user","timestamp":"2026-01-01T00:00:00Z","message":{"role":"user","content":"fix the tests"}}"#;
        let asst = r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01Z","message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"Done, all **green**."}]}}"#;
        std::fs::write(&file, format!("{user}\n{asst}\n")).unwrap();

        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "x")
            .unwrap();
        let id = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "w",
                branch: "w",
                worktree_path: &wt,
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        store.add_primary_agent(id, AgentKind::Claude, 1).unwrap();
        let snap = load(&store, DashboardCaps::None).unwrap();
        let row = &snap.workspaces[0];
        let mut feed = ChatFeed::for_agent(row.agents[0].id);
        feed.refresh(row);

        assert!(!feed.missing);
        let kinds: Vec<EventKind> = feed.events.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, [EventKind::UserMessage, EventKind::AssistantText]);
        assert_eq!(
            feed.last_assistant_text.as_deref(),
            Some("Done, all **green**.")
        );

        // Appending more is read incrementally, not re-read.
        let more = r#"{"type":"user","timestamp":"2026-01-01T00:00:02Z","message":{"role":"user","content":"thanks"}}"#;
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap();
        writeln!(f, "{more}").unwrap();
        feed.refresh(row);
        assert_eq!(feed.events.len(), 3);

        // A question is up while its tool call is pending, and clears once
        // answered.
        let ask = r#"{"type":"assistant","timestamp":"2026-01-01T00:00:03Z","message":{"content":[{"type":"tool_use","id":"q1","name":"AskUserQuestion","input":{"questions":[{"header":"Auth method"}]}}]}}"#;
        writeln!(f, "{ask}").unwrap();
        feed.refresh(row);
        assert_eq!(feed.pending_question.as_deref(), Some("Auth method"));
        let answer = r#"{"type":"user","timestamp":"2026-01-01T00:00:04Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"q1","content":"OAuth"}]}}"#;
        writeln!(f, "{answer}").unwrap();
        feed.refresh(row);
        assert_eq!(feed.pending_question, None);

        // A tool call left hanging reads as a permission prompt after a while.
        let bash = r#"{"type":"assistant","timestamp":"2026-01-01T00:00:05Z","message":{"content":[{"type":"tool_use","id":"b1","name":"Bash","input":{"command":"rm -rf x"}}]}}"#;
        writeln!(f, "{bash}").unwrap();
        feed.refresh(row);
        let started = crate::activity::events::parse_iso8601_ms("2026-01-01T00:00:05Z").unwrap();
        assert_eq!(feed.pending_permission(started + 1_000), None);
        assert_eq!(feed.pending_permission(started + 5_000), Some("Bash"));
    }
}
