#!/usr/bin/env bash
# Clip 3 — the detail bar as a dashboard of widgets. The hero scene is staged
# (agents finish before recording starts), then: the widget bar on a busy
# workspace; Tab into the published unreviewed_prs module (fed by the stub gh)
# and pick a PR; Enter starts a `pr-<n>` review workspace whose agent loads
# the PR and waits; then `b` adds the todos module to an empty container live.
#
# Usage: demo/clips/03-modules.sh        # after sandbox/bootstrap.sh
#        WSX_BIN=./target/debug/wsx demo/clips/03-modules.sh
# Output: demo/out/03-modules.mp4 (capture kept in demo/out/rec-03-modules)
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
# shellcheck source=/dev/null
source "$ROOT/sandbox/env.sh"
WSX="$(command -v "${WSX_BIN:-wsx}")"
WSX="$(cd "$(dirname "$WSX")" && pwd)/$(basename "$WSX")"
OUT="$ROOT/demo/out"; mkdir -p "$OUT"
# shellcheck source=/dev/null
source "$ROOT/demo/stills/scene.sh"
# shellcheck source=/dev/null
source "$ROOT/demo/stills/still.sh"
# shellcheck source=/dev/null
source "$HERE/record.sh"

"$WSX" config set remote_control off >/dev/null
scene_bar_theme
scene_modules
# Row 2's last container starts empty; the layout editor fills it on camera.
"$WSX" config set detail_bar_config '{"height":{"percent":60,"max_rows":26},"rows":[[["session_summary"],["recent_chat"],["unreviewed_prs"]],[["git"],["changed_files"],[]]]}' >/dev/null
scene_background_workspaces
scene_tags

# Select <slug>: the detail bar header reads "<slug> <glyph> demo/<slug>".
select_ws() { # <slug>
  local i key=Up
  for ((i = 0; i < 24; i++)); do
    tmux -L "$STILL_SOCK" capture-pane -p | grep -Eq "$1 .{1,4}demo/$1( |$)" && return 0
    [ "$i" -eq 8 ] && key=Down
    still_keys "$key"; sleep 0.4
  done
  echo "select_ws: $1 not reached" >&2; return 1
}

trap still_down EXIT
WSX_BIN="$WSX" still_up 156 40
still_keys z a; sleep 0.5; still_keys Down
# Agents work off camera, so the bar opens on commits, files and chat.
sleep 120
select_ws add-rate-limit; sleep 2

rec_start "$OUT/rec-03-modules"
sleep 1.5
rec_caption "The detail bar is a dashboard of widgets — built-ins and your own Lua modules"
sleep 4

rec_caption "Interactive modules take the keyboard: Tab in, j/k to pick a pull request"
still_keys Tab; sleep 1.5
still_keys j; sleep 1
still_keys j; sleep 2

rec_caption "Enter starts a review workspace — its agent loads the PR and waits for you"
still_keys Enter; sleep 1
rec_wait 'pr-41' 30; sleep 1
# Back on the busy workspace; the new row's recap shows the agent's reply.
still_keys Escape; sleep 0.3
select_ws add-rate-limit
rec_speed 4; rec_wait 'have the context' 150; rec_speed 1
sleep 3.5

rec_caption "Press b to arrange the bar: rows, columns, modules — saved as you go"
still_keys b; sleep 1.5
still_keys j; sleep 0.6; still_keys l; sleep 0.6; still_keys l; sleep 0.8
still_keys a; sleep 1.5
for _ in 1 2 3 4 5 6 7; do still_keys j; sleep 0.25; done
sleep 1
still_keys Enter; sleep 1.5
still_keys Escape; sleep 0.8
still_keys Escape; sleep 3

rec_caption ""
sleep 1
rec_stop
still_down; trap - EXIT

bash "$HERE/render.sh" "$OUT/rec-03-modules" "$OUT/03-modules.mp4"
