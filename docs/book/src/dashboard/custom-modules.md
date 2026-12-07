# Custom detail bar modules

You can add your own modules to the [detail bar](detail-bar.md) by writing them in [Lua](https://www.lua.org/manual/5.4/). Each `.lua` file in `~/.config/wsx/modules/` (or `$XDG_CONFIG_HOME/wsx/modules/`) is one module. wsx loads them when it starts and checks the directory once a second, so a new, edited or deleted file takes effect without a restart. Custom modules appear in the layout editor's module menu (`b`, then `a`) next to the built-in ones.

## A first module

Save this as `~/.config/wsx/modules/branch_age.lua`:

```lua
return {
  title = "BRANCH AGE",
  description = "When the branch's first commit was made",
  interval = 60,

  render = function(ctx, width)
    local first = ctx.commits[#ctx.commits]
    if not first then
      return { { { "no commits yet", "dim" } } }
    end
    local r = wsx.exec({ "git", "log", "-1", "--format=%cr", first.hash })
    return {
      { "started ", { r.stdout:gsub("\n", ""), "ok bold" } },
      { { first.subject, "dim" } },
    }
  end,
}
```

Then press `b`, then `a`, pick **BRANCH AGE**, and press `Enter`.

The module's id is its file name without `.lua`, lowercased, with characters other than letters, digits and `_` turned into `_`. So `ci-status.lua` has the id `ci_status`. That's the name the `rows` setting uses. A file whose id matches a built-in module, such as `git.lua`, is skipped. So is a file whose id matches another custom file's: if `ci-status.lua` and `ci_status.lua` both exist, the one that sorts first by name (`ci-status.lua`) wins. The skipped file is picked up as soon as the id frees up. Skipped files are noted in the wsx log.

More examples are in [`docs/examples/modules`](https://github.com/bakedbean/workspacex/tree/main/docs/examples/modules): TODO counts per file, GitHub Actions runs for the branch, open pull requests nobody has reviewed yet, and support conversations you can start workspaces from.

## The module table

The file returns a table:

| Field         | Meaning                                                                       |
| ------------- | ----------------------------------------------------------------------------- |
| `render`      | Required. `function(ctx, width)` returning the module's lines                 |
| `title`       | The heading drawn above the module. Defaults to the id in upper case          |
| `description` | One line for the layout editor's module menu                                  |
| `interval`    | Seconds between refreshes when the dashboard's data hasn't changed. Default 5, minimum 1, maximum 86400 (a day) |
| `actions`     | Keys that act on the selected line. See [Interactive modules](#interactive-modules) |
| `scope`       | Which bars the module can go in: `"workspace"` (the default), `"repo"` for a [repo header's bar](detail-bar.md#repo-header-bars), or `"both"`. The layout editor only offers the module for those bars |

Code at the top level of the file runs once, when the file is loaded, so it can hold state that persists between renders, such as a counter or a cache. It must finish within half a second, and it can't call `wsx.exec`.

## What `render` returns

A list of lines. Each line is a string, or a list of spans. Each span is a string, `{ text, style }`, or `{ text = ..., style = ... }`:

```lua
return {
  "a plain line",
  { { "✓", "ok" }, " tests pass" },
  { { text = "3 warnings", style = "warn bold" } },
}
```

A line that's a two-item list with a style word as its second item, like `{ "solo", "warn" }`, is read as one styled span. Nest it (`{ { "solo", "warn" } }`) if you meant two plain spans.

A style is a list of words separated by spaces. Colours come from your theme, so modules match it and change with it: `ok`, `warn`, `err`, `dim`, `path`, `code`, `header`, `attention`, `merged`, `question`, `stalled`, `waiting`, `thinking`, `complete` and `idle`. For a colour your theme doesn't have, write `#rrggbb` (six hex digits, such as `#39d353`). Hex colours stay the same when you switch themes. The modifiers are `bold`, `italic` and `underline`. When a style has more than one colour, the last one wins. Unknown words are ignored, including malformed hex like `#fff`.

Lines aren't wrapped for you: use `width`, the column's width in characters, to fit them. Escape sequences and control characters are removed. Output is capped at 500 lines, 100 spans per line, 2,000 characters per span and 100,000 characters in all; past a cap, the rest is dropped and the module ends with `… output truncated`.

A line given as a table can carry an `id`, a string or number, which makes it selectable in an [interactive module](#interactive-modules): `{ id = ticket.id, { "#12", "code" }, " Login fails" }`.

## Interactive modules

A module with an `actions` table can take the keyboard. Press `Tab` on the dashboard to focus it (`Tab` visits each interactive module in the bar, then the reply input; a repo header's bar has no reply input, so there `Tab` moves on to the PM pane, or back to the list). While it has focus, its selected line is highlighted, its title lists its keys, `j`/`k` move between lines that have an `id`, and `esc` returns to the workspace list. Other keys do nothing, so a stray letter can't start a dashboard command.

```lua
actions = {
  enter = {
    label = "start workspace",
    run = function(ctx, id)
      wsx.create_workspace({
        name = "cs-" .. id,
        tags = { "support" },
        prompt = "Investigate support ticket " .. id,
      })
    end,
  },
  o = function(ctx, id) wsx.exec({ "xdg-open", "https://example.com/tickets/" .. id }) end,
}
```

Each key is `enter` or a single character other than `j`, `k`, `g` and `G`, which move the cursor. The value is a function, or a table with `run` and a `label` to show next to the title (the key itself by default). `run(ctx, id)` gets the selected line's `id` and the `ctx` the module last rendered with in that bar (the workspace's, or in a repo header's bar the repo's). It runs on the module's thread with the same limits as `render`, and can use `wsx.exec`, `wsx.read_file`, `wsx.create_workspace` and `wsx.open_workspace`. When it fails, the error shows in the footer for a few seconds. When it finishes, the module renders again.

The cursor follows the `id`, not the line number, so keep ids unique and stable across renders: a refresh that reorders the list keeps the same item selected. If the selected id disappears, the cursor goes back to the first selectable line, and a key pressed in that moment does nothing and says the list changed. The action gets the id exactly as `render` returned it (a number arrives as a string). An id may be at most 1,024 bytes.

When you edit or delete a module file, actions still waiting to run are dropped, and the footer says so. One already running finishes.

### `wsx.create_workspace`

Inside an action, `wsx.create_workspace(opts)` creates a workspace the way `n` does:

| Field    | Meaning                                                                    |
| -------- | -------------------------------------------------------------------------- |
| `name`   | The workspace's name. A generated one when left out                         |
| `tags`   | A list of [tags](tags-and-hiding.md)                                      |
| `prompt` | The first message for the new workspace's agent                             |
| `repo`   | A repo name. Defaults to the repo the module rendered for              |

The workspace is created after the action finishes, and is then selected. When there's a `prompt`, wsx starts the workspace's agent and sends it the prompt, as `wsx workspace create --prompt` does. The prompt can arrive while the repo's setup script is still running, so a slow setup doesn't hold the agent up. A name that's taken, already being created, or that git can't use, an unknown repo, a bad tag, or a create that fails shows an error in the footer instead. If the action fails after calling `wsx.create_workspace`, nothing is created. An action can create at most 10 workspaces.

### `wsx.open_workspace`

Inside an action, `wsx.open_workspace({ name = ..., repo = ... })` opens a workspace, as `Enter` on its row does: it attaches to the workspace's agent, starting it if it isn't running, and selects the row when the dashboard lists it. `repo` defaults to the repo the module rendered for. It happens after the action finishes, and not at all if the action fails. A workspace that doesn't exist (by then) shows an error in the footer. An action can open one workspace. To open a workspace if there is one and create it otherwise, look it up in [`ctx.workspaces`](#the-ctx-table) first.

## The `ctx` table

`render` gets a snapshot of what the bar shows. `ctx.kind` says which: `"workspace"` in a workspace's bar, `"repo"` in a [repo header's bar](#in-a-repo-headers-bar). A module with `scope = "both"` can check it to render either way. Fields with nothing to show are `nil`.

In a workspace's bar:

| Field               | Contents                                                                                          |
| ------------------- | ------------------------------------------------------------------------------------------------- |
| `ctx.kind`          | `"workspace"`                                                                                     |
| `ctx.repo`          | `{ name, path }`                                                                                  |
| `ctx.workspace`     | `{ name, branch, path }`, `path` being the worktree                                               |
| `ctx.status`        | `"question"`, `"stalled"`, `"waiting"`, `"thinking"`, `"complete"` or `"idle"`                    |
| `ctx.diff`          | `{ added, removed }`, lines changed against the base branch                                       |
| `ctx.git`           | `{ modified, untracked, ahead, behind, upstream }`, the working tree against the upstream         |
| `ctx.ahead_of_base` | Commits the base branch lacks                                                                     |
| `ctx.commits`       | `{ { hash, subject }, ... }`, the branch's commits, newest first                                  |
| `ctx.pr`            | `{ number, title, state }`; `state` is `none`, `draft`, `open`, `conflicted`, `merged` or `closed` |
| `ctx.recap`         | `{ goal, state, next }` from `wsx recap set`                                                      |
| `ctx.procs`         | `{ { pid, command }, ... }`, [tracked processes](process-tracking.md)                             |
| `ctx.ago_secs`      | Seconds since the workspace's last activity                                                       |
| `ctx.workspaces`    | All of the repo's active (not archived) workspaces, this one included, as in [a repo header's bar](#in-a-repo-headers-bar) |

### In a repo header's bar

| Field            | Contents                                                                                     |
| ---------------- | -------------------------------------------------------------------------------------------- |
| `ctx.kind`       | `"repo"`                                                                                     |
| `ctx.repo`       | `{ name, path, base_branch }`                                                                |
| `ctx.workspaces` | `{ { name, branch, path, status, pr, ago_secs }, ... }`, all of the repo's workspaces, oldest first, whatever the dashboard's sort, filter or hide rules; `pr` is `{ number, state }` as above |

Fields may be added in later versions, but none will be renamed or removed without changing `wsx.api_version`.

## The `wsx` API

| Function                  | Does                                                                                              |
| ------------------------- | ------------------------------------------------------------------------------------------------- |
| `wsx.exec(argv, opts)`    | Runs a program (not through a shell) and waits for it. Returns `{ code, stdout, stderr, timed_out }` |
| `wsx.read_file(path)`     | Returns a file's contents, or `nil` and an error message                                          |
| `wsx.log(msg)`            | Writes `msg` to the wsx log. `print` does the same                                                |
| `wsx.create_workspace(opts)` | Creates a workspace. Only in an action; see [`wsx.create_workspace`](#wsxcreate_workspace)     |
| `wsx.open_workspace(opts)` | Opens a workspace. Only in an action; see [`wsx.open_workspace`](#wsxopen_workspace)           |
| `wsx.api_version`         | `1`                                                                                               |

`wsx.exec` takes the program and its arguments as a list, such as `{ "git", "status", "--short" }`. It runs in the workspace's worktree (in a repo header's bar, the repo's checkout); `opts.cwd` names another directory, relative to that. `opts.timeout` is in seconds (default 5, at most 30). wsx never waits past the timeout: a program that runs over is killed along with everything it started, and the result has `timed_out = true` and `code = nil`. A program that exits in time but leaves background processes holding its output also gets `timed_out = true`; those processes are killed, and `code` is the program's own exit code. `stdout` and `stderr` each keep the first 1 MiB. A program that can't be started, for example because it isn't installed, raises an error, which you can catch with `pcall`.

`wsx.read_file` reads a relative path from the worktree (in a repo header's bar, the repo's checkout), or an absolute path as given. It reads regular files only (not directories, pipes or devices) and returns at most the first 4 MiB.

Modules get Lua's `string`, `table`, `math`, `utf8` and `coroutine` libraries, and `os.time`, `os.date`, `os.clock`, `os.difftime` and `os.getenv`. `io`, `require`, `load`, `dofile` and the rest of `os` aren't available, because they could write over the dashboard or exit wsx. Run a program with `wsx.exec` instead.

## How modules run

Each module loads and runs on its own thread, never in the middle of drawing the screen, so a slow module can't slow the dashboard down. While a file loads, and while the module renders for the first time, the bar shows `…`. When you edit a file, the previous version keeps showing until the new one has loaded. After that it shows the last result until a new one arrives. wsx renders a module again:

- once `interval` has passed,
- when the workspace's dashboard data changes: its status, diff or git counts, commits, PR, recap or processes, or one of the repo's workspaces is added or removed, or changes its name, branch, status or PR. This happens at most once a second, so a module showing that data keeps pace with the built-in modules whatever its `interval`,
- when you select another workspace (or repo header),
- in a repo header's bar, when one of the repo's workspaces is added or removed, or changes its name, branch, status or PR, and
- when the column's width changes.

`ctx.ago_secs` changing doesn't count as a data change, or every module would re-render every second. A module that only fetches outside data, such as CI status, still runs on data changes; if its command is costly, cache the result in a variable at the top of the file and only refetch when your own timer says so.

A render that spends more than 2 seconds running Lua is stopped, and so is a file whose top level takes more than half a second. Time spent waiting for `wsx.exec` doesn't count. Each module's Lua may use at most 64 MiB of memory, and a module file may be at most 1 MiB. When a module fails, whether from a Lua error, a timeout or a return value wsx can't read, its body shows the error in the error colour, and wsx tries again at the next refresh. A file that fails to load shows its error too, under the module's id, until you fix the file. Errors are also written to the wsx log.

Modules are trusted like your shell configuration: they can run any program you can. The limits above keep a buggy module from freezing or crashing wsx; they aren't a security boundary. A program a module starts that moves itself into a new process group, as some daemons do, isn't killed at the timeout, although wsx still stops waiting for it.
