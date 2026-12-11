# Menubar dashboard grouping Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The menubar groups and orders each repo's workspaces like the dashboard.

**Architecture:** A pure `menubar/layout.rs` turns repos + cached rows + stored hide facts + dashboard prefs into ordered `RepoSection`s; `plugin.rs` renders sections, hidden groups as submenus.

**Tech Stack:** Rust, SwiftBar plugin text format.

**Spec:** `docs/superpowers/specs/2026-12-11-menubar-dashboard-grouping-design.md`

## Global Constraints

- No subprocesses in `wsx menubar plugin`; store reads only.
- Waybar output/order unchanged.
- Plain-text glyphs only (SF Mono): group glyph `⎇` for PR rules, none for tags.

## Review Focus

- A repo whose every workspace is hidden still shows its header + group rows (not "(no workspaces)").
- Hide facts read failure degrades to no grouping, never a blank menu.
- Group submenu actions keep the existing escaping (one `--` deeper per line).
- `hide_unused_repos` on with all repos empty → menu with no repo sections but the PM/footer intact.
- Unknown sort-mode value falls back to recency.

---

### Task 1: `RowInput.tags` + layout module

**Files:**
- Modify: `src/desktop/rows.rs` (add `pub tags: Vec<Arc<str>>`, filled from `ws.tags`)
- Modify: test constructors in `src/desktop/menubar/plugin.rs`, `src/desktop/menubar/pm.rs`
- Create: `src/desktop/menubar/layout.rs`; register in `mod.rs`

**Interfaces — Produces:**
- `pub(crate) struct Prefs { sort_mode: SortMode, pin_max_age_secs: u64, hide_unused_repos: bool }` with `Prefs::load(&Store) -> Prefs`.
- `pub(crate) struct RepoMeta { id: i64, name: String, sort_order: i64, rules: HideRules }`.
- `pub(crate) struct RepoSection<'a> { name: &'a str, shown: Vec<&'a RowInput>, groups: Vec<(HideRule, Vec<&'a RowInput>)> }`.
- `pub(crate) fn sections<'a>(repos: &'a [RepoMeta], rows: &'a [RowInput], hidden: &HashMap<WorkspaceId, HideRule>, prefs: &Prefs, now_ms: i64) -> Vec<RepoSection<'a>>`.
- `pub(crate) fn classify_all(store, rows, now_ms) -> HashMap<WorkspaceId, HideRule>` via `stored_facts` + `classify(lifecycle, false, tags)`; errors → empty map.

Sorting: wrapper implementing `SortRow`: status mapping per spec, `sort_ago_secs` from `reported_at` ms, name = slug. Groups in `rules.iter()` order, empty groups dropped.

- [x] Tests: `repos_follow_sort_order_then_id`, `hidden_rows_go_to_groups_in_rule_order`, `status_mode_puts_blocked_first`, `recency_mode_orders_by_reported_at`, `unused_repos_dropped_only_when_pref_on`, `all_hidden_repo_keeps_its_groups`.
- [x] Implement; `cargo test menubar::layout` passes.
- [x] Commit.

### Task 2: Render sections in `plugin.rs`

**Files:** Modify `src/desktop/menubar/plugin.rs`.

- `submenu_lines(r, bin)` gains a `depth` (prefix `"--".repeat(depth)`); top rows depth 1, grouped rows depth 2.
- `group_line(rule, n)` → `"{glyph }{label} · {n} hidden | {ROW_FONT}"`, glyph `⎇ ` only for PR rules.
- `render` takes `&[RepoSection]` instead of names; "(no workspaces)" only when a section has no shown and no groups.
- `plugin_document` builds metas from `repo::list`, calls `classify_all`, `Prefs::load`, `sections`.

- [x] Tests: `group_row_is_submenu_with_nested_rows`, `group_label_tag_has_no_glyph`, existing tests updated to new signature.
- [x] `cargo test menubar` + `cargo clippy --all-targets` clean.
- [x] Commit.

### Task 3: Docs

- [x] Update `docs/manual-tests/menubar.md` with a grouping check; commit with spec/plan.
