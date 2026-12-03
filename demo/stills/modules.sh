#!/usr/bin/env bash
# Stage the hero scene with the detail bar laid out as a widget dashboard and
# screenshot the module views for the site's `$ wsx --modules` section:
#
#   modules-widgets-N.png   two-row detail bar: summary / chat / unreviewed_prs
#                           over git / changed_files / todos (later takes have
#                           unreviewed_prs focused, its key hints in the title)
#   modules-editor-N.png    the `b` layout editor with the module menu open
#   modules-repobar-1.png   toy-api's repo header bar running repo_overview
#
# unreviewed_prs is the published module, fed by the stub gh (sandbox/bin/gh).
#
# Usage: demo/stills/modules.sh          # after sandbox/bootstrap.sh
#        WSX_BIN=./target/debug/wsx demo/stills/modules.sh
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
# shellcheck source=/dev/null
source "$ROOT/sandbox/env.sh"
WSX="$(command -v "${WSX_BIN:-wsx}")"
WSX="$(cd "$(dirname "$WSX")" && pwd)/$(basename "$WSX")"
# shellcheck source=/dev/null
source "$HERE/scene.sh"

scene_bar_theme
scene_modules
"$WSX" config set detail_bar_config '{"height":{"percent":58,"max_rows":30},"rows":[[["session_summary"],["recent_chat"],["unreviewed_prs"]],[["git"],["changed_files"],["todos"]]]}' >/dev/null

ws toy-api security-review claude \
  "Review src/auth.py and src/app.py for security bugs. Report each finding with file and line. Do NOT edit files — your Codex teammate owns the fix. $FIX_AND_COMMIT"
in_ws toy-api security-review agent add codex >/dev/null
in_ws toy-api security-review agent send codex \
  "Fix the SQL injection in src/auth.py login() with a parameterized query, run python3 -m py_compile src/auth.py, commit with a conventional message, then reply Done." >/dev/null || true
scene_background_workspaces
scene_tags
# No CLI sets a repo header's bar; this is the JSON the `s` drawer writes.
sqlite3 "$XDG_STATE_HOME/wsx/state.db" \
  "update repos set repo_bar_config='{\"containers\":[[\"repo_overview\"]]}' where name='toy-api'"

echo "staged $("$WSX" workspace list | wc -l | tr -d ' ') workspaces"
[ -n "${STAGE_ONLY:-}" ] && { echo "STAGE_ONLY set — skipping render"; exit 0; }

OUT="$ROOT/demo/out"; mkdir -p "$OUT"
# shellcheck source=/dev/null
source "$HERE/still.sh"
trap still_down EXIT
still_up 200 50
still_keys z a; sleep 0.5
# Header first: toy-api's own bar.
sleep 20; still_shot "$OUT/modules-repobar-1.png"
still_keys Down
# Let agents commit so git / changed_files fill.
sleep 60; still_shot "$OUT/modules-widgets-1.png"
# Focus unreviewed_prs and walk its list.
still_keys Tab; sleep 1; still_keys j; sleep 0.5; still_shot "$OUT/modules-widgets-2.png"
still_keys j; sleep 0.5; still_shot "$OUT/modules-widgets-3.png"
still_keys Escape; sleep 0.5
# Other rows, for the liveliest git / files / todos.
still_keys Down; sleep 15; still_shot "$OUT/modules-widgets-4.png"
still_keys Down; sleep 15; still_shot "$OUT/modules-widgets-5.png"
# Layout editor, then its module menu.
still_keys b; sleep 1; still_shot "$OUT/modules-editor-1.png"
still_keys l l; sleep 0.5; still_keys a; sleep 1; still_shot "$OUT/modules-editor-2.png"
still_keys j j; sleep 0.5; still_shot "$OUT/modules-editor-3.png"
still_keys Escape; sleep 0.5; still_keys Escape
echo "stills in demo/out/modules-{widgets,editor,repobar}-*.png"
