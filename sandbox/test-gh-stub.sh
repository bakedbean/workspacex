#!/usr/bin/env bash
# The sandbox's stub gh answers only the published unreviewed_prs module's
# calls; everything else (wsx's own PR polling included) must fail like a
# signed-out gh, so no fake PR chip reaches the dashboard.
set -euo pipefail
GH="$(cd "$(dirname "$0")" && pwd)/bin/gh"
fail() { echo "FAIL: $*"; exit 1; }
[ -x "$GH" ] || fail "no executable stub at $GH"

rows="$("$GH" api graphql -F 'q=repo:{owner}/{repo} is:pr is:open review:none draft:false sort:created-asc' \
  -F n=50 -f query=x --jq x)"
[ "$(printf '%s\n' "$rows" | wc -l | tr -d ' ')" = 4 ] || fail "graphql search: want 4 rows"
printf '%s\n' "$rows" | while IFS= read -r line; do
  printf '%s\n' "$line" | grep -qE $'^[0-9]+\t[^\t]*\t[^\t]*\t-?[0-9]+\t[0-9]+\t[0-9]+\t[0-9]+$' \
    || fail "row doesn't match the module's pattern: $line"
done

out="$("$GH" pr view 41 --json number,title --jq x)" || fail "pr view 41 --json exited non-zero"
case "$out" in *"#41"*) ;; *) fail "pr view 41 prompt lacks #41";; esac

out="$("$GH" pr view 41 --web)" || fail "pr view --web exited non-zero"
[ -z "$out" ] || fail "pr view --web printed output"

# wsx's own calls (src/git/forge.rs) must fail with nothing on stdout.
if out="$("$GH" pr view demo/some-branch --json number,state 2>/dev/null)"; then fail "branch pr view succeeded"; fi
[ -z "$out" ] || fail "branch pr view printed to stdout"
if "$GH" api repos/x/y/rules/branches/main >/dev/null 2>&1; then fail "rules api succeeded"; fi
if "$GH" pr view 999 --json number >/dev/null 2>&1; then fail "unknown PR succeeded"; fi

echo "PASS"
