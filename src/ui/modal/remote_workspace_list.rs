//! Renderer for `Modal::RemoteWorkspaceList`. Mirrors `process_list.rs`'s
//! and `updates_panel.rs`'s structure: a dedicated fn reading live App
//! state (here, `app.remote_list`), called directly from `app/render.rs`'s
//! `draw()` because the floating panel needs the panel-frame + notice-row
//! idiom that the generic `render()` dispatcher doesn't provide.

use super::*;
use crate::app::{RemoteExpanded, RemoteItem, RemoteList, remote_items, remote_rows};
use crate::ui::dashboard::synced::SYNC_ICON;
use crate::ui::text::{display_width, fit_tags, truncate, truncate_pad};

/// Cells a group's rows step in under its header.
const GROUP_INDENT: usize = 2;

/// Branch cells to keep before the PR column gives up its state word.
const MIN_BRANCH_BESIDE_PR_STATE: usize = 16;

/// A row's PR cell, the dashboard's chip: `⏺ #42 open`, or `⏺ #42` without
/// `with_state`. Empty when there's no PR or its state is unknown. The host
/// doesn't send review verdicts or comment counts, so there are none to show.
fn pr_text(row: &crate::app::remote::RemoteRow<'_>, with_state: bool) -> String {
    let chip = row.lifecycle.and_then(|lc| {
        crate::ui::theme::pr_chip(lc, row.pr_number, None, Default::default(), usize::MAX)
    });
    let text = chip.map(|c| c.lifecycle_text).unwrap_or_default();
    match text.rsplit_once(' ') {
        Some((number, _state)) if !with_state => number.to_string(),
        _ => text,
    }
}

/// Render the floating remote-workspace-list modal, laid out like the host's
/// dashboard: a header per repo, its rows, then its hidden groups. Items come
/// from `crate::app::remote_items` — the helper behind the `remote_entries`
/// the key handler resolves `selected` against — so the row drawn at a given
/// index always matches the row `Enter` would act on.
#[allow(clippy::too_many_arguments)]
pub fn render_remote_workspace_list(
    f: &mut Frame,
    area: Rect,
    list: &RemoteList,
    expanded: &RemoteExpanded,
    selected: usize,
    notice: Option<&str>,
    theme: &Theme,
    nerd_fonts: bool,
) {
    let items = remote_items(list, expanded);

    // A notice can carry a host path or a host's error: wrap it over up to
    // three lines rather than clip the part that says what to do.
    let has_notice = notice.is_some();
    let notice_lines = notice.map_or(0, |n| {
        let width = usize::from(crate::ui::drawer::body_width(area).max(1));
        display_width(n).div_ceil(width).clamp(1, 3) as u16
    });
    let inner = panel_frame(
        f,
        area,
        items.len().max(1) + usize::from(notice_lines) + 1,
        if list.can_share {
            format!(" workspaces on {} ", list.host_name)
        } else {
            format!(" shared workspaces on {} ", list.host_name)
        },
        theme,
    );

    let constraints = if has_notice {
        vec![
            Constraint::Min(1),
            Constraint::Length(notice_lines),
            Constraint::Length(1),
        ]
    } else {
        vec![Constraint::Min(1), Constraint::Length(1)]
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(inner);
    let body_area = chunks[0];
    let (notice_area, footer_area) = if has_notice {
        (Some(chunks[1]), chunks[2])
    } else {
        (None, chunks[1])
    };

    if items.is_empty() {
        // Two distinct empty states: the host may have no shared workspaces at
        // all, or it may have some whose tmux sessions are all offline (those
        // rows are filtered out by `remote_items`, which is attach-only). Say
        // which so a workspace the user knows is shared not showing up reads as
        // "session offline" rather than "wsx forgot it".
        let msg = if list.records.is_empty() && list.can_share {
            format!("no workspaces on {}", list.host_name)
        } else if list.records.is_empty() {
            format!("no shared workspaces on {}", list.host_name)
        } else {
            format!("no live sessions on {}", list.host_name)
        };
        f.render_widget(Paragraph::new(msg).style(theme.dim_style()), body_area);
    } else {
        // Columns are sized on every row, folded groups' included, so they
        // don't jump when a group opens.
        let rows = remote_rows(list);
        // Five aligned columns: agent | <glyph> branch | PR | workspace | #tags,
        // under a header per repo. Each column has its own color, so the eye can
        // follow one down the list: the agent's identity color, the branch name
        // in `path`, the PR and the branch glyph in the PR's lifecycle color (as
        // on the dashboard), the workspace in the
        // terminal's foreground, tags in `code`. A dormant row (no live session;
        // Enter shares it) names its state in the agent column instead, and its
        // workspace name isn't bold; its other cells keep their colors, since a
        // host's list can be mostly dormant rows.
        //
        // The branch glyph is kept separate from the branch name so truncation
        // trims the *name* first. Tags are rightmost so dropping them on a
        // narrow panel never shifts another column; with no tags, or no PR, on
        // any row, that column is omitted.
        let prefix = |r: &crate::app::remote::RemoteRow| {
            format!(
                "{} ",
                crate::ui::theme::branch_glyph(r.lifecycle, nerd_fonts)
            )
        };
        let agent_cell = |r: &crate::app::remote::RemoteRow<'_>| -> String {
            match (r.attach_session(), r.shared) {
                (Some(_), _) => r.label.to_string(),
                (None, true) => "stopped".into(),
                (None, false) => "not shared".into(),
            }
        };

        // Desired column widths derive from content (capped) so rows line up,
        // then shrink to fit the panel. Layout per row:
        // indent(1) [+ group indent(2)] + agent + gap(2) [+ sync(2)] + branch
        // [+ gap(2) + PR] + gap(2) + ws [+ gap(2) + tags].
        let agent_desired = rows
            .iter()
            .map(|r| display_width(&agent_cell(r)))
            .max()
            .unwrap_or(1)
            .clamp(1, 14);
        let ws_desired = rows
            .iter()
            .map(|r| display_width(r.workspace))
            .max()
            .unwrap_or(1)
            .clamp(1, 34);
        let branch_desired = rows
            .iter()
            .map(|r| display_width(&prefix(r)) + display_width(r.branch))
            .max()
            .unwrap_or(1);
        // `fit_tags`' own measure, less the leading space the gap replaces.
        let tags_desired = rows
            .iter()
            .map(|r| {
                let w: usize = r.tags.iter().map(|t| 2 + display_width(t)).sum();
                w.saturating_sub(1)
            })
            .max()
            .unwrap_or(0)
            .min(24);
        // `⇄` left of the branch, as on the dashboard; no room is kept for it
        // when nothing is synced.
        let sync_w = if rows.iter().any(|r| r.synced) { 2 } else { 0 };
        // Rows in a group step in under its header. The step is taken from the
        // agent column, widened on every row, so the later columns stay aligned
        // in and out of groups.
        let group_w = if rows.iter().any(|r| r.group.is_some()) {
            GROUP_INDENT
        } else {
            0
        };
        let room = (body_area.width as usize).saturating_sub(1 + 2 + 2 + sync_w + group_w);
        let desired = [agent_desired, branch_desired, ws_desired, tags_desired];
        // The PR column is as wide as its widest cell. It drops the state word
        // (its color still tells) rather than squeeze branch names past reading.
        let pr_width = |with_state| {
            rows.iter()
                .map(|r| display_width(&pr_text(r, with_state)))
                .max()
                .unwrap_or(0)
        };
        let after_pr = |pr_w: usize| room.saturating_sub(if pr_w > 0 { pr_w + 2 } else { 0 });
        let pr_state = fit_columns(after_pr(pr_width(true)), desired)[1]
            >= branch_desired.min(MIN_BRANCH_BESIDE_PR_STATE);
        let pr_w = pr_width(pr_state).min(room.saturating_sub(2));
        let budget = after_pr(pr_w);
        // The tags column brings its own gap; once squeezed too narrow to show
        // any row's tags it gives that room back, so the other columns lay out
        // as on an untagged host.
        let mut widths = fit_columns(budget.saturating_sub(2), desired);
        if rows
            .iter()
            .all(|r| fit_tags(r.tags, widths[3] + 1).is_empty())
        {
            widths = fit_columns(budget, [agent_desired, branch_desired, ws_desired, 0]);
        }
        let [agent_w, branch_w, ws_w, tags_w] = widths;

        let mut lines: Vec<Line> = Vec::new();
        // The selectable entry each item is (headers aren't one), and the line
        // the selected one landed on, to scroll it into view.
        let mut entry = 0usize;
        let mut selected_line = 0usize;
        for item in &items {
            let is_selected = !matches!(item, RemoteItem::Repo(_)) && entry == selected;
            if is_selected {
                selected_line = lines.len();
            }
            let mut spans = match item {
                RemoteItem::Repo(name) => {
                    // `name ─────`: the dashboard's repo header and its rule,
                    // folded onto one line.
                    let width = body_area.width as usize;
                    let name = truncate(name, width.saturating_sub(2));
                    let rest = width.saturating_sub(display_width(&name) + 2);
                    lines.push(Line::from(vec![
                        Span::styled(format!(" {name} "), theme.header_style()),
                        Span::styled("─".repeat(rest), theme.rule_style()),
                    ]));
                    continue;
                }
                RemoteItem::Group(g) => {
                    let mut spans = crate::ui::dashboard::hidden::group_line(
                        &g.rule, g.expanded, g.count, None, nerd_fonts, theme,
                    )
                    .spans;
                    // The dashboard's line leads with two cells; rows here
                    // lead with one, and the header lines up with them.
                    if let Some(fold) = spans.first_mut()
                        && let Some(rest) = fold.content.strip_prefix(' ')
                    {
                        fold.content = rest.to_string().into();
                    }
                    if g.expanded {
                        for s in &mut spans {
                            s.style = s.style.add_modifier(Modifier::BOLD);
                        }
                    }
                    spans
                }
                RemoteItem::Row(row) => {
                    let live = row.attach_session().is_some();
                    let agent_style = match (live, row.agent, row.shared) {
                        (true, Some(kind), _) => theme.agent_style(kind),
                        (true, None, _) => Style::default(),
                        // Shared, but its agents died: worth noticing.
                        (false, _, true) => theme.warn_style(),
                        (false, _, false) => theme.dim_style(),
                    };
                    let pr_style = theme
                        .lifecycle_style(row.lifecycle)
                        .unwrap_or_else(|| theme.dim_style());
                    let workspace_style = if live {
                        Style::default().add_modifier(Modifier::BOLD)
                    } else {
                        Style::default()
                    };
                    let indent = if row.group.is_some() { group_w } else { 0 };
                    let prefix = truncate(&prefix(row), branch_w);
                    let name_room = branch_w.saturating_sub(display_width(&prefix));
                    let name = truncate_pad(row.branch, name_room);
                    let mut spans = vec![
                        Span::styled(
                            format!(
                                " {}{}  ",
                                " ".repeat(indent),
                                // The cut is at `agent_w` in or out of a group.
                                truncate_pad(
                                    &truncate(&agent_cell(row), agent_w),
                                    agent_w + group_w - indent,
                                ),
                            ),
                            agent_style,
                        ),
                        Span::styled(
                            truncate_pad(if row.synced { SYNC_ICON } else { "" }, sync_w),
                            theme.header_style(),
                        ),
                        Span::styled(prefix, pr_style),
                        Span::styled(name, theme.path_style()),
                    ];
                    if pr_w > 0 {
                        spans.push(Span::styled(
                            format!("  {}", truncate_pad(&pr_text(row, pr_state), pr_w)),
                            pr_style,
                        ));
                    }
                    spans.push(Span::styled(
                        format!("  {}", truncate_pad(row.workspace, ws_w)),
                        workspace_style,
                    ));
                    if tags_w > 0 {
                        // `fit_tags` leads with a space; the gap already separates.
                        let tags = fit_tags(row.tags, tags_w + 1);
                        let tags = tags.strip_prefix(' ').unwrap_or(&tags);
                        spans.push(Span::styled(
                            format!("  {}", truncate_pad(tags, tags_w)),
                            theme.md_code_style(),
                        ));
                    }
                    spans
                }
            };
            entry += 1;
            // Selected row: tint only the background so the lifecycle color and
            // the neutral spans stay readable — the same `selected_bg_style`
            // patch the dashboard list uses (a full `selected_style` would flatten
            // the branch color).
            if is_selected {
                let bg = theme.selected_bg_style();
                for s in &mut spans {
                    s.style = s.style.patch(bg);
                }
            }
            lines.push(Line::from(spans));
        }
        // Keep the selection in view when the list outgrows the panel.
        let height = body_area.height as usize;
        let scroll = (selected_line + 1).saturating_sub(height);
        f.render_widget(Paragraph::new(lines).scroll((scroll as u16, 0)), body_area);
    }

    if let (Some(area), Some(text)) = (notice_area, notice) {
        f.render_widget(
            Paragraph::new(text)
                .style(theme.dim_style())
                .wrap(ratatui::widgets::Wrap { trim: true }),
            area,
        );
    }

    f.render_widget(
        Paragraph::new({
            let mut hints = vec![("↑↓", "move")];
            hints.push((
                "↵",
                if list.can_share {
                    "attach / share"
                } else {
                    "attach"
                },
            ));
            // Only a host with hide rules has groups to open.
            if items.iter().any(|i| matches!(i, RemoteItem::Group(_))) {
                hints.push(("h/l", "fold"));
            }
            if list.can_share {
                hints.push(("n", "new"));
            }
            if items.iter().any(|i| i.row().is_some_and(|r| !r.synced)) {
                hints.push(("Y", "sync"));
            }
            hints.extend([("r", "refresh"), ("esc", "close")]);
            crate::ui::drawer::hint_line(&hints, theme)
        }),
        footer_area,
    );
}

/// Shrink desired column widths `[agent, branch, ws, tags]` so the composed row
/// fits `budget` (the panel's inner width minus the fixed indent + gaps).
/// Sacrifices tags first — down to nothing, as the least important cell — then
/// workspace, then the branch, then the agent, keeping the agent (row
/// identifier) and branch legible longest. The PR column is taken out of `budget`
/// beforehand.
/// Guarantees the returned widths sum to at most `budget`, so the row never
/// overflows and gets clipped by Ratatui. In the common wide-panel case
/// everything fits and the desired widths pass through unchanged.
fn fit_columns(budget: usize, desired: [usize; 4]) -> [usize; 4] {
    let mut w = desired;
    let mut total: usize = w.iter().sum();
    if total <= budget {
        return w;
    }
    // Sacrifice order and per-column soft floors that keep each column
    // meaningful. Trim to the floors first; if a very narrow panel still
    // overflows, trim below them in the same order so the row always fits.
    let order = [3usize, 2, 1, 0]; // tags, ws, branch, then agent
    let floors = [3usize, 6, 4, 0]; // agent, branch, ws, tags
    for &i in &order {
        if total <= budget {
            break;
        }
        let give = (total - budget).min(w[i].saturating_sub(floors[i]));
        w[i] -= give;
        total -= give;
    }
    for &i in &order {
        if total <= budget {
            break;
        }
        let give = (total - budget).min(w[i]);
        w[i] -= give;
        total -= give;
    }
    w
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::shared::{SharedAgentRecord, SharedWorkspaceRecord};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn list_with_rows() -> RemoteList {
        RemoteList {
            host_name: "mini".into(),
            dest: "mini:".into(),
            can_share: false,
            records: vec![SharedWorkspaceRecord {
                repo: "r".into(),
                workspace: "w".into(),
                branch: "b".into(),
                worktree_path: "/x".into(),
                shared: true,
                agents: vec![
                    SharedAgentRecord {
                        label: "claude".into(),
                        agent: "claude".into(),
                        tmux_session: Some("wsx-r-w".into()),
                        alive: true,
                    },
                    SharedAgentRecord {
                        label: "codex#2".into(),
                        agent: "codex".into(),
                        tmux_session: None,
                        alive: false,
                    },
                ],
                lifecycle: None,
                pr_number: None,
                tags: vec![],
                hidden: None,
                synced: false,
            }],
        }
    }

    fn render_to_string(list: &RemoteList, selected: usize, notice: Option<&str>) -> String {
        let theme = Theme::wsx();
        let mut term = Terminal::new(TestBackend::new(80, 20)).unwrap();
        term.draw(|f| {
            render_remote_workspace_list(
                f,
                f.area(),
                list,
                &Default::default(),
                selected,
                notice,
                &theme,
                false,
            );
        })
        .unwrap();
        let buf = term.backend().buffer();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_shareable_host_lists_dormant_workspaces_by_state() {
        let mut list = list_with_rows();
        list.can_share = true;
        let dormant = |ws: &str, shared: bool| SharedWorkspaceRecord {
            repo: "r".into(),
            workspace: ws.into(),
            branch: format!("r/{ws}"),
            worktree_path: format!("/x/{ws}"),
            shared,
            agents: vec![SharedAgentRecord {
                label: "claude".into(),
                agent: "claude".into(),
                tmux_session: None,
                alive: false,
            }],
            lifecycle: None,
            pr_number: None,
            tags: vec![],
            hidden: None,
            synced: false,
        };
        list.records.push(dormant("direct", false));
        list.records.push(dormant("idle", true));

        let text = render_to_string(&list, 0, None);

        assert!(text.contains(" workspaces on mini "), "{text}");
        assert!(!text.contains("shared workspaces on"), "{text}");
        let line = |ws: &str| {
            text.lines()
                .find(|l| l.contains(&format!("r/{ws} ")))
                .unwrap()
        };
        assert!(line("direct").contains("not shared"), "{text}");
        assert!(line("idle").contains("stopped"), "{text}");
        assert!(text.contains("↵  attach / share"), "{text}");
    }

    /// Render one shared workspace at `lifecycle` and return the foreground
    /// color of the first cell of its branch glyph — the picker's analog of the
    /// dashboard's branch coloring. Used to pin PR-status colors.
    fn branch_glyph_color(
        lifecycle: Option<crate::git::forge::BranchLifecycle>,
        nerd_fonts: bool,
    ) -> ratatui::style::Color {
        use crate::commands::shared::{SharedAgentRecord, SharedWorkspaceRecord};
        let theme = Theme::wsx();
        let list = RemoteList {
            host_name: "mini".into(),
            dest: "mini:".into(),
            can_share: false,
            records: vec![SharedWorkspaceRecord {
                repo: "r".into(),
                workspace: "w".into(),
                branch: "feature".into(),
                worktree_path: "/x".into(),
                shared: true,
                agents: vec![SharedAgentRecord {
                    label: "claude".into(),
                    agent: "claude".into(),
                    tmux_session: Some("wsx-r-w".into()),
                    alive: true,
                }],
                lifecycle,
                pr_number: None,
                tags: vec![],
                hidden: None,
                synced: false,
            }],
        };
        let mut term = Terminal::new(TestBackend::new(80, 20)).unwrap();
        term.draw(|f| {
            render_remote_workspace_list(
                f,
                f.area(),
                &list,
                &Default::default(),
                usize::MAX,
                None,
                &theme,
                nerd_fonts,
            );
        })
        .unwrap();
        let buf = term.backend().buffer();
        // Find the branch glyph cell: the first cell of the row's branch span.
        // The row is " claude  <glyph> feature  w", so scan for the glyph that
        // `branch_glyph` would have emitted and read its fg.
        let glyph = crate::ui::theme::branch_glyph(lifecycle, nerd_fonts);
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                if buf[(x, y)].symbol() == glyph {
                    return buf[(x, y)].style().fg.unwrap();
                }
            }
        }
        panic!("branch glyph {glyph:?} not found in render");
    }

    #[test]
    fn shows_host_and_only_live_agent_rows() {
        // `list_with_rows` carries one live (`claude`) and one dead (`codex#2`)
        // agent. The picker is attach-only, so only the live row is drawn.
        let list = list_with_rows();
        let text = render_to_string(&list, 0, None);
        assert!(text.contains("mini"), "host name missing:\n{text}");
        assert!(text.contains(" r ─"), "repo header missing:\n{text}");
        assert!(text.contains("  w"), "workspace missing:\n{text}");
        assert!(text.contains("claude"), "alive agent row missing:\n{text}");
        assert!(
            !text.contains("codex#2"),
            "dead agent row must be hidden:\n{text}"
        );
        // The liveness marker was dropped: the picker is attach-only, so every
        // row is alive and a per-row ●/✗ carried no information.
        assert!(
            !text.contains('\u{25CF}') && !text.contains('\u{2717}'),
            "no liveness marker should render:\n{text}"
        );
    }

    #[test]
    fn all_dead_records_show_no_live_sessions_message() {
        // The host has a shared workspace, but its only agent's session is
        // dead. After attach-only filtering there are no rows — the message
        // must explain the sessions are offline, not claim the host has no
        // shared workspaces at all.
        let list = RemoteList {
            host_name: "mini".into(),
            dest: "mini:".into(),
            can_share: false,
            records: vec![SharedWorkspaceRecord {
                repo: "r".into(),
                workspace: "w".into(),
                branch: "b".into(),
                worktree_path: "/x".into(),
                shared: true,
                agents: vec![SharedAgentRecord {
                    label: "claude".into(),
                    agent: "claude".into(),
                    tmux_session: None,
                    alive: false,
                }],
                lifecycle: None,
                pr_number: None,
                tags: vec![],
                hidden: None,
                synced: false,
            }],
        };
        let text = render_to_string(&list, 0, None);
        assert!(
            text.contains("no live sessions on mini"),
            "offline-sessions message missing:\n{text}"
        );
    }

    #[test]
    fn empty_records_shows_no_workspaces_message() {
        let list = RemoteList {
            host_name: "mini".into(),
            dest: "mini:".into(),
            can_share: false,
            records: vec![],
        };
        let text = render_to_string(&list, 0, None);
        assert!(
            text.contains("no shared workspaces on mini"),
            "empty-state message missing:\n{text}"
        );
        assert!(text.contains("esc"), "esc hint missing:\n{text}");
    }

    #[test]
    fn notice_renders_below_rows() {
        let list = list_with_rows();
        let text = render_to_string(&list, 1, Some("no live session to attach to"));
        assert!(
            text.contains("no live session to attach to"),
            "notice missing:\n{text}"
        );
    }

    #[test]
    fn branch_colored_by_pr_lifecycle_in_both_font_modes() {
        use crate::git::forge::BranchLifecycle::*;
        let theme = Theme::wsx();
        // Same lifecycle → color mapping the dashboard uses, and it must hold
        // regardless of nerd-font mode (the glyph changes, the color doesn't).
        for nerd_fonts in [false, true] {
            assert_eq!(
                branch_glyph_color(Some(PrOpen), nerd_fonts),
                theme.ok_style().fg.unwrap(),
                "open PR must be the ok color (nerd_fonts={nerd_fonts})"
            );
            assert_eq!(
                branch_glyph_color(Some(PrConflicted), nerd_fonts),
                theme.warn_style().fg.unwrap(),
                "conflicted PR must be the warn color (nerd_fonts={nerd_fonts})"
            );
            assert_eq!(
                branch_glyph_color(Some(PrMerged), nerd_fonts),
                theme.merged_style().fg.unwrap(),
                "merged PR must be the merged color (nerd_fonts={nerd_fonts})"
            );
            assert_eq!(
                branch_glyph_color(Some(PrClosed), nerd_fonts),
                theme.err_style().fg.unwrap(),
                "closed PR must be the err color (nerd_fonts={nerd_fonts})"
            );
        }
    }

    #[test]
    fn unknown_and_no_pr_branch_glyphs_render_dim() {
        use crate::git::forge::BranchLifecycle::*;
        let theme = Theme::wsx();
        let dim = theme.dim_style().fg.unwrap();
        // `None` (older host / gh unavailable) and NoPr/PrDraft have no
        // colorable status, so the branch falls back to dim — matching the
        // dashboard's `lifecycle_style(..).unwrap_or(dim)`.
        assert_eq!(branch_glyph_color(None, false), dim);
        assert_eq!(branch_glyph_color(Some(NoPr), false), dim);
        assert_eq!(branch_glyph_color(Some(PrDraft), true), dim);
    }

    #[test]
    fn dormant_rows_keep_the_pr_status_color() {
        use crate::commands::shared::{SharedAgentRecord, SharedWorkspaceRecord};
        use crate::git::forge::BranchLifecycle::PrOpen;
        let theme = Theme::wsx();
        let list = RemoteList {
            host_name: "mini".into(),
            dest: "mini:".into(),
            can_share: true,
            records: vec![SharedWorkspaceRecord {
                repo: "r".into(),
                workspace: "w".into(),
                branch: "feature".into(),
                worktree_path: "/x".into(),
                shared: false,
                agents: vec![SharedAgentRecord {
                    label: "claude".into(),
                    agent: "claude".into(),
                    tmux_session: None,
                    alive: false,
                }],
                lifecycle: Some(PrOpen),
                pr_number: Some(42),
                tags: vec![],
                hidden: None,
                synced: false,
            }],
        };
        // Selected, so the row also carries the selection background: it must
        // tint without flattening either foreground.
        let mut term = Terminal::new(TestBackend::new(80, 20)).unwrap();
        term.draw(|f| {
            render_remote_workspace_list(
                f,
                f.area(),
                &list,
                &Default::default(),
                0,
                None,
                &theme,
                false,
            );
        })
        .unwrap();
        let buf = term.backend().buffer();
        let bg = theme.selected_bg_style().bg;
        let fg_of = |needle: &str| {
            let first = needle.chars().next().unwrap().to_string();
            for y in 0..buf.area.height {
                let line: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
                if let Some(col) = line.find(needle) {
                    let x = line[..col].chars().count() as u16;
                    assert_eq!(buf[(x, y)].symbol(), first);
                    assert_eq!(
                        buf[(x, y)].style().bg,
                        bg,
                        "{needle:?} lost the selection bg"
                    );
                    return buf[(x, y)].style().fg.unwrap();
                }
            }
            panic!("{needle:?} not found in render");
        };
        assert_eq!(fg_of("#42"), theme.ok_style().fg.unwrap());
        assert_eq!(fg_of("open"), theme.ok_style().fg.unwrap());
        assert_eq!(fg_of("feature"), theme.path_style().fg.unwrap());
        assert_eq!(fg_of("not shared"), theme.dim_style().fg.unwrap());
    }

    /// Build a list of shared workspaces with varying branch lengths / PR
    /// numbers, one live agent each, for layout assertions.
    fn layout_list() -> RemoteList {
        use crate::commands::shared::{SharedAgentRecord, SharedWorkspaceRecord};
        let mk = |branch: &str, num: Option<u32>, ws: &str| SharedWorkspaceRecord {
            repo: "repo".into(),
            workspace: ws.into(),
            branch: branch.into(),
            worktree_path: "/x".into(),
            shared: true,
            agents: vec![SharedAgentRecord {
                label: "claude".into(),
                agent: "claude".into(),
                tmux_session: Some(format!("wsx-{ws}")),
                alive: true,
            }],
            lifecycle: Some(crate::git::forge::BranchLifecycle::PrOpen),
            pr_number: num,
            tags: vec![],
            hidden: None,
            synced: false,
        };
        RemoteList {
            host_name: "mini".into(),
            dest: "mini:".into(),
            can_share: false,
            records: vec![
                mk("short", Some(42), "alpha"),
                mk("a-much-longer-branch-name", Some(2087), "beta"),
            ],
        }
    }

    #[test]
    fn prs_get_their_own_aligned_column_with_number_and_state() {
        use crate::git::forge::BranchLifecycle::{NoPr, PrMerged};
        let mut list = layout_list();
        list.records[1].lifecycle = Some(PrMerged);
        let mut none = list.records[0].clone();
        none.workspace = "gamma".into();
        none.lifecycle = Some(NoPr);
        none.pr_number = None;
        list.records.push(none);
        let lines = render_lines(&list, 90);
        let joined = lines.join("\n");
        let line = |ws: &str| lines.iter().find(|l| l.contains(ws)).unwrap();
        let col = |l: &str, needle: &str| l[..l.find(needle).unwrap()].chars().count();
        assert!(line("alpha").contains("#42 open"), "{joined}");
        assert!(line("beta").contains("#2087 merged"), "{joined}");
        assert_eq!(col(line("alpha"), "#42"), col(line("beta"), "#2087"));
        assert!(col(line("beta"), "#2087") > col(line("beta"), "a-much-longer-branch-name"));
        // A row with no PR leaves the cell blank and stays aligned.
        assert!(!line("gamma").contains('#'), "{joined}");
        assert_eq!(col(line("gamma"), "gamma"), col(line("alpha"), "alpha"));
    }

    #[test]
    fn a_narrow_panel_drops_the_pr_state_before_the_number() {
        let wide = render_lines(&layout_list(), 90).join("\n");
        assert!(wide.contains("#2087 open"), "{wide}");
        for width in 36..=90 {
            let text = render_lines(&layout_list(), width).join("\n");
            assert!(text.contains("#2087"), "width {width}:\n{text}");
            // The word goes whole, on every row, or not at all.
            assert_eq!(
                text.contains("#42 open"),
                text.contains("#2087 open"),
                "width {width}:\n{text}"
            );
            assert!(!text.contains("#42 o…"), "width {width}:\n{text}");
        }
    }

    #[test]
    fn no_pr_on_any_row_means_no_pr_column() {
        use crate::commands::shared::{SharedAgentRecord, SharedWorkspaceRecord};
        let list = RemoteList {
            host_name: "mini".into(),
            dest: "mini:".into(),
            can_share: false,
            records: vec![SharedWorkspaceRecord {
                repo: "repo".into(),
                workspace: "alpha".into(),
                branch: "feature".into(),
                worktree_path: "/x".into(),
                shared: true,
                agents: vec![SharedAgentRecord {
                    label: "claude".into(),
                    agent: "claude".into(),
                    tmux_session: Some("wsx-a".into()),
                    alive: true,
                }],
                lifecycle: None,
                pr_number: None,
                tags: vec![],
                hidden: None,
                synced: false,
            }],
        };
        let text = render_to_string(&list, usize::MAX, None);
        assert!(text.contains("feature"), "branch missing:\n{text}");
        assert!(
            !text.contains('#'),
            "no #num when pr_number is None:\n{text}"
        );
    }

    /// `tagged_layout_list` with `beta` hidden by `pr:merged` and a second
    /// repo after it.
    fn grouped_list() -> RemoteList {
        let mut l = tagged_layout_list();
        l.records[1].hidden = Some("pr:merged".into());
        let mut other = l.records[0].clone();
        other.repo = "backend".into();
        other.workspace = "api-fix".into();
        l.records.push(other);
        l
    }

    /// Render `list` at 72x14 with `expanded` and `selected`, one string per row.
    fn render_grouped(
        list: &RemoteList,
        expanded: &RemoteExpanded,
        selected: usize,
    ) -> Vec<String> {
        let theme = Theme::wsx();
        let mut term = Terminal::new(TestBackend::new(72, 14)).unwrap();
        term.draw(|f| {
            render_remote_workspace_list(
                f,
                f.area(),
                list,
                expanded,
                selected,
                None,
                &theme,
                false,
            );
        })
        .unwrap();
        let buf = term.backend().buffer();
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn rows_sit_under_repo_headers_with_hidden_groups_folded_like_the_dashboard() {
        let list = grouped_list();
        let lines = render_grouped(&list, &RemoteExpanded::new(), 1);
        let body: Vec<&str> = lines
            .iter()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty() && !l.starts_with("── "))
            .collect();
        assert!(body[0].starts_with("repo ─"), "{lines:#?}");
        assert!(body[1].contains("alpha"), "{lines:#?}");
        assert_eq!(body[2], "▸ ⎇ merged  ·  1 hidden", "{lines:#?}");
        assert!(body[3].starts_with("backend ─"), "{lines:#?}");
        assert!(body[4].contains("api-fix"), "{lines:#?}");
        assert!(
            !lines.join("\n").contains("beta"),
            "a folded group's rows stay hidden"
        );
        assert!(body[5].contains("h/l  fold"), "{lines:#?}");

        // Entry 1 is the group (headers aren't entries): it carries the
        // selection background.
        let theme = Theme::wsx();
        let mut term = Terminal::new(TestBackend::new(72, 14)).unwrap();
        term.draw(|f| {
            render_remote_workspace_list(
                f,
                f.area(),
                &list,
                &RemoteExpanded::new(),
                1,
                None,
                &theme,
                false,
            );
        })
        .unwrap();
        let buf = term.backend().buffer();
        let y = lines.iter().position(|l| l.contains("merged")).unwrap() as u16;
        let x = lines[y as usize]
            .find('▸')
            .map(|b| lines[y as usize][..b].chars().count())
            .unwrap() as u16;
        assert_eq!(buf[(x, y)].style().bg, theme.selected_bg_style().bg);
    }

    #[test]
    fn opening_a_group_lists_its_rows_without_moving_the_columns() {
        let list = grouped_list();
        let folded = render_grouped(&list, &RemoteExpanded::new(), 0);
        let open: RemoteExpanded = [("mini:".into(), "repo".into(), "pr:merged".into())].into();
        let opened = render_grouped(&list, &open, 0);
        let joined = opened.join("\n");
        assert!(joined.contains("▾ ⎇ merged  ·  1 hidden"), "{joined}");
        let line = |lines: &[String], needle: &str| {
            lines.iter().find(|l| l.contains(needle)).cloned().unwrap()
        };
        let beta = line(&opened, "beta");
        assert!(
            opened.iter().position(|l| l.contains("beta"))
                > opened.iter().position(|l| l.contains("merged")),
            "the group's rows follow it:\n{joined}"
        );
        let col = |l: &str, needle: &str| l[..l.find(needle).unwrap()].chars().count();
        assert_eq!(col(&line(&folded, "alpha"), "alpha"), col(&beta, "beta"));
        assert_eq!(line(&folded, "alpha"), line(&opened, "alpha"));

        // The group's header lines up with the ungrouped rows, and its own
        // rows step in from both.
        let alpha = line(&opened, "alpha");
        assert_eq!(
            col(&line(&opened, "merged"), "▾"),
            col(&alpha, "claude"),
            "{joined}"
        );
        assert_eq!(
            col(&beta, "claude"),
            col(&alpha, "claude") + GROUP_INDENT,
            "{joined}"
        );
        // The branch column doesn't step in with them.
        assert_eq!(col(&beta, "⎇"), col(&alpha, "⎇"), "{joined}");
    }

    #[test]
    fn each_column_has_its_own_color() {
        let mut list = tagged_layout_list();
        for r in &mut list.records {
            r.lifecycle = None;
        }
        list.can_share = true;
        list.records[1].agents[0].alive = false;
        for theme in [Theme::wsx(), Theme::ansi(), Theme::jellybeans()] {
            let mut term = Terminal::new(TestBackend::new(90, 14)).unwrap();
            term.draw(|f| {
                render_remote_workspace_list(
                    f,
                    f.area(),
                    &list,
                    &Default::default(),
                    usize::MAX,
                    None,
                    &theme,
                    false,
                );
            })
            .unwrap();
            let buf = term.backend().buffer();
            let style_of = |needle: &str| {
                (0..buf.area.height)
                    .find_map(|y| {
                        let line: String =
                            (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
                        line.find(needle)
                            .map(|b| buf[(line[..b].chars().count() as u16, y)].style())
                    })
                    .unwrap_or_else(|| panic!("{needle:?} not drawn"))
            };
            let live = [
                style_of("claude").fg,
                style_of("short").fg,
                style_of("alpha").fg,
                style_of("#infra").fg,
            ];
            for (i, a) in live.iter().enumerate() {
                assert!(!live[i + 1..].contains(a), "{live:?}");
            }
            // A stopped row stands out by its state, and keeps the rest.
            assert_eq!(style_of("stopped").fg, theme.warn_style().fg);
            assert_eq!(style_of("a-much-longer").fg, style_of("short").fg);
            assert_eq!(style_of("beta").fg, style_of("alpha").fg);
            assert!(style_of("alpha").add_modifier.contains(Modifier::BOLD));
            assert!(!style_of("beta").add_modifier.contains(Modifier::BOLD));
        }
    }

    #[test]
    fn the_selected_row_scrolls_into_view_when_the_list_outgrows_the_panel() {
        let mut list = layout_list();
        let base = list.records[0].clone();
        list.records = (0..20)
            .map(|n| {
                let mut r = base.clone();
                r.workspace = format!("ws{n:02}");
                r
            })
            .collect();
        let theme = Theme::wsx();
        let mut term = Terminal::new(TestBackend::new(72, 10)).unwrap();
        term.draw(|f| {
            render_remote_workspace_list(
                f,
                f.area(),
                &list,
                &RemoteExpanded::new(),
                19,
                None,
                &theme,
                false,
            );
        })
        .unwrap();
        let buf = term.backend().buffer();
        let text: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    + "\n"
            })
            .collect();
        assert!(text.contains("ws19"), "{text}");
        assert!(!text.contains("ws00"), "{text}");
    }

    #[test]
    fn a_host_without_hide_rules_offers_no_fold_keys() {
        let lines = render_grouped(&tagged_layout_list(), &RemoteExpanded::new(), 0);
        assert!(!lines.join("\n").contains("fold"));
    }

    /// `layout_list` with tags on both rows, of different total widths.
    fn tagged_layout_list() -> RemoteList {
        let mut list = layout_list();
        list.records[0].tags = vec!["infra".into(), "wip".into()];
        list.records[1].tags = vec!["x".into()];
        list
    }

    /// Render `list` at `width` cells, unselected, one string per row.
    fn render_lines(list: &RemoteList, width: u16) -> Vec<String> {
        let theme = Theme::wsx();
        let mut term = Terminal::new(TestBackend::new(width, 12)).unwrap();
        term.draw(|f| {
            render_remote_workspace_list(
                f,
                f.area(),
                list,
                &Default::default(),
                usize::MAX,
                None,
                &theme,
                false,
            );
        })
        .unwrap();
        let buf = term.backend().buffer();
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn tags_get_their_own_aligned_column_after_the_workspace() {
        let list = tagged_layout_list();
        let theme = Theme::wsx();
        let mut term = Terminal::new(TestBackend::new(80, 20)).unwrap();
        term.draw(|f| {
            render_remote_workspace_list(
                f,
                f.area(),
                &list,
                &Default::default(),
                0,
                None,
                &theme,
                false,
            );
        })
        .unwrap();
        let buf = term.backend().buffer();
        let find = |needle: &str| {
            (0..buf.area.height)
                .find_map(|y| {
                    let line: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
                    line.find(needle)
                        .map(|col| (line[..col].chars().count() as u16, y))
                })
                .unwrap_or_else(|| panic!("{needle:?} not drawn"))
        };
        let (infra_x, y) = find("#infra #wip");
        let (x_x, _) = find("#x");
        assert_eq!(infra_x, x_x, "tags column not aligned");
        // The column sits past the workspace one, not inside the branch cell.
        assert!(infra_x > find("alpha").0);
        let cell = &buf[(infra_x, y)];
        assert_eq!(cell.style().fg, theme.md_code_style().fg);
        // Selected row: the tags take the selection bg like every other span.
        assert_eq!(cell.style().bg, theme.selected_bg_style().bg);
    }

    #[test]
    fn no_tags_on_any_row_means_no_tags_column() {
        // An untagged host lays out exactly as before tags existed: each row
        // ends at its workspace cell, with nothing reserved after it.
        let lines = render_lines(&layout_list(), 80);
        for ws in ["alpha", "beta"] {
            let line = lines.iter().find(|l| l.contains(ws)).unwrap();
            let end = line.find(ws).unwrap() + ws.len();
            let tail = line[end..].trim_end_matches(['│', ' ']);
            assert!(tail.is_empty(), "unexpected cells after {ws}: {line}");
        }
    }

    #[test]
    fn remote_tags_are_sanitized_and_measured_in_cells() {
        // A host's tags arrive unvalidated: control characters must not reach
        // the terminal, and wide tags must not push the column out of line.
        let mut list = tagged_layout_list();
        list.records[0].tags = vec!["a\x1b[2J".into(), "タグ".into()];
        let lines = render_lines(&list, 80);
        let joined = lines.join("\n");
        assert!(!joined.contains('\x1b'), "{joined}");
        let r1 = lines.iter().find(|l| l.contains("alpha")).unwrap();
        let r2 = lines.iter().find(|l| l.contains("beta")).unwrap();
        assert!(r1.contains("#a"), "{joined}");
        let col = |l: &str, needle: &str| l[..l.find(needle).unwrap()].chars().count();
        assert_eq!(col(r1, "#a"), col(r2, "#x"), "{joined}");
    }

    #[test]
    fn many_tags_collapse_within_the_capped_column() {
        // Tags past the column's cap collapse to `+N` rather than cut the
        // workspace column or another row's branch name.
        let mut list = tagged_layout_list();
        list.records[0].tags = (1..=9).map(|n| format!("tag-number-{n}")).collect();
        let text = render_to_string(&list, usize::MAX, None);
        assert!(text.contains("#tag-number-1"), "{text}");
        assert!(text.contains(" +"), "overflow count missing:\n{text}");
        assert!(text.contains("a-much-longer-branch-name"), "{text}");
        let lines: Vec<&str> = text.lines().collect();
        let r1 = lines.iter().find(|l| l.contains("alpha")).unwrap();
        let r2 = lines.iter().find(|l| l.contains("beta")).unwrap();
        assert_eq!(r1.find("alpha"), r2.find("beta"), "{text}");
        assert_eq!(r1.find("#tag-number-1"), r2.find("#x"), "{text}");
    }

    #[test]
    fn tags_give_way_first_on_a_narrow_panel() {
        // Squeezed out entirely, the tags column takes its gap with it: the
        // other columns lay out exactly as they would with no tags at all.
        let narrow = 44;
        assert_eq!(
            render_lines(&tagged_layout_list(), narrow),
            render_lines(&layout_list(), narrow)
        );
        // Each panel width shrinks the tags before anything else: while the
        // workspace column is cut, no tag is drawn.
        for width in 44..=80 {
            let lines = render_lines(&tagged_layout_list(), width);
            let joined = lines.join("\n");
            if !joined.contains("alpha") {
                assert!(!joined.contains("#infra"), "width {width}:\n{joined}");
            }
        }
    }

    #[test]
    fn columns_align_across_rows() {
        // Despite different branch lengths, the branch column and the
        // repo/workspace column must start at the same x on every row.
        let text = render_to_string(&layout_list(), usize::MAX, None);
        let lines: Vec<&str> = text.lines().collect();
        let r1 = lines.iter().find(|l| l.contains("alpha")).unwrap();
        let r2 = lines.iter().find(|l| l.contains("beta")).unwrap();
        // Branch column (glyph is ⎇ in plain-font render) aligns.
        assert_eq!(
            r1.find('\u{2387}'),
            r2.find('\u{2387}'),
            "branch column not aligned:\n{text}"
        );
        // Workspace column aligns.
        assert_eq!(
            r1.find("alpha"),
            r2.find("beta"),
            "workspace column not aligned:\n{text}"
        );
    }

    #[test]
    fn wide_names_under_the_caps_get_columns_that_show_them_whole() {
        // Each name is 6 chars but 12 cells: columns sized in chars would
        // cut every one of them with `…` despite the room.
        let list = RemoteList {
            host_name: "mini".into(),
            dest: "mini:".into(),
            can_share: false,
            records: vec![SharedWorkspaceRecord {
                repo: "倉庫".into(),
                workspace: "作業スペース".into(),
                branch: "機能ブランチ".into(),
                worktree_path: "/x".into(),
                shared: true,
                agents: vec![SharedAgentRecord {
                    label: "エージェント".into(),
                    agent: "claude".into(),
                    tmux_session: Some("wsx-a".into()),
                    alive: true,
                }],
                lifecycle: None,
                pr_number: None,
                tags: vec![],
                hidden: None,
                synced: false,
            }],
        };
        let theme = Theme::wsx();
        let mut term = Terminal::new(TestBackend::new(80, 12)).unwrap();
        term.draw(|f| {
            render_remote_workspace_list(
                f,
                f.area(),
                &list,
                &Default::default(),
                usize::MAX,
                None,
                &theme,
                false,
            );
        })
        .unwrap();
        let buf = term.backend().buffer();
        // Read each row as drawn: a wide char also covers the cell after it.
        let text = (0..buf.area.height)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < buf.area.width {
                    let symbol = buf[(x, y)].symbol();
                    row.push_str(symbol);
                    x += display_width(symbol).max(1) as u16;
                }
                row
            })
            .collect::<Vec<_>>()
            .join("\n");
        for name in ["エージェント", "機能ブランチ", "作業スペース", " 倉庫 ─"]
        {
            assert!(text.contains(name), "{name} cut short:\n{text}");
        }
    }

    #[test]
    fn fit_columns_passes_through_when_it_fits() {
        // Wide budget: desired widths are returned unchanged.
        assert_eq!(fit_columns(100, [6, 33, 10, 12]), [6, 33, 10, 12]);
    }

    #[test]
    fn fit_columns_sacrifices_tags_ws_branch_then_agent_and_always_fits() {
        // Progressively tighter budgets. The sum must never exceed the budget,
        // and columns shrink in order: tags (to nothing), ws, branch, agent.
        for budget in 0..=70 {
            let [a, b, w, t] = fit_columns(budget, [6, 33, 10, 12]);
            assert!(
                a + b + w + t <= budget,
                "overflow at budget={budget}: {a}+{b}+{w}+{t}"
            );
            if w < 10 {
                assert_eq!(t, 0, "ws shrank before tags at budget={budget}");
            }
            if b < 33 {
                assert!(w <= 4, "branch shrank before ws at budget={budget}: w={w}");
            }
            if a < 6 {
                // agent only shrinks after branch has hit its floor (6).
                assert!(
                    b <= 6,
                    "agent shrank before branch at budget={budget}: b={b}"
                );
            }
        }
        // Tags have no floor: they vanish before ws loses a cell.
        assert_eq!(fit_columns(49, [6, 33, 10, 12]), [6, 33, 10, 0]);
    }

    #[test]
    fn narrow_panel_keeps_pr_number_and_does_not_overflow() {
        // At a tight width the branch name truncates but the PR
        // number survives, and no row overflows the panel (which would clip).
        let list = layout_list();
        let theme = Theme::wsx();
        let width: u16 = 44;
        let mut term = Terminal::new(TestBackend::new(width, 12)).unwrap();
        term.draw(|f| {
            render_remote_workspace_list(
                f,
                f.area(),
                &list,
                &Default::default(),
                usize::MAX,
                None,
                &theme,
                false,
            );
        })
        .unwrap();
        let buf = term.backend().buffer();
        let lines: Vec<String> = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect();
        let joined = lines.join("\n");
        // The PR number is preserved despite the tight width (the branch
        // *name* truncates instead).
        assert!(joined.contains("#42"), "pr #42 dropped:\n{joined}");
        assert!(joined.contains("#2087"), "pr #2087 dropped:\n{joined}");
        // The workspace column is the rightmost and the first thing an
        // overflowing row would clip; its (truncated) presence proves the row
        // fits and `fit_columns` shrank rather than letting Ratatui clip.
        assert!(
            joined.contains("alp"),
            "workspace column clipped off a too-wide row:\n{joined}"
        );
    }
}
