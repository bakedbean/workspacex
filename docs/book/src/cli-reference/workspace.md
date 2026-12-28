# wsx workspace

Commands that create, inspect and retire workspaces. Each workspace is a git worktree on its own branch, with one or more agents.

## wsx workspace create

```
wsx workspace create <repo> [--name <slug>] [--yolo] [--shared] [--start [--json]] [--agent <kind>] [--prompt <text>] [--continues <slug>] [--stack-on <slug> [--at <rev>]] [--sync] [--host <name>]
```

Creates a branch and worktree in `<repo>`, like `n` on the dashboard.

| Flag | Effect |
| --- | --- |
| `--name <slug>` | Workspace name. The branch is `<branch_prefix>/<slug>`. Default: a generated name like `merry-birch`. |
| `--yolo` | Skip permission prompts in the agent session. |
| `--shared` | Run the workspace's agents under tmux. See [Shared workspaces](../integrations/shared-workspaces.md). |
| `--start` | Have the running dashboard start the agents in tmux, wait until they're live, and print the sessions to attach to. Implies `--shared`. |
| `--json` | With `--start` only: print the workspace record on stdout, even when the start fails. |
| `--agent <kind>` | `claude`, `pi`, `hermes`, `codex`, `omp` or `agy`. Overrides the `coding_agent` setting. See [Coding agents](../agents/coding-agents.md). |
| `--prompt <text>` | Queue a first task for the primary agent, like an immediate [`wsx agent send`](agent.md#wsx-agent-send). It's queued as soon as the worktree is checked out, so the agent can start on it while the setup script is still running; with `--stack-on` it's queued after the layer is linked to its series (after setup), not at checkout. If it can't be queued, the create fails. |
| `--continues <slug>` | Join `<slug>`'s [series](#wsx-series-show) as its next part, starting a series if `<slug>` isn't in one. `<slug>` must be a workspace in the same repo. |
| `--stack-on <slug>` | Start a stacked-PR layer: the new branch begins at `<slug>`'s branch tip, and the workspace joins `<slug>`'s series as its next part, recording `<slug>`'s part as its stack parent. Not combinable with `--continues`. `<slug>` must be a workspace in the same repo. |
| `--at <rev>` | With `--stack-on` only: start from `<rev>` instead of the tip, to split a branch. `<rev>` must build on `<slug>`'s branch tip, or `create` refuses and makes nothing; trim `<slug>`'s branch to its layer first with `git reset --hard`. `<rev>` resolves in the repo's main checkout, not the workspace you run from, so pass a SHA or branch name rather than a `HEAD`-relative rev. |
| `--sync` | Turn sync on for the new workspace, hosted on this machine. See [Synced workspaces](../integrations/synced-workspaces.md). If that fails, `create` warns and still succeeds. |
| `--host <name>` | Create the workspace on a [`shared_hosts`](../integrations/shared-workspaces.md#from-the-command-line) machine over ssh, and start its agents there. Implies `--shared --start`. Not combinable with `--continues`, `--stack-on`, `--prompt`, `--sync` or `--json`. |

- Run from inside a workspace, `create` inherits that workspace's yolo mode and agent kind unless you pass `--yolo` or `--agent`. It prints what it inherited.
- wsx refuses a slug that git can't use in a branch name, or whose branch already exists or clashes with an existing branch path (`wsx/foo` blocks `wsx/foo/bar`).
- A failing setup script prints a warning and its log path. The workspace is still created.
- `--start` and `--prompt` need a running dashboard. Without one, `--start` fails after creating the workspace, and a `--prompt` stays queued until a dashboard starts.

Starting work from a phone over SSH, with a dashboard already running in tmux on the host:

```
wsx workspace create backend --prompt "Fix the flaky input PTY tests"
```

Without `--name`, the agent renames the workspace and branch from the prompt. See [Auto-rename](../configuration/auto-rename.md).

## wsx workspace list

```
wsx workspace list [<repo>] [--json]
```

Lists workspaces as tab-separated `repo  slug  branch  worktree_path` rows, optionally for one repo.

`--json` prints one object per workspace with everything its dashboard row shows:

```json
{
  "repo": "backend",
  "slug": "add-widgets",
  "branch": "eg/add-widgets",
  "path": "/home/me/.local/state/wsx/worktrees/backend/add-widgets",
  "status": {"state": "working", "message": "running tests", "source": "model", "reported_at": 1790342366562},
  "recap": {"goal_short": "POST /widgets", "state_short": "tests failing", "next_short": "fix validation"},
  "agents": [{"id": 12, "label": "claude", "kind": "claude", "primary": true, "status": {"state": "working", "...": "..."}}],
  "pr": {"state": "open", "number": 241, "url": "https://github.com/acme/backend/pull/241", "review": "approved", "unresolved": 0, "comments": 2, "fetched_at": 1790342836000},
  "tags": ["spike"]
}
```

- `status` is the workspace's combined status. See [Status and recap](../agents/status-and-recap.md).
- `pr` is the last PR state the dashboard or a desktop widget cached. `list` makes no network calls. `pr.state` is one of `no_pr`, `draft`, `open`, `conflicted`, `merged` or `closed`. `pr.comments` counts people's general comments on an open PR (bots left out), out of its latest 100.
- A field that was never set is `null`.

## wsx workspace path

```
wsx workspace path <repo> <slug>
```

Prints the workspace's worktree path, for `cd "$(wsx workspace path backend my-slug)"`.

## wsx workspace rename

```
wsx workspace rename <repo> <old-slug> <new-slug>
```

Renames the workspace and its git branch together. Use this instead of `git branch -m`, which leaves wsx out of sync.

- The worktree directory doesn't move. It keeps the old slug, and the command prints the unchanged path.

## wsx workspace archive

```
wsx workspace archive <repo> <slug> [--keep-worktree] [--force-delete-branch]
```

Retires a workspace, like the dashboard's archive action. In order, it:

1. stops the workspace's tmux agent sessions;
2. stops [tracked processes](../dashboard/process-tracking.md) under the worktree (`SIGTERM`, then `SIGKILL` after two seconds), unless `--keep-worktree`;
3. runs the repo's [archive script](../configuration/setup-scripts.md);
4. force-removes the worktree, unless `--keep-worktree`. **Uncommitted changes are lost.**
5. deletes the branch, then unregisters the workspace.

| Flag | Effect |
| --- | --- |
| `--keep-worktree` | Keep the worktree directory and leave its processes running. |
| `--force-delete-branch` | Delete the branch even if it isn't merged. Without it, an unmerged branch is kept. |

- A [synced workspace](../integrations/synced-workspaces.md#archive) is archived for good only on its host, while it's active there. On another machine where it's active, the command first sends it back to its host, and fails without removing anything if it can't. Archiving a copy that isn't active removes only that copy.

## wsx workspace share

```
wsx workspace share <repo> <slug> [--restart [--json]]
```

Switches a workspace to tmux-backed agent sessions, so other terminals or machines can attach. See [Shared workspaces](../integrations/shared-workspaces.md).

| Flag | Effect |
| --- | --- |
| `--restart` | Have the running dashboard restart the agents in tmux now, and print the sessions to attach to. |
| `--json` | With `--restart` only: print the workspace record as JSON. |

- Without `--restart`, running sessions keep their current backend until they restart.

## wsx workspace unshare

```
wsx workspace unshare <repo> <slug>
```

Switches a workspace back to direct (non-tmux) agent sessions. Running sessions change on their next restart.

## wsx workspace sync

```
wsx workspace sync on|off <repo> <slug>
wsx workspace sync list [--json]
```

Turns sync on or off for a workspace, or lists synced workspaces. See [Synced workspaces](../integrations/synced-workspaces.md).

- `on` makes this machine the workspace's host and does the first sync. If sync is already on, it syncs now and prints what's wrong if it can't.
- `off` works on the host, while the workspace is active there. On another machine, it's refused unless the host no longer has the workspace. The copy there then becomes a workspace of its own.
- `list` asks every host in `shared_hosts`, and prints one tab-separated line per workspace: repo, name, host, where it's active, epoch, and age of the last sync. The repo is its `origin` URL if it isn't registered here. A host that can't be reached gets a warning on stderr.

```
backend	fix-login	hosted here	active here	epoch 3	synced 12s ago
backend	add-widgets	hosted mini	active on studio	epoch 1	synced 4m ago
```

The epoch goes up by one with every pickup.

`--json` prints `{"workspaces": [...], "failed": [...]}`. `failed` has a `host` and an `error` for each host that couldn't be asked. Among a workspace's fields:

| Field | Meaning |
| --- | --- |
| `host` | The host's name in `shared_hosts`, or `null` if it's hosted here. |
| `repo` | The repo's name here, or `null` if it isn't registered. |
| `slug`, `origin`, `epoch` | The workspace's name, its repo's `origin`, and the epoch. |
| `active` | `id` and `name` of the machine it's active on, or `null` while it's between two. |
| `active_here` | Whether that's this machine. |
| `synced_at` | When it last synced, or `null`. |

## wsx workspace pickup

```
wsx workspace pickup <repo> <slug> [--host <name>] [--take-over <epoch>] [--replace-edits]
```

Continues a synced workspace on this machine, like `Enter` on its dashboard row. `<repo>` is the repo's name here. It asks the machine where the workspace is active to hand it over, waits up to 30 seconds, restores the code and conversations, and prints the worktree path. The agents start when you attach.

| Flag | Effect |
| --- | --- |
| `--host <name>` | Look only on this `shared_hosts` machine. Needed when several hosts have a workspace of that name. |
| `--take-over <epoch>` | Don't ask the other machine: continue from the last sync. Work done there since stays there as [diverged work](../integrations/synced-workspaces.md#diverged-work). |
| `--replace-edits` | Replace edits made to this machine's copy while the workspace was active elsewhere. They're saved first. |

- If the other machine doesn't answer, the error gives the `--take-over` command and the epoch. If another machine picked the workspace up since, the epoch no longer matches and the take-over is refused.
- `Ctrl-c` while it waits withdraws the request.
- A pickup that was cut short can be run again.

## wsx workspace tag

```
wsx workspace tag add|rm <tag>... [--workspace <repo>/<slug>]
wsx workspace tag list [--workspace <repo>/<slug> | --all] [--json]
```

Adds, removes or lists [workspace tags](../dashboard/tags-and-hiding.md) on the current workspace, then prints its tags.

| Flag | Effect |
| --- | --- |
| `--workspace <repo>/<slug>` | Act on another workspace. |
| `--all` | `list` only: print `tag<TAB>count` for every tag in use. |
| `--json` | `list` only: print an array of tags, or `{"tag", "workspaces"}` objects with `--all`. |

- Tags are lowercased. Each must be 1–32 characters of `a-z 0-9 - _`, starting with a letter or digit. If any tag is invalid, nothing is written.

## wsx series show

```
wsx series [show] [--workspace <repo>/<slug>] [--json]
```

Prints the series the workspace belongs to: its title, then one line per part with the part number, slug, branch, PR, `on part N` for a stacked part, and `archived` for parts whose workspace is gone. Prints `not part of a series` for a workspace outside one, or `null` with `--json`. In `--json`, each part also carries `base` (the branch its PR targets: the stack parent's branch, else the repo's base branch) and `stacked_on` (the parent's part number, or `null`).

A series is the numbered chain of workspaces a feature ships through, one small PR each. A workspace joins one when it is created with `--continues`, which the `handoff` skill passes. Parts keep their number, branch and last PR after their workspace is archived, and the dashboard keeps checking an archived part's PR by number until it is merged or closed. A part archived before wsx ever saw its PR has no number to check, so it shows no PR. The [repo focus view](../dashboard/repo-focus.md#the-row) shows each workspace's part.

```
Focus view declutter
  1  focus-view-declutter  bakedbean/focus-view-declutter  #466 merged  archived
  2  focus-diff-bars       bakedbean/focus-diff-bars       #469 draft
```

## wsx series title

```
wsx series title <text> [--workspace <repo>/<slug>]
```

Names the feature the series builds. A new series has no title, and shows part 1's slug until it gets one. An empty `<text>` clears the title.

## wsx stack restack

```
wsx stack restack [--workspace <repo>/<slug>]
```

Moves a stacked layer onto its new base after the layer below merges or changes. Layers come from `wsx workspace create --stack-on`; a workspace that isn't one is refused with `<slug> is not a stacked workspace`, and a layer already restacked onto the repo base with `<slug> already sits on the repo base`.

It rebases the layer onto the parent's branch, or onto the repo's base branch once the parent has merged, and records that as the layer's new base. Then it prints:

- `rebased onto <base> (<sha>)`, or `recorded <base> (<sha>) as the new base` when no rebase was needed, or `already up to date`;
- `push: git push --force-with-lease`;
- `check the PR base: gh pr edit --base <branch>` when the PR's base branch should change.

It refuses, changing nothing, for:

- uncommitted changes; a rebase, merge or cherry-pick in progress; a worktree not on the layer's branch (detached, or another branch checked out); a layer with no recorded base; a parent PR closed, or a parent workspace archived, without merging; a branch rewritten outside restack (a manual rebase, say), so its recorded base is no longer in its history.

If the rebase stops on conflicts it prints `rebase onto <base> (<sha>) stopped on conflicts` and exits 1. Resolve them, run `git rebase --continue`, then run `wsx stack restack` again to record the new base. If GitHub can't be reached, it uses the last known PR state and says so.
