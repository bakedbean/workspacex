# Website Refresh Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Re-shoot every still and screencast on workspace-x.com in the starship bar theme, and add a `$ wsx --modules` section showing Lua detail bar modules and the layout editor.

**Architecture:** All imagery comes from the existing `demo/` harness: a tmux-driven TUI in the isolated `sandbox/`, rendered through headless Chrome. This work extends the harness in four ways: a starship theme default, a sandbox-only stub `gh` that feeds the published `unreviewed_prs` module, a module-install helper, and new still/clip scripts. The chosen takes then go into `site/assets/`, and `site/index.html` gains the new section.

**Tech Stack:** bash, tmux, headless Chrome (CDP via `demo/clips/shoot.mjs`), ffmpeg, Lua modules (wsx runtime), static HTML/CSS, `cwebp`.

**Spec:** `docs/superpowers/specs/2026-12-03-website-refresh-design.md`

## Global Constraints

- Every shot is produced by the harness, with `WSX_BIN=./target/debug/wsx` (build it first: `cargo build`). No hand-captured screenshots, and no VHS.
- The theme for every shot is `docs/examples/theme-starship.toml`. No stock-bar or orange shot ships.
- `demo/out/` stays gitignored. Publish a take by copying it to `site/assets/`, then `cwebp -lossless -z 9 site/assets/<name>.png -o site/assets/<name>.webp`.
- `unreviewed_prs` is the **published** module (`bakedbean/wsx-lua-modules`), not `docs/examples/modules/unreviewed_prs.lua`.
- The stub `gh` answers only the calls that module makes. Every other call (including wsx's own `gh pr view <branch>` in `src/git/forge.rs`) exits 1, the way an unauthenticated `gh` does. `gh pr view <n> --web` exits 0 and opens nothing.
- No shot may show private data, an error, an empty-module state, or "couldn't run gh".
- Site conventions in `site/README.md` hold: section heads read `$ wsx --<name>`, nothing over 21px, no text in `--fg-faint`, `.reveal` on new blocks, and the `<head>` metadata is kept.
- No product (`src/`) changes. If a shot exposes a UI bug, hand it off with `wsx workspace create workspacex --name <slug>` plus `wsx agent send`.
- Commits have no Claude attribution trailer. Commit locally; never push.

## Review Focus

1. **The stub `gh` leaking into wsx's PR polling.** wsx calls `gh pr view <branch> --json …` and `gh api …` for chips and approval gates. Those must fail, so no fake PR chip shows on the dashboard. This is pinned in Task 2's test.
2. **No local `wsx-lua-modules` checkout and no network.** The module install must fail loudly before the take, never shoot a missing-module placeholder (`[unknown: unreviewed_prs]`). This is pinned in Task 3's test.
3. **`git` / `changed_files` with no base branch set.** These show `loading…` or blank without `base_branch`. The scene must set it for each toy repo. This is pinned in Task 3's test.
4. **The new section at mobile width (≤620px):** the two stills stack, the Lua snippet scrolls sideways instead of overflowing, and the lightbox still opens for the new thumbnails. Checked in Task 7.
5. **Clip 03 missing from `site/assets/`:** the `03-modules.mp4` slot falls back to the "screencast coming soon" placeholder through the existing HEAD probe, with no broken player. Checked in Task 7.

---

### Task 1: Starship theme as the harness default, applied to every shot

**Files:**
- Modify: `demo/stills/scene.sh:31-46` (`STILL_THEME` default, `STILL_PALETTE` default)
- Modify: `demo/clips/01-hero.sh`, `demo/clips/02-parallel.sh` (call `scene_bar_theme` before `still_up`)
- Create: `demo/stills/test-scene.sh`
- Modify: `demo/Makefile` (`check` also runs `stills/test-scene.sh`)

**Interfaces:**
- Produces: `scene_bar_theme` installs `theme-starship.toml` by default. `STILL_THEME=` (empty) still skips theming, as a dev escape hatch only.

- [ ] **Step 1: Write the failing test** `demo/stills/test-scene.sh`. It sources `scene.sh` in a subshell with a temp `XDG_CONFIG_HOME`, stubs `WSX` to a function that records its args, runs `scene_bar_theme`, and asserts:
  - `$XDG_CONFIG_HOME/wsx/theme.toml` is byte-identical to `docs/examples/theme-starship.toml` (`cmp`)
  - the recorded calls include `config set bar_theme on` and `config set theme <STILL_PALETTE>`
  - `grep -q scene_bar_theme demo/clips/01-hero.sh demo/clips/02-parallel.sh` succeeds for both files

  It prints `PASS`, or `FAIL: <reason>` and exits 1.
- [ ] **Step 2: Run it:** `bash demo/stills/test-scene.sh` should print `FAIL` because the theme is still orange.
- [ ] **Step 3: Implement.** Point the `STILL_THEME` default at `theme-starship.toml`, and add `scene_bar_theme` to both clips right after their `config set` lines. Update the header comments in `scene.sh` and `dashboard-hero.sh` that say "orange".
- [ ] **Step 4: Pick the palette.** For each of `jellybeans`, `nord`, `rose-pine-moon` (see `docs/examples/theme-*.toml`), run `STILL_PALETTE=<p> make -C demo hero-still`, then view `demo/out/dashboard-hero-6.png`. Pick the one where the elsa greys and orange accents read best against the list, and make it the default `STILL_PALETTE`. Record the choice and the reason in the commit body.
- [ ] **Step 5: Run** `bash demo/stills/test-scene.sh` and `make -C demo check`. Both should PASS.
- [ ] **Step 6: Commit** `feat(demo): shoot every still and clip in the starship bar theme`

### Task 2: Sandbox stub `gh` for the published `unreviewed_prs`

**Files:**
- Create: `sandbox/bin/gh` (executable bash)
- Create: `sandbox/fixtures/gh/prs.tsv`: 4 rows, one per PR, with tab-separated columns `number, title, author, age_seconds, changed_files, additions, deletions` (exactly the module's `ROWS` jq output shape, already sorted oldest-ready first)
- Create: `sandbox/fixtures/gh/pr-<n>.txt`: one per PR, the text the module's `PROMPT` jq would produce
- Create: `sandbox/test-gh-stub.sh`
- Modify: `demo/stills/still.sh:47` (`PATH=$STILL_ROOT/sandbox/bin:$bindir:$PATH`)

**Interfaces:**
- Produces: a `gh` on the TUI's PATH that serves the fixtures; `still_up` puts it first.

Fixture content (spec: plausible PRs against the `toy-*` repos, with varied size and age). Write titles that fit the toy repos, for example `#41 Add request-id middleware` (dana, 9h, 6 files, +212 −18), `#43 Paginate /users` (sam, 1d, 3f, +88 −12), `#44 Cache token lookups` (lee, 2d, 11f, +403 −97), `#46 Fix CORS preflight on /login` (ari, 3h, 1f, +9 −2). Author handles are generic first names: no real people, no companies.

Dispatch rules:
- `api graphql …` where some arg contains `review:none`: `cat prs.tsv`, exit 0.
- `pr view <n> --web`: exit 0, no output.
- `pr view <n> --json …` where `pr-<n>.txt` exists: `cat` it, exit 0.
- Anything else: `echo "To get started with GitHub CLI, please run:  gh auth login" >&2; exit 1`.

- [ ] **Step 1: Write the failing test** `sandbox/test-gh-stub.sh`. It asserts:
  - `gh api graphql -F 'q=repo:{owner}/{repo} is:pr is:open review:none draft:false sort:created-asc' -F n=50 -f query=x --jq x` prints 4 lines, each matching `^[0-9]+\t[^\t]*\t[^\t]*\t-?[0-9]+\t[0-9]+\t[0-9]+\t[0-9]+$`
  - `gh pr view 41 --json number,title --jq x` exits 0, and its output contains `#41`
  - `gh pr view 41 --web` exits 0 with empty stdout
  - **Review Focus 1:** `gh pr view bakedbean/some-branch --json number,state` exits 1 with empty stdout; `gh api repos/x/y/rules/branches/main` exits 1
  - `gh pr view 999 --json number` exits 1
- [ ] **Step 2: Run** `bash sandbox/test-gh-stub.sh`. It should FAIL because the stub doesn't exist yet.
- [ ] **Step 3: Implement** `sandbox/bin/gh`, the fixtures, and the `still.sh` PATH change. The stub finds its fixtures relative to `$(dirname "$0")/../fixtures/gh`.
- [ ] **Step 4: Run** `bash sandbox/test-gh-stub.sh`. It should print `PASS`.
- [ ] **Step 5: Commit** `feat(sandbox): stub gh serving canned unreviewed PRs to the demo`

### Task 3: Modules, base branches and planted TODOs in the scene

**Files:**
- Modify: `sandbox/gen-repos.sh` (plant 2–3 `TODO`/`FIXME` comments per toy repo, in the existing heredocs)
- Modify: `sandbox/test-gen-repos.sh` (assert them)
- Modify: `demo/stills/scene.sh`: add `scene_modules` and `scene_base_branches`
- Modify: `demo/stills/test-scene.sh` (cover both)

**Interfaces:**
- Produces:
  - `scene_modules`: copies `docs/examples/modules/{todos,repo_overview}.lua` and `unreviewed_prs.lua` into `$XDG_CONFIG_HOME/wsx/modules/`. It looks for `unreviewed_prs.lua` in `$WSX_LUA_MODULES` (a dir) first. Otherwise it runs `git clone --depth 1 https://github.com/bakedbean/wsx-lua-modules "$WSX_SANDBOX_ROOT/wsx-lua-modules"`. If neither yields the file, it prints `scene: unreviewed_prs.lua not found (set WSX_LUA_MODULES or allow network)` to stderr and returns 1.
  - `scene_base_branches`: for each of `toy-api toy-cli toy-web`, sets the repo's base branch to the toy repos' default branch through wsx's repo settings CLI (find the exact `wsx` subcommand with `wsx --help` / `wsx repo --help`).

- [ ] **Step 1: Extend the tests.**
  - `test-gen-repos.sh`: `git -C "$tmp/toy-api" grep -c -E 'TODO|FIXME'` reports ≥2 matches, and the same for `toy-cli` and `toy-web`.
  - `test-scene.sh`:
    - with `WSX_LUA_MODULES` pointing at a temp dir holding a dummy `unreviewed_prs.lua`, `scene_modules` leaves all three files in the modules dir
    - **Review Focus 2:** with `WSX_LUA_MODULES` pointing at an empty dir and `git` stubbed to fail, `scene_modules` returns non-zero, and stderr contains `unreviewed_prs.lua not found`
    - **Review Focus 3:** `scene_base_branches` makes the recorded `WSX` calls set a base branch for all three repos
- [ ] **Step 2: Run** both tests. They should FAIL.
- [ ] **Step 3: Implement** the planted comments and both helpers. Keep the existing `BUG:` markers and `test-gen-repos.sh` assertions intact.
- [ ] **Step 4: Run** `bash sandbox/test-gen-repos.sh && bash demo/stills/test-scene.sh && bash sandbox/test-bootstrap.sh`. All should print PASS.
- [ ] **Step 5: Commit** `feat(demo): install detail bar modules and base branches in the scene`

### Task 4: New stills — widget dashboard, layout editor, focus view, diff viewer

**Files:**
- Create: `demo/stills/modules.sh`
- Modify: `demo/stills/dashboard-hero.sh` (add the focus-view and diff-viewer takes after the existing drawer takes)
- Modify: `demo/Makefile` (new target `modules-still`, plus a `.PHONY` entry)

**Interfaces:**
- Consumes: `scene_bar_theme` (Task 1), the stub `gh` (Task 2), `scene_modules` and `scene_base_branches` (Task 3), and `ws`, `recap`, `status`, `scene_background_workspaces`, `scene_tags` and the `still_*` helpers (existing).
- Produces these takes in `demo/out/`:
  - `modules-widgets-N.png`: the dashboard with a two-row detail bar. Row 1: `session_summary`, `recent_chat`, `unreviewed_prs`. Row 2: `git`, `changed_files`, `todos`, `agents`. Then the same with `unreviewed_prs` focused (Tab), so its selected line and key hints show.
  - `modules-editor-N.png`: `b` open with the module menu (`a`) over a container, custom modules listed beside the built-ins.
  - `modules-repobar-N.png`: a repo header selected with `repo_overview` in its bar.
  - `dashboard-focus-N.png`: `f` on toy-api.
  - `dashboard-diff-N.png`: `c`, then `→`, then `enter` on a file, so the diff viewer shows.

- [ ] **Step 1: Write `modules.sh`** following the structure of `dashboard-hero.sh`: source `env.sh`, `scene.sh` and `still.sh`; call `scene_bar_theme`, `scene_modules` and `scene_base_branches`; stage `scene_background_workspaces` and `scene_tags`; set the layout with `"$WSX" config set detail_bar_config '{"height":{"percent":55,"max_rows":26},"rows":[[["session_summary"],["recent_chat"],["unreviewed_prs"]],[["git"],["changed_files"],["todos"],["agents"]]]}'`; set the toy-api header bar with the repo-scoped `repo_bar_config` (`{"containers":[["repo_overview"]]}`), the same JSON the `s` drawer writes; `still_up 200 48`. Take several shots of each view at intervals, as `dashboard-hero.sh` does. Honor `STAGE_ONLY`.
- [ ] **Step 2: Add the focus and diff takes** to the end of `dashboard-hero.sh`.
- [ ] **Step 3: Run** `WSX_BIN=./target/debug/wsx make -C demo modules-still` and `WSX_BIN=./target/debug/wsx make -C demo hero-still`. Expected: every listed `*-N.png` exists, and `make -C demo clean` runs between them.
- [ ] **Step 4: Inspect each take** with the Read tool on the PNG. Reject and re-shoot any take that shows `[unknown:`, `couldn't run gh`, `loading…`, an empty module, a red footer notice or a stock bar. Fix the cause in the script, not by cherry-picking a lucky frame.
- [ ] **Step 5: Run** `bash -n demo/stills/modules.sh && make -C demo check`. It should PASS.
- [ ] **Step 6: Commit** `feat(demo): stills for the widget detail bar, layout editor, focus view and diff viewer`

### Task 5: Clip 03 — interactive module to workspace, then live layout edit

**Files:**
- Create: `demo/clips/03-modules.sh`
- Modify: `demo/Makefile` (target `modules`; `clips: hero parallel modules`)

**Interfaces:**
- Consumes: Task 1–3 helpers, and `record.sh` (`rec_caption`, `rec_speed`, `rec_wait`, `rec_type`).
- Produces: `demo/out/03-modules.mp4`, with its capture in `demo/out/rec-03-modules/`.

Beats and captions, each issued with `rec_caption` on its beat:
1. The dashboard with the widget bar from Task 4: "detail bar modules — built-ins and your own Lua, side by side"
2. Tab focuses `unreviewed_prs`, then `j` `j`: "interactive modules take the keyboard: pick a PR"
3. Enter creates `pr-<n>`, tagged `review`. `rec_wait` on the new row, then on the agent's one-line "have the context" reply in `recent_chat` (the published module's HOLD prompt): "Enter starts a review workspace; the agent loads the PR and waits for you"
4. `esc`, `b`, `a`, pick `todos` (or another module not yet placed), Enter, `esc`. The bar updates live: "b opens the layout editor: add, arrange, resize — saved as you go"
5. Hold 2s on the result.

- [ ] **Step 1: Write `03-modules.sh`** on the pattern of `02-parallel.sh`. Gate progress with `rec_wait` regexes on the screen, never with bare sleeps longer than 2s. `rec_speed 3` while the agent boots.
- [ ] **Step 2: Run** `WSX_BIN=./target/debug/wsx make -C demo modules`. Expected: `demo/out/03-modules.mp4` exists, is 1920×1080 (`ffprobe -v error -show_entries stream=width,height -of csv=p=0`), and runs 40–80s.
- [ ] **Step 3: Watch it.** Extract frames at each beat (`ffmpeg -ss <t> -i … -frames:v 1 /tmp/…png`) and Read them. Every beat must show its caption and the expected screen. There must be no error state, and the agent must never run `gh pr checkout`.
- [ ] **Step 4: Commit** `feat(demo): clip 03 — an interactive module starts a workspace, then the layout editor`

### Task 6: Shoot and publish every asset

**Files:**
- Replace: `site/assets/dashboard-hero.{png,webp}`, `site/assets/agent-chat.{png,webp}`, `site/assets/01-hero.mp4`, `site/assets/02-parallel.mp4`
- Create: `site/assets/{modules-widgets,modules-editor,dashboard-focus,dashboard-diff,dashboard-drawer}.{png,webp}`, `site/assets/03-modules.mp4`
- Delete: `site/assets/*-orange.{png,webp}`
- Maybe replace: `site/assets/og-cover.png`, if it shows the old UI (1200×630, cropped from the new hero take)

- [ ] **Step 1: Run** `make -C demo clean`, then `WSX_BIN=./target/debug/wsx make -C demo hero-still agent-chat-still modules-still clips`, with `make -C demo clean` between each target, as the existing targets expect.
- [ ] **Step 2: Choose takes.** Read each candidate PNG and pick the one with the most life: spinners, a `?`, diffs, filled recaps. Apply Task 4 Step 4's rejection rules.
- [ ] **Step 3: Copy and encode** each pick into `site/assets/` (lossless cwebp). Record each pick's `width`×`height` (`sips -g pixelWidth -g pixelHeight`) for Task 7.
- [ ] **Step 4: Verify** with `ls site/assets`: no `*-orange*` files; every file listed above exists; each mp4 is 1920×1080.
- [ ] **Step 5: Commit** `feat(site): re-shoot every still and screencast in the starship theme`, with the source take of each asset in the commit body.

### Task 7: Page markup and copy

**Files:**
- Modify: `site/index.html`, `site/site.css`

**Interfaces:**
- Consumes: the asset names and dimensions from Task 6.

- [ ] **Step 1: Hero.** Update the hero still's `width`/`height`, alt text and figcaption to the new take. Rewrite the thumbnail row: remove the orange label; the three thumbnails become `dashboard-focus` ("repo focus view"), `dashboard-diff` ("side panel · diff viewer") and `dashboard-drawer` ("bottom drawer · hide by tag"). Each has a `data-caption` and alt text in the page's existing voice. The label above them reads as a one-line intro to "more views", not a theme note.
- [ ] **Step 2: `#features`.** Add two `.prop` rows after "one scannable view":
  - `▦` violet, **lua modules**: "Write detail bar widgets in a few lines of Lua. Modules can be interactive: pick a line, press Enter, start a workspace."
  - `▥` blue, **your own dashboard**: "Press b to arrange modules into rows and columns, per repo or globally, and drag to resize."

  Refresh stale copy elsewhere in the list: mention the side panel and diff viewer in "one scannable view".
- [ ] **Step 3: `#modules`.** Insert a new section between `#features` and `#how`, with its own `<hr class="divider" />`. It holds:
  - `.sec-head`: `$ wsx --modules`, note "built-in and user-defined widgets for the detail bar"
  - a full-width `figure.still.term` with `modules-widgets`
  - a two-column grid: `modules-editor` figure | a `pre.lua` code block with a ≈15-line module (adapted from the `branch_age` example in `docs/book/src/dashboard/custom-modules.md`)
  - a line linking `docs/dashboard/custom-modules.html` and `https://github.com/bakedbean/wsx-lua-modules`
  - a single `.casts`-style slot for `03-modules.mp4`, captioned `03 · pick a PR in a module, start a review workspace, rearrange the bar`

  Add `#modules` to the nav (between Features and Docs) and to the footer's Product column.
- [ ] **Step 4: `#see`.** Update the agent-chat still's dimensions and alt text, plus captions on clips 01 and 02 where the content changed.
- [ ] **Step 5: CSS.** Style the `.mod-grid` two-column grid, which collapses to one column under 860px. Style `pre.lua`: `--bg-1` surface, `--rule` border, JetBrains Mono 13px, `overflow-x: auto`, and token colours from the existing `--c-*` / `--accent` tokens only. Add nothing new to `:root`.
- [ ] **Step 6: Verify in a browser.** Serve with `python3 -m http.server -d site 8765`. With Playwright at 1440×900 and 390×844:
  - screenshot every section
  - click each thumbnail: the lightbox opens with the right image and caption
  - all three videos load (the probe succeeds)
  - **Review Focus 4:** at 390px the two stills stack and the snippet scrolls without widening the page (`document.documentElement.scrollWidth === 390`)
  - **Review Focus 5:** temporarily rename `03-modules.mp4`; the slot shows the placeholder; rename it back

  Check the console for errors.
- [ ] **Step 7: Commit** `feat(site): a modules section and refreshed copy for the current UI`

### Task 8: Docs for the harness and the site

**Files:**
- Modify: `site/README.md`: the asset list (new files, orange removed, make targets), page structure (add `#modules` as step 4 and renumber), and the theme note (every shot uses starship)
- Modify: `demo/README.md`: clip 03 and the new stills in their tables; the theme default is now starship; the stub `gh` and `WSX_LUA_MODULES` in Prerequisites/Isolation; the new tests under Customizing → Tests
- Modify: `sandbox/README.md`, if it lists `sandbox/` contents (add `bin/gh` and `fixtures/`)

- [ ] **Step 1: Update** all three files.
- [ ] **Step 2: Verify** with `grep -n orange site/README.md demo/README.md`. The only remaining hits should describe `theme-orange.toml` as an available example theme. Every `make -C demo <target>` named in the READMEs should exist in `demo/Makefile` (`grep`).
- [ ] **Step 3: Commit** `docs: document the modules stills, clip 03 and the stub gh`
