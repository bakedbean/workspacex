# wsx mobile: detail modules under the workspace list

## Intent
The dashboard's detail bar (session summary, git, changed files, processes, Lua modules, …) is
not on `wsx mobile` at all. Show the selected workspace's modules on the repo's workspace screen,
below every workspace, one after another in a single column: a phone has no room for side-by-side
containers.

## Goals
- The modules the dashboard's workspace bar would show (the same `[detail_bar]` layout, per repo
  override included), read in row order and stacked vertically.
- Each container keeps its boxed look: rounded dim border, title in the top border, a divider
  row before each further module in the same container.
- Each box takes its content's height: the page scrolls, not the box.
- Works with no dashboard running: everything is read straight from git, the transcript, `lsof`
  and the store, like the rest of `wsx mobile`.

## Non-goals
- The reply row, pinned commands and header strip (the chat screen covers those).
- Module focus and actions, column drag, the repo header's bar.

## Design
- **Data.** `mobile::detail` owns a `DetailData` for one workspace: store repo and workspace,
  recap, a `WorkspaceEvents` tailed incrementally from the primary agent's transcript, procs,
  subagents, git status, diff, ahead count, commits and changed files, PR lifecycle/number from
  the scm cache, siblings for modules that read them. A background tokio task refreshes it on the
  mobile tick for the selected workspace only (git and `lsof` run off the UI loop); the result
  replaces the shown data when it is still for the selected workspace.
- **Events.** The tail-batch bookkeeping in `app::background::tail_instance_events` moves into
  `activity::apply_tail_update`, shared by the dashboard and mobile.
- **Status.** Mobile has no PTY to classify, so the module `Status` comes from the reported state
  (blocked → question, working/busy → thinking, waiting → waiting, done → complete, else idle).
- **Registry.** Built-ins plus user Lua modules from the modules dir, polled on the tick.
- **Rendering.** `ui::dashboard::detail::render_stacked` draws every non-empty container as a box
  at its natural height into an off-screen buffer of the given width. Mobile renders its whole
  page (rows, then a blank line, then the boxes) into one buffer and shows a line-scrolled window
  of it, so boxes scroll smoothly past the top.
- **Interaction.** Swipe/wheel scrolls the page by lines (it used to move the cursor). Arrow keys
  still move the cursor and keep it on screen. Tapping a workspace selects it, so its modules show
  below; tapping the selected one opens its chat. Headers still fold on tap; digits and Enter
  still open.
