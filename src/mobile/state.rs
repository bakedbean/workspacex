//! The `wsx mobile` state machine: which screen is up, what is selected,
//! what is being typed, and what a key or a tap does. Pure — side effects
//! come back as an [`Effect`] for the run loop to carry out.

use super::data::{ChatFeed, Snapshot};
use crate::data::messages::AgentMessage;
use crate::data::store::{AgentInstanceId, RepoId, WorkspaceId};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Repos,
    Workspaces(RepoId),
    Chat(WorkspaceId),
    NewWorkspace(RepoId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewField {
    Name,
    Prompt,
    Yolo,
}

/// What a tap on a drawn target does. The view records one per target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hit {
    Back,
    /// The n-th row of the list on screen.
    Row(usize),
    NewWorkspace,
    ToggleKeys,
    ToggleScreen,
    NextAgent,
    /// A prompt-answer button: the keystrokes it sends.
    Key(&'static str),
    Send,
    Field(NewField),
    Create,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    None,
    Quit,
    SendText {
        ws: WorkspaceId,
        agent: AgentInstanceId,
        text: String,
    },
    SendKeys {
        ws: WorkspaceId,
        agent: AgentInstanceId,
        bytes: String,
    },
    Create {
        repo: String,
        name: Option<String>,
        prompt: String,
        yolo: bool,
    },
}

/// The prompt-answer buttons in keys mode: label and keystrokes.
pub const KEY_BUTTONS: &[(&str, &str)] = &[
    ("1", "1"),
    ("2", "2"),
    ("3", "3"),
    ("↑", "\x1b[A"),
    ("↓", "\x1b[B"),
    ("⏎", "\r"),
    ("esc", "\x1b"),
];

#[derive(Debug)]
pub struct Mobile {
    pub screen: Screen,
    pub snap: Snapshot,
    /// Selected row on the repos screen and on a repo's workspaces screen.
    pub repo_cursor: usize,
    pub ws_cursor: usize,
    /// The chat composer.
    pub draft: String,
    /// Every key goes to the agent as a raw keystroke.
    pub keys_mode: bool,
    /// Show the agent's terminal (tmux capture) instead of its transcript.
    pub show_screen: bool,
    /// The agent the chat screen talks to.
    pub agent: Option<AgentInstanceId>,
    /// Chat lines scrolled up from the bottom.
    pub scroll: usize,
    pub feed: ChatFeed,
    pub queued: Vec<AgentMessage>,
    pub screen_text: Option<String>,
    pub new_name: String,
    pub new_prompt: String,
    pub new_yolo: bool,
    pub new_field: NewField,
    /// A create is running in the background.
    pub creating: bool,
    /// One line of feedback: what was sent, what failed.
    pub toast: Option<String>,
    /// Tap targets from the last frame.
    pub hits: Vec<(Rect, Hit)>,
}

impl Mobile {
    pub fn new(snap: Snapshot) -> Self {
        Self {
            screen: Screen::Repos,
            snap,
            repo_cursor: 0,
            ws_cursor: 0,
            draft: String::new(),
            keys_mode: false,
            show_screen: false,
            agent: None,
            scroll: 0,
            feed: ChatFeed::default(),
            queued: Vec::new(),
            screen_text: None,
            new_name: String::new(),
            new_prompt: String::new(),
            new_yolo: false,
            new_field: NewField::Prompt,
            creating: false,
            toast: None,
            hits: Vec::new(),
        }
    }

    /// Adopt a fresh snapshot, keeping selections in range and leaving a
    /// screen whose workspace or repo is gone.
    pub fn set_snapshot(&mut self, snap: Snapshot) {
        self.snap = snap;
        match self.screen {
            Screen::Chat(ws) if self.snap.workspace(ws).is_none() => {
                self.toast = Some("that workspace is gone".into());
                self.back();
            }
            Screen::Workspaces(r) | Screen::NewWorkspace(r) if self.snap.repo(r).is_none() => {
                self.screen = Screen::Repos;
            }
            _ => {}
        }
        self.repo_cursor = self
            .repo_cursor
            .min(self.snap.repos.len().saturating_sub(1));
        if let Screen::Workspaces(r) = self.screen {
            let n = self.snap.workspaces_in(r).len();
            self.ws_cursor = self.ws_cursor.min(n.saturating_sub(1));
        }
        if let Screen::Chat(ws) = self.screen {
            // An agent detached while we watched: fall back to the primary.
            let agents = &self.snap.workspace(ws).map(|w| w.agents.clone());
            if let Some(agents) = agents {
                if !self.agent.is_some_and(|a| agents.iter().any(|i| i.id == a)) {
                    self.select_agent(agents.first().map(|a| a.id));
                }
            }
        }
    }

    fn list_len(&self) -> usize {
        match self.screen {
            Screen::Repos => self.snap.repos.len(),
            Screen::Workspaces(r) => self.snap.workspaces_in(r).len(),
            _ => 0,
        }
    }

    fn cursor_mut(&mut self) -> Option<&mut usize> {
        match self.screen {
            Screen::Repos => Some(&mut self.repo_cursor),
            Screen::Workspaces(_) => Some(&mut self.ws_cursor),
            _ => None,
        }
    }

    fn move_cursor(&mut self, delta: isize) {
        let n = self.list_len();
        if let Some(c) = self.cursor_mut() {
            *c = c.saturating_add_signed(delta).min(n.saturating_sub(1));
        }
    }

    /// Open the row at `i` on the current list screen.
    fn open(&mut self, i: usize) {
        match self.screen {
            Screen::Repos => {
                if let Some(r) = self.snap.repos.get(i) {
                    self.repo_cursor = i;
                    self.ws_cursor = 0;
                    self.screen = Screen::Workspaces(r.id);
                }
            }
            Screen::Workspaces(repo) => {
                let ws = self
                    .snap
                    .workspaces_in(repo)
                    .get(i)
                    .map(|w| (w.id, w.agents.first().map(|a| a.id)));
                if let Some((ws, primary)) = ws {
                    self.ws_cursor = i;
                    self.open_chat(ws, primary);
                }
            }
            _ => {}
        }
    }

    pub fn open_chat(&mut self, ws: WorkspaceId, agent: Option<AgentInstanceId>) {
        if let Some(row) = self.snap.workspace(ws) {
            let repo = row.repo_id;
            if let Some(i) = self
                .snap
                .workspaces_in(repo)
                .iter()
                .position(|w| w.id == ws)
            {
                self.ws_cursor = i;
            }
            if let Some(i) = self.snap.repos.iter().position(|r| r.id == repo) {
                self.repo_cursor = i;
            }
        }
        self.screen = Screen::Chat(ws);
        self.draft.clear();
        self.keys_mode = false;
        self.show_screen = false;
        self.select_agent(agent);
    }

    fn select_agent(&mut self, agent: Option<AgentInstanceId>) {
        self.agent = agent;
        self.feed = agent.map(ChatFeed::for_agent).unwrap_or_default();
        self.queued.clear();
        self.screen_text = None;
        self.scroll = 0;
    }

    fn next_agent(&mut self) {
        let Screen::Chat(ws) = self.screen else {
            return;
        };
        let Some(agents) = self.snap.workspace(ws).map(|w| w.agents.clone()) else {
            return;
        };
        if agents.len() < 2 {
            self.toast = Some("this workspace has one agent".into());
            return;
        }
        let i = agents
            .iter()
            .position(|a| Some(a.id) == self.agent)
            .map_or(0, |i| (i + 1) % agents.len());
        self.select_agent(Some(agents[i].id));
        self.toast = Some(format!("talking to {}", agents[i].label()));
    }

    pub fn back(&mut self) {
        self.screen = match self.screen {
            Screen::Repos => Screen::Repos,
            Screen::Workspaces(_) => Screen::Repos,
            Screen::NewWorkspace(r) => Screen::Workspaces(r),
            Screen::Chat(ws) => match self.snap.workspace(ws) {
                Some(w) => Screen::Workspaces(w.repo_id),
                None => match self.snap.repos.get(self.repo_cursor) {
                    Some(r) => Screen::Workspaces(r.id),
                    None => Screen::Repos,
                },
            },
        };
        self.keys_mode = false;
        self.show_screen = false;
    }

    fn start_new_workspace(&mut self, repo: RepoId) {
        self.screen = Screen::NewWorkspace(repo);
        self.new_name.clear();
        self.new_prompt.clear();
        self.new_field = NewField::Prompt;
    }

    fn submit_draft(&mut self) -> Effect {
        let (Screen::Chat(ws), Some(agent)) = (self.screen, self.agent) else {
            return Effect::None;
        };
        let text = self.draft.trim().to_string();
        if text.is_empty() {
            return Effect::None;
        }
        self.draft.clear();
        self.scroll = 0;
        Effect::SendText { ws, agent, text }
    }

    fn send_keys(&mut self, bytes: &str) -> Effect {
        let (Screen::Chat(ws), Some(agent)) = (self.screen, self.agent) else {
            return Effect::None;
        };
        Effect::SendKeys {
            ws,
            agent,
            bytes: bytes.to_string(),
        }
    }

    fn submit_create(&mut self) -> Effect {
        let Screen::NewWorkspace(repo) = self.screen else {
            return Effect::None;
        };
        if self.creating {
            self.toast = Some("a create is already running".into());
            return Effect::None;
        }
        let prompt = self.new_prompt.trim().to_string();
        if prompt.is_empty() {
            self.new_field = NewField::Prompt;
            self.toast = Some("give the agent a task first".into());
            return Effect::None;
        }
        let Some(repo) = self.snap.repo(repo).map(|r| r.name.clone()) else {
            return Effect::None;
        };
        let name = Some(self.new_name.trim().to_string()).filter(|n| !n.is_empty());
        Effect::Create {
            repo,
            name,
            prompt,
            yolo: self.new_yolo,
        }
    }

    pub fn on_paste(&mut self, text: &str) {
        match self.screen {
            Screen::Chat(_) if !self.keys_mode => self.draft.push_str(text),
            Screen::NewWorkspace(_) => match self.new_field {
                NewField::Name => self.new_name.push_str(text.trim()),
                NewField::Prompt => self.new_prompt.push_str(text),
                NewField::Yolo => {}
            },
            _ => {}
        }
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Effect {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('c') {
            return Effect::Quit;
        }
        match self.screen {
            Screen::Repos | Screen::Workspaces(_) => self.on_list_key(k),
            Screen::Chat(_) if self.keys_mode => self.on_keys_mode_key(k),
            Screen::Chat(_) => self.on_chat_key(k),
            Screen::NewWorkspace(_) => self.on_new_key(k),
        }
    }

    fn on_list_key(&mut self, k: KeyEvent) -> Effect {
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => self.move_cursor(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_cursor(1),
            KeyCode::PageUp => self.move_cursor(-5),
            KeyCode::PageDown => self.move_cursor(5),
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                let i = match self.screen {
                    Screen::Repos => self.repo_cursor,
                    _ => self.ws_cursor,
                };
                self.open(i);
            }
            KeyCode::Char(c @ '1'..='9') => self.open(c as usize - '1' as usize),
            KeyCode::Char('n') => {
                if let Screen::Workspaces(r) = self.screen {
                    self.start_new_workspace(r);
                }
            }
            KeyCode::Char('q') if self.screen == Screen::Repos => return Effect::Quit,
            KeyCode::Esc
            | KeyCode::Left
            | KeyCode::Backspace
            | KeyCode::Char('h')
            | KeyCode::Char('q') => self.back(),
            _ => {}
        }
        Effect::None
    }

    fn on_chat_key(&mut self, k: KeyEvent) -> Effect {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Char('s') if ctrl => self.show_screen = !self.show_screen,
            KeyCode::Char('a') if ctrl => self.next_agent(),
            KeyCode::Char('u') if ctrl => self.draft.clear(),
            KeyCode::Char(c) if !ctrl => self.draft.push(c),
            KeyCode::Backspace => {
                self.draft.pop();
            }
            KeyCode::Enter => return self.submit_draft(),
            KeyCode::Tab => self.set_keys_mode(true),
            KeyCode::Esc if !self.draft.is_empty() => self.draft.clear(),
            KeyCode::Esc => self.back(),
            KeyCode::Up => self.scroll = self.scroll.saturating_add(1),
            KeyCode::Down => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_add(10),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_sub(10),
            KeyCode::End => self.scroll = 0,
            _ => {}
        }
        Effect::None
    }

    fn set_keys_mode(&mut self, on: bool) {
        self.keys_mode = on;
        // The terminal is what you answer in keys mode; show it when we can.
        self.show_screen = on && self.screen_text.is_some();
    }

    fn on_keys_mode_key(&mut self, k: KeyEvent) -> Effect {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let bytes: String = match k.code {
            KeyCode::Tab => {
                self.set_keys_mode(false);
                return Effect::None;
            }
            KeyCode::Char('s') if ctrl => {
                self.show_screen = !self.show_screen;
                return Effect::None;
            }
            KeyCode::Char(c) if !ctrl => c.to_string(),
            KeyCode::Enter => "\r".into(),
            KeyCode::Esc => "\x1b".into(),
            KeyCode::Backspace => "\x7f".into(),
            KeyCode::Up => "\x1b[A".into(),
            KeyCode::Down => "\x1b[B".into(),
            KeyCode::Right => "\x1b[C".into(),
            KeyCode::Left => "\x1b[D".into(),
            KeyCode::BackTab => "\x1b[Z".into(),
            _ => return Effect::None,
        };
        self.send_keys(&bytes)
    }

    fn on_new_key(&mut self, k: KeyEvent) -> Effect {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let order = [NewField::Prompt, NewField::Name, NewField::Yolo];
        let at = order.iter().position(|f| *f == self.new_field).unwrap_or(0);
        match k.code {
            KeyCode::Esc => self.back(),
            KeyCode::Tab | KeyCode::Down => self.new_field = order[(at + 1) % order.len()],
            KeyCode::BackTab | KeyCode::Up => {
                self.new_field = order[(at + order.len() - 1) % order.len()]
            }
            KeyCode::Enter => match self.new_field {
                NewField::Prompt => return self.submit_create(),
                NewField::Name => self.new_field = NewField::Yolo,
                NewField::Yolo => return self.submit_create(),
            },
            KeyCode::Char(' ') if self.new_field == NewField::Yolo => {
                self.new_yolo = !self.new_yolo
            }
            KeyCode::Char('u') if ctrl => match self.new_field {
                NewField::Name => self.new_name.clear(),
                NewField::Prompt => self.new_prompt.clear(),
                NewField::Yolo => {}
            },
            KeyCode::Char(c) if !ctrl => match self.new_field {
                NewField::Name => self.new_name.push(c),
                NewField::Prompt => self.new_prompt.push(c),
                NewField::Yolo => {}
            },
            KeyCode::Backspace => match self.new_field {
                NewField::Name => {
                    self.new_name.pop();
                }
                NewField::Prompt => {
                    self.new_prompt.pop();
                }
                NewField::Yolo => {}
            },
            _ => {}
        }
        Effect::None
    }

    pub fn on_mouse(&mut self, m: MouseEvent) -> Effect {
        match m.kind {
            MouseEventKind::ScrollUp => self.on_scroll(-3),
            MouseEventKind::ScrollDown => self.on_scroll(3),
            MouseEventKind::Down(MouseButton::Left) => {
                let hit = self
                    .hits
                    .iter()
                    .find(|(r, _)| {
                        m.column >= r.x
                            && m.column < r.x + r.width
                            && m.row >= r.y
                            && m.row < r.y + r.height
                    })
                    .map(|(_, h)| h.clone());
                if let Some(h) = hit {
                    return self.on_hit(h);
                }
            }
            _ => {}
        }
        Effect::None
    }

    /// `delta` > 0 moves down the list, or toward the newest chat line.
    fn on_scroll(&mut self, delta: isize) {
        match self.screen {
            Screen::Chat(_) => {
                self.scroll = self.scroll.saturating_add_signed(-delta);
            }
            Screen::Repos | Screen::Workspaces(_) => self.move_cursor(delta.signum()),
            Screen::NewWorkspace(_) => {}
        }
    }

    pub fn on_hit(&mut self, h: Hit) -> Effect {
        match h {
            Hit::Back => self.back(),
            Hit::Row(i) => self.open(i),
            Hit::NewWorkspace => {
                if let Screen::Workspaces(r) = self.screen {
                    self.start_new_workspace(r);
                }
            }
            Hit::ToggleKeys => {
                let on = !self.keys_mode;
                self.set_keys_mode(on);
            }
            Hit::ToggleScreen => self.show_screen = !self.show_screen,
            Hit::NextAgent => self.next_agent(),
            Hit::Key(bytes) => return self.send_keys(bytes),
            Hit::Send => return self.submit_draft(),
            Hit::Field(NewField::Yolo) => {
                self.new_field = NewField::Yolo;
                self.new_yolo = !self.new_yolo;
            }
            Hit::Field(f) => self.new_field = f,
            Hit::Create => return self.submit_create(),
        }
        Effect::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mobile::data::{RepoRow, WorkspaceRow};

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn agent(ws: i64, id: i64, primary: bool) -> crate::data::agents::AgentInstance {
        crate::data::agents::AgentInstance {
            id: AgentInstanceId(id),
            workspace_id: WorkspaceId(ws),
            agent: crate::pty::session::AgentKind::Claude,
            ordinal: if primary { 1 } else { 2 },
            is_primary: primary,
            session_ref: None,
            agent_session_id: None,
            created_at: 0,
        }
    }

    fn row(id: i64, repo: i64, slug: &str, agents: usize) -> WorkspaceRow {
        WorkspaceRow {
            id: WorkspaceId(id),
            repo_id: RepoId(repo),
            repo: format!("repo{repo}"),
            slug: slug.into(),
            worktree: "/nonexistent".into(),
            shared: false,
            status: None,
            recap: None,
            pr: None,
            agents: (0..agents)
                .map(|i| agent(id, id * 10 + i as i64, i == 0))
                .collect(),
            lifecycle: None,
            hidden: None,
        }
    }

    fn snap() -> Snapshot {
        Snapshot {
            repos: vec![
                RepoRow {
                    id: RepoId(1),
                    name: "alpha".into(),
                    workspaces: 2,
                    blocked: 0,
                    working: 0,
                },
                RepoRow {
                    id: RepoId(2),
                    name: "beta".into(),
                    workspaces: 1,
                    blocked: 0,
                    working: 0,
                },
            ],
            workspaces: vec![row(1, 1, "a1", 2), row(2, 1, "a2", 1), row(3, 2, "b1", 1)],
            dashboard: crate::app::ipc::DashboardCaps::Delivery,
            group_by_pr: true,
        }
    }

    #[test]
    fn navigates_repo_to_workspace_to_chat_and_back() {
        let mut m = Mobile::new(snap());
        m.on_key(key(KeyCode::Down));
        m.on_key(key(KeyCode::Enter));
        assert_eq!(m.screen, Screen::Workspaces(RepoId(2)));
        m.on_key(key(KeyCode::Enter));
        assert_eq!(m.screen, Screen::Chat(WorkspaceId(3)));
        assert_eq!(m.agent, Some(AgentInstanceId(30)), "primary by default");
        m.on_key(key(KeyCode::Esc));
        assert_eq!(m.screen, Screen::Workspaces(RepoId(2)));
        m.on_key(key(KeyCode::Esc));
        assert_eq!(m.screen, Screen::Repos);
        assert_eq!(m.on_key(key(KeyCode::Char('q'))), Effect::Quit);
    }

    #[test]
    fn digits_open_rows_directly() {
        let mut m = Mobile::new(snap());
        m.on_key(key(KeyCode::Char('1')));
        m.on_key(key(KeyCode::Char('2')));
        assert_eq!(m.screen, Screen::Chat(WorkspaceId(2)));
    }

    #[test]
    fn chat_typing_goes_to_the_draft_and_enter_sends_it() {
        let mut m = Mobile::new(snap());
        m.open_chat(WorkspaceId(1), Some(AgentInstanceId(10)));
        for c in "q1 hi".chars() {
            assert_eq!(m.on_key(key(KeyCode::Char(c))), Effect::None);
        }
        assert_eq!(m.screen, Screen::Chat(WorkspaceId(1)), "q types, not quits");
        assert_eq!(
            m.on_key(key(KeyCode::Enter)),
            Effect::SendText {
                ws: WorkspaceId(1),
                agent: AgentInstanceId(10),
                text: "q1 hi".into()
            }
        );
        assert!(m.draft.is_empty());
        assert_eq!(
            m.on_key(key(KeyCode::Enter)),
            Effect::None,
            "nothing to send"
        );
    }

    #[test]
    fn esc_clears_a_draft_before_it_leaves_the_chat() {
        let mut m = Mobile::new(snap());
        m.open_chat(WorkspaceId(1), Some(AgentInstanceId(10)));
        m.on_key(key(KeyCode::Char('x')));
        m.on_key(key(KeyCode::Esc));
        assert!(m.draft.is_empty());
        assert_eq!(m.screen, Screen::Chat(WorkspaceId(1)));
        m.on_key(key(KeyCode::Esc));
        assert_eq!(m.screen, Screen::Workspaces(RepoId(1)));
    }

    #[test]
    fn keys_mode_forwards_raw_keystrokes_until_tab() {
        let mut m = Mobile::new(snap());
        m.open_chat(WorkspaceId(1), Some(AgentInstanceId(10)));
        m.on_key(key(KeyCode::Tab));
        assert!(m.keys_mode);
        let sent = |e: Effect| match e {
            Effect::SendKeys { bytes, .. } => bytes,
            other => panic!("expected keys, got {other:?}"),
        };
        assert_eq!(sent(m.on_key(key(KeyCode::Char('2')))), "2");
        assert_eq!(sent(m.on_key(key(KeyCode::Esc))), "\x1b");
        assert_eq!(sent(m.on_key(key(KeyCode::Down))), "\x1b[B");
        assert_eq!(sent(m.on_key(key(KeyCode::Enter))), "\r");
        assert_eq!(m.screen, Screen::Chat(WorkspaceId(1)), "esc is forwarded");
        m.on_key(key(KeyCode::Tab));
        assert!(!m.keys_mode);
        assert!(m.draft.is_empty(), "keys never reach the draft");
    }

    #[test]
    fn next_agent_cycles_and_resets_the_feed() {
        let mut m = Mobile::new(snap());
        m.open_chat(WorkspaceId(1), Some(AgentInstanceId(10)));
        m.on_key(ctrl('a'));
        assert_eq!(m.agent, Some(AgentInstanceId(11)));
        assert_eq!(m.feed.agent, Some(AgentInstanceId(11)));
        m.on_key(ctrl('a'));
        assert_eq!(m.agent, Some(AgentInstanceId(10)));
    }

    #[test]
    fn new_workspace_needs_a_task_and_carries_the_form() {
        let mut m = Mobile::new(snap());
        m.on_key(key(KeyCode::Enter));
        m.on_key(key(KeyCode::Char('n')));
        assert_eq!(m.screen, Screen::NewWorkspace(RepoId(1)));
        assert_eq!(m.on_key(key(KeyCode::Enter)), Effect::None);
        assert!(m.toast.is_some(), "an empty task is refused with a reason");
        for c in "fix it".chars() {
            m.on_key(key(KeyCode::Char(c)));
        }
        m.on_key(key(KeyCode::Tab));
        for c in "fix-it".chars() {
            m.on_key(key(KeyCode::Char(c)));
        }
        m.on_key(key(KeyCode::Tab));
        m.on_key(key(KeyCode::Char(' ')));
        assert_eq!(
            m.on_key(key(KeyCode::Enter)),
            Effect::Create {
                repo: "alpha".into(),
                name: Some("fix-it".into()),
                prompt: "fix it".into(),
                yolo: true,
            },
            "yolo starts off; space at the yolo field turns it on"
        );
    }

    #[test]
    fn taps_hit_the_recorded_targets() {
        let mut m = Mobile::new(snap());
        m.hits = vec![(Rect::new(0, 2, 20, 2), Hit::Row(1))];
        let tap = |col, row| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        };
        m.on_mouse(tap(5, 0));
        assert_eq!(m.screen, Screen::Repos, "a miss does nothing");
        m.on_mouse(tap(5, 3));
        assert_eq!(m.screen, Screen::Workspaces(RepoId(2)));
    }

    #[test]
    fn a_vanished_workspace_closes_its_chat() {
        let mut m = Mobile::new(snap());
        m.open_chat(WorkspaceId(3), Some(AgentInstanceId(30)));
        let mut s = snap();
        s.workspaces.retain(|w| w.id != WorkspaceId(3));
        m.set_snapshot(s);
        assert_eq!(m.screen, Screen::Workspaces(RepoId(2)));
        assert!(m.toast.is_some());
    }
}
