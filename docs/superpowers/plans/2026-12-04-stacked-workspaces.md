# Stacked Workspaces Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Each layer of a stacked-PR split is its own wsx workspace (`create --stack-on`), `wsx stack restack` rebases a layer after the one below merges or changes, and the focus view, `series show` and the wsx skill reflect it.

**Architecture:** A stack is a series whose parts record `stacked_on` (parent part number) and `base_sha` (where the part's own commits begin) on `series_parts`. `create --stack-on` starts the worktree from the parent's tip (or `--at`) and links the part. `restack` is a pure planner (walk merged ancestors → target) plus a thin git executor (`rebase --onto <target> <base_sha>`).

**Tech Stack:** Rust, rusqlite, tokio, `git` and `gh` subprocesses, ratatui.

**Spec:** `docs/superpowers/specs/2026-12-04-stacked-workspaces-design.md`

## Global Constraints

- Schema step is v36: `SCHEMA_VERSION = 36`; columns `stacked_on INTEGER`, `base_sha TEXT` on `series_parts`, both nullable; existing parts stay NULL.
- `--stack-on` and `--continues` together is a usage error; `--at` without `--stack-on` is a usage error.
- `restack` never pushes and never runs `gh pr edit`; it only prints those next steps.
- Rebase target is always a remote-tracking ref for the repo base (`origin/main` form), never a local branch; `series show` prints the bare name (`main`).
- Conventional commits; no Claude attribution or session trailers; commit locally, never push.
- Verification before each commit: `cargo test <filter>` for the task, and before the final task `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check`.

## Review Focus

1. A squash-merged parent whose commits differ in SHA from the layer's history → restack must replay only the layer's own commits (pinned in Task 5, `restack_after_squash_merge_replays_only_own_commits`).
2. Re-running restack after resolving a conflict by hand and `git rebase --continue` → records the base, does not rebase again (Task 5, `restack_rerun_after_manual_continue_only_records`).
3. `--at` naming a commit not descended from the parent's tip (the agent forgot to trim the parent) → refused before any row or worktree exists (Task 4, `stacked_start_refuses_at_not_descending_parent_tip`).
4. A middle layer whose parent merged and whose grandparent also merged (parent never restacked) → target is the repo base, not the grandparent (Task 5, `plan_skips_every_merged_ancestor`).
5. `gh` unavailable when restacking → falls back to cached lifecycle with a printed note, never errors out (Task 5, `lifecycle_falls_back_to_cache_when_gh_fails`).

---

### Task 1: Schema v36 and stack fields on series parts

**Files:**
- Modify: `src/data/schema.rs` (add `if v < 36` step after the v35 block at ~288; bump `SCHEMA_VERSION`)
- Modify: `src/data/series.rs` (`SeriesPart`, `PART_COLUMNS`, `row_to_part`, new store method; tests in the existing `mod tests`)

**Interfaces:**
- Produces:
  - `SeriesPart { …, pub stacked_on: Option<u32>, pub base_sha: Option<String> }`
  - `Store::set_part_stack(&self, ws: WorkspaceId, stacked_on: Option<u32>, base_sha: Option<&str>) -> Result<()>` — updates the part row for `ws`; errors (`Error::UserInput`) if `ws` has no part row.

- [ ] **Step 1: Write failing tests** in `src/data/series.rs` tests:
  - `continued_parts_have_no_stack`: after `continue_series(a, b)`, both parts have `stacked_on == None && base_sha == None`.
  - `set_part_stack_round_trips`: `set_part_stack(b, Some(1), Some("abc123"))` → `series_for_workspace(b)` part 2 has `stacked_on == Some(1)`, `base_sha.as_deref() == Some("abc123")`; then `set_part_stack(b, None, Some("def"))` → `stacked_on == None`.
  - `set_part_stack_outside_series_errs`: on a workspace with no part row → `Err`.
  - `stack_fields_survive_archive`: set stack on `b`, `delete_workspace(b)` (follow the existing archive-survival test's setup), part still carries `stacked_on`/`base_sha`.
- [ ] **Step 2:** `cargo test data::series` → the new tests fail to compile (no fields).
- [ ] **Step 3:** Add the v36 step with `add_column_if_missing("series_parts", "stacked_on", "stacked_on INTEGER")` and `("series_parts", "base_sha", "base_sha TEXT")`, then `PRAGMA user_version = 36`. Extend `PART_COLUMNS` with `p.stacked_on, p.base_sha` and `row_to_part` with `at + 8`, `at + 9`. Implement `set_part_stack` as one `UPDATE … WHERE workspace_id = ?`, erroring when 0 rows changed.
- [ ] **Step 4:** `cargo test data::series data::schema` → pass.
- [ ] **Step 5:** Commit `feat(series): record stacked_on and base_sha on series parts (schema v36)`.

---

### Task 2: Git helpers for stacks

**Files:**
- Modify: `src/git/mod.rs` (new functions near `create_worktree`; tests in its `mod tests`, using `init_repo()`)

**Interfaces:**
- Produces (all `pub async`):
  - `rev_parse(cwd: &Path, rev: &str) -> Result<String>` — full SHA of `rev^{commit}`; `Err(Error::Git)` for an unknown rev.
  - `is_ancestor(cwd: &Path, ancestor: &str, descendant: &str) -> Result<bool>` — `git merge-base --is-ancestor`; exit 1 → `Ok(false)`, other failures → `Err`.
  - `operation_in_progress(worktree: &Path) -> Result<bool>` — true if any of `rebase-merge`, `rebase-apply`, `MERGE_HEAD`, `CHERRY_PICK_HEAD` exists at `git rev-parse --git-path <name>`.
  - `enum RebaseOutcome { Done, Conflict }` and `rebase_onto(worktree: &Path, onto: &str, upstream: &str) -> Result<RebaseOutcome>` — runs `git rebase --onto <onto> <upstream>`; on failure, `Conflict` if `operation_in_progress` is now true, else `Err`.
  - `resolve_repo_base_ref(repo: &Path, base_branch: Option<&str>) -> Result<String>` — `remote/branch` form kept as is when `remote` is a configured remote; a bare name → `origin/<name>` if `refs/remotes/origin/<name>` exists, else `Err(UserInput)` naming it; `None`/blank → `resolve_base_branch(repo)` result, which must verify via `rev_parse`, else `Err(UserInput)`.
  - `pub fn base_branch_name(base_ref: &str, remotes: &[String]) -> String` — strips a leading `<remote>/` when `<remote>` is in `remotes`.

- [ ] **Step 1: Write failing tests:** `rev_parse_resolves_head_and_rejects_unknown`; `is_ancestor_true_false`; `rebase_onto_moves_commits` (branch with 2 commits on `main~1`, rebase onto `main` → `Done`, `is_ancestor(main, HEAD)`); `rebase_onto_reports_conflict` (both sides edit the same line → `Conflict`, `operation_in_progress == true`); `resolve_repo_base_ref_cases` (clone `init_repo()` as origin: `Some("origin/main")` → `"origin/main"`; `Some("main")` → `"origin/main"`; `Some("nope")` → `Err`; `None` with `origin/HEAD` set → `"origin/main"`); `base_branch_name_strips_known_remote` (`("origin/main", ["origin"])` → `"main"`, `("feature/x", ["origin"])` → `"feature/x"`).
- [ ] **Step 2:** `cargo test git::tests` → fail.
- [ ] **Step 3:** Implement the functions with the existing private `run` helper; use `Command` directly where an exit code is an answer (`is_ancestor`, `rebase_onto`).
- [ ] **Step 4:** `cargo test git::tests` → pass.
- [ ] **Step 5:** Commit `feat(git): add rev-parse, ancestry, rebase-onto and base-ref helpers`.

---

### Task 3: Start-point override in workspace creation

**Files:**
- Modify: `src/data/workspace.rs:154` (`create`), and its tests
- Modify callers: `src/cli/run.rs:575`, `src/commands/new/mod.rs:371`, `src/app/input/tests/rename_modal.rs:597`, `src/app/input/tests/workspace_lifecycle.rs:274,366,786` (pass `None`)

**Interfaces:**
- Produces: `create(…, prompt: Option<StarterPrompt<'_>>, start_point: Option<&str>, cancel, on_setup_line)` — the new parameter sits right after `prompt`. When `Some(sha)`, `create` skips `fetch_for_base` and passes `sha` as `create_worktree`'s `base`; when `None`, behavior is unchanged.

- [ ] **Step 1: Write failing test** `create_with_start_point_branches_from_it` in `src/data/workspace.rs` tests: real repo with commits `c1`, `c2` on `main`; `create(…, Some(<c1 sha>), …)` → the new worktree's `git rev-parse HEAD` equals `c1`, even though the repo's `base_branch` is set to `origin/main` with no such remote (proves the fetch was skipped).
- [ ] **Step 2:** `cargo test data::workspace::tests::create_with_start_point` → fails to compile.
- [ ] **Step 3:** Add the parameter; compute `let base = start_point.or(repo_base)` and guard the fetch with `if start_point.is_none()`. Update all callers to pass `None`.
- [ ] **Step 4:** `cargo test data::workspace app::input` → pass.
- [ ] **Step 5:** Commit `feat(workspace): let create start a worktree from an explicit commit`.

---

### Task 4: `workspace create --stack-on <slug> [--at <rev>]`

**Files:**
- Create: `src/commands/stack.rs` (register in `src/commands/mod.rs`)
- Modify: `src/cli/parse/workspace.rs` (flags), `src/cli/action.rs:~168` (`WorkspaceCreate` fields), `src/cli/run.rs:~540-630` (flow), `src/cli/groups.rs:34` and `src/cli/parse/workspace.rs:43` (usage strings)
- Test: `src/commands/stack.rs` `mod tests`; parse tests next to the existing `--continues` parse tests

**Interfaces:**
- Consumes: Task 1 `set_part_stack`; Task 2 `rev_parse`, `is_ancestor`; Task 3 `start_point`.
- Produces:
  - `CliAction::WorkspaceCreate { …, stack_on: Option<String>, at: Option<String> }`
  - `pub struct StackStart { pub parent: Workspace, pub parent_tip: String, pub start: String }`
  - `pub async fn prepare_stacked_create(store: &Store, repo: &Repo, parent_slug: &str, at: Option<&str>) -> Result<StackStart>` — looks up the parent like `resolve_continues` (error prefix `--stack-on: `); `parent_tip = rev_parse(repo.path, parent.branch)`; `start = rev_parse(at)` or `parent_tip`; refuses with `Error::UserInput` unless `is_ancestor(parent_tip, start)`, message: `--at <rev> does not build on <parent>'s branch tip (<short sha>); trim <parent>'s branch to the bottom layer first (git reset --hard <last commit of that layer>)`.
  - `pub fn link_stacked(store: &Store, parent: WorkspaceId, child: WorkspaceId, parent_tip: &str) -> Result<SeriesJoin>` — `continue_series(parent, child)` then `set_part_stack(child, Some(<parent's part>), Some(parent_tip))`.
  - `pub fn stacked_report(repo: &str, parent: &str, parent_part: u32, part: u32, title: Option<&str>, display_title: &str) -> String` → `stacked on <repo>/<parent> (part <parent_part>) as part <part> of "<display_title>"`, plus ` (no title yet; set one with wsx series title)` when `title` is `None`.

- [ ] **Step 1: Write failing tests**
  - Parse: `create_parses_stack_on_and_at`; `create_rejects_stack_on_with_continues` (usage error); `create_rejects_at_without_stack_on`; `create_rejects_stack_on_without_value`.
  - `src/commands/stack.rs` (real git repo + in-memory store, parent workspace row whose branch exists in the repo): `stacked_start_defaults_to_parent_tip`; `stacked_start_accepts_at_descending_parent_tip`; `stacked_start_refuses_at_not_descending_parent_tip` (assert the error mentions `trim`); `stacked_start_refuses_unknown_parent` (message starts `--stack-on:`); `link_stacked_records_parent_part_and_tip` (parent becomes part 1, child part 2 with `stacked_on == Some(1)`, `base_sha == parent_tip`); `stacked_report_formats` (with and without a title).
- [ ] **Step 2:** `cargo test commands::stack cli::parse` → fail.
- [ ] **Step 3:** Implement parsing (`--stack-on`, `--at` take values like `--continues`) and the helpers.
- [ ] **Step 4:** Wire `run.rs`: when `stack_on` is set, call `prepare_stacked_create` before `create` (so a refusal creates nothing), pass `Some(&start)` as `start_point` and `starter = None`; after `create`, call `link_stacked`. On `Ok`, print `stacked_report`, then queue the prompt (if any) via `store.primary_instance_id(id)` + `store.enqueue_message(id, target, from, body)`. On `Err`, print `error: created <repo>/<slug> but could not link it to <parent>'s stack: <e>; archive it and retry (wsx workspace archive <repo> <slug>)` to stderr, skip the prompt and `--start`, and exit non-zero.
- [ ] **Step 5:** `cargo test commands::stack cli::parse cli` → pass.
- [ ] **Step 6:** Commit `feat(cli): workspace create --stack-on/--at for stacked-PR layers`.

---

### Task 5: `wsx stack restack`

**Files:**
- Modify: `src/commands/stack.rs` (planner, lifecycle resolution, executor)
- Create: `src/cli/parse/stack.rs` (register in `src/cli/parse/mod.rs:162` as `"stack"`)
- Modify: `src/cli/action.rs` (`StackRestack { workspace: Option<String> }`), `src/cli/run.rs` (dispatch, using `target_workspace`), `src/cli/groups.rs` (new `GroupInfo { name: "stack", blurb: "Stacked-PR layers (created with workspace create --stack-on)", commands: [restack [--workspace <repo>/<slug>] — "Rebase this layer onto its new base after the layer below merges or changes"] }`)

**Interfaces:**
- Consumes: Task 1 `SeriesPart.stacked_on/base_sha`, `set_part_stack`; Task 2 helpers; `forge::fetch_pr_status_basic(cwd, branch_or_number)`.
- Produces:
  - `pub struct AncestorView { pub part: u32, pub slug: String, pub branch: String, pub live: bool, pub lifecycle: Option<BranchLifecycle>, pub stacked_on: Option<u32> }`
  - `pub enum RestackTarget { Part { part: u32, branch: String }, RepoBase }`
  - `pub fn plan_restack(me: &SeriesPart, ancestors: &BTreeMap<u32, AncestorView>) -> Result<RestackTarget>` — pure. Starting from `me.stacked_on`: if that part's lifecycle is `PrMerged`, follow its `stacked_on` (or `RepoBase` when `None`); else if `live`, return `Part`; else (archived not merged) or `PrClosed` → `Err(UserInput)` naming the slug. `me.stacked_on == None` → `Err(UserInput("<slug> is not a stacked workspace"))`.
  - `pub async fn resolve_lifecycle(part: &SeriesPart, repo_path: &Path, cached: Option<BranchLifecycle>) -> (Option<BranchLifecycle>, bool /*from_cache*/)` — live part: `fetch_pr_status_basic(repo_path, &part.branch)`; archived with a number: `fetch_pr_status_basic(repo_path, &n.to_string())`; on `Err`/`None` return `(cached, true)`. `cached` is `scm_cache` for live parts, `part.pr_lifecycle` for archived ones.
  - `pub enum RestackResult { UpToDate, Recorded { onto: String }, Rebased { onto: String }, Conflict { onto: String } }`
  - `pub async fn restack(store: &Store, ws: &Workspace) -> Result<RestackResult>` — the spec's steps 1–7: refuse dirty (`workspace_status().is_clean()`) or `operation_in_progress`; build ancestors; plan; for `RepoBase` resolve `resolve_repo_base_ref` and `fetch_for_base` it; `onto = rev_parse(target)`; if `is_ancestor(onto, HEAD)` → record, `Recorded`; if `onto == base_sha` → `UpToDate`; else `rebase_onto(worktree, onto, base_sha)`; on `Done` write `set_part_stack(ws, new_stacked_on, Some(onto))` → `Rebased`; on `Conflict` leave the row → `Conflict`. A missing `base_sha` → `Err(UserInput)` saying the layer was created before stacking was recorded.
  - Printed next steps (in `run.rs`): `Rebased` → `rebased onto <target> (<short>)`, then `push: git push --force-with-lease`, plus `check the PR base: gh pr edit --base <base_branch_name>` when the target changed part; `Conflict` → `resolve the conflicts, run git rebase --continue, then run wsx stack restack again to record the new base`; any lifecycle `from_cache` → `note: couldn't reach GitHub; used the last known PR state for <slug>`.

- [ ] **Step 1: Write failing planner tests** (pure, in `src/commands/stack.rs`): `plan_targets_live_unmerged_parent`; `plan_targets_repo_base_when_bottom_parent_merged`; `plan_skips_every_merged_ancestor` (parent merged, grandparent merged, grandparent's `stacked_on == None` → `RepoBase`); `plan_stops_at_first_live_unmerged_ancestor` (parent merged, grandparent open → `Part` grandparent); `plan_refuses_closed_parent`; `plan_refuses_archived_unmerged_parent`; `plan_refuses_unstacked_workspace`.
- [ ] **Step 2: Write failing executor tests** (real repo with an `origin` clone, in-memory store, rows created via Task 4's `link_stacked`; lifecycles injected by seeding `scm_cache` with `gh` absent from `PATH` for the test, or by splitting `restack` into `restack_with(store, ws, lifecycles: impl Fn(&SeriesPart) -> Option<BranchLifecycle>)` that `restack` calls — implementer's choice, keep `restack`'s signature):
  - `restack_after_squash_merge_replays_only_own_commits`: parent has p1,p2; child c1 on top; squash p1+p2 onto origin/main as one commit; parent `PrMerged` → child history is `origin/main` + c1 only (diff vs `origin/main` touches only c1's file); part row `stacked_on == None`, `base_sha ==` origin/main sha.
  - `restack_onto_parent_new_tip`: parent open, gains p3 → child rebased onto p3; `stacked_on` unchanged.
  - `restack_up_to_date`: nothing moved → `UpToDate`.
  - `restack_refuses_dirty_worktree` and `restack_refuses_mid_rebase`.
  - `restack_conflict_leaves_row_untouched`: conflicting edit → `Conflict`, `base_sha` unchanged.
  - `restack_rerun_after_manual_continue_only_records`: after resolving and `git rebase --continue` by hand → `Recorded`, HEAD unchanged, `base_sha` updated.
  - `lifecycle_falls_back_to_cache_when_gh_fails`: `resolve_lifecycle` with a non-repo path and `cached = Some(PrMerged)` → `(Some(PrMerged), true)`.
  - Parse: `stack_restack_parses`, `stack_restack_with_workspace`, `stack_unknown_subcommand_errs`.
- [ ] **Step 3:** `cargo test commands::stack cli::parse` → fail.
- [ ] **Step 4:** Implement the planner, `resolve_lifecycle`, `restack`, parsing, dispatch, help group.
- [ ] **Step 5:** `cargo test commands::stack cli` → pass.
- [ ] **Step 6:** Commit `feat(stack): wsx stack restack rebases a layer onto its new base`.

---

### Task 6: `series show` reports each part's base

**Files:**
- Modify: `src/commands/series.rs` (`PartView`, `render_series`, `show_output`), `src/cli/run.rs:1310` (pass the repo base name)

**Interfaces:**
- Consumes: Task 1 fields; Task 2 `resolve_repo_base_ref`, `base_branch_name`.
- Produces: `PartView { …, pub base: String, pub stacked_on: Option<u32> }`; `show_output(series: Option<&Series>, repo_base: &str, json: bool) -> String`. `base` = the `stacked_on` part's branch, else `repo_base`. In `run.rs`, `repo_base = base_branch_name(resolve_repo_base_ref(..).unwrap_or("main"), remotes)`.

- [ ] **Step 1: Write failing tests:** `show_json_includes_base_and_stacked_on` (part 2 stacked on part 1 → `"base": "x/a"`, `"stacked_on": 1`; part 1 → `"base": "main"`, `"stacked_on": null`); `render_marks_stacked_parts` (text line for part 2 contains `on part 1`). Update existing `show_output` calls in tests to the new signature.
- [ ] **Step 2:** `cargo test commands::series` → fail.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** `cargo test commands::series` → pass.
- [ ] **Step 5:** Commit `feat(series): show each part's base branch and stack parent`.

---

### Task 7: Focus view `on #N` and `restack` marker

**Files:**
- Modify: `src/ui/dashboard/tall.rs:63-168` (`SeriesSlice`, `series_slice`, `part_line`) and its tests (~1440-1530)

**Interfaces:**
- Consumes: Task 1 fields.
- Produces: `SeriesSlice { …, pub stacked_on: Option<PriorPart>, pub needs_restack: bool }`. `series_slice` fills `stacked_on` from the `stacked_on` part (live PR preferred, as for `prior`), and sets `needs_restack` when that part's lifecycle is `PrMerged`.

- [ ] **Step 1: Write failing tests:** `part_line_shows_stack_parent_pr` (`stacked_on: Some(pr 5228 open)` → line contains `3 on #5228 · `); `part_line_shows_stack_parent_slug_without_pr` (→ `on layer-1 · `); `part_line_flags_restack` (`needs_restack: true` → line ends with `restack` in `theme.warn_style()`); `series_slice_needs_restack_when_parent_merged` (built from a `Series` with part 2 `stacked_on: Some(1)` and part 1 merged); existing `part_line_*` tests still pass unchanged (non-stacked output identical).
- [ ] **Step 2:** `cargo test ui::dashboard::tall` → fail.
- [ ] **Step 3:** Implement: the head becomes `"{part} on {#n | slug} · "` when stacked; append `  restack` (warn style) after the `→ part M` tail and count its width in `fixed` so truncation still holds.
- [ ] **Step 4:** `cargo test ui::dashboard` → pass.
- [ ] **Step 5:** Commit `feat(focus): show a stacked part's parent and flag restacks`.

---

### Task 8: Skill and book docs

**Files:**
- Modify: `skills/wsx/SKILL.md` (CLI surface block; new `## Stacking PRs` section after "Handing off to a new workspace"; one line in "Common mistakes")
- Modify: `docs/book/src/cli-reference/workspace.md` (usage line, `--stack-on`/`--at` rows, new `## wsx stack restack`, `base`/`stacked_on` in `series show`), `docs/book/src/cli-reference/index.md` (list the `stack` group), `docs/book/src/dashboard/repo-focus.md` (`on #N` and `restack` on the `part` line)

- [ ] **Step 1:** Write the skill section. It must say, in this order:
  1. Every layer of a stack is its own workspace; never push a stack ref from a SHA (`git push origin <sha>:refs/heads/…`) or from a workspace whose branch isn't that layer.
  2. Split flow (current workspace keeps the bottom layer): note `git rev-parse HEAD`; `git reset --hard <last commit of bottom layer>`; for each next layer, bottom up: `wsx workspace create <repo> --name <slug> --stack-on <layer below> --at <last commit of this layer> --prompt "<brief>"`.
  3. The brief says what the layer holds, that its PR is not open yet, to follow the user's rule on when to open it, to open it with `--base` from `wsx series show --json`, and to run `wsx stack restack` once the layer below merges or changes, then `git push --force-with-lease`.
  4. Starting a layer on new work (not a split): `--stack-on <slug>` without `--at`.
  Add to "Common mistakes": "Pushing a stack layer from a SHA instead of creating its workspace with `--stack-on`."
- [ ] **Step 2:** Update the book pages to match the CLI help text from Tasks 4–6.
- [ ] **Step 3:** Run `cargo test` (includes any help/usage snapshot tests), `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check` → all clean.
- [ ] **Step 4:** Commit `docs: stacked workspaces in the wsx skill and book`. In the final report, tell the user to rerun `wsx setup install-skill` to pick up the skill.
