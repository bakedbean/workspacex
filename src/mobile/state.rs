//! The `wsx mobile` state machine: which screen is up, what is selected,
//! what is being typed, and what a key or a tap does. Pure — side effects
//! come back as an [`Effect`] for the run loop to carry out.

use super::data::{ChatFeed, Snapshot};
use crate::data::hide_rules::HideRule;
use crate::data::messages::AgentMessage;
use crate::data::store::{AgentInstanceId, RepoId, ReportedState, WorkspaceId};
use crate::ui::dashboard::{FocusSection, section_of};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use std::collections::HashSet;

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

/// One line of a repo's workspace list, in display order: the dashboard
/// focus view's PR-state sections, then one summary per hide rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Section {
        section: FocusSection,
        count: usize,
        blocked: usize,
        folded: bool,
    },
    Workspace(WorkspaceId),
    Group {
        rule: HideRule,
        count: usize,
        expanded: bool,
    },
}

/// What a tap on a drawn target does. The view records one per target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hit {
    Back,
    /// The n-th row of the list on screen: a repo, or an [`Entry`].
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
    /// Folded PR sections and opened hide-rule groups; session-only, like the dashboard's.
    pub folded_sections: HashSet<(RepoId, FocusSection)>,
    pub expanded_groups: HashSet<(RepoId, HideRule)>,
    /// Lines a repo's workspace page is scrolled down: its rows, then the
    /// selected workspace's detail modules.
    pub page_scroll: usize,
    /// The furthest `page_scroll` goes, from the last frame.
    pub page_max: usize,
    /// Scroll the page to the cursor's row on the next frame: set when the
    /// cursor moves by key, cleared once the view has done it.
    pub follow_cursor: bool,
    /// The detail modules' data, for the workspace it was gathered for.
    pub detail: Option<super::detail::DetailData>,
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
            folded_sections: HashSet::new(),
            expanded_groups: HashSet::new(),
            page_scroll: 0,
            page_max: 0,
            follow_cursor: true,
            detail: None,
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
        self.clamp_ws_cursor();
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

    /// `repo`'s list: shown rows (sectioned by PR state when the dashboard
    /// does), then each hide rule's summary, members after it when expanded.
    pub fn entries(&self, repo: RepoId) -> Vec<Entry> {
        let rows = self.snap.workspaces_in(repo);
        let shown: Vec<_> = rows.iter().filter(|w| w.hidden.is_none()).collect();
        let mut out = Vec::new();
        if self.snap.group_by_pr {
            for section in FocusSection::ALL {
                let members: Vec<_> = shown
                    .iter()
                    .filter(|w| section_of(w.lifecycle) == section)
                    .collect();
                if members.is_empty() {
                    continue;
                }
                let folded = self.folded_sections.contains(&(repo, section));
                out.push(Entry::Section {
                    section,
                    count: members.len(),
                    blocked: members
                        .iter()
                        .filter(|w| {
                            w.status
                                .as_ref()
                                .is_some_and(|s| s.state == ReportedState::Blocked)
                        })
                        .count(),
                    folded,
                });
                if !folded {
                    out.extend(members.iter().map(|w| Entry::Workspace(w.id)));
                }
            }
        } else {
            out.extend(shown.iter().map(|w| Entry::Workspace(w.id)));
        }
        let mut rules: Vec<HideRule> = rows.iter().filter_map(|w| w.hidden.clone()).collect();
        rules.sort();
        rules.dedup();
        for rule in rules {
            let members: Vec<_> = rows
                .iter()
                .filter(|w| w.hidden.as_ref() == Some(&rule))
                .collect();
            let expanded = self.expanded_groups.contains(&(repo, rule.clone()));
            out.push(Entry::Group {
                rule,
                count: members.len(),
                expanded,
            });
            if expanded {
                out.extend(members.iter().map(|w| Entry::Workspace(w.id)));
            }
        }
        out
    }

    fn list_len(&self) -> usize {
        match self.screen {
            Screen::Repos => self.snap.repos.len(),
            Screen::Workspaces(r) => self.entries(r).len(),
            _ => 0,
        }
    }

    /// The repo whose list `ws_cursor` points into.
    fn list_repo(&self) -> Option<RepoId> {
        match self.screen {
            Screen::Workspaces(r) | Screen::NewWorkspace(r) => Some(r),
            Screen::Chat(ws) => self.snap.workspace(ws).map(|w| w.repo_id),
            Screen::Repos => None,
        }
    }

    fn clamp_ws_cursor(&mut self) {
        if let Some(r) = self.list_repo() {
            let n = self.entries(r).len();
            self.ws_cursor = self.ws_cursor.min(n.saturating_sub(1));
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
        self.follow_cursor = true;
    }

    /// The workspace whose detail modules the workspace page shows: the
    /// one under the cursor, when it's on a workspace row.
    pub fn selected_workspace(&self) -> Option<WorkspaceId> {
        let Screen::Workspaces(r) = self.screen else {
            return None;
        };
        match self.entries(r).into_iter().nth(self.ws_cursor)? {
            Entry::Workspace(ws) => Some(ws),
            _ => None,
        }
    }

    /// Open the row at `i` on the current list screen.
    fn open(&mut self, i: usize) {
        match self.screen {
            Screen::Repos => {
                if let Some(r) = self.snap.repos.get(i).map(|r| r.id) {
                    self.repo_cursor = i;
                    self.screen = Screen::Workspaces(r);
                    self.page_scroll = 0;
                    self.follow_cursor = true;
                    // Land on the first workspace, not its section header.
                    self.ws_cursor = self
                        .entries(r)
                        .iter()
                        .position(|e| matches!(e, Entry::Workspace(_)))
                        .unwrap_or(0);
                }
            }
            Screen::Workspaces(repo) => {
                let Some(entry) = self.entries(repo).into_iter().nth(i) else {
                    return;
                };
                self.ws_cursor = i;
                match entry {
                    Entry::Workspace(ws) => {
                        let primary = self
                            .snap
                            .workspace(ws)
                            .and_then(|w| w.agents.first().map(|a| a.id));
                        self.open_chat(ws, primary);
                    }
                    Entry::Section { section, .. } => {
                        let key = (repo, section);
                        if !self.folded_sections.remove(&key) {
                            self.folded_sections.insert(key);
                        }
                    }
                    Entry::Group { rule, .. } => {
                        let key = (repo, rule);
                        if !self.expanded_groups.remove(&key) {
                            self.expanded_groups.insert(key);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// A tap on row `i`. On a repo's page, a workspace row not yet selected
    /// is selected, so its detail modules show below the list; tapping it
    /// again opens its chat. Headers fold at once; repos open.
    fn tap_row(&mut self, i: usize) {
        if let Screen::Workspaces(r) = self.screen {
            let unselected_workspace =
                i != self.ws_cursor && matches!(self.entries(r).get(i), Some(Entry::Workspace(_)));
            if unselected_workspace {
                self.ws_cursor = i;
                return;
            }
        }
        self.open(i);
    }

    /// Open the n-th workspace row (0-based), skipping headers on a repo's list.
    fn open_nth(&mut self, n: usize) {
        match self.screen {
            Screen::Workspaces(r) => {
                let i = self
                    .entries(r)
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| matches!(e, Entry::Workspace(_)))
                    .nth(n)
                    .map(|(i, _)| i);
                if let Some(i) = i {
                    self.open(i);
                }
            }
            _ => self.open(n),
        }
    }

    pub fn open_chat(&mut self, ws: WorkspaceId, agent: Option<AgentInstanceId>) {
        if let Some(row) = self.snap.workspace(ws) {
            let repo = row.repo_id;
            if let Some(i) = self
                .entries(repo)
                .iter()
                .position(|e| *e == Entry::Workspace(ws))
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
        self.follow_cursor = true;
        self.clamp_ws_cursor();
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
            KeyCode::Char(c @ '1'..='9') => self.open_nth(c as usize - '1' as usize),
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
            Screen::Repos => self.move_cursor(delta.signum()),
            // The page scrolls past the rows to the detail modules below.
            Screen::Workspaces(_) => {
                self.page_scroll = self
                    .page_scroll
                    .saturating_add_signed(delta)
                    .min(self.page_max);
                self.follow_cursor = false;
            }
            Screen::NewWorkspace(_) => {}
        }
    }

    pub fn on_hit(&mut self, h: Hit) -> Effect {
        match h {
            Hit::Back => self.back(),
            Hit::Row(i) => self.tap_row(i),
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

    /// Repo 1 with an unpolled row, an open-PR row and two merged rows hidden by `pr:merged`.
    fn grouped() -> Snapshot {
        use crate::data::hide_rules::{HideRule, PrCriterion};
        use crate::git::forge::BranchLifecycle;
        let mut s = snap();
        s.workspaces = vec![
            row(1, 1, "plain", 1),
            WorkspaceRow {
                lifecycle: Some(BranchLifecycle::PrOpen),
                ..row(2, 1, "open", 1)
            },
            WorkspaceRow {
                lifecycle: Some(BranchLifecycle::PrMerged),
                hidden: Some(HideRule::Pr(PrCriterion::Merged)),
                ..row(4, 1, "m1", 1)
            },
            WorkspaceRow {
                lifecycle: Some(BranchLifecycle::PrMerged),
                hidden: Some(HideRule::Pr(PrCriterion::Merged)),
                ..row(5, 1, "m2", 1)
            },
            row(3, 2, "b1", 1),
        ];
        s
    }

    fn merged_group(count: usize, expanded: bool) -> Entry {
        use crate::data::hide_rules::{HideRule, PrCriterion};
        Entry::Group {
            rule: HideRule::Pr(PrCriterion::Merged),
            count,
            expanded,
        }
    }

    fn section(section: FocusSection, count: usize, folded: bool) -> Entry {
        Entry::Section {
            section,
            count,
            blocked: 0,
            folded,
        }
    }

    #[test]
    fn entries_group_by_pr_section_then_hidden_groups() {
        let m = Mobile::new(grouped());
        assert_eq!(
            m.entries(RepoId(1)),
            [
                section(FocusSection::NoPr, 1, false),
                Entry::Workspace(WorkspaceId(1)),
                section(FocusSection::Open, 1, false),
                Entry::Workspace(WorkspaceId(2)),
                merged_group(2, false),
            ]
        );
    }

    #[test]
    fn unpolled_lifecycle_lands_in_no_pr() {
        let m = Mobile::new(snap());
        assert_eq!(
            m.entries(RepoId(2))[0],
            section(FocusSection::NoPr, 1, false)
        );
    }

    #[test]
    fn entering_a_repo_lands_on_its_first_workspace() {
        let mut m = Mobile::new(grouped());
        m.on_key(key(KeyCode::Enter));
        assert_eq!(m.ws_cursor, 1);
    }

    #[test]
    fn enter_on_section_folds_and_unfolds() {
        let mut m = Mobile::new(grouped());
        m.on_key(key(KeyCode::Enter));
        m.on_key(key(KeyCode::Up));
        m.on_key(key(KeyCode::Enter));
        assert_eq!(
            m.screen,
            Screen::Workspaces(RepoId(1)),
            "a header doesn't open a chat"
        );
        assert_eq!(
            m.entries(RepoId(1))[0],
            section(FocusSection::NoPr, 1, true)
        );
        assert_eq!(
            m.entries(RepoId(1))[1],
            section(FocusSection::Open, 1, false)
        );
        m.on_key(key(KeyCode::Enter));
        assert_eq!(m.entries(RepoId(1))[1], Entry::Workspace(WorkspaceId(1)));
    }

    #[test]
    fn tap_on_group_expands_it_and_lists_members() {
        let mut m = Mobile::new(grouped());
        m.on_key(key(KeyCode::Enter));
        m.on_hit(Hit::Row(4));
        let e = m.entries(RepoId(1));
        assert_eq!(e[4], merged_group(2, true));
        assert_eq!(
            e[5..],
            [
                Entry::Workspace(WorkspaceId(4)),
                Entry::Workspace(WorkspaceId(5))
            ]
        );
        m.on_hit(Hit::Row(5));
        m.on_hit(Hit::Row(5));
        assert_eq!(m.screen, Screen::Chat(WorkspaceId(4)));
    }

    #[test]
    fn group_by_pr_off_lists_shown_rows_flat() {
        let mut s = grouped();
        s.group_by_pr = false;
        let m = Mobile::new(s);
        assert_eq!(
            m.entries(RepoId(1)),
            [
                Entry::Workspace(WorkspaceId(1)),
                Entry::Workspace(WorkspaceId(2)),
                merged_group(2, false),
            ]
        );
    }

    #[test]
    fn digits_skip_headers() {
        let mut m = Mobile::new(grouped());
        m.on_key(key(KeyCode::Enter));
        m.on_key(key(KeyCode::Char('2')));
        assert_eq!(m.screen, Screen::Chat(WorkspaceId(2)));
    }

    #[test]
    fn refresh_shrinking_entries_clamps_cursor() {
        let mut m = Mobile::new(grouped());
        m.on_key(key(KeyCode::Enter));
        m.on_hit(Hit::Row(4));
        m.ws_cursor = 6;
        let mut s = grouped();
        s.workspaces.retain(|w| w.hidden.is_none());
        m.set_snapshot(s);
        assert_eq!(m.entries(RepoId(1)).len(), 4, "the empty group is gone");
        assert_eq!(m.ws_cursor, 3);
    }

    #[test]
    fn back_from_chat_in_folded_group_keeps_cursor_in_range() {
        let mut m = Mobile::new(grouped());
        m.on_key(key(KeyCode::Enter));
        m.on_hit(Hit::Row(4));
        m.on_hit(Hit::Row(6));
        m.on_hit(Hit::Row(6));
        assert_eq!(m.screen, Screen::Chat(WorkspaceId(5)));
        m.expanded_groups.clear();
        m.on_key(key(KeyCode::Esc));
        assert_eq!(m.screen, Screen::Workspaces(RepoId(1)));
        assert!(m.ws_cursor < m.entries(RepoId(1)).len());
    }

    #[test]
    fn a_tap_selects_a_workspace_and_a_second_opens_it() {
        let mut m = Mobile::new(grouped());
        m.on_key(key(KeyCode::Enter));
        assert_eq!(m.selected_workspace(), Some(WorkspaceId(1)));
        // No PR header, plain, Open header, open.
        m.on_hit(Hit::Row(3));
        assert_eq!(
            m.screen,
            Screen::Workspaces(RepoId(1)),
            "selected, not opened"
        );
        assert_eq!(m.selected_workspace(), Some(WorkspaceId(2)));
        m.on_hit(Hit::Row(3));
        assert_eq!(m.screen, Screen::Chat(WorkspaceId(2)));
    }

    #[test]
    fn swiping_scrolls_the_page_within_its_length_and_keys_follow_the_cursor() {
        let mut m = Mobile::new(grouped());
        m.on_key(key(KeyCode::Enter));
        m.page_max = 5;
        let cursor = m.ws_cursor;
        let swipe = |m: &mut Mobile, kind| {
            m.on_mouse(MouseEvent {
                kind,
                column: 0,
                row: 0,
                modifiers: KeyModifiers::NONE,
            });
        };
        swipe(&mut m, MouseEventKind::ScrollDown);
        assert_eq!(
            (m.page_scroll, m.ws_cursor),
            (3, cursor),
            "the cursor stays"
        );
        assert!(!m.follow_cursor);
        swipe(&mut m, MouseEventKind::ScrollDown);
        assert_eq!(m.page_scroll, 5, "clamped to the page");
        swipe(&mut m, MouseEventKind::ScrollUp);
        assert_eq!(m.page_scroll, 2);
        m.on_key(key(KeyCode::Down));
        assert!(m.follow_cursor);
    }

    #[test]
    fn headers_select_no_workspace() {
        let mut m = Mobile::new(grouped());
        m.on_key(key(KeyCode::Enter));
        m.ws_cursor = 0;
        assert_eq!(m.selected_workspace(), None);
    }
}
