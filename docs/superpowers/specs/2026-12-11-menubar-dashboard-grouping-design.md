# Menubar mirrors dashboard grouping — design

## Intent

The macOS menubar lists each repo's workspaces flat and alphabetically. The
user wants it to mirror the dashboard's organisation as closely as the
store allows, so the two surfaces read the same.

## Goals

- **Hide-rule groups.** Per repo: shown rows first, then one row per hide
  rule that matches anything — `⎇ merged · 4 hidden` / `#parked · 2 hidden` —
  in the repo's rule order. Each group row is a submenu holding its
  workspaces, each with the same action submenu as today (nested a level
  deeper).
- **Repo order** by `(sort_order, id)` like `by_repo::order_repos`.
- **Workspace order** (shown rows and within each group) by the
  `dashboard_sort_mode` setting via the shared `sort::order_workspaces`,
  with `dashboard_blocked_pin_max_age_secs` honoured.
- **Unused repos** omitted when `dashboard_hide_unused_repos` is on (a repo
  with no workspaces at all).

## Non-goals

- Mirroring per-session expand/collapse state (in-memory only in the TUI).
  Submenus are the natural "collapsed" form.
- Changing waybar/Linux ordering. `collect_rows_cached` stays shared and
  untouched in order.
- Header count semantics: still every workspace.

## Constraints

- Cache-only: no subprocesses in `wsx menubar plugin`.
- Hide classification uses the store-only `hide_rules::stored_facts`
  (same path as mobile and `shared list`); `live = false`.
- Recency's terminal-activity timestamp isn't persisted; the menubar uses
  `status.reported_at` (ms) as last activity. Approximate, documented.
- ReportedState → dashboard `Status` for sorting: Blocked→Question,
  Waiting→Waiting, Working/Busy→Thinking, Done→Complete, none→Idle.

## Approaches

1. **Menubar-local layout module (chosen).** New
   `src/desktop/menubar/layout.rs` builds `RepoSection { name, shown,
   groups }` from repos + rows + facts + prefs; `plugin.rs` renders it.
   Pure and unit-testable; reuses `order_workspaces` via `SortRow`.
2. Reorder inside `desktop::rows` — rejected: changes waybar too.
3. Reuse `ui::dashboard` view builders — rejected: they depend on
   `App`-level live state (sessions, activity) the plugin doesn't have.

## Left to the builder

- `RowInput` gains `tags` so classification can test tag rules.
- Group label text uses `HideRule::label()` plus the plain-text lifecycle
  glyph when one exists (no nerd fonts in SF Mono).
- The PM submenu's own ordering is out of scope.
