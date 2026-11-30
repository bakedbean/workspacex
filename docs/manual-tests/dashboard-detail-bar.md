# Dashboard workspace detail bar — manual test

Verifies the detail bar appears for workspace selections, collapses
for repo selections (unless the repo header has a layout of its own),
stacks with the project-manager digest pane, and
accepts an inline reply that lands in the selected workspace's PTY.

## Setup

Launch wsx with at least one repo registered and at least one running
claude session in a workspace:

```
wsx
```

## Scenarios

1. **Bar shows on workspace selection.** Move selection (↑/↓) onto a
   workspace row. Expected: the bottom ~22% of the terminal becomes
   the detail bar (header strip with name/branch/lifecycle/diff/procs/
   status; three columns SESSION SUMMARY / RECENT CHAT / PROCESSES;
   reply chip at the bottom). The workspace list above keeps the
   selection visible.

2. **Bar hides on repo selection.** Move selection onto a repo header
   row. Expected: the bar disappears; the list reclaims the freed
   space. The keybind footer stays at the bottom.

3. **Reply input via Tab.** With a workspace selected, press Tab.
   Expected: the cursor appears in the `❯ Reply to agent` input
   field. Type `ping`. Press Enter. Expected: the field clears, focus
   returns to the dashboard list, and (when you attach into the
   workspace via Enter) the `ping` message appears as a user prompt
   in the session.

4. **Esc cancels the draft.** Tab into the input, type a few
   characters, press Esc. Expected: the field clears and focus
   returns to the dashboard list without sending anything.

5. **Arrow nav yields focus.** Tab into the input, type a few
   characters, press ↓. Expected: the draft is discarded, the
   selection moves to the next item, and the bar updates (or hides,
   if the move landed on a repo header).

6. **Digest coexistence.** With a workspace selected, toggle the
   project-manager digest pane (`p`). Expected: the screen stacks
   list → detail bar → digest → footer, with all three regions visible.
   Toggle the digest off. Expected: bar moves back to the bottom (above
   footer); list reclaims the digest area.

7. **Narrow terminal.** Resize the terminal width below 80 columns
   with a workspace selected. Expected: the body collapses to a
   single column (SESSION SUMMARY only). Header strip and reply row
   remain.

8. **Short terminal.** Resize the terminal height below 18 rows with
   a workspace selected. Expected: the bar is suppressed; only the
   list and footer render.

9. **Layout editor.** With a workspace selected, press `b`. Expected:
   a drawer titled `Detail bar layout — global` shows the containers
   side by side. Press `l`, then `a`. Expected: the module menu lists
   all six modules, `RECENT CHAT` marked `[x]` and `SESSION SUMMARY`
   marked `in 1`. Walk to `AGENTS` and press Enter. Expected: AGENTS
   is marked `[x]` and appears in the bar's second column. Press Esc,
   move onto AGENTS, and press `d`. Expected: it leaves the drawer and
   the bar. Press `n`, then `X`. Expected: a fourth column appears in
   the drawer and the bar, then goes away. Press `o`. Expected: a
   `ROW 2` heading with one empty container appears in the drawer, and
   the bar splits its body into two rows with a rule between. Press
   `n`, `a`, walk to `AGENTS`, press Enter, then Esc. Expected: AGENTS
   shows in the bar's second row, right half. Press `[`. Expected: that
   row moves above the default one in both. Drag the separator in the
   AGENTS row. Expected: only that row's columns resize. Press `D`.
   Expected: the row goes away. Press `r`, then `b`. Expected: the
   default layout, and the drawer closes.

10. **Git module.** Select a workspace whose branch has commits ahead
    of the repo's base branch and an uncommitted edit. Press `b`, then
    `a`, walk to `GIT`, and press Enter, then Esc twice. Expected: a
    GIT section shows `↑N vs <base>`, `N mod`, and a row of commit bars
    ending in `+X −Y`. If the branch has an upstream and commits not yet
    pushed to it, `⇡N unpushed` follows the first count. The counts and
    totals match that workspace's tall row in the repo focus view (`f`
    on its repo); bar heights may differ, since the focus view scales
    them across every row. Drag the column narrow. Expected: the parts
    wrap onto more lines, and none is cut off.
    Widen it again. Expected: below the bars, a blank line, then the
    branch's commits newest first, each `<hash>  <subject>`, matching the
    side panel's Commits tab (`4`). With more commits than the container
    is tall, the mouse wheel over it scrolls the list.

11. **Per-repo layout.** Register two repos, A and B, each with a
    running workspace. Select A's workspace and press `b`. Expected: the
    title reads `global` and the second hint line ends in `R repo
    layout`. Press `R`. Expected: the title reads `repo A`, the notice
    says `A has its own layout now`, and the hint ends in `R use global`.
    Press `X` on a container. Expected: A's bar loses that column. Press
    `b` to close, then select B's workspace. Expected: B's bar still
    shows the global layout. Drag a column separator and the bar's top
    edge in B's bar, then select A's workspace. Expected: A's bar keeps
    its own height and widths. Drag A's separator, then go back to B.
    Expected: B's widths are as you left them. Restart wsx. Expected:
    both bars come back as they were.

12. **Back to global.** With A's workspace selected, press `b`, then
    `R`. Expected: the notice asks to press `R` again. Press `j`, then
    `R` once more. Expected: the notice asks again (the `j` cancelled).
    Press `R`. Expected: the title reads `global`, the notice says `A
    uses the global layout again`, and A's bar matches B's, height and
    widths included. Press `s` on A and open `detail_bar_config`.
    Expected: no `rows` or `containers` key is left (and the override
    is gone if that was all it held).

13. **Repo header shows no bar by default.** Select a repo header.
    Expected: no detail bar, as before. Press `b`. Expected: the title
    reads `repo header <name>`, the layout is one empty container, and
    the second hint line has no `R` entry. Press `a`. Expected: the menu
    says no modules fit this bar yet, and lists no built-in modules.
    Press `esc` twice.

14. **Repo header bar with a module.** Copy
    `docs/examples/modules/repo_overview.lua` to
    `~/.config/wsx/modules/`. Select repo A's header, press `b`, `a`,
    then `enter` on REPO. Expected: the bar appears behind the editor,
    its first row reading `A · N workspaces` (plus `· base <branch>`
    when A sets one), and REPO showing A's checkout branch and state and
    A's workspaces. Press `b`. Select one of A's workspaces. Expected:
    the workspace bar shows its own layout, without REPO. Select B's
    header. Expected: no bar (B has no layout of its own). Select A's
    header again. Expected: A's bar is back.

15. **Repo header bar sizes and editor keys.** With A's header bar
    showing, press `b` and `n` to add a second container, then `esc`.
    Drag the bar's top edge and the separator between the two
    containers. Select a workspace in A, then go back to A's header.
    Expected: A's header bar keeps its dragged height and widths, and
    the workspace bar's sizes didn't change. Press `b` and `R`.
    Expected: the notice says a repo header's layout is always its own.
    Press `r`. Expected: the layout is one empty container again and the
    bar disappears. Restart wsx after dragging. Expected: sizes persist.

16. **Repo header bar in the drawer.** Press `s` on A and open
    `repo_bar_config`. Expected: it holds A's layout (`containers` or
    `rows`). Change it to `{"containers": [["repo_overview"]],
    "bottom_rule": false}` and save. Expected: A's header bar shows one
    container and no rule under it. Press `d` on the row. Expected: A's
    header bar is gone, and `b` on A's header opens on one empty
    container. `detail_bar_config` is unchanged throughout.
