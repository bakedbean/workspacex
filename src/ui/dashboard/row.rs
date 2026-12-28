//! Shared column composer for V5 workspace rows. Returns a
//! `ratatui::text::Line` so view modules can drop it straight into a
//! `ListItem`.
//!
//! Columns (left → right):
//!   1-4ch ▎ agent strip (one bar per live agent, primary rightmost;
//!         derived per frame, not user-configurable — see `ColumnWidths`)
//!   1ch  ▎ gutter (status color)
//!   3ch  ├  elbow (faint, centered)
//!   2ch  status glyph (status color) or spinner frame (primary agent color)
//!   28ch ⎇ branch (left-aligned, ellipsized)
//!   16ch ⏺ #N pr-lifecycle chip (blank when no PR)
//!   6ch  ● Np procs (or faint dot when zero)
//!   12ch +N −N diff
//!   flex └ message (or em-dash)
//!   10ch right-aligned Ns ago

use crate::git::DiffStats;
use crate::git::forge::{BranchLifecycle, ReviewDecision};
use crate::pty::session::AgentKind;
use crate::ui::dashboard::column_content::{ColumnBody, ColumnEmphasis, RecapSegment, RowColumn};
use crate::ui::dashboard::spinner;
use crate::ui::dashboard::status::Status;
use crate::ui::dashboard::synced::{SYNC_ICON, SyncBadge};
use crate::ui::text::{display_width, fit_tags, truncate, truncate_pad, truncate_words};
use crate::ui::theme::Theme;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

pub const DEFAULT_BRANCH_WIDTH: usize = 28;
pub const DEFAULT_PR_WIDTH: usize = 16;
pub const MIN_BRANCH_WIDTH: usize = 10;
pub const MIN_PR_WIDTH: usize = 8;
pub const MAX_BRANCH_WIDTH: usize = 80;
pub const MAX_PR_WIDTH: usize = 24;
const PROCS_WIDTH: usize = 6;
pub const DIFF_WIDTH: usize = 12;
const AGE_WIDTH: usize = 10;
/// The synced icon and the space after it.
const SYNC_ICON_WIDTH: usize = 2;
pub(crate) const GUTTER_WIDTH: usize = 1;
pub(crate) const ELBOW_WIDTH: usize = 3;
pub(crate) const GLYPH_WIDTH: usize = 2;
pub const DEFAULT_AGENT_WIDTH: usize = 1;
/// Cap on the agent strip. Five live agents is one keystroke away — the
/// agents panel's `a` key adds all four kinds at once — so the strip must
/// degrade rather than grow without bound.
pub const MAX_AGENT_WIDTH: usize = 4;

/// Column widths. `branch`/`pr` are user-resizable and clamped to safe
/// ranges by `ColumnWidths::clamped` (called from the config read path) so
/// the renderer never has to defend itself against pathological inputs;
/// `agent` is derived per frame instead — see its field doc below.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColumnWidths {
    pub branch: usize,
    pub pr: usize,
    /// Derived per frame from the live-agent count across visible rows —
    /// NOT user-configurable and NOT read from settings. Set via
    /// `with_agent` by the view dispatchers in `dashboard::mod`.
    pub agent: usize,
}

impl ColumnWidths {
    pub fn clamped(branch: usize, pr: usize) -> Self {
        Self {
            branch: branch.clamp(MIN_BRANCH_WIDTH, MAX_BRANCH_WIDTH),
            pr: pr.clamp(MIN_PR_WIDTH, MAX_PR_WIDTH),
            agent: DEFAULT_AGENT_WIDTH,
        }
    }

    pub fn with_agent(self, agent: usize) -> Self {
        Self {
            agent: agent.clamp(DEFAULT_AGENT_WIDTH, MAX_AGENT_WIDTH),
            ..self
        }
    }
}

impl Default for ColumnWidths {
    fn default() -> Self {
        Self {
            branch: DEFAULT_BRANCH_WIDTH,
            pr: DEFAULT_PR_WIDTH,
            agent: DEFAULT_AGENT_WIDTH,
        }
    }
}

/// A workspace lifecycle badge, rendered immediately after the branch name.
/// Distinct from the agent-status glyph in column 3: that one tracks whether
/// the *agent* is live, this one whether the *workspace* is ready. Both can
/// animate at once — you can attach to a workspace while its setup runs —
/// and conflating them would lose that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleBadge {
    /// Create in flight: fetching, checking out, or running setup.
    Provisioning,
    /// Archive in flight: script, worktree removal, branch delete.
    Archiving,
    SetupFailed,
    SetupCancelled,
    /// The worktree was never created (a failed fetch or checkout).
    NoWorktree,
}

impl LifecycleBadge {
    /// Rendered text, including the leading space that separates it from the
    /// branch name. `tick` drives the spinner on the in-flight variants, and
    /// is `u32` to match `spinner::frame` (`src/ui/dashboard/spinner.rs:11`).
    ///
    /// The in-flight variants are a bare spinner: which way the workspace is
    /// heading (being created vs. torn down) is carried by the color the
    /// renderer applies (`style()`), not by an extra icon cell.
    pub fn glyph(self, tick: u32) -> String {
        match self {
            LifecycleBadge::Provisioning | LifecycleBadge::Archiving => {
                format!(" {}", spinner::frame(tick))
            }
            LifecycleBadge::SetupFailed => " ⚙!".to_string(),
            LifecycleBadge::SetupCancelled => " ⚙?".to_string(),
            LifecycleBadge::NoWorktree => " ✗".to_string(),
        }
    }

    /// Display columns this badge consumes: a space plus the glyph cells.
    /// The in-flight spinners and `NoWorktree` are one cell; the setup
    /// outcomes are two.
    pub fn width(self) -> usize {
        match self {
            LifecycleBadge::Provisioning
            | LifecycleBadge::Archiving
            | LifecycleBadge::NoWorktree => 2,
            LifecycleBadge::SetupFailed | LifecycleBadge::SetupCancelled => 3,
        }
    }

    /// Whether this badge points at a setup log the user can open (`?` then
    /// `l`). The two setup outcomes obviously do — the log is where the
    /// reason lives — and so do the in-flight spinners, whose viewer tails
    /// the run as it happens. `NoWorktree` does not: a failed fetch or
    /// checkout never reached the setup phase, so no log was ever written.
    pub fn offers_setup_log(self) -> bool {
        !matches!(self, LifecycleBadge::NoWorktree)
    }

    /// Foreground for the badge. Provisioning spins in the theme's `ok`
    /// green (something is being added); archiving spins in `err` red
    /// (something is being removed) — the same additive/destructive pairing
    /// the shared badge uses for live vs. dead. The terminal failure states
    /// stay red.
    pub fn style(self, theme: &Theme) -> Style {
        match self {
            LifecycleBadge::Provisioning => theme.ok_style(),
            LifecycleBadge::Archiving
            | LifecycleBadge::SetupFailed
            | LifecycleBadge::SetupCancelled
            | LifecycleBadge::NoWorktree => theme.err_style(),
        }
    }
}

/// One peer's identity and recent terminal activity, independent of task status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerIndicator {
    pub agent: AgentKind,
    pub active: bool,
}

/// Inputs the renderer needs about one workspace, gathered by the caller
/// from `app.rs` state.
#[derive(Debug, Clone)]
pub struct RowInputs {
    pub agent: AgentKind,
    /// Non-primary agents in this workspace, in creation order. The
    /// primary is `agent` and is rendered unconditionally; a peer appears
    /// unless its session exited in this wsx run, so a finished reviewer
    /// drops out and the strip narrows back on its own, while a registered
    /// peer whose PTY died with the previous wsx process keeps its bar
    /// across restarts (see `App::strip_instances`).
    pub peers: Vec<PeerIndicator>,
    pub status: Status,
    pub branch: String,
    pub pr_number: Option<u32>,
    pub procs: u32,
    pub diff: Option<DiffStats>,
    pub column: Option<RowColumn>,
    pub ago_secs: Option<u64>,
    /// Epoch-ms of last activity; orders rows inside older recency tiers.
    /// Whole-second `ago_secs` ties and unties as the clock ticks.
    pub last_active_ms: Option<i64>,
    pub selected: bool,
    pub yolo: bool,
    /// Workspace lifecycle badge, rendered after the branch name. `None` for
    /// a healthy, idle workspace.
    pub badge: Option<LifecycleBadge>,
    /// A peer message is queued for an agent here that wsx has stopped trying
    /// to inject. Renders a `✉!` badge next to the branch. Orthogonal to
    /// `badge`: that one tracks the workspace's own lifecycle, this one the
    /// mail queue, and both can be showing at once.
    pub undelivered_mail: bool,
    /// Where a synced workspace stands. Drawn as an icon before the branch
    /// glyph, and as text at the end of the message column, or in place of
    /// the age when that column has no room.
    pub sync: Option<SyncBadge>,
    /// Workspace is tmux-backed ("shared"): its agent sessions live in a
    /// tmux server and survive wsx quitting. Renders a badge before the
    /// branch glyph.
    pub shared: bool,
    /// The shared workspace's tmux session is currently alive (a client is
    /// attached in this wsx, or it survives detached on the server). Colors
    /// the shared badge green; red means shared-but-no-live-session (the
    /// session died or was never started).
    pub shared_active: bool,
    pub has_multi_pane_layout: bool,
    pub lifecycle: Option<BranchLifecycle>,
    /// The PR's review verdict, drawn as a trailing mark on the PR chip.
    /// `None` when the repo has no approval gate, when the verdict hasn't
    /// been fetched, or when `gh` couldn't answer — all render as no mark.
    pub review: Option<ReviewDecision>,
    /// Unresolved review-thread count, drawn as digits after the mark
    /// (`✗3`). `None` or zero draw nothing; ignored without a verdict.
    pub unresolved: Option<u32>,
    /// Human PR-comment count, drawn as a badge after the mark on any open
    /// PR. `None` or zero draw nothing.
    pub comments: Option<u32>,
    pub nerd_fonts: bool,
    /// The workspace's custom name color, chosen from the xterm-256 palette
    /// via the `C` picker. `None` = the theme's default styling for the span.
    pub name_color: Option<Color>,
    pub workspace_id: crate::data::store::WorkspaceId,
    /// Workspace tags, sorted; drawn dim after the branch name.
    pub tags: Vec<std::sync::Arc<str>>,
}

impl RowInputs {
    /// The counts that trail this row's PR chip.
    pub fn pr_counts(&self) -> crate::ui::theme::PrCounts {
        crate::ui::theme::PrCounts {
            unresolved: self.unresolved,
            comments: self.comments,
            nerd_fonts: self.nerd_fonts,
        }
    }
}

impl crate::ui::dashboard::sort::SortRow for RowInputs {
    fn sort_status(&self) -> Status {
        self.status
    }
    fn sort_ago_secs(&self) -> Option<u64> {
        self.ago_secs
    }
    fn sort_last_active_ms(&self) -> Option<i64> {
        self.last_active_ms
    }
    fn sort_name(&self) -> &str {
        &self.branch
    }
}

/// The leftmost column: one identity cell per agent, right-aligned so the
/// primary stays adjacent to the status gutter. Active peer cells animate
/// without changing workspace status or grouping. Always returns exactly
/// `widths.agent` chars so activity cannot shift the row's column alignment.
pub fn agent_strip_spans(
    inputs: &RowInputs,
    widths: ColumnWidths,
    tick: u32,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let cells = widths.agent.max(1);
    let total = inputs.peers.len() + 1;
    let peer_span = |peer: &PeerIndicator| {
        let glyph = if peer.active {
            spinner::frame(tick)
        } else {
            '▎'
        };
        Span::styled(glyph.to_string(), theme.agent_style(peer.agent))
    };
    if total > cells {
        // Overflow keeps the newest peers and the primary. The marker for
        // hidden peers animates if any is active; otherwise it is `+`.
        // With only one cell there is no room for the marker.
        let peer_cells = cells.saturating_sub(2);
        if cells >= 2 {
            let hidden = &inputs.peers[..inputs.peers.len() - peer_cells];
            spans.push(match hidden.iter().find(|peer| peer.active) {
                Some(peer) => peer_span(peer),
                None => Span::styled("+".to_string(), theme.row_dim_style()),
            });
        }
        for peer in &inputs.peers[inputs.peers.len() - peer_cells..] {
            spans.push(peer_span(peer));
        }
    } else {
        let pad = cells - total;
        if pad > 0 {
            spans.push(Span::raw(" ".repeat(pad)));
        }
        for peer in &inputs.peers {
            spans.push(peer_span(peer));
        }
    }
    spans.push(Span::styled(
        "▎".to_string(),
        theme.agent_style(inputs.agent),
    ));
    spans
}

/// Alternates a faint background across workspace rows so each reads as its
/// own band, as the focus view does. Counted over workspace rows only:
/// `reset` at each repo or section header, and group lines in between don't
/// flip the pattern. The list's highlight paints over it, so the selected
/// row still stands out.
#[derive(Default)]
pub struct RowStripe(usize);

impl RowStripe {
    pub fn reset(&mut self) {
        self.0 = 0;
    }

    pub fn item(
        &mut self,
        line: Line<'static>,
        theme: &Theme,
    ) -> ratatui::widgets::ListItem<'static> {
        let tinted = self.0 % 2 == 1;
        self.0 += 1;
        let item = ratatui::widgets::ListItem::new(line);
        if tinted {
            item.style(Style::default().bg(theme.bg_alt))
        } else {
            item
        }
    }
}

pub fn render(
    inputs: &RowInputs,
    widths: ColumnWidths,
    tick: u32,
    theme: &Theme,
    total_width: usize,
) -> Line<'static> {
    let branch_width = widths.branch;
    let pr_width = widths.pr;
    let mut spans: Vec<Span<'static>> = Vec::new();

    // 0: agent identity strip — one fixed-per-kind colored cell per agent,
    // with active peers animated and the primary rightmost. The two-tone
    // left edge separates agent identity from task status. Plain Unicode,
    // no nerd-font gating (same glyph as the gutter).
    spans.extend(agent_strip_spans(inputs, widths, tick, theme));

    // 1: gutter — thicker bar on the selected row gives a high-contrast
    // leading edge that doesn't rely on the row-bg tint being visible.
    let gutter_glyph = if inputs.selected { "▍" } else { "▎" };
    spans.push(Span::styled(
        gutter_glyph.to_string(),
        theme.status_style(inputs.status),
    ));

    // 2: elbow
    spans.push(Span::styled("├  ".to_string(), theme.row_dim_style()));

    // 3: glyph or spinner. The static glyph is colored by status like the
    // gutter bar beside it. The live spinner instead takes the primary
    // agent's identity color: the motion already says "busy", so the color
    // is free to say *who* is busy — and it stays legible on the fully
    // colorized row, where a second status-toned cell would blur into the
    // bar. The gutter keeps the status tone, so the pair reads as a
    // two-tone edge: agent on the spinner, status on the bar.
    let (glyph, glyph_style) = if inputs.status.is_live() {
        (
            spinner::frame(tick).to_string(),
            theme.agent_style(inputs.agent),
        )
    } else {
        (
            inputs.status.glyph().to_string(),
            theme.status_style(inputs.status),
        )
    };
    let mut glyph_padded = String::with_capacity(2);
    glyph_padded.push_str(&glyph);
    while display_width(&glyph_padded) < GLYPH_WIDTH {
        glyph_padded.push(' ');
    }
    spans.push(Span::styled(glyph_padded, glyph_style));

    // 4: branch — the row's identity column (the workspace name never
    // diverged from the branch in practice, so the branch alone carries
    // identity). The NAME is bold like the name column it replaced, and
    // warn-colored when YOLO; the leading branch GLYPH is colored by PR
    // lifecycle instead (dim when unknown / no PR), matching the chip column
    // that follows and the shared-workspace picker, so the glyph's shape and
    // its color tell the same story.
    // Optionally prefixed by the multi-pane-layout glyph: the
    // nf-fa-columns glyph (U+F0DB) renders as a 1-cell glyph in
    // most nerd-font terminals, so the prefix consumes 2 display
    // cells: 1 for the glyph + 1 trailing space. The branch text
    // target shrinks by that amount so the total span width still
    // equals `branch_width` and downstream columns stay aligned.
    let layout_badge_width = if inputs.has_multi_pane_layout && inputs.nerd_fonts {
        2
    } else {
        0
    };
    if inputs.has_multi_pane_layout && inputs.nerd_fonts {
        spans.push(Span::styled("\u{f0db} ".to_string(), theme.row_dim_style()));
    }
    // Shared (tmux-backed) badge, immediately left of the branch glyph:
    // with nerd fonts, nf-md-check_network while the session is alive and
    // nf-md-close_network when it isn't; hollow diamond otherwise.
    // Unlike the layout glyph this renders in BOTH font modes: shared-ness
    // matters on machines without nerd fonts too. Green while the tmux
    // session is alive (attached here or detached on the server); red when
    // the workspace is shared but no live session backs it — a "semi-failed"
    // state where the session has exited (or was never started), so a remote
    // peer browsing this host can't attach to it.
    let shared_badge_width = if inputs.shared { 2 } else { 0 };
    if inputs.shared {
        let badge = if inputs.nerd_fonts {
            if inputs.shared_active {
                "\u{f0c53} "
            } else {
                "\u{f015b} "
            }
        } else {
            "◇ "
        };
        let badge_style = if inputs.shared_active {
            theme.status_style(Status::Complete)
        } else {
            theme.err_style()
        };
        spans.push(Span::styled(badge.to_string(), badge_style));
    }
    // The setup-failed badge sits IMMEDIATELY after the visible branch
    // characters (then trailing padding fills the rest of `branch_width`)
    // so it stays attached to the branch even when truncated to `…`.
    let setup_badge_width = inputs.badge.map(|b| b.width()).unwrap_or(0);
    let mail_badge_width = if inputs.undelivered_mail { 3 } else { 0 };
    let other_badges_width =
        layout_badge_width + shared_badge_width + setup_badge_width + mail_badge_width;
    // Synced icon, right of the shared badge. Dropped where the other badges
    // fill the column: the badge text at the row's end still says it.
    let sync_icon = inputs
        .sync
        .as_ref()
        .filter(|_| other_badges_width + SYNC_ICON_WIDTH < branch_width);
    let sync_icon_width = sync_icon.map_or(0, |_| SYNC_ICON_WIDTH);
    if let Some(sync) = sync_icon {
        spans.push(Span::styled(
            format!("{SYNC_ICON} "),
            sync.icon_style(theme),
        ));
    }
    let branch_glyph = crate::ui::theme::branch_glyph(inputs.lifecycle, inputs.nerd_fonts);
    let branch_text = format!("{} {}", branch_glyph, inputs.branch);
    let branch_target = branch_width
        .saturating_sub(other_badges_width + sync_icon_width)
        .max(1);
    let branch_truncated = truncate(&branch_text, branch_target);
    let branch_visible_width = display_width(&branch_truncated);
    // Tags only get the room left after the whole name; they never truncate it.
    let tags_cell = if display_width(&branch_text) <= branch_target {
        fit_tags(&inputs.tags, branch_target - branch_visible_width)
    } else {
        String::new()
    };
    let tags_width = display_width(&tags_cell);
    let mut name_style = Style::default().add_modifier(Modifier::BOLD);
    if inputs.yolo {
        name_style = name_style.fg(theme.warn);
    }
    // An explicitly chosen color overrides the implicit YOLO tint: the tint is
    // a default the user is entitled to replace. The cost is that a colored
    // YOLO workspace loses its warn coloring, which is the only YOLO marker on
    // the row — accepted, because ignoring the user's pick would be worse.
    if let Some(c) = inputs.name_color {
        name_style = name_style.fg(c);
    }
    let glyph_style = theme
        .lifecycle_style(inputs.lifecycle)
        .unwrap_or_else(|| theme.row_dim_style())
        .add_modifier(Modifier::BOLD);
    // Split the ALREADY-truncated text rather than truncating the glyph and
    // the name separately, so the column's cell budget is accounted for in
    // exactly one place and `branch_visible_width` above stays authoritative.
    // The `<glyph> ` prefix is two chars; in a column too narrow to hold even
    // that, everything left goes to the glyph span. `split_off` hands the
    // glyph span the existing buffer and allocates only the name, and its
    // char-boundary precondition is met by construction — the index comes
    // from `char_indices`. Bind that index before splitting: matching on the
    // iterator directly would hold a borrow across the mutation.
    let mut glyph_cell = branch_truncated;
    let name_split = glyph_cell.char_indices().nth(2).map(|(i, _)| i);
    let name_cell = name_split.map(|i| glyph_cell.split_off(i));
    spans.push(Span::styled(glyph_cell, glyph_style));
    if let Some(name_cell) = name_cell.filter(|n| !n.is_empty()) {
        spans.push(Span::styled(name_cell, name_style));
    }
    if !tags_cell.is_empty() {
        spans.push(Span::styled(tags_cell, theme.row_dim_style()));
    }
    if let Some(b) = inputs.badge {
        spans.push(Span::styled(b.glyph(tick), b.style(theme)));
    }
    if inputs.undelivered_mail {
        spans.push(Span::styled(" ✉!".to_string(), theme.err_style()));
    }
    let consumed = other_badges_width + sync_icon_width + branch_visible_width + tags_width;
    if consumed < branch_width {
        spans.push(Span::raw(" ".repeat(branch_width - consumed)));
    }

    // 5: PR chip — the same glyph/label/color pairing as the detail-bar
    // chip (`⏺ #123 open`) so the row and the bar can't drift. Blank when
    // the branch has no PR or the lifecycle hasn't been fetched yet.
    spans.extend(pr_chip_spans(
        inputs.lifecycle,
        inputs.pr_number,
        inputs.review,
        inputs.pr_counts(),
        pr_width,
        theme,
    ));

    // 6: procs
    let procs_cell = if inputs.procs > 0 {
        format!("● {}p", inputs.procs)
    } else {
        "  ·".to_string()
    };
    let procs_padded = truncate_pad(&procs_cell, PROCS_WIDTH);
    let procs_style = if inputs.procs > 0 {
        theme.status_style(Status::Thinking)
    } else {
        theme.row_dim_style()
    };
    spans.push(Span::styled(procs_padded, procs_style));

    // 7: diff
    spans.extend(diff_spans(inputs.diff, DIFF_WIDTH, theme));

    // 8: message (flex)
    let left_consumed = widths.agent
        + GUTTER_WIDTH
        + ELBOW_WIDTH
        + GLYPH_WIDTH
        + branch_width
        + pr_width
        + PROCS_WIDTH
        + DIFF_WIDTH;
    let right_consumed = AGE_WIDTH;
    let message_width = total_width
        .saturating_sub(left_consumed + right_consumed)
        .max(1);
    // It takes up to half of the message column, a space on its left
    // included. Where that is too little to tell anything, it goes in place
    // of the age.
    let sync_room = message_width / 2;
    let sync_inline = sync_room > AGE_WIDTH;
    let sync = inputs.sync.as_ref().map(|b| {
        let room = if sync_inline { sync_room } else { AGE_WIDTH };
        (truncate(&b.text(), room - 1), b.style(theme))
    });
    let sync_width = sync.as_ref().map_or(0, |(t, _)| display_width(t) + 1);
    let message_width = if sync_inline {
        message_width - sync_width
    } else {
        message_width
    };
    if let Some(col) = inputs.column.as_ref() {
        let prefix = if col.reported { "▸ " } else { "└ " };
        let body_width = message_width.saturating_sub(prefix.chars().count());
        spans.push(Span::styled(
            prefix.to_string(),
            theme.status_style(inputs.status),
        ));
        let token = truncate(&col.token, body_width);
        let token_style = if inputs.status == Status::Stalled && !col.reported {
            theme.warn_style()
        } else {
            theme.status_style(inputs.status)
        };
        let mut used = display_width(&token);
        spans.push(Span::styled(token, token_style));
        let avail = body_width.saturating_sub(used);
        let (rest, rest_style) = match &col.body {
            // One grey for every recap. Fading a stale one only made the
            // text unreadable without making the staleness legible; the PM
            // pane carries that signal as an explicit `recap stale` fact.
            ColumnBody::Recap { segments } => {
                (fit_segments(segments, avail), theme.row_dim_style())
            }
            ColumnBody::Fallback { text, emphasis } => {
                let sep_len = SEG_SEP.chars().count();
                let fitted = if avail > sep_len + 1 {
                    format!("{SEG_SEP}{}", truncate_words(text, avail - sep_len))
                } else {
                    String::new()
                };
                let style = match emphasis {
                    ColumnEmphasis::Dim => theme.row_dim_style(),
                    ColumnEmphasis::Status => theme.status_style(inputs.status),
                    ColumnEmphasis::Warn => theme.warn_style(),
                };
                (fitted, style)
            }
            ColumnBody::Empty => (String::new(), theme.row_dim_style()),
        };
        used += display_width(&rest);
        if !rest.is_empty() {
            spans.push(Span::styled(rest, rest_style));
        }
        spans.push(Span::styled(
            " ".repeat(body_width.saturating_sub(used)),
            theme.row_dim_style(),
        ));
    } else {
        let body = truncate_pad("—", message_width);
        spans.push(Span::styled(body, theme.row_dim_style()));
    }

    if let Some((text, style)) = sync {
        if sync_inline {
            spans.push(Span::raw(" "));
            spans.push(Span::styled(text, style));
        } else {
            spans.push(Span::styled(left_pad(&text, AGE_WIDTH), style));
            return Line::from(spans);
        }
    }

    // 9: ago, right-aligned
    let ago = format_ago(inputs.ago_secs);
    let ago_padded = left_pad(&ago, AGE_WIDTH);
    spans.push(Span::styled(ago_padded, theme.row_dim_style()));

    Line::from(spans)
}

/// The row's PR chip fitted to the chip column, or `None` when the cell
/// renders blank. Shared by `render` and `pr_chip_hit_span` so the painted
/// chip and its click target can't drift.
fn pr_chip(inputs: &RowInputs, pr_width: usize) -> Option<crate::ui::theme::PrChip> {
    crate::ui::theme::pr_chip(
        inputs.lifecycle?,
        inputs.pr_number,
        inputs.review,
        inputs.pr_counts(),
        pr_width,
    )
}

/// The PR-chip cell as spans, always exactly `pr_width` columns wide:
/// `⏺ #123 open` in the lifecycle color, then the review mark (`✓`, `✗ 3`)
/// in its own verdict color, then the dim comment badge, then padding. Blank when there is no PR or the
/// lifecycle is unknown. Shared by the dashboard row and the
/// workspace-updates panel so the chip cannot drift between the two.
pub fn pr_chip_spans(
    lifecycle: Option<BranchLifecycle>,
    pr_number: Option<u32>,
    review: Option<ReviewDecision>,
    counts: crate::ui::theme::PrCounts,
    pr_width: usize,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let chip =
        lifecycle.and_then(|lc| crate::ui::theme::pr_chip(lc, pr_number, review, counts, pr_width));
    let Some(chip) = chip else {
        return vec![Span::raw(" ".repeat(pr_width))];
    };
    let chip_style = theme
        .lifecycle_style(lifecycle)
        .unwrap_or_else(|| theme.dim_style());
    // The verdict mark and comment badge are their own spans so each
    // carries its own color. They're painted first-come: the lifecycle half
    // is truncated to whatever the column leaves after reserving the tail,
    // so neither can be clipped off the end.
    let mut tail: Vec<(String, Style)> = Vec::new();
    if let Some((mark, d)) = chip.mark() {
        tail.push((mark, theme.review_style(d)));
    }
    if let Some(badge) = chip.comment_badge() {
        tail.push((badge, theme.row_dim_style()));
    }
    if tail.is_empty() {
        return vec![Span::styled(
            truncate_pad(&chip.lifecycle_text, pr_width),
            chip_style,
        )];
    }
    let tail_width: usize = tail.iter().map(|(t, _)| 1 + display_width(t)).sum();
    let head = truncate(&chip.lifecycle_text, pr_width.saturating_sub(tail_width));
    let used = display_width(&head) + tail_width;
    let mut spans = vec![Span::styled(head, chip_style)];
    for (text, style) in tail {
        spans.push(Span::raw(" ".to_string()));
        spans.push(Span::styled(text, style));
    }
    spans.push(Span::raw(" ".repeat(pr_width.saturating_sub(used))));
    spans
}

/// The line-diff cell as spans, always exactly `width` columns: `+N` in the
/// ok color, `−N` in the err color, padded; blank when there is no diff or
/// it is empty. Shared by the dashboard row and the workspace-updates panel.
///
/// Counts are compacted (`12k`, `2M`) past four digits so the cell holds
/// its width for every `u32` at the default `DIFF_WIDTH`: the widest
/// compact pair, `+4294M −4294M`, is 13 columns, and anything short of
/// that fits in 12 — a cell that grows would push every column after it.
pub fn diff_spans(diff: Option<DiffStats>, width: usize, theme: &Theme) -> Vec<Span<'static>> {
    match diff {
        Some(d) if d.added > 0 || d.removed > 0 => {
            let added_text = format!("+{}", compact_count(d.added));
            let removed_text = format!("−{}", compact_count(d.removed));
            let content_width = added_text.chars().count() + 1 + removed_text.chars().count();
            let pad = width.saturating_sub(content_width);
            let mut spans = vec![
                Span::styled(added_text, theme.ok_style()),
                Span::styled(" ".to_string(), theme.dim_style()),
                Span::styled(removed_text, theme.err_style()),
            ];
            if pad > 0 {
                spans.push(Span::styled(" ".repeat(pad), theme.dim_style()));
            }
            spans
        }
        _ => vec![Span::styled(" ".repeat(width), theme.dim_style())],
    }
}

/// Cell offset and cell width of the clickable PR chip within a workspace
/// row, or `None` when the chip cell is blank. Offsets are relative to the
/// row's left edge; the caller adds the list area origin (and the row's y)
/// to build a screen rect. Padding to the chip cell's right is excluded so
/// clicks on blank space don't open a browser.
pub fn pr_chip_hit_span(inputs: &RowInputs, widths: ColumnWidths) -> Option<(u16, u16)> {
    let chip = pr_chip(inputs, widths.pr)?;
    let x = widths.agent + GUTTER_WIDTH + ELBOW_WIDTH + GLYPH_WIDTH + widths.branch;
    let width = display_width(&truncate(&chip.text(), widths.pr));
    Some((x as u16, width as u16))
}

/// A line count for the diff cell: plain up to four digits, then
/// thousands (`12k`) and millions (`2M`), truncated rather than rounded so
/// `9999` never reads as `10k`.
fn compact_count(n: u32) -> String {
    match n {
        0..=9_999 => n.to_string(),
        10_000..=999_999 => format!("{}k", n / 1_000),
        _ => format!("{}M", n / 1_000_000),
    }
}

const SEG_SEP: &str = " · ";

/// Base width a fallback (full-field) segment is held to while later
/// segments are being placed. After every included segment has its base
/// width, clipped fallback segments expand left-to-right into whatever
/// column width is left — so a wide dashboard shows more of a full field
/// instead of stranding blank space after a fixed clip.
const FALLBACK_SEGMENT_FLOOR: usize = 32;

/// Width-fit the recap segments into `avail` cells.
///
/// Pass 1 — inclusion at base widths: authored short forms count at full
/// length (they render verbatim), fallback full fields at
/// `FALLBACK_SEGMENT_FLOOR`. When there's meaningful room
/// (`avail > sep_len + 1`) the first segment (goal) is included, truncated
/// to what remains — below that nothing is emitted. Later segments (state,
/// next) are included only when their base width fits whole; one that
/// doesn't fit is dropped along with everything after it.
///
/// Pass 2 — expansion: leftover width is granted to clipped fallback
/// segments left-to-right. Each segment renders whole when its width
/// allows, word-boundary truncated otherwise.
///
/// Before fitting, authored short forms are upgraded to their full field
/// left-to-right whenever the full text renders whole without dropping a
/// segment the short layout showed — wide terminals read like the detail bar.
fn fit_segments(segments: &[RecapSegment], avail: usize) -> String {
    let parts = if segments.iter().any(|s| s.full.is_some()) {
        upgrade_to_full(segments, avail)
    } else {
        fit_parts(segments, avail)
    };
    let mut out = String::new();
    for part in parts {
        out.push_str(SEG_SEP);
        out.push_str(&part);
    }
    out
}

/// Greedy goal→state→next swap of short forms for full fields. A swap
/// sticks only if that segment renders untruncated and no fewer segments
/// render than before; otherwise the short form stays. Returns the parts of
/// the accepted layout.
fn upgrade_to_full(segments: &[RecapSegment], avail: usize) -> Vec<String> {
    let mut chosen = segments.to_vec();
    let mut best = fit_parts(&chosen, avail);
    for (i, seg) in segments.iter().enumerate() {
        let Some(full) = seg.full.as_ref() else {
            continue;
        };
        let mut candidate = chosen.clone();
        candidate[i] = RecapSegment {
            text: full.clone(),
            authored: true,
            full: None,
        };
        let parts = fit_parts(&candidate, avail);
        if parts.len() >= best.len() && parts.get(i) == Some(full) {
            best = parts;
            chosen = candidate;
        }
    }
    best
}

/// The three fitting passes; returns each emitted segment's rendered text.
fn fit_parts(segments: &[RecapSegment], avail: usize) -> Vec<String> {
    let sep_len = SEG_SEP.chars().count();

    let mut widths: Vec<usize> = Vec::with_capacity(segments.len());
    let mut used = 0usize;
    for (i, seg) in segments.iter().enumerate() {
        let len = display_width(&seg.text);
        let base = if seg.authored {
            len
        } else {
            len.min(FALLBACK_SEGMENT_FLOOR)
        };
        if i == 0 {
            if avail <= sep_len + 1 {
                break;
            }
            let w = base.min(avail - sep_len);
            used = sep_len + w;
            widths.push(w);
        } else if used + sep_len + base <= avail {
            used += sep_len + base;
            widths.push(base);
        } else {
            break;
        }
    }

    let mut leftover = avail.saturating_sub(used);
    for (w, seg) in widths.iter_mut().zip(segments) {
        if leftover == 0 {
            break;
        }
        let len = display_width(&seg.text);
        if !seg.authored && len > *w {
            let grow = (len - *w).min(leftover);
            *w += grow;
            leftover -= grow;
        }
    }

    // Pass 3 — render at the allocated widths, tracking the ACTUAL rendered
    // length: `truncate_words` keeps whole words, so a truncated segment can
    // come out well short of its target. That shortfall accrues as `bonus`
    // width, granted forward to later clipped fallback segments — otherwise
    // it would strand as blank space (allocation-only accounting bug).
    let mut out = Vec::with_capacity(segments.len());
    let mut bonus = 0usize;
    for (w, seg) in widths.iter().zip(segments) {
        let len = display_width(&seg.text);
        let mut target = *w;
        if !seg.authored && len > target && bonus > 0 {
            let grow = (len - target).min(bonus);
            target += grow;
            bonus -= grow;
        }
        let rendered = truncate_words(&seg.text, target);
        bonus += target - display_width(&rendered);
        out.push(rendered);
    }
    // The accrued shortfall can even re-admit segments pass 1 dropped: same
    // inclusion rule (whole base width fits), against bonus width only.
    for seg in segments.iter().skip(widths.len()) {
        let len = display_width(&seg.text);
        let base = if seg.authored {
            len
        } else {
            len.min(FALLBACK_SEGMENT_FLOOR)
        };
        if bonus < sep_len + base {
            break;
        }
        bonus -= sep_len + base;
        let mut target = base;
        if !seg.authored && len > base {
            let grow = (len - base).min(bonus);
            target += grow;
            bonus -= grow;
        }
        let rendered = truncate_words(&seg.text, target);
        bonus += target - display_width(&rendered);
        out.push(rendered);
    }
    out
}

fn left_pad(s: &str, target: usize) -> String {
    let len = s.chars().count();
    if len >= target {
        s.to_string()
    } else {
        let mut out = " ".repeat(target - len);
        out.push_str(s);
        out
    }
}

fn format_ago(secs: Option<u64>) -> String {
    match secs {
        None => "—".to_string(),
        Some(s) if s < 60 => format!("{s}s ago"),
        Some(s) if s < 3600 => format!("{}m ago", s / 60),
        Some(s) => format!("{}h ago", s / 3600),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::forge::ReviewDecision;
    use crate::ui::dashboard::status::Status;

    fn base() -> RowInputs {
        RowInputs {
            agent: AgentKind::Claude,
            peers: Vec::new(),
            status: Status::Question,
            branch: "bakedbean/repo-overview".into(),
            pr_number: None,
            procs: 2,
            diff: Some(DiffStats {
                added: 12,
                removed: 3,
            }),
            column: Some(RowColumn {
                token: "asking".to_string(),
                reported: false,
                body: ColumnBody::Fallback {
                    text: "I have enough to give you a grounded tour.".into(),
                    emphasis: ColumnEmphasis::Dim,
                },
            }),
            ago_secs: Some(29),
            last_active_ms: None,
            selected: false,
            yolo: false,
            badge: None,
            undelivered_mail: false,
            sync: None,
            shared: false,
            shared_active: false,
            has_multi_pane_layout: false,
            tags: Vec::new(),
            lifecycle: None,
            review: None,
            unresolved: None,
            comments: None,
            nerd_fonts: false,
            name_color: None,
            workspace_id: crate::data::store::WorkspaceId(0),
        }
    }

    fn line_text(line: &Line<'_>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn with_tags(tags: &[&str]) -> RowInputs {
        let mut i = base();
        i.tags = tags.iter().map(|t| std::sync::Arc::from(*t)).collect();
        i
    }

    fn wide() -> ColumnWidths {
        ColumnWidths {
            branch: 40,
            ..ColumnWidths::default()
        }
    }

    #[test]
    fn tags_render_dim_after_the_branch() {
        let theme = Theme::wsx();
        let line = render(&with_tags(&["parked"]), wide(), 0, &theme, 160);
        let text = line_text(&line);
        let b = text.find("bakedbean/repo-overview").unwrap();
        let t = text.find("#parked").expect("tag drawn");
        assert!(t > b, "{text:?}");
        let span = line
            .spans
            .iter()
            .find(|s| s.content.contains("#parked"))
            .unwrap();
        assert_eq!(span.style.fg, theme.row_dim_style().fg);
    }

    #[test]
    fn tags_never_squeeze_the_branch_name() {
        let theme = Theme::wsx();
        let widths = ColumnWidths {
            branch: 26,
            ..ColumnWidths::default()
        };
        let text = line_text(&render(
            &with_tags(&["parked", "spike"]),
            widths,
            0,
            &theme,
            160,
        ));
        assert!(text.contains("bakedbean/repo-overview"), "{text:?}");
        assert!(!text.contains("#parked"), "no room for tags: {text:?}");
    }

    #[test]
    fn tagged_row_keeps_column_alignment() {
        let theme = Theme::wsx();
        let w = wide();
        let plain = line_text(&render(&base(), w, 0, &theme, 160));
        let tagged = line_text(&render(&with_tags(&["a", "b"]), w, 0, &theme, 160));
        assert!(tagged.contains("#a #b"), "{tagged:?}");
        assert_eq!(display_width(&plain), display_width(&tagged));
        let procs = |t: &str| t.find("2").unwrap();
        assert_eq!(procs(&plain), procs(&tagged), "procs column must not shift");
    }

    #[test]
    fn unselected_row_uses_thin_gutter_glyph() {
        let theme = Theme::wsx();
        let line = render(&base(), ColumnWidths::default(), 0, &theme, 120);
        let gutter = line.spans.get(1).expect("status gutter span present");
        assert_eq!(gutter.content.as_ref(), "▎");
    }

    #[test]
    fn selected_row_uses_thicker_gutter_glyph() {
        // The selection highlight is otherwise just a bg tint, which can
        // be subtle on dark terminals. A wider gutter glyph gives the
        // selected row a high-contrast leading edge independent of bg.
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.selected = true;
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let gutter = line.spans.get(1).expect("status gutter span present");
        assert_eq!(gutter.content.as_ref(), "▍");
        assert_eq!(
            gutter.style.fg,
            Some(theme.status_style(inputs.status).fg.unwrap()),
            "gutter keeps the status color even when selected"
        );
    }

    #[test]
    fn only_a_badge_with_a_log_behind_it_offers_one() {
        for b in [
            LifecycleBadge::Provisioning,
            LifecycleBadge::Archiving,
            LifecycleBadge::SetupFailed,
            LifecycleBadge::SetupCancelled,
        ] {
            assert!(b.offers_setup_log(), "{b:?} has a log to show");
        }
        assert!(
            !LifecycleBadge::NoWorktree.offers_setup_log(),
            "a worktree that was never created never ran setup"
        );
    }

    #[test]
    fn shared_badge_prefixes_branch_in_both_font_modes() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.shared = true;
        // Plain Unicode: hollow diamond, then the ⎇ branch glyph.
        let text = line_text(&render(&inputs, ColumnWidths::default(), 0, &theme, 120));
        assert!(
            text.contains("◇ ⎇ bakedbean/repo-overview"),
            "shared badge must sit immediately left of the branch glyph: {text:?}"
        );
        // Nerd fonts, dead session: the network-close icon
        // (nf-md-close_network), then the branch glyph.
        inputs.nerd_fonts = true;
        let text = line_text(&render(&inputs, ColumnWidths::default(), 0, &theme, 120));
        assert!(
            text.contains("\u{f015b} \u{e0a0} bakedbean/repo-overview"),
            "nerd-font dead shared badge must be the network-close icon: {text:?}"
        );
        // Nerd fonts, live session: the network-check icon
        // (nf-md-check_network) instead.
        inputs.shared_active = true;
        let text = line_text(&render(&inputs, ColumnWidths::default(), 0, &theme, 120));
        assert!(
            text.contains("\u{f0c53} \u{e0a0} bakedbean/repo-overview"),
            "nerd-font live shared badge must be the network-check icon: {text:?}"
        );
    }

    #[test]
    fn shared_badge_is_green_when_active_and_red_when_dead() {
        let theme = Theme::wsx();
        // Both font modes must color liveness identically. Nerd fonts also
        // switch the glyph with liveness (network-close when dead,
        // network-check when live); plain Unicode keeps ◇ for both.
        for (nerd_fonts, dead_badge, live_badge) in
            [(false, "◇ ", "◇ "), (true, "\u{f015b} ", "\u{f0c53} ")]
        {
            let badge_style = |inputs: &RowInputs, badge_text: &str| {
                let line = render(inputs, ColumnWidths::default(), 0, &theme, 120);
                line.spans
                    .iter()
                    .find(|s| s.content.as_ref() == badge_text)
                    .unwrap_or_else(|| {
                        panic!("badge span {badge_text:?} present (nerd_fonts={nerd_fonts})")
                    })
                    .style
            };
            let mut inputs = base();
            inputs.shared = true;
            inputs.nerd_fonts = nerd_fonts;
            // Shared but no live tmux session backs it — a "semi-failed" state
            // (the session exited or was never started, so a remote peer can't
            // attach): the error red, not idle gray.
            assert_eq!(
                badge_style(&inputs, dead_badge).fg,
                theme.err_style().fg,
                "dead shared badge must be red (nerd_fonts={nerd_fonts})"
            );
            // Live session (attached client or detached-alive): the complete
            // green — "the agent is alive in tmux right now".
            inputs.shared_active = true;
            assert_eq!(
                badge_style(&inputs, live_badge).fg,
                theme.status_style(Status::Complete).fg,
                "active badge must use the complete green (nerd_fonts={nerd_fonts})"
            );
        }
    }

    #[test]
    fn unshared_row_has_no_shared_badge_and_widths_stay_aligned() {
        let theme = Theme::wsx();
        // Compare CHAR positions, not byte offsets — ◇/⎇ are multibyte, so
        // `str::find` would report a shift even when columns are aligned.
        let procs_col = |s: &str| s.chars().position(|c| c == '●');
        // The badge consumes 2 cells of the branch column, so a shared row
        // must occupy the same display width as an unshared one and the
        // downstream columns (procs/diff/age) must start at the same offset.
        // Checked per font mode and, under nerd fonts, per liveness state,
        // since each combination renders a different badge glyph (◇ vs
        // network-close vs network-check).
        for nerd_fonts in [false, true] {
            let mut inputs = base();
            inputs.nerd_fonts = nerd_fonts;
            let unshared = line_text(&render(&inputs, ColumnWidths::default(), 0, &theme, 120));
            assert!(
                !unshared.contains('◇')
                    && !unshared.contains('\u{f0c53}')
                    && !unshared.contains('\u{f015b}'),
                "no badge on direct workspaces (nerd_fonts={nerd_fonts}): {unshared:?}"
            );
            for shared_active in [false, true] {
                let mut inputs = inputs.clone();
                inputs.shared = true;
                inputs.shared_active = shared_active;
                let shared = line_text(&render(&inputs, ColumnWidths::default(), 0, &theme, 120));
                assert_eq!(
                    procs_col(&unshared),
                    procs_col(&shared),
                    "procs column must not shift when the shared badge renders \
                     (nerd_fonts={nerd_fonts}, shared_active={shared_active}):\n  \
                     {unshared:?}\n  {shared:?}"
                );
            }
        }
    }

    #[test]
    fn renders_design_columns_in_order() {
        let theme = Theme::wsx();
        let line = render(&base(), ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(text.starts_with("▎"), "agent bar first: {text:?}");
        assert!(text.contains("? "), "static glyph for non-live status");
        assert!(
            text.contains("⎇ bakedbean/repo-overview"),
            "branch with glyph"
        );
        assert!(text.contains("● 2p"), "procs cell");
        assert!(text.contains("+12 −3"), "diff cell");
        assert!(
            text.contains("└ asking · I have enough"),
            "message prefix with token: {text:?}"
        );
        assert!(text.trim_end().ends_with("29s ago"), "ago at end: {text:?}");
    }

    #[test]
    fn live_status_uses_spinner_frame() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.status = Status::Thinking;
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(text.contains("⠋"), "spinner frame at tick 0: {text:?}");
        // One tick per frame since the render tick moved to `app::TICK`.
        let line2 = render(&inputs, ColumnWidths::default(), 1, &theme, 120);
        let text2 = line_text(&line2);
        assert!(text2.contains("⠙"), "spinner advances by tick 1: {text2:?}");
    }

    #[test]
    fn live_spinner_takes_the_agent_color_not_the_status_color() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.agent = AgentKind::Pi; // purple — distinct from the thinking tone
        for status in [Status::Thinking, Status::Waiting] {
            inputs.status = status;
            let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
            let span = line
                .spans
                .iter()
                .find(|s| s.content.contains('⠋'))
                .unwrap_or_else(|| panic!("spinner span present for {status:?}"));
            assert_eq!(
                span.style.fg,
                theme.agent_style(AgentKind::Pi).fg,
                "{status:?} spinner wears the agent color"
            );
            assert_ne!(
                span.style.fg,
                theme.status_style(status).fg,
                "{status:?} spinner no longer wears the status color"
            );
            // The gutter bar next to it still carries the status tone, so
            // the row keeps its two-tone edge: agent on the spinner, status
            // on the bar.
            assert_eq!(line.spans[1].style.fg, theme.status_style(status).fg);
        }
    }

    #[test]
    fn live_spinner_keeps_the_agent_color_when_selected() {
        // Selection tints the row background only (`selected_bg_style`), so
        // the spinner's identity color must survive the highlight the same
        // way the agent bar does.
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.agent = AgentKind::Hermes;
        inputs.status = Status::Thinking;
        inputs.selected = true;
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let span = line
            .spans
            .iter()
            .find(|s| s.content.contains('⠋'))
            .expect("spinner span present");
        assert_eq!(span.style.fg, theme.agent_style(AgentKind::Hermes).fg);
    }

    #[test]
    fn live_spinner_follows_the_primary_agent_not_a_peer() {
        // The status spinner tracks the primary; inactive peers retain
        // their own identity bars in the strip.
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.agent = AgentKind::Codex;
        inputs.peers = vec![quiet_peer(AgentKind::Pi), quiet_peer(AgentKind::Omp)];
        inputs.status = Status::Waiting;
        let line = render(
            &inputs,
            ColumnWidths::default().with_agent(3),
            0,
            &theme,
            120,
        );
        let span = line
            .spans
            .iter()
            .find(|s| s.content.contains('⠋'))
            .expect("spinner span present");
        assert_eq!(span.style.fg, theme.agent_style(AgentKind::Codex).fg);
        for peer in [AgentKind::Pi, AgentKind::Omp] {
            assert_ne!(span.style.fg, theme.agent_style(peer).fg, "{peer:?}");
        }
    }

    #[test]
    fn static_status_glyph_keeps_the_status_color() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.agent = AgentKind::Pi;
        inputs.status = Status::Question;
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let glyph = Status::Question.glyph();
        let span = line
            .spans
            .iter()
            .find(|s| s.content.contains(glyph))
            .expect("question glyph span present");
        assert_eq!(span.style.fg, theme.status_style(Status::Question).fg);
    }

    #[test]
    fn missing_message_renders_em_dash() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.column = None;
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(text.contains("—"), "em-dash for missing message: {text:?}");
    }

    #[test]
    fn column_body_emphasis_maps_to_style() {
        let theme = Theme::wsx();
        // Helper that finds the fallback-body span by its (unique) text
        // content — the body now trails the token span, prefixed by
        // `SEG_SEP`, so it is no longer at a fixed span index.
        let find_body = |line: &Line<'_>, needle: &str| -> Style {
            line.spans
                .iter()
                .find(|s| s.content.contains(needle))
                .unwrap_or_else(|| panic!("body span containing {needle:?} present"))
                .style
        };

        // Warn emphasis → warn color.
        let mut inputs = base();
        inputs.status = Status::Stalled;
        inputs.column = Some(RowColumn {
            token: "stalled".to_string(),
            reported: false,
            body: ColumnBody::Fallback {
                text: "4m quiet".into(),
                emphasis: ColumnEmphasis::Warn,
            },
        });
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        assert_eq!(find_body(&line, "4m quiet").fg, theme.warn_style().fg);

        // Status emphasis → the row's status color.
        inputs.status = Status::Question;
        inputs.column = Some(RowColumn {
            token: "asking".to_string(),
            reported: false,
            body: ColumnBody::Fallback {
                text: "AskUserQuestion".into(),
                emphasis: ColumnEmphasis::Status,
            },
        });
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        assert_eq!(
            find_body(&line, "AskUserQuestion").fg,
            theme.status_style(Status::Question).fg
        );

        // Dim emphasis → dim color.
        inputs.status = Status::Idle;
        inputs.column = Some(RowColumn {
            token: "idle".to_string(),
            reported: false,
            body: ColumnBody::Fallback {
                text: "backfill the migration".into(),
                emphasis: ColumnEmphasis::Dim,
            },
        });
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        assert_eq!(
            find_body(&line, "backfill the migration").fg,
            theme.row_dim_style().fg
        );
    }

    fn au(s: &str) -> RecapSegment {
        RecapSegment {
            text: s.to_string(),
            authored: true,
            full: None,
        }
    }

    fn fb(s: &str) -> RecapSegment {
        RecapSegment {
            text: s.to_string(),
            authored: false,
            full: None,
        }
    }

    fn auf(short: &str, full: &str) -> RecapSegment {
        RecapSegment {
            full: Some(full.to_string()),
            ..au(short)
        }
    }

    #[test]
    fn full_forms_replace_short_ones_when_they_fit_whole() {
        let segs = [
            auf("Audit V2", "Audit all V2 invoices"),
            auf("3/12", "3 of 12 checked"),
            auf("tests", "write regression tests"),
        ];
        let all_full = " · Audit all V2 invoices · 3 of 12 checked · write regression tests";
        assert_eq!(fit_segments(&segs, 80), all_full);
        assert_eq!(fit_segments(&segs, all_full.chars().count()), all_full);
        // One cell short: next falls back to its short form, earlier stay full.
        assert_eq!(
            fit_segments(&segs, all_full.chars().count() - 1),
            " · Audit all V2 invoices · 3 of 12 checked · tests"
        );
        // Narrow: all short, exactly as before the upgrade existed.
        assert_eq!(fit_segments(&segs, 26), " · Audit V2 · 3/12 · tests");
    }

    #[test]
    fn full_form_never_truncates_or_crowds_out_later_segments() {
        // Full goal would fit alone but would drop state + next: stay short.
        let segs = [
            auf("Audit V2", "Audit all V2 invoices for drift"),
            au("3/12"),
            au("tests"),
        ];
        assert_eq!(fit_segments(&segs, 34), " · Audit V2 · 3/12 · tests");
        // A goal-only row never shows a clipped full form, just the short one.
        assert_eq!(
            fit_segments(&[auf("Audit V2", "Audit all V2 invoices for drift")], 20),
            " · Audit V2"
        );
        // A later segment can upgrade even when an earlier one cannot.
        let segs = [
            auf("Audit V2", "Audit every single V2 invoice issued today"),
            auf("3/12", "3 of 12 done"),
        ];
        assert_eq!(fit_segments(&segs, 30), " · Audit V2 · 3 of 12 done");
    }

    #[test]
    fn full_form_upgrade_budgets_wide_text_in_cells() {
        let segs = [auf("目標", "日本語の目標")];
        assert_eq!(fit_segments(&segs, 15), " · 日本語の目標");
        assert_eq!(fit_segments(&segs, 14), " · 目標");
        assert_eq!(fit_segments(&segs, 4), "");
    }

    #[test]
    fn full_form_upgrade_keeps_a_clipped_fallback_goal() {
        // Upgrading state may shrink the fallback goal's expansion, but never
        // below its floor or out of the row.
        let goal = "Audit every V2 invoice issued today for amount drift";
        let segs = [fb(goal), auf("3/12", "3 of 12 done")];
        let out = fit_segments(&segs, 58);
        assert!(out.ends_with(" · 3 of 12 done"), "{out}");
        assert!(out.starts_with(" · Audit every V2 invoice"), "{out}");
        assert!(display_width(&out) <= 58);
    }

    #[test]
    fn fit_segments_drops_then_truncates() {
        let segs = vec![au("goal seg"), au("state"), au("next")];
        // everything fits: " · goal seg · state · next" = 26 chars
        assert_eq!(fit_segments(&segs, 26), " · goal seg · state · next");
        // next no longer fits whole → dropped
        assert_eq!(fit_segments(&segs, 25), " · goal seg · state");
        // state no longer fits whole → dropped
        assert_eq!(fit_segments(&segs, 18), " · goal seg");
        // goal itself doesn't fit → word-boundary truncation, ellipsis attached
        assert_eq!(fit_segments(&segs, 9), " · goal…");
        // no room for anything meaningful
        assert_eq!(fit_segments(&segs, 4), "");
    }

    #[test]
    fn fallback_segment_expands_into_free_width() {
        // 38-char fallback field: past the 32-char floor, but a wide column
        // has room — it renders whole instead of clipping at the floor.
        let text = "Audit V2 invoices for amount drift bug";
        let segs = vec![fb(text)];
        assert_eq!(fit_segments(&segs, 60), format!(" · {text}"));
        // At exactly floor room (3 + 32) it still clips at a word boundary.
        assert_eq!(fit_segments(&segs, 35), " · Audit V2 invoices for amount…");
    }

    #[test]
    fn word_boundary_shortfall_flows_to_later_segments() {
        // The goal's word-boundary truncation renders short of its allocated
        // 32 (here 10 chars short); that gap must not strand as blank space —
        // the next clipped fallback segment expands into it.
        let goal = "aaaa bbbb cccccccccccccccccccccccc"; // 34 chars, awkward boundary
        let state = "one two three four five six seven eight nine"; // 44 chars
        let out = fit_segments(&[fb(goal), fb(state)], 70);
        // Pass 1: both at floor 32 (3+32+3+32 = 70, leftover 0). Goal renders
        // "aaaa bbbb…" (10) → 22 chars of bonus; state grows 32 → 44 → whole.
        assert_eq!(out, format!(" · aaaa bbbb… · {state}"));
    }

    #[test]
    fn word_boundary_shortfall_readmits_dropped_segment() {
        // The goal alone consumes the whole allocation, dropping state in
        // pass 1 — but its actual render is 10 chars short of target, which
        // is room enough to admit the small authored state after all.
        let goal = "aaaa bbbb cccccccccccc"; // 22 chars
        let out = fit_segments(&[au(goal), au("st")], 23);
        assert_eq!(out, " · aaaa bbbb… · st");
    }

    #[test]
    fn later_segments_keep_their_floor_before_goal_expands() {
        // A long fallback goal must not starve the authored state segment:
        // state is included at its full width first, then the goal expands
        // into whatever is left (here 5 chars past its 32-char floor).
        let goal = "one two three four five six seven eight nine ten eleven twelve";
        let segs = vec![fb(goal), au("3/12 done")];
        assert_eq!(
            fit_segments(&segs, 52),
            " · one two three four five six seven… · 3/12 done"
        );
    }

    #[test]
    fn fit_segments_budgets_wide_text_in_cells() {
        // 6 chars but 12 cells: it must be cut to the 9 cells left after
        // the separator, not rendered whole because 6 chars fit.
        assert_eq!(fit_segments(&[au("日本語の目標")], 12), " · 日本語の…");
        // A control char renders as the space it's counted as.
        assert_eq!(fit_segments(&[au("fix\tbug")], 20), " · fix bug");
    }

    #[test]
    fn wide_branch_and_recap_keep_the_row_to_its_cells() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.branch = "機能/日本語のブランチ名".into();
        inputs.column = Some(RowColumn {
            token: "作業中".to_string(),
            reported: false,
            body: ColumnBody::Recap {
                segments: vec![au("日本語の目標"), fb(&"長い説明文 ".repeat(20))],
            },
        });
        for total in [100, 160] {
            let text = line_text(&render(&inputs, ColumnWidths::default(), 0, &theme, total));
            assert_eq!(display_width(&text), total, "{text:?}");
            assert!(text.trim_end().ends_with("29s ago"), "{text:?}");
        }
    }

    #[test]
    fn reported_token_gets_pointer_prefix() {
        let mut inputs = base();
        inputs.column = Some(RowColumn {
            token: "working".to_string(),
            reported: true,
            body: ColumnBody::Empty,
        });
        let theme = Theme::wsx();
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 160);
        let text = line_text(&line);
        assert!(text.contains("▸ working"), "got: {text}");
        assert!(
            !text.contains("└ "),
            "reported row must not use └ : {text:?}"
        );
    }

    #[test]
    fn recap_segments_render_after_token() {
        let mut inputs = base();
        inputs.column = Some(RowColumn {
            token: "working".to_string(),
            reported: false,
            body: ColumnBody::Recap {
                segments: vec![au("Audit V2 #2835"), au("3/12 done")],
            },
        });
        let theme = Theme::wsx();
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 160);
        let text = line_text(&line);
        assert!(
            text.contains("working · Audit V2 #2835 · 3/12 done"),
            "got: {text}"
        );
    }

    /// Recap bodies render in the plain theme grey, never faded: the DIM
    /// modifier blends the fg toward the background and left the text
    /// unreadable in terminals that honor SGR 2.
    #[test]
    fn recap_body_renders_plain_dim_never_faded() {
        let mut inputs = base();
        inputs.column = Some(RowColumn {
            token: "idle".to_string(),
            reported: false,
            body: ColumnBody::Recap {
                segments: vec![au("Audit V2 #2835")],
            },
        });
        let theme = Theme::wsx();
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 160);
        let seg_span = line
            .spans
            .iter()
            .find(|s| s.content.contains("Audit V2"))
            .expect("segment span present");
        assert_eq!(seg_span.style.fg, theme.row_dim_style().fg);
        assert!(!seg_span.style.add_modifier.contains(Modifier::DIM));
    }

    #[test]
    fn zero_procs_renders_faint_dot() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.procs = 0;
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(text.contains("  ·"), "faint dot for zero procs: {text:?}");
    }

    #[test]
    fn diff_cell_colors_additions_green_and_deletions_red() {
        let theme = Theme::wsx();
        let line = render(&base(), ColumnWidths::default(), 0, &theme, 120);
        let added_span = line
            .spans
            .iter()
            .find(|s| s.content.as_ref() == "+12")
            .expect("added span present");
        let removed_span = line
            .spans
            .iter()
            .find(|s| s.content.as_ref() == "−3")
            .expect("removed span present");
        assert_eq!(added_span.style.fg, Some(theme.ok));
        assert_eq!(removed_span.style.fg, Some(theme.err));
    }

    #[test]
    fn no_diff_leaves_column_blank() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.diff = None;
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(!text.contains("+0 −0"), "no diff cell when None: {text:?}");
    }

    #[test]
    fn setup_failed_appends_badge() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.badge = Some(LifecycleBadge::SetupFailed);
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(text.contains("⚙!"), "setup badge present: {text:?}");
    }

    #[test]
    fn undelivered_mail_appends_badge() {
        // A peer message wsx gave up injecting stays queued rather than being
        // silently dropped, so the row has to say so — otherwise the only
        // trace is a WARN in the log file.
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.undelivered_mail = true;
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(text.contains("✉!"), "mail badge present: {text:?}");
    }

    #[test]
    fn undelivered_mail_and_setup_failed_badges_both_render() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.undelivered_mail = true;
        inputs.badge = Some(LifecycleBadge::SetupFailed);
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(text.contains("⚙!"), "setup badge present: {text:?}");
        assert!(text.contains("✉!"), "mail badge present: {text:?}");
    }

    #[test]
    fn nerd_fonts_swaps_branch_glyph() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.nerd_fonts = true;
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(
            text.contains("\u{e0a0}"),
            "nerd font branch glyph: {text:?}"
        );
    }

    #[test]
    fn merged_lifecycle_uses_merge_glyph_with_nerd_fonts() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.nerd_fonts = true;
        inputs.lifecycle = Some(BranchLifecycle::PrMerged);
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(text.contains("\u{f419}"), "git-merge glyph: {text:?}");
        assert!(
            !text.contains("\u{e0a0}"),
            "default branch glyph absent: {text:?}"
        );
    }

    #[test]
    fn closed_lifecycle_uses_closed_pr_glyph_with_nerd_fonts() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.nerd_fonts = true;
        inputs.lifecycle = Some(BranchLifecycle::PrClosed);
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(
            text.contains("\u{f4dc}"),
            "git-pull-request-closed glyph: {text:?}"
        );
    }

    #[test]
    fn unicode_mode_keeps_generic_glyph_for_merged() {
        // No good Unicode equivalent to a git-merge icon — the PR chip
        // column carries the lifecycle signal in plain-Unicode mode.
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.nerd_fonts = false;
        inputs.lifecycle = Some(BranchLifecycle::PrMerged);
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(text.contains("⎇ "), "generic glyph retained: {text:?}");
    }

    #[test]
    fn open_lifecycle_uses_pr_glyph_with_nerd_fonts() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.nerd_fonts = true;
        inputs.lifecycle = Some(BranchLifecycle::PrOpen);
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(
            text.contains("\u{f407}"),
            "git-pull-request glyph: {text:?}"
        );
    }

    #[test]
    fn draft_lifecycle_uses_draft_pr_glyph_with_nerd_fonts() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.nerd_fonts = true;
        inputs.lifecycle = Some(BranchLifecycle::PrDraft);
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(
            text.contains("\u{f4dd}"),
            "git-pull-request-draft glyph: {text:?}"
        );
    }

    #[test]
    fn conflicted_lifecycle_reuses_open_pr_glyph() {
        // No dedicated octicon for a conflicted PR; the yellow warn color
        // already differentiates it from a clean open PR.
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.nerd_fonts = true;
        inputs.lifecycle = Some(BranchLifecycle::PrConflicted);
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(text.contains("\u{f407}"), "open PR glyph reused: {text:?}");
    }

    #[test]
    fn no_pr_lifecycle_keeps_default_branch_glyph() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.nerd_fonts = true;
        inputs.lifecycle = Some(BranchLifecycle::NoPr);
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(
            text.contains("\u{e0a0}"),
            "default glyph for no PR: {text:?}"
        );
    }

    /// Style of the span carrying the branch glyph. The glyph is unique among
    /// a row's spans, so matching on it is enough to isolate the cell.
    fn branch_glyph_style(inputs: &RowInputs, theme: &Theme) -> Style {
        let line = render(inputs, ColumnWidths::default(), 0, theme, 120);
        let glyph = crate::ui::theme::branch_glyph(inputs.lifecycle, inputs.nerd_fonts);
        line.spans
            .iter()
            .find(|s| s.content.as_ref().starts_with(glyph))
            .expect("branch glyph span present")
            .style
    }

    #[test]
    fn branch_glyph_takes_the_lifecycle_color_and_the_name_does_not() {
        let theme = Theme::wsx();
        for lc in [
            BranchLifecycle::PrOpen,
            BranchLifecycle::PrConflicted,
            BranchLifecycle::PrMerged,
            BranchLifecycle::PrClosed,
        ] {
            let mut inputs = base();
            inputs.lifecycle = Some(lc);
            assert_eq!(
                branch_glyph_style(&inputs, &theme).fg,
                theme.lifecycle_style(Some(lc)).unwrap().fg,
                "glyph carries the {lc:?} color"
            );
            let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
            let name = line
                .spans
                .iter()
                .find(|s| s.content.as_ref().contains("bakedbean/repo-overview"))
                .expect("branch name span present");
            assert_eq!(name.style.fg, None, "the name keeps its default color");
            assert!(name.style.add_modifier.contains(Modifier::BOLD));
        }
    }

    #[test]
    fn branch_glyph_dims_when_the_branch_has_no_pr_status() {
        // No PR, a draft PR, and a not-yet-fetched lifecycle all share the
        // "nothing to report" color — the same fallback the chip column uses.
        let theme = Theme::wsx();
        for lc in [
            None,
            Some(BranchLifecycle::NoPr),
            Some(BranchLifecycle::PrDraft),
        ] {
            let mut inputs = base();
            inputs.lifecycle = lc;
            assert_eq!(
                branch_glyph_style(&inputs, &theme).fg,
                Some(theme.row_dim),
                "glyph dims for {lc:?}"
            );
        }
    }

    #[test]
    fn yolo_warn_colors_the_branch_name_but_not_the_lifecycle_glyph() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.yolo = true;
        inputs.lifecycle = Some(BranchLifecycle::PrOpen);
        assert_eq!(
            branch_glyph_style(&inputs, &theme).fg,
            theme.ok_style().fg,
            "YOLO recolors the name, not the status glyph"
        );
    }

    #[test]
    fn splitting_the_glyph_span_leaves_column_widths_untouched() {
        // The glyph and the name are truncated as one string and only then
        // split into two spans, so even a column too narrow for both keeps
        // the row's total width — and never panics on a mid-glyph split.
        let theme = Theme::wsx();
        for branch_width in [MIN_BRANCH_WIDTH, 12, DEFAULT_BRANCH_WIDTH] {
            let mut inputs = base();
            inputs.lifecycle = Some(BranchLifecycle::PrOpen);
            inputs.shared = true;
            inputs.has_multi_pane_layout = true;
            inputs.badge = Some(LifecycleBadge::SetupFailed);
            let widths = ColumnWidths::clamped(branch_width, DEFAULT_PR_WIDTH);
            let line = render(&inputs, widths, 0, &theme, 120);
            assert_eq!(
                line_text(&line).chars().count(),
                120,
                "row fills the terminal width at branch_width={branch_width}"
            );
        }
    }

    #[test]
    fn pr_chip_shows_number_and_label_in_lifecycle_color() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.lifecycle = Some(BranchLifecycle::PrOpen);
        inputs.pr_number = Some(262);
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(text.contains("⏺ #262 open"), "chip present: {text:?}");
        let chip = line
            .spans
            .iter()
            .find(|s| s.content.as_ref().starts_with("⏺ #262 open"))
            .expect("chip span present");
        assert_eq!(
            chip.style.fg,
            theme
                .lifecycle_style(Some(BranchLifecycle::PrOpen))
                .unwrap()
                .fg,
            "chip uses the lifecycle color"
        );
    }

    #[test]
    fn pr_chip_without_number_shows_label_only() {
        // The lifecycle can arrive before the PR number has been fetched
        // (or persisted from an older cache row without one) — mirror the
        // detail bar and show just `⏺ open`.
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.lifecycle = Some(BranchLifecycle::PrMerged);
        inputs.pr_number = None;
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(text.contains("⏺ merged"), "label-only chip: {text:?}");
        assert!(!text.contains('#'), "no number rendered: {text:?}");
    }

    #[test]
    fn no_pr_leaves_chip_column_blank_and_columns_aligned() {
        let theme = Theme::wsx();
        let procs_col = |s: &str| s.chars().position(|c| c == '●');
        // NoPr and not-yet-fetched (None) both render an empty chip cell.
        for lifecycle in [None, Some(BranchLifecycle::NoPr)] {
            let mut inputs = base();
            inputs.lifecycle = lifecycle;
            inputs.pr_number = None;
            let blank = line_text(&render(&inputs, ColumnWidths::default(), 0, &theme, 120));
            assert!(
                !blank.contains("open") && !blank.contains('⏺') && !blank.contains('#'),
                "no chip content without a PR ({lifecycle:?}): {blank:?}"
            );
            // The empty cell still consumes the column width, so procs
            // stay aligned with a row that has a chip.
            let mut with_chip = base();
            with_chip.lifecycle = Some(BranchLifecycle::PrOpen);
            with_chip.pr_number = Some(7);
            let chipped = line_text(&render(&with_chip, ColumnWidths::default(), 0, &theme, 120));
            assert_eq!(
                procs_col(&blank),
                procs_col(&chipped),
                "procs column must not shift with chip presence:\n  {blank:?}\n  {chipped:?}"
            );
        }
    }

    #[test]
    fn the_pr_cell_holds_its_width_across_every_input_combination() {
        // The overflow rule and its padding arithmetic were derived by hand,
        // so pin the whole input space rather than the few cases that
        // motivated it: every legal column width, every lifecycle, every
        // verdict (and none), and PR numbers from 1 to 7 digits.
        let theme = Theme::wsx();
        let lifecycles = [
            BranchLifecycle::PrOpen,
            BranchLifecycle::PrDraft,
            BranchLifecycle::PrConflicted,
            BranchLifecycle::PrMerged,
            BranchLifecycle::PrClosed,
            BranchLifecycle::NoPr,
        ];
        let verdicts = [
            None,
            Some(ReviewDecision::Approved),
            Some(ReviewDecision::ChangesRequested),
            Some(ReviewDecision::ReviewRequired),
        ];
        let numbers = [None, Some(1u32), Some(99), Some(1234), Some(9_999_999)];

        for pr_width in MIN_PR_WIDTH..=MAX_PR_WIDTH {
            let widths = ColumnWidths::clamped(DEFAULT_BRANCH_WIDTH, pr_width);
            // `clamped` is the only way widths reach the renderer, so this
            // also asserts the loop is exercising the real legal range.
            assert_eq!(
                widths.pr, pr_width,
                "width {pr_width} must survive clamping"
            );
            for lc in lifecycles {
                for review in verdicts {
                    for number in numbers {
                        let mut inputs = base();
                        inputs.lifecycle = Some(lc);
                        inputs.pr_number = number;
                        inputs.review = review;

                        // 1. The cell occupies exactly its column: find it by
                        //    slicing the row at the chip cell's known offset.
                        let line = render(&inputs, widths, 0, &theme, 200);
                        let text = line_text(&line);
                        let start =
                            widths.agent + GUTTER_WIDTH + ELBOW_WIDTH + GLYPH_WIDTH + widths.branch;
                        let cell: String = text.chars().skip(start).take(pr_width).collect();
                        assert_eq!(
                            cell.chars().count(),
                            pr_width,
                            "cell width for {lc:?}/{review:?}/{number:?} at {pr_width}"
                        );

                        // 2. The procs column always starts right after it —
                        //    proof the cell neither overflowed nor under-padded.
                        let after: String = text.chars().skip(start + pr_width).collect();
                        assert!(
                            after.starts_with("● ") || after.starts_with("  ·"),
                            "procs cell must follow the chip cell exactly \
                             ({lc:?}/{review:?}/{number:?} at {pr_width}): {after:?}"
                        );

                        // 3. The click target never spills past the column.
                        if let Some((x, w)) = pr_chip_hit_span(&inputs, widths) {
                            assert_eq!(x as usize, start, "hit span starts at the cell");
                            assert!(
                                (w as usize) <= pr_width,
                                "hit span {w} must fit {pr_width} \
                                 ({lc:?}/{review:?}/{number:?})"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_row_reserves_the_marks_columns_before_truncating() {
        // Independent of the composer's drop-the-word rule: `render` sizes
        // the lifecycle half to `pr_width - 2` and appends the mark after,
        // so a verdict the composer chose to show reaches the painted cell
        // at every legal width even when the head has to be clipped.
        let theme = Theme::wsx();
        for pr_width in MIN_PR_WIDTH..=MAX_PR_WIDTH {
            let widths = ColumnWidths::clamped(DEFAULT_BRANCH_WIDTH, pr_width);
            for lc in [BranchLifecycle::PrOpen, BranchLifecycle::PrConflicted] {
                for (review, glyph) in [
                    (ReviewDecision::Approved, '✓'),
                    (ReviewDecision::ChangesRequested, '✗'),
                    (ReviewDecision::ReviewRequired, '◌'),
                ] {
                    let mut inputs = base();
                    inputs.lifecycle = Some(lc);
                    inputs.pr_number = Some(9_999_999);
                    inputs.review = Some(review);
                    let text = line_text(&render(&inputs, widths, 0, &theme, 200));
                    assert!(
                        text.contains(glyph),
                        "{lc:?}/{review:?} lost its mark at width {pr_width}: {text:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn approval_mark_follows_the_chip_in_its_own_color() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.lifecycle = Some(BranchLifecycle::PrOpen);
        inputs.pr_number = Some(262);
        inputs.review = Some(ReviewDecision::Approved);
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(text.contains("⏺ #262 open ✓"), "marked chip: {text:?}");
        let mark = line
            .spans
            .iter()
            .find(|s| s.content.as_ref().starts_with('✓'))
            .expect("approval mark is its own span");
        assert_eq!(
            mark.style.fg,
            theme.review_style(ReviewDecision::Approved).fg,
            "the mark takes the verdict color, not the lifecycle color"
        );
    }

    #[test]
    fn each_verdict_paints_its_own_mark() {
        let theme = Theme::wsx();
        for (verdict, glyph) in [
            (ReviewDecision::Approved, '✓'),
            (ReviewDecision::ChangesRequested, '✗'),
            (ReviewDecision::ReviewRequired, '◌'),
        ] {
            let mut inputs = base();
            inputs.lifecycle = Some(BranchLifecycle::PrOpen);
            inputs.pr_number = Some(9);
            inputs.review = Some(verdict);
            let text = line_text(&render(&inputs, ColumnWidths::default(), 0, &theme, 120));
            assert!(
                text.contains(glyph),
                "{verdict:?} renders {glyph}: {text:?}"
            );
        }
    }

    #[test]
    fn a_repo_without_an_approval_gate_renders_exactly_as_before() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.lifecycle = Some(BranchLifecycle::PrOpen);
        inputs.pr_number = Some(262);
        inputs.review = None;
        let text = line_text(&render(&inputs, ColumnWidths::default(), 0, &theme, 120));
        assert!(text.contains("⏺ #262 open"), "chip present: {text:?}");
        for glyph in ['✓', '✗', '◌'] {
            assert!(!text.contains(glyph), "no mark without a verdict: {text:?}");
        }
    }

    #[test]
    fn the_approval_mark_does_not_shift_later_columns() {
        // The chip cell is fixed-width, so adding a mark must not push the
        // procs column right — a whole dashboard of rows would go ragged.
        let theme = Theme::wsx();
        let procs_col = |s: &str| s.chars().position(|c| c == '●');
        let mut plain = base();
        plain.lifecycle = Some(BranchLifecycle::PrOpen);
        plain.pr_number = Some(262);
        plain.procs = 2;
        let mut marked = plain.clone();
        marked.review = Some(ReviewDecision::Approved);
        let a = line_text(&render(&plain, ColumnWidths::default(), 0, &theme, 120));
        let b = line_text(&render(&marked, ColumnWidths::default(), 0, &theme, 120));
        assert_eq!(procs_col(&a), procs_col(&b), "\n  {a:?}\n  {b:?}");
    }

    #[test]
    fn a_tight_pr_column_keeps_the_mark_and_drops_the_word() {
        // Pinned as the exact painted cell, not just "contains the mark":
        // without the drop-the-word rule the head is instead mid-word
        // clipped to `⏺ #1234 confl… ✗`, which still contains the mark and
        // still fits the column. Only the full cell text tells them apart.
        let theme = Theme::wsx();
        let widths = ColumnWidths::default();
        let mut inputs = base();
        inputs.lifecycle = Some(BranchLifecycle::PrConflicted);
        inputs.pr_number = Some(1234);
        inputs.review = Some(ReviewDecision::ChangesRequested);
        let text = line_text(&render(&inputs, widths, 0, &theme, 120));
        let start = widths.agent + GUTTER_WIDTH + ELBOW_WIDTH + GLYPH_WIDTH + widths.branch;
        let cell: String = text.chars().skip(start).take(widths.pr).collect();
        assert_eq!(cell, "⏺ #1234 ✗       ", "terse marked chip, then padding");
        assert!(!cell.contains('…'), "the word yields whole, not clipped");
    }

    #[test]
    fn unresolved_count_renders_after_the_mark_in_its_color() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.lifecycle = Some(BranchLifecycle::PrOpen);
        inputs.pr_number = Some(262);
        inputs.review = Some(ReviewDecision::ChangesRequested);
        inputs.unresolved = Some(3);
        let widths = ColumnWidths::default();
        let line = render(&inputs, widths, 0, &theme, 120);
        let text = line_text(&line);
        assert!(text.contains("✗ 3"), "counted mark missing: {text:?}");
        // Mark and count travel as one span in the verdict's color.
        let mark_span = line
            .spans
            .iter()
            .find(|s| s.content.contains('✗'))
            .expect("mark span");
        assert_eq!(mark_span.content.as_ref(), "✗ 3");
        assert_eq!(
            mark_span.style.fg,
            theme.review_style(ReviewDecision::ChangesRequested).fg
        );
    }

    #[test]
    fn hit_span_covers_the_approval_mark() {
        // The mark is part of the chip, so clicking it must still open the
        // PR rather than land on dead space.
        let mut inputs = base();
        inputs.lifecycle = Some(BranchLifecycle::PrOpen);
        inputs.pr_number = Some(262);
        inputs.review = Some(ReviewDecision::Approved);
        let widths = ColumnWidths::default();
        let (_, w) = pr_chip_hit_span(&inputs, widths).expect("chip present");
        assert_eq!(w as usize, "⏺ #262 open ✓".chars().count());
    }

    #[test]
    fn pr_chip_hit_span_matches_rendered_chip_position() {
        // The clickable span must land exactly on the chip characters the
        // row paints, or clicks would open PRs from blank space (or miss
        // the chip entirely).
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.lifecycle = Some(BranchLifecycle::PrOpen);
        inputs.pr_number = Some(262);
        let widths = ColumnWidths::default();
        let (x, w) = pr_chip_hit_span(&inputs, widths).expect("chip present");
        let text = line_text(&render(&inputs, widths, 0, &theme, 120));
        let chip_start = text.chars().position(|c| c == '⏺').expect("chip rendered");
        assert_eq!(x as usize, chip_start, "span starts at the chip glyph");
        assert_eq!(w as usize, "⏺ #262 open".chars().count());
        // A resized branch column shifts the chip; the span must follow.
        let wide = ColumnWidths::clamped(40, 20);
        let (x_wide, _) = pr_chip_hit_span(&inputs, wide).expect("chip present");
        let text = line_text(&render(&inputs, wide, 0, &theme, 120));
        let chip_start = text.chars().position(|c| c == '⏺').expect("chip rendered");
        assert_eq!(x_wide as usize, chip_start);
    }

    #[test]
    fn pr_chip_hit_span_absent_when_chip_blank() {
        let widths = ColumnWidths::default();
        for lifecycle in [None, Some(BranchLifecycle::NoPr)] {
            let mut inputs = base();
            inputs.lifecycle = lifecycle;
            assert_eq!(
                pr_chip_hit_span(&inputs, widths),
                None,
                "blank chip cell must not be clickable ({lifecycle:?})"
            );
        }
    }

    #[test]
    fn pr_chip_hit_span_width_clamps_to_column() {
        // A long chip truncates to the PR column width; the click target
        // must not spill into the procs column.
        let mut inputs = base();
        inputs.lifecycle = Some(BranchLifecycle::PrConflicted);
        inputs.pr_number = Some(1234567);
        let widths = ColumnWidths::clamped(28, MIN_PR_WIDTH);
        let (_, w) = pr_chip_hit_span(&inputs, widths).expect("chip present");
        assert!(
            (w as usize) <= MIN_PR_WIDTH,
            "span width {w} must fit the {MIN_PR_WIDTH}-wide column"
        );
    }

    #[test]
    fn yolo_colors_branch_warn_and_bold() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.yolo = true;
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let branch_span = line
            .spans
            .iter()
            .find(|s| s.content.as_ref().contains("bakedbean/repo-overview"))
            .expect("branch span present");
        assert_eq!(branch_span.style.fg, Some(theme.warn));
        assert!(branch_span.style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn name_color_recolors_the_branch_name_and_keeps_it_bold() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.name_color = Some(crate::config::name_color::color(180));
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let branch_span = line
            .spans
            .iter()
            .find(|s| s.content.as_ref().contains("bakedbean/repo-overview"))
            .expect("branch span present");
        assert_eq!(branch_span.style.fg, Some(Color::Indexed(180)));
        assert!(branch_span.style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn name_color_wins_over_the_yolo_warn_tint() {
        // A custom color is an explicit user choice, so it overrides the
        // implicit YOLO tint on the same span.
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.yolo = true;
        inputs.name_color = Some(crate::config::name_color::color(196));
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let branch_span = line
            .spans
            .iter()
            .find(|s| s.content.as_ref().contains("bakedbean/repo-overview"))
            .expect("branch span present");
        assert_eq!(branch_span.style.fg, Some(Color::Indexed(196)));
    }

    #[test]
    fn name_color_leaves_the_lifecycle_glyph_alone() {
        // Same rule as YOLO: the leading branch glyph is owned by PR
        // lifecycle, not by the name's color.
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.name_color = Some(crate::config::name_color::color(196));
        inputs.lifecycle = Some(BranchLifecycle::PrOpen);
        assert_eq!(
            branch_glyph_style(&inputs, &theme).fg,
            theme.ok_style().fg,
            "a custom name color recolors the name, not the status glyph"
        );
    }

    #[test]
    fn column_widths_clamp_outside_range() {
        let tight = ColumnWidths::clamped(2, 2);
        assert_eq!(tight.branch, MIN_BRANCH_WIDTH);
        assert_eq!(tight.pr, MIN_PR_WIDTH);
        let huge = ColumnWidths::clamped(1000, 1000);
        assert_eq!(huge.branch, MAX_BRANCH_WIDTH);
        assert_eq!(huge.pr, MAX_PR_WIDTH);
        let mid = ColumnWidths::clamped(40, 20);
        assert_eq!(mid.branch, 40);
        assert_eq!(mid.pr, 20);
    }

    #[test]
    fn multi_pane_layout_appends_columns_glyph_when_nerd_fonts() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.nerd_fonts = true;
        inputs.has_multi_pane_layout = true;
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(
            text.contains("\u{f0db}"),
            "nf-fa-columns glyph present: {text:?}"
        );
    }

    #[test]
    fn multi_pane_layout_skipped_without_nerd_fonts() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.nerd_fonts = false;
        inputs.has_multi_pane_layout = true;
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(
            !text.contains("\u{f0db}"),
            "columns glyph should not render without nerd fonts: {text:?}"
        );
    }

    #[test]
    fn layout_and_setup_failed_badges_both_render() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.nerd_fonts = true;
        inputs.has_multi_pane_layout = true;
        inputs.badge = Some(LifecycleBadge::SetupFailed);
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(text.contains("⚙!"), "setup badge present: {text:?}");
        assert!(text.contains("\u{f0db}"), "layout badge present: {text:?}");
    }

    #[test]
    fn layout_badge_sits_at_start_of_branch_column_before_branch_glyph() {
        // Regression guard for the "badge clipped on narrow displays"
        // bug: the layout glyph used to sit at the far end of the name
        // column where it could be clipped by the following column. It
        // now lives at the start of the branch column, immediately
        // before the branch glyph, where it is never truncated.
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.nerd_fonts = true;
        inputs.has_multi_pane_layout = true;
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let text = line_text(&line);
        assert!(
            text.contains("\u{f0db} \u{e0a0}"),
            "columns glyph should sit immediately before branch glyph, \
             separated only by one space: {text:?}"
        );
    }

    #[test]
    fn branch_text_shrinks_to_accommodate_layout_badge() {
        // The badge takes cells from the branch column's text target,
        // so a long branch name shows fewer characters on rows that
        // have a saved layout. The total branch-column width is
        // unchanged, so downstream columns stay aligned.
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.nerd_fonts = true;
        inputs.branch = "bakedbean/a-fairly-long-branch-name-here".into();
        inputs.has_multi_pane_layout = true;
        let with_badge_text = line_text(&render(&inputs, ColumnWidths::default(), 0, &theme, 120));
        inputs.has_multi_pane_layout = false;
        let without_badge_text =
            line_text(&render(&inputs, ColumnWidths::default(), 0, &theme, 120));
        // Without the badge, more branch characters fit before the
        // truncation ellipsis — pick a substring that lands inside the
        // unbadged truncation window but outside the badged one.
        assert!(
            without_badge_text.contains("a-fairly-long-b"),
            "without badge, branch shows further into the name: {without_badge_text:?}"
        );
        assert!(
            !with_badge_text.contains("a-fairly-long-b"),
            "with badge, branch truncates earlier (badge took 3 cells): {with_badge_text:?}"
        );
    }

    #[test]
    fn wider_branch_pushes_other_columns_right() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.branch = "very-long-branch-name-that-takes-space".into();
        let narrow = render(&inputs, ColumnWidths::clamped(16, 16), 0, &theme, 160);
        let wide = render(&inputs, ColumnWidths::clamped(50, 16), 0, &theme, 160);
        // Both end with "29s ago" (right-aligned at total_width).
        let narrow_text = line_text(&narrow);
        let wide_text = line_text(&wide);
        assert!(narrow_text.trim_end().ends_with("29s ago"));
        assert!(wide_text.trim_end().ends_with("29s ago"));
        // The wider branch eats more space, so the message column is
        // narrower in the wide case → the message ends with `…`
        // earlier OR the diff cell content stays the same.
        // The simplest invariant: the branch substring fits more
        // characters in the wide case.
        assert!(
            wide_text.contains("very-long-branch-name-that-take"),
            "wide branch shows more of the name: {wide_text:?}"
        );
        assert!(
            !narrow_text.contains("very-long-branch-name-that-take"),
            "narrow branch truncates: {narrow_text:?}"
        );
    }

    #[test]
    fn agent_bar_is_leftmost_span_with_agent_color() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.agent = AgentKind::Pi;
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        let first = line.spans.first().expect("agent bar present");
        assert_eq!(first.content.as_ref(), "▎");
        assert_eq!(first.style.fg, theme.agent_style(AgentKind::Pi).fg);
    }

    #[test]
    fn agent_bar_precedes_status_gutter_as_two_tone_edge() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.agent = AgentKind::Codex; // blue
        inputs.status = Status::Complete; // green gutter — distinct from blue
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        assert_eq!(line.spans[0].content.as_ref(), "▎", "agent bar first");
        assert_eq!(line.spans[1].content.as_ref(), "▎", "status gutter second");
        assert_eq!(
            line.spans[0].style.fg,
            theme.agent_style(AgentKind::Codex).fg
        );
        assert_eq!(
            line.spans[1].style.fg,
            theme.status_style(Status::Complete).fg
        );
        assert_ne!(line.spans[0].style.fg, line.spans[1].style.fg);
    }

    #[test]
    fn agent_bar_keeps_color_when_selected() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.agent = AgentKind::Hermes;
        inputs.selected = true;
        let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
        assert_eq!(line.spans[0].content.as_ref(), "▎");
        assert_eq!(
            line.spans[0].style.fg,
            theme.agent_style(AgentKind::Hermes).fg
        );
        assert_eq!(
            line.spans[1].content.as_ref(),
            "▍",
            "status gutter still thickens on selection"
        );
    }

    #[test]
    fn ago_stays_right_aligned_after_agent_column() {
        let theme = Theme::wsx();
        let line = render(&base(), ColumnWidths::default(), 0, &theme, 120);
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(
            text.trim_end().ends_with("29s ago"),
            "age column stays right-aligned: {text:?}"
        );
    }

    fn quiet_peer(agent: AgentKind) -> PeerIndicator {
        PeerIndicator {
            agent,
            active: false,
        }
    }

    #[test]
    fn strip_overflow_keeps_hidden_peer_activity_visible() {
        let mut inputs = base();
        inputs.peers = vec![quiet_peer(AgentKind::Codex); 4];
        inputs.peers[0].active = true;
        let widths = ColumnWidths::default().with_agent(MAX_AGENT_WIDTH);
        let theme = Theme::wsx();
        for (tick, glyph) in [(0, "⠋"), (1, "⠙")] {
            let spans = agent_strip_spans(&inputs, widths, tick, &theme);
            assert_eq!(spans[0].content, glyph);
            assert_eq!(spans[0].style.fg, theme.agent_style(AgentKind::Codex).fg);
            assert_eq!(
                spans
                    .iter()
                    .map(|s| s.content.chars().count())
                    .sum::<usize>(),
                4
            );
        }
        inputs.peers[0].active = false;
        assert_eq!(strip_text(&inputs, widths), "+▎▎▎");
    }

    fn strip_text(inputs: &RowInputs, widths: ColumnWidths) -> String {
        let theme = Theme::wsx();
        agent_strip_spans(inputs, widths, 0, &theme)
            .iter()
            .map(|s| s.content.as_ref())
            .collect()
    }

    #[test]
    fn strip_at_width_one_is_a_single_primary_bar() {
        let inputs = base();
        assert_eq!(strip_text(&inputs, ColumnWidths::default()), "▎");
    }

    #[test]
    fn strip_right_aligns_with_primary_last() {
        let mut inputs = base();
        inputs.peers = vec![quiet_peer(AgentKind::Codex), quiet_peer(AgentKind::Pi)];
        // Two peers + primary = 3 bars in a 4-wide field: one pad cell.
        assert_eq!(
            strip_text(&inputs, ColumnWidths::default().with_agent(4)),
            " ▎▎▎"
        );
    }

    #[test]
    fn strip_pads_when_the_row_has_fewer_agents_than_the_column() {
        let inputs = base(); // primary only
        assert_eq!(
            strip_text(&inputs, ColumnWidths::default().with_agent(4)),
            "   ▎"
        );
    }

    #[test]
    fn strip_colors_each_bar_by_its_own_kind_with_primary_rightmost() {
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.agent = AgentKind::Claude;
        inputs.peers = vec![quiet_peer(AgentKind::Codex)];
        let spans = agent_strip_spans(&inputs, ColumnWidths::default().with_agent(2), 0, &theme);
        let bars: Vec<_> = spans.iter().filter(|s| s.content.contains('▎')).collect();
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].style.fg, theme.agent_style(AgentKind::Codex).fg);
        assert_eq!(bars[1].style.fg, theme.agent_style(AgentKind::Claude).fg);
    }

    #[test]
    fn strip_overflows_with_a_plus_marker() {
        let theme = Theme::wsx();
        let mut inputs = base();
        // 4 peers + primary = 5 live, one more than MAX_AGENT_WIDTH.
        inputs.peers = vec![
            quiet_peer(AgentKind::Codex),
            quiet_peer(AgentKind::Pi),
            quiet_peer(AgentKind::Hermes),
            quiet_peer(AgentKind::Codex),
        ];
        let widths = ColumnWidths::default().with_agent(MAX_AGENT_WIDTH);
        let text = strip_text(&inputs, widths);
        assert_eq!(text, "+▎▎▎");
        assert_eq!(text.chars().count(), MAX_AGENT_WIDTH);

        // Text alone can't distinguish "kept the newest peers" from "kept
        // the oldest" — both render as `+▎▎▎`. Only the bar colors tell
        // them apart: the spec requires the OLDEST peers to drop, so the
        // two surviving peer bars must be Hermes (index 2) then Codex
        // (index 3, the second/duplicate one) — not Codex+Pi (indices 0-1),
        // which is what a `&peers[..peer_cells]` bug would keep instead.
        let spans = agent_strip_spans(&inputs, widths, 0, &theme);
        let bars: Vec<_> = spans.iter().filter(|s| s.content.contains('▎')).collect();
        assert_eq!(bars.len(), 3, "two surviving peers + primary");
        assert_eq!(
            bars[0].style.fg,
            theme.agent_style(AgentKind::Hermes).fg,
            "oldest surviving peer bar must be Hermes, not the dropped Codex/Pi"
        );
        assert_eq!(
            bars[1].style.fg,
            theme.agent_style(AgentKind::Codex).fg,
            "newest peer bar must be the second Codex"
        );
        assert_eq!(
            bars[2].style.fg,
            theme.agent_style(inputs.agent).fg,
            "primary stays rightmost"
        );
    }

    #[test]
    fn strip_is_always_exactly_the_column_width() {
        for agent_width in 1..=MAX_AGENT_WIDTH {
            for peer_count in 0..6 {
                let mut inputs = base();
                inputs.peers = vec![quiet_peer(AgentKind::Codex); peer_count];
                let text = strip_text(&inputs, ColumnWidths::default().with_agent(agent_width));
                assert_eq!(
                    text.chars().count(),
                    agent_width,
                    "width {agent_width}, {peer_count} peers: {text:?}"
                );
            }
        }
    }

    #[test]
    fn with_agent_clamps_to_the_cap() {
        assert_eq!(ColumnWidths::default().with_agent(0).agent, 1);
        assert_eq!(
            ColumnWidths::default().with_agent(99).agent,
            MAX_AGENT_WIDTH
        );
    }

    #[test]
    fn widening_the_strip_shifts_every_later_column_by_the_same_amount() {
        let theme = Theme::wsx();
        let procs_col = |s: &str| s.chars().position(|c| c == '●').unwrap();
        let mut inputs = base();
        inputs.procs = 2;
        let narrow = line_text(&render(&inputs, ColumnWidths::default(), 0, &theme, 120));
        let wide = line_text(&render(
            &inputs,
            ColumnWidths::default().with_agent(3),
            0,
            &theme,
            120,
        ));
        assert_eq!(procs_col(&wide), procs_col(&narrow) + 2);
    }

    #[test]
    fn pr_chip_hit_span_tracks_the_agent_column_width() {
        let mut inputs = base();
        inputs.pr_number = Some(12);
        inputs.lifecycle = Some(BranchLifecycle::PrOpen);
        let (x_narrow, w_narrow) = pr_chip_hit_span(&inputs, ColumnWidths::default()).unwrap();
        let (x_wide, w_wide) =
            pr_chip_hit_span(&inputs, ColumnWidths::default().with_agent(4)).unwrap();
        assert_eq!(x_wide, x_narrow + 3, "chip must shift with the strip");
        assert_eq!(w_wide, w_narrow, "chip width is unaffected");
    }

    #[test]
    fn hit_span_matches_where_the_chip_actually_renders() {
        // Guards the real failure mode: `pr_chip_hit_span` recomputes the
        // offset independently of `left_consumed`, so the two can silently
        // disagree and send clicks to the wrong column.
        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.pr_number = Some(12);
        inputs.lifecycle = Some(BranchLifecycle::PrOpen);
        for agent_width in 1..=MAX_AGENT_WIDTH {
            let widths = ColumnWidths::default().with_agent(agent_width);
            let text = line_text(&render(&inputs, widths, 0, &theme, 160));
            let (x, _) = pr_chip_hit_span(&inputs, widths).unwrap();
            let rendered_at = text.chars().position(|c| c == '⏺').unwrap();
            assert_eq!(
                rendered_at, x as usize,
                "agent_width={agent_width}: hit span disagrees with render"
            );
        }
    }

    #[test]
    fn strip_padding_carries_no_explicit_style_because_the_list_highlight_paints_it() {
        // Documents the *intent*: the pad span itself carries no bg by
        // construction (`Span::raw`), on the theory that `List::highlight_style`
        // paints the selected-row background after the fact. That theory is
        // NOT verified by this test alone — see
        // `strip_padding_gets_the_selected_row_background_from_the_list_highlight`
        // below for the buffer-level check that actually guards it.
        let theme = Theme::wsx();
        for selected in [false, true] {
            let mut inputs = base();
            inputs.selected = selected;
            let spans =
                agent_strip_spans(&inputs, ColumnWidths::default().with_agent(4), 0, &theme);
            let pad = spans
                .iter()
                .find(|s| s.content.as_ref() == "   ")
                .expect("pad span present");
            assert_eq!(
                pad.style.bg, None,
                "padding must not set its own bg (selected={selected}); \
                 the row highlight paints it instead"
            );
        }
    }

    #[test]
    fn strip_padding_gets_the_selected_row_background_from_the_list_highlight() {
        // The span-level test above can't tell "unstyled because the List
        // highlight paints it" from "unstyled and simply never gets a
        // background" — both look identical at the span level. Render
        // through the real pipeline instead: a `List` with
        // `highlight_style(theme.selected_bg_style())`, exactly as
        // `dashboard::mod::render` wires it up, then assert the ACTUAL
        // buffer bg of the pad cells. If a future ratatui bump changed how
        // (or whether) the highlight paints over unstyled cells, this test
        // — not the span-level one — is what would catch it.
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use ratatui::widgets::{List, ListItem, ListState};

        let theme = Theme::wsx();
        let mut inputs = base();
        inputs.selected = true;
        // agent_width 4 with only the primary agent live leaves 3 pad cells
        // at the row's left edge (columns 0-2), then the primary bar at 3.
        let widths = ColumnWidths::default().with_agent(4);
        let line = render(&inputs, widths, 0, &theme, 40);
        let list = List::new(vec![ListItem::new(line)]).highlight_style(theme.selected_bg_style());
        let mut state = ListState::default();
        state.select(Some(0));

        let backend = TestBackend::new(40, 1);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| f.render_stateful_widget(list, f.area(), &mut state))
            .unwrap();

        let buf = term.backend().buffer();
        for x in 0..3 {
            assert_eq!(
                buf[(x, 0)].bg,
                theme.selected_bg,
                "pad cell at x={x} must carry the selected row background"
            );
        }
    }

    #[test]
    fn lifecycle_badge_derivation_table() {
        use crate::app::render::dashboard::lifecycle_badge_for;
        use crate::data::in_flight::InFlightKind;
        use crate::data::store::{SetupStatus, WorkspaceState};

        let cases = [
            // (state, setup_status, in_flight, expected)
            (
                WorkspaceState::Ready,
                SetupStatus::Running,
                Some(InFlightKind::Create),
                Some(LifecycleBadge::Provisioning),
            ),
            (
                WorkspaceState::Ready,
                SetupStatus::Ok,
                Some(InFlightKind::Archive),
                Some(LifecycleBadge::Archiving),
            ),
            (
                WorkspaceState::Ready,
                SetupStatus::Failed,
                None,
                Some(LifecycleBadge::SetupFailed),
            ),
            (
                WorkspaceState::Ready,
                SetupStatus::Cancelled,
                None,
                Some(LifecycleBadge::SetupCancelled),
            ),
            (
                WorkspaceState::Failed,
                SetupStatus::NotRun,
                None,
                Some(LifecycleBadge::NoWorktree),
            ),
            (WorkspaceState::Ready, SetupStatus::Ok, None, None),
            (WorkspaceState::Ready, SetupStatus::Skipped, None, None),
            // The persisted Running status alone never badges: without a live
            // registry entry it is the residue of a crash, already swept.
            (WorkspaceState::Ready, SetupStatus::Running, None, None),
            // In-flight always wins over the persisted status.
            (
                WorkspaceState::Failed,
                SetupStatus::Failed,
                Some(InFlightKind::Archive),
                Some(LifecycleBadge::Archiving),
            ),
        ];
        for (state, setup, kind, expected) in cases {
            assert_eq!(
                lifecycle_badge_for(&state, &setup, kind),
                expected,
                "state={state:?} setup={setup:?} in_flight={kind:?}"
            );
        }
    }

    #[test]
    fn in_flight_badges_animate_and_terminal_ones_do_not() {
        let a = LifecycleBadge::Provisioning.glyph(0);
        let b = LifecycleBadge::Provisioning.glyph(1);
        assert_ne!(a, b, "provisioning must animate");
        assert_eq!(
            LifecycleBadge::SetupFailed.glyph(0),
            LifecycleBadge::SetupFailed.glyph(1),
            "terminal badges must be static"
        );
        assert_eq!(LifecycleBadge::SetupFailed.glyph(0), " ⚙!");
    }

    #[test]
    fn in_flight_badges_are_a_bare_spinner_with_matching_width() {
        // The direction of the operation is carried by color (see the test
        // below), not by a trailing ⚙/⌫ icon, so the badge is just a space
        // plus one spinner cell.
        for badge in [LifecycleBadge::Provisioning, LifecycleBadge::Archiving] {
            let text = badge.glyph(0);
            assert_eq!(text, format!(" {}", spinner::frame(0)), "{badge:?}");
            assert_eq!(
                text.chars().count(),
                badge.width(),
                "width() must match the rendered cell count for {badge:?}: {text:?}"
            );
        }
        // Terminal badges keep their two-cell icons.
        assert_eq!(LifecycleBadge::SetupFailed.width(), 3);
        assert_eq!(LifecycleBadge::SetupCancelled.width(), 3);
        assert_eq!(LifecycleBadge::NoWorktree.width(), 2);
    }

    #[test]
    fn provisioning_spinner_is_green_and_archiving_spinner_is_red() {
        let theme = Theme::wsx();
        let spinner_style = |badge: LifecycleBadge| {
            let mut inputs = base();
            inputs.badge = Some(badge);
            let expected = badge.glyph(0);
            let line = render(&inputs, ColumnWidths::default(), 0, &theme, 120);
            line.spans
                .iter()
                .find(|s| s.content.as_ref() == expected)
                .unwrap_or_else(|| panic!("spinner span {expected:?} present for {badge:?}"))
                .style
        };
        assert_eq!(
            spinner_style(LifecycleBadge::Provisioning).fg,
            theme.ok_style().fg,
            "creating a workspace spins green"
        );
        assert_eq!(
            spinner_style(LifecycleBadge::Archiving).fg,
            theme.err_style().fg,
            "archiving a workspace spins red"
        );
    }
}

#[cfg(test)]
mod cell_tests {
    //! The PR-chip and diff cells are shared with the workspace-updates
    //! panel, so their contract is pinned here independently of `render`.
    use super::*;
    use crate::git::forge::{BranchLifecycle, ReviewDecision};

    fn width_of(spans: &[Span<'_>]) -> usize {
        spans.iter().map(|s| s.content.chars().count()).sum()
    }

    fn text_of(spans: &[Span<'_>]) -> String {
        spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn pr_chip_spans_fill_the_column_exactly() {
        let theme = Theme::wsx();
        let with_mark = pr_chip_spans(
            Some(BranchLifecycle::PrOpen),
            Some(42),
            Some(ReviewDecision::Approved),
            Default::default(),
            DEFAULT_PR_WIDTH,
            &theme,
        );
        assert_eq!(width_of(&with_mark), DEFAULT_PR_WIDTH);
        assert!(text_of(&with_mark).contains("#42 open"));
        let bare = pr_chip_spans(
            Some(BranchLifecycle::PrMerged),
            Some(7),
            None,
            Default::default(),
            12,
            &theme,
        );
        assert_eq!(width_of(&bare), 12);
        let blank = pr_chip_spans(None, None, None, Default::default(), 9, &theme);
        assert_eq!(width_of(&blank), 9);
        assert_eq!(text_of(&blank).trim(), "");
    }

    #[test]
    fn comment_badge_is_dim_and_survives_a_tight_column() {
        let theme = Theme::wsx();
        let counts = crate::ui::theme::PrCounts {
            unresolved: Some(3),
            comments: Some(7),
            nerd_fonts: false,
        };
        // Every legal column holds its width, even when mark + badge alone
        // are wider than the narrowest one.
        for nerd_fonts in [false, true] {
            for n in [1, 10, 100] {
                let counts = crate::ui::theme::PrCounts {
                    unresolved: Some(n),
                    comments: Some(n),
                    nerd_fonts,
                };
                for width in MIN_PR_WIDTH..=MAX_PR_WIDTH {
                    let spans = pr_chip_spans(
                        Some(BranchLifecycle::PrOpen),
                        Some(1234),
                        Some(ReviewDecision::ChangesRequested),
                        counts,
                        width,
                        &theme,
                    );
                    assert_eq!(width_of(&spans), width, "{:?}", text_of(&spans));
                }
            }
        }
        for width in [MIN_PR_WIDTH + 4, DEFAULT_PR_WIDTH, MAX_PR_WIDTH] {
            let spans = pr_chip_spans(
                Some(BranchLifecycle::PrOpen),
                Some(1234),
                Some(ReviewDecision::ChangesRequested),
                counts,
                width,
                &theme,
            );
            assert_eq!(width_of(&spans), width);
            let badge = spans
                .iter()
                .find(|s| s.content == "c7")
                .unwrap_or_else(|| panic!("badge missing at {width}: {:?}", text_of(&spans)));
            assert_eq!(badge.style.fg, theme.row_dim_style().fg);
        }
    }

    #[test]
    fn pr_chip_spans_paint_lifecycle_and_verdict_separately() {
        let theme = Theme::wsx();
        let spans = pr_chip_spans(
            Some(BranchLifecycle::PrOpen),
            Some(42),
            Some(ReviewDecision::ChangesRequested),
            crate::ui::theme::PrCounts::threads(Some(3)),
            DEFAULT_PR_WIDTH,
            &theme,
        );
        let head = spans.first().expect("lifecycle span");
        assert_eq!(head.style.fg, theme.ok_style().fg, "open PR is ok-colored");
        let mark = spans
            .iter()
            .find(|s| s.content.contains('3'))
            .expect("unresolved count rides on the mark");
        assert_eq!(
            mark.style.fg,
            theme.err_style().fg,
            "changes requested is err-colored"
        );
    }

    #[test]
    fn diff_spans_color_additions_ok_and_removals_err_and_fill_the_column() {
        let theme = Theme::wsx();
        let spans = diff_spans(
            Some(DiffStats {
                added: 12,
                removed: 3,
            }),
            DIFF_WIDTH,
            &theme,
        );
        assert_eq!(width_of(&spans), DIFF_WIDTH);
        let added = spans.iter().find(|s| s.content == "+12").expect("+12 span");
        assert_eq!(added.style.fg, theme.ok_style().fg);
        let removed = spans.iter().find(|s| s.content == "−3").expect("−3 span");
        assert_eq!(removed.style.fg, theme.err_style().fg);
    }

    /// Six-figure counts would overflow the 12-cell column as plain
    /// digits. They compact to `k` / `M` so the cell always holds its
    /// width and the columns to its right stay aligned.
    #[test]
    fn diff_spans_compact_large_counts_to_hold_the_column_width() {
        let theme = Theme::wsx();
        for (added, removed, expected) in [
            (100_000, 100_000, "+100k −100k"),
            (9_999, 12_345, "+9999 −12k"),
            (1_500_000, 3, "+1M −3"),
            (u32::MAX, u32::MAX, "+4294M −4294M"),
        ] {
            let spans = diff_spans(Some(DiffStats { added, removed }), DIFF_WIDTH, &theme);
            assert_eq!(text_of(&spans).trim_end(), expected);
            assert!(
                width_of(&spans) <= DIFF_WIDTH.max(expected.chars().count()),
                "cell must not exceed its column: {:?}",
                text_of(&spans)
            );
        }
        // At the column's default width every representable value fits.
        let spans = diff_spans(
            Some(DiffStats {
                added: 999_999,
                removed: 999_999,
            }),
            DIFF_WIDTH,
            &theme,
        );
        assert_eq!(width_of(&spans), DIFF_WIDTH, "{:?}", text_of(&spans));
    }

    #[test]
    fn diff_spans_are_blank_when_absent_or_zero() {
        let theme = Theme::wsx();
        for diff in [
            None,
            Some(DiffStats {
                added: 0,
                removed: 0,
            }),
        ] {
            let spans = diff_spans(diff, DIFF_WIDTH, &theme);
            assert_eq!(width_of(&spans), DIFF_WIDTH);
            assert_eq!(text_of(&spans).trim(), "");
        }
    }
}
