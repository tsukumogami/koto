#!/usr/bin/env bash
# check-needs_test.sh - tests for scripts/ci/check-needs.sh
#
# Runs the `validate` job's result rule over its case matrix with no GitHub
# context: every result for every needed job, the draft flag both ways, the
# Cloud Integration Tests exemption and its summary line, and each usage error.
#
# Usage: bash scripts/ci/check-needs_test.sh  (from any directory)
# Exit code: 0 when every case passes; 1 otherwise.
set -u

here="$(cd "$(dirname "$0")" && pwd)"
script="$here/check-needs.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

fails=0
pass() { echo "PASS: $1"; }
fail() {
  echo "FAIL: $1"
  fails=$((fails + 1))
}

jobs="tests static-checks debug-suites msrv macos-build release-suites cloud-integration"

# results [job=result...] : the seven job=result arguments, each `success`
# unless overridden by one of the arguments.
results() {
  local job r o
  for job in $jobs; do
    r=success
    for o in "$@"; do
      [ "${o%%=*}" = "$job" ] && r="${o#*=}"
    done
    printf '%s=%s\n' "$job" "$r"
  done
}

# run [args...] : runs the script with GITHUB_STEP_SUMMARY set to a fresh
# file, capturing stdout, stderr and the exit code. With NO_SUMMARY=1 the
# variable is unset instead.
run() {
  rm -f "$work/summary"
  if [ "${NO_SUMMARY:-0}" = 1 ]; then
    (cd "$work" && env -u GITHUB_STEP_SUMMARY bash "$script" "$@") >"$work/out" 2>"$work/err"
  else
    : >"$work/summary"
    env GITHUB_STEP_SUMMARY="$work/summary" bash "$script" "$@" >"$work/out" 2>"$work/err"
  fi
  rc=$?
}

expect_rc() {
  if [ "$rc" -eq "$2" ]; then pass "$1: exit $2"; else
    fail "$1: exit $rc, expected $2"
    cat "$work/out" "$work/err"
  fi
}
out_has() {
  if grep -qE -- "$2" "$work/out"; then pass "$1"; else
    fail "$1: stdout has no line matching: $2"
    cat "$work/out"
  fi
}
out_lacks() {
  if grep -qE -- "$2" "$work/out"; then
    fail "$1: stdout has a line matching: $2"
    cat "$work/out"
  else pass "$1"; fi
}
err_has() {
  if grep -qE -- "$2" "$work/err"; then pass "$1"; else
    fail "$1: stderr has no line matching: $2"
    cat "$work/err"
  fi
}
summary_empty() {
  if [ ! -s "$work/summary" ]; then pass "$1"; else
    fail "$1: the step summary was written"
    cat "$work/summary"
  fi
}

# A line naming the exemption: Cloud Integration Tests, exempt and draft.
exempt_re='Cloud Integration Tests.*exempt.*draft'

# --- every job succeeded ------------------------------------------------------
for d in false true; do
  # shellcheck disable=SC2046 # one argument per line of results
  run --draft "$d" $(results)
  expect_rc "all success, draft $d" 0
  out_lacks "all success, draft $d: no notice" '^::notice'
  out_lacks "all success, draft $d: no error" '^::error'
  summary_empty "all success, draft $d: no summary line"
done

# --- the draft exemption ------------------------------------------------------
# shellcheck disable=SC2046
run --draft true $(results cloud-integration=skipped)
expect_rc "cloud skipped on a draft" 0
out_has "cloud skipped on a draft: notice" "^::notice.*$exempt_re"
out_lacks "cloud skipped on a draft: no error" '^::error'
if grep -qE -- "$exempt_re" "$work/summary"; then
  pass "cloud skipped on a draft: summary line"
else
  fail "cloud skipped on a draft: the step summary has no exemption line"
  cat "$work/summary"
fi
# shellcheck disable=SC2046
NO_SUMMARY=1 run --draft true $(results cloud-integration=skipped)
expect_rc "cloud skipped on a draft, no GITHUB_STEP_SUMMARY" 0
out_has "cloud skipped on a draft, no GITHUB_STEP_SUMMARY: notice" "^::notice.*$exempt_re"
if [ ! -e "$work/summary" ]; then
  pass "cloud skipped on a draft, no GITHUB_STEP_SUMMARY: no summary file written"
else
  fail "cloud skipped on a draft, no GITHUB_STEP_SUMMARY: a file was written"
  ls -A "$work"
fi

# --- cloud-integration outside the exemption ------------------------------------
for d in false "" no; do
  # shellcheck disable=SC2046
  run --draft "$d" $(results cloud-integration=skipped)
  expect_rc "cloud skipped, draft '$d'" 1
  out_has "cloud skipped, draft '$d': named" '^::error::cloud-integration result was skipped'
  out_lacks "cloud skipped, draft '$d': no notice" '^::notice'
  summary_empty "cloud skipped, draft '$d': no summary line"
done
for d in true false; do
  for r in cancelled failure; do
    # shellcheck disable=SC2046
    run --draft "$d" $(results cloud-integration=$r)
    expect_rc "cloud $r, draft $d" 1
    out_has "cloud $r, draft $d: named" "^::error::cloud-integration result was $r"
    out_lacks "cloud $r, draft $d: no notice" '^::notice'
  done
done

# --- the other six jobs -------------------------------------------------------
for job in tests static-checks debug-suites msrv macos-build release-suites; do
  for r in failure cancelled skipped; do
    for d in true false; do
      # shellcheck disable=SC2046
      run --draft "$d" $(results "$job=$r")
      expect_rc "$job $r, draft $d" 1
      out_has "$job $r, draft $d: named" "^::error::$job result was $r"
      if [ "$(grep -c '^::error' "$work/out")" -eq 1 ]; then
        pass "$job $r, draft $d: one error line"
      else fail "$job $r, draft $d: error line count"; fi
    done
  done
done

# --- two rejected jobs are both named -------------------------------------------
# shellcheck disable=SC2046
run --draft false $(results tests=failure msrv=cancelled)
expect_rc "tests failure and msrv cancelled" 1
out_has "two rejected: tests named" '^::error::tests result was failure'
out_has "two rejected: msrv named" '^::error::msrv result was cancelled'

# A draft's cloud skip beside a rejected job still fails, with no exemption
# claimed for a check that is red anyway.
# shellcheck disable=SC2046
run --draft true $(results cloud-integration=skipped tests=failure)
expect_rc "cloud skipped on a draft beside a failure" 1
out_has "cloud skipped on a draft beside a failure: tests named" '^::error::tests result was failure'

# --- usage errors -------------------------------------------------------------
# shellcheck disable=SC2046
run --draft false $(results | grep -v '^msrv=')
expect_rc "a job missing" 2
err_has "a job missing: usage" '^usage: '
err_has "a job missing: named" 'job missing: msrv'
# shellcheck disable=SC2046
run --draft false $(results) tests=success
expect_rc "a job repeated" 2
err_has "a job repeated: usage" '^usage: '
# shellcheck disable=SC2046
run --draft false $(results) lint=success
expect_rc "an unknown job" 2
err_has "an unknown job: usage" '^usage: '
# shellcheck disable=SC2046
run --draft false $(results) stray
expect_rc "an argument without =" 2
err_has "an argument without =: usage" '^usage: '
# shellcheck disable=SC2046
run $(results)
expect_rc "no --draft" 2
err_has "no --draft: usage" '^usage: '
run --draft
expect_rc "--draft with no value" 2
out_lacks "usage errors print no annotation" '^::'

if [ "$fails" -gt 0 ]; then
  echo "$fails check(s) failed"
  exit 1
fi
echo "all checks passed"
