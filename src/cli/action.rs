//! `CliAction` — the vocabulary `parse` produces and `run` consumes.
//!
//! One variant per command. Keeping it in its own module lets `parse` and
//! `run` sit in separate files without either owning the shared type.

use crate::error::{Error, Result};
use std::path::PathBuf;

#[derive(Debug, PartialEq, Eq)]
pub enum HelpTopic {
    Root,
    Group(&'static str),
}

/// Where an agent message's body comes from. Parsed without touching the
/// filesystem or stdin; `run` reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageBody {
    /// The remaining argv words, joined with single spaces.
    Inline(String),
    /// `--file <path>`: the file's contents, verbatim.
    File(PathBuf),
    /// `--file -` or a lone `-` body: all of stdin.
    Stdin,
}

/// Which rows `wsx agent messages` lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessagesView {
    /// Messages addressed to the calling agent (the default).
    Inbox,
    /// Messages the calling agent sent (`--sent`).
    Sent,
    /// Every message in the current workspace (`--all`).
    Workspace,
}

/// Rows `wsx agent messages` shows without `--limit`.
pub const DEFAULT_MESSAGES_LIMIT: usize = 20;

/// How long `wsx agent wait` blocks without `--timeout`. Kept under the
/// shortest agent-harness tool timeout in common use (Claude Code's Bash tool
/// defaults to 2 minutes, max 10), so a wait that outlives its welcome ends
/// with a clear message instead of being killed mid-poll.
pub const DEFAULT_WAIT_TIMEOUT_SECS: u64 = 110;

#[derive(Debug)]
pub enum CliAction {
    Tui {
        select: Option<(String, String)>,
    },
    Help(HelpTopic),
    Version,
    /// `wsx mobile`: the phone-sized repo/workspace/chat view.
    Mobile,
    RepoAdd {
        path: PathBuf,
        name: String,
        branch_prefix: String,
    },
    RepoList {
        json: bool,
    },
    RepoRemove {
        name: String,
    },
    RepoSetPrefix {
        name: String,
        prefix: String,
    },
    RepoSetBaseBranch {
        name: String,
        value: String,
    },
    RepoSetInstructions {
        name: String,
        source: ValueSource,
    },
    RepoSetSetup {
        name: String,
        source: ValueSource,
    },
    RepoSetArchive {
        name: String,
        source: ValueSource,
    },
    RepoEditSetup {
        name: String,
    },
    RepoEditArchive {
        name: String,
    },
    RepoSetPinnedCommands {
        name: String,
        source: ValueSource,
    },
    RepoEditPinnedCommands {
        name: String,
    },
    RepoSetName {
        name: String,
        new_name: String,
    },
    RepoSetPath {
        name: String,
        path: PathBuf,
    },
    RepoSetRelatedRepos {
        name: String,
        source: ValueSource,
    },
    RepoEditRelatedRepos {
        name: String,
    },
    RepoSetSyncInclude {
        name: String,
        source: ValueSource,
    },
    ConfigGet {
        key: String,
    },
    ConfigSet {
        key: String,
        source: ValueSource,
    },
    ConfigList,
    ConfigEdit {
        key: String,
    },
    /// Validate `~/.config/wsx/theme.toml` (or `path`) and report every error.
    ThemeCheck {
        path: Option<PathBuf>,
    },
    /// Print the resolved theme file path.
    ThemePath,
    /// Write the bundled default theme file if none exists.
    ThemeInit,
    RemoteList,
    RemoteRun {
        name: String,
    },
    SharedList {
        json: bool,
        /// Also list ready workspaces that aren't shared.
        all: bool,
        /// List just this `(repo, workspace)`, and fetch PR status for it
        /// alone: what an attached peer polls to keep its bar current.
        only: Option<(String, String)>,
    },
    /// `wsx new`: create a workspace and start its agent in one step.
    New {
        repo: Option<String>,
        task: Option<String>,
        no_yolo: bool,
        agent: Option<String>,
    },
    /// Hidden: the detached half of `wsx new`.
    NewWorker {
        job: std::path::PathBuf,
    },
    WorkspaceCreate {
        repo: String,
        name: Option<String>,
        yolo: bool,
        shared: bool,
        agent: Option<String>,
        /// Seed the new workspace's primary agent with this prompt. It is
        /// queued once the worktree exists, so it can arrive while setup runs.
        prompt: Option<String>,
        /// Have the running dashboard start the (shared) workspace's agents
        /// inside tmux, and wait until their sessions are live — what
        /// `workspace share --restart` does for an existing workspace.
        start: bool,
        /// With `start`: print the workspace's record as JSON.
        json: bool,
        /// Slug of a same-repo workspace whose series this one joins as the
        /// next part (`--continues`).
        continues: Option<String>,
        /// Slug of a same-repo workspace whose branch tip this one starts
        /// from, joining its series with the link recorded (`--stack-on`).
        stack_on: Option<String>,
        /// With `stack_on`: start from this commit instead of the tip.
        at: Option<String>,
        /// Turn sync on for the new workspace.
        sync: bool,
    },
    WorkspaceSync {
        repo: String,
        name: String,
        on: bool,
    },
    WorkspacePickup {
        repo: String,
        name: String,
        /// The shared host to look on; anywhere when `None`.
        host: Option<String>,
        /// Continue from the last sync, made at this epoch.
        take_over: Option<i64>,
        replace_edits: bool,
    },
    WorkspaceSyncList {
        json: bool,
    },
    /// Hidden: what other machines run here over ssh to sync a workspace.
    SyncHost {
        protocol: u32,
        verb: crate::sync::host::Verb,
    },
    WorkspaceList {
        repo: Option<String>,
        json: bool,
    },
    WorkspacePath {
        repo: String,
        name: String,
    },
    WorkspaceRename {
        repo: String,
        name: String,
        new_name: String,
    },
    WorkspaceTag {
        op: TagOp,
        tags: Vec<String>,
        /// `<repo>/<slug>`; `None` = current workspace.
        workspace: Option<String>,
        /// `list --all`: every tag in use, not one workspace's.
        all: bool,
        json: bool,
    },
    WorkspaceArchive {
        repo: String,
        name: String,
        keep_worktree: bool,
        force_delete_branch: bool,
    },
    WorkspaceShare {
        repo: String,
        name: String,
        shared: bool,
        /// Have the running dashboard restart the agents inside tmux, and
        /// wait until their sessions are live.
        restart: bool,
        /// With `restart`: print the workspace's record as JSON.
        json: bool,
    },
    SetupInstallSkill,
    SetupWaybar,
    WaybarStatus,
    WaybarMenu,
    WaybarJump {
        repo: String,
        slug: String,
    },
    WaybarMenuEntries,
    WaybarRefreshPrs,
    SetupPlasma,
    DesktopStatus,
    DesktopJump {
        repo: String,
        slug: String,
    },
    SetupMenubar,
    MenubarPlugin,
    MenubarJump {
        repo: String,
        slug: String,
    },
    MenubarCopyPath {
        repo: String,
        slug: String,
    },
    MenubarRefresh,
    AgentList {
        /// `<repo>/<slug>` to inspect another workspace; `None` = current.
        workspace: Option<String>,
        json: bool,
    },
    /// `workspace create --host`: create (and start, shared) a workspace on a
    /// `shared_hosts` machine over ssh.
    HostWorkspaceCreate {
        host: String,
        repo: String,
        name: Option<String>,
        yolo: bool,
        agent: Option<String>,
    },
    /// `agent send --host`: queue a message on a `shared_hosts` machine.
    HostAgentSend {
        host: String,
        target: String,
        body: MessageBody,
        /// `<repo>/<slug>` as the host names them; never defaulted.
        workspace: String,
    },
    AgentSend {
        /// A label (`claude#2`, `primary`) or a numeric instance id.
        target: String,
        body: MessageBody,
        /// `<repo>/<slug>` when addressing an agent in ANOTHER workspace;
        /// `None` means the current workspace (the pre-existing behavior).
        workspace: Option<String>,
    },
    AgentMessages {
        view: MessagesView,
        undelivered: bool,
        limit: usize,
        /// `--id N`: print that one message in full instead of a listing.
        id: Option<i64>,
        /// `--json`: print message objects (bodies included) instead.
        json: bool,
    },
    AgentWhoami,
    AgentReply {
        /// The message being answered; `None` = the latest one received.
        to: Option<i64>,
        body: MessageBody,
    },
    AgentWait {
        /// Only return a message from this sender (label as displayed, or
        /// instance id).
        from: Option<String>,
        /// Only return messages with an id above this one.
        after: Option<i64>,
        /// 0 = wait forever.
        timeout_secs: u64,
        /// `--done <agent>`: also return once that agent reports `done` (or
        /// `blocked`) after the baseline — the `--after` message's creation
        /// time, else when the wait started.
        done: Option<String>,
    },
    AgentAdd {
        kind: String,
    },
    /// `wsx agent remove <label>` — detach a non-primary agent from the
    /// current workspace.
    AgentRemove {
        label: String,
    },
    StatusSet {
        state: String,
        message: Option<String>,
        /// Recap fields passed alongside the status, so the common
        /// "set status and refresh the recap" pair is one call. All-`None`
        /// leaves the recap untouched.
        recap: RecapFields,
    },
    StatusClear,
    /// `wsx status show` (or bare `wsx status`) — the workspace's derived
    /// status plus each agent's.
    StatusShow {
        workspace: Option<String>,
        json: bool,
    },
    StatusFromHook {
        /// The harness whose event payload is on stdin. `None` falls back to
        /// the resolved workspace's agent kind.
        agent: Option<String>,
    },
    StatusFromNotify {
        /// The harness whose `notify` payload is the trailing positional arg.
        /// `None` falls back to the resolved workspace's agent kind.
        agent: Option<String>,
        /// The raw JSON payload Codex passes as the final argv element. If
        /// multiple bare positional args appear, the last one wins; extra args
        /// are tolerated rather than rejected (unlike `from-hook`) because
        /// `notify` must never fail a turn.
        payload: Option<String>,
    },
    RecapSet {
        goal: Option<String>,
        state: Option<String>,
        next: Option<String>,
        goal_short: Option<String>,
        state_short: Option<String>,
        next_short: Option<String>,
    },
    RecapShow {
        workspace: Option<String>,
        json: bool,
    },
    RecapClear,
    SeriesShow {
        workspace: Option<String>,
        json: bool,
    },
    /// Empty `title` clears it.
    SeriesTitle {
        title: String,
        workspace: Option<String>,
    },
    /// `wsx stack restack` — rebase a stacked layer onto its new base.
    StackRestack {
        workspace: Option<String>,
    },
    /// `wsx context show` — print the workspace context digest.
    ContextShow {
        workspace: Option<String>,
    },
    /// `wsx context write` — write the digest under the state dir, print its path.
    ContextWrite,
}

/// The six optional recap one-liners, as `--goal`/`--state`/`--next` and
/// their `-short` forms. Shared by `status set` so both commands accept
/// exactly the same flags.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RecapFields {
    pub goal: Option<String>,
    pub state: Option<String>,
    pub next: Option<String>,
    pub goal_short: Option<String>,
    pub state_short: Option<String>,
    pub next_short: Option<String>,
}

impl RecapFields {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The field a recap flag writes to, or `None` if `flag` isn't one.
    pub fn slot(&mut self, flag: &str) -> Option<&mut Option<String>> {
        Some(match flag {
            "--goal" => &mut self.goal,
            "--state" => &mut self.state,
            "--next" => &mut self.next,
            "--goal-short" => &mut self.goal_short,
            "--state-short" => &mut self.state_short,
            "--next-short" => &mut self.next_short,
            _ => return None,
        })
    }
}

#[derive(Debug)]
pub enum ValueSource {
    Literal(String),
    File(PathBuf),
}

impl ValueSource {
    pub fn from_arg(value: String) -> Self {
        if let Some(path) = value.strip_prefix('@') {
            ValueSource::File(PathBuf::from(path))
        } else {
            ValueSource::Literal(value)
        }
    }

    pub fn resolve(self) -> Result<String> {
        match self {
            ValueSource::Literal(s) => Ok(s),
            ValueSource::File(p) => std::fs::read_to_string(&p)
                .map_err(|e| Error::UserInput(format!("read {}: {e}", p.display()))),
        }
    }
}

/// `wsx workspace tag <op>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagOp {
    Add,
    Rm,
    List,
}
