# Interactive Lua detail bar modules: selectable lines and actions

## Goal

Let a user module offer a list the user can move through and act on from
the keyboard. The case that prompted it: a module lists support tickets
from a helpdesk API, and pressing Enter on a ticket starts a new workspace
tagged `support`, with the ticket handed to the agent as its first prompt.

This builds on the Lua modules in
`2026-11-28-lua-detail-modules-design.md`. Everything there still holds;
this adds three things: selectable lines, an `actions` table, and
`wsx.create_workspace`.

## Module file

```lua
return {
  title = "SUPPORT",
  render = function(ctx, width)
    local lines = {}
    for _, t in ipairs(tickets) do
      -- A line with an `id` can be selected.
      lines[#lines + 1] = { id = t.id, { "#" .. t.num, "code" }, " ", t.title }
    end
    return lines
  end,

  -- Keys that work while the module has focus.
  actions = {
    enter = {
      label = "start workspace",
      run = function(ctx, id)
        local t = ticket_by_id[id]
        wsx.create_workspace({
          name = "cs-" .. t.num,
          tags = { "support" },
          prompt = "Investigate support ticket #" .. t.num .. ": " .. t.title,
        })
      end,
    },
    o = { label = "open", run = function(ctx, id) wsx.exec({ "xdg-open", url(id) }) end },
  },
}
```

### Selectable lines

A line given as a table may carry an `id` field, a string or a number
(numbers are turned into strings). Ids are never drawn, so they're kept
exactly as given rather than cleaned like text, and capped at 1,024
bytes. Lines with an id are selectable; other
lines (headings, blank lines, notes) are skipped when moving the cursor.
Ids should be stable across renders: the cursor follows the id, not the
line number, so a refresh that reorders or inserts lines keeps the same
item selected. When the selected id disappears, the cursor moves to the
first selectable line.

### The `actions` table

Keys of the table name the key that triggers the action: `enter`, or a
single character. Each value is either a function or a table
`{ label = ..., run = function }`. The label (default: the key) is shown
next to the module's title while it has focus. A module with at least one
action is *interactive*.

`j`, `k`, `g` and `G` are reserved for navigation and focus;
an action bound to one of them, or to a key name that isn't `enter` or a
single character, makes the file fail to load with a message naming the
key, so a typo shows up at once.

`run(ctx, id)` gets the `ctx` table of the workspace that was selected
when the module last rendered (at most `interval` seconds old) and the
selected line's id. It runs on the module's thread, like `render`, with
the same 2-second Lua budget (time waiting on `wsx.exec` doesn't count)
and may call `wsx.exec` and `wsx.read_file`. Its return value is ignored.
A Lua error, or running too long, shows the error in the footer for a
few seconds and in the log. After an action finishes, the module renders
again, so an action that changes something outside shows it at once.

## `wsx.create_workspace(opts)`

Only available inside an action. Asks the running dashboard to create a
workspace, the same way the new-workspace form does:

| Field    | Meaning                                                                   |
| -------- | ------------------------------------------------------------------------- |
| `name`   | Slug. Optional: a generated name when left out                             |
| `tags`   | List of tags, normalised like `wsx workspace tag add`                      |
| `prompt` | Optional first message for the new workspace's primary agent               |
| `repo`   | Repo name. Defaults to the repo of the workspace the module rendered for |

The call returns at once; the create runs in the background once the
action finishes. On success the new workspace is selected (as with `n`),
and when there is a `prompt`, it is queued for the primary agent, which
the dashboard then starts and delivers it to, as for
`wsx workspace create --prompt`. The new workspace is not attached. A
name that's taken or that git can't use as a branch, an unknown repo or a
bad tag is shown in the footer instead. Yolo, shared mode and agent kind
are the defaults the new-workspace form uses.

## Focus and keys

Focus moves with Tab: workspace list → each interactive module in the
detail bar (left to right, top to bottom) → reply input → project
manager (when shown) → workspace list. Modules that aren't placed in a
container, or that have no actions, are skipped.

While a module has focus:

- its selected line is highlighted, and the container scrolls to keep it
  in view,
- its title row shows the action keys and labels,
- `j`/`k`/↓/↑ move between selectable lines, `g`/`G` jump to the first
  and last,
- an action key runs that action on the selected line (nothing happens
  when there is no selectable line),
- Esc returns focus to the workspace list, and Tab moves on,
- other keys are ignored, so a stray key can't start a dashboard
  command.

Focus returns to the workspace list when the detail bar is hidden, the
selection is no longer a workspace, or the module is removed from the
layout or stops being interactive.

A module placed in more than one container is one Tab stop.

## How it runs

The UI thread never runs Lua. The worker's cache entry for each
workspace keeps the snapshot it rendered from and the list of selectable
`(line, id)` pairs. A key press reads the ids from the cache to move the
cursor, and an action press queues `(workspace, action, id)` for the
module's thread, which runs queued actions before any pending render.
The UI reads a module's body and its ids in one cache read, so the
highlight is always on a row of the body drawn. `invoke` refuses an id
that isn't in the cache entry whose snapshot it takes, since a render
may have replaced the entry after the key handler read the ids. When a
module is reloaded or removed, actions still queued are reported as
dropped; one already running finishes.

Creates are refused up front for a name already being created by an
earlier module request, and every failed create is reported in the
footer (the dashboard's create reconcile only reports a create that left
no row, judged by name).

`wsx.create_workspace` records requests in the Lua host while the action
runs; when the action succeeds, they are sent on a channel the
dashboard's housekeeping tick drains (8 times a second), and the tick
starts the create. A failed action discards its requests, so a module
that errors halfway doesn't create half its workspaces.

## Not in scope

- Text input from a module (search boxes, forms).
- Mouse selection of module lines.
- Actions on built-in modules.
- Faster refresh for focused modules (games and animation).
