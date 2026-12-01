# Focus view gets the detail bar; Files becomes a built-in module

## Why

The detail bar has become more useful than the side panel. The repo focus
view should show the full bar instead of the panel. The panel's Files tab
(changed files vs base, Enter opens the full-screen diff with its minimap)
is the one panel feature worth keeping, so it moves into the bar as a
module.

## Goals

- Focus view: the full detail bar (header, containers, reply row), not
  the reply-only strip. The side panel starts closed there.
- A built-in `changed_files` module: the branch's changed files vs the
  repo's base, with per-file stats. Tab-focusable. Enter opens the
  existing diff viewer on the cursor's file, and `o` opens it in the editor.
- Built-in modules can be interactive, not just Lua ones.

## Non-goals

- Removing the side panel. The code stays, and `c` still opens it in the
  focus view.
- Changing the dashboard list's panel or the attached view's panel.
- Mouse clicks on module rows (no module supports them today).
- New Lua APIs (`ctx.changed_files`, `wsx.open_diff`).

## Approaches considered

1. **Built-in Rust module (picked).** Uses the already-polled
   `workspace_branch_lists` and the panel's `file_lines` row renderer, and
   opens `FileDiffModal` directly. Needs the module trait to let a built-in
   ask the app to do something.
2. **Lua module plus `ctx.changed_files` and `wsx.open_diff`.** More
   general, but it adds two public APIs to maintain and draws slower than
   a built-in.

## Design

### Focus view (`src/app/render/dashboard.rs`, `src/app/input/dashboard.rs`)
- Drop the `reply_only = focused_repo.is_some()` rule. The focus view
  sizes the bar like the list does. **Builder's call:** when the area is
  too short for the full bar, fall back to the reply-only strip there
  rather than hiding the bar.
- `DashboardState::focus_panel` defaults to closed
  (`src/ui/dashboard/mod.rs:348`). `leave_repo_focus` resets it to closed,
  not open (`src/app/input/dashboard.rs:159`). Update the doc comments
  that say the panel starts open.
- Remove the focus-view early return in `App::interactive_modules`
  (`src/app/module_focus.rs`) so Tab reaches modules there.

### Interactive built-ins (`src/ui/detail_modules/mod.rs`, `src/app/module_focus.rs`)
- Change `DetailModule::invoke` to return `Result<Option<ModuleEffect>, String>`.
  `ModuleEffect` is a new enum of things a built-in asks the app to do:
  `OpenFileDiff { path }` and `EditFile { path }`. Lua modules return
  `Ok(None)`, since their requests already go through the worker outbox.
- `module_focus::handle_key` takes `&SharedApp` and carries out the effect.
- A built-in's `selectable(target)` comes from its last render. The
  module keeps a `Mutex<HashMap<BarTarget, Vec<(usize, String)>>>` that
  `lines_and_ids` fills. Same contract as Lua: a highlight never lands on
  a row from a different render.

### `changed_files` module (`src/ui/detail_modules/changed_files.rs`)
- id `changed_files`, title `FILES`, description "Files changed on the
  branch vs base; Enter opens the diff".
- `DetailContext` gains `files: &[ChangedFile]` and `base: Option<&str>`.
  They are filled from `workspace_branch_lists`, guarded on the current
  base just like `commits` is (`src/app/render/dashboard.rs:285`).
- Body: the panel's `file_lines` (made `pub(crate)`), with the cursor
  highlighted while the module has focus. Empty states match the panel:
  "loading…" and "No files changed against {base}." Selectable id: the
  file's path.
- Actions: Enter means diff, `o` means editor.
- Not added to the default layout (existing users have saved layouts).
  It shows up in the layout editor's module menu.

### Diff viewer (`src/app/input/modal/file_diff.rs`)
- Split `open` so it takes the files, base and worktree directly. The
  side panel and the module both call it.
- `FileDiffModal` records where it was opened from (side panel, or a
  module id). `[` / `]` move that origin's cursor: the panel's
  `file_cursor`, or `module_cursor[id] = path`.

## Testing

- Unit: `changed_files` rows, empty states and selectable ids. `invoke`
  returns the right effect, and refuses an id not in the last render.
- Input: in the focus view, Tab reaches `changed_files`, `j` moves the
  cursor, and Enter opens `Modal::FileDiff` on that file. `]` in the
  viewer moves the module cursor. The focus view starts with the panel
  closed, and `c` opens it.
- Render: the focus view draws the full bar.
- Manual test doc: `docs/manual-tests/` entry for the focus-view bar plus
  Files module. The book's detail-bar modules page lists `changed_files`.

## Left to the builder

- The commit split (suggested: trait effects → module → diff viewer
  origin → focus view → docs).
- Exact styling of the cursor row, reusing the panel's.
