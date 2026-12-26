//! Small types the app passes around: events, selection targets, and
//! the enums describing how a session stopped or what is pending.

use super::*;

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub enum AppEvent {
    Tick,
    Key(crossterm::event::KeyEvent),
    Resize(u16, u16),
    SetupLine(String),
    SetupFinished { id: WorkspaceId, ok: bool },
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionTarget {
    Repo(crate::data::store::RepoId),
    Workspace(crate::data::store::WorkspaceId),
    /// A repo's summary row for workspaces hidden by `rule`.
    HiddenGroup {
        repo: crate::data::store::RepoId,
        rule: crate::data::hide_rules::HideRule,
    },
    /// A synced workspace with no copy on this machine.
    Elsewhere {
        repo: crate::data::store::RepoId,
        uuid: String,
    },
    /// A PR-state section header in the repo focus view.
    FocusSection {
        repo: crate::data::store::RepoId,
        section: crate::ui::dashboard::FocusSection,
    },
}

/// Outcome of `ensure_workspace_session`. `AgentMissing` signals to callers
/// that the spawn failed because the agent binary was not on PATH; the
/// helper already set `Modal::AgentMissing` (unless a background caller
/// passed `surface_missing = false`), so callers should skip the view switch
/// and leave the modal up. `Refused` signals that the session
/// was not touched because `attach_is_blocked` refused it (a live archive
/// is tearing the workspace down), or because the workspace's create has not
/// made its worktree yet — callers should treat this exactly like
/// `AgentMissing`: skip the view switch, set no session, leave things alone.
/// `WorktreeMissing` signals that the spawn was refused because a settled
/// workspace's worktree does not exist; the helper put up a `Modal::Error`
/// pointing at archive, on the same terms, and callers treat it like
/// `AgentMissing` too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachReady {
    Ok,
    AgentMissing,
    Refused,
    WorktreeMissing,
}

/// A setting to open in `$EDITOR` before the next frame.
#[derive(Debug, Clone)]
pub enum PendingEdit {
    Repo {
        repo_id: crate::data::store::RepoId,
        field: RepoSettingField,
    },
    /// A global key; `selected` reopens the settings drawer on its row.
    Global { key: &'static str, selected: usize },
}

/// Why the agent paused at end-of-turn. Distinguishes "asked the user
/// something and is waiting for an answer" from "finished a task".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoppedKind {
    /// The agent invoked `AskUserQuestion` or `ExitPlanMode` and the
    /// user hasn't responded yet, OR the final assistant text ended
    /// with `?` (fallback). Maps to the "?" dashboard glyph.
    AwaitingAnswer,
    /// The agent finished without asking the user anything. Maps to
    /// the "✓" dashboard glyph.
    Complete,
}

/// The dashboard detail bar as drawn, for dragging its top edge: where it
/// sits and the heights [`DetailBarConfig::drag_bounds`] allows it.
///
/// [`DetailBarConfig::drag_bounds`]: crate::config::detail_bar_config::DetailBarConfig::drag_bounds
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DetailBarDrag {
    pub rect: ratatui::layout::Rect,
    pub min: u16,
    pub max: u16,
}

impl DetailBarDrag {
    /// The bar's height with its grabbed row (`grab` rows below its top)
    /// at `row`, its bottom edge held still, clamped to the bounds.
    pub fn height_at(&self, row: u16, grab: u16) -> u16 {
        let bottom = self.rect.y.saturating_add(self.rect.height);
        bottom
            .saturating_sub(row.saturating_sub(grab))
            .clamp(self.min, self.max)
    }
}

/// How many hourly activity buckets to retain, in memory and in the DB. Sized
/// to the largest selectable usage-graph window (30 days), so the setting is
/// purely a view over already-collected data rather than affecting retention.
pub(crate) const MAX_ACTIVITY_HOURS: u64 = 720;

/// A no-PR branch's remote-tracking refs (`App::pr_no_pr_refs`) and when
/// they were last re-read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoPrRefs {
    pub refs: String,
    pub probed_ms: i64,
}
