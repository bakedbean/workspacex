# Status indicators

Each dashboard row fits a workspace's agent status, PR, processes, and changes on one line, so you can see which workspace needs you without attaching.

## Row columns

Left to right:

| Column       | Shows                                                                 |
| ------------ | --------------------------------------------------------------------- |
| Agent strip  | One colored bar per agent, primary rightmost                          |
| Status       | A colored bar and a status glyph (see below)                          |
| Branch       | `⎇` colored by PR state, the name, tags, and badges                   |
| PR           | `⏺ #241 open` plus a review mark                                      |
| Processes    | `● 2p` for two [tracked processes](process-tracking.md), `·` for none |
| Diff         | `+N −N` lines committed on the branch since its base                  |
| Message      | Status word, then the agent's recap or its latest activity            |
| Age          | Time since the last activity                                          |

The name is bold, and warn-colored for a workspace created in permissive mode unless you picked a name color with `C`. In the message column, `▸` means the agent reported its status with [`wsx status`](../agents/status-and-recap.md) and `└` means wsx inferred it.

## Status glyphs

| Glyph    | Word      | Meaning                                                 |
| -------- | --------- | ------------------------------------------------------- |
| `?`      | asking    | The agent asked a question or waits on a permission prompt |
| `!`      | stalled   | No output for 60 seconds mid-turn                       |
| spinner  | thinking  | The agent is working                                    |
| spinner  | waiting   | The session is running but quiet for over 30 seconds    |
| `✓`      | done      | The agent finished its turn                             |
| `·`      | idle      | No session, or a session you haven't prompted yet       |

The dashboard's top line tallies how many workspaces hold each status, listing only the ones in use: `? 2 question   ⠋ 3 thinking   · 4 idle`. The tally counts every workspace, including ones a filter hides. A [theme](../configuration/themes.md) whose header leaves out `$statuses` shows the tally on its own row below the header instead, with every status listed, zeros dimmed. That row isn't clickable.

### Filtering by status

Click a status in the header tally to show only the workspaces in that status. Clicking `? 2 question` lists just those two rows. While the filter is on, that status is highlighted and the others are dimmed. If the last workspace leaves that status, its item stays in the tally at `0`, so you can still see what's filtering the list and click to clear it. The filter lasts until you clear it or quit wsx.

- Click the same status again, or press `esc`, to clear the filter.
- Click a different status to switch to it. Only one status filters at a time.
- A status filter combines with a [`/` filter](tags-and-hiding.md#searching): both must match. With both on, the first `esc` clears the typed filter and the second clears the status.
- Like a `/` filter, a status filter shows rows that [hide rules](tags-and-hiding.md) would otherwise hide, so the list matches the tally.

In a workspace with several agents, a peer's bar in the agent strip turns into a spinner while that agent prints output. A `+` stands in for peers that don't fit.

## Branch badges

| Badge        | Meaning                                                     |
| ------------ | ----------------------------------------------------------- |
| spinner      | Being created or archived                                   |
| `⚙!`         | Setup script failed; the workspace still works. `?` then `l` shows the log |
| `⚙?`         | Setup was cancelled                                         |
| `✗`          | The worktree was never created. Archive it with `d`         |
| `✉!`         | A message to the agent couldn't be delivered                |
| `◇`          | tmux-shared: green while its session runs, red when it doesn't |
| `⇄`          | [Synced](../integrations/synced-workspaces.md#badges): green when up to date, otherwise the color of its badge |
| columns icon | A saved split layout (nerd fonts only)                      |

Synced workspaces also say where they stand at the end of the row, such as `synced` or `on <machine>`. See [Synced workspaces](../integrations/synced-workspaces.md#badges).

## PR chip

The chip and the `⎇` glyph take the PR state's color: no PR, draft, open, conflicts, merged, or closed. Open PRs also carry a review mark:

| Mark | Meaning                                                 |
| ---- | ------------------------------------------------------- |
| `✓`  | Approved                                                |
| `✗`  | Changes requested; a number counts unresolved threads   |
| `◌`  | Review required                                         |

Any open PR, drafts included, can also show a comment count after the mark: the nerd-font comment icon and a number, or `c3` without nerd fonts. It counts general conversation comments from people. Inline review comments and bots (CI, coverage) aren't counted. Only the PR's latest 100 comments are looked at. Zero shows nothing, and in a very narrow PR column the count is the first thing dropped.

PR data needs [`gh`](https://cli.github.com), installed and authenticated.

## Alerts

When an agent asks a question, waits on a permission prompt, finishes, or stalls, wsx rings the terminal bell. The workspace also moves to the front of the attached view's [workspace strip](../attached-view/updates-and-splits.md) until you attach to it.

- Each state has its own bell pattern, set with the `notification_bell_*` settings.
- `wsx config set notifications off` turns off the bell and the flag.
- Workspaces that were already waiting when wsx started don't ring.
- While wsx runs, the bell doesn't ask the window manager for urgency, so on Hyprland it won't switch your desktop workspace.

See [Settings](../configuration/settings.md) for the allowed values.
