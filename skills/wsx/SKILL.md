---
name: wsx
description: Use when working inside a wsx-managed worktree (CWD under ~/.local/state/wsx/worktrees/), when the user asks to create/list/rename/archive wsx workspaces, when adding or messaging peer agents in a workspace (wsx agent add/send/list), or when a system prompt mentions related wsx repos and a task requires changes in more than one of them.
---

# wsx

Drives the `wsx` CLI to manage workspaces (git worktrees + per-workspace Claude sessions) and to orchestrate work across related repos.

## Detecting context

You are in a wsx workspace if your CWD is under `~/.local/state/wsx/worktrees/<repo>/`. The branch is `<branch_prefix>/<slug>` where `<branch_prefix>` is set per-repo. **Do not infer the slug from the branch name or the directory name** — `wsx workspace rename` changes the slug and branch but never moves the worktree, so a renamed workspace's directory keeps its old name. Read the slug from wsx:

```
wsx context show | head -1     # "# wsx workspace: <repo>/<slug>"
wsx workspace list <repo>      # or match your cwd against the path column
```

When orienting, run these first — they're cheap and authoritative:

```
wsx repo list                  # registered repos, source paths, prefixes
wsx workspace list             # all workspaces, TSV: repo, slug, branch, path
wsx workspace list <repo>      # filter to one repo
wsx workspace list --json      # + status, recap, agents, cached PR per workspace
```

## CLI surface

```
wsx workspace create <repo> [--name <slug>] [--yolo] [--shared] [--start [--json]] [--agent claude|pi|hermes|codex|omp|agy] [--prompt <text>] [--continues <slug>] [--stack-on <slug> [--at <rev>]] [--sync] [--host <name>]
wsx new [--no-yolo] [--agent <kind>] [<repo> [task...]]
                                            # one step, for a person: create, start, send the task (yolo)
wsx workspace path <repo> <slug>            # prints just the worktree path (script-friendly)
wsx workspace rename <repo> <old> <new>     # renames slug AND git branch in sync;
                                            # the worktree directory does NOT move
wsx workspace archive <repo> <slug> [--keep-worktree] [--force-delete-branch]
                                            # a synced workspace active here but hosted
                                            # elsewhere goes back to its host first
wsx workspace sync on|off <repo> <slug>     # let the user continue it on another machine;
                                            # `on` again syncs now and says what's wrong
wsx workspace sync list [--json]            # synced workspaces, here and on every shared host
wsx workspace pickup <repo> <slug> [--host <name>] [--take-over <epoch>] [--replace-edits]
                                            # continue a synced workspace on this machine.
                                            # Stops its agents on the other one: only when
                                            # the user asks. --take-over leaves behind work
                                            # done there since the last sync: ask first
wsx stack restack [--workspace <repo>/<slug>]
                                            # rebase this stacked layer onto its new base
wsx series show [--workspace <repo>/<slug>] [--json]
                                            # parts, each with its PR base and stack parent

wsx repo list
wsx repo set-prefix <repo> <prefix>
wsx repo set-related-repos <repo> <comma-separated-names>
wsx repo set-sync-include <repo> <paths>    # ignored files (.env) synced workspaces carry;
                                            # set it on every machine

# Multi-agent: these operate on the CURRENT workspace — resolved from
# $WSX_WORKSPACE_ID, else the cwd's worktree. `list` and `send` can target
# another workspace via --workspace; `add` cannot.
wsx agent list [--workspace <repo>/<slug>] [--json]
                                            # agents + each one's status; (primary) marks the original agent
wsx agent add <kind>                        # attach another agent: kind = claude|pi|hermes|codex|omp
wsx agent remove <label>                    # detach a peer (never the primary); its
                                            # undelivered messages are discarded
wsx agent send [--workspace <repo>/<slug> [--host <name>]] [--file <path>|-] <label|instance-id> [<message…>|-]
                                            # async message to an agent; omit
                                            # --workspace for a peer here.
                                            # label `primary` = that workspace's
                                            # primary agent (always correct for a
                                            # workspace you just created). A
                                            # numeric instance id needs no
                                            # --workspace. Prints the message id.
wsx agent reply [--file <path>|-] [<msg-id>] [<message…>|-]
                                            # answer a message's sender (default:
                                            # the latest you received), in any workspace
wsx agent messages [--sent|--all] [--undelivered] [--limit <n>] [--id <msg-id>] [--json]
                                            # your inbox as TSV with delivery times;
                                            # --id prints one message in full
wsx agent wait [--from <sender>] [--after <msg-id>] [--timeout <secs>] [--done <agent>]
                                            # block until a message for you arrives
                                            # (--done: or until <agent> reports done/blocked)
wsx agent whoami                            # your label, instance id, workspace

# Read another workspace's state with these — never query wsx's sqlite db directly.
wsx status show  [--workspace <repo>/<slug>] [--json]   # workspace status + each agent's
wsx recap show   [--workspace <repo>/<slug>] [--json]
wsx context show [--workspace <repo>/<slug>]            # markdown digest (for editor-hosted agents)
wsx context write                           # same, written under the state dir; prints the path
```

Run `wsx --help` or `wsx <command> --help` to list commands and arguments directly from the CLI.

`--agent` on `create` picks the workspace's first (primary) agent; `wsx agent add` attaches more on top. See [Multi-agent workspaces](#multi-agent-workspaces) below for how peers, labels, and messaging work.

When `create` runs from inside a workspace (an agent handing off, or a shell in a worktree), the new workspace inherits that workspace's yolo mode and agent kind. Don't pass `--yolo` when handing off; pass `--agent` only to deliberately pick a different agent. Creates from outside any workspace default to non-yolo and the `coding_agent` setting (claude unless configured otherwise).

`--prompt <text>` queues `<text>` to the new workspace's primary agent, exactly as `wsx agent send --workspace <repo>/<slug> primary <text>` would (same sender banner, same delivery by the dashboard). It is queued as soon as the worktree exists, so the agent can start on it while setup is still running. `--shared` runs the workspace's agents under tmux so their sessions survive the dashboard and can be attached remotely; `--start` (implies `--shared`) also has the running dashboard start them in tmux and waits until they're live.

`wsx workspace rename` changes the slug and branch only — the worktree stays at its original path, and the command prints it (`worktree path unchanged: <path>`). Use that path, or `wsx workspace path <repo> <new>`; don't build one from the new slug.

The full reference is the wsx book at https://bakedbean.github.io/workspacex/docs/ — its "CLI reference", "Multi-agent workspaces", and "Related repos" pages cover `wsx config` / `wsx remote` / setup scripts.

## Reporting your status

wsx shows each workspace's state on its dashboard. Keep it accurate by pushing your status as you work. The command operates on the **current workspace** — resolved from `$WSX_WORKSPACE_ID`, else the cwd's worktree — so there are no `<repo>/<slug>` args.

```bash
wsx status set working --message "running the test suite"
wsx status set blocked --message "need your call on the auth approach"
wsx status set done    --message "implemented and tests green"
```

`wsx status set` also takes the recap flags below (`--goal`, `--state`, `--next` and their `-short` forms), so a transition and its recap refresh are one call:

```bash
wsx status set working --message "running the test suite" \
  --state "impl done, tests running" --state-short "tests running" \
  --next "fix failures" --next-short "fix failures"
```

Bare `wsx status` is `wsx status show` for the current workspace.

**When to call it** (the states are `working | waiting | blocked | done`):

- `working` — when you begin substantive work on a request.
- `blocked` — when you stop to ask the user a question or need a decision.
- `waiting` — when parked on something external (a build, CI, a long-running command).
- `done` — when the task is complete.

Status is recorded per agent (from `$WSX_AGENT_INSTANCE_ID`), so peers in the same workspace don't overwrite each other; the workspace-level status is the most urgent one (blocked > working > waiting > done). `wsx status show` prints the workspace's status and each agent's.

The `--message` is a short one-liner shown in the PM pane and the waybar menu subtext. Claude Code hooks (and Codex's `notify`) also report coarse state automatically, but an explicit `set` with a message is always clearer — prefer it at the transitions above. The hooks don't erase it within the turn: the turn's end keeps your `done`/`blocked`/`waiting` and its message. A later turn replaces it unless you `set` again, so push a fresh status each turn.

## Maintaining the workspace recap

Alongside status, maintain the workspace recap — the dashboard's project-manager digest renders these three one-liners:

```sh
wsx recap set --goal "cookie expiry bug from #42" --goal-short "cookie expiry, #42"   # once, when scope is clear
wsx recap set --state "tests added but failing" --state-short "tests failing" \
              --next "debug session token regex" --next-short "debug token regex"
wsx recap show                 # bare `wsx recap` does the same
```

Fields update independently; set `--goal`/`--goal-short` once and refresh the state/next pairs as work progresses. Short forms are keyword distillations for the dashboard row — telegraphic style: identifiers and ticket/PR numbers only, no articles (a/an/the), no filler verbs ("make dashboard PR clickable", not "Make the dashboard PR status column clickable"); aim for ≤40 chars (goal) / ≤24 chars (state, next).

## Slug rules (read before typing --name)

A slug is a **2-4 word kebab-case summary of the task**: `add-widgets-endpoint`, `fix-login-redirect`.

It is **NOT** a full branch name. wsx prepends the repo's `branch_prefix` itself. Passing `bakedbean/add-widgets` yields a doubled prefix like `bakedbean/bakedbean/add-widgets`.

| Goal | --name value | Branch wsx creates |
|---|---|---|
| backend `bakedbean/add-widgets` | `add-widgets` | `bakedbean/add-widgets` |
| frontend `eg/add-widgets-ui` | `add-widgets-ui` | `eg/add-widgets-ui` |

Slugs **do not need to match** across related repos — each repo has its own `branch_prefix` and its own natural naming.

If you omit `--name`, wsx auto-generates an adjective-noun slug like `merry-birch`. Rename via `wsx workspace rename <repo> <auto> <real>` — this updates the git branch AND the wsx DB. Using `git branch -m` directly leaves wsx's DB stale.

## Handing off to a new workspace

Creating a workspace and then working in it yourself defeats the purpose: the
new workspace sits idle on the dashboard while this session's history grows.
Create it, brief its agent, and go back to your own task.

**When.** Two triggers:

- **Hard:** the work ahead needs a new branch. Branching inside this worktree
  is the wrong move — create a workspace instead.
- **Soft:** the work shifts to a concern independent enough that this session's
  history would be noise. It must genuinely stand alone; a subtask of what
  you're already doing does not qualify.

**How.** Two commands:

```
wsx workspace create <repo> --name <slug>
wsx agent send --workspace <repo>/<slug> primary "<brief>"
```

or, equivalently, one: `wsx workspace create <repo> --name <slug> --prompt "<brief>"`.

Always pass `--name` — an unnamed workspace forces the new agent to rename it
before it can start. Use `primary` as the label: a fresh workspace has exactly one
agent, and `primary` is always it. To check on the handoff later, use
`wsx status show --workspace <repo>/<slug>` and `wsx recap show --workspace <repo>/<slug>`.

**The brief.** It is the receiving agent's *only* context. Write it so it still
makes sense if this session were deleted.

```
TASK:        what to build or fix, and what done looks like
WHY:         the decision or finding that led here
CONTEXT:     contracts, types, names, file:line pointers — anything decided in
             my session that is not yet in the repo
CONSTRAINTS: don't touch X; follow the pattern at path:line; merge after PR #N
START:       the first concrete step
```

**Then.** Tell the user which workspace is now working on what, and return to
your own task.

**Worked example:**

```
wsx workspace create backend --name add-widgets-endpoint
wsx agent send --workspace backend/add-widgets-endpoint primary "
TASK: Add POST /widgets returning 201 with the created Widget. Done when the
handler, its route registration, and a happy-path + validation test are in.
WHY: The frontend work in workspacex/widgets-ui needs this endpoint; I settled
the payload shape there and it is not in any repo yet.
CONTEXT: Request body is {name: string, qty: int}; response is the full Widget
including server-assigned id and created_at. Follow the pattern in
src/api/gadgets.rs:40-88 — same validation helper, same error envelope.
CONSTRAINTS: Don't change the existing GET /widgets response shape. This must
merge BEFORE workspacex/widgets-ui.
START: read src/api/gadgets.rs:40-88, then src/api/mod.rs route table.
"
```

Delivery requires a running `wsx` dashboard — the TUI is what injects queued
messages. If `agent send` warns that none is running, tell the user to open
`wsx`, or the handoff will sit undelivered. `agent send` refuses outright
(nothing queued) when the target agent's binary isn't installed, since the
dashboard could never start it.

**On another machine.** When the user asks for the workspace on another host,
add `--host <name>` to both commands. Valid names are the left-hand sides of
`wsx config get shared_hosts`, and `<repo>` is the host's name for the repo.
The new agent can't see commits you haven't pushed, may start from an older base, and can't answer with
`wsx agent reply`.

## Cross-repo orchestration

When a task spans two repos configured as related (you'll see a system-prompt fragment listing read-only source paths like `/work/frontend`), follow this exact sequence:

1. **Finish the contract in this repo first.** Settle the API shape, types, or interface here. Commit it.
2. **Create the sibling workspace from this session:**
   ```
   wsx workspace create <other-repo> --name <slug>
   ```
3. **Brief its agent and hand off.**
   ```
   wsx agent send --workspace <other-repo>/<slug> primary "<brief>"
   ```
   See [Handing off to a new workspace](#handing-off-to-a-new-workspace) for
   what the brief must contain. Do NOT `cd` into the sibling worktree and make
   the changes yourself.
4. **Two PRs, cross-linked.** Each repo gets its own branch and its own PR. In each description, link the other PR and call out merge order (typically: backend before frontend for new endpoints; frontend before backend for breaking removals).
5. **Tell the user** the PRs are ready and which order to merge. wsx has no atomic-merge primitive — the human is the coordinator.

The sibling session does not share your context — the brief is your handoff
channel for the initial task. For anything that must outlive either session,
propagate it via commits and PR bodies.

## Stacking PRs

**Every layer of a stack is its own workspace.** Never push a stack ref from a
SHA (`git push origin <sha>:refs/heads/<branch>`) or from a workspace whose
branch isn't that layer: the dashboard then shows no PR for the workspace, and
the PR belongs to none.

**Splitting a branch.** This workspace keeps the bottom layer; each later layer
gets a workspace, bottom up:

```
git rev-parse HEAD                          # note it: the tip of the full branch
git reset --hard <last commit of bottom layer>
wsx workspace create <repo> --name <slug> --stack-on <layer below> \
    --at <last commit of this layer> --prompt "<brief>"
```

After the reset, commits past it are reachable only through the noted SHA (or
the reflog) until their layers exist, so create the layers right away. If this
branch was already pushed, push the trim with `git push --force-with-lease`.

`--at` takes a SHA or branch name. It resolves in the repo's main checkout, so
don't pass HEAD-relative revs (`HEAD~2`). It must build on the layer below's
branch tip, or create refuses and makes nothing. The new workspace joins the
series as the next part, so `wsx series show --json` gives each part's `base`
and `stacked_on`.

**The layer brief** says: what the layer holds; that its PR is not open yet;
to follow the user's rule on when to open it; to open it with `--base` from
`wsx series show --json`; and to run `wsx stack restack` once the layer below
merges or changes, then `git push --force-with-lease`.

**New work on top of a layer** (not a split): `--stack-on <slug>` without `--at`
starts from that layer's tip.

**Restack.** `wsx stack restack` rebases this layer onto its new base (the
parent's branch, or the repo base once the parent merged). It prints the push
command and any `gh pr edit --base` to run; on conflicts, resolve, run
`git rebase --continue`, then rerun it. The dashboard flags a layer that needs
it with `restack`.

## Common mistakes (verbatim from baseline testing)

- **Hallucinating syntax.** "I'll just try `wsx workspace create frontend bakedbean/foo`." Always re-read this skill's CLI surface before typing.
- **Passing a full branch name to `--name`.** Yields doubled prefix. Pass only the trailing slug.
- **Editing files in a related repo's source path** (`/work/<repo>`). Those are read-only mirrors on whatever branch the source's main worktree is on — never write there. If the task needs changes in that repo, create a workspace and hand it off (see [Handing off to a new workspace](#handing-off-to-a-new-workspace)); `wsx workspace path` is for reading the sibling worktree, not for `cd`-ing in and editing it yourself.
- **Committing on a placeholder branch.** If `git branch --show-current` shows the auto-generated slug (e.g. `bakedbean/merry-birch`) and you've decided what you're doing, rename via `wsx workspace rename` BEFORE committing.
- **Assuming a sibling session "knows" what you decided.** Different sessions don't share state — the PR body and commit messages are your handoff channel.
- **Pushing a stack layer from a SHA** instead of creating its workspace with `--stack-on`.
- **Driving a workspace you created.** Creating a workspace and then `cd`-ing
  into it leaves it idle on the dashboard and piles its history into the wrong
  session. Create, brief, hand off.

## Multi-agent workspaces

A workspace can have more than one agent attached — including more than one of
the same kind. You may be one of several agents sharing the same git worktree
and branch.

- **See your peers:** run `wsx agent list`. Agents are addressed by label — the
  first of a kind is its bare name (`claude`), additional ones get a numeric
  suffix (`claude#2`). The primary (workspace-creation) agent is marked
  `(primary)`.
- **Your identity:** `wsx agent whoami` prints your label, instance id, and
  workspace. The instance id is also in `$WSX_AGENT_INSTANCE_ID`, and any
  agent can address you by it — `wsx agent send <instance-id> …` works from
  every workspace, no `--workspace` needed.
- **Message a peer:** `wsx agent send <label> <message>`. It prints
  `queued message #<id> to <label> (<n> bytes)`. Delivery is asynchronous — the
  dashboard injects the message into the peer's session shortly after, tagged
  `[message #<id> from <you>; reply with: wsx agent reply <id> <message>]`.
- **Long or code-heavy bodies:** put them in a file and use
  `wsx agent send --file <path> <label>`, or pipe them with
  `… | wsx agent send <label> -`. Options go anywhere before the first
  message word (either side of the label or `reply`'s message id); from there
  on everything is message text. A standalone `--file` (or, for `send`,
  `--workspace`) among the message words is refused rather than sent. To
  mention one literally, quote the whole message. The body is sent verbatim —
  no shell quoting or backtick escaping — and an empty body is refused.
- **Reply:** `wsx agent reply <id> <message>` (or
  `wsx agent reply --file <path> <id>`) answers the sender of message
  `<id>` wherever it lives; with no id it answers the latest message you
  received — but the newest message can change while you work, so prefer
  the explicit `<id>` from the banner. Quote a body that starts with a
  number (`wsx agent reply 561 "42 tests fail"`); a lone number with nothing
  after it is sent as text. Don't reconstruct the sender's label or
  workspace by hand.
- **Check delivery / read your mail:** `wsx agent messages` lists your inbox
  (`--sent` for what you sent, `--all` for the whole workspace) with each
  message's id, sender, recipient, size, and created/delivered times;
  `DELIVERED` reads `queued` until the dashboard has injected it, and
  `dropped` if wsx gave up on it (e.g. the target agent isn't installed) —
  a dropped message never arrived; `--id` says why.
  `wsx agent messages --id <id>` prints one message in full; add `--json`
  for parseable output. Never query wsx's sqlite database directly.
- **Wait for a reply in the same turn:** `wsx agent wait --from <label>`
  blocks until a message for you arrives and prints it (default timeout 110s;
  pass `--timeout <secs>` below your tool's own timeout, or run it in the
  background). Pass `--after <id>` with the id `send` printed, so only mail
  newer than your request counts. `wait` does not consume anything: waiting
  again without `--after` returns the same message, so chain waits with
  `--after <id of the last message you got>`. `wait` is a read, not a delivery: the dashboard still injects
  the message into your session afterwards. When that `[message #<id> …]`
  arrives for an id you already handled via `wait`, it is the same message —
  don't act on it twice. To also catch a peer that finishes without
  replying, add `--done <label>`: the wait ends when that peer reports
  `done` (or `blocked`) after your `--after` message. If you have nothing else to do, simply ending your
  turn also works: the reply is injected as your next input.
- **Add a peer:** `wsx agent send` only reaches agents already attached. To
  attach one, use `wsx agent add <kind>` (kind = claude | pi | hermes | codex | omp),
  or the `^x a` panel in the TUI. You can use this proactively — e.g. spin up a
  second `claude` to review your diff or work a parallel sub-task, then hand it
  the task with `wsx agent send <its-label> "<instructions>"`. The new agent
  shares this worktree, so scope its work to avoid overlapping edits.

**Example — a reviewer agent pinging the primary about a finding:**

```
wsx agent send claude "I reviewed the diff on this branch. The retry loop in
fetch.rs (line 88) has no upper bound — can you cap it?"
```

Because all agents in a workspace share the worktree, coordinate before making
overlapping edits to the same files — prefer messaging to hand off work.

## External editor agents

The user may open this worktree in an editor whose own AI agent (for example
magenta.nvim in neovim) shares your branch and working tree. That agent
reads a digest produced by `wsx context write` — your recap, status, peers,
recent commits, and your last message — so it already knows what you are
doing. It does not set status or recap; it reports back with
`wsx agent send <your label> "<summary>"`, which reaches you as a bare
`[message #<id>]` banner with no sender label (and so nothing to `reply` to).

Treat those messages as the user's follow-up instructions, and run
`git status` / `git diff` before assuming the tree matches your last edit.
You can inspect the same digest yourself with `wsx context show`.

## When NOT to use

- TUI customization (keybindings, themes, dashboard layout) — those live in `wsx config` keys; see README.
- Editing the wsx source code itself — this skill is about *using* wsx, not developing it.
