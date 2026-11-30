//! The `b` detail-bar layout editor: the bar's rows stacked, each row's
//! containers side by side, a cursor on one module, and a menu of every
//! module to add.

use super::*;
use crate::app::detail_bar_layout::LayoutScope;
use crate::config::detail_bar_layout::{Containers, Pos, Rows};
use crate::data::store::RepoId;
use crate::ui::detail_modules::Registry;
use unicode_width::UnicodeWidthStr;

/// The editor's state. `rows` mirrors what is stored: every edit is
/// saved as it is made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutEditor {
    pub scope: LayoutScope,
    /// Shown in the title: `global`, or the repo whose override this is.
    pub scope_label: String,
    pub rows: Rows,
    pub cursor: Pos,
    /// `Some(i)` while the module menu is open, highlighting the `i`th
    /// registered module.
    pub menu: Option<usize>,
    /// Feedback for the last key (a refused edit, a save error).
    pub notice: Option<String>,
    /// The selection's repo, if any: `R` gives it its own layout, or
    /// drops the one it has.
    pub repo: Option<(RepoId, String)>,
    /// `R` was pressed once in repo scope; a second `R` drops the repo's
    /// layout, any other key cancels.
    pub confirm_drop: bool,
}

impl LayoutEditor {
    pub fn new(scope: LayoutScope, scope_label: String, rows: Rows) -> Self {
        Self {
            scope,
            scope_label,
            rows,
            cursor: (0, 0, 0),
            menu: None,
            notice: None,
            repo: None,
            confirm_drop: false,
        }
    }
}

const MODULE_HINTS: &[Hint] = &[
    ("←→↑↓", "move"),
    ("a", "add"),
    ("d", "remove"),
    ("HJKL", "shift"),
    ("r", "reset"),
    ("esc", "close"),
];
const STRUCTURE_HINTS: &[Hint] = &[
    ("n/X", "+/- column"),
    ("<>", "swap column"),
    ("o/O", "add row"),
    ("D", "delete row"),
    ("[]", "move row"),
];
const MENU_HINTS: &[Hint] = &[
    ("↑↓", "move"),
    ("↵", "add/remove here"),
    ("d", "remove"),
    ("esc", "back"),
];

/// Lines a row takes in the layout view: its heading, the container
/// headers, and its tallest container (at least one line).
fn row_height(row: &Containers) -> usize {
    2 + row.iter().map(Vec::len).max().unwrap_or(0).max(1)
}

/// Render the editor in the bottom drawer.
pub fn render_detail_bar_layout(
    f: &mut Frame,
    area: Rect,
    ed: &LayoutEditor,
    registry: &Registry,
    theme: &Theme,
) {
    let hint_rows: u16 = if ed.menu.is_some() { 1 } else { 2 };
    let kind = crate::app::detail_bar_layout::bar_kind(ed.scope);
    let content_h = match ed.menu {
        Some(_) => 1 + registry.ids_for(kind).count().max(1),
        None => ed.rows.iter().map(row_height).sum(),
    };
    let inner = panel_frame(
        f,
        area,
        content_h + 1 + usize::from(hint_rows) + 2,
        format!(" Detail bar layout — {} ", ed.scope_label),
        theme,
    );
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(hint_rows),
        ])
        .split(inner);
    let lines = match ed.menu {
        Some(sel) => menu_lines(ed, sel, registry, theme, chunks[0].width),
        None => layout_lines(ed, registry, theme, chunks[0].width),
    };
    // Keep the cursor row on screen when the drawer is capped short.
    let cursor_line = match ed.menu {
        Some(sel) => 1 + sel,
        None => {
            let (row, _, slot) = ed.cursor;
            ed.rows.iter().take(row).map(row_height).sum::<usize>() + 2 + slot
        }
    };
    let top = cursor_line.saturating_sub(usize::from(chunks[0].height.max(1)) - 1);
    f.render_widget(
        Paragraph::new(lines).scroll((u16::try_from(top).unwrap_or(u16::MAX), 0)),
        chunks[0],
    );
    if let Some(n) = &ed.notice {
        f.render_widget(
            Paragraph::new(Span::styled(format!("  {n}"), theme.warn_style())),
            chunks[1],
        );
    }
    let hints: Vec<Line<'static>> = if ed.menu.is_some() {
        vec![crate::ui::drawer::hint_line(MENU_HINTS, theme)]
    } else {
        let mut structure = STRUCTURE_HINTS.to_vec();
        match (ed.repo.is_some(), ed.scope) {
            (true, LayoutScope::Global) => structure.push(("R", "repo layout")),
            (true, LayoutScope::Repo(_)) => structure.push(("R", "use global")),
            (_, LayoutScope::RepoHeader(_)) | (false, _) => {}
        }
        vec![
            crate::ui::drawer::hint_line(MODULE_HINTS, theme),
            crate::ui::drawer::hint_line(&structure, theme),
        ]
    };
    f.render_widget(Paragraph::new(hints), chunks[2]);
}

/// The heading the bar draws for `id`, or the raw id for one no module
/// registers (a typo in hand-edited JSON), so it can still be removed.
fn label(registry: &Registry, id: &str) -> (String, bool) {
    match registry.get(id) {
        Some(m) => (m.title().to_string(), true),
        None => (format!("[unknown: {id}]"), false),
    }
}

/// Each row in turn: a heading, then its containers side by side with a
/// header over each.
fn layout_lines(
    ed: &LayoutEditor,
    registry: &Registry,
    theme: &Theme,
    width: u16,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for (r, row) in ed.rows.iter().enumerate() {
        let heading_style = if r == ed.cursor.0 {
            theme.header_style()
        } else {
            theme.dim_style()
        };
        let heading = format!("ROW {}  ", r + 1);
        let rule = "─".repeat(usize::from(width).saturating_sub(2 + heading.width()));
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(heading, heading_style),
            Span::styled(rule, theme.rule_style()),
        ]));
        lines.extend(row_lines(ed, r, row, registry, theme, width));
    }
    lines
}

/// Row `r`'s containers side by side, a header line over each.
fn row_lines(
    ed: &LayoutEditor,
    r: usize,
    row: &Containers,
    registry: &Registry,
    theme: &Theme,
    width: u16,
) -> Vec<Line<'static>> {
    let n = row.len().max(1);
    let sep = " │ ";
    let col_w = (usize::from(width).saturating_sub(2 + sep.len() * (n - 1)) / n).max(4);
    let tallest = row.iter().map(Vec::len).max().unwrap_or(0).max(1);
    let mut lines = Vec::with_capacity(tallest + 1);

    let mut header = vec![Span::raw("  ")];
    for (c, mods) in row.iter().enumerate() {
        if c > 0 {
            header.push(Span::styled(sep, theme.rule_style()));
        }
        let text = format!("CONTAINER {}  ({})", c + 1, mods.len());
        let style = if (r, c) == (ed.cursor.0, ed.cursor.1) {
            theme.selected_style()
        } else {
            theme.dim_style()
        };
        header.push(Span::styled(fit(&text, col_w), style));
    }
    lines.push(Line::from(header));

    for slot in 0..tallest {
        let mut spans = vec![Span::raw("  ")];
        for (c, mods) in row.iter().enumerate() {
            if c > 0 {
                spans.push(Span::styled(sep, theme.rule_style()));
            }
            let at_cursor = (r, c, slot) == ed.cursor;
            let (text, style) = match mods.get(slot) {
                Some(id) => {
                    let (text, known) = label(registry, id);
                    let style = if known {
                        Style::default()
                    } else {
                        theme.warn_style()
                    };
                    (text, style)
                }
                None if slot == 0 => ("(empty)".to_string(), theme.dim_style()),
                None => (String::new(), Style::default()),
            };
            let style = if at_cursor {
                theme.selected_bg_style()
            } else {
                style
            };
            spans.push(Span::styled(fit(&text, col_w), style));
        }
        lines.push(Line::from(spans));
    }
    lines
}

/// Every registered module that fits the bar being edited, marked by
/// where it sits.
fn menu_lines(
    ed: &LayoutEditor,
    sel: usize,
    registry: &Registry,
    theme: &Theme,
    width: u16,
) -> Vec<Line<'static>> {
    let (row, col, _) = ed.cursor;
    let multi = ed.rows.len() > 1;
    // Where a container is, as the menu names it: `2`, or `1.2` (row 1,
    // container 2) once there is more than one row.
    let at = |r: usize, c: usize| {
        if multi {
            format!("{}.{}", r + 1, c + 1)
        } else {
            (c + 1).to_string()
        }
    };
    let heading = if multi {
        format!("  Modules for row {}, container {}", row + 1, col + 1)
    } else {
        format!("  Modules for container {}", col + 1)
    };
    let mut lines = vec![Line::from(Span::styled(heading, theme.header_style()))];
    let kind = crate::app::detail_bar_layout::bar_kind(ed.scope);
    let fits = || registry.modules().filter(move |m| m.scope().fits(kind));
    if fits().next().is_none() {
        lines.push(Line::from(Span::styled(
            "  No modules fit this bar yet: give a Lua module scope = \"repo\" or \"both\"",
            theme.dim_style(),
        )));
        return lines;
    }
    let title_w = fits().map(|m| m.title().width()).max().unwrap_or(0);
    for (i, m) in fits().enumerate() {
        let placed = crate::config::detail_bar_layout::find(&ed.rows, m.id());
        let (mark, place) = match placed {
            Some((r, c, _)) if (r, c) == (row, col) => ("[x]", String::new()),
            Some((r, c, _)) => ("[ ]", format!("in {}", at(r, c))),
            None => ("[ ]", String::new()),
        };
        let head = format!("  {mark} {:<title_w$}  ", m.title());
        let tail_w = place.width() + 2;
        let desc_w = usize::from(width).saturating_sub(head.width() + tail_w);
        let body = format!("{head}{}  {place}", fit(m.description(), desc_w));
        let style = if i == sel {
            theme.selected_bg_style()
        } else if placed.is_some() {
            Style::default()
        } else {
            theme.dim_style()
        };
        lines.push(Line::from(Span::styled(body, style)));
    }
    lines
}

/// `s` truncated with `…` or padded with spaces to exactly `w` columns.
fn fit(s: &str, w: usize) -> String {
    if s.width() <= w {
        return format!("{s}{}", " ".repeat(w - s.width()));
    }
    let mut out = String::new();
    for ch in s.chars() {
        if out.width() + 1 >= w {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    let pad = w.saturating_sub(out.width());
    out.push_str(&" ".repeat(pad));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn registry() -> Registry {
        let mut reg = Registry::new();
        crate::ui::detail_modules::register_builtins(&mut reg);
        reg
    }

    fn draw(ed: &LayoutEditor) -> String {
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let reg = registry();
        term.draw(|f| {
            render_detail_bar_layout(f, f.area(), ed, &reg, &Theme::default());
        })
        .unwrap();
        let buf = term.backend().buffer().clone();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn row(containers: &[&[&str]]) -> Containers {
        containers
            .iter()
            .map(|c| c.iter().map(|s| s.to_string()).collect())
            .collect()
    }

    /// An editor over a one-row layout.
    fn editor(containers: &[&[&str]]) -> LayoutEditor {
        LayoutEditor::new(LayoutScope::Global, "global".into(), vec![row(containers)])
    }

    #[test]
    fn r_hint_follows_the_scope_and_needs_a_repo() {
        let mut ed = editor(&[&["session_summary"]]);
        assert!(!draw(&ed).contains("repo layout"), "no repo, no R");
        ed.repo = Some((RepoId(1), "demo".into()));
        let out = draw(&ed);
        assert!(out.contains("R  repo layout"), "{out}");
        ed.scope = LayoutScope::Repo(RepoId(1));
        assert!(draw(&ed).contains("use global"));
    }

    #[test]
    fn columns_show_each_container_and_its_modules() {
        let out = draw(&editor(&[
            &["session_summary"],
            &["recent_chat", "processes"],
            &[],
        ]));
        assert!(out.contains("Detail bar layout — global"), "{out}");
        assert!(out.contains("CONTAINER 1  (1)"), "{out}");
        assert!(out.contains("CONTAINER 2  (2)"), "{out}");
        assert!(out.contains("SESSION SUMMARY"), "{out}");
        assert!(out.contains("PROCESSES"), "{out}");
        assert!(out.contains("(empty)"), "{out}");
    }

    #[test]
    fn unknown_module_ids_stay_visible() {
        let out = draw(&editor(&[&["seshun_summary"]]));
        assert!(out.contains("[unknown: seshun_summary]"), "{out}");
    }

    #[test]
    fn menu_lists_every_module_with_its_place() {
        let mut ed = editor(&[&["session_summary"], &["recent_chat"]]);
        ed.cursor = (0, 1, 0);
        ed.menu = Some(0);
        let out = draw(&ed);
        assert!(out.contains("Modules for container 2"), "{out}");
        for title in [
            "SESSION SUMMARY",
            "RECENT CHAT",
            "PROCESSES",
            "RECENT FILES",
            "AGENTS",
        ] {
            assert!(out.contains(title), "{title} missing:\n{out}");
        }
        let line = |needle: &str| {
            out.lines()
                .find(|l| l.contains(needle))
                .unwrap()
                .to_string()
        };
        assert!(line("SESSION SUMMARY").contains("in 1"));
        assert!(line("RECENT CHAT").contains("[x]"));
        assert!(line("AGENTS").contains("[ ]"));
    }

    #[test]
    fn rows_stack_with_a_heading_each() {
        let mut ed = editor(&[&["session_summary"], &["recent_chat"]]);
        ed.rows.push(row(&[&["processes"], &[], &["agents"]]));
        let out = draw(&ed);
        let at = |needle: &str| {
            out.lines()
                .position(|l| l.contains(needle))
                .unwrap_or_else(|| panic!("{needle} missing:\n{out}"))
        };
        assert!(at("ROW 1") < at("SESSION SUMMARY"), "{out}");
        assert!(at("SESSION SUMMARY") < at("ROW 2"), "{out}");
        assert!(at("ROW 2") < at("PROCESSES"), "{out}");
        assert!(out.contains("CONTAINER 3  (1)"), "{out}");
        assert!(out.contains("+/- column"), "{out}");
        assert!(out.contains("add row"), "{out}");
    }

    #[test]
    fn menu_names_containers_by_row_once_there_are_rows() {
        let mut ed = editor(&[&["session_summary"]]);
        ed.rows.push(row(&[&[], &["recent_chat"]]));
        ed.cursor = (1, 0, 0);
        ed.menu = Some(0);
        let out = draw(&ed);
        assert!(out.contains("Modules for row 2, container 1"), "{out}");
        let line = |needle: &str| out.lines().find(|l| l.contains(needle)).unwrap();
        assert!(line("SESSION SUMMARY").contains("in 1.1"), "{out}");
        assert!(line("RECENT CHAT").contains("in 2.2"), "{out}");
    }

    #[test]
    fn fit_pads_and_truncates() {
        assert_eq!(fit("abc", 5), "abc  ");
        assert_eq!(fit("abcdef", 4), "abc…");
    }
}
