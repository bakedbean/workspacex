# Detail bar

The detail bar runs along the bottom of the dashboard and shows more about the selected workspace: its recap, recent chat, processes, and changed files. It ends in a reply input, so you can answer an agent without attaching.

A repo header can have a bar of its own too, with its own layout and modules: see [Repo header bars](#repo-header-bars).

## Layout

The bar's body is one or more rows stacked top to bottom. Each row holds 1–4 equal-width columns, called containers, and each container stacks one or more modules. The default layout is a single row of three containers. Each container is drawn as a rounded box with its first module's title in the top border, and each further module in it starts with a titled divider. The box of the focused module turns the theme's code color. Add as many rows as you like; they share the body's height evenly, and each needs three lines (border, a line of content, border). A row whose containers are all empty takes no space in the bar until you put a module in it. The modules are:

| Module            | Shows                                                         |
| ----------------- | ------------------------------------------------------------- |
| `session_summary` | The recap (`goal`, `state`, `next`), tool counts, status, model, context fill, tokens spent (Claude and Codex; for Claude, split into main agent and subagents) |
| `recent_chat`     | The latest messages between you and the agent                 |
| `processes`       | [Tracked processes](process-tracking.md) in the worktree      |
| `recent_files`    | Files the agent edited recently, with line counts             |
| `agents`          | Claude subagents running in the workspace, and what each is doing |
| `git`             | Commits ahead of the base branch, unpushed and uncommitted counts, a bar per recent commit, and the commit list |
| `changed_files`   | The branch's changed files against the base branch, with line counts; `enter` opens a file's diff |

You can also write your own modules in Lua: see [Custom modules](custom-modules.md).

`session_summary` falls back to the session's first prompt when the agent hasn't written a recap. Scroll a container with the mouse wheel.

[`wsx mobile`](../integrations/remote-access.md#wsx-mobile) shows the same modules under a repo's workspace list for the selected workspace. A phone has no room for columns, so every container takes the full width, one under the next in row order, each as tall as its content. Its status comes from the agent's reported status, not the terminal.

`changed_files` isn't in the default layout either. It lists the same files as the [side panel](side-panel.md)'s Files tab. Press `Tab` to focus it, `j` / `k` to move through the files, `enter` to open the cursor's file in the [diff viewer](side-panel.md#the-diff-viewer), and `o` to open it in the editor. In the viewer, `[` / `]` step through the files and move the module's cursor with them.

`agents` isn't in the default layout; add it to a container to show it. It counts the subagents (from Claude's Agent tool) running across the workspace's Claude sessions, the primary's and any peers', and lists each with its task, how long it has run, its type and its latest tool call, named the way Claude Code's footer names it:

```text
2 subagents running
● Find the poller                       1m
  Explore · Grep(fn poll)
● Review the diff                      12s
  general-purpose · Bash(Run the tests)
```

wsx reads this from the files Claude Code keeps beside each session's transcript, so it updates with the dashboard's 2-second poll and needs no setup. A subagent drops off when Claude marks it finished, or when the Claude session it belongs to exits. One whose transcript hasn't changed in 15 minutes shows `quiet 20m · ` (in the warn color) ahead of what it last did: it may be waiting on a slow build or command, or its session may have died without wsx seeing it exit. After 2 hours of silence it's taken for abandoned and dropped. Other agent kinds don't report subagents.

The activity line shows what the subagent last ran or looked up, such as a Bash command's description (or the command itself), a search pattern, a URL or a web search query, just as the dashboard already shows the main agent's current command.

`git` isn't in the default layout either. It shows the branch's git state the way the [repo focus view](repo-focus.md) does, then lists the branch's commits:

```text
↑4 vs main  ⇡2 unpushed
3 mod 1 untr
▂▅▁▃ +184 −22

e70c990a  keep the pack helper private
9267aa1e  wrap the git module in narrow
          columns
f0b7c468  document the git module
2980cd44  add a git detail bar module
```

The first line counts the commits the base branch lacks, then where the branch stands against its upstream: `⇡` unpushed and `⇣` behind, or `not pushed` for a branch with commits but no upstream and no PR. The second counts modified and untracked files, or says `clean`. The last draws a bar per recent commit (up to eight, oldest on the left), as tall as the lines it changed on a log scale. The tallest bar is the branch's largest commit, whereas the focus view scales every row against the largest commit on screen, so heights can differ between the two. A bar is green when the commit added at least as much as it removed and red otherwise. The bars end with the branch's line totals against the base branch. In a narrow column, the parts wrap onto more lines rather than being cut off.

Below the bars, the commits the base branch lacks are listed newest first, each short hash followed by the commit's subject, as in the [side panel](side-panel.md)'s Commits tab. A long subject wraps under itself. In a column too narrow for that, each hash gets a line of its own above its subject. The list stops at 200 commits and then says how many older ones it left out. Scroll the container with the mouse wheel to see a long list.

The counts against the base branch, the bars and the commit list need the repo's `base_branch` set, and they refresh every 10 seconds. The upstream and uncommitted counts refresh every 5 seconds, or every 2 seconds for the selected workspace and any you're attached to.

## Arranging modules

Press `b` on the dashboard to open the layout editor. It shows the bar's rows one under another, each headed `ROW n`, and each row's containers side by side with the modules each one stacks. Every change is saved as you make it, so the bar updates as you go.

| Key                | Action                                                         |
| ------------------ | -------------------------------------------------------------- |
| `←` `→` `↑` `↓` / `h` `l` `k` `j` | Move between containers and modules; `↑` / `↓` past a container's end step into the row above / below |
| `a` / `enter`      | Open the module menu for the focused container                 |
| `d` / `x`          | Remove the highlighted module                                  |
| `H` / `L`          | Move the module into the container to the left / right         |
| `K` / `J`          | Move the module up / down within its container, or past its end into the row above / below |
| `<` / `>`          | Swap the focused container with the one to its left / right    |
| `n`                | Add an empty container to the right (up to 4 per row)          |
| `X`                | Delete the focused container and its modules (each row keeps one) |
| `o` / `O`          | Add a row with one empty container below / above the focused row |
| `D`                | Delete the focused row and its modules (one row always stays)  |
| `[` / `]`          | Move the focused row up / down                                 |
| `r`                | Reset to the default layout (for a repo header's bar, to empty) |
| `R`                | Give the selected repo its own layout, or (twice) go back to the global one (not for a repo header's bar) |
| `esc` / `b`        | Close                                                          |

The module menu lists every module that fits the bar you're editing, with a description: the built-in modules are for workspaces only, and a [custom module](custom-modules.md) says which bars it fits with `scope`. `[x]` marks the modules already in the focused container, and `in 2` marks a module that sits in another container (`in 1.2`, row 1 container 2, once there's more than one row). Press `enter` to add the highlighted module to the focused container. If it sits in another container, it moves, since a module shows once. If it's already in the focused container, `enter` takes it out. `d` removes it from wherever it sits. The menu stays open so you can add several modules; `esc` goes back to the containers.

With a repo header selected, the editor changes that repo header's bar (the title reads `repo header <name>`); see [Repo header bars](#repo-header-bars). With a workspace selected, the editor changes its repo's own layout when it has one (the title then reads `repo <name>`). Otherwise it changes the global layout, which every repo without its own layout shows. See [Per-repo layouts](#per-repo-layouts) for `R`. The editor rewrites only the layout (a single row under `containers`, several under `rows`), so the other fields stay as you wrote them. If the stored JSON doesn't parse, the editor shows an error instead of saving; fix the JSON with `wsx config edit detail_bar_config` or the repo's `s` drawer.

Adding, deleting, or swapping containers and rows keeps the widths you dragged for the others, in the layout you're editing. `r` also forgets that layout's dragged widths, so the default layout starts evenly split.

## Per-repo layouts

To give a repo's workspaces modules of their own, select one of the repo's workspaces, press `b`, then `R`. The repo gets its own layout, starting as a copy of the global one, and the title changes to `repo <name>`. From then on the editor's changes reach that repo alone, and changes to the global layout no longer reach it.

A repo with its own layout also keeps its own dragged sizes: the bar height you drag (the top edge) and the column widths (the lines between containers) are saved on the repo. `R` starts the repo with the global sizes. Repos without their own layout share the global `detail_bar_height` and `detail_bar_widths` settings, so a drag in one reaches them all.

To go back, press `R` in the repo's editor, then `R` again to confirm (any other key cancels). The repo drops its layout and its dragged sizes and shows the global layout again. Other fields of its override, such as `visible`, stay.

A repo that had a layout in its override before this version starts with automatic sizes (it used the global ones before); drag its bar once to set them. Versions of wsx before per-repo sizes ignore them: they show and drag the global sizes for every repo, and pick the repo's own sizes back up after you upgrade again.

Before repo header bars, `b` on a repo header edited the workspace layout. It now edits the repo header's own bar; select a workspace to edit the workspace layout.

## Repo header bars

A repo header has its own bar, separate from the workspace bar: its own layout, its own modules and its own dragged sizes. There is no global repo header layout; every repo starts with an empty one, and a repo header shows no bar until its layout holds a module.

To set one up, select the repo header and press `b`. The editor opens on one empty container (the title reads `repo header <name>`). Every editor key works as it does for the workspace bar, except that `R` does nothing (a repo header's layout is always its own) and `r` empties the layout again, which hides the bar. The module menu lists only modules that fit a repo header. None of the built-in modules do, so the menu stays empty until you add a [custom module](custom-modules.md) with `scope = "repo"` (or `"both"`). [`docs/examples/modules/repo_overview.lua`](https://github.com/bakedbean/workspacex/tree/main/docs/examples/modules) is one to start from: the main checkout's branch and state, and the repo's workspaces.

Once a container holds a module, the bar shows whenever the repo header is selected. Its first row names the repo, counts its workspaces, and shows its base branch; below it are the rows of modules. It has no reply input and no pinned commands, since there's no agent to talk to. A module whose scope doesn't fit the bar (a built-in placed there by hand, say) shows `only for workspaces` instead of its content.

Drag the bar's top edge and the lines between its containers as you would the workspace bar's. The sizes are saved on the repo (`repo_bar_height` and `repo_bar_widths`) and never affect the workspace bar. `Tab` focuses the bar's [interactive modules](custom-modules.md#interactive-modules) in turn and then moves on to the PM pane (or back to the list when the PM pane is hidden), as there's no reply input to move to. With no interactive module in the bar, `Tab` goes to the PM pane as before. In the [repo focus view](repo-focus.md), the focused repo's bar shows whenever the selection isn't a workspace, such as a section header.

The bar is stored in the repo's `repo_bar_config`, a JSON value shaped like `detail_bar_config` (see [Configuring](#configuring)). To edit it by hand, press `s` on the dashboard, select `repo_bar_config` and press `enter`. Fields you leave out take the workspace bar's defaults, except the layout, which is empty. `d` on the row clears it, which hides the bar and forgets its dragged sizes, and so does saving a value without `containers` or `rows`.

Versions of wsx before repo header bars ignore `repo_bar_config` and its sizes.

## Replying

The reply input, and the pinned commands above it when the theme gives them a row of their own, sit in a box of their own at the bottom of the bar. Its border turns the theme's code color while you type. The `bottom_rule` setting of earlier versions is retired: a config that sets it still loads, and it has no effect.

Press `Tab` to focus the reply input (after any [interactive modules](custom-modules.md#interactive-modules)), type, and press `enter` to send it to the agent. wsx starts the agent first if it isn't running. `esc` discards the draft.

## Configuring

The `detail_bar_config` setting holds a JSON value. Every field is optional, and missing fields take the defaults:

```json
{
  "visible": true,
  "height": { "percent": 30, "min_rows": 8, "max_rows": 18 },
  "containers": [["session_summary"], ["recent_chat"], ["processes", "recent_files"]]
}
```

| Field             | Default  | Effect                                                      |
| ----------------- | -------- | ----------------------------------------------------------- |
| `visible`         | `true`   | `false` hides the bar and its reply input                   |
| `height.percent`  | `30`     | Height as a percent of the terminal, 5–80                   |
| `height.min_rows` | `8`      | Minimum height in rows, 4–40                                |
| `height.max_rows` | `18`     | Maximum height in rows, 4–60                                |
| `containers`      | as above | One row of up to 4 columns of module IDs; `[]` leaves a column empty |
| `rows`            | unset    | Several rows, top to bottom, each a `containers` list; replaces `containers` when set |

A one-row layout is stored under `containers`, the key versions of wsx before rows read, so it works the same if you go back to one. A layout of several rows is stored under `rows`, which older versions ignore: they show their default layout instead (or, for a repo override, the global layout). Delete rows down to one in the editor before downgrading to keep your layout. If an older version then edits `containers` while `rows` is still set, the newer version keeps showing `rows`; remove the `rows` key with `wsx config edit detail_bar_config` to pick up the older edit.

To resize the bar by hand, drag its top edge (the header row or the box tops under it) up or down. wsx remembers the dragged height across restarts in the `detail_bar_height` setting (on the repo instead, for a repo with [its own layout](#per-repo-layouts)), which takes the place of `height` while it's set; unset it to go back to `height`. The bar never gets shorter than `min_rows`, and it always leaves the workspace list at least 10 rows. On a screen too short for both (counting the PM pane when it shows), the bar can't be dragged and takes its automatic size, `detail_bar_height` or not. A click on the edge without dragging changes nothing.

To resize the containers, drag the gap between two boxes left or right. Only the two containers beside that line change, in that row alone, and each keeps at least 12 columns, on any screen wide enough for every container to have 12. wsx remembers the widths across restarts in the `detail_bar_widths` setting (on the repo instead, for a repo with its own layout), as proportions, so they keep the same split when the terminal is resized. Widths saved for a different number of containers are ignored, and that row's containers share the width evenly. Below 80 columns each row shows only its first non-empty container, so there's nothing to drag.

With several rows, the bar's automatic height grows to give each row at least one line, up to `max_rows` and as long as that leaves the workspace list 10 rows. Rows that still don't fit drop off the bottom; drag the bar taller to show them. Interactive modules in a dropped row (or a container hidden on a narrow terminal) get no `Tab` stop until they show again. A click on the line without dragging changes nothing.

When every container is empty (`[[], [], []]`), the bar shrinks to its header and reply input. An unknown module ID shows a `[unknown: <id>]` placeholder.

Set or edit the global value:

```bash
wsx config edit detail_bar_config          # open in $EDITOR
wsx config set detail_bar_config ""        # back to the defaults
```

Examples:

```bash
# Taller bar on a big monitor
wsx config set detail_bar_config '{"height": {"percent": 45, "max_rows": 24}}'

# One full-width chat column
wsx config set detail_bar_config '{"containers": [["recent_chat"]]}'

# Running subagents above processes and files
wsx config set detail_bar_config '{"containers": [["session_summary"], ["recent_chat"], ["agents", "processes", "recent_files"]]}'

# Summary and chat on top, git and processes in a second row
wsx config set detail_bar_config '{"rows": [[["session_summary"], ["recent_chat"]], [["git"], ["processes", "recent_files"]]]}'

# Hide the bar
wsx config set detail_bar_config '{"visible": false}'
```

`wsx config set` rejects malformed JSON and keeps the old value. Out-of-range heights are clamped.

## Per-repo override

To change the bar for one repo, press `s` on the dashboard, select `detail_bar_config`, and press `enter`. `$EDITOR` opens on the repo's override. Write only the fields you want to change, for example `{ "visible": false }`. Press `d` on the row to clear the override.

A repo header's own bar is set in the drawer's `repo_bar_config` row instead: see [Repo header bars](#repo-header-bars).

`visible` and `height` override field by field. `rows` (or `containers`) replaces the global layout; it's what `R` in the editor writes, and a repo whose override sets it has [its own layout](#per-repo-layouts) and dragged sizes. Setting it by hand starts the repo with automatic sizes. Removing it, or clearing the override with `d`, returns the repo to the global layout and sizes and forgets the sizes dragged for its own layout.
