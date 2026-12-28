//! Synced workspaces on the dashboard: the badge a row carries, and the rows
//! for workspaces that have no copy on this machine yet.

use crate::data::store::RepoId;
use crate::ui::dashboard::row::{ColumnWidths, ELBOW_WIDTH, GLYPH_WIDTH, GUTTER_WIDTH};
use crate::ui::dashboard::status::Status;
use crate::ui::text::{display_width, truncate, truncate_pad};
use crate::ui::theme::Theme;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

/// Marks a synced workspace, with or without a copy here.
pub(crate) const SYNC_ICON: &str = "⇄";

/// The most cells a machine's name takes in a badge.
const MACHINE_WIDTH: usize = 20;

/// Where a synced workspace stands, seen from this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncBadge {
    /// Active here, and its host has everything.
    Synced,
    /// Active here, with the age of the last sync when it is known.
    Pending(Option<String>),
    /// Active here, about to go to another machine.
    HandingOver,
    /// Active on another machine, whose name isn't known if its host has not
    /// been reached yet.
    On(Option<String>),
    /// Another machine let go of it and none took it.
    Unclaimed,
    /// This machine took it, but the pickup didn't finish.
    Unfinished,
    /// Work was done here after another machine took over.
    Diverged,
    /// A leftover copy: archived on its host, or not synced anymore.
    Stale,
}

impl SyncBadge {
    pub fn text(&self) -> String {
        match self {
            SyncBadge::Synced => "synced".into(),
            SyncBadge::Pending(Some(age)) => format!("sync pending {age}"),
            SyncBadge::Pending(None) => "sync pending".into(),
            SyncBadge::HandingOver => "handing over".into(),
            SyncBadge::On(Some(m)) => format!("on {}", truncate(m, MACHINE_WIDTH)),
            SyncBadge::On(None) => "on another machine".into(),
            SyncBadge::Unclaimed => "free to pick up".into(),
            SyncBadge::Unfinished => "pickup unfinished".into(),
            SyncBadge::Diverged => "diverged".into(),
            SyncBadge::Stale => "stale copy".into(),
        }
    }

    pub fn style(&self, theme: &Theme) -> Style {
        match self {
            SyncBadge::Synced => theme.row_dim_style(),
            SyncBadge::On(_) | SyncBadge::Unclaimed => theme.header_style(),
            SyncBadge::Pending(_)
            | SyncBadge::HandingOver
            | SyncBadge::Unfinished
            | SyncBadge::Stale => theme.warn_style(),
            SyncBadge::Diverged => theme.err_style(),
        }
    }

    /// The icon's color: the text's, but green when all is well, like the
    /// shared badge beside it.
    pub fn icon_style(&self, theme: &Theme) -> Style {
        match self {
            SyncBadge::Synced => theme.status_style(Status::Complete),
            _ => self.style(theme),
        }
    }
}

/// A synced workspace without a copy here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElsewhereItem {
    pub repo: RepoId,
    pub uuid: String,
    pub slug: String,
    pub badge: SyncBadge,
    /// Since the last sync.
    pub ago_secs: Option<u64>,
}

impl ElsewhereItem {
    /// Whether the `/` needle finds it. It has no tags or status to match.
    pub fn matches(&self, repo_name: &str, needle: &str) -> bool {
        let needle = needle.to_lowercase();
        [self.slug.as_str(), repo_name, &self.badge.text()]
            .iter()
            .any(|s| s.to_lowercase().contains(&needle))
    }
}

/// The item as a row, its name and age in the columns of the others.
pub fn elsewhere_line(
    item: &ElsewhereItem,
    repo_prefix: Option<&str>,
    widths: ColumnWidths,
    selected: bool,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let dim = theme.row_dim_style();
    let gutter = if selected { "▍" } else { "▎" };
    let name = match repo_prefix {
        Some(repo) => format!("{SYNC_ICON} {repo}/{}", item.slug),
        None => format!("{SYNC_ICON} {}", item.slug),
    };
    let left = widths.agent + GUTTER_WIDTH + ELBOW_WIDTH + GLYPH_WIDTH + widths.branch;
    let ago = item.ago_secs.map_or(String::new(), |s| {
        format!(
            "synced {} ago",
            crate::util::time::format_age(s as i64 * 1000)
        )
    });
    let room = width.saturating_sub(left);
    let badge = truncate(&item.badge.text(), room);
    let after = room.saturating_sub(display_width(&badge));
    let ago = if display_width(&ago) < after {
        ago
    } else {
        String::new()
    };
    Line::from(vec![
        Span::raw(" ".repeat(widths.agent)),
        Span::styled(gutter, dim),
        Span::styled("├  ", dim),
        Span::raw(" ".repeat(GLYPH_WIDTH)),
        Span::styled(
            format!("{} ", truncate_pad(&name, widths.branch.saturating_sub(1))),
            dim,
        ),
        Span::styled(badge, item.badge.style(theme)),
        Span::raw(" ".repeat(after - display_width(&ago))),
        Span::styled(ago, dim),
    ])
}

/// One line naming the hosts whose synced workspaces could not be listed:
/// `(name, error)` for each.
pub fn unreachable_text(failed: &[(String, String)]) -> Option<String> {
    match failed {
        [] => None,
        [(_, error)] => Some(format!("synced workspaces: {}", first_line(error))),
        many => {
            let names: Vec<&str> = many.iter().map(|(name, _)| name.as_str()).collect();
            Some(format!(
                "synced workspaces: no answer from {}",
                names.join(", ")
            ))
        }
    }
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or_default()
}
