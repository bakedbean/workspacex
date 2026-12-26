# Remote access

Reach wsx from another machine or your phone. Run the whole dashboard in tmux and attach over ssh, use the phone-sized `wsx mobile` view from a mobile terminal, drive a single Claude Code session from claude.ai, or attach to one agent with [shared workspaces](shared-workspaces.md).

| You want | Use |
| --- | --- |
| The full dashboard from another computer | [tmux and ssh](#tmux-and-ssh) |
| Every workspace's chat from a phone terminal (Termius, Blink) | [wsx mobile](#wsx-mobile) |
| One reconnect command per machine | [Named remotes](#named-remotes) |
| A Claude Code session from your phone or browser | [Remote control](#remote-control) |
| One agent from another machine, or from the dashboard's host picker | [Shared workspaces](shared-workspaces.md) |
| To continue a workspace on another machine, files and all | [Synced workspaces](synced-workspaces.md) |

## tmux and ssh

On the host, start wsx inside tmux, or reattach if it's already running:

```bash
tmux new -As wsx 'wsx'
```

From any other machine:

```bash
ssh desktop -t tmux attach -t wsx
```

Workspaces and their agents keep running while you're detached.

- wsx's leader key is `Ctrl-x`, so it doesn't collide with tmux's `Ctrl-b` prefix.
- On a flaky network, use mosh: `mosh desktop -- tmux attach -t wsx`.
- Tailscale or another VPN makes the host reachable by name without port forwarding.

## wsx mobile

`wsx mobile` is a view sized for a phone in portrait. It lists repos, then a repo's workspaces, then one agent's recent chat, where you can send messages. Run it over ssh:

```bash
ssh -t desktop wsx mobile
```

In Termius, save `wsx mobile` as the host's startup snippet, so connecting opens it.

It runs next to the dashboard and doesn't replace it. Keep a dashboard running on the host, in tmux for example: it delivers what you send and starts an agent that isn't running. Without a dashboard, the header shows **no dashboard** and messages wait in the queue until one starts. If the running dashboard is an older wsx, the header shows **old dashboard**: restart it to send keys.

| Screen | What it shows |
| --- | --- |
| Repos | Repos with workspaces first, with counts of blocked (`!`) and working (`●`) workspaces. |
| Workspaces | The dashboard's groups: sections by PR state (No PR, Draft, Open, Done) unless `G` turned them off in the [repo focus view](../dashboard/repo-focus.md#sections), then a folded summary per hide rule (`▸ #parked · 4 hidden`). Within each, blocked workspaces come first, then working ones. Each row shows the reported status, its message or recap, and the PR. Below the rows, the selected workspace's [detail bar](../dashboard/detail-bar.md) modules follow in one column, each box as tall as its content. |
| Chat | The agent's recent turns, with its last reply in full. It flags a question the agent asked or a tool call that seems stuck at a permission prompt, and lists messages that haven't reached the agent yet. |

Tap a workspace to select it and show its modules below the list, and tap it again to open its chat. `↑`/`↓` and `Enter`, or typing a row's number (headers aren't counted), open it too. Swipe to scroll the page down to the modules. Tapping a section or hidden-group header, or `Enter` on it, folds or unfolds it, until `wsx mobile` quits. Groups use the PR states and status the host last recorded. `Esc` goes back. Rows and buttons respond to taps when the terminal sends mouse clicks.

In a chat:

| Key or button | Action |
| --- | --- |
| Typing, then `Enter` or **send** | Sends the text as a prompt typed at the agent's composer, with no `[message]` banner. |
| `Tab` or **keys** | Keys mode: each key, and the **1** **2** **3** **↑** **↓** **⏎** **esc** buttons, goes to the agent as a keystroke. Use it to answer a menu or a permission prompt. `Tab` or **done** leaves keys mode. |
| `Ctrl-s` or **screen** | Shows the agent's terminal instead of the transcript. This needs a tmux-shared workspace with a live agent. The screen also appears in keys mode when it's available. |
| `Ctrl-a` or **agent** | Switches to the workspace's next agent. |
| `↑` `↓` `PgUp` `PgDn`, or swipe | Scrolls the transcript. |

On a repo's workspaces screen, `n` or **+ new** opens a form. Enter a task for the agent, plus an optional name and the yolo choice (off by default). **create** runs `wsx workspace create --prompt` in the background and opens the new workspace's chat.

- Keystrokes answer what the agent shows now, so they're never held for later. Keys mode refuses to send without a dashboard, or with an older one that would type them in as text. A keystroke is dropped if the agent isn't running, or if it hasn't been delivered within 30 seconds.
- After upgrading wsx, restart the dashboard as well. Until then, an older dashboard delivers phone messages with a `[message]` banner.

See [`wsx mobile`](../cli-reference/other.md#wsx-mobile).

## Named remotes

Save a reconnect command under a short name, then run it with `wsx remote`:

```bash
wsx remote                 # list saved names
wsx remote desktop         # run the saved command
wsx config edit remotes    # edit the list in $EDITOR
```

The `remotes` setting holds one `name=command` per line:

```
desktop=ssh -t desktop 'tmux attach -t wsx'
gpu=ssh gpu-box -t 'tmux -u attach -t main || tmux -u new -s main'
```

- There is no `wsx remote add`. Add a line in the editor, and keep the existing lines unless you mean to drop them.
- Only the first `=` splits name from command, so the command can contain `=`.
- The command runs with `sh -c` and replaces the wsx process. When it exits, you're back at your shell.
- A duplicate name uses its last value.

See [`wsx remote`](../cli-reference/other.md#wsx-remote).

## Remote control

wsx starts Claude Code with `--remote-control`, so each Claude session prints a URL and a QR code you can open on [claude.ai/code](https://claude.ai/code) or the Claude mobile apps. It applies to Claude Code agents only.

| Setting | Effect |
| --- | --- |
| `remote_control` | Set to `false` to keep sessions local-only. |
| `remote_control_sandbox` | Set to `true` to run remote-issued commands in Claude Code's `--sandbox`. |

- The relay uses your claude.ai account. Signed out or offline, the local session still works.
- Session state goes through Anthropic's relay, and anyone who can see your screen can see the session URL.

See [Settings](../configuration/settings.md).
