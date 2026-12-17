#!/usr/bin/env bash
# retry-download_test.sh -- checks .github/actions/ci-download/retry-download.sh.
#
# Sources the helper, stubs the command and `sleep`, and checks attempt
# counts, the pauses, the three message forms, exit status, the happy path's
# silence, injection, escaping, and that a command argument never reaches the
# helper's own output. Also runs the executed form for exit status and usage.
#
# Usage: scripts/ci/retry-download_test.sh   (exit 0 when every case passes)

set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
helper="$root/.github/actions/ci-download/retry-download.sh"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# shellcheck source=SCRIPTDIR/../../.github/actions/ci-download/retry-download.sh
. "$helper"

failures=0
fail() {
  echo "FAIL: $1"
  failures=$((failures + 1))
}
pass() {
  echo "PASS: $1"
}

# The stubs. `sleep` records its argument instead of sleeping. `flaky`
# fails until its call count reaches SUCCEED_ON (0: never), exiting with
# FAIL_STATUS, and prints nothing.
sleep() {
  echo "$1" >> "$work/sleeps"
}
flaky() {
  local n
  n=$(($(cat "$work/calls") + 1))
  echo "$n" > "$work/calls"
  if [ "${SUCCEED_ON:-0}" -ne 0 ] && [ "$n" -ge "$SUCCEED_ON" ]; then
    return 0
  fi
  return "${FAIL_STATUS:-1}"
}

# run_case <succeed_on> [args to retry_download after the command]...
# Sets: out (the helper's output), status, calls, sleeps (space-joined).
run_case() {
  SUCCEED_ON=$1
  shift
  echo 0 > "$work/calls"
  : > "$work/sleeps"
  status=0
  out=$(retry_download "$@") || status=$?
  calls=$(cat "$work/calls")
  sleeps=$(paste -s -d ' ' "$work/sleeps")
}

expect_eq() {
  if [ "$2" = "$3" ]; then
    pass "$1"
  else
    fail "$1: got [$2], want [$3]"
  fi
}

unset CI_INJECT_DOWNLOAD_FAILURE RETRY_DOWNLOAD_PAUSES

# Success on the first attempt: one call, no pause, no output.
run_case 1 tool 1.0 flaky
expect_eq "success-on-1 status" "$status" 0
expect_eq "success-on-1 calls" "$calls" 1
expect_eq "success-on-1 pauses" "$sleeps" ""
expect_eq "success-on-1 is silent" "$out" ""

# Success on the second attempt.
run_case 2 tool 1.0 flaky
expect_eq "success-on-2 status" "$status" 0
expect_eq "success-on-2 calls" "$calls" 2
expect_eq "success-on-2 pauses" "$sleeps" "5"
expect_eq "success-on-2 output" "$out" "::warning title=download::tool 1.0: attempt 1 of 3 failed; retrying in 5s"

# Success on the third attempt.
run_case 3 tool 1.0 flaky
expect_eq "success-on-3 status" "$status" 0
expect_eq "success-on-3 calls" "$calls" 3
expect_eq "success-on-3 pauses" "$sleeps" "5 10"
expect_eq "success-on-3 output" "$out" "::warning title=download::tool 1.0: attempt 1 of 3 failed; retrying in 5s
::warning title=download::tool 1.0: attempt 2 of 3 failed; retrying in 10s"

# Every attempt fails: three calls, the last status, the error line.
FAIL_STATUS=7
run_case 0 tool 1.0 flaky
unset FAIL_STATUS
expect_eq "fail-all status is the last attempt's" "$status" 7
expect_eq "fail-all calls" "$calls" 3
expect_eq "fail-all pauses" "$sleeps" "5 10"
expect_eq "fail-all output" "$out" "::warning title=download::tool 1.0: attempt 1 of 3 failed; retrying in 5s
::warning title=download::tool 1.0: attempt 2 of 3 failed; retrying in 10s
::error title=download::downloading tool 1.0 failed after 3 attempts"

# Injection: only the exact value `true` skips attempt 1.
export CI_INJECT_DOWNLOAD_FAILURE=true
run_case 1 tool 1.0 flaky
expect_eq "injection status" "$status" 0
expect_eq "injection skips attempt 1's command" "$calls" 1
expect_eq "injection pauses" "$sleeps" "5"
expect_eq "injection output" "$out" "download: injected failure for tool 1.0 on attempt 1 of 3
::warning title=download::tool 1.0: attempt 1 of 3 failed; retrying in 5s"
for value in false TRUE 1 "" " true"; do
  export CI_INJECT_DOWNLOAD_FAILURE="$value"
  run_case 1 tool 1.0 flaky
  expect_eq "no injection for [$value]" "$calls/$out" "1/"
done
unset CI_INJECT_DOWNLOAD_FAILURE

# Escaping of %, CR and LF in the tool and version.
run_case 0 'to%ol' $'1.0\r\n::error::forged' flaky
expect_eq "escaping" "$(printf '%s\n' "$out" | tail -n 1)" "::error title=download::downloading to%25ol 1.0%0D%0A::error::forged failed after 3 attempts"
if printf '%s\n' "$out" | grep -q '^::error::forged'; then
  fail "a version with a newline started a second workflow command"
else
  pass "a version with a newline starts no second workflow command"
fi

# A distinctive argument never appears in the helper's own output.
secret_arg="arg-$RANDOM-do-not-print"
quiet_fail() { return 1; }
echo 0 > "$work/calls"
out=$(retry_download tool 1.0 quiet_fail "$secret_arg") || true
case "$out" in
  *"$secret_arg"*) fail "the command's argument appeared in the helper's output" ;;
  *) pass "the command's argument never appears in the helper's output" ;;
esac

# The pause override, for tests only.
RETRY_DOWNLOAD_PAUSES="0 0" run_case 0 tool 1.0 flaky
expect_eq "RETRY_DOWNLOAD_PAUSES overrides the pauses" "$sleeps" "0 0"

# Sourced usage error.
status=0
retry_download tool 1.0 2>/dev/null || status=$?
expect_eq "sourced usage error" "$status" 64

# The executed form. A real sleep would make this slow, so the pauses are 0.
status=0
RETRY_DOWNLOAD_PAUSES="0 0" bash "$helper" --tool t --version v -- true >/dev/null 2>&1 || status=$?
expect_eq "executed success" "$status" 0
status=0
RETRY_DOWNLOAD_PAUSES="0 0" bash "$helper" --tool t --version v -- sh -c 'exit 3' >/dev/null 2>&1 || status=$?
expect_eq "executed failure returns the last status" "$status" 3
for args in "--version v -- true" "--tool t -- true" "--tool t --version v true" "--tool t --version v --"; do
  status=0
  # shellcheck disable=SC2086 # the cases are word lists on purpose
  bash "$helper" $args >/dev/null 2>&1 || status=$?
  expect_eq "executed usage error for [$args]" "$status" 64
done

if [ "$failures" -ne 0 ]; then
  echo "retry-download_test: $failures case(s) failed"
  exit 1
fi
echo "retry-download_test: all cases passed"
