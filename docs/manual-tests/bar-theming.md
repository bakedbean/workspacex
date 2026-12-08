# Manual test — Starship-style bar theming

Spec: `docs/superpowers/specs/2026-09-13-bar-theming-design.md`

Run everything against a scratch config and state directory so your real
configuration is untouched. Run this in a dedicated shell, and use the same
exported paths in the second terminal where you edit the file:

```bash
scratch=$(mktemp -d /tmp/wsx-theme-test.XXXXXX)
export XDG_CONFIG_HOME="$scratch/config"
export XDG_STATE_HOME="$scratch/state"
printf 'XDG_CONFIG_HOME=%s\nXDG_STATE_HOME=%s\n' "$XDG_CONFIG_HOME" "$XDG_STATE_HOME"
```

Register a scratch repo and create a workspace in this isolated state.
For the populated-segment checks, prepare a workspace with a PR, a dirty
diff, a running process, pinned commands, model/token data, and at least two
agents. Have another workspace needing attention. Use harmless pinned
commands. A missing data source legitimately hides its segment; do not
mistake that for overflow or a failed cross-bar move.

When editing an initialized file, replace keys in its existing tables;
do not append duplicate TOML tables. Unless a step says otherwise, keep
unmentioned defaults.

## 0. The switch

`bar_theme` defaults to off. With a valid `theme.toml` in place and the app
running, `wsx config set bar_theme on` changes the bars within a second;
`wsx config set bar_theme off` snaps them back to the stock look and clears
any error notice. `wsx theme check` prints a `note:` line while the setting
is off. Enable it before the steps below.

## 1. Stock look with no file

Start `wsx` without a theme file. Expected: the dashboard footer and, after
attaching, the top and bottom bars preserve the stock content and styling.
Compare at roomy widths first. At narrow widths, the new layout must reserve
one blank column between nonempty left and right sides; a partially clipped
pinned chip remains clickable on its visible portion.

## 2. Init and check

In the second terminal, with the same scratch paths:

```bash
wsx theme path     # prints $XDG_CONFIG_HOME/wsx/theme.toml
wsx theme init     # writes it; a second run refuses to overwrite
wsx theme check    # succeeds for the generated file
```

Confirm the second init leaves the file unchanged. Leave wsx running:
loading the initialized default must preserve its appearance. Also try
`wsx theme check /path/to/a/scratch/candidate.toml` with an existing candidate
to verify validation can target a file other than the installed theme.

## 3. Powerline top bar, live

With wsx attached to a workspace, edit these tables in the file:

```toml
[attached_top]
format = "[](fg:#3a3a3a)[ $workspace ](bg:#3a3a3a)[](fg:#3a3a3a)( $attention)"

[workspace]
format = "[($repo/)$name]($style)"
style = "fg:#d75f00 bold"
```

Expected on the next roughly one-second reload check: the top bar shows the
workspace name in orange on a grey block with rounded caps; attention items
follow only when present. The terminal font must contain the actual powerline
cap glyphs `` and `` used above. Check a workspace without a repo name: no
orphan slash should appear.

Change the workspace style to `bold`. Its state/default foreground should
return while the enclosing grey background stays. The custom format applies
the resolved segment style at `($style)`; an enclosing bar foreground does
not override an explicit foreground inside a segment.

## 4. Overflow order and minimum blank gap

Restore the default segment styles and the attached bottom formats:

```toml
[attached_bottom]
format       = "$keys  ($pins  )"
right_format = "( ($agents   )($model_tokens )($procs )($diff )$pr)"
fill         = "─"
fill_style   = "fg:dim"
```

With all right-side segments populated, resize the terminal narrower step
by step. Expected drop order: model + tokens first, then agent pills, then
the process count, then the diff, with the PR chip surviving longest. At
every width where both sides remain, at least one separating column is
**blank**, not a fill glyph. The left side is clipped rather than dropped.
Expand the terminal again; the removed right-side segments should return.

For a clearer gap check without default padding, temporarily use:

```toml
[attached_bottom]
format       = "L"
right_format = "$version"
fill         = "─"
fill_style   = "fg:dim"
```

Expected: `L` is at the left edge, the version is at the right edge, and the
gap contains fill plus at least one blank column. Near the fit boundary,
the version must be removed rather than touch `L`. Repeat with `fill = " "`.
Restore the defaults before continuing.

## 4b. The dashboard header

On the dashboard (not attached), restyle the wordmark:

```toml
[brand]
format = "[ $name $mark ](bg:brand fg:black bold)[ · $view](fg:dim)"
```

Expected on the next reload: the top line opens with `workspace x` in black
on the brand blue, then a dim ` · dashboard` tail, then the status tally:
one `glyph count label` item per status in use, the glyph and count in the
status's colour. Start or finish an agent's turn and confirm the tally
updates, and that a status nobody holds takes no room. No status strip row
sits below the header.

Then narrow the terminal step by step with no filter active. Expected: the
repo/workspace counts drop first (priority 50); the wordmark and statuses
never drop, so very narrow clips the least urgent statuses at the right
edge. Press `/` and type a long needle: the echo appears before the
statuses, capped at 24 characters with a trailing `…`, and it costs the
counts before it costs itself. Widen again; everything returns.

Now bring the tabs back and leave out the tally:

```toml
[dashboard_header]
format = "$brand      $group(   $sort)(  $filter)"
```

Expected: the `group:` and `sort:` tabs return, the active tab in each pair
keeps the selection highlight (press `G` and `o` and confirm it follows the
mode), and the status tally moves to its own row below the header. The
`sort:` tabs drop before the counts when narrow (priority 30).

Restore `[brand]` and `[dashboard_header]` before continuing.

## 5. Broken edit

Change `$workspace` in `[attached_top].format` to `$nope` and save.
Expected: the bars keep their previous look. Detach promptly to see the
dashboard footer's first theme error in red; it expires after about five
seconds. The diagnostic should identify `[attached_top].format` and the
unknown `$nope` variable; do not depend on exact punctuation.

Run `wsx theme check`: expected exit status 1 and the same underlying error.
Introduce a second independent validation error, such as an unknown color,
and check that CLI output and the log include both, and that the footer
notice appends `(+1 more)` to the first error. Fix the file: the bars
update and the notice clears. Also try an invalid file at startup: wsx must
use the bundled default instead of failing to start.

## 6. Clicks follow segments within and between bars

First move `$pr` from `[attached_bottom].right_format` to the start of
`[attached_bottom].format`, keeping `$keys` after it. Expected: clicking the
PR chip on the left still opens the PR, and clicking the `^x menu` hint still
opens the leader menu.

Then move `$pr` to `[attached_top].right_format`, removing its old occurrence.
Expected: the same PR action works in the top bar, and its former bottom-bar
position no longer triggers a PR action. Move it back and check again.

Exercise each remaining clickable segment in **both** attached bars, one at
a time to avoid overflow hiding it. Move the segment rather than duplicating
it, and test both left and right placement:

| Segment | Expected action at its new position |
|---|---|
| `keys` | Each hint performs its displayed action; the leader-menu hint opens the menu. |
| `usage` | Opens the usage graph. |
| `attention` | Each item activates its corresponding attention target. |
| `pins` | Each chip runs its corresponding harmless pinned command. |
| `agents` | Each pill selects the corresponding agent. |
| `procs` | Opens the process view. |

Also place `agent_bar`, `workspace`, `version`, `model_tokens`, and `diff`
in each attached bar to check non-clickable content availability. Check that
conditional decorations disappear when a segment has no data. On the
dashboard, `keys`, `version`, and `usage` remain available and interactive
where applicable; referencing attached-only segments there renders empty.
The dashboard header's six segments (`brand`, `group`, `sort`, `statuses`,
`filter`, `counts`) are display only — clicking them does nothing — and
render empty in every other bar.

Use a workspace name containing a double-width character and repeat a click
on a segment following it. Resize until a clickable chip is partly clipped:
only its visible cells should respond, with no stale hit target beyond the
bar's visible content.

## 7. Palette and state-style isolation

Define a palette entry named `selected_bg` and use it in a bar style.
Expected: the bar uses that palette entry, but dashboard selection and other
base-theme UI are unchanged. Change a PR segment style to a background-only
style and keep its default format: its lifecycle foreground and separate
review-verdict mark must remain state-colored. Change it to `fg:#d75f00`:
the lifecycle foreground becomes orange, while the review mark retains
`$mark_style`. Confirm `dimmed` is accepted as a modifier and `fg:dim` as a
color token.

Restyle `[pins]` (e.g. `style = "bg:second"`, or change its `format`).
Expected: the attached bottom bar's pin chips pick up the change, and so do
the dashboard's own DETAIL pane's pinned-command chips — the pane shown when
a workspace row is selected, separate from the attached view — since that
row is built from `[pins]` too, through the `[dashboard_detail]` bar.

Restyle `[pr]` or `[procs]` the same way. Expected: the DETAIL pane's header
row (name, branch, PR chip, diff, procs, status) picks up the change, since
it is the `[dashboard_detail_header]` bar. Clicking its PR chip still opens
the PR.

Select a workspace row and look at the DETAIL pane's reply row, with pinned
commands configured. Expected: it reads as a shell prompt, the pinned chips
then `❯ Reply to agent` with the `❯` and the placeholder dim; there is no
separate chip row, clicking a chip still fires its command, and a dim rule
under the row separates it from the footer. Press `Tab`. Expected: the `❯` takes the agent's colour,
the cursor sits on the placeholder's first cell, and `↵ send  Esc cancel`
pills appear flush right. Type past the row's width. Expected: the draft
scrolls so its end stays visible and the cursor follows it. With an example
theme (`docs/examples/theme-orange.toml`), expected: the chips sit on the same
block as the attached bottom bar's pins, capped, before the `❯`.

Set `[dashboard_detail_reply] format = "$prompt "`. Expected: the separate
chip row comes back above the reply row. Restore it, then narrow the terminal
until the row is tight. Expected: the send/cancel hint drops first and the
draft keeps at least 12 cells.

Type an emoji sequence such as 👩‍💻 or an accented letter such as é
(decomposed). Expected: the cursor sits directly after it, not a cell or two
further right.

Expected: the reply row sits in a rounded box at the bottom of the bar, with
no rule under it; the box's border turns the code color while the reply is
focused. Run `wsx config set detail_bar_config '{"bottom_rule": false}'`
(retired). Expected: nothing changes. Set
`{"height": {"min_rows": 5, "max_rows": 5}}`. Expected: the pane draws at its
minimum (header, one boxed row, reply box) rather than going blank.

Exit the scratch wsx session when finished. Close the dedicated shells to
restore your normal environment; remove only the scratch directory you
created once it is no longer needed.
