# Focus View Detail Bar + `changed_files` Module Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The repo focus view shows the full detail bar, with the side panel closed by default. A new built-in `changed_files` module lists the branch's changed files and opens the existing diff viewer.

**Architecture:** `DetailModule::invoke` returns an optional `ModuleEffect` that `module_focus::handle_key` carries out with app access. `changed_files` caches its last render's selectable ids per `BarTarget`. `FileDiffModal` remembers its origin (side panel or module) so `[` / `]` move the right cursor. The focus view stops forcing the reply-only bar and the open panel.

**Tech Stack:** Rust, ratatui, crossterm, tokio.

**Spec:** `docs/superpowers/specs/2026-12-01-focus-view-detail-bar-design.md`

## Global Constraints

- Module id `changed_files`, title `FILES`, description `Files changed on the branch vs base; Enter opens the diff`.
- Empty states copied from the panel: `loading…` and `No files changed against {base}.`
- Actions: `enter` (label `diff`), `o` (label `edit`).
- Side panel code is not removed. `c` still toggles it in the focus view.
- Code comments terse (2–4 lines). No Claude attribution in commits. Commit locally; never push.
- Gate per task: `cargo test` passes and `cargo clippy --all-targets -- -D warnings` is clean.

## Review Focus

1. **Base branch changes while lists are stale.** The module must show `loading…`, not the old base's files. Same guard as `commits` (Task 2 test `stale_base_shows_loading`).
2. **The cursor's file vanishes between draw and Enter** (the agent reverted it). `invoke` refuses an id not in the last render, and the effect handler ignores a path no longer in the lists (Task 3 test `enter_on_a_path_gone_from_the_lists_does_nothing`).
3. **A short terminal in the focus view.** The bar falls back to reply-only instead of disappearing or crushing the rows (Task 4 test `a_short_focus_view_keeps_the_reply_row`).
4. **`[` / `]` in a viewer opened from the module** move `module_cursor`, not the hidden side panel's `file_cursor` (Task 3 test `brackets_in_a_module_opened_viewer_move_the_module_cursor`).
5. **A deleted file with `o`.** It raises the existing "deleted on this branch" error modal, not a panic (Task 3 test `o_on_a_deleted_file_explains_itself`).

---

### Task 1: Module effects in the trait

**Files:**
- Modify: `src/ui/detail_modules/mod.rs` (trait `invoke`, new `ModuleEffect`)
- Modify: `src/ui/detail_modules/lua/mod.rs:53` (return `Ok(None)` wrapper)
- Modify: `src/app/module_focus.rs` (`handle_key` gains `shared`, matches the effect)
- Modify: `src/app/input/dashboard.rs:539` (pass `shared`)
- Test: `src/app/input/tests/detail_module_focus.rs`

**Interfaces:**
- Produces:
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub enum ModuleEffect { OpenFileDiff { path: String }, EditFile { path: String } }
  fn invoke(&self, target: BarTarget, key: lua::ActionKey, id: &str)
      -> Result<Option<ModuleEffect>, String>;
  pub(crate) fn handle_key(app: &mut App, shared: &SharedApp, k: KeyEvent) -> bool;
  ```
- In this task, `handle_key` matches `Some(effect)` by calling `crate::app::module_effect::run(app, shared, target, &id, effect)`. That is a new file `src/app/module_effect.rs` with a stub `run` that does nothing; Task 3 fills it in.

- [ ] **Step 1:** Change the trait signature and the Lua impl (`self.worker.invoke(...).map(|()| None)`). Thread `shared` through `handle_key` and its single call site.
- [ ] **Step 2:** `cargo test detail_module_focus`. Expected: all existing Lua action tests pass unchanged.
- [ ] **Step 3:** Commit: `refactor(detail-modules): let invoke return a ModuleEffect for the app to run`.

### Task 2: `changed_files` module

**Files:**
- Create: `src/ui/detail_modules/changed_files.rs`
- Modify: `src/ui/detail_modules/mod.rs` (`DetailContext` gains `files`, `base`; `register_builtins`; `stub_context`)
- Modify: `src/ui/dashboard/side_panel.rs:767` (`file_lines` → `pub(crate)`)
- Modify: `src/ui/dashboard/detail.rs` (`DetailInputs` gains `files`, `base`; passed into `DetailContext`; test literals)
- Modify: `src/ui/detail_modules/git.rs` tests, and every other `DetailContext {` literal (`files: &[], base: None`)
- Modify: `src/app/render/dashboard.rs:~285` (fill from `workspace_branch_lists` with the same base guard as `commits`)

**Interfaces:**
- Consumes: `ModuleEffect` (Task 1); `side_panel::file_lines(files, width, None, theme) -> (Vec<Line>, Vec<(line_idx, file_idx)>)`.
- Produces:
  - `DetailContext.files: Option<&'a [ChangedFile]>` (`None` = not polled for this base yet) and `DetailContext.base: Option<&'a str>`.
  - `pub struct ChangedFiles { last: Mutex<HashMap<BarTarget, Vec<(usize, String)>>> }` with `ChangedFiles::new()`. `selectable(target)` returns `last[target]`. `lines_and_ids` maps `file_lines`' `(line, file_idx)` to `(line, files[file_idx].path.clone())` and stores the result under `BarTarget::Workspace(ctx.workspace.id)`. `invoke` checks that `id` is in `last[target]`, else `Err("that file is no longer listed")`, and maps Enter to `OpenFileDiff`, `o` to `EditFile`.
  - `actions()` returns a `static`/`OnceLock` slice of two `ActionDef`s, labels `diff` and `edit`.

- [ ] **Step 1: Failing tests** in `changed_files.rs`:
  - `id_title_and_actions`: id `changed_files`, title `FILES`, action keys `[Enter, Char('o')]`.
  - `stale_base_shows_loading`: `files: None` → one line containing `loading…`, no selectable ids.
  - `no_files_says_so`: `files: Some(&[])`, `base: Some("main")` → a line containing `No files changed against main.`
  - `ids_are_paths_on_their_rows`: two files `a.rs`, `b/c.rs` → the ids, in order, are `["a.rs","b/c.rs"]`, and each id's line index renders that path.
  - `invoke_maps_keys_to_effects`: after `lines_and_ids`, `invoke(Enter, "a.rs") == Ok(Some(OpenFileDiff{path:"a.rs"}))`, `invoke(Char('o'), "a.rs") == Ok(Some(EditFile{..}))`, and `invoke(Enter, "gone.rs")` is `Err`.
- [ ] **Step 2:** `cargo test changed_files`. Expected: FAIL (module missing).
- [ ] **Step 3:** Implement. Register it in `register_builtins` after `recent_files`.
- [ ] **Step 4:** `cargo test`. Expected: PASS, including `register_builtins` tests.
- [ ] **Step 5:** Commit: `feat(detail-modules): changed_files built-in lists the branch's files vs base`.

### Task 3: Effects open the diff viewer and editor

**Files:**
- Modify: `src/app/module_effect.rs` (fill in `run`)
- Modify: `src/ui/modal/file_diff.rs` (`FileDiffModal` gains `pub origin: DiffOrigin`)
- Modify: `src/app/input/modal/file_diff.rs` (split `open`; `step` honours the origin)
- Modify: `src/app/input/side_panel.rs` (callers pass `DiffOrigin::SidePanel`)
- Test: `src/app/input/tests/module_open.rs` or a new `src/app/input/tests/changed_files.rs`

**Interfaces:**
- Consumes: `ModuleEffect`, `ChangedFiles` (Tasks 1–2).
- Produces:
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub enum DiffOrigin { SidePanel, Module(String) }
  pub(crate) fn open_files(app: &mut App, shared: &SharedApp, ws: WorkspaceId,
      worktree: PathBuf, base: String, files: Arc<Vec<ChangedFile>>,
      index: usize, origin: DiffOrigin);
  ```
  The existing `open(app, shared, ws, index)` becomes a thin wrapper that calls `open_files(.., DiffOrigin::SidePanel)`. `step` sets `module_cursor[id] = files[index].path` for `Module(id)`, else the panel cursor as today. `run` looks up `workspace_branch_lists[ws]` (base-guarded), finds the path's index (missing → no-op), and calls `open_files` or `side_panel::edit_file(app, &worktree, file, 1)`. An `Err` from the editor becomes `Modal::Error`.

- [ ] **Step 1: Failing tests.** Fixture: a workspace with `detail_bar_config` `{"containers": [["changed_files"]]}` and `workspace_branch_lists` seeded with base `main` and files `a.rs`, `b.rs` (base set on the repo):
  - `tab_focuses_changed_files_and_enter_opens_the_diff`: Tab → `PaneFocus::DetailModule`, `j`, Enter → `Modal::FileDiff` with `index == 1` and origin `Module("changed_files")`.
  - `brackets_in_a_module_opened_viewer_move_the_module_cursor`: after the above, `[` → `app.module_cursor["changed_files"] == "a.rs"`, and the side panel's `file_cursor` is unchanged.
  - `enter_on_a_path_gone_from_the_lists_does_nothing`: draw, then reseed the lists without `b.rs`, cursor on `b.rs`, Enter → `app.modal.is_none()`.
  - `o_on_a_deleted_file_explains_itself`: worktree lacks `a.rs`, `o` → `Modal::Error` whose message contains `deleted on this branch`.
- [ ] **Step 2:** Run them. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** `cargo test`. Expected: PASS, including the existing side-panel diff tests in `tests/side_panel.rs`.
- [ ] **Step 5:** Commit: `feat(detail-modules): changed_files opens the diff viewer and editor`.

### Task 4: Focus view shows the full bar; panel starts closed

**Files:**
- Modify: `src/app/render/dashboard.rs:41-62` (`reply_only` rule)
- Modify: `src/app/module_focus.rs` (`interactive_modules`: drop the `focused_repo` early return and its doc line)
- Modify: `src/ui/dashboard/mod.rs:155,348` (default closed, doc comment)
- Modify: `src/app/input/dashboard.rs:157-160` (`leave_repo_focus` resets to closed, comment)
- Modify: `src/ui/dashboard/side_panel.rs:20` (module doc: "starts closed")
- Test: `src/app/input/tests/repo_focus.rs` (update `the_focus_panel_starts_open_and_switches_tabs`, `entering_the_focus_view_reopens_its_panel`, and any other test that assumes it starts open)

**Interfaces:**
- Rule: `reply_only = focused_repo.is_some() && area.height < detail_cfg.minimum_height() + 10`. In the focus view the bar stays visible either way, so the `reply_only ||` branch of `detail_visible` keeps it.

- [ ] **Step 1: Failing tests** in `repo_focus.rs`:
  - `the_focus_view_starts_with_the_panel_closed`: `f` on a header → `!focus_panel.open`. `c` → open. Leave and re-enter → closed again.
  - `the_focus_view_draws_the_full_bar`: at 140×50 with `detail_bar_config` containers `[["changed_files"]]`, the drawn screen contains `FILES`.
  - `a_short_focus_view_keeps_the_reply_row`: at 140×14, the screen does not contain `FILES` but still shows the reply row's placeholder (copy taken from `render_reply_only`).
  - `tab_reaches_modules_in_the_focus_view`: Tab → `PaneFocus::DetailModule`.
- [ ] **Step 2:** Run. Expected: FAIL.
- [ ] **Step 3:** Implement. Rewrite the panel-tab tests to press `c` first instead of assuming it starts open.
- [ ] **Step 4:** `cargo test` and clippy. Expected: PASS and clean.
- [ ] **Step 5:** Commit: `feat(dashboard): focus view shows the full detail bar, side panel starts closed`.

### Task 5: Docs

**Files:**
- Modify: the book page listing built-in detail modules (`grep -rln recent_files docs/book/src`). Add a `changed_files` entry with its keys.
- Modify: the book page describing the focus view (`grep -rln "focus view" docs/book/src`). Say the bar shows and the panel starts closed (`c`).
- Create: `docs/manual-tests/focus-view-detail-bar.md`. Steps: enter the focus view; bar visible, panel closed; add `changed_files` via the layout editor; Tab, `j`, Enter opens the diff; `]` steps; Esc; `o` opens the editor; shrink the terminal → reply row only.

- [ ] **Step 1:** Write the docs. Build the book if `mdbook` is installed (`mdbook build docs/book`).
- [ ] **Step 2:** Commit: `docs: changed_files module and the focus view's detail bar`.
