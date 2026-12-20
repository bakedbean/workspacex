---
name: handoff
description: Use in a finished wsx workspace (PR merged, work wrapping up) to continue the same feature or epic in a fresh workspace. Takes an optional implementation request; if omitted, asks the user for one. A leading host name (`/handoff mini`, `/handoff mini add a flag`) creates it on that machine instead. Creates a same-repo workspace, briefs its agent with a summary of this session's context, and forwards the request as its task.
---

# handoff

Continue the current feature/epic in a **new workspace with fresh context**.
You (the agent invoking this skill) are the outgoing agent: you know what was
built, decided, and left open. Your job is to create the next workspace, write
that knowledge into a brief its agent can start from, and hand off. You do
**not** work in the new workspace yourself.

Use this instead of starting a new branch in the current worktree — branching
in place piles unrelated history into one session and confuses the dashboard.

## Argument

Everything after `/handoff` is the user's **implementation request** for the
new workspace — free text, e.g.
`/handoff add a --json flag to widgets list and document it`.

If the first word is a configured host, the new workspace goes on **that
machine** and the rest is the request: `/handoff mini`,
`/handoff mini add a --json flag`. Configured hosts are the left-hand sides of:

```
wsx config get shared_hosts      # name=ssh-destination, one per line
```

A request can happen to start with a host's name ("mini player needs a seek
bar"). If reading it as a host leaves a request that makes no sense, or a lone
word could be either an unlisted host or a request, ask which was meant.

If the user clearly names a host that isn't listed, stop and say so
(`wsx config edit shared_hosts` adds one); never fall back to a local
workspace. With a host, follow the steps below with the changes in
[On another host](#on-another-host).

The `handoff` pinned chip submits `/handoff` with no argument. When the
argument is empty or only a host, **ask the user** before starting the
steps:

> What should the new workspace implement? (Reply `defer` to decide there.)

Wait for the answer. If it is `defer` (or an equivalent), the new agent's task
is to await the user's request; otherwise the answer *is* the task.

## Steps

1. **Confirm you are in a wsx workspace.** Verify `$WSX_WORKSPACE_ID` is set,
   or that the cwd is under `~/.local/state/wsx/worktrees/`. If neither holds,
   stop and tell the user this skill must run inside a wsx workspace.

2. **Resolve the request** — from the argument, or by asking (see above).

3. **Resolve the repo and current slug** from wsx, not from the filesystem:

   ```
   wsx context show | head -1        # "# wsx workspace: <repo>/<slug>"
   ```

   Renaming a workspace changes its slug and branch but **not** its worktree
   directory, so the path's trailing component and the branch name can both
   be stale. If in doubt, match the cwd against the path column of
   `wsx workspace list <repo>`.

4. **Pick a slug for the new workspace**: a 2-4 word kebab-case summary of the
   request (`add-json-list-flag`), or of the epic with a continuation hint
   (`bar-themes-followup`) when the request was deferred. Pass the bare slug —
   wsx prepends the repo's `branch_prefix`. Never reuse the current slug.

5. **Create the workspace** for the **same repo**, as the next part of
   this workspace's series:

   ```
   wsx workspace create <repo> --name <new-slug> --continues <current-slug>
   ```

   `<current-slug>` is the slug from step 3. `--continues` joins the new
   workspace to this one's series (starting one if this workspace isn't in
   one yet), so the dashboard can show it as "part N" of the feature.

   Do not pass `--yolo` or `--agent`; the new workspace inherits this one's
   yolo mode and agent kind.

   If `create` fails, stop and report — do not send a brief. On a slug
   collision pick a different slug and retry; never brief a workspace you did
   not just create, even if one with that name exists. A setup-script warning
   after a successful create is worth relaying to the user but does not block
   the handoff.

5b. **Name the series if it has none.** If the create report says
   `no title yet`, or `wsx series show --json` has `"title": null`, pick a 2–5 word name for the *feature*
   the chain is building, drawn from this session. Name the feature, not
   this slice: `Focus view declutter`, not `One diff bar per commit`. Then:

   ```
   wsx series title --workspace <repo>/<current-slug> "<name>"
   ```

   Tell the user the title you chose so they can rename it.

6. **Gather the handoff context.** Pull from your own session memory first —
   that is the whole point of this skill — and check it against the repo:

   ```
   wsx recap show
   git log --oneline -15               # what this workspace shipped
   gh pr list --state all --head "$(git branch --show-current)"
   ```

   If `gh` is missing or errors, the PR state is *unknown* — say so in the
   brief rather than asserting "merged". A non-empty `git log main..HEAD` does
   not mean unmerged either (squash merges, stale local `main`).

   Distil, do not dump. The new agent shares the repo and can read code; it
   cannot read your conversation. Capture what is *not* in the repo:
   decisions and their reasons, approaches tried and rejected, gotchas hit,
   follow-ups noted but not done, and the file:line pointers that anchor it.

7. **Send the brief** to the new workspace's primary agent:

   ```
   wsx agent send --workspace <repo>/<new-slug> primary - <<'EOF'
   <brief>
   EOF
   ```

   The trailing `-` reads the body from stdin, and the quoted heredoc
   (`<<'EOF'`) passes it through verbatim — the user's request and your
   pointers may contain `$`, backticks, or quotes that a double-quoted
   argument would mangle or execute. (`--file <path>` works too.)

   Use the wsx skill's brief format. The brief is the new agent's *only*
   context — write it so it still makes sense if this session were deleted:

   ```
   TASK:        the user's request verbatim, plus what done looks like.
                If deferred: "Await the user's implementation request. Do NOT
                start implementing. Acknowledge this brief, summarize the
                inherited context to the user in a few lines, set
                `wsx status set blocked --message 'awaiting your request'`,
                and wait. Once the request arrives, rename the workspace to
                match it (`wsx workspace rename <repo> <new-slug> <slug>`)
                and set the recap goal from it."
   WHY:         the epic this continues and where it stands (PR #s, merged
                or not, what remains). `wsx series show` lists the parts
                so far; cite "part N of <title>" so the new agent can name
                it in its PR.
   CONTEXT:     summary of the previous workspace — decisions + reasons,
                rejected approaches, gotchas, file:line pointers, follow-ups
                already identified. Note the previous workspace as
                <repo>/<slug> so the agent can name its lineage in PRs.
   CONSTRAINTS: patterns to follow (path:line), things not to touch, merge
                ordering, anything the user has asked for before that still
                applies.
   START:       the first concrete step.
   ```

   `agent send` *queues* the brief and prints `queued message #<id> …`; the
   dashboard delivers it when the new agent's session is up
   (`wsx agent messages --sent` shows `DELIVERED` once it has). If it warns that no `wsx` dashboard is running, tell
   the user to open `wsx` — until then the brief sits undelivered. If `send`
   itself fails, fix and resend to the workspace you created; do not mark this
   workspace done until the brief is queued.

8. **Close out here.** Tell the user the brief is queued for
   `<repo>/<new-slug>` and what its agent will do once it starts (work the
   request, or wait for one). Set this workspace's status:

   ```
   wsx status set done --message "handed off to <repo>/<new-slug>"
   ```

   Mention that this workspace can be archived with
   `wsx workspace archive <repo> <slug>` — but do not archive it yourself.

## On another host

Same steps, with `--host <host>` on both commands:

```
wsx workspace create <repo> --name <new-slug> --host <host>
wsx agent send --workspace <repo>/<new-slug> --host <host> primary - <<'EOF'
<brief>
EOF
```

What differs:

- **Check for unpushed work before creating.** The host only has what is
  pushed. Run `git status --short` and `git log --oneline @{u}..` (no upstream:
  the branch was never pushed, or was deleted after its merge). If the request
  depends on uncommitted or unpushed work, tell the user and ask before pushing
  anything.
- **Say which code the new agent must start from.** It starts from the host's
  copy of the base branch, which can be behind. When the request builds on
  recent work, name the PR and a file or symbol it added, and make the brief's
  START: run `git fetch`, check that it is there, and if not rebase onto the
  up-to-date base (merged work) or onto the named branch (unmerged work). If
  neither has it, stop and tell the user.
- **No series.** Leave out `--continues` and skip step 5b. Put the earlier
  parts and their PR links in the brief's WHY.
- **`create` can take minutes.** It returns once the setup script has run and
  the agents are up, and gives up by itself after about 15 minutes. Run it in
  the background and wait for it to finish.
- **A failed `create` or `send` may have half worked.** Before retrying a
  create, run `ssh <destination> "sh -lc 'wsx workspace list'"`. If your slug is
  there, report it to the user instead of creating a second one; do not brief
  or archive it without asking. Before resending a brief whose send timed out
  or was cut off, check `ssh <destination> "sh -lc 'wsx agent list --workspace
  <repo>/<new-slug>'"` for an agent already working on it.
- **Repo name.** Repos are registered per machine. If the host has no such
  repo, `create` lists the ones it does have. When one is plainly this repo
  under another name, use that name in both commands; otherwise ask the user.
- **`the workspace exists, but its agents didn't start`** is a warning, not a
  failed create. Send the brief anyway and relay the reason: it is delivered
  once a dashboard runs *on the host*.
- **Nothing on this machine is reachable.** Use repo-relative paths in the
  brief, and paste in what lives only here (scratch files, logs).
- **No replies.** The new agent can't use `wsx agent reply` to reach you, and
  `wsx agent messages --sent` doesn't list this brief.
- **Closing out.** Name the host in the status: `"handed off to
  <repo>/<new-slug> on <host>"`. Tell the user they can attach by pressing `H`
  on the dashboard and picking the host.

## Example

User fires the chip; you ask; they reply
`add a --json flag to widgets list and document it`.

```
wsx workspace create backend --name add-json-list-flag --continues tsv-list-output
wsx series title --workspace backend/tsv-list-output "CLI list output formats"
wsx agent send --workspace backend/add-json-list-flag primary - <<'EOF'
TASK: Add a --json flag to `widgets list` emitting one object per widget
(id, name, qty, created_at), and document it in docs/cli/widgets.md. Done
when the flag, a test for the JSON shape, and the docs are in and a PR is
open.
WHY: Continues the CLI-output epic from backend/tsv-list-output (PR #361,
merged). TSV shipped first; JSON was deferred to keep that PR small.
CONTEXT: The TSV writer is src/cli/widgets.rs:140-188 — add a sibling
formatter rather than branching inside it; we tried a single fn with a mode
enum and it read worse. Field names come from Widget::FIELDS
(src/model/widget.rs:22); reuse them, do not invent new spellings. Gotcha:
`widgets list --repo X` filters BEFORE formatting — keep that order.
CONSTRAINTS: Don't change the default (TSV) output; scripts depend on it.
Follow the arg pattern at src/cli/mod.rs:210 for the new flag.
START: read src/cli/widgets.rs:140-188, then the test module below it.
EOF
wsx status set done --message "handed off to backend/add-json-list-flag"
```

## Notes

- `wsx workspace create` from inside a workspace inherits yolo mode and agent
  kind — do not pass those flags.
- `wsx agent send` is asynchronous; the new agent receives the brief once its
  session is up, tagged `[message #<id> from <repo>/<slug> <label>; …]`, and
  can answer you with `wsx agent reply <id> <message>`. `wsx workspace
  create --prompt <text>` is the same queue in one step; this skill keeps the
  two commands separate so a failed create is never followed by a brief.
- Do not `cd` into the new worktree or start the work there yourself. Create,
  brief, hand off, return.
