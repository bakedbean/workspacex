# Synced Workspaces Implementation Plan

**Goal:** Turn sync on for a workspace, then press Enter on it from any machine to
continue it there, code and conversation included.

**Spec:** `docs/superpowers/specs/2026-12-25-synced-workspaces-design.md`

**Not included:** merging diverged work in the dashboard; agent kinds other than
Claude.

**Stages (one stacked PR each):** 1 foundation (tasks 1-3), 2 transport (4-5),
3 handover (6-7b), 4 dashboard (8), 5 docs (9).

## CLI

```
wsx workspace sync on|off <repo> <slug>
wsx workspace sync list [--json]            # hosted here + on every shared host
wsx workspace create … --sync
wsx workspace pickup <repo> <slug> [--host <name>]   # same as Enter on the row
    [--take-over <epoch>]                   # continue from the last sync
    [--replace-edits]                       # drop (saved) edits to an inactive copy
wsx sync-host <verb> …                      # internal, run over ssh
```

## Global constraints

- Never start an agent over ssh. Pickup prepares the workspace; the local
  dashboard starts the agent on attach.
- Nothing visible changes on the host until refs and bundle have both arrived.
- Never replace worktree changes that have not been snapshotted.
- `sync_include` contents never enter git objects or logs.
- All remote calls go through the runner in `src/commands/shared_hosts.rs`
  (`remote_arg` quoting, `WSX_SSH_BIN`, BatchMode, timeout).
- Commits carry no attribution trailers.

## Review focus

- A handover that fails at any step leaves the old machine active.
- Two machines picking up at once: exactly one wins.
- A stale machine's sync is refused and its work is saved, not dropped.
- Picking up over a worktree edited while inactive.
- A malicious or corrupt bundle cannot write outside its roots.

---

### Task 1: Snapshot and restore (`src/git/snapshot.rs`)

- `take(worktree) -> Snapshot { head, work }`: separate index, `git add -A`,
  staged tree as second parent. Fixed identity, hooks and signing off.
- `restore(worktree, from: &Snapshot, to: &Snapshot)`: two-tree `read-tree -u -m`,
  move the branch, load the staged tree into the real index.
- `check_syncable(worktree)`: refuses submodules, LFS, unmerged paths and
  `git::operation_in_progress`; caps new untracked files at 100 MB.

- [x] Tests: staged + unstaged + deleted + untracked + mode + symlink round trip;
  real index bytes unchanged by `take`; local edit and untracked collision refused
  and left intact; each refusal; the cap.

### Task 2: Schema and store (`src/data/schema.rs` v38, `src/data/sync.rs`)

- `workspace_sync` (this machine's view): workspace id, sync UUID, host name (NULL
  = hosted here), epoch, active flag, last handed-over snapshot.
- `sync_host` (as host): UUID, origin URL, slug, active machine (NULL = released),
  epoch, head, work, bundle path, synced_at.
- `machine_id` setting, created on first use.
- Epoch transitions as single immediate transactions: `commit_sync`,
  `request_pickup`, `release`, `claim`.
- Extend `delete_workspace` to clear `workspace_sync`.

- [x] Tests: migration from v37; stale epoch refused; two claims, one winner;
  release then claim; force claim bumps the epoch.

### Task 3: Bundle (`src/sync/bundle.rs`)

- Adds the `tar` crate. Contents and versioned manifest as in the spec.
- Transcript source: `session_detect::claude_session_file` plus the sibling
  `<id>/` directory. Destination: the same encoding applied to the new path; add a
  helper there that does not require the file to exist.
- Written mode 0600 under the state directory.

- [x] Tests: round trip to a different path; `..`, absolute, symlink and hardlink
  entries refused; unknown version refused; missing transcript is not an error.

### Task 4: Host verbs (`wsx sync-host`, `src/sync/host.rs`)

- `info`: protocol version and synced workspaces as JSON.
- `begin <uuid>`: returns the repo path and a staging token (one ref per sync).
- `commit <uuid> --epoch <n> [--release]`: bundle on stdin; checks the epoch, then
  promotes staged refs and records the sync.
- `request <uuid> --machine <id>` records a pickup request; `poll <uuid>` lets the
  active machine see it.
- `claim <uuid> --machine <id> [--force <epoch>]` (`--force`: the user chose the last sync, seen at that epoch); `bundle <uuid>` streams it back.
- A stale commit stores its refs under `diverged/<machine>-<epoch>`.
- Hosted-here callers use the same functions without ssh.

- [x] Tests: interrupted staging leaves the last sync usable; stale commit is kept
  as diverged.

### Task 5: Sync on and off (`src/commands/sync.rs`)

- Parse and actions in `src/cli/parse/workspace.rs`, `src/cli/action.rs`.
- Repos matched by normalized `origin` URL (scp-style, ssh and https forms equal;
  `.git` ignored).
- Code travels by `git push` / `git fetch` with `GIT_SSH_COMMAND` set from
  `WSX_SSH_BIN`, to `<dest>:<repo path from begin>`.
- Per-repo `sync_include` setting: `wsx repo set-sync-include <repo> <paths>`.
- `sync on` does a first sync and prints that other machines need ssh access here.
  When sync is on already it syncs again. On an active copy whose host was removed
  from `shared_hosts`, this machine becomes the host; a host that is listed but
  unreachable, or no longer has the workspace, is an error.
- `sync off` on a copy whose host no longer has the workspace just unlinks it.

- [x] Tests: URL forms; on, list, off; off refused when not host or not active.

### Task 6: Handover on the machine being left

- Background task: sync on turn end, on quit and every 30s if changed; poll for a
  pickup request every 10s.
- On a request: stop agents, final sync, release. Follow `drain_share_requests`
  (`src/app/session.rs`): `harvest_session_identities` first, then kill direct
  sessions and `kill_tmux_sessions_for`. "When the turn ends" waits for that.
- Attaching while inactive is refused beside `attach_is_blocked`; message delivery
  must not spawn an agent either.

- [x] Tests: direct and tmux agents both stop; a failed final sync does not
  release; attach and delivery refused while inactive.

### Task 7: Pickup on the machine moved to

- Order: check the repo and any existing copy, request, wait up to 30s, claim,
  fetch, create or reuse the worktree, restore, unpack, write rows, run setup on
  first pickup, queue the "you moved" note.

- [x] Integration tests with two state directories, two clones and a fake ssh:
  A→B→A round trip; the host as either end; edited inactive copy; take-over then
  the stale side syncing; name clash gets a suffix; retry after a failed restore.

### Task 7b: Archiving and leftovers

- `sync::archive`: the host archives a workspace only while it is active there.
  It marks the `sync_host` row archived before teardown, undoes that if teardown
  fails, and then removes refs and bundle; the row stays as a tombstone.
- Archiving an inactive copy elsewhere removes only that copy. A copy that is
  active but hosted elsewhere is sent back to its host first (added after stage 5;
  schema 42, `PROTOCOL` 3): `handover::send_back` releases it with `Release::ToHost`,
  and `pickup::take_back` restores it from the host's dashboard. `resting` on the
  link keeps queued messages from starting its agents until the user opens it.
- `sync::host::sweep_orphans`, on dashboard start, removes refs and bundles left by
  a `sync off` or archive that was killed while cleaning up. It goes by the bundle,
  which is removed last; refs without one are left, because another install can
  share the clone. Diverged work is never swept.

- [x] Tests: each refusal, the tombstone seen from another machine, the sweep.

Known gaps after stage 3:

- An agent's reported status does not travel (the spec lists it): agents start
  afresh on the other machine and report anew. Since stage 4 the host knows it, for
  the pickup prompt.
- Only a running dashboard answers a pickup. Without one, `--take-over` is the way.

### Task 8: Dashboard

- Refresh synced workspaces from each `shared_hosts` entry every 30s.
- Rows and badges from the spec, the sync toggle, and the pickup prompt (now / when
  the turn ends; keep waiting / take over from the last sync).

- The active machine's dashboard tells the host that it runs and what its agents
  reported, with the poll it does anyway (schema 41, `PROTOCOL` 2). The prompt shows
  it, and waiting for a turn to end lasts as long as that dashboard says it goes on.
- `sync::pickup::Stopped` types the outcomes a user decides about. The CLI prints them
  as before.
- `Y` turns sync on or off, after asking. Enter on a stale copy offers to archive it.

- [x] Tests: each badge; prompt transitions; an unreachable host names itself.

Known gaps after stage 4:

- A synced workspace of a repo that isn't registered on this machine is only in
  `wsx workspace sync list`, not on the dashboard.
- The age in "last sync" compares two machines' clocks, so it is off by as much as
  they are.
- Both machines need the same sync protocol; one that is older is named with an
  error that says which to upgrade.

### Task 9: Docs and manual test

- Book: CLI reference and a "Synced workspaces" page. `skills/wsx/SKILL.md` CLI
  surface.
- `docs/manual-tests/synced-workspaces.md`: Mac ↔ Linux, hosting in each direction.
  **This includes the untested step: a Linux conversation resumed on macOS, from
  the Mac's own terminal.**

- [x] Book page, CLI reference, keybindings, settings and `skills/wsx/SKILL.md`.
- [x] `docs/manual-tests/synced-workspaces.md` is written.
- [ ] The manual test was run between a real Mac and Linux machine.
- [x] `cargo fmt --check`, clippy and the full test suite pass.

Known gaps after stage 5:

- `sync_include` is set per machine. A pickup on a machine without it leaves the
  files out without saying so.
