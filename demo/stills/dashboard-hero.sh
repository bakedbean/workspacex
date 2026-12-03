#!/usr/bin/env bash
# Stage a "dashboard under load" scene in the sandbox and screenshot it.
#
# Builds on an already-provisioned sandbox (sandbox/bootstrap.sh). Everything is
# seeded from the CLI before the TUI launches — workspaces are created with
# --prompt so the queued starter message makes the dashboard spawn every agent
# in the background on its first ticks, no per-row attach choreography needed:
#
#   - three repos (toy-api / toy-cli / toy-web), three workspaces each
#   - toy-api/security-review runs Claude AND Codex; toy-cli/close-file-handle
#     is Codex-primary — so the agent strip shows more than one harness
#   - most workspaces carry a goal / state / next recap, which renders inline
#     in the row and in the detail bar for the selected row
#   - one agent is told to ask a question (the `?` status), one finishes at
#     once (`✓`), the rest are mid-task (spinner)
#   - rows carry workspace tags, and three `#parked` workspaces fold into
#     hidden-group rows under toy-api and toy-web
#   - the last takes open the F hide-rules picker in the bottom drawer
#     (dashboard-drawer-N.png), the repo focus view (dashboard-focus-N.png)
#     and the side panel's diff viewer (dashboard-diff-N.png)
#
# The bars wear the starship example bar theme (scene.sh picks the palette);
# STILL_THEME=<file> shoots another theme.toml, STILL_THEME= the stock bars.
#
# Needs tmux and Chrome/Chromium (CHROME_BIN to override the lookup).
#
# Usage: demo/stills/dashboard-hero.sh          # after sandbox/bootstrap.sh
#        WSX_BIN=./target/debug/wsx demo/stills/dashboard-hero.sh
#        STILL_THEME=~/.config/wsx/theme.toml demo/stills/dashboard-hero.sh
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
# shellcheck source=/dev/null
source "$ROOT/sandbox/env.sh"
# Absolute: in_ws runs wsx from inside a worktree, where ./target/debug/wsx
# would not resolve.
WSX="$(command -v "${WSX_BIN:-wsx}")"
WSX="$(cd "$(dirname "$WSX")" && pwd)/$(basename "$WSX")"

# shellcheck source=/dev/null
source "$HERE/scene.sh"

# Taller detail bar: at ~36 rows the default 30% leaves a gap under the list.
# changed_files instead of the default processes / recent_files: the first is
# empty in the scene and the second shows absolute sandbox paths.
"$WSX" config set detail_bar_config '{"height": {"percent": 45, "max_rows": 18}, "containers": [["session_summary"], ["recent_chat"], ["changed_files"]]}' >/dev/null
scene_bar_theme

ws toy-api security-review claude \
  "Review src/auth.py and src/app.py for security bugs. Report each finding with file and line. Do NOT edit files — your Codex teammate owns the fix. $FIX_AND_COMMIT"
in_ws toy-api security-review agent add codex >/dev/null
in_ws toy-api security-review agent send codex \
  "Fix the SQL injection in src/auth.py login() with a parameterized query, run python3 -m py_compile src/auth.py, commit with a conventional message, then reply Done." >/dev/null || true
recap toy-api security-review \
  "Audit auth.py for injection and auth bypass, ship the fixes via Codex" "audit auth.py, fixes via codex" \
  "SQL injection confirmed in login(); Codex applying a parameterized query" "SQLi confirmed, codex fixing" \
  "Verify the query, then review is_admin() token check" "verify query, then is_admin()"
status toy-api security-review working "reviewing auth.py; codex has the SQLi fix"

scene_background_workspaces
scene_tags

echo "staged $("$WSX" workspace list | wc -l | tr -d ' ') workspaces"

# --- Shoot it: tmux drives the TUI, Chrome renders the colored capture ---
# STAGE_ONLY=1 stops here, leaving the seeded sandbox for a manual look
# (e.g. `harness/harness.sh capture` or a tmux session running the TUI).
[ -n "${STAGE_ONLY:-}" ] && { echo "STAGE_ONLY set — skipping render"; exit 0; }
mkdir -p "$ROOT/demo/out"
OUT="$ROOT/demo/out"
# shellcheck source=/dev/null
source "$HERE/still.sh"
trap still_down EXIT
still_up 166 36
# Expand every repo, then select the first workspace so the detail bar opens.
still_keys z a; sleep 0.5; still_keys Down
# Agents are booting from their queued starter prompts. Early takes catch the
# most spinners; later ones carry diffs, agent-written recaps and RECENT CHAT.
# Several takes, cycling the selected row, so the best moment can be picked.
sleep 30;  still_shot "$OUT/dashboard-hero-1.png"
sleep 15;  still_shot "$OUT/dashboard-hero-2.png"
still_keys Down; sleep 15;  still_shot "$OUT/dashboard-hero-3.png"
still_keys Down; sleep 20;  still_shot "$OUT/dashboard-hero-4.png"
still_keys Up; still_keys Up; sleep 20; still_shot "$OUT/dashboard-hero-5.png"
sleep 30;  still_shot "$OUT/dashboard-hero-6.png"
still_keys Down; still_keys Down; sleep 30; still_shot "$OUT/dashboard-hero-7.png"
still_keys Up; still_keys Up; sleep 40; still_shot "$OUT/dashboard-hero-8.png"
# The bottom drawer: toy-api's hide rules, tags above PR states.
still_keys F; sleep 1.5; still_shot "$OUT/dashboard-drawer-1.png"
still_keys Down; sleep 1; still_shot "$OUT/dashboard-drawer-2.png"
still_keys Escape; sleep 0.5
# The repo focus view on the selected workspace's repo.
still_keys f; sleep 2; still_shot "$OUT/dashboard-focus-1.png"
still_keys j; sleep 1; still_shot "$OUT/dashboard-focus-2.png"
still_keys f; sleep 1
# The side panel's Files tab, then the diff viewer on the first file.
still_keys c; sleep 1.5; still_keys 5; sleep 1; still_keys Right; sleep 1; still_shot "$OUT/dashboard-diff-1.png"
still_keys Enter; sleep 2; still_shot "$OUT/dashboard-diff-2.png"
for n in 3 4 5 6; do still_keys "]"; sleep 1; still_shot "$OUT/dashboard-diff-$n.png"; done
still_keys Escape; sleep 0.5; still_keys Escape; sleep 0.5; still_keys c
echo "stills in demo/out/dashboard-{hero,drawer,focus,diff}-*.png"
