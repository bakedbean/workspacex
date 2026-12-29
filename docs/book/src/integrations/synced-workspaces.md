# Synced workspaces

A synced workspace can move between your machines. Work on it at your desk, then press `Enter` on it on your laptop and carry on there, with the same commits, uncommitted changes and Claude conversation. Later, pick it up again at your desk.

It's active on one machine at a time. To reach an agent that stays where it is, use a [shared workspace](shared-workspaces.md) instead.

## Set up your machines

One machine is the workspace's **host**: the one where you turn sync on. It keeps the last synced state and the record of which machine the workspace is active on. Any machine can host, and each workspace has its own host, which stays the same wherever you pick the workspace up.

- Every other machine needs key-based ssh access to the host, and an entry for it in [`shared_hosts`](shared-workspaces.md#browse-another-machine). The host needs no access to them. If you want to host on either machine, set this up both ways.
- On the host, `wsx` must be on the PATH of a login `sh`. Check with `ssh <host> "sh -lc 'which wsx'"`, and see [Requirements for remote hosts](shared-workspaces.md#requirements-for-remote-hosts) for the macOS PATH. A Mac that hosts needs **Remote Login** turned on in its sharing settings.
- Register the repo on each machine. Its name and path can differ: wsx matches repos by their `origin` URL, and treats the ssh and https forms as the same. The repo needs an `origin`, and only one registered repo may have it.
- Upgrade wsx on all machines together. Two versions with different sync protocols refuse to talk, and the error says which machine to upgrade.

The host must be reachable whenever you pick a workspace up. If it isn't, the pickup fails with an error that names it. There's no offline workaround. The active machine can keep working meanwhile, and syncs once the host is back.

## Turn sync on or off

Select the workspace on the dashboard and press `Y`, press `Ctrl-x Y` while attached to it, or use the command line:

```bash
wsx workspace sync on <repo> <slug>
wsx workspace create <repo> --sync
wsx workspace sync off <repo> <slug>
```

To turn it on for a workspace on another machine, press `H`, open that machine and press `Y` on the workspace. That machine becomes the host, the same as if you had turned sync on there. The workspace shows on your dashboard, but isn't picked up until you do so.

Turning sync on doesn't restart the agents. Turn it off on the host, while the workspace is active there. The workspace carries on as an ordinary one, and copies on other machines become stale.

While a dashboard runs on the active machine, it syncs when an agent's turn ends, every 30 seconds if something changed, and when you quit.

## Pick a workspace up

Synced workspaces from every host in `shared_hosts` show in the normal dashboard list. One with no copy on this machine yet has a row starting with `⇄`. Press `Enter` on a workspace that's active elsewhere to see its last sync and what its agent is doing:

| Key | Action |
| --- | --- |
| `y` | Pick it up now. |
| `w` | Pick it up when the agent's turn ends. Offered while the agent is mid-turn. |
| `n` / `Esc` | Cancel. |

The dashboard on the other machine stops the agents there, sends the final state and lets go. This machine restores it and attaches. On a machine's first pickup, the repo's [setup script](../configuration/setup-scripts.md) runs too.

From a shell, [`wsx workspace pickup`](../cli-reference/workspace.md#wsx-workspace-pickup) does the same without attaching.

### When the other machine doesn't answer

Only a running dashboard can hand a workspace over. If none answers within 30 seconds, you can keep waiting (`w`) or take over from the last sync (`t`).

Quitting wsx syncs one last time but doesn't let go of the workspace, so taking over is the normal way to continue after you quit on the other machine. Work done there after the last sync stays on that side as [diverged work](#diverged-work). It isn't merged. Agents of a tmux-shared workspace keep working after you quit wsx, so leave the dashboard running for those.

## What travels

| Travels | Doesn't travel |
| --- | --- |
| Commits and the branch, pushed or not | Running processes and dev servers |
| Staged, unstaged and untracked files | A tool call in progress |
| Ignored files listed in `sync_include` | Other ignored files, such as `target/` and `node_modules/` |
| Claude conversations | Other agents' conversations |
| Name, recap, tags, permissive mode, queued messages | Agent status, tmux sharing and pane layouts |

- Each agent gets a message saying that it moved, with the old and new worktree paths.
- Claude resumes its conversation. Codex, pi and the other kinds start a new one, briefed from the workspace's recap.
- If the name or branch is already taken on this machine, the copy gets a number, such as `fix-login-2`. Other machines keep the original name.
- While a workspace isn't active on a machine, no agent starts in its copy there. Messages sent to that copy stay queued until you pick the workspace up on that machine.

### Ignored files

List the ignored files a repo's workspaces need, such as `.env`. **Set this on every machine**: a machine only sends and accepts the files on its own list, and a pickup doesn't mention files it left out.

```bash
wsx repo set-sync-include <repo> .env,config/local.json
```

- The files are copied to the host, and to machines that pick the workspace up. They are kept in files only you can read, and never go into git objects or logs.
- Paths are relative to the worktree. A directory includes everything in it.
- wsx refuses to sync if a listed file isn't ignored by git.

## Badges

A synced workspace has a `⇄` left of its branch, next to the `◇` of a tmux-shared one. It is green when the host is up to date and otherwise takes the color of the badge at the end of the row:

| Badge | Meaning |
| --- | --- |
| `synced` | Active here, and the host is up to date. |
| `sync pending 4m` | Active here, last synced 4 minutes ago. |
| `on <machine>` | Active on that machine. |
| `on another machine` | Active elsewhere. The host hasn't said where. |
| `handing over` | Being handed to another machine. |
| `free to pick up` | Handed over or sent back to its host, but no machine has it now. |
| `pickup unfinished` | A pickup here was cut short. Press `Enter` to finish it. |
| `diverged` | Work was done here after another machine took over. |
| `stale copy` | Archived on its host, or its sync was turned off. Press `Enter` to archive the copy. |

If `sync pending` stays, run `wsx workspace sync on <repo> <slug>` again. It syncs at once and prints what's wrong. A host that didn't answer is also named above the list.

## Diverged work

wsx saves work that it can't sync as a git ref, in one of two cases:

- **Another machine took over** while you had newer work here. The agents here stop, and the badge says `diverged`. The ref is usually in the host's clone of the repo, or in this machine's if the host couldn't take it. The next pickup here tells you its name. Work that can't be saved, because a merge is in progress for example, stays in the worktree.
- **You edited an inactive copy.** The next pickup here saves the edits in this machine's clone and stops. Press `r` to replace them with the workspace's current state, or add `--replace-edits` to the command.

wsx can't merge it for you. Bring the work back with git, in a worktree of the clone that has the ref:

```bash
git for-each-ref refs/wsx/sync           # the refs with /diverged/ in their name
git diff HEAD <ref>                      # compare
git checkout <ref> -- <path>             # take a file from it
```

## Archive

What archiving does depends on where you do it:

| Where | What happens |
| --- | --- |
| On the host, while it's active there | The workspace is archived for good. Copies on other machines become stale, and each machine offers to archive its own. |
| On another machine, while it's active there | wsx sends the workspace back to its host, then removes the copy here. |
| Where it isn't active | Only that copy is removed. On the host, wsx refuses; pick the workspace up there first. |

### Send a workspace back to its host

When you're done with a workspace on a machine that doesn't host it, press `d` there and confirm with `y`, or run [`wsx workspace archive`](../cli-reference/workspace.md#wsx-workspace-archive). wsx stops the agents, sends the final state to the host and lets go. It removes the copy only once the host has the state. If the host can't be reached or the sync fails, nothing is removed and the workspace stays active here.

The host restores the workspace by itself: at once if a dashboard runs there, otherwise the next time you open wsx. It leaves these to you:

- **Agents don't start** until you open the workspace. Messages for them wait until then.
- **Edits to the host's own copy** are never overwritten. The workspace stays `free to pick up`, and picking it up asks about the [edits](#diverged-work). A copy marked `diverged` is also left for you to pick up.
- **A restore that fails** is tried again the next time you open wsx there. Press `Enter` on the workspace to try sooner.

If another machine picks the workspace up before the host does, it stays on that machine.

### When the host is gone

If a host is gone for good, remove it from `shared_hosts` on the machine where the workspace is active, then turn sync on there. That machine becomes the host.

## Limits

- wsx refuses to sync a workspace with submodules, Git LFS or other git content filters, nested git repositories, files marked `assume-unchanged` or `skip-worktree`, or a detached `HEAD`. Syncing pauses during a merge or rebase, and while there are more than 100 MB of untracked files.
- A synced workspace whose repo isn't registered on this machine shows only in `wsx workspace sync list`.
- The age of the last sync compares two machines' clocks, so it's off by as much as they are.
- If several dashboards run on one machine, the one handing over gives the others 2.5 seconds to stop their agents, and can't check that they did.
- On macOS, wsx can hang as it starts in a terminal that never answers the device attributes query (DA1). Common terminals answer it.

See [`wsx workspace sync`](../cli-reference/workspace.md#wsx-workspace-sync) and [`wsx repo set-sync-include`](../cli-reference/repo.md#wsx-repo-set-sync-include).
