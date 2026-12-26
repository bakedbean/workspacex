# Synced Workspaces — Design

**Date:** 2026-12-25
**Status:** Proposed

## Problem

A wsx workspace lives on one machine. Remote attach (`H`) reaches it from
elsewhere, but the work itself never moves: the host must be up and reachable,
and local tools (editor, browser, dev server) are on the wrong machine.

## Goal

Work on machine A, move to machine B, and pick up the same workspace there in the
state it was in: code, uncommitted changes and conversation. Return to A and pick
it up again in its new state.

The motivation is convenience, not performance.

**Out of scope:** two machines working on one workspace at once; running single
commands on another machine; migrating live processes; replacing tmux-shared
workspaces, which stay the answer when away from home.

## Decisions made during brainstorming

- **One active machine.** A workspace is active on exactly one machine. Others
  can only pick it up. There is no two-way live file sync.
- **Opt-in per workspace**, at creation or at any later time.
- **The host is per workspace.** The machine where sync is turned on is that
  workspace's host. No setting names a host, and no machine has a special role:
  A can host one workspace while B hosts another. The host stays the same when
  the workspace is picked up elsewhere.
- **Host is not the same as active.** The host keeps the authoritative synced
  copy and the ownership record. The active machine is where the work is
  happening now.
- **Every machine keeps a copy.** A host may be a laptop that sleeps, so the
  others fetch its synced workspaces in the background and can take over from
  their own copy.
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
- The machine where sync is turned on becomes the host. Nothing else is
  configured, beyond the machines listing each other in `shared_hosts`.
- Turning sync off happens on the host, while the workspace is active there. The
  workspace becomes an ordinary local one. Worktrees left on other machines are
  kept, marked as stale copies that can be archived.
- To change the host, turn sync off and then on again on the new machine. If a
  host is gone for good, `sync on` on the active copy makes that machine the host
  under a new identity.

### Picking up

Synced workspaces appear in every machine's normal dashboard list, with a badge:

| Badge | Meaning |
|---|---|
| `synced` | Active here, synced copy up to date |
| `sync pending 4m` | Active here, last sync 4 minutes ago |
| `on <machine>` | Active elsewhere; Enter offers to pick it up |
| `diverged` | Work was done here after another machine took over |

Enter on an `on <machine>` row (or `wsx workspace pickup <repo> <slug>`) opens a
prompt with the last sync time and the agent's status:

1. The host records the request.
2. The active machine sees it, stops the agent, does a final sync and releases.
   If the agent is mid-turn, the prompt offers "now" or "when the turn ends".
3. This machine restores the state and resumes the conversation.

If the active machine does not answer within 30 seconds, or the host cannot be
reached, the prompt says how old the newest copy is and offers **keep waiting** or
**take over from that copy**.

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
active machine ── ssh: git push  + `wsx sync …` ──▶ host   (its changes)
other machines ◀─ ssh: git fetch + `wsx sync …` ─── host   (their copies)
```

When the host is itself the active machine, the first step is local.

All connections go **to the host**. So a machine sees the synced workspaces of
every host in its `shared_hosts`, and a machine that hosts must accept ssh. For
any machine to be able to host, each lists the others and runs an ssh server.
When sync is turned on, wsx cannot tell who can reach this machine, so it prints
that requirement.

Each machine stores code as refs in its registered clone of the repo, and
everything else in its wsx database and state directory. **Background sync never
touches a worktree.** Files are written only at pickup, so an idle copy cannot
conflict, and it costs git objects rather than a checkout and a build.

### Configuration

- `shared_hosts` (existing): the machines to look for synced workspaces on. There
  is no host setting.
- `sync_include` (per repo): ignored paths to carry, e.g. `.env`. Default empty.

### Identity

Each synced workspace has a UUID, and each wsx install has a machine UUID with the
hostname as its display name. Row ids and slugs are per machine. Repos are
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

The host's database holds, per workspace, the active machine, an **epoch**, the
last sync and any pickup request. Changes happen in one immediate transaction.

- Every pickup increments the epoch, and every sync carries the sender's epoch.
- The host rejects a sync with an old epoch. The sender then stops its agent,
  shows `diverged`, and saves its state under
  `refs/wsx/sync/<uuid>/diverged/<machine>-<epoch>`.
- An active machine that cannot reach the host keeps working and syncs later.

**Taking over while the host is unreachable** is provisional: the new machine
works from its copy, remembers that copy's epoch and snapshot, and claims
ownership once the host is back.

- Host unchanged since that copy: the claim is accepted.
- Host has newer work, or another machine claimed first: the claim is refused.
  Nothing is overwritten; the claimant becomes `diverged`.

**Returning to a host that was asleep:** its copy may be old, because the active
machine had nowhere to send its changes. That machine retries every 10 seconds,
so its changes normally arrive soon after the host wakes. Until they do, or if
that machine is now asleep, the pickup prompt says that the host's copy may be
missing work done on `<machine>`.

The user resolves `diverged` by keeping either side or merging the code
(`git merge-tree --write-tree`, with the last common snapshot as the base). The
two conversations cannot be merged; one is chosen and the other's transcript is
kept.

### When syncs happen

The active machine syncs when an agent's turn ends, on quit, and every 30 seconds
if anything changed. It checks the host for pickup requests every 10 seconds.
Other machines fetch new copies from each host every 30 seconds. All of this runs
in dashboard background tasks.

**A machine syncs only while its dashboard is running.** A host still accepts
syncs and serves copies without one, because each request over ssh runs its own
short-lived `wsx` process. Quitting does a final sync and reports if it fails.

### Restoring over an existing copy

On release, a machine records the snapshot it handed over. At the next pickup
there, the worktree is snapshotted again; if it differs, someone edited the
inactive copy. Those edits are saved under a `diverged` ref and the user is asked
before anything is replaced. `read-tree -m` also refuses to overwrite files that
change in between.

### Archiving

The workspace is archived on its host, while active there. That leaves a
tombstone; other machines offer to archive their stale copy and never do so on
their own. Archiving an inactive copy on another machine removes only that copy.

## Failure handling

| Failure | Behavior |
|---|---|
| Host unreachable | Keep working; badge shows the last sync's age |
| Connection drops mid-sync | Refs and bundle become visible only when both are complete; the previous sync remains usable |
| Pickup fails while restoring | The epoch is already claimed, so retry here from the same sync; the host's copy is intact |
| Setup script fails | Same as create today: workspace kept, failure shown |
| Different sync protocol versions | Refused, naming the machine to upgrade |

## What has been verified

Tested with git 2.56 in scratch clones on one Linux machine:

- Head, staged, unstaged, deleted, untracked, mode-changed and symlinked files
  restored through a second clone with identical `git status`, diffs and files.
- On this repo (707 files), snapshot, push and apply took about 0.10s, 0.02s and
  0.05s over a local transport. An ssh round trip between two machines took 0.24s.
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
  fake ssh through `WSX_SSH_BIN`: round trip, take-over with a stale owner,
  provisional claims accepted and refused, a different host per workspace, edited
  inactive copy, interrupted sync.
- **Manual:** a `docs/manual-tests` procedure between a Mac and a Linux
  machine, hosting in each direction.

## Phasing

0. **Check:** resume one real Claude session between macOS and Linux. If this
   fails, the conversation part of the design changes.
1. **Manual pickup:** `sync on|off`, `sync now` and `pickup` in the CLI, with the
   per-workspace host store, epochs and both restore paths. The host must be
   reachable, and an explicit `sync now` is needed before leaving a machine.
2. **Background sync:** automatic syncs and copies, pickup requests, provisional
   take-over, dashboard badges and prompts. This is the point where the goal is met.
3. **Later:** divergence merging in the dashboard, then other agent kinds.

In phase 1, `diverged` work is saved and reported but resolved by hand.
