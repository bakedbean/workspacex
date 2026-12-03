#!/usr/bin/env bash
# Unit checks for demo/stills/scene.sh helpers — no tmux, no agents.
# WSX is stubbed to record its argv so each helper's wsx calls can be asserted.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*"; exit 1; }

STUB_WSX="$tmp/wsx"; CALLS="$tmp/calls"
printf '#!/usr/bin/env bash\necho "$*" >> %q\n' "$CALLS" > "$STUB_WSX"; chmod +x "$STUB_WSX"

# --- scene_bar_theme installs the starship theme by default -----------------
(
  export XDG_CONFIG_HOME="$tmp/cfg" WSX="$STUB_WSX"
  unset STILL_THEME STILL_PALETTE
  # shellcheck source=/dev/null
  source "$HERE/scene.sh"
  scene_bar_theme >/dev/null
  cmp -s "$XDG_CONFIG_HOME/wsx/theme.toml" "$ROOT/docs/examples/theme-starship.toml" \
    || fail "theme.toml is not theme-starship.toml"
  grep -qx 'config set bar_theme on' "$CALLS" || fail "bar_theme not turned on"
  grep -qx "config set theme $STILL_PALETTE" "$CALLS" || fail "palette not set"
) || exit 1

for clip in 01-hero 02-parallel; do
  grep -q scene_bar_theme "$ROOT/demo/clips/$clip.sh" || fail "$clip does not apply the bar theme"
done

echo "PASS"
