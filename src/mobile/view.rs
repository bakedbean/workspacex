//! Drawing `wsx mobile`: narrow-first layouts with two-line rows and a bar
//! of tappable buttons, built for a phone terminal in portrait. Every
//! tappable thing records its rect in `Mobile::hits`.

use super::data::WorkspaceRow;
use super::state::{Entry, Hit, KEY_BUTTONS, Mobile, NewField, Screen};
use crate::activity::events::EventKind;
use crate::data::store::{ReportedState, ReportedStatus};
use crate::ui::text::{display_width, truncate};
use crate::ui::theme::Theme;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};

/// Everything the view needs besides the state.
pub struct Ctx<'a> {
    pub theme: &'a Theme,
    pub host: &'a str,
    pub now_ms: i64,
    /// The detail modules a workspace page draws under its rows.
    pub registry: &'a crate::ui::detail_modules::Registry,
}

pub fn draw(m: &mut Mobile, f: &mut Frame, cx: &Ctx<'_>) {
    m.hits.clear();
    let area = f.area();
    if area.height < 4 || area.width < 16 {
        f.render_widget(Paragraph::new("wsx: too small"), area);
        return;
    }
    let header = Rect { height: 1, ..area };
    let body = Rect {
        y: area.y + 1,
        height: area.height - 1,
        ..area
    };
    match m.screen {
        Screen::Repos => {
            draw_header(m, f, header, cx, &format!("wsx · {}", cx.host), false);
            draw_repos(m, f, body, cx);
        }
        Screen::Workspaces(r) => {
            let title = m.snap.repo(r).map(|r| r.name.clone()).unwrap_or_default();
            draw_header(m, f, header, cx, &title, true);
            draw_workspaces(m, f, body, cx, r);
        }
        Screen::Chat(ws) => {
            let title = m
                .snap
                .workspace(ws)
                .map(|w| format!("{}/{}", w.repo, w.slug))
                .unwrap_or_default();
            draw_header(m, f, header, cx, &title, true);
            draw_chat(m, f, body, cx, ws);
        }
        Screen::NewWorkspace(r) => {
            let title = m
                .snap
                .repo(r)
                .map(|r| format!("new in {}", r.name))
                .unwrap_or_default();
            draw_header(m, f, header, cx, &title, true);
            draw_new(m, f, body, cx);
        }
    }
}

fn draw_header(m: &mut Mobile, f: &mut Frame, area: Rect, cx: &Ctx<'_>, title: &str, back: bool) {
    let style = cx.theme.header_style().add_modifier(Modifier::REVERSED);
    let warn = match m.snap.dashboard {
        crate::app::ipc::DashboardCaps::None => Some(" no dashboard "),
        crate::app::ipc::DashboardCaps::Outdated => Some(" old dashboard "),
        crate::app::ipc::DashboardCaps::Delivery => None,
    };
    let lead = if back { "‹ " } else { " " };
    let room = (area.width as usize).saturating_sub(lead.len() + warn.map_or(0, str::len));
    let mut spans = vec![Span::styled(
        format!("{lead}{}", truncate(title, room)),
        style,
    )];
    let used = display_width(&format!("{lead}{}", truncate(title, room)));
    let pad = (area.width as usize).saturating_sub(used + warn.map_or(0, display_width));
    spans.push(Span::styled(" ".repeat(pad), style));
    if let Some(w) = warn {
        spans.push(Span::styled(
            w,
            cx.theme.err_style().add_modifier(Modifier::REVERSED),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
    if back {
        m.hits.push((area, Hit::Back));
    }
}

/// Glyph and style for a workspace's reported state.
fn state_mark(s: Option<&ReportedStatus>, theme: &Theme) -> (&'static str, Style, &'static str) {
    match s.map(|s| s.state) {
        Some(ReportedState::Blocked) => ("!", theme.attention_style(), "blocked"),
        Some(ReportedState::Working) => ("●", theme.ok_style(), "working"),
        Some(ReportedState::Busy) => ("◐", theme.ok_style(), "busy"),
        Some(ReportedState::Waiting) => ("…", theme.warn_style(), "waiting"),
        Some(ReportedState::Done) => ("✓", theme.dim_style(), "done"),
        None => ("·", theme.dim_style(), "idle"),
    }
}

/// Rows of `rows_each` lines from `first` that fit in `height`, keeping
/// `cursor` on screen.
fn window(len: usize, cursor: usize, height: usize, rows_each: usize) -> (usize, usize) {
    let fit = (height / rows_each).max(1);
    let first = cursor.saturating_sub(fit - 1).min(len.saturating_sub(fit));
    (first, (first + fit).min(len))
}

/// `▾ Open · 3 · ! 1 blocked` in the section's dashboard colour.
fn section_line(
    section: crate::ui::dashboard::FocusSection,
    count: usize,
    blocked: usize,
    folded: bool,
    theme: &Theme,
) -> Line<'static> {
    let color = Style::default().fg(crate::ui::dashboard::section_color(section, theme));
    let mut spans = vec![
        Span::styled(
            format!(" {} ", if folded { '▸' } else { '▾' }),
            theme.dim_style(),
        ),
        Span::styled(
            format!("{} · {count}", section.label()),
            color.add_modifier(Modifier::BOLD),
        ),
    ];
    if blocked > 0 {
        spans.push(Span::styled(" · ", color));
        spans.push(Span::styled(
            format!("! {blocked} blocked"),
            theme.attention_style(),
        ));
    }
    Line::from(spans)
}

/// Split `area` into a body and a bottom strip `n` rows tall.
fn split_bottom(area: Rect, n: u16) -> (Rect, Rect) {
    let n = n.min(area.height);
    (
        Rect {
            height: area.height - n,
            ..area
        },
        Rect {
            y: area.y + area.height - n,
            height: n,
            ..area
        },
    )
}

/// A row of chip buttons, left to right, recording each as a tap target.
fn draw_buttons(
    m: &mut Mobile,
    f: &mut Frame,
    area: Rect,
    theme: &Theme,
    items: &[(String, Hit, bool)],
) {
    for (r, row) in button_rows(items, area.width).into_iter().enumerate() {
        let y = area.y + r as u16;
        if y >= area.y + area.height {
            break;
        }
        let mut x = area.x;
        let mut spans = Vec::new();
        for i in row {
            let (label, hit, active) = &items[i];
            let text = format!(" {label} ");
            let w = display_width(&text) as u16;
            let style = if *active {
                theme.selected_style().add_modifier(Modifier::REVERSED)
            } else {
                theme.chip_bg_style()
            };
            spans.push(Span::styled(text, style));
            spans.push(Span::raw(" "));
            m.hits.push((
                Rect {
                    x,
                    y,
                    width: w.min(area.width),
                    height: 1,
                },
                hit.clone(),
            ));
            x += w + 1;
        }
        f.render_widget(
            Paragraph::new(Line::from(spans)),
            Rect {
                y,
                height: 1,
                ..area
            },
        );
    }
}

/// Lay buttons out left to right, wrapping onto another row rather than
/// dropping one: on a narrow phone a button that isn't drawn can't be
/// tapped, and touch may be the only input.
fn button_rows(items: &[(String, Hit, bool)], width: u16) -> Vec<Vec<usize>> {
    let mut rows: Vec<Vec<usize>> = vec![Vec::new()];
    let mut x = 0u16;
    for (i, (label, _, _)) in items.iter().enumerate() {
        let w = display_width(label) as u16 + 2;
        if x > 0 && x + w > width {
            rows.push(Vec::new());
            x = 0;
        }
        rows.last_mut().expect("never empty").push(i);
        x += w + 1;
    }
    rows
}

fn toast_line(m: &Mobile, theme: &Theme) -> Option<Line<'static>> {
    m.toast
        .as_ref()
        .map(|t| Line::from(Span::styled(format!(" {t}"), theme.warn_style())))
}

fn draw_repos(m: &mut Mobile, f: &mut Frame, area: Rect, cx: &Ctx<'_>) {
    let theme = cx.theme;
    let (list, foot) = split_bottom(area, 2);
    if m.snap.repos.is_empty() {
        f.render_widget(
            Paragraph::new(vec![
                Line::raw(""),
                Line::styled(" No repos yet. Add one with", theme.dim_style()),
                Line::styled(" wsx repo add <path>", theme.dim_style()),
            ]),
            list,
        );
    }
    let (first, end) = window(m.snap.repos.len(), m.repo_cursor, list.height as usize, 2);
    let width = list.width as usize;
    for (n, i) in (first..end).enumerate() {
        let r = m.snap.repos[i].clone();
        let rect = Rect {
            y: list.y + (n as u16) * 2,
            height: 2,
            ..list
        };
        let mut badges = Vec::new();
        if r.blocked > 0 {
            badges.push(Span::styled(
                format!("!{} ", r.blocked),
                theme.attention_style(),
            ));
        }
        if r.working > 0 {
            badges.push(Span::styled(format!("●{} ", r.working), theme.ok_style()));
        }
        let badge_w: usize = badges.iter().map(|s| display_width(&s.content)).sum();
        let label = format!(" {} {}", i + 1, r.name);
        let name = truncate(&label, width.saturating_sub(badge_w + 1));
        let pad = width.saturating_sub(display_width(&name) + badge_w);
        let mut l1 = vec![
            Span::styled(name, theme.header_style()),
            Span::raw(" ".repeat(pad)),
        ];
        l1.extend(badges);
        let l2 = Line::styled(
            format!(
                "   {} workspace{}",
                r.workspaces,
                if r.workspaces == 1 { "" } else { "s" }
            ),
            theme.dim_style(),
        );
        let mut p = Paragraph::new(vec![Line::from(l1), l2]);
        if i == m.repo_cursor {
            p = p.style(theme.selected_bg_style());
        }
        f.render_widget(p, rect);
        m.hits.push((rect, Hit::Row(i)));
    }
    let (t, b) = split_bottom(foot, 1);
    if let Some(l) = toast_line(m, theme) {
        f.render_widget(Paragraph::new(l), t);
    }
    f.render_widget(
        Paragraph::new(Line::styled(" tap/⏎ open · ↑↓ · q quit", theme.dim_style())),
        b,
    );
}

fn draw_workspaces(
    m: &mut Mobile,
    f: &mut Frame,
    area: Rect,
    cx: &Ctx<'_>,
    repo: crate::data::store::RepoId,
) {
    let theme = cx.theme;
    let (list, foot) = split_bottom(area, 2);
    let entries = m.entries(repo);
    if entries.is_empty() {
        f.render_widget(
            Paragraph::new(vec![
                Line::raw(""),
                Line::styled(" No workspaces. Tap + new to start one.", theme.dim_style()),
            ]),
            list,
        );
    }
    // The page: every row (headers after the first get a blank row above;
    // workspaces under one are indented), then the selected workspace's
    // detail modules. Drawn whole off screen, shown scrolled by line.
    let header = |e: &Entry| !matches!(e, Entry::Workspace(_));
    let gaps: Vec<u16> = (0..entries.len())
        .map(|i| u16::from(i > 0 && header(&entries[i])))
        .collect();
    let heights: Vec<u16> = entries
        .iter()
        .zip(&gaps)
        .map(|(e, g)| if header(e) { 1 } else { 2 } + *g)
        .collect();
    let detail =
        m.selected_workspace()
            .map(|ws| match m.detail.as_ref().filter(|d| d.id() == ws) {
                Some(d) => d.render(cx.registry, list.width, cx.now_ms, theme),
                None => {
                    let mut b = Buffer::empty(Rect::new(0, 0, list.width, 1));
                    Paragraph::new(Line::styled(" loading…", theme.dim_style()))
                        .render(b.area, &mut b);
                    b
                }
            });
    let rows_height: u16 = heights.iter().fold(0, |a, h| a.saturating_add(*h));
    // A blank line between the rows and the modules.
    let detail_height = detail
        .as_ref()
        .filter(|b| b.area.height > 0)
        .map_or(0, |b| b.area.height.saturating_add(1));
    let mut page = Buffer::empty(Rect::new(
        0,
        0,
        list.width,
        rows_height.saturating_add(detail_height),
    ));
    let width = list.width as usize;
    let mut rows: Vec<(Rect, usize)> = Vec::with_capacity(entries.len());
    let mut y = 0u16;
    for (i, entry) in entries.iter().enumerate() {
        let rect = Rect {
            x: 0,
            y: y + gaps[i],
            width: list.width,
            height: heights[i] - gaps[i],
        };
        y = rect.y + rect.height;
        let indent = entries[..i].iter().any(header);
        let lines = match entry {
            Entry::Section {
                section,
                count,
                blocked,
                folded,
            } => vec![section_line(*section, *count, *blocked, *folded, theme)],
            Entry::Group {
                rule,
                count,
                expanded,
            } => vec![crate::ui::dashboard::hidden::group_line(
                rule, *expanded, *count, None, false, theme,
            )],
            Entry::Workspace(id) => match m.snap.workspace(*id) {
                Some(w) => workspace_lines(w, width, indent, cx),
                None => continue,
            },
        };
        let mut p = Paragraph::new(lines);
        if i == m.ws_cursor {
            p = p.style(theme.selected_bg_style());
        }
        p.render(rect, &mut page);
        rows.push((rect, i));
    }
    if let Some(d) = detail.filter(|_| detail_height > 0) {
        blit(&d, 0, &mut page, rows_height + 1, d.area.height);
    }

    let view = list.height;
    m.page_max = usize::from(page.area.height.saturating_sub(view));
    if m.follow_cursor {
        if let Some((r, _)) = rows.iter().find(|(_, i)| *i == m.ws_cursor) {
            // A header right above the cursor comes into view with it.
            let top = usize::from(r.y.saturating_sub(u16::from(
                m.ws_cursor > 0 && header(&entries[m.ws_cursor - 1]),
            )));
            let bottom = usize::from(r.y + r.height);
            if top < m.page_scroll {
                m.page_scroll = top;
            } else if bottom > m.page_scroll + usize::from(view) {
                m.page_scroll = bottom - usize::from(view);
            }
        }
        m.follow_cursor = false;
    }
    m.page_scroll = m.page_scroll.min(m.page_max);
    let scroll = m.page_scroll as u16;
    let shown = view.min(page.area.height.saturating_sub(scroll));
    blit(&page, scroll, f.buffer_mut(), list.y, shown);
    // Each row's tap target, clipped to what shows.
    for (r, i) in rows {
        let top = r.y.max(scroll);
        let bottom = (r.y + r.height).min(scroll + shown);
        if top < bottom {
            let rect = Rect {
                x: list.x,
                y: list.y + top - scroll,
                width: list.width,
                height: bottom - top,
            };
            m.hits.push((rect, Hit::Row(i)));
        }
    }
    let (t, b) = split_bottom(foot, 1);
    if let Some(l) = toast_line(m, theme) {
        f.render_widget(Paragraph::new(l), t);
    }
    draw_buttons(
        m,
        f,
        b,
        theme,
        &[
            ("‹ back".into(), Hit::Back, false),
            ("+ new".into(), Hit::NewWorkspace, false),
        ],
    );
}

/// Copy `rows` lines of `src` from line `from` into `dst` from line `to`,
/// left-aligned at `dst`'s left edge, clipped to both.
fn blit(src: &Buffer, from: u16, dst: &mut Buffer, to: u16, rows: u16) {
    let width = src.area.width.min(dst.area.width);
    for dy in 0..rows {
        for dx in 0..width {
            let (Some(sy), Some(ty)) = (
                src.area.y.checked_add(from).and_then(|y| y.checked_add(dy)),
                to.checked_add(dy),
            ) else {
                return;
            };
            let (sx, tx) = (src.area.x + dx, dst.area.x + dx);
            if let (Some(cell), Some(out)) = (src.cell((sx, sy)), dst.cell_mut((tx, ty))) {
                *out = cell.clone();
            }
        }
    }
}

/// A workspace's two lines: state glyph, name and age; then its message or
/// recap, PR and agent count. `indent` shifts both under a group header.
fn workspace_lines(
    w: &WorkspaceRow,
    width: usize,
    indent: bool,
    cx: &Ctx<'_>,
) -> Vec<Line<'static>> {
    let pre = if indent { "  " } else { "" };
    let theme = cx.theme;
    let (glyph, style, _) = state_mark(w.status.as_ref(), theme);
    let age = w
        .status
        .as_ref()
        .map(|s| crate::util::time::format_age(cx.now_ms - s.reported_at))
        .unwrap_or_default();
    let lead = format!("{pre} {glyph} ");
    let name = truncate(
        &w.slug,
        width.saturating_sub(display_width(&lead) + age.len() + 1),
    );
    let pad = width.saturating_sub(display_width(&lead) + display_width(&name) + age.len());
    let l1 = Line::from(vec![
        Span::styled(lead, style),
        Span::styled(name, theme.header_style()),
        Span::raw(" ".repeat(pad)),
        Span::styled(age, theme.dim_style()),
    ]);
    let mut detail = Vec::new();
    if let Some(msg) = w
        .status
        .as_ref()
        .and_then(|s| s.message.clone())
        .or_else(|| w.recap.clone())
    {
        detail.push(msg);
    }
    if let Some((state, num)) = w.pr.as_ref().filter(|(s, _)| s != "no_pr") {
        detail.push(match num {
            Some(n) => format!("#{n} {state}"),
            None => state.clone(),
        });
    }
    if w.agents.len() > 1 {
        detail.push(format!("{} agents", w.agents.len()));
    }
    let l2 = Line::styled(
        truncate(&format!("{pre}   {}", detail.join(" · ")), width),
        theme.dim_style(),
    );
    vec![l1, l2]
}

/// Hard-wrap `s` to `width` columns, keeping blank lines.
fn hard_wrap(s: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    for raw in s.split('\n') {
        let mut cur = String::new();
        let mut w = 0;
        for ch in raw.chars() {
            let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            if w + cw > width {
                out.push(std::mem::take(&mut cur));
                w = 0;
            }
            cur.push(ch);
            w += cw;
        }
        out.push(cur);
    }
    out
}

/// The transcript as lines, oldest first.
fn chat_lines(
    m: &Mobile,
    width: u16,
    theme: &Theme,
    agent_label: &str,
    now_ms: i64,
    status: Option<&ReportedStatus>,
) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    let feed = &m.feed;
    let last_text = feed
        .events
        .iter()
        .rposition(|e| e.kind == EventKind::AssistantText);
    let mut prev: Option<EventKind> = None;
    let w = width as usize;
    for (i, e) in feed.events.iter().enumerate() {
        match e.kind {
            EventKind::UserMessage => {
                out.push(Line::raw(""));
                out.push(Line::styled(
                    "▌you",
                    theme.model_style().add_modifier(Modifier::BOLD),
                ));
                let text = e.display.strip_prefix("user: ").unwrap_or(&e.display);
                let text = crate::activity::prompt_text::strip_pasted_content(text);
                for l in hard_wrap(&text, w) {
                    out.push(Line::styled(l, theme.model_style()));
                }
            }
            EventKind::AssistantText => {
                if prev != Some(EventKind::AssistantText)
                    && prev != Some(EventKind::AssistantToolUse)
                {
                    out.push(Line::raw(""));
                    out.push(Line::styled(
                        format!("▌{agent_label}"),
                        theme.header_style(),
                    ));
                }
                let full = (Some(i) == last_text)
                    .then(|| feed.last_assistant_text.clone())
                    .flatten();
                let text = full.as_deref().unwrap_or(&e.display);
                out.extend(crate::ui::detail_modules::markdown::render(
                    text, width, theme,
                ));
            }
            EventKind::AssistantToolUse => {
                if prev.is_none() || prev == Some(EventKind::UserMessage) {
                    out.push(Line::raw(""));
                    out.push(Line::styled(
                        format!("▌{agent_label}"),
                        theme.header_style(),
                    ));
                }
                out.push(Line::styled(
                    truncate(&format!(" · {}", e.display), w),
                    theme.dim_style(),
                ));
            }
            EventKind::Other => continue,
        }
        prev = Some(e.kind);
    }
    if feed.events.is_empty() {
        out.push(Line::styled(
            if feed.missing {
                " No transcript yet. Send a message to start."
            } else {
                " loading…"
            },
            theme.dim_style(),
        ));
    }
    if let Some(a) = &feed.current_action {
        out.push(Line::styled(
            truncate(&format!(" … {a}"), w),
            theme.dim_style().add_modifier(Modifier::ITALIC),
        ));
    }
    // A long-running command looks like a hanging tool call too; only call
    // it a permission prompt once the agent stopped reporting progress.
    let moving =
        status.is_some_and(|s| matches!(s.state, ReportedState::Working | ReportedState::Busy));
    let permission = feed.pending_permission(now_ms).filter(|_| !moving);
    if let (None, Some(tool)) = (&feed.pending_question, permission) {
        out.push(Line::raw(""));
        out.push(Line::styled(
            truncate(&format!("? may be waiting for permission: {tool}"), w),
            theme.attention_style(),
        ));
        out.push(Line::styled(
            " tap screen to see it, keys to answer",
            theme.dim_style(),
        ));
    }
    if let Some(q) = &feed.pending_question {
        out.push(Line::raw(""));
        out.push(Line::styled(
            "? the agent is asking",
            theme.attention_style(),
        ));
        for l in hard_wrap(q, w) {
            out.push(Line::styled(l, theme.attention_style()));
        }
        out.push(Line::styled(
            " tap keys to answer with 1/2/3, ↑↓, ⏎",
            theme.dim_style(),
        ));
    }
    for q in &m.queued {
        out.push(Line::raw(""));
        let (label, style) = match &q.drop_reason {
            Some(reason) => (format!("✗ not delivered: {reason}"), theme.err_style()),
            None => ("▌you · queued".to_string(), theme.dim_style()),
        };
        out.push(Line::styled(truncate(&label, w), style));
        if q.delivery == crate::data::messages::Delivery::Keys {
            out.push(Line::styled(
                format!(" keys {}", printable_keys(&q.body)),
                theme.dim_style(),
            ));
        } else {
            for l in hard_wrap(&q.body, w) {
                out.push(Line::styled(l, theme.dim_style()));
            }
        }
    }
    out
}

/// Keystrokes as their button labels, for the queued list.
fn printable_keys(bytes: &str) -> String {
    KEY_BUTTONS
        .iter()
        .find(|(_, b)| *b == bytes)
        .map(|(l, _)| (*l).to_string())
        .unwrap_or_else(|| bytes.escape_debug().to_string())
}

fn screen_lines(m: &Mobile, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    match &m.screen_text {
        Some(s) => {
            let trimmed: Vec<&str> = s.lines().map(str::trim_end).collect();
            let end = trimmed
                .iter()
                .rposition(|l| !l.is_empty())
                .map_or(0, |i| i + 1);
            trimmed[..end]
                .iter()
                .flat_map(|l| hard_wrap(l, width as usize))
                .map(Line::raw)
                .collect()
        }
        None => vec![
            Line::styled(" The agent's screen is only reachable", theme.dim_style()),
            Line::styled(" for a tmux-shared workspace with a", theme.dim_style()),
            Line::styled(" live agent. Share it with", theme.dim_style()),
            Line::styled(" wsx workspace share <repo> <slug>", theme.dim_style()),
        ],
    }
}

fn draw_chat(
    m: &mut Mobile,
    f: &mut Frame,
    area: Rect,
    cx: &Ctx<'_>,
    ws: crate::data::store::WorkspaceId,
) {
    let theme = cx.theme;
    let Some(row) = m.snap.workspace(ws).cloned() else {
        return;
    };
    let agent = row.agents.iter().find(|a| Some(a.id) == m.agent).cloned();
    let label = agent
        .as_ref()
        .map(|a| a.label())
        .unwrap_or_else(|| "agent".into());
    let width = area.width;

    // Status line.
    let (glyph, style, state) = state_mark(row.status.as_ref(), theme);
    let msg = row
        .status
        .as_ref()
        .and_then(|s| s.message.clone())
        .map(|m| format!(" · {m}"))
        .unwrap_or_default();
    let target = if row.agents.len() > 1 {
        format!("→ {label} ({}) ", row.agents.len())
    } else {
        format!("→ {label} ")
    };
    let status = Line::from(vec![
        Span::styled(format!(" {glyph} {state}"), style),
        Span::styled(
            truncate(
                &msg,
                (width as usize).saturating_sub(display_width(&target) + state.len() + 4),
            ),
            theme.dim_style(),
        ),
    ]);
    let status_area = Rect { height: 1, ..area };
    f.render_widget(Paragraph::new(status), status_area);
    let tw = display_width(&target) as u16;
    if tw < width {
        f.render_widget(
            Paragraph::new(Span::styled(target, theme.agent_style(row_kind(&row, m)))),
            Rect {
                x: area.x + width - tw,
                width: tw,
                ..status_area
            },
        );
    }

    // Footer: toast, composer (or keys banner), buttons.
    let compose: Vec<Line<'static>> = if m.keys_mode {
        vec![Line::styled(
            truncate(
                " KEYS: what you type goes straight to the agent · tab: done",
                width as usize,
            ),
            theme.attention_style(),
        )]
    } else if m.draft.is_empty() {
        vec![Line::from(vec![
            Span::styled("› ", theme.header_style()),
            Span::styled("type a message…", theme.dim_style()),
        ])]
    } else {
        let wrapped = hard_wrap(&format!("› {}▏", m.draft), width as usize);
        let skip = wrapped.len().saturating_sub(4);
        wrapped
            .into_iter()
            .skip(skip)
            .map(|l| Line::styled(l, theme.header_style()))
            .collect()
    };
    let items: Vec<(String, Hit, bool)> = if m.keys_mode {
        // `done` first: it is the way out of keys mode by touch.
        let mut v: Vec<(String, Hit, bool)> = vec![("done".into(), Hit::ToggleKeys, true)];
        v.extend(
            KEY_BUTTONS
                .iter()
                .map(|(l, b)| ((*l).to_string(), Hit::Key(b), false)),
        );
        v
    } else {
        let mut v = vec![
            ("send".to_string(), Hit::Send, !m.draft.is_empty()),
            ("keys".to_string(), Hit::ToggleKeys, false),
            ("screen".to_string(), Hit::ToggleScreen, m.show_screen),
        ];
        if row.agents.len() > 1 {
            v.push(("agent".to_string(), Hit::NextAgent, false));
        }
        v
    };
    let button_h = button_rows(&items, width).len() as u16;
    let toast = toast_line(m, theme);
    let foot_h = compose.len() as u16 + button_h + u16::from(toast.is_some());
    let mid = Rect {
        y: area.y + 1,
        height: area.height.saturating_sub(1),
        ..area
    };
    let (body, foot) = split_bottom(mid, foot_h);
    let mut lines = Vec::new();
    lines.extend(toast);
    lines.extend(compose);
    f.render_widget(
        Paragraph::new(lines),
        Rect {
            height: foot.height.saturating_sub(button_h),
            ..foot
        },
    );
    let buttons_area = Rect {
        y: foot.y + foot.height.saturating_sub(button_h),
        height: button_h.min(foot.height),
        ..foot
    };
    draw_buttons(m, f, buttons_area, theme, &items);

    // Body: transcript (or screen), bottom-anchored and scrollable.
    let lines = if m.show_screen {
        screen_lines(m, width, theme)
    } else {
        chat_lines(m, width, theme, &label, cx.now_ms, row.status.as_ref())
    };
    let h = body.height as usize;
    let max_scroll = lines.len().saturating_sub(h);
    m.scroll = m.scroll.min(max_scroll);
    let end = lines.len() - m.scroll;
    let start = end.saturating_sub(h);
    let mut shown: Vec<Line<'static>> = lines[start..end].to_vec();
    // Bottom-anchor a short transcript, the way a chat reads.
    if shown.len() < h {
        let mut padded = vec![Line::raw(""); h - shown.len()];
        padded.append(&mut shown);
        shown = padded;
    }
    f.render_widget(Paragraph::new(shown), body);
    if m.scroll > 0 {
        let tag = format!(" ↓ {} more ", m.scroll);
        let tw = display_width(&tag) as u16;
        if tw < body.width && body.height > 0 {
            f.render_widget(
                Paragraph::new(Span::styled(tag, theme.chip_bg_style())),
                Rect {
                    x: body.x + body.width - tw,
                    y: body.y + body.height - 1,
                    width: tw,
                    height: 1,
                },
            );
        }
    }
}

fn row_kind(row: &WorkspaceRow, m: &Mobile) -> crate::pty::session::AgentKind {
    row.agents
        .iter()
        .find(|a| Some(a.id) == m.agent)
        .map(|a| a.agent)
        .unwrap_or(crate::pty::session::AgentKind::Claude)
}

fn draw_new(m: &mut Mobile, f: &mut Frame, area: Rect, cx: &Ctx<'_>) {
    let theme = cx.theme;
    let w = area.width as usize;
    let mut y = area.y + 1;
    let field = |label: &str, focused: bool| {
        Line::styled(
            format!(" {label}"),
            if focused {
                theme.header_style().add_modifier(Modifier::BOLD)
            } else {
                theme.dim_style()
            },
        )
    };

    // Task (the opening prompt): the field that matters, so it comes first.
    let focused = m.new_field == NewField::Prompt;
    let mut lines = vec![field("Task for the agent", focused)];
    let text = if m.new_prompt.is_empty() && !focused {
        "(required)".to_string()
    } else {
        format!("{}{}", m.new_prompt, if focused { "▏" } else { "" })
    };
    let wrapped = hard_wrap(&format!(" {text}"), w);
    let room = (area.height as usize).saturating_sub(9).clamp(1, 8);
    let skip = wrapped.len().saturating_sub(room);
    lines.extend(wrapped.into_iter().skip(skip).map(Line::raw));
    let h = lines.len() as u16;
    let rect = Rect {
        y,
        height: h,
        ..area
    };
    f.render_widget(Paragraph::new(lines), rect);
    m.hits.push((rect, Hit::Field(NewField::Prompt)));
    y += h + 1;

    let focused = m.new_field == NewField::Name;
    let name = if m.new_name.is_empty() && !focused {
        "(auto)".to_string()
    } else {
        format!("{}{}", m.new_name, if focused { "▏" } else { "" })
    };
    let rect = Rect {
        y,
        height: 2,
        ..area
    };
    f.render_widget(
        Paragraph::new(vec![
            field("Name (slug, optional)", focused),
            Line::raw(truncate(&format!(" {name}"), w)),
        ]),
        rect,
    );
    m.hits.push((rect, Hit::Field(NewField::Name)));
    y += 3;

    let focused = m.new_field == NewField::Yolo;
    let rect = Rect {
        y,
        height: 1,
        ..area
    };
    f.render_widget(
        Paragraph::new(field(
            &format!(
                "[{}] yolo (skip permission prompts)",
                if m.new_yolo { "x" } else { " " }
            ),
            focused,
        )),
        rect,
    );
    m.hits.push((rect, Hit::Field(NewField::Yolo)));

    let (_, foot) = split_bottom(area, 2);
    let (t, b) = split_bottom(foot, 1);
    let status = if m.creating {
        Some(Line::styled(
            " creating… (setup can take a while)",
            theme.warn_style(),
        ))
    } else {
        toast_line(m, theme)
    };
    if let Some(l) = status {
        f.render_widget(Paragraph::new(l), t);
    }
    draw_buttons(
        m,
        f,
        b,
        theme,
        &[
            (
                "create".into(),
                Hit::Create,
                !m.new_prompt.trim().is_empty(),
            ),
            ("cancel".into(), Hit::Back, false),
        ],
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::store::{AgentInstanceId, RepoId, WorkspaceId};
    use crate::mobile::data::{RepoRow, Snapshot};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn snap() -> Snapshot {
        let agent = crate::data::agents::AgentInstance {
            id: AgentInstanceId(7),
            workspace_id: WorkspaceId(1),
            agent: crate::pty::session::AgentKind::Claude,
            ordinal: 1,
            is_primary: true,
            session_ref: None,
            agent_session_id: None,
            created_at: 0,
        };
        Snapshot {
            repos: vec![RepoRow {
                id: RepoId(1),
                name: "workspacex".into(),
                workspaces: 1,
                blocked: 1,
                working: 0,
            }],
            workspaces: vec![WorkspaceRow {
                id: WorkspaceId(1),
                repo_id: RepoId(1),
                repo: "workspacex".into(),
                slug: "mobile-remote-tui".into(),
                worktree: "/nonexistent".into(),
                shared: false,
                status: Some(ReportedStatus {
                    state: ReportedState::Blocked,
                    message: Some("need a decision".into()),
                    source: "agent".into(),
                    reported_at: 0,
                }),
                recap: None,
                pr: Some(("open".into(), Some(523))),
                agents: vec![agent],
                lifecycle: None,
                hidden: None,
            }],
            dashboard: crate::app::ipc::DashboardCaps::None,
            group_by_pr: true,
        }
    }

    fn render(m: &mut Mobile, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let theme = Theme::default();
        let mut registry = crate::ui::detail_modules::Registry::new();
        crate::ui::detail_modules::register_builtins(&mut registry);
        let cx = Ctx {
            theme: &theme,
            host: "box",
            now_ms: 120_000,
            registry: &registry,
        };
        t.draw(|f| draw(m, f, &cx)).unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| {
                (0..w)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn repos_screen_fits_a_phone_and_warns_without_a_dashboard() {
        let mut m = Mobile::new(snap());
        let out = render(&mut m, 40, 12);
        assert!(out.contains("wsx · box"), "{out}");
        assert!(out.contains("no dashboard"), "{out}");
        assert!(out.contains("1 workspacex"), "{out}");
        assert!(out.contains("!1"), "blocked badge: {out}");
        assert!(m.hits.iter().any(|(_, h)| *h == Hit::Row(0)));
    }

    #[test]
    fn workspaces_screen_shows_state_message_and_pr() {
        let mut m = Mobile::new(snap());
        m.screen = Screen::Workspaces(RepoId(1));
        let out = render(&mut m, 40, 12);
        assert!(out.contains("! mobile-remote-tui"), "{out}");
        assert!(out.contains("need a decision · #523 open"), "{out}");
        assert!(out.contains("+ new"), "{out}");
    }

    #[test]
    fn chat_screen_shows_composer_buttons_and_queued_mail() {
        let mut m = Mobile::new(snap());
        m.open_chat(WorkspaceId(1), Some(AgentInstanceId(7)));
        m.draft = "ship it".into();
        m.queued = vec![crate::data::messages::AgentMessage {
            id: 1,
            workspace_id: WorkspaceId(1),
            target_agent_id: AgentInstanceId(7),
            from_agent_id: None,
            body: "earlier".into(),
            created_at: 0,
            delivered_at: None,
            drop_reason: None,
            delivery: crate::data::messages::Delivery::Verbatim,
        }];
        let out = render(&mut m, 40, 14);
        assert!(out.contains("‹ workspacex/mobile"), "{out}");
        assert!(out.contains("→ claude"), "{out}");
        assert!(out.contains("you · queued"), "{out}");
        assert!(out.contains("› ship it"), "{out}");
        assert!(out.contains(" send "), "{out}");
        assert!(m.hits.iter().any(|(_, h)| *h == Hit::Send));

        m.keys_mode = true;
        let out = render(&mut m, 40, 14);
        assert!(out.contains("KEYS"), "{out}");
        assert!(m.hits.iter().any(|(_, h)| *h == Hit::Key("\x1b")));
    }

    #[test]
    fn keys_mode_keeps_every_button_tappable_on_a_narrow_phone() {
        let mut m = Mobile::new(snap());
        m.open_chat(WorkspaceId(1), Some(AgentInstanceId(7)));
        m.keys_mode = true;
        for width in [24, 32, 40] {
            render(&mut m, width, 16);
            assert!(
                m.hits.iter().any(|(_, h)| *h == Hit::ToggleKeys),
                "done is tappable at {width} columns"
            );
            for (_, bytes) in KEY_BUTTONS {
                assert!(
                    m.hits.iter().any(|(_, h)| *h == Hit::Key(bytes)),
                    "{bytes:?} is tappable at {width} columns"
                );
            }
        }
    }

    #[test]
    fn hard_wrap_splits_on_width_and_keeps_blank_lines() {
        assert_eq!(hard_wrap("abcdef\n\nxy", 4), ["abcd", "ef", "", "xy"]);
    }

    /// `snap()` plus two rows hidden by `pr:merged`; with `all_hidden` the visible row is too.
    fn with_merged(all_hidden: bool) -> Snapshot {
        use crate::data::hide_rules::{HideRule, PrCriterion};
        let mut s = snap();
        let base = s.workspaces[0].clone();
        for (id, slug) in [(2, "m1"), (3, "m2")] {
            s.workspaces.push(WorkspaceRow {
                id: WorkspaceId(id),
                slug: slug.into(),
                hidden: Some(HideRule::Pr(PrCriterion::Merged)),
                ..base.clone()
            });
        }
        if all_hidden {
            s.workspaces[0].hidden = Some(HideRule::Pr(PrCriterion::Merged));
        }
        s
    }

    #[test]
    fn draws_section_headers_and_group_lines() {
        let mut m = Mobile::new(with_merged(false));
        m.screen = Screen::Workspaces(RepoId(1));
        let out = render(&mut m, 40, 12);
        assert!(out.contains("No PR · 1 · ! 1 blocked"), "{out}");
        assert!(out.contains("merged  ·  2 hidden"), "{out}");
        assert!(!out.contains("m1"), "a folded group's rows stay off: {out}");
        assert!(
            m.hits
                .iter()
                .any(|(r, h)| *h == Hit::Row(2) && r.height == 1)
        );
    }

    #[test]
    fn groups_are_spaced_and_their_workspaces_indented() {
        let mut m = Mobile::new(with_merged(false));
        m.screen = Screen::Workspaces(RepoId(1));
        let out = render(&mut m, 40, 12);
        let lines: Vec<&str> = out.lines().collect();
        let group = lines.iter().position(|l| l.contains("merged")).unwrap();
        assert!(lines[group - 1].trim().is_empty(), "{out}");
        let row = lines.iter().position(|l| l.contains("No PR")).unwrap() + 1;
        assert!(lines[row].starts_with("   "), "{out}");
    }

    #[test]
    fn all_hidden_repo_shows_only_group_headers() {
        let mut m = Mobile::new(with_merged(true));
        m.screen = Screen::Workspaces(RepoId(1));
        let out = render(&mut m, 40, 12);
        assert!(out.contains("merged  ·  3 hidden"), "{out}");
        assert!(!out.contains("No workspaces"), "{out}");
    }

    /// Detail data for snapshot workspace 1, from a store seeded so its
    /// ids line up with `snap()`'s.
    fn detail_for_one() -> crate::mobile::detail::DetailData {
        use crate::data::store::{NewWorkspace, Store};
        let store = Store::open_in_memory().unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "workspacex", "x")
            .unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "mobile-remote-tui",
                branch: "mobile-remote-tui",
                worktree_path: std::path::Path::new("/nonexistent"),
                yolo: false,
                agent: crate::pty::session::AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        assert_eq!(ws, WorkspaceId(1));
        let mut reg = crate::ui::detail_modules::Registry::new();
        crate::ui::detail_modules::register_builtins(&mut reg);
        let facts = crate::mobile::detail::Facts::load(&store, ws, &reg, 0).unwrap();
        crate::mobile::detail::DetailData::new(facts)
    }

    #[test]
    fn the_selected_workspace_shows_its_modules_stacked_below_the_rows() {
        let mut m = Mobile::new(snap());
        m.screen = Screen::Workspaces(RepoId(1));
        m.ws_cursor = 1;
        let out = render(&mut m, 40, 40);
        assert!(out.contains("loading…"), "before the first gather: {out}");
        m.detail = Some(detail_for_one());
        let out = render(&mut m, 40, 40);
        let lines: Vec<&str> = out.lines().collect();
        let row = lines
            .iter()
            .position(|l| l.contains("mobile-remote-tui"))
            .unwrap();
        let boxes: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.starts_with("╭─ "))
            .map(|(i, _)| i)
            .collect();
        assert!(boxes.len() >= 2, "one box per container: {out}");
        assert!(boxes[0] > row + 1, "below the rows: {out}");
        assert!(
            lines
                .iter()
                .all(|l| !l.contains("╮ ╭") && !l.contains("│ │")),
            "never side by side: {out}"
        );
    }

    #[test]
    fn the_page_scrolls_by_line_and_taps_follow_what_shows() {
        let mut m = Mobile::new(snap());
        m.screen = Screen::Workspaces(RepoId(1));
        m.ws_cursor = 1;
        m.detail = Some(detail_for_one());
        render(&mut m, 40, 12);
        assert!(m.page_max > 0, "the modules run past a short screen");
        let max = m.page_max;
        m.page_scroll = 2;
        let out = render(&mut m, 40, 12);
        assert!(!out.contains("mobile-remote-tui"), "scrolled off: {out}");
        assert!(
            m.hits
                .iter()
                .all(|(r, h)| !matches!(h, Hit::Row(_)) || r.y >= 1),
            "no tap target above the list"
        );
        m.page_scroll = usize::MAX;
        render(&mut m, 40, 12);
        assert_eq!(m.page_scroll, max, "clamped to the page");
        m.follow_cursor = true;
        let out = render(&mut m, 40, 12);
        assert!(
            out.contains("mobile-remote-tui"),
            "back to the cursor: {out}"
        );
    }
}
