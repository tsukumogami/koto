#!/usr/bin/env bash
# retry-download_test.sh -- checks .github/actions/ci-download/retry-download.sh.
#
# Sources the helper, stubs the command and `sleep`, and checks attempt
# counts, the pauses, the three message forms, exit status, the happy path's
# silence, injection, escaping, and that a command argument never reaches the
# helper's own output. The stub `sleep` moves a clock, so the default pauses
# are also held to the outage they are meant to outlast, one minute, without
# the test waiting for any of it. Also runs the executed form for exit status
# and usage.
#
# Then holds the two places that can't use the helper to it, by running them:
# the inline copy in .github/workflows/check-template-freshness.yml has to do
# what the helper does in each case, pauses included, and each pause step of
# .github/actions/ci-download/action.yml has to wait as long as the helper's
# last pause.
#
# Usage: scripts/ci/retry-download_test.sh   (exit 0 when every case passes)

set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
helper="$root/.github/actions/ci-download/retry-download.sh"
action="$root/.github/actions/ci-download/action.yml"
freshness="$root/.github/workflows/check-template-freshness.yml"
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

# The stubs. `sleep` records its argument and moves the clock on by it instead
# of sleeping. `flaky` fails until its call count reaches SUCCEED_ON (0:
# never), exiting with FAIL_STATUS, and prints nothing. `outage` fails while
# the clock is short of OUTAGE_SECS, as a download does while its server is
# down. The counts are in files, since the helper runs in a subshell.
sleep() {
  echo "$1" >> "$work/sleeps"
  echo "$(($(cat "$work/clock") + $1))" > "$work/clock"
}
outage() {
  [ "$(cat "$work/clock")" -ge "$OUTAGE_SECS" ]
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
# With COPY set to a file, retry_download is the one that file defines, never
# the helper's.
run_case() {
  SUCCEED_ON=$1
  shift
  echo 0 > "$work/calls"
  echo 0 > "$work/clock"
  : > "$work/sleeps"
  status=0
  out=$(
    if [ -n "${COPY:-}" ]; then
      unset -f retry_download _retry_download_escape
      # shellcheck source=/dev/null
      . "$COPY"
    fi
    retry_download "$@"
  ) || status=$?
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
expect_eq "success-on-2 pauses" "$sleeps" "10"
expect_eq "success-on-2 output" "$out" "::warning title=download::tool 1.0: attempt 1 of 3 failed; retrying in 10s"

# Success on the third attempt.
run_case 3 tool 1.0 flaky
expect_eq "success-on-3 status" "$status" 0
expect_eq "success-on-3 calls" "$calls" 3
expect_eq "success-on-3 pauses" "$sleeps" "10 60"
expect_eq "success-on-3 output" "$out" "::warning title=download::tool 1.0: attempt 1 of 3 failed; retrying in 10s
::warning title=download::tool 1.0: attempt 2 of 3 failed; retrying in 60s"

# Every attempt fails: three calls, the last status, the error line.
FAIL_STATUS=7
run_case 0 tool 1.0 flaky
unset FAIL_STATUS
expect_eq "fail-all status is the last attempt's" "$status" 7
expect_eq "fail-all calls" "$calls" 3
expect_eq "fail-all pauses" "$sleeps" "10 60"
expect_eq "fail-all output" "$out" "::warning title=download::tool 1.0: attempt 1 of 3 failed; retrying in 10s
::warning title=download::tool 1.0: attempt 2 of 3 failed; retrying in 60s
::error title=download::downloading tool 1.0 failed after 3 attempts"

last_pause=${sleeps##* }

# The outage the default pauses are for. The attempts themselves take no time
# here, which is the hard case: on a runner they only add to the wait.
OUTAGE_SECS=60
run_case 0 tool 1.0 outage
if [ "$status" -eq 0 ]; then
  pass "a download that fails for one minute and then works succeeds"
else
  fail "a download that fails for one minute and then works gave up: $out"
fi

# Injection: only the exact value `true` skips attempt 1.
export CI_INJECT_DOWNLOAD_FAILURE=true
run_case 1 tool 1.0 flaky
expect_eq "injection status" "$status" 0
expect_eq "injection skips attempt 1's command" "$calls" 1
expect_eq "injection pauses" "$sleeps" "10"
expect_eq "injection output" "$out" "download: injected failure for tool 1.0 on attempt 1 of 3
::warning title=download::tool 1.0: attempt 1 of 3 failed; retrying in 10s"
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

# The inline copy. Other repositories call check-template-freshness.yml, and
# their checkout doesn't hold the helper, so the workflow carries both
# functions. They are cut out of its `run:` block as they are and put through
# the helper's cases: status, calls, pauses and output must be the same.
awk '
  /^          (_retry_download_escape|retry_download)\(\) \{$/ { on = 1 }
  on { print substr($0, 11) }
  $0 == "          }" { on = 0 }
' "$freshness" > "$work/inline.sh"

# same_as_helper <label> <run_case args>...
same_as_helper() {
  local label=$1 want
  shift
  run_case "$@"
  want="status $status, $calls call(s), pauses [$sleeps], output [$out]"
  COPY="$work/inline.sh" run_case "$@"
  expect_eq "inline copy: $label" "status $status, $calls call(s), pauses [$sleeps], output [$out]" "$want"
}
same_as_helper "success on attempt 1" 1 tool 1.0 flaky
same_as_helper "success on attempt 2" 2 tool 1.0 flaky
same_as_helper "success on attempt 3" 3 tool 1.0 flaky
export FAIL_STATUS=7
same_as_helper "every attempt fails" 0 tool 1.0 flaky
unset FAIL_STATUS
same_as_helper "escaping" 0 'to%ol' $'1.0\r\n::error::forged' flaky
for value in true TRUE; do
  export CI_INJECT_DOWNLOAD_FAILURE="$value"
  same_as_helper "injection switch [$value]" 1 tool 1.0 flaky
done
unset CI_INJECT_DOWNLOAD_FAILURE

# The pause steps of the ci-download action. A `uses:` step can't go through
# the helper, so each such install has two attempts and one pause between
# them. That pause is the only one there is, so it has to be as long as the
# helper's last. Each step's script is cut out of the action and run.
pairs=0
while IFS= read -r step; do
  pairs=$((pairs + 1))
  awk -v name="$step" '
    /^    - name: / { in_step = ($0 == name); in_run = 0 }
    in_step && $0 == "      run: |" { in_run = 1; next }
    in_run && $0 != "" && substr($0, 1, 8) != "        " { exit }
    in_run { print substr($0, 9) }
  ' "$action" > "$work/pause-step.sh"
  echo 0 > "$work/clock"
  : > "$work/sleeps"
  # shellcheck source=/dev/null
  out=$(export CARGO_TOOLS=cargo-tool@1.0; . "$work/pause-step.sh")
  label=${step#    - name: }
  expect_eq "$label: seconds waited" "$(cat "$work/clock")" "$last_pause"
  case "$out" in
    "::warning title=download::"*": attempt 1 of 2 failed; retrying in ${last_pause}s") pass "$label: says how long it waits" ;;
    *) fail "$label: doesn't say it waits ${last_pause}s: $out" ;;
  esac
done < <(grep '^    - name: Pause before the second ' "$action")
expect_eq "pause steps found in the ci-download action" "$pairs" 2
# A pause under another name would escape the loop above.
expect_eq "pauses in the ci-download action" "$(grep -c '^ *sleep ' "$action")" "$pairs"

if [ "$failures" -ne 0 ]; then
  echo "retry-download_test: $failures case(s) failed"
  exit 1
fi
echo "retry-download_test: all cases passed"
