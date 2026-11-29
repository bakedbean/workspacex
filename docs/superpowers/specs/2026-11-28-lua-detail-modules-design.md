# User-defined detail bar modules in Lua

## Goal

Let users add their own detail bar modules without changing wsx. A module
is a Lua file in `~/.config/wsx/modules/`. wsx loads every `*.lua` file
there at startup, registers each one next to the built-in modules, and
reloads a file when it changes. A user module then shows up in the
layout editor's module menu and can be placed in any container, like a
built-in one.

## Why Lua

We compared native Rust plugins, WASM, embedded Lua and external
commands. Lua (through `mlua` with a vendored Lua 5.4) is small, needs no
toolchain from the user, reloads without a restart, and leaves room for
stateful and later interactive modules. A vendored build compiles Lua
from source with `cc`, as `rusqlite`'s `bundled` feature already does, so
packaging (Nix, Homebrew) needs no system library.

## Module file

```lua
-- ~/.config/wsx/modules/todos.lua
return {
  title = "TODOS",              -- optional; defaults to the id upper-cased
  description = "TODO comments in the worktree",
  interval = 10,                -- seconds between refreshes (default 5, min 1)
  render = function(ctx, width)
    local r = wsx.exec({ "git", "grep", "-c", "TODO" })
    local lines = {}
    for line in r.stdout:gmatch("[^\n]+") do
      lines[#lines + 1] = { { line, "dim" } }
    end
    if #lines == 0 then return { { { "none", "ok" } } } end
    return lines
  end,
}
```

`render(ctx, width)` returns a list of lines. A line is either a string,
or a list of spans. A span is either a string, `{ text, style }`, or
`{ text = ..., style = ... }`.

A style is a space-separated list of words: a theme colour name (`ok`,
`warn`, `err`, `dim`, `path`, `code`, `attention`, `merged`, `question`,
`waiting`, `thinking`, `complete`, `idle`, `header`) and/or a modifier
(`bold`, `italic`, `underline`). Unknown words are ignored. Styles are
resolved against the current theme at draw time, so a theme switch
recolours user modules at once without re-running them.

A module's id is its file stem, lowercased, with anything outside
`[a-z0-9_]` turned into `_` (`ci-status.lua` → `ci_status`). Taking the
id from the file name, not from the table, means wsx knows it before
running any Lua and that the filesystem keeps ids unique. A user module
whose id clashes with a built-in, or with another file's normalised id,
is skipped and logged.

## The `ctx` table

A plain snapshot, rebuilt for each render. Absent data is `nil`.

| field | contents |
|---|---|
| `ctx.repo` | `{ name, path }` |
| `ctx.workspace` | `{ name, branch, path }` |
| `ctx.status` | `"question"`, `"stalled"`, `"waiting"`, `"thinking"`, `"complete"` or `"idle"` |
| `ctx.diff` | `{ added, removed }` against the base branch |
| `ctx.git` | `{ modified, untracked, ahead, behind, upstream }` |
| `ctx.ahead_of_base` | commits on the branch the base branch lacks |
| `ctx.commits` | `{ { hash, subject }, ... }`, newest first |
| `ctx.pr` | `{ number, title, state }`, `state` one of `none`, `draft`, `open`, `conflicted`, `merged`, `closed` |
| `ctx.recap` | `{ goal, state, next }` |
| `ctx.procs` | `{ { pid, command }, ... }` |
| `ctx.ago_secs` | seconds since the workspace's last activity |

The table is a public contract: fields are only added, never renamed or
removed, and `wsx.api_version` (currently `1`) is bumped for a breaking
change.

## The `wsx` API and sandbox

Modules get the safe Lua libraries (`string`, `table`, `math`, `utf8`,
`coroutine`) and a cut-down `os` (`time`, `date`, `clock`, `getenv`).
`io`, `require`, `load`/`dofile`/`loadfile`, `os.execute`, `os.exit` and
`os.remove` are not available: they would let a module write to the
terminal wsx is drawing on, or exit wsx. In their place:

- `wsx.exec(argv [, opts])`: run a program (no shell) and wait for it.
  `argv` is a list of strings. `opts.cwd` defaults to the workspace's
  worktree, `opts.timeout` is in seconds (default 5, max 30). Returns
  `{ code, stdout, stderr, timed_out }`; `code` is `nil` when the program
  was killed. A program that can't be started raises a Lua error.
- `wsx.read_file(path)`: read a file as a string (a relative path is
  relative to the worktree), or `nil, err`.
- `wsx.log(msg)`: write to the wsx log.
- `wsx.api_version`: `1`.

The sandbox is about robustness, not security: these are the user's own
files, trusted like their shell config.

## Running modules off the draw path

`DetailModule::lines` runs on every frame on the UI thread, so it must
never run Lua. Each user module instead owns a worker thread, and the
worker owns that module's Lua state.

- `lines(ctx, width)` computes a fingerprint of the dashboard data the
  snapshot would carry (a hash of status, diff, git counts, commit count
  and newest hash, PR, recap timestamp and process pids; not
  `ago_secs`). This allocates nothing, so it's cheap every frame. Then
  it looks in the module's cache for an entry for this workspace. If
  there is none, if the width changed, if the entry is older than
  `interval`, or if the fingerprint differs and the entry is at least
  `MIN_DATA_REFRESH` (1 s) old, it posts a request (a `ctx` snapshot
  plus width and fingerprint) to the worker. While a render for the
  slot is in flight, no new request is posted, so data-triggered renders
  stay at least a second apart and a module keeps pace with the
  built-ins without running back to back. A newer request replaces an unread older one, so a
  burst of frames or a quick scroll through workspaces costs one render.
- It then draws what the cache holds: the entry (even at the old width)
  or `…` while the first render is in flight.
- The worker calls `render`, converts the result to styled spans, writes
  the cache and wakes the render loop.
- The cache keeps an entry per workspace and evicts the oldest past 32.

Runaway protection: a Lua instruction-count hook aborts a render that
runs longer than 2 seconds of Lua time (time spent waiting in
`wsx.exec` is bounded by its own timeout instead). The budget stays on
while wsx reads the returned tables, since a metatable `__index` can
run Lua too. Each Lua state has a 64 MiB memory limit. `wsx.exec`
returns by its deadline even when the program exits but leaves
background processes holding its pipes: the process group is killed
and output collection stops after a short grace period. Output is
capped by lines, spans per line and total characters. A render error, a
timeout or a malformed return value is cached as an error line in the
`err` style and logged, and the next refresh tries again.

## Loading off the UI thread

Loading a file means reading it and running its top level, both of
which can be slow, so neither happens on the UI thread. A new file is
registered at once as a placeholder that draws `…`; its load runs on the
module's own thread, and the tick (every 125 ms) collects the result
without blocking. A changed file keeps its current module until the new
version has loaded. A load that hasn't finished after 5 seconds is shown
as failed.

## Load errors and reload

A file that fails to load (syntax error, missing `render`, bad id) still
registers a module, under the file stem, whose body is the error. That
way the user sees the problem in the bar and in the layout editor instead
of the module silently vanishing.

Once a second, on the housekeeping tick (as `theme.toml` reload does),
wsx fingerprints the modules directory. A changed file is reloaded in
place (its worker is replaced and its cache cleared), a new file is
registered, and a deleted file's module is unregistered; a layout that
still names it shows the existing `[unknown: id]` line. A file skipped
for an id clash is retried once that id frees up. If the directory
can't be read for a reason other than not existing, the loaded modules
are left as they are.

## Changes to existing code

- `DetailModule::id`/`title` return `&str` instead of `&'static str`, and
  `Registry` stores owned ids, so modules can be defined at runtime.
  `Registry` gains `unregister`.
- New `src/ui/detail_modules/lua/`: loading and sandbox (`runtime.rs`),
  `ctx` snapshot (`context.rs`), return-value parsing and styles
  (`spans.rs`), worker and cache (`worker.rs`), the `DetailModule` impl
  and directory loader (`mod.rs`).
- `Dirs::modules_dir()` → `~/.config/wsx/modules`.
- `App` loads user modules at startup and reloads them on the tick.

## Out of scope

Interactive modules (keys and clicks), modules defining their own
settings, and a shared package directory for `require`.
