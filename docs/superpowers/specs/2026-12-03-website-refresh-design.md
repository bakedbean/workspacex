# Website refresh: themed re-shoot and a modules section

## Intent

workspace-x.com (`site/`) was last re-shot in #428 (0.1.6). Roughly 80 PRs
have landed since, and the page shows none of the headline additions:
user-defined, interactive Lua detail bar modules (#499, #500, #508) and the
`b` layout editor that turns the detail bar into a configurable dashboard of
widgets (#497, #503, #504, #505). The goal is for the site to be the best
possible representation of the product as it is today.

## Goals

- Re-shoot **every** still and screencast on the current UI.
- Every shot wears the **starship bar theme** (`docs/examples/theme-starship.toml`).
  The themed look is the product's presented default; no stock-bar shots remain.
- Add a `$ wsx --modules` section that puts Lua modules and the layout editor
  front and centre.
- Fold other visible changes since #428 into the re-shoot (status tally header,
  striped rows, side panel / diff viewer, repo focus view, subagents in the
  detail bar) where they naturally appear.

## Non-goals

- No separate "themes" section: theming is shown by every shot wearing a theme,
  not described.
- No changes to the product itself. If a shot exposes a UI bug, note it and
  hand it off to its own workspace; don't fix it on this branch.
- No new site design system, fonts, or build step.

## Anti-goals

- Shots that show the user's private data (real ccusage spend, real Stripe or
  ElloCharlie data, real GitHub PRs).
- Fake data that could read as a real company's records (no Stripe-branded
  fake payments).
- Shots where a module shows an error, empty, or "couldn't run gh" state.

## Constraints

- Shots are produced only by the reproducible harness in `demo/` (tmux +
  headless Chrome over the isolated `sandbox/`). No hand-captured screenshots.
  Run with `WSX_BIN=./target/debug/wsx`. VHS doesn't work on this machine.
- Everything in `demo/out/` stays gitignored. Chosen takes are copied to
  `site/assets/`, and their webp is re-encoded losslessly
  (`cwebp -lossless -z 9`).
- The site conventions in `site/README.md` hold: section heads read as
  commands, small dense type, no text in `--fg-faint`, `.reveal` usage, and
  head metadata kept.
- The sandbox has no `gh` login and no API keys.
- wsx itself shells out to `gh` for PR status (`src/git/forge.rs`). A stub
  `gh` on the sandbox PATH is therefore seen by wsx too: it must answer the
  module calls and otherwise behave like an unauthenticated `gh` (non-zero
  exit), unless we deliberately choose to feed PR chips.

## Approaches

Considered:

1. **Re-shoot only, same layout.** Swap every asset, add two `.prop` rows,
   and repurpose the thumbnails. Cheapest, but modules stay a thumbnail and a
   sentence.
2. **Add a `$ wsx --modules` section between `#features` and `#how`**: a
   large widget-dashboard still, a layout-editor still, a short Lua snippet,
   and a new screencast 03 of the interactive flow. *(Chosen.)*
3. **Option 2 with the two existing screencasts replaced** by denser new
   ones. This loses the agent-to-agent clip, which is still the core pitch.

The user picked **2**.

Module content: the user picked a **mix**. Built-in modules and the in-repo
examples, run honestly against the sandbox repos, carry the stills. One
stubbed `unreviewed_prs` demonstrates the interactive "Enter creates a
workspace" flow.

## Decided

- **Theme:** `theme-starship.toml` becomes the default `STILL_THEME` in
  `demo/stills/scene.sh`, replacing orange. The palette pairing is the
  builder's call (see below). The `STILL_THEME=` (stock) escape hatch can
  stay in the harness, but no stock shot ships.
- **Page structure** (new section in **bold**):
  1. nav
  2. hero: h1, prompts, CTAs, **themed** dashboard hero still, thumbnail row
  3. `#features`, with new `.prop` rows for *Lua modules* and *widget
     dashboard / layout editor*, and existing copy refreshed where it's stale
  4. **`#modules` — `$ wsx --modules`**
     - a large still: a multi-row detail bar built from widgets (built-ins
       such as `session_summary`, `recent_chat`, `git`, `agents` and
       `changed_files`, plus example modules such as `todos` and the stubbed
       `unreviewed_prs`)
     - a still: the `b` layout editor with the module menu open, custom modules
       listed beside the built-ins
     - a short Lua snippet (≈15 lines, based on the `branch_age` example in
       `docs/book/src/dashboard/custom-modules.md`), with links to that doc
       page and to github.com/bakedbean/wsx-lua-modules (confirm the URL)
     - screencast **03**: Tab into `unreviewed_prs`, `j`/`k`, Enter creates the
       `pr-<n>` workspace tagged `review` and its agent comes up waiting for
       direction; then `b` adds a module live and the bar updates
  5. `#how` quickstart (unchanged apart from copy that has gone stale)
  6. `#see`: the themed attached-view still, then screencasts 01 and 02,
     re-recorded themed
  7. cta, footer
- **Thumbnails under the hero:** no longer "the same views in another theme".
  They show other current views, all themed: the side panel's diff viewer,
  the repo focus view, and the bottom drawer (or the repo header bar). The
  label is rewritten to suit.
- **`unreviewed_prs` is the published module** from
  github.com/bakedbean/wsx-lua-modules (`unreviewed_prs.lua`), not the in-repo
  example. It matches the repo the section links to, and its new workspace's
  agent waits for direction, so clip 03 shows the agent come up ready and moves
  straight on to the `b` segment — no fake PR is ever checked out on camera.
- **Stub `gh`:** a sandbox-only script on the PATH that the TUI's tmux server
  sees. It returns canned data for exactly the calls the published
  `unreviewed_prs.lua` makes (its `gh api graphql` search and `gh pr view
  --json …` for the Enter prompt), with 3–5 plausible PRs against the
  synthetic `toy-*` repos, varied file counts, `+X −Y` and ages. It also
  answers `gh run list` if `ci_status` is used. Every other call exits
  non-zero like an unauthenticated `gh`. `gh pr view --web` (`o`) must not
  open a browser.
- **Modules in the sandbox:** the bootstrap or scene copies the chosen
  modules (in-repo examples from `docs/examples/modules/`, `unreviewed_prs`
  from wsx-lua-modules) into the sandbox's
  `$XDG_CONFIG_HOME/wsx/modules/`, and sets the layout with
  `wsx config set detail_bar_config '{"rows": …}'`.

## Calls made during review

- `github.com/bakedbean/wsx-lua-modules` is public and correct.
- The harness gets `unreviewed_prs.lua` from a `WSX_LUA_MODULES` directory
  (a local checkout), falling back to a shallow clone of the public repo into
  the sandbox, so takes are reproducible without a local checkout.
- Clips 01 and 02 don't call `scene_bar_theme` today; they must, so they
  record themed.
- `todos` finds nothing in the toy repos, so plant a few TODO/FIXME comments
  in the sandbox (via `sandbox/gen-repos.sh`, keeping its tests green) so the
  widget still never shows an empty module.

## Left to the builder

- Palette pairing for the starship theme (`STILL_PALETTE`). Pick whichever
  base palette makes the elsa greys and orange accents read best.
- Exact module mix and row layout for the widget still, and which repo gets a
  repo header bar (`repo_overview`) if it's shown.
- Which views fill the three thumbnails, chosen from takes that look best.
- New harness entry points: e.g. `make -C demo modules-still`,
  `make -C demo modules` (clip 03), and helpers in `scene.sh`. Follow the
  existing structure of `demo/stills/*.sh` and `demo/clips/0N-*.sh`.
- Terminal size per shot. The stills are 166×36 today; the widget still may
  want more rows so a two-row bar has room.
- Updating `site/README.md` (asset list, page structure) and `demo/README.md`
  (new stills and clip, the stub `gh`, the theme default).
- Alt text and figcaptions in the page's existing voice.
- Refreshing `og-cover.png` if it shows the old UI.

## Done when

- Every image and video on the page is a fresh, themed take from the harness,
  and the harness can reproduce each one with a documented `make` target.
- `#modules` is live with both stills, the snippet, and clip 03.
- No shot shows private data, an error state, or a stock-themed bar.
- The page passes a visual check at desktop and mobile widths (the lightbox,
  the videos and the new section's layout).
- The work is split into logical commits (harness, then assets, then site
  copy and markup, then READMEs), committed locally and not pushed.
