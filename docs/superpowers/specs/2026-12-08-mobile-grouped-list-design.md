# wsx mobile: grouped workspace list

## Intent
In repos with many workspaces (ssk-web), the flat mobile workspace list is hard to scan. Give the
mobile repo screen the same groups the dashboard's focus view uses, foldable by tap.

## Goals
- PR-status sections (No PR / Draft / Open / Done), foldable; the header tallies count and blocked only (asking/stalled/conflict notes are left out to fit a phone).
- Hidden groups per repo hide rule (tag and PR rules), folded by default, foldable.
- Tap or Enter on a header toggles it.

## Non-goals
- Persisting fold state (session-only, like the dashboard).
- Changing repo-screen counts, the chat screen, or the dashboard.

## Approaches
1. **Reuse store-only hide classification + dashboard section helpers (picked).** Extract the
   subject-building in `commands::shared::apply_hide_rules` into a shared helper; reuse
   `ui::dashboard::section_of` and `hidden::group_line`. Works with no dashboard running.
2. Ask the running dashboard over IPC for its groups. Rejected: mobile must work without one.
3. Reimplement grouping inside mobile. Rejected: duplicates rules that would drift.

## Design
- `WorkspaceRow` gains `lifecycle: Option<BranchLifecycle>` and `hidden: Option<HideRule>`, filled in `mobile::data::load`.
- Sections honour the `dashboard_focus_group_by_pr` setting (off → flat shown list), loaded into the snapshot.
- Mobile state builds an entry list per repo: `Section{section, tally, folded}` / `Workspace(id)` / `Group{rule, count, expanded}`.
  Cursor, digits (nth workspace), taps and Enter index this list. Rows keep mobile's blocked-first order.
- Fold state: `folded_sections: HashSet<(RepoId, FocusSection)>`, `expanded_groups: HashSet<(RepoId, HideRule)>`.
- Headers are one line; workspace rows stay two.

- "In progress" (which spares `pr:none`) comes only from the dashboard's recorded `hide_in_progress`
  (unrecorded = busy); a stored reported status is not OR-ed in, since it may be stale.

## Left to the builder
Exact header styling within mobile's width; scrolling window over mixed-height entries.
