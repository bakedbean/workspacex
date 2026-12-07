//! What a Lua module's `render` returns, turned into styled text.
//!
//! The worker parses the return value into [`Body`] (plain data, no
//! theme), and `lines` resolves it against the current theme at draw
//! time, so a theme switch recolours user modules without re-running
//! them.

use crate::ui::theme::Theme;
use mlua::Value;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// Most lines a module may return; the rest are dropped with a note.
pub const MAX_LINES: usize = 500;
/// Most characters kept per span.
const MAX_SPAN_CHARS: usize = 2_000;
/// Most spans kept per line.
pub const MAX_SPANS: usize = 100;
/// Most characters kept across the whole body.
pub const MAX_CHARS: usize = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeColor {
    Header,
    Dim,
    Path,
    Code,
    Ok,
    Warn,
    Err,
    Attention,
    Merged,
    Question,
    Stalled,
    Waiting,
    Thinking,
    Complete,
    Idle,
}

impl ThemeColor {
    fn parse(word: &str) -> Option<Self> {
        Some(match word {
            "header" => Self::Header,
            "dim" => Self::Dim,
            "path" => Self::Path,
            "code" => Self::Code,
            "ok" => Self::Ok,
            "warn" => Self::Warn,
            "err" | "error" => Self::Err,
            "attention" => Self::Attention,
            "merged" => Self::Merged,
            "question" => Self::Question,
            "stalled" => Self::Stalled,
            "waiting" => Self::Waiting,
            "thinking" => Self::Thinking,
            "complete" => Self::Complete,
            "idle" => Self::Idle,
            _ => return None,
        })
    }

    fn resolve(self, t: &Theme) -> Color {
        match self {
            Self::Header => t.header_fg,
            Self::Dim => t.dim,
            Self::Path => t.path,
            Self::Code => t.code,
            Self::Ok => t.ok,
            Self::Warn => t.warn,
            Self::Err => t.err,
            Self::Attention => t.attention,
            Self::Merged => t.merged,
            Self::Question => t.question,
            Self::Stalled => t.stalled,
            Self::Waiting => t.waiting,
            Self::Thinking => t.thinking,
            Self::Complete => t.complete,
            Self::Idle => t.idle,
        }
    }
}

/// A span's foreground: a theme colour, which follows theme switches,
/// or an explicit `#rrggbb`, which doesn't.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanColor {
    Theme(ThemeColor),
    Rgb(u8, u8, u8),
}

impl SpanColor {
    fn parse(word: &str) -> Option<Self> {
        ThemeColor::parse(word)
            .map(Self::Theme)
            .or_else(|| parse_hex(word))
    }

    fn resolve(self, t: &Theme) -> Color {
        match self {
            Self::Theme(c) => c.resolve(t),
            Self::Rgb(r, g, b) => Color::Rgb(r, g, b),
        }
    }
}

/// `#rrggbb`, case-insensitive. Anything else (`#fff`, `#zzzzzz`) is
/// not a colour.
fn parse_hex(word: &str) -> Option<SpanColor> {
    let hex = word.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some(SpanColor::Rgb(byte(0)?, byte(2)?, byte(4)?))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StyleSpec {
    pub color: Option<SpanColor>,
    pub modifiers: Modifier,
}

impl StyleSpec {
    /// Parse a space-separated style string such as `"warn bold"`.
    /// A colour is a theme name or `#rrggbb`. Unknown words are
    /// ignored; the last colour wins.
    pub fn parse(s: &str) -> Self {
        let mut spec = Self::default();
        for word in s.split_whitespace() {
            match word {
                "bold" => spec.modifiers |= Modifier::BOLD,
                "italic" => spec.modifiers |= Modifier::ITALIC,
                "underline" => spec.modifiers |= Modifier::UNDERLINED,
                w => {
                    if let Some(c) = SpanColor::parse(w) {
                        spec.color = Some(c);
                    }
                }
            }
        }
        spec
    }

    pub fn resolve(self, t: &Theme) -> Style {
        let mut style = Style::default().add_modifier(self.modifiers);
        if let Some(c) = self.color {
            style = style.fg(c.resolve(t));
        }
        style
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyledSpan {
    pub text: String,
    pub style: StyleSpec,
}

pub type Body = Vec<Vec<StyledSpan>>;

/// A parsed `render` result: the lines, plus the selectable ones as
/// `(line index, id)` in line order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rendered {
    pub body: Body,
    pub ids: Vec<(usize, String)>,
}

/// Longest line id accepted. Ids are never drawn, so they're kept as
/// given rather than cleaned like text; this only bounds memory.
pub const MAX_ID_BYTES: usize = 1024;

/// The `id` a line table carries, if any: a string or a number, kept
/// as given so the action gets back exactly what render returned. An
/// empty id counts as none.
fn line_id(t: &mlua::Table, line: usize) -> Result<Option<String>, String> {
    let id = match t.get::<Value>("id").map_err(|e| e.to_string())? {
        Value::Nil => return Ok(None),
        Value::String(s) => s.to_string_lossy(),
        v @ (Value::Integer(_) | Value::Number(_)) => v.to_string().unwrap_or_default(),
        other => {
            return Err(format!(
                "line {line}: id must be a string or number, got {}",
                type_name(&other)
            ));
        }
    };
    if id.len() > MAX_ID_BYTES {
        return Err(format!(
            "line {line}: id is longer than {MAX_ID_BYTES} bytes"
        ));
    }
    Ok((!id.is_empty()).then_some(id))
}

/// Drop escape sequences and control characters, which would corrupt
/// the TUI, and expand tabs. Keeps at most `MAX_SPAN_CHARS`.
pub fn clean(text: &str) -> String {
    // Expand tabs first: the escape stripper drops them.
    let stripped = strip_ansi_escapes::strip_str(text.replace('\t', " "));
    stripped
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_SPAN_CHARS)
        .collect()
}

fn type_name(v: &Value) -> &'static str {
    v.type_name()
}

fn parse_span(v: Value, line: usize) -> Result<StyledSpan, String> {
    match v {
        Value::String(s) => Ok(StyledSpan {
            text: clean(&s.to_string_lossy()),
            style: StyleSpec::default(),
        }),
        Value::Integer(_) | Value::Number(_) => Ok(StyledSpan {
            text: clean(&v.to_string().unwrap_or_default()),
            style: StyleSpec::default(),
        }),
        Value::Table(t) => {
            let text: Value = match t.get::<Value>("text").map_err(|e| e.to_string())? {
                Value::Nil => t.get(1).map_err(|e| e.to_string())?,
                v => v,
            };
            let style: Value = match t.get::<Value>("style").map_err(|e| e.to_string())? {
                Value::Nil => t.get(2).map_err(|e| e.to_string())?,
                v => v,
            };
            let text = match &text {
                Value::String(s) => s.to_string_lossy(),
                Value::Integer(_) | Value::Number(_) => text.to_string().unwrap_or_default(),
                other => {
                    return Err(format!(
                        "line {line}: span text must be a string, got {}",
                        type_name(other)
                    ));
                }
            };
            let style = match &style {
                Value::Nil => StyleSpec::default(),
                Value::String(s) => StyleSpec::parse(&s.to_string_lossy()),
                other => {
                    return Err(format!(
                        "line {line}: span style must be a string, got {}",
                        type_name(other)
                    ));
                }
            };
            Ok(StyledSpan {
                text: clean(&text),
                style,
            })
        }
        other => Err(format!(
            "line {line}: a span must be a string or table, got {}",
            type_name(&other)
        )),
    }
}

/// Is `t` a single span (`{ text, style }` / `{ text = .. }`) rather
/// than a list of spans? Errors (such as the time budget firing inside a
/// metamethod) propagate.
fn is_single_span(t: &mlua::Table) -> mlua::Result<bool> {
    if t.contains_key("text")? {
        return Ok(true);
    }
    Ok(t.raw_len() == 2 && matches!(t.get::<Value>(1)?, Value::String(_)) && style_like(t)?)
}

/// `{ "a", "b" }` is ambiguous: two plain spans, or text + style? Treat
/// it as a span only when the second string parses as a known style.
fn style_like(t: &mlua::Table) -> mlua::Result<bool> {
    Ok(match t.get::<Value>(2)? {
        Value::String(s) => {
            let s = s.to_string_lossy();
            !s.trim().is_empty() && StyleSpec::parse(&s) != StyleSpec::default()
        }
        _ => false,
    })
}

fn parse_line(v: Value, line: usize) -> Result<Vec<StyledSpan>, String> {
    match v {
        Value::Table(t) if !is_single_span(&t).map_err(|e| e.to_string())? => {
            let mut spans = Vec::new();
            for item in t.sequence_values::<Value>().take(MAX_SPANS) {
                spans.push(parse_span(item.map_err(|e| e.to_string())?, line)?);
            }
            Ok(spans)
        }
        other => Ok(vec![parse_span(other, line)?]),
    }
}

/// Collects lines up to [`MAX_LINES`] and [`MAX_CHARS`], then adds a
/// note saying the rest was dropped.
struct Collector {
    body: Body,
    chars: usize,
    full: bool,
}

impl Collector {
    /// Add a line; returns `false` once the body is full.
    fn push(&mut self, line: Vec<StyledSpan>) -> bool {
        if self.full {
            return false;
        }
        let n: usize = line.iter().map(|s| s.text.chars().count()).sum();
        if self.body.len() == MAX_LINES || self.chars + n > MAX_CHARS {
            self.full = true;
            self.body.push(vec![StyledSpan {
                text: "… output truncated".into(),
                style: StyleSpec::parse("dim"),
            }]);
            return false;
        }
        self.chars += n;
        self.body.push(line);
        true
    }
}

/// Parse `render`'s return value: a list of lines. A string return is
/// accepted as one or more lines split on `\n`, and `nil` as no lines.
#[cfg(test)]
pub fn parse_body(v: Value) -> Result<Body, String> {
    parse_rendered(v).map(|r| r.body)
}

/// [`parse_body`], also collecting the ids of selectable lines.
pub fn parse_rendered(v: Value) -> Result<Rendered, String> {
    let plain = |s: &str| {
        vec![StyledSpan {
            text: clean(s),
            style: StyleSpec::default(),
        }]
    };
    let mut out = Collector {
        body: Vec::new(),
        chars: 0,
        full: false,
    };
    let mut ids = Vec::new();
    match v {
        Value::Nil => {}
        Value::String(s) => {
            for l in s.to_string_lossy().lines() {
                if !out.push(plain(l)) {
                    break;
                }
            }
        }
        Value::Table(t) => {
            for (i, item) in t.sequence_values::<Value>().enumerate() {
                if out.full {
                    break;
                }
                let item = item.map_err(|e| e.to_string())?;
                // A string line may itself hold newlines; split them.
                if let Value::String(s) = &item {
                    let s = s.to_string_lossy();
                    if s.contains('\n') {
                        for l in s.lines() {
                            if !out.push(plain(l)) {
                                break;
                            }
                        }
                        continue;
                    }
                }
                let id = match &item {
                    Value::Table(t) => line_id(t, i + 1)?,
                    _ => None,
                };
                if out.push(parse_line(item, i + 1)?)
                    && let Some(id) = id
                {
                    ids.push((out.body.len() - 1, id));
                }
            }
        }
        other => {
            return Err(format!(
                "render must return a list of lines, got {}",
                type_name(&other)
            ));
        }
    }
    Ok(Rendered {
        body: out.body,
        ids,
    })
}

/// Resolve `body` against `theme` into drawable lines.
pub fn to_lines(body: &Body, theme: &Theme) -> Vec<Line<'static>> {
    body.iter()
        .map(|spans| {
            Line::from(
                spans
                    .iter()
                    .map(|s| Span::styled(s.text.clone(), s.style.resolve(theme)))
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mlua::Lua;

    fn eval(src: &str) -> Result<Body, String> {
        let lua = Lua::new();
        let v: Value = lua.load(src).eval().unwrap();
        parse_body(v)
    }

    fn texts(body: &Body) -> Vec<Vec<&str>> {
        body.iter()
            .map(|l| l.iter().map(|s| s.text.as_str()).collect())
            .collect()
    }

    #[test]
    fn style_words_parse_colour_and_modifiers() {
        let s = StyleSpec::parse("warn  bold nonsense");
        assert_eq!(s.color, Some(SpanColor::Theme(ThemeColor::Warn)));
        assert!(s.modifiers.contains(Modifier::BOLD));
        assert_eq!(StyleSpec::parse(""), StyleSpec::default());
    }

    #[test]
    fn hex_words_set_an_rgb_colour() {
        let s = StyleSpec::parse("#39d353 bold");
        assert_eq!(s.color, Some(SpanColor::Rgb(0x39, 0xd3, 0x53)));
        assert!(s.modifiers.contains(Modifier::BOLD));
        assert_eq!(
            StyleSpec::parse("#0E4429").color,
            Some(SpanColor::Rgb(0x0e, 0x44, 0x29))
        );
        let style = StyleSpec::parse("#39d353").resolve(&Theme::wsx());
        assert_eq!(style.fg, Some(Color::Rgb(0x39, 0xd3, 0x53)));
    }

    #[test]
    fn malformed_hex_is_ignored() {
        for w in [
            "#12345", "#1234567", "#zzzzzz", "#fff", "#", "39d353", "#+12345",
        ] {
            assert_eq!(StyleSpec::parse(w), StyleSpec::default(), "{w}");
        }
    }

    #[test]
    fn last_colour_wins_across_hex_and_theme_words() {
        assert_eq!(
            StyleSpec::parse("#39d353 warn").color,
            Some(SpanColor::Theme(ThemeColor::Warn))
        );
        assert_eq!(
            StyleSpec::parse("warn #39d353").color,
            Some(SpanColor::Rgb(0x39, 0xd3, 0x53))
        );
    }

    #[test]
    fn a_hex_style_marks_a_two_item_line_as_one_span() {
        let b = eval(r##"return { { "x", "#39d353" } }"##).unwrap();
        assert_eq!(texts(&b), vec![vec!["x"]]);
        assert_eq!(b[0][0].style.color, Some(SpanColor::Rgb(0x39, 0xd3, 0x53)));
    }

    #[test]
    fn malformed_hex_alone_leaves_a_two_item_line_as_two_spans() {
        let b = eval(r##"return { { "x", "#fff" } }"##).unwrap();
        assert_eq!(texts(&b), vec![vec!["x", "#fff"]]);
    }

    #[test]
    fn non_ascii_six_byte_hex_is_ignored() {
        assert_eq!("#ééé".len(), 7);
        assert_eq!(StyleSpec::parse("#ééé"), StyleSpec::default());
    }

    #[test]
    fn malformed_hex_keeps_an_earlier_colour() {
        assert_eq!(
            StyleSpec::parse("#39d353 #zzzzzz").color,
            Some(SpanColor::Rgb(0x39, 0xd3, 0x53))
        );
    }

    #[test]
    fn hex_resolves_the_same_in_every_theme_and_sets_no_background() {
        let spec = StyleSpec::parse("#39d353");
        for theme in [Theme::wsx(), Theme::nord(), Theme::ansi()] {
            let style = spec.resolve(&theme);
            assert_eq!(style.fg, Some(Color::Rgb(0x39, 0xd3, 0x53)));
            assert_eq!(style.bg, None);
        }
    }

    #[test]
    fn plain_strings_become_lines() {
        let b = eval(r#"return { "one", "two" }"#).unwrap();
        assert_eq!(texts(&b), vec![vec!["one"], vec!["two"]]);
    }

    #[test]
    fn a_string_return_splits_on_newlines() {
        let b = eval(r#"return "a\nb""#).unwrap();
        assert_eq!(texts(&b), vec![vec!["a"], vec!["b"]]);
    }

    #[test]
    fn span_forms_all_parse() {
        let b = eval(
            r#"return {
                { { "x", "ok" }, " ", { text = "y", style = "err bold" } },
                { "solo", "warn" },
                { text = "named" },
            }"#,
        )
        .unwrap();
        assert_eq!(
            texts(&b),
            vec![vec!["x", " ", "y"], vec!["solo"], vec!["named"]]
        );
        assert_eq!(b[0][0].style.color, Some(SpanColor::Theme(ThemeColor::Ok)));
        assert_eq!(b[0][2].style.color, Some(SpanColor::Theme(ThemeColor::Err)));
        assert_eq!(
            b[1][0].style.color,
            Some(SpanColor::Theme(ThemeColor::Warn))
        );
    }

    #[test]
    fn two_plain_strings_stay_two_spans() {
        let b = eval(r#"return { { "left ", "right" } }"#).unwrap();
        assert_eq!(texts(&b), vec![vec!["left ", "right"]]);
    }

    #[test]
    fn escapes_and_control_chars_are_stripped() {
        let b = eval("return { \"\\27[31mred\\27[0m\\tx\\a\" }").unwrap();
        assert_eq!(texts(&b), vec![vec!["red x"]]);
    }

    #[test]
    fn bad_values_report_the_line() {
        let e = eval("return { 'ok', { { true } } }").unwrap_err();
        assert!(e.contains("line 2"), "{e}");
        let e = eval("return 5").unwrap_err();
        assert!(e.contains("list of lines"), "{e}");
    }

    #[test]
    fn long_output_is_truncated() {
        let b = eval("local t = {} for i = 1, 600 do t[i] = 'x' end return t").unwrap();
        assert_eq!(b.len(), MAX_LINES + 1);
        // Lines split from one string count too.
        let b = eval("return { ('x\\n'):rep(600) }").unwrap();
        assert_eq!(b.len(), MAX_LINES + 1);
        // So do characters, and spans per line.
        let b = eval("local t = {} for i = 1, 100 do t[i] = ('y'):rep(1500) end return t").unwrap();
        assert!(b.iter().map(|l| l[0].text.len()).sum::<usize>() <= MAX_CHARS);
        assert_eq!(b.last().unwrap()[0].text, "… output truncated");
        let b = eval("local l = {} for i = 1, 500 do l[i] = 'z' end return { l }").unwrap();
        assert_eq!(b[0].len(), MAX_SPANS);
    }

    #[test]
    fn lines_with_ids_are_selectable() {
        let lua = Lua::new();
        let v: Value = lua
            .load(
                r##"return {
                    "heading",
                    { id = "a", { "#1", "code" }, " first" },
                    { id = 2, "solo", "warn" },
                    { id = "", "no id" },
                    { "plain" },
                }"##,
            )
            .eval()
            .unwrap();
        let r = parse_rendered(v).unwrap();
        assert_eq!(r.ids, vec![(1, "a".to_string()), (2, "2".to_string())]);
        assert_eq!(texts(&r.body)[1], vec!["#1", " first"]);
        assert_eq!(texts(&r.body)[2], vec!["solo"]);
    }

    #[test]
    fn a_bad_id_reports_the_line() {
        let e = eval("return { 'x', { id = {}, 'y' } }").unwrap_err();
        assert!(e.contains("line 2") && e.contains("id"), "{e}");
        let e = eval("return { { id = ('x'):rep(2000), 'y' } }").unwrap_err();
        assert!(e.contains("longer than"), "{e}");
    }

    #[test]
    fn ids_are_kept_as_given() {
        let lua = Lua::new();
        let v: Value = lua
            .load("return { { id = 'a\\tb\\27[0m', 'x' }, { id = 'a b', 'y' } }")
            .eval()
            .unwrap();
        let r = parse_rendered(v).unwrap();
        assert_eq!(r.ids[0].1, "a\tb\u{1b}[0m");
        assert_ne!(r.ids[0].1, r.ids[1].1);
    }

    #[test]
    fn ids_past_the_line_cap_are_dropped() {
        let lua = Lua::new();
        let v: Value = lua
            .load("local t = {} for i = 1, 600 do t[i] = { id = i, 'x' } end return t")
            .eval()
            .unwrap();
        let r = parse_rendered(v).unwrap();
        assert_eq!(r.ids.len(), MAX_LINES);
        assert!(r.ids.iter().all(|(i, _)| *i < MAX_LINES));
    }

    #[test]
    fn styles_resolve_against_the_theme() {
        let theme = Theme::default();
        let b = eval(r#"return { { { "x", "ok" } } }"#).unwrap();
        let lines = to_lines(&b, &theme);
        assert_eq!(lines[0].spans[0].style.fg, Some(theme.ok));
    }
}
