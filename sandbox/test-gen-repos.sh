#!/usr/bin/env bash
set -euo pipefail
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
"$(dirname "$0")/gen-repos.sh" "$tmp"
test -d "$tmp/toy-api/.git" || { echo "FAIL: toy-api not a git repo"; exit 1; }
test -d "$tmp/toy-cli/.git" || { echo "FAIL: toy-cli not a git repo"; exit 1; }
grep -rq "BUG:" "$tmp/toy-api" || { echo "FAIL: no planted bug in toy-api"; exit 1; }
git -C "$tmp/toy-api" rev-parse HEAD >/dev/null || { echo "FAIL: no commit"; exit 1; }
for r in toy-api toy-cli toy-web; do
  n="$( (git -C "$tmp/$r" grep -c -E 'TODO|FIXME' || true) | awk -F: '{s+=$2} END {print s+0}')"
  [ "$n" -ge 2 ] || { echo "FAIL: $r has $n TODO/FIXME comments, want >=2"; exit 1; }
done
for r in toy-api toy-cli; do
  git -C "$tmp/$r" check-ignore -q src/__pycache__/x.cpython-313.pyc || { echo "FAIL: $r doesn't ignore __pycache__"; exit 1; }
done
echo "PASS"
