# Keybindings

Every key in the wsx TUI, grouped by where you press it. Capital letters mean `Shift` plus the letter.

## Dashboard

### Moving around

| Key                     | Action                                                 |
| ----------------------- | ------------------------------------------------------ |
| `j` / `k` (or arrows)   | Move the selection                                     |
| `h` / `l`               | Fold / unfold the repo; `l` on a workspace attaches    |
| `z z`                   | Toggle the repo's fold                                 |
| `z a` (or `z r`)        | Unfold every repo                                      |
| `z M` (or `z m`)        | Fold every repo                                        |
| `/`                     | [Filter](tags-and-hiding.md#searching) the rows; `esc` clears |
| `esc`                   | Clear a [status filter](status-indicators.md#filtering-by-status) set by clicking the header tally |
| `O`                     | Sort by recency or by status (saved)                   |
| `G`                     | Group by repo or by attention                          |
| `u`                     | Show or hide repos with no workspaces (saved)          |
| `f`                     | Show only the selected repo, [in detail](repo-focus.md); `f` or `esc` goes back |
| `[` / `]` (focus view)  | Previous / next repo                                   |
| `{` / `}` (focus view)  | Previous / next [section](repo-focus.md#sections)      |
| `h` / `l` (focus view)  | Fold / unfold the selected row's section; `l` on a workspace attaches |
| `z z` / `z M` / `z R` (focus view) | Toggle the section's fold / fold / unfold every section |
| `G` (focus view)        | Sections by PR state, or the list's order (saved)      |
| `PgUp` / `PgDn` (focus view) | Scroll the [focus view](repo-focus.md) a page      |
| `c`                     | Toggle the [side panel](side-panel.md) (prompt, recap, commits, changed files, latest chat and running subagents); `esc` closes it |
| `1`–`7`                 | Side panel: Prompt / Goal / Next / Commits / Files / Chat / Agents |
| `<` / `>`               | Side panel: previous / next tab (saved in the focus view) |
| `→`                     | Side panel: take the keyboard to scroll it, or [browse changed files](side-panel.md#browsing-changed-files) and open their diffs |
| `Tab` / `shift-Tab`     | Focus each [interactive module](custom-modules.md#interactive-modules), then the detail-bar reply, then the digest (`shift-Tab` goes the other way) |
| `q`                     | Quit; stops direct sessions (shared ones keep running)  |

`q` asks first if a workspace is still being created or archived.

### Workspaces

| Key              | Action                                                       |
| ---------------- | ------------------------------------------------------------ |
| `enter` / `i`    | Attach; on a repo header, create a workspace there; on a [synced workspace](../integrations/synced-workspaces.md#pick-a-workspace-up) active elsewhere, pick it up |
| `n`              | Create a workspace in the selected repo                      |
| `N`              | Create one in permissive mode (skips agent permission prompts) |
| `S`              | Create a [tmux-shared](../integrations/shared-workspaces.md) workspace |
| `T`              | Toggle the workspace between shared and direct               |
| `Y`              | Turn [sync](../integrations/synced-workspaces.md) on or off, after a confirmation |
| `d`              | Archive                                                      |
| `e` / `t` / `v` / `g` | Open in [editor, terminal, diff, or lazygit](../integrations/editor-terminal-diff.md) |
| `o`              | Open the workspace's PR in the browser, if it has one        |
| `?`              | Workspace actions card                                       |
| `#`              | Edit [tags](tags-and-hiding.md)                              |
| `C`              | Pick the row's name color                                    |
| `K`              | [Processes](process-tracking.md) under the worktree          |
| `Ctrl-x 1`–`9`   | Send a [pinned command](../attached-view/pinned-commands.md) to the workspace |
| `Ctrl-x a`       | [Agents panel](../agents/multi-agent-workspaces.md)          |

### Repos and panes

| Key                | Action                                                  |
| ------------------ | ------------------------------------------------------- |
| `K` / `J` on a repo | Move the repo up / down (saved)                        |
| `s`                | Repo settings                                           |
| `,`                | [Global settings](../configuration/settings.md#global-settings-drawer) |
| `b`                | [Arrange the detail bar's modules](detail-bar.md#arranging-modules); on a repo header, [its own bar](detail-bar.md#repo-header-bars) |
| `F`                | [Hide rules](tags-and-hiding.md#hiding-workspaces) for the repo |
| `H`                | [Remote hosts](../integrations/shared-workspaces.md)    |
| `p`                | Toggle the [digest](project-manager-digest.md)          |
| `r` (digest open)  | Refresh git and PR data                                 |
| `enter` / `l` on a hidden group | Show its workspaces                        |
| `h` on a hidden group | Collapse it                                          |

### Detail-bar reply

| Key        | Action                                             |
| ---------- | -------------------------------------------------- |
| `Tab` / `shift-Tab` | Focus the digest (when shown) or the list / the previous stop |
| `enter`    | Send to the agent (starts it if needed)            |
| `esc`      | Discard and return to the list                     |

### Interactive detail-bar modules

While a [custom module with actions](custom-modules.md#interactive-modules) has focus:

| Key                   | Action                                         |
| --------------------- | ---------------------------------------------- |
| `j` / `k` (or arrows) | Move between the module's selectable lines     |
| `g` / `G`             | First / last selectable line                   |
| `enter`, or a letter  | Run the module's action on the selected line (the module's title lists them) |
| `Tab` / `shift-Tab`   | Next / previous interactive module, reply input, digest or list |
| `esc`                 | Return to the list                             |

## Switching panels

Panels open in a drawer at the bottom of the screen.

- A panel's key opens it and replaces the open panel. Pressing the open panel's key again closes it. A key with nothing to open (`?` on a repo header) leaves the panel alone.
- While a panel takes text (tag editor, name-color filter, name fields, a `/` filter), keys type. In the process list `K` kills; in the updates panel `s` splits; in the layout editor `H` and `K` move modules.
- `Ctrl-x` chords that open panels work from any panel. Progress cards for remote work ignore panel keys until they finish or you press `esc`.

## Dialogs

| Key        | New workspace                  | Confirm (archive, quit, share) |
| ---------- | ------------------------------ | ------------------------------ |
| `enter`    | Create (blank name generates one) | —                           |
| `y` / `n`  | —                              | Confirm / cancel               |
| `esc`      | Cancel                         | Cancel                         |
| `↑` / `↓`  | Switch between name and tags   | —                              |
| `Tab`      | Cycle the agent                | —                              |
| `Ctrl-s`   | Toggle shared                  | —                              |

### Synced workspace prompts

| Prompt                         | Keys                                                        |
| ------------------------------ | ----------------------------------------------------------- |
| Pick up workspace              | `y` now; `w` when the agent's turn ends, if it's mid-turn; `n` / `esc` cancel |
| No answer                      | `w` keep waiting; `t` take over from the last sync; `esc` cancel |
| Edited here                    | `r` replace the edits, which are saved; `esc` cancel         |
| Stale copy                     | `y` archive it; `n` keep it                                  |
| Pickup or sync in progress     | `esc` cancel while the other machine is being asked, hide after that |

See [Synced workspaces](../integrations/synced-workspaces.md).

## Workspace actions card (`?`)

| Key                 | Action                                     |
| ------------------- | ------------------------------------------ |
| `r`                 | Rename the workspace and its branch        |
| `l`                 | Open the setup log                         |
| `x`                 | Cancel a create in progress                |
| `C` / `#`           | Name color / tags                          |
| `j` / `k`           | Move the selection, card stays open        |
| `e` `t` `v` `g` `o` `Y` `enter` | Act on the workspace and close     |
| `?` / `esc`         | Close                                      |

## Setup log viewer (`?` then `l`)

Shows the [setup script](../configuration/setup-scripts.md)'s output: live while the workspace is being created, the saved log afterwards. Stderr lines are marked `!`. Only the last 2000 lines show.

| Key                     | Action                       |
| ----------------------- | ---------------------------- |
| `j` / `k` (or arrows)   | Scroll one line              |
| `PageUp` / `PageDown`   | Scroll ten lines             |
| `g` / `Home`            | Jump to the start            |
| `G` / `End`             | Jump to the end              |
| `esc` / `enter`         | Close; setup keeps running   |

## Panels opened from the dashboard

| Panel                  | Keys                                                                |
| ---------------------- | ------------------------------------------------------------------- |
| Tag editor (`#`)       | type + `enter` add; arrows + `space` toggle; `esc` close            |
| Hide rules (`F`)       | `j`/`k` move; `space` toggle; `esc` close                           |
| Name color (`C`)       | arrows move; type to filter; `enter` apply; `Delete` clear; `esc` close |
| Repo settings (`s`)    | `j`/`k` move; `enter` edit; `d` clear the repo's value; `esc` close       |
| Global settings (`,`)  | `j`/`k` move; `enter` toggle, cycle, or edit; `d` reset to default; `esc` close |
| Processes (`K`)        | arrows move; `r` run a command; `k` SIGTERM; `K` SIGKILL; `esc` close |
| Remote hosts (`H`)     | `j`/`k` move; `enter` open; `esc` close                             |
| Remote workspace list  | `enter` attach or share; `n`/`N` new; `r` refresh; `esc` close      |

## Digest (`p`, focused)

| Key                    | Action                              |
| ---------------------- | ----------------------------------- |
| `j` / `k` (or arrows)  | Move the selection                  |
| `enter`                | Attach to the workspace             |
| `/`                    | Filter by name                      |
| `r`                    | Refresh git and PR data             |
| `esc`                  | Clear the filter, or return focus   |
| `Tab` / `shift-Tab`    | Return focus to the list / the previous stop |
| `p` / `q`              | Close the digest                    |

## Attached view

Keys go to the agent, except chords after `Ctrl-x`. Pressing `Ctrl-x` alone shows a menu; pick with arrows and `enter`, or press the letter. wsx drops `Ctrl-z` and `Ctrl-d` so a slip can't suspend or exit the agent.

| Key                  | Action                                                  |
| -------------------- | ------------------------------------------------------- |
| `Ctrl-x d`           | Close the pane; detach if it's the last one             |
| `Ctrl-x D`           | Save the split layout, then detach                      |
| `Ctrl-x` arrows      | Move focus between split panes                          |
| `Ctrl-x u`           | [Updates panel](../attached-view/updates-and-splits.md) |
| `Ctrl-x a`           | [Agents panel](../agents/multi-agent-workspaces.md)     |
| `Ctrl-x e` / `t` / `v` / `g` | Editor, terminal, diff, lazygit                 |
| `Ctrl-x k`           | Processes                                               |
| `Ctrl-x <`           | [Prompt tag](../attached-view/prompt-tags.md) picker    |
| `Ctrl-x #`           | [Workspace tags](tags-and-hiding.md) editor             |
| `Ctrl-x R`           | Workspace recap (goal / state / next); `j`/`k` scroll; `esc` closes |
| `Ctrl-x Y`           | Turn [sync](../integrations/synced-workspaces.md#turn-sync-on-or-off) on or off, after a confirmation |
| `Ctrl-x c`           | Toggle the [side panel](side-panel.md#in-the-attached-view) (prompt, recap, commits, changed files and latest chat) |
| `Ctrl-x C`           | Side panel: next tab                                    |
| `Ctrl-x f`           | Side panel: [browse changed files](side-panel.md#browsing-changed-files) and open their diffs |
| `Ctrl-x 1`–`9`       | Send a pinned command                                   |
| `Ctrl-x x`           | Send a literal `Ctrl-x` to the agent                    |
| `Ctrl-x esc`         | Dismiss the menu                                        |
| `Ctrl-x q` `w` `r` `y` `i` `o` `p` `s` `h` `j` | Switch the pane to another agent (multi-agent workspaces) |

A workspace attached from a remote host takes only `Ctrl-x d`, `Ctrl-x <`, `Ctrl-x #`, `Ctrl-x x`, and `Ctrl-x 1`–`9`; `Ctrl-x` alone shows a menu of those.

## Panels opened from the attached view

| Panel                       | Keys                                                                |
| --------------------------- | ------------------------------------------------------------------- |
| Updates (`Ctrl-x u`)        | `j`/`k` move; `enter`/`l` attach, or expand a hidden group; `h` fold a hidden group; `v` side-by-side split; `s` stacked split; `O`/`G` sort and group; `/` filter; `esc` close |
| Agents (`Ctrl-x a`)         | `j`/`k` move; `enter` add the selected kind; `a` add one of each; `x` remove the newest; `esc` close |
| Prompt tag (`Ctrl-x <`)     | arrows move; `1`–`9` pick; type to filter or name a new tag; `enter` write the body; `Ctrl-d` delete the tag; `esc` close |
| Prompt tag body             | `Ctrl-s` insert; `esc` back                                         |
