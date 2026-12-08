# Detail Bar Boxed Containers Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Draw each dashboard detail-bar container as a rounded box, with its first module's title in the top border and a `├─ TITLE ─┤` divider before each further stacked module. This replaces today's full-width rules and `┬┴┼` junctions.

**Architecture:** All changes are in `src/ui/dashboard/detail.rs`. `render_body_region` stops drawing rules and junctions. It lays out each row's containers with a 1-cell gap between them, and every shown row needs 3 lines. `render_container` draws the box around its area and renders the scrolling content (body lines plus dividers) into the inner rect. It then patches `├` and `┤` onto the side borders at each visible divider row. Scroll state, hit-testing and column dragging stay per container ("slot").

**Tech Stack:** Rust, ratatui (`Block`, `BorderType::Rounded`, `Paragraph`, `TestBackend`).

**Spec:** `docs/superpowers/specs/2026-12-08-detail-bar-boxed-modules-design.md`

## Global Constraints

- Boxed is the only style. No new config option and no new `Theme` field.
- Unfocused border: `theme.rule_style()`. Titles: `theme.header_fg`, bold. Focused container border and focused module title: `theme.code`.
- Top border reads `╭─ TITLE ─…╮`. A divider reads `├─ TITLE ─…┤`. Corners are rounded (`╭╮╰╯`).
- An unknown module id shows `[unknown: <id>]` in `theme.dim` as its title, with no body.
- `container_rects` and `columns[row]` are the outer box rects. The 1-cell gap right of a box is the drag handle. `detail_separator_at` in `src/app/input/mouse.rs` stays unchanged.
- Rows that can't get 3 lines drop off the bottom. There is no fallback to rules.
- A bar with no body (`!cfg.has_body()`) still draws its two plain rules, as today.
- Narrow (< 80 cols) collapse is unchanged.
- Comments: 2–4 lines, terse (user rule).

## Review Focus

1. **Scrolling past a divider:** when a divider sits on the first or last inner row, or scrolls out, the box stays closed. `├` and `┤` appear only on rows that show a divider, and rows without one show `│`. *(Task 2: `scrolled_divider_keeps_the_box_closed`.)*
2. **Narrow container (12 cols, the drag minimum) with a long title and focus hints:** the border stays exactly the box width and ends in `╮`. The title is clipped before it overflows. *(Task 2: `narrow_box_clips_its_title_inside_the_border`.)*
3. **Column drag after the geometry change:** the gap cell still hits `detail_separator_at`. Saved proportional widths keep giving `80/40/40` at 162 cols. *(Task 3: existing `detail_bar_column_resize.rs` tests must pass unchanged.)*
4. **Focused module's selected line in a box shorter than the content:** the selected line stays in view inside the inner rect, not under the bottom border. *(Task 2: `focused_line_scrolls_into_the_inner_rect`.)*
5. **Bar with 2 rows at minimum height:** only rows that get 3 lines draw, and none overlap the reply row. *(Task 1: `rows_that_cannot_get_three_lines_drop_off_the_bottom`.)*

---

### Task 1: Body region geometry, without rules

**Files:**
- Modify: `src/ui/dashboard/detail.rs`. That's `render_body_region` (~522–728) and the `DetailDrawOutput` doc comments (~100–116).
- Test: the `#[cfg(test)]` module in the same file.

**Interfaces:**
- Produces: unchanged `fn render_body_region(f, area, inputs, theme) -> BodyRects`. In each row, the containers' rects are separated by exactly 1 column. Rows stack with no line between them. `columns[r]` equals that row's container rects (no `y - 1` / `height + 2` widening). Task 2 relies on every rect passed to `render_container` being at least 3 tall.

- [ ] **Step 1: Rewrite the layout tests to the new geometry**

Delete `body_renders_vertical_separator_between_containers` and `aligned_separators_cross_between_rows` (Task 2 re-adds glyph coverage). Change the others as follows, keeping their setup:

```rust
// rows_stack_with_a_rule_and_junctions_between_them → rename rows_stack_directly
// (120x16, rows [[summary],[chat]] / [[processes],[recent_files],[agents]])
let rects: Vec<Rect> = out.container_rects.iter().flatten().copied().collect();
assert_eq!(rects.len(), 5);
assert_eq!(rects[0].y + rects[0].height, rects[2].y, "row 2 starts right under row 1");
assert_eq!(rects[0].x + rects[0].width + 1, rects[1].x, "1-cell gap");
assert_eq!(out.columns[1], rects[2..5].to_vec(), "columns are the container rects");
assert_eq!(offsets.len(), 5);

// rows_without_modules_take_no_space (120x10): the populated row gets the whole body region
assert_eq!(drawn[0].1.height, 7);

// rows_that_cannot_get_a_line_drop_off_the_bottom → rename rows_that_cannot_get_three_lines_drop_off_the_bottom
// (6 rows, 120x10: body region 7 lines → 2 rows fit)
assert_eq!(out.container_rects.len(), 6);
assert_eq!(out.container_rects.iter().flatten().count(), 2);
assert!(out.container_rects.iter().flatten().all(|r| r.height >= 3));
let reply_y = 8; // header 0, body 1..=7, reply 8, bottom rule 9
assert!(out.container_rects.iter().flatten().all(|r| r.y + r.height <= reply_y));
```

`rows_stack_directly` needs a `DetailDrawOutput`. Draw it the way `aligned_separators_cross_between_rows` does today, with `TestBackend` and `out = render(...)`.

- [ ] **Step 2: Run, expect failures**

Run: `cargo test --lib ui::dashboard::detail::tests`
Expected: FAIL in the three rewritten tests (heights 5 vs 7, gap 0 vs 1, row count 3 vs 2).

- [ ] **Step 3: Change `render_body_region`**

- When `!cfg.has_body()`, keep drawing the top and bottom rules and return, as today.
- Otherwise draw no rules. Use `content_h = area.height` and `fit = content_h / 3`, and truncate `shown` to `fit.max(1)`.
- Split vertically with `Constraint::Fill(1)` per row and no rule chunks.
- Keep the horizontal split, with a `Length(1)` gap chunk between containers. Don't paint anything in the gap.
- Remove the `│` painting, the `junctions` map and the junction pass.
- Set `columns[*r]` to the content chunks themselves.
- Update the `columns` and `container_rects` doc comments to say "box rect".

- [ ] **Step 4: Run the tests**

Run: `cargo test --lib ui::dashboard::detail::tests`
Expected: PASS. Then run `cargo test --lib app::input::tests::detail_bar_column_resize`: PASS unchanged.

- [ ] **Step 5: Commit**

```bash
git add src/ui/dashboard/detail.rs
git commit -m "refactor(detail-bar): lay out body rows without rules or junctions"
```

### Task 2: Boxed containers with titled dividers

**Files:**
- Modify: `src/ui/dashboard/detail.rs`. That's `render_container` (~730–820) and `action_hints` (reused as is).
- Test: the same file's test module. Update the existing `render_container_*` tests' comments and expectations where the title row moved into the border. `render_container_clamps_offset_when_content_shrinks` still expects `offset == 0`.

**Interfaces:**
- Consumes: Task 1's guarantee that `area.height >= 3`. Below 3 rows or 3 columns, draw nothing.
- Produces: unchanged signature `fn render_container(f, area, module_ids: &[String], subject, reg, theme, offset: &mut u16, focus: Option<ModuleFocus<'_>>)`. `*offset` now indexes the content lines inside the box (body lines and dividers), not counting the first title.

- [ ] **Step 1: Write the failing tests**

Add a helper `fn draw_container(w: u16, h: u16, ids: &[&str], offset: u16, focus: Option<ModuleFocus<'_>>) -> (Buffer, Theme)` that wraps the existing `render_container_*` setup, using `Theme::wsx()`. Also add `fn row(buf, y) -> String`. Then:

```rust
#[test]
fn container_draws_a_rounded_box_titled_in_the_top_border() {
    let (buf, _) = draw_container(30, 5, &["processes"], 0, None);
    assert!(row(&buf, 0).starts_with("╭─ PROCESSES ─"));
    assert!(row(&buf, 0).ends_with('╮'));
    assert!(row(&buf, 4).starts_with('╰') && row(&buf, 4).ends_with('╯'));
    for y in 1..4 { assert!(row(&buf, y).starts_with('│') && row(&buf, y).ends_with('│')); }
}

#[test]
fn stacked_modules_get_a_divider_not_a_gap() {
    let (buf, _) = draw_container(40, 10, &["processes", "session_summary"], 0, None);
    // border, processes' one body line (the dash), then the divider
    assert!(row(&buf, 2).starts_with("├─ SESSION SUMMARY ─"), "{}", row(&buf, 2));
    assert!(row(&buf, 2).ends_with('┤'));
}

#[test]
fn scrolled_divider_keeps_the_box_closed() {
    // 4 tall: inner rows 1..=2 show content lines [1, 3) = divider, summary body
    let (buf, _) = draw_container(40, 4, &["processes", "session_summary"], 1, None);
    assert!(row(&buf, 1).starts_with('├') && row(&buf, 1).ends_with('┤'));
    assert!(row(&buf, 2).starts_with('│') && row(&buf, 2).ends_with('│'));
    assert!(row(&buf, 3).starts_with('╰'));
    // divider below the viewport (1 inner row shows summary's first line): no tee anywhere
    let (buf, _) = draw_container(40, 3, &["session_summary", "processes"], 0, None);
    assert!((0..3).all(|y| !row(&buf, y).contains('├')));
}

#[test]
fn focused_container_borders_in_the_code_colour() {
    let focus = Some(ModuleFocus { id: "processes", cursor: None });
    let (buf, theme) = draw_container(30, 5, &["processes"], 0, focus);
    assert_eq!(buf[(0, 0)].fg, theme.code);
    assert_eq!(buf[(3, 0)].fg, theme.code, "focused title");
    let (buf, theme) = draw_container(30, 5, &["processes"], 0, None);
    assert_eq!(buf[(0, 0)].fg, theme.rule);
    assert_eq!(buf[(3, 0)].fg, theme.header_fg);
}

#[test]
fn narrow_box_clips_its_title_inside_the_border() {
    let focus = Some(ModuleFocus { id: "session_summary", cursor: None });
    let (buf, _) = draw_container(12, 4, &["session_summary"], 0, focus);
    let top = row(&buf, 0);
    assert_eq!(top.chars().count(), 12);
    assert!(top.starts_with('╭') && top.ends_with('╮'), "{top}");
}

#[test]
fn unknown_module_is_titled_in_the_border() {
    let (buf, _) = draw_container(30, 4, &["nope"], 0, None);
    assert!(row(&buf, 0).contains("[unknown: nope]"));
}
```

`focused_line_scrolls_into_the_inner_rect` uses the existing module-focus test setup in this file (or `src/app/input/tests/detail_module_focus.rs`'s fixture, if this file has no module with selectable lines). Focus a module whose selected line is the last content line in a box with 2 inner rows. Assert that the highlighted cells (`bg == theme.selected_bg`) sit on a row in `1..=2`, never on row 0 or row 3.

- [ ] **Step 2: Run, expect failures**

Run: `cargo test --lib ui::dashboard::detail::tests`
Expected: FAIL. There are no box glyphs yet.

- [ ] **Step 3: Rework `render_container`**

- Compute `focused_here = focus.filter(|fc| module_ids.iter().any(|id| id == fc.id))`. The border style is `Style::default().fg(theme.code)` when `focused_here` is set, else `theme.rule_style()`.
- Build a title line per module: `TITLE` bold in `theme.header_fg` (`theme.code` if it's the focused module), plus `action_hints` when focused. Unknown ids get `[unknown: id]` in `theme.dim_style()`.
- Draw `Block::bordered().border_type(BorderType::Rounded).border_style(..)` over `area`. Its title is `"─ "` (border style) + the first module's title line + `" "`. Clip the title to `area.width - 2`.
- Content (virtual lines): the first module's body, then for each further module a divider line, `"─ "` + title + `" "` + `"─"` filling to the inner width (border style), then its body. Drop the blank gap lines. Record each divider's index in `dividers: Vec<usize>`.
- Keep the scroll, clamp and selected-in-view logic, against the inner height. The selected-line index math shifts because the first title is no longer a content line.
- Render the visible slice into `block.inner(area)`. Then, for each divider index within `[start, end)`, set the cells at `(area.x, y)` and `(area.right() - 1, y)` to `├` and `┤` in the border style.

- [ ] **Step 4: Run the tests**

Run: `cargo test --lib ui::dashboard::detail::tests`
Expected: PASS, including the updated `render_container_*` and Task 1 tests.

- [ ] **Step 5: Re-add body-level glyph coverage**

Add `default_bar_draws_three_boxes` (default config, 120x10):

```rust
let body: Vec<&str> = lines[1..reply_idx].to_vec(); // 7 rows
assert_eq!(body[0].matches('╭').count(), 3);
assert_eq!(body[0].matches('╮').count(), 3);
assert_eq!(body[body.len() - 1].matches('╰').count(), 3);
for r in &body[1..body.len() - 1] { assert_eq!(r.matches(['│', '├', '┤']).count(), 6, "{r:?}"); }
assert!(!text.contains('┼') && !text.contains('┬') && !text.contains('┴'));
```

Run: `cargo test --lib ui::dashboard::detail::tests::default_bar_draws_three_boxes`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add src/ui/dashboard/detail.rs
git commit -m "feat(detail-bar): box each container and divide stacked modules"
```

### Task 3: Whole-suite fallout and visual check

**Files:**
- Modify: whatever tests outside `detail.rs` assert on the old body geometry or glyphs. Likely candidates: `src/app/render/dashboard.rs` tests, `src/app/input/tests/{detail_module_focus,detail_bar_focus,repo_focus,changed_files}.rs`, `src/ui/dashboard/tests.rs`. Change only expectations, not behaviour. If a failure points to a behaviour bug, fix it in `detail.rs`.

**Interfaces:**
- Consumes: Tasks 1–2.

- [ ] **Step 1: Run the full suite and lints**

Run: `cargo test && cargo clippy --all-targets -- -D warnings && cargo fmt --check`
Expected: list every failure. Each one should trace to a moved title row (now in the border), a container rect that's now the outer box, or a missing `─`/`┬`/`┴`.

- [ ] **Step 2: Update each failing expectation to the box geometry**

The `detail_bar_column_resize.rs` tests must pass without edits (Review Focus 3). If any of them fails, the gap/drag-handle geometry is wrong. Fix `render_body_region`, not the test.

- [ ] **Step 3: Re-run**

Run: `cargo test && cargo clippy --all-targets -- -D warnings && cargo fmt --check`
Expected: all pass, with no warnings.

- [ ] **Step 4: Visual check in the real app**

Build with `cargo build`, then follow `demo/README.md` (sandbox bootstrap). Run `WSX_BIN=./target/debug/wsx demo/stills/modules.sh` and look at `modules-widgets-*.png` (two-row bar, one module focused) and `modules-repobar-1.png`. Expected: rounded boxes, titles in the borders, the focused box teal, and no stray junction glyphs. Don't commit regenerated site images; that's out of scope.

- [ ] **Step 5: Commit**

```bash
git add -A src
git commit -m "test(detail-bar): update expectations for boxed containers"
```
