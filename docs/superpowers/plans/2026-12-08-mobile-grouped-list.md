# Mobile Grouped Workspace List Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The `wsx mobile` repo screen groups workspaces into the dashboard's PR-status sections and hide-rule groups, each foldable by tap or Enter.

**Architecture:** A store-only hide classifier is extracted from `commands::shared::apply_hide_rules` and shared with `mobile::data::load`. Mobile state builds a per-repo entry list (section headers, workspaces, hidden-group headers) that cursor, digits, taps and drawing all index. Dashboard helpers `section_of`, `FocusSection`, `section_color` and `hidden::group_line` are reused for labels and colours.

**Tech Stack:** Rust, ratatui, crossterm, rusqlite store.

**Spec:** `docs/superpowers/specs/2026-12-08-mobile-grouped-list-design.md`

## Global Constraints

- Mobile must work with no dashboard running: classify from the store only.
- Fold state is session-only; hidden groups start folded, sections start open.
- Sections follow the `dashboard_focus_group_by_pr` setting (`crate::config::settings::toggle_on(store, FOCUS_GROUP_BY_PR_SETTING)`); off → shown rows flat, hidden groups still listed.
- Within each section/group, keep mobile's existing order (`state_rank`, then newest report, then slug).
- Repo-screen counts unchanged.
- No Claude attribution in commits. Comments terse (2–4 lines).

## Review Focus

- A workspace in a folded hidden group that is open in chat: back from chat must not panic or land the cursor out of range (cursor falls back to clamped index). Test in Task 3.
- Refresh while a group is expanded and its last member leaves it: the group header disappears, cursor clamps. Test in Task 3.
- Repo with hide rules but every workspace hidden: list shows only group headers, no "No workspaces" message. Test in Task 4.
- Digits 1–9 skip headers and count only visible workspace rows. Test in Task 3.
- Unknown (unpolled) PR lifecycle: hides nothing under PR rules and lands in the No PR section. Test in Task 2.

---

### Task 1: Store-only hide classifier

**Files:**
- Modify: `src/data/hide_rules.rs` (add helper + tests)
- Modify: `src/commands/shared.rs:357-395` (`apply_hide_rules` uses the helper)

**Interfaces:**
- Produces, in `crate::data::hide_rules`:
  - `pub struct StoredHideFacts { pub rules: HideRules, pub busy: bool }`
  - `impl StoredHideFacts { pub fn classify(&self, lifecycle: Option<BranchLifecycle>, live: bool, tags: Vec<Arc<str>>) -> Option<HideRule> }` — subject = `{ lifecycle, work_in_progress: busy || live, tags, ..Default }`.
  - `pub fn stored_facts(store: &Store, now_ms: i64) -> Result<HashMap<WorkspaceId, StoredHideFacts>>` — only repos with non-empty rules; `busy = fresh(created within NO_PR_RECENT_DAYS) || in_progress.get(id).unwrap_or(true)`, exactly as `apply_hide_rules` does today.

- [ ] **Step 1:** Tests in `hide_rules.rs`: `stored_facts_skips_repos_without_rules`, `stored_facts_treats_unrecorded_as_busy` (seed a repo with `pr:none`, a workspace older than 3 days with no in-progress record → `busy == true`; after `store.set_workspace_hide_in_progress(id, false)` → `false`), `classify_tag_rule_hides_tagged` (rules `tag:parked`, tags `["parked"]` → `Some(HideRule::tag("parked"))`).
- [ ] **Step 2:** `cargo test --lib hide_rules` → FAIL (undefined).
- [ ] **Step 3:** Implement; rewrite `apply_hide_rules` to build a worktree-path → `StoredHideFacts` map via `store.workspaces` + `stored_facts`, then `facts.classify(rec.lifecycle, live, tags).map(|r| r.token().into_owned())`.
- [ ] **Step 4:** `cargo test --lib hide_rules shared` → PASS (existing `apply_hide_rules` tests in `shared.rs` guard the refactor).
- [ ] **Step 5:** Commit `refactor(hide-rules): share store-only hide classification`.

### Task 2: Mobile snapshot carries lifecycle, hidden rule, grouping setting

**Files:**
- Modify: `src/mobile/data.rs` (`WorkspaceRow`, `Snapshot`, `load`, tests)
- Modify: `src/mobile/state.rs` / `src/mobile/view.rs` test helpers that construct `WorkspaceRow`/`Snapshot`

**Interfaces:**
- Consumes: Task 1 `stored_facts`, `StoredHideFacts::classify`.
- Produces: `WorkspaceRow { .., pub lifecycle: Option<BranchLifecycle>, pub hidden: Option<HideRule> }`; `Snapshot { .., pub group_by_pr: bool }`.
  `live` = status state ∈ {Working, Waiting, Blocked, Busy}. `lifecycle` from `scm.get(id).and_then(|c| c.pr_lifecycle)`.

- [ ] **Step 1:** Test `load_classifies_hidden_rows`: repo with rules `tag:parked,pr:merged` (`store.set_repo_hide_rules` or equivalent setter); ws A tagged `parked` → `hidden == Some(tag parked)`; ws B with scm lifecycle merged → `Some(Pr(Merged))`; ws C with no scm row → `hidden == None`, `lifecycle == None`. Test `load_reads_group_by_pr_setting`: default `true`; after `set_setting(FOCUS_GROUP_BY_PR_SETTING, "off")` → `false`.
- [ ] **Step 2:** `cargo test --lib mobile::data` → FAIL.
- [ ] **Step 3:** Implement; update test helpers with `lifecycle: None, hidden: None`, `group_by_pr: true`.
- [ ] **Step 4:** `cargo test --lib mobile` → PASS.
- [ ] **Step 5:** Commit `feat(mobile): classify workspaces by PR state and hide rule`.

### Task 3: Entry list and folding in mobile state

**Files:**
- Modify: `src/mobile/state.rs`

**Interfaces:**
- Consumes: Task 2 fields; `crate::ui::dashboard::{FocusSection, section_of}`.
- Produces:
  - `pub enum Entry { Section { section: FocusSection, count: usize, blocked: usize, folded: bool }, Workspace(WorkspaceId), Group { rule: HideRule, count: usize, expanded: bool } }`
  - `impl Mobile { pub fn entries(&self, repo: RepoId) -> Vec<Entry> }` — shown rows (hidden == None) bucketed by `section_of(lifecycle)` in `FocusSection::ALL` order when `snap.group_by_pr`, else flat; then one `Group` per distinct hidden rule in `HideRules` order (sort by `HideRule` Ord), members listed after it when expanded. Empty sections/groups omitted.
  - Fields `pub folded_sections: HashSet<(RepoId, FocusSection)>`, `pub expanded_groups: HashSet<(RepoId, HideRule)>`.
  - `ws_cursor` and `Hit::Row(i)` index `entries()`; `open(i)` on a header toggles it; on a workspace opens chat. `list_len` uses `entries().len()`. Digits open the nth `Entry::Workspace`. `open_chat` sets `ws_cursor` to the entry's position if present.

- [ ] **Step 1:** Tests: `entries_group_by_pr_section_then_hidden_groups` (rows across NoPr/Open/Merged-hidden → `[Section NoPr, ws, Section Open, ws, Group merged(collapsed)]`); `enter_on_section_folds_and_unfolds`; `tap_on_group_expands_it_and_lists_members`; `group_by_pr_off_lists_shown_rows_flat`; `digits_skip_headers`; `refresh_shrinking_entries_clamps_cursor`; `back_from_chat_in_folded_group_keeps_cursor_in_range`; `unpolled_lifecycle_lands_in_no_pr`.
- [ ] **Step 2:** `cargo test --lib mobile::state` → FAIL.
- [ ] **Step 3:** Implement; update existing tests that assumed `Row(i)` == ith workspace (snap helper has no lifecycle → one `Section NoPr` header at index 0; adjust indices or set `group_by_pr: false` where the test is about something else).
- [ ] **Step 4:** `cargo test --lib mobile` → PASS.
- [ ] **Step 5:** Commit `feat(mobile): foldable PR sections and hidden groups in the workspace list`.

### Task 4: Draw the grouped list, docs

**Files:**
- Modify: `src/mobile/view.rs:270-359` (`draw_workspaces`), `:110` (`window`)
- Modify: `docs/book/src/integrations/remote-access.md`, `docs/book/src/cli-reference/other.md` (one or two lines on groups)

**Interfaces:**
- Consumes: Task 3 `entries`, `crate::ui::dashboard::section_color`, `crate::ui::dashboard::hidden::group_line(rule, expanded, count, None, nerd_fonts, theme)` (use `nerd_fonts` from `Ctx` if present, else `false`).
- Produces: section header line `▾ No PR · 4` (+ ` · ? 1 blocked` when blocked > 0) in `section_color`; group line via `group_line`; headers 1 row, workspaces 2 rows; one `Hit::Row(i)` per drawn entry. Replace `window` with a variable-height variant `fn window_by(heights: &[usize], cursor: usize, height: usize) -> (usize, usize)` keeping the cursor visible.

- [ ] **Step 1:** Render tests (TestBackend, as existing view tests): `draws_section_headers_and_group_lines` (buffer contains `No PR · 1` and `merged  ·  2 hidden`; a `Hit::Row` exists for the group); `all_hidden_repo_shows_only_group_headers` (no "No workspaces"); `window_by_keeps_cursor_visible_with_mixed_heights`.
- [ ] **Step 2:** `cargo test --lib mobile::view` → FAIL.
- [ ] **Step 3:** Implement; the "No workspaces" message only when `entries` is empty. Update docs.
- [ ] **Step 4:** `cargo test --lib mobile && cargo clippy --all-targets -- -D warnings` → PASS, no warnings.
- [ ] **Step 5:** Commit `feat(mobile): draw grouped workspace list` (docs included).
