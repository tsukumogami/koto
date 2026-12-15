#!/usr/bin/env bash
# check-ci-downloads_test.sh -- checks scripts/ci/check-ci-downloads.sh.
#
# Runs the check on the repository's own tree (it must pass) and on fixture
# trees built here: a clean one, a bare `tsuku install` step, a bare
# setup-tsuku use, a composite action step without the token, an allowlisted
# triple, and a PATH without yq or jq.
#
# Usage: scripts/ci/check-ci-downloads_test.sh   (exit 0 when every case passes)
# Requires mikefarah yq v4 and jq, as the check does.

set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
check="$root/scripts/ci/check-ci-downloads.sh"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

failures=0
fail() {
  echo "FAIL: $1"
  failures=$((failures + 1))
}
pass() {
  echo "PASS: $1"
}

# run_check <tree> [check path]: sets out and status.
run_check() {
  status=0
  out=$(CHECK_CI_DOWNLOADS_ROOT="$1" bash "${2:-$check}" 2>&1) || status=$?
}

expect() {
  local label=$1 want_status=$2 want_text=$3
  if [ "$status" -ne "$want_status" ]; then
    fail "$label: exit $status, want $want_status; output: $out"
  elif [ -n "$want_text" ] && ! printf '%s\n' "$out" | grep -qF -- "$want_text"; then
    fail "$label: output lacks [$want_text]; output: $out"
  else
    pass "$label"
  fi
}

# new_tree <name>: a tree with the clean workflow and action, printed.
new_tree() {
  local t="$work/$1"
  mkdir -p "$t/.github/workflows" "$t/.github/actions/ci-download"
  cat >"$t/.github/actions/ci-download/action.yml" <<'YAML'
name: CI download
runs:
  using: composite
  steps:
    - name: Install tsuku
      uses: tsukumogami/tsuku/.github/actions/setup-tsuku@2e84519be265180b1fb32493e31915cdfcae73fc
      env:
        GITHUB_TOKEN: ${{ github.token }}
YAML
  cat >"$t/.github/workflows/ci.yml" <<'YAML'
name: CI
on: pull_request
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - name: Install tsuku
        uses: ./.github/actions/ci-download
        with:
          setup-tsuku: 'true'
      - name: Install a tool
        env:
          GITHUB_TOKEN: ${{ github.token }}
        run: |
          # tsuku install in a comment is not a finding
          "$GITHUB_WORKSPACE/.github/actions/ci-download/retry-download.sh" --tool jq --version latest -- tsuku install jq
          echo "OK: tsuku install/remove cycle completed"
  reusable:
    uses: ./.github/workflows/other.yml
YAML
  printf '%s\n' "$t"
}

# The repository's own tree passes.
run_check "$root"
expect "the repository's tree is clean" 0 ""

# A clean fixture passes.
t=$(new_tree clean)
run_check "$t"
expect "a clean tree exits 0" 0 ""
if [ -z "$out" ]; then
  pass "a clean tree prints nothing"
else
  fail "a clean tree printed: $out"
fi

# A bare tsuku install step in a workflow (with the token: only the helper is missing).
t=$(new_tree bare-install)
cat >"$t/.github/workflows/bare.yml" <<'YAML'
name: Bare
on: pull_request
env:
  GITHUB_TOKEN: ${{ github.token }}
jobs:
  b:
    runs-on: ubuntu-latest
    steps:
      - name: Install jq
        run: |
          set -e
          tsuku   install jq
YAML
run_check "$t"
expect "a bare tsuku install in a workflow is a finding" 1 ".github/workflows/bare.yml:12: tsuku install not run through retry-download.sh"

# A bare setup-tsuku use in a workflow.
t=$(new_tree bare-setup)
cat >"$t/.github/workflows/setup.yml" <<'YAML'
name: Setup
on: pull_request
jobs:
  s:
    runs-on: ubuntu-latest
    steps:
      - name: Install tsuku
        uses: tsukumogami/tsuku/.github/actions/setup-tsuku@2e84519be265180b1fb32493e31915cdfcae73fc
YAML
run_check "$t"
expect "a bare setup-tsuku use in a workflow is a finding" 1 ".github/workflows/setup.yml:8: setup-tsuku used outside .github/actions/ci-download/action.yml"

# A tsuku install without GITHUB_TOKEN inside a composite action.
t=$(new_tree action-no-token)
mkdir -p "$t/.github/actions/other"
cat >"$t/.github/actions/other/action.yml" <<'YAML'
name: Other
runs:
  using: composite
  steps:
    - name: Install jq
      shell: bash
      run: "$GITHUB_ACTION_PATH/../ci-download/retry-download.sh --tool jq --version latest -- tsuku install jq"
YAML
run_check "$t"
expect "a tsuku install without the token in an action is a finding" 1 ".github/actions/other/action.yml:7: tsuku install with no GITHUB_TOKEN in its step, job or workflow env"

# A token in the job's env counts for a workflow step.
t=$(new_tree job-token)
cat >"$t/.github/workflows/job.yml" <<'YAML'
name: Job
on: pull_request
jobs:
  j:
    runs-on: ubuntu-latest
    env:
      GITHUB_TOKEN: ${{ github.token }}
    steps:
      - run: retry-download.sh --tool jq --version latest -- tsuku install jq
YAML
run_check "$t"
expect "a token in the job env counts" 0 ""

# An allowlisted triple is skipped. The allowlist is in the script, so the
# case runs a copy with one entry added.
t=$(new_tree allowlisted)
cp "$t/../bare-install/.github/workflows/bare.yml" "$t/.github/workflows/bare.yml"
mkdir -p "$work/allow/scripts/ci"
awk '{ print } /^ALLOWLIST=\($/ { print "  \".github/workflows/bare.yml b Install jq\"" }' "$check" >"$work/allow/scripts/ci/check-ci-downloads.sh"
run_check "$t" "$work/allow/scripts/ci/check-ci-downloads.sh"
expect "an allowlisted triple is skipped" 0 ""

# yq or jq missing exits 2. The PATH holds links to every program the check
# needs except the one taken away.
make_path() {
  local dir="$work/path-$1" prog
  mkdir -p "$dir"
  for prog in bash mktemp rm find sort head grep dirname yq jq; do
    [ "$prog" = "$1" ] && continue
    ln -sf "$(command -v "$prog")" "$dir/$prog"
  done
  printf '%s\n' "$dir"
}
t=$(new_tree no-tools)
for missing in yq jq; do
  dir=$(make_path "$missing")
  status=0
  out=$(CHECK_CI_DOWNLOADS_ROOT="$t" PATH="$dir" "$dir/bash" "$check" 2>&1) || status=$?
  expect "a missing $missing exits 2" 2 "$missing"
done

# A file that can't be parsed exits 2, never 0.
t=$(new_tree unparsable)
printf 'jobs: [unclosed\n' >"$t/.github/workflows/broken.yml"
run_check "$t"
expect "an unparsable workflow exits 2" 2 "could not read"

if [ "$failures" -ne 0 ]; then
  echo "check-ci-downloads_test: $failures case(s) failed"
  exit 1
fi
echo "check-ci-downloads_test: all cases passed"
