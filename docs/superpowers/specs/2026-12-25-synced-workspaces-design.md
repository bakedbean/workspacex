# Synced Workspaces — Design

**Date:** 2026-12-25
**Status:** Proposed

## Problem

A wsx workspace lives on one machine. Remote attach (`H`) reaches it from
elsewhere, but the work itself never moves: the host must be up and reachable,
and local tools (editor, browser, dev server) are on the wrong machine.

## Goal

Work on the mini, move to a Framework, and pick up the same workspace there in
the state it was in: code, uncommitted changes and conversation. Return to the
mini and pick it up again in its new state, even if the laptop is now asleep.

The motivation is convenience, not performance.

**Out of scope:** two machines working on one workspace at once; running single
commands on another machine; migrating live processes; replacing tmux-shared
workspaces, which stay the answer when away from home.

## Decisions made during brainstorming

- **One active machine.** A workspace is active on exactly one machine. Others
  can only pick it up. There is no two-way live file sync.
- **Opt-in per workspace**, at creation or at any later time.
- **Hub:** one always-on machine (the mini) holds the synced copy. Laptops
  connect to the hub; the hub never connects to a laptop. A sleeping laptop is
  therefore harmless, and laptops need no ssh server. Laptop to laptop goes
  through the hub.
- **Git snapshots, not rsync.** rsync has no common ancestor, so it cannot tell
  a delete from a create or detect divergence. A worktree's `.git` is a file
  holding an absolute path and cannot be copied. macOS ships `openrsync`, whose
  options differ.
- **Claude first.** Other agent kinds store sessions differently and follow
  later.

## User experience

### Turning sync on and off

- `wsx workspace sync on|off <repo> <slug>` works on any existing workspace,
  with its agent running. Turning sync on does not restart the agent.
- `wsx workspace create … --sync` turns it on from the start.
- The dashboard gets the same toggle. The key is chosen in the implementation
  plan.
- Turning sync off is allowed only on the active machine. It deletes the hub's
  synced copy. The local workspace becomes an ordinary one; worktrees left on
  other machines are kept, marked as stale copies that can be archived.

### Picking up

Synced workspaces appear in every machine's normal dashboard list, with a badge:

| Badge | Meaning |
|---|---|
| `synced` | Active here, hub up to date |
| `sync pending 4m` | Active here, last sync 4 minutes ago |
| `on mini` | Active elsewhere; Enter offers to pick it up |
| `diverged` | Work was done here after another machine took over |

Enter on an `on <machine>` row (or `wsx workspace pickup <repo> <slug>`) opens a
prompt with the last sync time and the agent's status:

1. The hub records the request.
2. The active machine sees it, stops the agent, does a final sync and releases.
   If the agent is mid-turn, the prompt offers "now" or "when the turn ends".
3. This machine restores the state and resumes the conversation.

If the active machine does not answer within 30 seconds, the prompt says how old
the last sync is and offers **keep waiting** or **take over from the last sync**.

### What "exact state" covers

| Travels | Does not travel |
|---|---|
| Commits and branch | Running processes and dev servers |
| Staged, unstaged and untracked files | A tool call in progress |
| Ignored files listed in `sync_include` | Other ignored files (`target/`, `node_modules/`) |
| The agent's conversation | Claude's rewind history and per-project memory |
| Slug, recap, status, tags, yolo, queued messages | tmux sessions, pane layout |

The setup script runs on a machine's first pickup. The machines can differ in
OS, CPU and paths, so on resume wsx tells the agent the old and new worktree
path, and that build output and processes did not come along.

## Architecture

```
laptop (active) ── ssh: git push + `wsx sync …` ──▶ hub (mini)
laptop (pickup) ◀─ ssh: git fetch + `wsx sync …` ── hub (mini)
hub (active or pickup): the same operations, run locally
```

The hub stores code as refs in its registered clone of the repo, and everything
else in its wsx database and state directory. **Background sync never touches a
worktree.** Files are written only at pickup, so an idle copy cannot conflict,
and the hub spends disk on objects rather than extra checkouts and builds.

### Configuration

- `sync_hub`: a name from `shared_hosts`, or `self` on the hub.
- `sync_include` (per repo): ignored paths to carry, e.g. `.env`. Default empty.

### Identity

Each synced workspace has a UUID; row ids and slugs are per machine. Repos are
registered under different names (`workspacex`, `wsx Lua` / `wsx-lua-modules`),
so they are matched by normalized `origin` URL. No match, or more than one, is an
error naming the candidates. If the slug is taken locally, the pickup gets a
numeric suffix.

### Code snapshot

Two refs per workspace, pushed atomically:

- `refs/wsx/sync/<uuid>/head`: the branch tip.
- `refs/wsx/sync/<uuid>/work`: a commit whose tree is the full working tree.
  Its first parent is HEAD; its second is a commit of the staged tree.

The snapshot runs `git add -A` against a separate index file, so the user's index
and `git status` are unaffected. `sync_include` files travel in the state bundle,
never as git objects, so secrets do not enter the object store.

To restore: point the branch at `head`, apply `work` with a two-tree
`git read-tree -u -m` against a separate index, then load the staged tree into
the real index.

Sync pauses, with the reason on the row, during a merge or rebase
(`git::operation_in_progress`), with unmerged paths, or when new untracked files
exceed 100 MB. Repos using submodules or Git LFS are refused when sync is turned
on.

### State bundle

A versioned tar stream over ssh stdin/stdout containing:

- workspace metadata (JSON);
- per agent: kind, label and `agent_session_id`;
- each Claude transcript `<id>.jsonl` and its `<id>/` directory, placed at pickup
  in the directory for the new worktree path;
- `sync_include` files.

Bundles are stored with mode 0600. Extraction accepts only relative paths under
known roots and rejects links and `..`. The existing `Continue` spawn path then
resumes by `agent_session_id`.

A workspace with an agent kind that is not yet supported can still sync. The
prompt says that agent will start fresh, with a brief built from the recap.

### Ownership

The hub's database holds, per workspace, the active machine, an **epoch**, the
last sync and any pickup request. Changes happen in one immediate transaction.

- Every pickup increments the epoch, and every sync carries the sender's epoch.
- The hub rejects a sync with an old epoch. The sender then stops its agent,
  shows `diverged`, and saves its state under
  `refs/wsx/sync/<uuid>/diverged/<machine>-<epoch>`.
- An active machine that cannot reach the hub keeps working and syncs later.

The user resolves `diverged` by keeping either side or merging the code
(`git merge-tree --write-tree`, with the last common snapshot as the base). The
two conversations cannot be merged; one is chosen and the other's transcript is
kept.

### When syncs happen

The active machine syncs when an agent's turn ends, on quit, and every 30 seconds
if anything changed. It checks the hub for pickup requests every 10 seconds. Both
run as dashboard background tasks. **With no dashboard running, nothing syncs**,
so quitting does a final sync and reports if it fails.

### Restoring over an existing copy

On release, a machine records the snapshot it handed over. At the next pickup
there, the worktree is snapshotted again; if it differs, someone edited the
inactive copy. Those edits are saved under a `diverged` ref and the user is asked
before anything is replaced. `read-tree -m` also refuses to overwrite files that
change in between.

### Archiving

Only the active machine can archive. This removes the hub's copy and leaves a
tombstone; other machines offer to archive their stale worktree, never doing so
on their own.

## Failure handling

| Failure | Behavior |
|---|---|
| Hub unreachable | Keep working; badge shows the last sync's age |
| Connection drops mid-sync | Refs and bundle become visible only when both are complete; the previous sync remains usable |
| Pickup fails while restoring | The epoch is already claimed, so retry here from the same sync; the hub copy is intact |
| Setup script fails | Same as create today: workspace kept, failure shown |
| Different sync protocol versions | Refused, naming the machine to upgrade |

## What has been verified

Tested with git 2.56 in scratch clones on one Linux machine:

- Head, staged, unstaged, deleted, untracked, mode-changed and symlinked files
  restored through a hub clone with identical `git status`, diffs and files.
- On this repo (707 files), snapshot, push and apply took about 0.10s, 0.02s and
  0.05s over a local transport. An ssh round trip to the mini took 0.24s.
- Unsynced edits and colliding untracked files make the apply refuse and are left
  intact.
- Claude 2.1.358 resumed a session from a different directory with its transcript
  copied there, and reported the new directory. The original was still present, so
  this does not prove that the copy alone is enough.

**Not yet verified:** resuming on another machine or OS; macOS's case-insensitive
filesystem and git 2.50; large repos and transcripts.

## Testing

- **Unit:** origin URL matching, bundle path safety, epoch transitions, migration.
- **Integration:** two state directories and two clones on one machine, with a
  fake ssh through `WSX_SSH_BIN`: round trip, take-over with a stale owner, edited
  inactive copy, interrupted sync.
- **Manual:** a `docs/manual-tests` procedure between the mini and a Framework.

## Phasing

0. **Check:** resume one real Claude session between macOS and Linux. If this
   fails, the conversation part of the design changes.
1. **Manual pickup:** `sync on|off`, `sync now` and `pickup` in the CLI, with the
   hub store, epochs and both restore paths. An explicit `sync now` is needed
   before leaving a machine.
2. **Background sync:** automatic syncs, pickup requests, dashboard badges and
   prompts. This is the point where the goal is met.
3. **Later:** divergence merging in the dashboard, then other agent kinds.

In phase 1, `diverged` work is saved and reported but resolved by hand.
