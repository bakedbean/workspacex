# Detail bar: boxed containers

## Why

On the dashboard, the detail bar's body is drawn in the same visual language
as the workspace list above it: thin full-width `─` rules, `│` separators and
plain-text module titles. With several rows and stacked modules, it's hard to
see where one module ends and the next begins. The main goal is telling modules
apart inside the bar. Telling the bar apart from the list is secondary.

## Goals

- Each container reads as a distinct panel, and stacked modules inside a
  container read as distinct sections.
- The focused module (module focus) is obvious at a glance.
- Applies everywhere `render_body_region` draws: the workspace bar and the repo
  bar.

## Non-goals

- No new config option or theme field. Boxed becomes the only style.
- No change to scrolling, hit-testing, column dragging or the layout editor's
  model. All of these stay per container ("slot").
- No change to the header strip, chip row, reply row or `bottom_rule`.

## Anti-goals

- Borders that break or open up when a container's content overflows or
  scrolls.
- Bright borders competing with content. Today's body rules use `dim_style`
  (`#b5b5b5` in the wsx theme), which is part of why everything blends.

## Approaches considered

1. **One box per container, with titled dividers between stacked modules.**
   Picked. The box frames the container's viewport, so its border stays whole
   under scrolling. All per-slot state is unchanged. A single-module container
   looks exactly like the "boxed modules" mockup.
2. A separate box for every module, drawn into the scrolling content. Rejected:
   overflow cuts boxes open at the top or bottom, and it costs 2 rows per
   module.
3. A separate box for every module, each with a fixed height and its own
   scrolling. Rejected: scroll state, mouse routing and focus-follow all move
   from per container to per module. That's a large change for little visible
   gain over option 1.

## Design

```
╭─ SESSION SUMMARY ──╮ ╭─ RECENT FILES ─────╮
│ Goal: restyle …    │ │ src/ui/detail.rs + │
│ State: reading …   │ ├─ PROCESSES ────────┤
╰────────────────────╯ ╰────────────────────╯
╭─ COMMITS ──────────╮ ╭─ SUBAGENTS ────────╮
│ 3ffab57 feat(mob…  │ │ ● Explore — theme  │
╰────────────────────╯ ╰────────────────────╯
```

- **Box:** each container is a rounded border (`╭╮╰╯`), with the first module's
  title set into the top edge: `╭─ TITLE ─…╮`. The content area is the inner
  rect, 2 columns and 2 rows smaller than today's container.
- **Stacked modules:** a divider row `├─ TITLE ─…┤` takes the place of the
  current title row plus blank gap line. The divider is part of the scrolling
  content (built in `render_container`'s virtual line list). It is drawn across
  the full box width, so it meets the side borders as `├` and `┤`. The first
  module's title lives in the top border, not in the content. This keeps the
  scroll model: the viewport scrolls the body lines and dividers, and the box
  stays fixed.
- **Focus actions:** a focused module's action hints (`⏎ start · o open · esc`)
  go after its title, in the border or divider, as they do after the title row
  today.
- **Layout:** the full-width top, bottom and between-row rules go away, along
  with the `┬┴┼` junction pass. The boxes of adjacent rows stack directly on top
  of each other. Containers in a row are separated by a 1-cell gap; that cell
  is the drag handle, which keeps `detail_separator_at` working unchanged.
  `columns[row]` becomes the box rects themselves, since they already include
  the border rows, so the `y - 1` and `height + 2` widening goes away.
  `container_rects` are the outer box rects.
- **Height:** each shown row needs 3 lines (top border, at least 1 content line,
  bottom border). Rows that don't fit drop off the bottom, as they do today. The
  body region's minimum is already 3, so at least one row always fits. That
  makes a separate fallback to rules unnecessary, which differs from what I
  floated earlier. A single-row bar has the same content height as today: 2
  border rows replace 2 rules.
- **Narrow (< 80 cols):** the current "first non-empty container per row"
  collapse is unchanged.
- **Colors:** unfocused borders use `theme.rule_style()`, a step darker than
  `dim`. Titles use `theme.header_fg`, bold. The focused container's border and
  its focused module's title or divider use `theme.code`, the hue already used
  for the focused module's action hints. My call; easy to swap.
- **Unknown module id:** shown as a divider or top title of `[unknown: id]` in
  `dim`, with no body.

## Left to the builder

- How to build the title border: a ratatui `Block` with `BorderType::Rounded`
  and a title, or hand-built lines.
- Truncating titles and hints at narrow container widths. The title is never
  dropped before the hints.
- Rewriting the existing separator and junction tests
  (`body_renders_vertical_separator_between_containers`,
  `rows_stack_with_a_rule_and_junctions_between_them`,
  `aligned_separators_cross_between_rows`) and the column-resize tests'
  expected rects to match the box geometry.
- Updating demo stills if any capture the detail bar.

## Addendum: brighter borders, boxed reply, `bottom_rule` retired

Follow-up after review in PR #526, at the user's request:

- **Border colour:** box borders use `theme.dim_style()`, the colour of the old
  rule under the reply row, not `rule_style()`. Focused boxes stay `theme.code`.
- **Reply box:** the workspace bar's chip row (when present) and reply row sit
  in their own rounded box under the module boxes. It has no title. Its border
  is `theme.code` while the reply is focused, and `dim` otherwise. The repo
  focus view's reply-only strip is the same box, holding just the reply row.
- **`bottom_rule` retired:** the field is dropped from `DetailBarConfig`. Old
  JSON that sets it still loads (unknown fields are ignored on read and kept on
  save), and the setting does nothing. Bottom borders separate every bar from
  the footer, including the repo header bar, which loses its bottom rule.
- **Height:** `chrome_rows()` is the header plus the reply box (1 + 3 = 4), or
  just the header (1) without a reply row. The body is 3 lines per boxed row,
  so `rows_floor = chrome_rows() + 3n` and `minimum_height` is at least
  `chrome_rows() + 3`. A workspace bar with no modules is the header plus the
  reply box; it no longer has two empty rules.
