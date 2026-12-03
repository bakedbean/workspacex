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

# --- scene_modules copies the examples and the published unreviewed_prs ---
(
  export XDG_CONFIG_HOME="$tmp/cfg2" WSX_SANDBOX_ROOT="$tmp/sb" WSX="$STUB_WSX"
  mkdir -p "$tmp/lua"; echo 'return {}' > "$tmp/lua/unreviewed_prs.lua"
  export WSX_LUA_MODULES="$tmp/lua"
  # shellcheck source=/dev/null
  source "$HERE/scene.sh"
  scene_modules >/dev/null
  for m in todos repo_overview unreviewed_prs; do
    [ -f "$XDG_CONFIG_HOME/wsx/modules/$m.lua" ] || fail "scene_modules didn't install $m"
  done
) || exit 1

# --- scene_modules fails loudly with no checkout and no network -------------
(
  export XDG_CONFIG_HOME="$tmp/cfg3" WSX_SANDBOX_ROOT="$tmp/sb3" WSX="$STUB_WSX"
  mkdir -p "$tmp/empty"; export WSX_LUA_MODULES="$tmp/empty"
  # shellcheck source=/dev/null
  source "$HERE/scene.sh"
  git() { return 128; }
  if scene_modules 2>"$tmp/err" >/dev/null; then fail "scene_modules succeeded without the module"; fi
  grep -q 'unreviewed_prs.lua not found' "$tmp/err" || fail "scene_modules gave no clear error"
) || exit 1

# --- the hero still's detail bar has no module that renders empty or shows
# absolute sandbox paths (processes, recent_files) -------------------------
cfg="$(grep -o "detail_bar_config '[^']*'" "$HERE/dashboard-hero.sh")" || fail "dashboard-hero.sh sets no detail_bar_config"
case "$cfg" in *'"rows"'*|*'"containers"'*) ;; *) fail "hero layout falls back to the default (processes, recent_files)";; esac
case "$cfg" in *processes*|*recent_files*) fail "hero layout includes processes or recent_files";; esac

echo "PASS"
