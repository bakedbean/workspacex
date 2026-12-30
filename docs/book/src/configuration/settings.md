# Settings

Global settings live in the wsx state database. Read and change them with `wsx config`. Per-repo values override some of them.

```bash
wsx config list
wsx config get <key>
wsx config set <key> <value>
wsx config edit <key>        # opens $EDITOR (default: vi)
```

Value sources:

- A literal: `wsx config set branch_prefix bakedbean`
- A file, prefixed with `@`: `wsx config set custom_instructions @./instructions.md`
- An empty string clears the key and restores the default: `wsx config set custom_instructions ""`
- `wsx config edit <key>` opens the current value in `$EDITOR`. Use it for multi-line values.

`config set` rejects unknown keys. On/off keys accept `on`/`true`/`1`/`yes` and `off`/`false`/`0`/`no`. See [`wsx config`](../cli-reference/other.md#wsx-config-set) for the full syntax.

## Global settings drawer

Press `,` on the dashboard to browse every key below without leaving wsx. The footer describes the selected key and lists its allowed values.

- Unset keys are dimmed and show their default.
- `↑`/`↓` selects a key. `Enter` flips an on/off key, steps a fixed-choice key (`theme`, `coding_agent`, bells, sort mode, usage window) to its next value, or opens any other key in `$EDITOR`.
- `d` clears the key, restoring its default. `Esc` closes the drawer.

Values are validated the same way as `wsx config set`. Dashboard sort, pin, and top-bar tag settings apply at once; keys marked "Restart wsx to apply" still need a restart.

## General

| Key | Default | Effect |
|---|---|---|
| `branch_prefix` | unset | Names new branches `<prefix>/<workspace>`. Unset, the branch is the bare workspace name. |
| `coding_agent` | `claude` | Agent for new workspaces: `claude`, `pi`, `hermes`, `codex`, `omp` or `agy`. See [Coding agents](../agents/coding-agents.md). |

## Agent sessions

| Key | Default | Effect |
|---|---|---|
| `custom_instructions` | unset | Text appended to the agent's system prompt on every spawn. |
| `process_doctrine` | built-in text | Replaces the working doctrine injected into every session. `off`, `none` or `disabled` turns it off; an empty value restores the default. See [What agents are told](../agents/status-and-recap.md#what-agents-are-told). |
| `process_doctrine_extra` | unset | Extra `- ...` bullet lines appended to the doctrine. |
| `mcp_mirror` | on | Copy the source repo's MCP servers into each worktree. See [MCP server inheritance](../integrations/mcp-inheritance.md). |

## Editor and tools

| Key | Default | Effect |
|---|---|---|
| `editor_cmd` | `$VISUAL`, then `$EDITOR` | Command for `e`. The worktree path is appended unless the command contains `{path}`. |
| `file_editor_cmd` | `editor_cmd` | Command for `o` on a changed file in the side panel. `{file}` and `{line}` place the file and its line; without `{file}` the file is appended. See [Opening one file](../integrations/editor-terminal-diff.md#opening-one-file). |
| `terminal_cmd` | `$TERMINAL` | Command for `t`, run in the worktree. `{cmd}` makes it usable for desktop-widget jumps. |
| `diff_cmd` | unset | Command for `v`. Accepts `{path}` and `{base}`. |
| `lazygit_cmd` | unset | Command for `g`, run in the worktree. It must open its own window, for example `wezterm start -- lazygit`. |

See [Editor, terminal, and diff](../integrations/editor-terminal-diff.md) for examples.

## Notifications

| Key | Default | Effect |
|---|---|---|
| `notifications` | on | Master switch for the terminal bell and the `!` attention marker. |
| `notification_bell_question` | `double` | Bell when the agent asks you a question. |
| `notification_bell_complete` | `single` | Bell when the agent finishes a turn. |
| `notification_bell_permission` | `single` | Bell when the agent waits on a permission prompt. |
| `notification_bell_stalled` | `triple` | Bell when the agent stalls. |

Bell values are `off`, `single`, `double` or `triple`. `off` silences the bell but keeps the `!` marker. See [Status indicators](../dashboard/status-indicators.md).

## Dashboard

| Key | Default | Effect |
|---|---|---|
| `dashboard_sort_mode` | `recency` | Workspace order within a repo: `recency` or `status` (most urgent first, then newest). `O` toggles it. |
| `dashboard_focus_group_by_pr` | `on` | Section the [repo focus view](../dashboard/repo-focus.md#sections) by PR state; `off` keeps the list's order. `G` in the focus view toggles it. |
| `dashboard_hide_unused_repos` | `off` | Leave repos with no workspaces off the dashboard list. The repo you're [focused](../dashboard/repo-focus.md) on always shows. `u` toggles it. |
| `dashboard_focus_tab` | `next` | The tab the repo focus view's [side panel](../dashboard/repo-focus.md#side-panel) shows: `next`, `goal`, `prompt`, `commits`, `files`, `chat` or `agents`. `1`–`7`, `<` and `>` in the focus view switch it. |
| `dashboard_blocked_pin_max_age_secs` | `86400` | How long a workspace blocked on you stays pinned to the top in `recency` mode. |
| `top_bar_show_tags` | unset | Tags, separated by commas or spaces, that keep a workspace in the attached view's top bar when a tag hide rule hides it from the dashboard. A workspace with any listed tag ignores every tag rule; PR hide rules still apply. Names are lowercased, and invalid ones are ignored. After `wsx config set`, restart wsx to apply; the `,` drawer applies it at once. |
| `dashboard_branch_width` | `28` | Width of the branch column, clamped to 10–80. |
| `dashboard_pr_width` | `16` | Width of the PR column, clamped to 8–24. |
| `side_panel_width` | about a third of the screen, 36–64 | Width of the [side panel](../dashboard/side-panel.md), set by dragging its left edge: at least 24 columns, always leaving the rows at least 40. Unset it to go back to automatic sizing. |
| `detail_bar_height` | unset | Height of the [detail bar](../dashboard/detail-bar.md), set by dragging its top edge: at least its `min_rows`, always leaving the list at least 10 rows. While set, it replaces the config's `height`, except on screens too short for both, where the bar sizes itself automatically. Unset it to go back to automatic sizing. |
| `detail_bar_widths` | unset | Widths of the [detail bar](../dashboard/detail-bar.md)'s containers, comma-separated within a row and `;` between rows (`30,50;20,20`; versions before rows ignore a value with `;`), set by dragging the line between two of them: each keeps at least 12 columns where all of them fit. They apply as proportions, so the split holds when the terminal is resized, and only to a row whose count matches its containers. Unset it to share the width evenly. |
| `detail_bar_config` | built-in | JSON for the detail pane. See [Detail bar](../dashboard/detail-bar.md) for the schema. |
| `usage_graph_window` | `24h` | Window of the `$usage` activity graph: `24h`, `1w` or `1mo`. Shown only when a [theme](themes.md) places `$usage`. |
| `pinned_commands` | unset | `Label=command` lines shown as chips. See [Pinned commands](../attached-view/pinned-commands.md). |
| `prompt_tags` | unset | `name=uses` lines, maintained by the prompt-tag picker. See [Prompt tags](../attached-view/prompt-tags.md). |

## Appearance

| Key | Default | Effect |
|---|---|---|
| `theme` | `wsx` | Base palette: `wsx`, `default` (terminal ANSI colors), `dracula`, `jellybeans` or `nord`. Restart wsx to apply. |
| `bar_theme` | off | Read bar layout and styling from `~/.config/wsx/theme.toml`. Applies within a second. See [Themes](themes.md). |
| `nerd_fonts` | on | Use Nerd Font glyphs on the dashboard. |

## Remote

| Key | Default | Effect |
|---|---|---|
| `remote_control` | on | Start claude with `--remote-control`, so claude.ai/code and the mobile app can reach it. See [Remote access](../integrations/remote-access.md). |
| `remote_control_sandbox` | off | Also pass `--sandbox` when `remote_control` is on. |
| `remotes` | unset | `name=command` lines run by `wsx remote <name>`. See [Remote access](../integrations/remote-access.md). |
| `shared_hosts` | unset | `name=ssh-destination` lines for browsing and creating workspaces on other machines, and for finding [synced workspaces](../integrations/synced-workspaces.md). See [Shared workspaces](../integrations/shared-workspaces.md). |

## Per-repo settings

Each repo can override or add these values:

| Setting | CLI | Notes |
|---|---|---|
| Name | `wsx repo set-name` | |
| Branch prefix | `wsx repo set-prefix` | Overrides `branch_prefix`. |
| Base branch | `wsx repo set-base-branch` | |
| Custom instructions | `wsx repo set-instructions` | Added to the global `custom_instructions`. |
| Setup and archive scripts | `wsx repo set-setup`, `set-archive` | See [Setup and archive scripts](setup-scripts.md). |
| Pinned commands | `wsx repo set-pinned-commands` | Replaces the global `pinned_commands`. |
| Related repos | `wsx repo set-related-repos` | See [Related repos](../integrations/related-repos.md). |
| Sync include | `wsx repo set-sync-include` | Ignored files that [synced workspaces](../integrations/synced-workspaces.md#ignored-files) carry. Command line only. |
| Detail bar | drawer only | Merged over the global `detail_bar_config`. |

You can also edit them in the repo settings drawer: press `s` on any dashboard row.

- An unset field shows the global value marked `(inherited)`, or `(unset)`.
- `↑`/`↓` selects a field. `Enter` opens the repo value in `$EDITOR` and saves it when the editor exits.
- `d` clears the repo value, which restores inheritance. `Esc` closes the drawer.

Use a terminal editor that blocks until you quit (vim, helix, nano). A GUI editor that returns immediately saves nothing.

See [`wsx repo`](../cli-reference/repo.md) for the full syntax.
