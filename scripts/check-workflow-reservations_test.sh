#!/usr/bin/env bash
# check-workflow-reservations_test.sh - tests for what
# scripts/check-workflow-reservations.sh says about scripts/ci/
#
# Copies the two workflows the script reads, scripts/ci/ and the script
# itself into a scratch git repository, commits them as the base, then makes
# one edit at a time in the work tree and checks what the script prints
# against that base. The edits are the ways a check can go quiet without a
# line of a workflow changing: a fallback appended to a list entry or to a
# line of a check script, an entry deleted, an entry taken off an event, and
# a list deleted. An ordinary new entry must print nothing.
#
# Usage: bash scripts/check-workflow-reservations_test.sh  (from any directory)
# Exit code: 0 when every case passes; 1 otherwise. Needs git, yq and jq,
# which the script under test needs too; without them every case fails.
set -u

here="$(cd "$(dirname "$0")" && pwd)"
root="$(dirname "$here")"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

fails=0
pass() { echo "PASS: $1"; }
fail() {
  echo "FAIL: $1"
  fails=$((fails + 1))
}

repo="$work/repo"
mkdir -p "$repo/.github/workflows" "$repo/scripts"
cp "$root/.github/workflows/validate.yml" "$root/.github/workflows/run-evals.yml" "$repo/.github/workflows/"
cp -R "$root/scripts/ci" "$repo/scripts/ci"
cp "$here/check-workflow-reservations.sh" "$repo/scripts/"
g() { git -C "$repo" -c user.name=test -c user.email=test@example.invalid -c commit.gpgsign=false "$@"; }
if ! { g init -q && g add -A && g commit -q -m base; }; then
  echo "FAIL: could not build the scratch repository"
  exit 1
fi

list=scripts/ci/static-checks.list

# check <label> <expected exit> [<pattern the output must have>] : runs the
# script against the base commit, then puts the work tree back.
check() {
  local label="$1" want="$2" pattern="${3:-}" out rc
  out="$(cd "$repo" && bash scripts/check-workflow-reservations.sh HEAD 2>&1)"
  rc=$?
  if [ "$rc" -ne "$want" ]; then
    fail "$label: exit $rc, expected $want"
    echo "$out"
  elif [ -n "$pattern" ] && ! grep -qE -- "$pattern" <<<"$out"; then
    fail "$label: the output has no line matching: $pattern"
    echo "$out"
  elif [ -z "$pattern" ] && [ -n "$out" ]; then
    fail "$label: expected no output"
    echo "$out"
  else
    pass "$label"
  fi
  g checkout -q -- .
  g clean -qfd
}

# edit <sed expression> : applies it to the static-checks list in place.
edit() {
  sed "$1" "$repo/$list" >"$work/edited"
  if cmp -s "$repo/$list" "$work/edited"; then
    fail "the edit '$1' changed nothing, so the next case tests nothing"
  fi
  cp "$work/edited" "$repo/$list"
}

check "an unchanged tree prints nothing" 0

echo 'extra | pr,push | * | - | echo extra' >>"$repo/$list"
echo '# a comment' >>"$repo/$list"
check "an ordinary new entry prints nothing" 0

edit 's/^\(audit | .*\)$/\1 || true/'
check "a fallback appended to a list entry's command is printed" 1 '^changed line: \+audit \| .*\|\| true$'

echo 'test -d plugins || true' >>"$repo/scripts/ci/no-hooks.sh"
check "a fallback added to a check script is printed" 1 '^changed line: \+test -d plugins \|\| true$'

edit '/^fmt | /d'
check "a deleted list entry is printed" 1 "^$list: entry fmt removed$"

edit 's/^clippy | pr,push | /clippy | pr | /'
check "an entry taken off an event is printed" 1 "^$list: entry clippy no longer runs on push$"

rm "$repo/scripts/ci/eval-plugins.list"
check "a deleted list is printed" 1 '^scripts/ci/eval-plugins.list: list removed$'

echo
if [ "$fails" -eq 0 ]; then
  echo "check-workflow-reservations_test: all cases passed"
  exit 0
fi
echo "check-workflow-reservations_test: $fails case(s) failed"
exit 1
