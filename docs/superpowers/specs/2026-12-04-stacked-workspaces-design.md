# Stacked workspaces: one workspace per PR in a stack

## Intent

The user's global rule asks agents to split a big branch (over ~400–500
added lines) into stacked PRs by concern, and to open only the bottom
PR. In ssk-web/3046-regeneration-ui an agent did that by pushing the
bottom two commits straight from a SHA
(`git push origin <sha>:refs/heads/<bottom>`) and opening draft PR
#5228 from that ref. The workspace stayed on the full five-commit
branch, which has no PR. The dashboard showed `no_pr` for the
workspace, and PR #5228 belonged to no workspace.

The user: "If we're going to stack PRs like this, the future PR(s)
should be represented in separate workspaces." So: every layer of a
stack is its own workspace whose branch builds on the layer below it.
Every open PR then shows on the dashboard against a workspace, and every
workspace maps to at most one PR. Agents learn to do this from the wsx
skill.

## Goals

- `wsx workspace create <repo> --name <slug> --stack-on <parent-slug>
  [--at <commit>]` creates a workspace whose branch starts from the
  parent workspace's branch (or from `<commit>`), joins the parent's
  series as the next part, and records that it is stacked on the parent.
- `wsx stack restack` rebases the current stacked workspace onto its
  new base after the layer below it merges (including squash merges),
  or onto the parent's new tip after the parent changes.
- The focus view's `part` line says which part a stacked workspace sits
  on, and flags a workspace that needs a restack.
- `wsx series show` reports each part's base branch, so an agent can
  open a layer's PR with the right `--base`.
- The wsx skill tells agents to split stacks this way, never by pushing
  stack refs from a single workspace.

## Non-goals

- `wsx stack split`: turning one workspace into N layers in one
  command. The skill walks agents through it with `create --stack-on
  --at` (approach C, not picked).
- Pushing, opening PRs, or retargeting PR bases. `restack` is local
  only; the agent pushes and runs `gh` itself, under the user's rules.
- Adopting an existing branch that has no workspace (such as #5228's
  branch) as a stack layer. Converting ssk-web/3046-regeneration-ui is
  a separate step the user will decide on.
- Showing the stack on the dashboard list, attached bar, waybar or
  menubar. Series stays a focus-view feature.
- Restacking a whole stack at once. Each layer restacks itself, in its
  own workspace, bottom up.

## Anti-goals

- `restack` ever replaying the merged parent's commits onto main (the
  classic squash-merge failure). It must rebase from a recorded
  boundary, never from a guessed merge-base.
- `restack` running a rebase over uncommitted work, or on top of a
  rebase already in progress.
- Making `create` or the focus view slower for non-stacked workspaces.

## Approaches considered

- **A. `create --stack-on` only.** Small, but agents restack by hand,
  and that is the step they get wrong after a squash merge.
- **B. A plus `wsx stack restack` and a focus-view restack flag
  (picked by the user).** Covers the error-prone step; splitting
  happens once and the skill can guide it.
- **C. B plus `wsx stack split`.** One command does everything, but it
  automates rewriting a branch that may hold unpushed work. Too risky
  for the gain.

## Design

### Data (schema v36)

Two nullable columns on `series_parts`:

```sql
ALTER TABLE series_parts ADD COLUMN stacked_on INTEGER; -- parent's part number in the same series; NULL = based on repo base
ALTER TABLE series_parts ADD COLUMN base_sha  TEXT;    -- commit this part's own commits sit on; NULL when not stacked
```

- `stacked_on` names the parent by part number. Part rows outlive
  archiving, so a parent archived after its PR merged is still found,
  with its PR snapshot.
- `base_sha` is the boundary between the parent's commits and this
  layer's own: `restack` runs `git rebase --onto <new-base> <base_sha>`.
  It is recorded at create and rewritten after every restack. Without
  it, a squash-merged parent can't be told apart from the layer's own
  commits.
- Existing `--continues` parts get NULL in both: unchanged behavior.

### Creating a layer (`--stack-on`, `--at`)

- `--stack-on <parent-slug>`: `<parent-slug>` is a live workspace in the
  same repo, looked up before anything is created (as `--continues`
  is). `--stack-on` and `--continues` together is a usage error;
  `--stack-on` already joins the series.
- `--at <commit>` is only valid with `--stack-on`. Without it, the start
  point is the parent's branch tip.
- Before the row is inserted, `create` resolves the parent's tip
  (`git rev-parse <parent-branch>` in the repo) and the start point. It
  refuses unless the parent's tip is an ancestor of the start point
  (`git merge-base --is-ancestor`). The message says to trim the parent
  first. This rule keeps `base_sha` correct: it is always the parent's
  tip at create time.
- The worktree is created with the start point as `git worktree add`'s
  base, with no fetch of the repo base branch. `data::workspace::create`
  gains an optional start-point override; the repo's `base_branch`
  stays the default.
- After the row is in, the series join runs as `--continues` does, then
  sets `stacked_on` = the parent's part and `base_sha` = the parent's
  tip. The report line is `stacked on <repo>/<parent> (part N) as part M
  of "<title>"`, plus the "no title yet" hint when relevant.
- A failed join is an error for a stacked create, not the warning
  `--continues` prints. Without `base_sha` the layer can't restack. The
  workspace is kept (its branch is correct), but `create` exits
  non-zero and says to archive it and retry. `--prompt` is not queued
  in that case. (My call.)

**The split flow this supports** (workspace W holds c1..c5; the layers
are c1–c2, c3–c4, c5; W stays the bottom layer):

```sh
git rev-parse HEAD                      # note c5; reflog keeps it too
git reset --hard <c2>                   # W is now the bottom layer
wsx workspace create <repo> --name layer-2 --stack-on <W> --at <c4>
wsx workspace create <repo> --name layer-3 --stack-on layer-2 --at <c5>
```

### `wsx stack restack [--workspace <repo>/<slug>]`

The workspace is resolved like `wsx recap` (current by default). Steps:

1. Refuse if the workspace isn't stacked (`stacked_on` NULL), the
   worktree has uncommitted changes, or a rebase or merge is in
   progress.
2. Find the parent part and its PR state. Ask GitHub directly
   (`gh pr view` by branch for a live parent, by number for an archived
   one). `scm_cache` is only written by dashboard polls, so it can lag
   right after a merge. If `gh` fails, fall back to `scm_cache` or the
   part snapshot and say so; the worst case is a no-op restack onto the
   parent's unchanged tip. (My call.)
3. Pick the new base by walking up the stack from the parent:
   - Skip every ancestor whose PR is merged. Under "open only the
     bottom PR", a merged layer was retargeted to main before merging,
     so its `stacked_on` can't be trusted, and archiving deletes its
     local branch anyway.
   - The first ancestor that is live and unmerged becomes the new base
     (its local branch tip) and the new `stacked_on`.
   - If every ancestor merged, the new base is the repo's base ref
     (below), fetched first, and `stacked_on` becomes NULL.
   - Refuse if the walk meets a closed PR, or an archived layer that
     didn't merge, naming it. (My call.)

   **Repo base ref.** Resolve a remote-tracking ref, never a local
   branch that a fetch doesn't move: `base_branch` as is when it is
   already `remote/branch`; `origin/<name>` when it is a bare name and
   that ref exists; and when it is NULL, the existing `origin/HEAD`
   lookup in `src/git/mod.rs:67`. (My call.)
4. If the new base is already an ancestor of HEAD (a re-run after
   resolving a conflicted rebase by hand), only record it. Otherwise,
   if the new base equals `base_sha`, print `already up to date`.
5. Run `git rebase --onto <new-base-sha> <base_sha>` in the worktree.
6. On success, write `base_sha` = the new base's sha and the new
   `stacked_on`. Print what moved and the next steps: push with
   `git push --force-with-lease`, and, if the parent merged, check the
   PR's base (`gh pr edit --base <branch>`, since GitHub only retargets
   when the parent's branch was deleted).
7. On conflict, leave the rebase in progress and don't touch the row.
   Print: resolve, `git rebase --continue`, then run `wsx stack restack`
   again to record the new base (step 4 makes that safe).

### `wsx series show`

Each part gains `base`: the parent part's branch when stacked, else the
repo base ref from restack with the remote stripped (`main`, not
`origin/main`), since agents pass it straight to `gh pr create --base`.
(My call.) In JSON: `"base": "<branch>"` and
`"stacked_on": <part|null>`. The text layout adds `on part N` for
stacked parts.

### Focus view

The existing `part` line (`src/ui/dashboard/tall.rs`, `SeriesSlice`)
gains:

- `on #<pr>` (or `on <slug>` when the parent has no PR) after the part
  number for a stacked part:
  `part 3 on #5228 · Regeneration UI  #5228 ⏺  …`
- A warn-colored `restack` marker at the end when the parent's PR is
  merged. This uses only data already in memory (live PR state, part
  snapshots). Whether the parent's tip moved isn't checked, because
  that would need git on every refresh.

`SeriesSlice` gains `stacked_on: Option<PriorPart>` and
`needs_restack: bool`, computed in `series_slice` from the new columns.

### Skill and docs

- `skills/wsx/SKILL.md`: a new section, **Stacking PRs**. It says:
  every layer of a stack is its own workspace, made with `create
  --stack-on`. Never push a stack ref from a SHA or from a workspace
  whose branch isn't that layer. It gives the split flow above, and
  says to brief each new layer's agent with `--prompt`: what the layer
  holds, that its PR isn't open yet, the user's open-only-the-bottom
  rule, the base to use when it is opened (`wsx series show`), and to
  run `wsx stack restack` once the layer below merges. Add `--stack-on`,
  `--at` and `wsx stack restack` to the CLI surface block.
- The wsx book: the CLI reference for `--stack-on`, `--at`, `wsx stack
  restack`, and the series `base` field. `repo-focus.md` covers the `on`
  and `restack` additions to the `part` line.
- Users rerun `wsx setup install-skill` to get the new skill text. The
  CHANGELOG/PR body says so.

### Tests

- Store: migration v36; setting and reading `stacked_on`/`base_sha`;
  continues-only parts staying NULL.
- Create: `--stack-on` starting from the parent's tip; `--at` accepted
  when it descends from the parent's tip and refused otherwise, with no
  row or worktree left; `--stack-on` with `--continues` refused; an
  unknown parent refused; the report line.
- Restack against real git repos (as the `create_worktree` tests do):
  a squash-merged parent (no parent commits replayed onto main); a
  parent with new commits; a grandparent becoming the base; refusal
  when dirty, mid-rebase, not stacked, or the parent closed; a conflict
  leaving the row untouched, then a re-run after `--continue` recording
  the base.
- CLI parse: the new flags and `stack restack`.
- Render: `on #N`, `on <slug>`, the `restack` marker, and no change for
  non-stacked parts.

## Left to the builder

- Module layout (`src/commands/stack.rs` for restack logic,
  `src/git/mod.rs` helpers for rebase and ancestry checks).
- Exact message wording and the `series show` text alignment.
- Whether `--at` takes any rev git accepts or only a SHA. Accepting any
  rev, resolved to a SHA at create time, is the obvious choice.
