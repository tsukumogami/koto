#!/usr/bin/env bash
# run-suites_test.sh - tests for scripts/ci/run-suites.sh
#
# Runs the runner against small list files in a scratch directory and checks
# its exit code, its table, its annotations and its step summary. It also
# checks the five committed lists: each parses, each holds exactly the
# entries pinned below on each event, and no entry's command ends in a
# fallback that would let it pass without working. A check that leaves a
# list, or stops running on an event, fails here until its pin is edited too.
#
# Usage: bash scripts/ci/run-suites_test.sh  (from any directory)
# Exit code: 0 when every case passes; 1 otherwise.
set -u

here="$(cd "$(dirname "$0")" && pwd)"
runner="$here/run-suites.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

fails=0
pass() { echo "PASS: $1"; }
fail() {
  echo "FAIL: $1"
  fails=$((fails + 1))
}

# run <list> [args...] : runs the runner with a clean suite environment plus
# whatever the caller exported in RUN_ENV, capturing out, err and rc.
run() {
  local list="$1"
  shift
  : >"$work/summary"
  # shellcheck disable=SC2086 # RUN_ENV is a list of NAME=value words
  (cd "$work" && env -u SUITE_EVENT -u SUITE_READY GITHUB_STEP_SUMMARY="$work/summary" \
    ${RUN_ENV:-} bash "$runner" --list "$list" "$@") >"$work/out" 2>"$work/err"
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
summary_has() {
  if grep -qF -- "$2" "$work/summary"; then pass "$1"; else
    fail "$1: the step summary has no line: $2"
    cat "$work/summary"
  fi
}
no_marker() {
  if [ -e "$work/$2" ]; then fail "$1: $2 was written, so an entry ran"; else pass "$1"; fi
}

# --- every entry passes -----------------------------------------------------
cat >"$work/ok.list" <<'EOF'
# a comment, then a blank line

one | pr,push | * | - | echo one-ran
two | pr | * | - | echo a | tr a b
EOF
RUN_ENV="" run "$work/ok.list"
expect_rc "all pass" 0
out_has "all pass: header" '^suite +result +seconds$'
out_has "all pass: one" '^one +passed +[0-9]+$'
out_has "all pass: a command may hold a pipe" '^b$'
out_has "all pass: group opens" '^::group::one$'
out_lacks "all pass: no annotation" '^::error'
summary_has "all pass: summary header" '| suite | result | seconds |'
summary_has "all pass: summary row" '| two | passed | '

# --- two entries fail, the rest still run -----------------------------------
cat >"$work/fail.list" <<'EOF'
first | pr | * | - | echo first-ran
broken-a | pr | * | - | echo a-ran; exit 3
middle | pr | * | - | echo middle-ran
broken-b | pr | * | - | false
last | pr | * | - | echo last-ran
EOF
RUN_ENV="SUITE_EVENT=pr" run "$work/fail.list"
expect_rc "two fail" 1
out_has "two fail: annotation for the first" '^::error title=broken-a::suite broken-a failed with exit status 3$'
out_has "two fail: annotation for the second" '^::error title=broken-b::suite broken-b failed with exit status 1$'
if [ "$(grep -c '^::error' "$work/out")" -eq 2 ]; then pass "two fail: one annotation per failed suite"; else fail "two fail: annotation count"; fi
out_has "two fail: an entry after the first failure ran" '^middle-ran$'
out_has "two fail: the last entry ran" '^last-ran$'
out_has "two fail: table lists the failure" '^broken-a +failed +[0-9]+$'
out_has "two fail: table lists a pass" '^last +passed +[0-9]+$'
summary_has "two fail: summary lists broken-a" '| broken-a | failed |'
summary_has "two fail: summary lists broken-b" '| broken-b | failed |'
summary_has "two fail: summary lists a pass" '| middle | passed |'

# --- events -----------------------------------------------------------------
cat >"$work/events.list" <<'EOF'
on-pr | pr | * | - | echo pr-ran
on-push | push | * | - | echo push-ran
on-both | pr,push | * | - | echo both-ran
EOF
RUN_ENV="SUITE_EVENT=pr" run "$work/events.list"
expect_rc "event pr" 0
out_has "event pr: its entry ran" '^pr-ran$'
out_lacks "event pr: the push entry did not run" '^push-ran$'
out_lacks "event pr: the push entry is left out of the table" '^on-push '
RUN_ENV="SUITE_EVENT=push" run "$work/events.list"
out_has "event push: its entry ran" '^push-ran$'
out_lacks "event push: the pr entry did not run" '^pr-ran$'
RUN_ENV="" run "$work/events.list"
out_has "no event: every entry runs" '^push-ran$'
out_has "no event: every entry runs (pr)" '^pr-ran$'
RUN_ENV="SUITE_EVENT=merge" run "$work/events.list"
expect_rc "unknown SUITE_EVENT" 2

# --- the event reaches the entry ---------------------------------------------
cat >"$work/env.list" <<'EOF'
sees-event | pr | * | - | echo "event=$SUITE_EVENT"
EOF
RUN_ENV="SUITE_EVENT=pr" run "$work/env.list"
out_has "an entry reads SUITE_EVENT" '^event=pr$'

# --- runner hardening: a failure inside an entry fails the entry --------------
cat >"$work/strict.list" <<'EOF'
swallowed | pr | * | - | false; echo after-false-ran
piped | pr | * | - | false | cat
fine | pr | * | - | echo fine-ran
EOF
RUN_ENV="SUITE_EVENT=pr" run "$work/strict.list"
expect_rc "runner hardening: a failure before ';' or inside a pipe" 1
out_has "runner hardening: a failed command before ';' fails the entry" '^::error title=swallowed::suite swallowed failed with exit status 1$'
out_lacks "runner hardening: the entry stops at its first failed command" '^after-false-ran$'
out_has "runner hardening: a failed command inside a pipe fails the entry" '^::error title=piped::suite piped failed with exit status 1$'
out_has "runner hardening: the entry after them still runs" '^fine +passed +[0-9]+$'

# --- runner hardening: no entry for the event is refused ----------------------
rm -f "$work/marker"
cat >"$work/pr-only.list" <<'EOF'
only | pr | * | - | touch marker
EOF
RUN_ENV="SUITE_EVENT=push" run "$work/pr-only.list"
expect_rc "runner hardening: a list with no entry for the event" 2
err_has "runner hardening: the refusal names the event" "pr-only.list: no entry for the event 'push'"
out_lacks "runner hardening: no empty table is written" '^suite +result +seconds$'
no_marker "runner hardening: no entry ran" marker
RUN_ENV="SUITE_EVENT=push" run "$work/pr-only.list" --report-not-run
expect_rc "runner hardening: --report-not-run with no entry for the event" 2

# --- ready-only -------------------------------------------------------------
cat >"$work/ready.list" <<'EOF'
gated | pr | * | ready-only | echo gated-ran
open | pr | * | - | echo open-ran
EOF
RUN_ENV="SUITE_EVENT=pr SUITE_READY=0" run "$work/ready.list"
expect_rc "draft" 0
out_has "draft: the ready-only entry is skipped" '^gated +skipped +-$'
out_lacks "draft: the ready-only entry did not run" '^gated-ran$'
out_has "draft: the other entry ran" '^open-ran$'
summary_has "draft: summary says skipped" '| gated | skipped | - |'
RUN_ENV="SUITE_EVENT=pr" run "$work/ready.list"
out_has "SUITE_READY unset: skipped" '^gated +skipped +-$'
RUN_ENV="SUITE_EVENT=pr SUITE_READY=1" run "$work/ready.list"
out_has "ready: the ready-only entry ran" '^gated-ran$'
out_has "ready: it passed" '^gated +passed +[0-9]+$'

# --- alone entries run after the others, in file order ------------------------
cat >"$work/alone.list" <<'EOF'
solo-1 | pr | * | alone | echo ran >> order; echo solo-1 >> order
plain-1 | pr | * | - | echo plain-1 >> order
solo-2 | pr | * | alone,ready-only | echo solo-2 >> order
plain-2 | pr | * | - | echo plain-2 >> order
EOF
rm -f "$work/order"
RUN_ENV="SUITE_EVENT=pr SUITE_READY=1" run "$work/alone.list"
expect_rc "alone" 0
if [ "$(tr '\n' ' ' <"$work/order")" = "plain-1 plain-2 ran solo-1 solo-2 " ]; then
  pass "alone: order is plain-1 plain-2 solo-1 solo-2"
else
  fail "alone: order was $(tr '\n' ' ' <"$work/order")"
fi
if [ "$(grep -E '^(plain|solo)-[12] ' "$work/out" | awk '{print $1}' | tr '\n' ' ')" = "plain-1 plain-2 solo-1 solo-2 " ]; then
  pass "alone: the table follows the run order"
else
  fail "alone: table order"
  cat "$work/out"
fi

# --- --report-not-run -------------------------------------------------------
rm -f "$work/marker"
cat >"$work/notrun.list" <<'EOF'
a | pr | * | - | touch marker
b | pr | * | ready-only | touch marker
c | push | * | - | touch marker
EOF
RUN_ENV="SUITE_EVENT=pr" run "$work/notrun.list" --report-not-run
expect_rc "not run" 0
no_marker "not run: nothing ran" marker
out_has "not run: a" '^a +not run +-$'
out_has "not run: a ready-only entry too" '^b +not run +-$'
out_lacks "not run: another event's entry is left out" '^c '
out_has "not run: one setup annotation" '^::error title=setup::'
summary_has "not run: summary row" '| a | not run | - |'

# --- a malformed list exits 2 before anything runs ----------------------------
# refuse_case <label> <stderr pattern> : the list is on stdin
refuse_case() {
  local label="$1" pattern="$2"
  rm -f "$work/marker"
  cat >"$work/bad.list"
  RUN_ENV="" run "$work/bad.list"
  expect_rc "$label" 2
  err_has "$label: message" "$pattern"
  no_marker "$label: no entry ran" marker
}
refuse_case "missing field" 'bad.list:2: expected five fields' <<'EOF'
good | pr | * | - | touch marker
short | pr | * | touch marker
EOF
refuse_case "empty command" 'bad.list:2: (expected five fields|a field is empty)' <<'EOF'
good | pr | * | - | touch marker
nocmd | pr | * | - |
EOF
refuse_case "empty name" 'bad.list:2: a field is empty' <<'EOF'
good | pr | * | - | touch marker
 | pr | * | - | touch marker
EOF
refuse_case "duplicate name" "bad.list:2: name 'good' is already used" <<'EOF'
good | pr | * | - | touch marker
good | pr | * | - | touch marker
EOF
refuse_case "bad name" "bad.list:1: name 'two words'" <<'EOF'
two words | pr | * | - | touch marker
EOF
refuse_case "unknown event" "bad.list:2: unknown event 'merge'" <<'EOF'
good | pr | * | - | touch marker
other | pr,merge | * | - | touch marker
EOF
refuse_case "unknown flag" "bad.list:2: unknown flag 'solo'" <<'EOF'
good | pr | * | - | touch marker
other | pr | * | solo | touch marker
EOF
refuse_case "a path filter" "bad.list:2: paths is 'src/\*\*'" <<'EOF'
good | pr | * | - | touch marker
other | pr | src/** | - | touch marker
EOF
refuse_case "no entries" 'no entries' <<'EOF'
# only a comment
EOF

# --- usage ------------------------------------------------------------------
(cd "$work" && bash "$runner") >"$work/out" 2>"$work/err"
rc=$?
expect_rc "no arguments" 2
RUN_ENV="" run "$work/absent.list"
expect_rc "a list that does not exist" 2
RUN_ENV="" run "$work/ok.list" --verbose
expect_rc "an unknown option" 2

# --- the committed lists parse ------------------------------------------------
for name in static-checks debug-suites release-suites validate-plugins eval-plugins; do
  RUN_ENV="SUITE_EVENT=pr" run "$here/$name.list" --report-not-run
  expect_rc "$name.list parses" 0
done
RUN_ENV="SUITE_EVENT=pr" run "$here/static-checks.list" --report-not-run
if [ "$(grep -E ' not run ' "$work/out" | tail -n 1 | awk '{print $1}')" = "tsuku-distributed-install" ]; then
  pass "static-checks.list ends with tsuku-distributed-install"
else fail "static-checks.list does not end with tsuku-distributed-install"; fi
RUN_ENV="SUITE_EVENT=pr" run "$here/debug-suites.list" --report-not-run
if [ "$(grep -E ' not run ' "$work/out" | tail -n 1 | awk '{print $1}')" = "bash-sh-reproduction" ]; then
  pass "debug-suites.list ends with bash-sh-reproduction"
else fail "debug-suites.list does not end with bash-sh-reproduction"; fi
for cost in retention-cost attempts-cost precedent-cost pool-tick-cost; do
  if grep -qE "^$cost \| [a-z,]+ \| \* \| alone \| " "$here/release-suites.list"; then
    pass "release-suites.list flags $cost alone"
  else fail "release-suites.list does not flag $cost alone"; fi
done

# --- dropped-check guard: the committed lists hold their pinned entries --------
# One line per list and event: the list, the event, then every entry the
# runner reports for that event, in the order it runs them. Removing an entry,
# or taking an event off one, fails here; a change that means to do either
# edits this table in the same commit, where a reviewer sees it. The three
# validate.yml lists run on pull requests and on pushes to main, the two
# plugin lists on pull requests alone.
static_names="check-artifacts run-suites-test workflow-reservations-test fmt clippy reader-write-guard decider-checks reader-version audit poll-forge-neutral inline-evidence test-crate-rules run-tests-test release-required-checks check-needs-test smoke-render-test tsuku-distributed-install"
debug_names="stability-tests pin-compat-v0-23 bash-sh-reproduction"
release_names="decider-compat-v0-12-2 failure-reporting-compat-v0-14-1 ci-wait-stale-keys-compat-v0-14-1 decider-checks-compat-v0-14-1 value-routing-compat-v0-14-1 check-lifecycle-compat-v0-14-1 pool-compat-v0-38-0 classifier-stability-compat-v0-12-2 classifier-stability-compat-v0-13-0 classifier-stability-compat-v0-59-1 classifier-stability-compat-v0-63-0 release-test-binaries session-list retention-cost attempts-cost precedent-cost pool-tick-cost"
# ci-downloads runs on pull requests only, so it is in the pr pin alone.
static_pr_names="${static_names% tsuku-distributed-install} ci-downloads tsuku-distributed-install"
pins() {
  echo "static-checks pr $static_pr_names"
  echo "static-checks push $static_names"
  echo "debug-suites pr $debug_names"
  echo "debug-suites push $debug_names"
  echo "release-suites pr $release_names"
  echo "release-suites push $release_names"
  echo "validate-plugins pr template-compilation hook-smoke-test schema-validation"
  echo "eval-plugins pr eval-coverage no-hooks"
}

# pin_mismatches <dir> : one line per list and event whose entries in <dir>
# differ from the pin; nothing when every list matches.
pin_mismatches() {
  local dir="$1" list event want got
  while read -r list event want <&3; do
    RUN_ENV="SUITE_EVENT=$event" run "$dir/$list.list" --report-not-run
    got="$(grep -E ' not run +-$' "$work/out" | awk '{print $1}' | tr '\n' ' ')"
    got="${got% }"
    if [ "$got" != "$want" ]; then
      echo "$list.list on $event: has '$got', pinned '$want'"
    fi
  done 3<<EOF
$(pins)
EOF
}

# swallowed_failures <dir> : every entry line of the lists in <dir> whose
# command falls back to something that always succeeds. The alternatives are
# the ones scripts/check-workflow-reservations.sh flags on a changed line.
swallowed_failures() {
  grep -HnE '\|\| *(echo|true|:|exit|\{)' "$1"/*.list | grep -vE '^[^:]*:[0-9]+: *#'
}

found="$(pin_mismatches "$here")"
if [ -z "$found" ]; then pass "dropped-check guard: every committed list holds its pinned entries on each event"; else
  fail "dropped-check guard: a committed list differs from its pin"
  echo "$found"
fi
found="$(swallowed_failures "$here")"
if [ -z "$found" ]; then pass "dropped-check guard: no committed entry falls back to a command that always succeeds"; else
  fail "dropped-check guard: a committed entry falls back to a command that always succeeds"
  echo "$found"
fi

# The guard catches each way a check can go quiet: on a copy of the lists,
# delete a line, narrow an entry's events, and append a fallback.
# mutated <label> <sed expression for static-checks.list> : a fresh copy of
# the committed lists in $work/lists with that one edit made.
mutated() {
  rm -rf "$work/lists"
  mkdir "$work/lists"
  cp "$here"/*.list "$work/lists/"
  sed "$2" "$here/static-checks.list" >"$work/lists/static-checks.list"
  if cmp -s "$here/static-checks.list" "$work/lists/static-checks.list"; then
    fail "$1: the edit changed nothing, so the case tests nothing"
  fi
}
mutated "dropped-check guard: a deleted list line" '/^fmt | /d'
if [ -n "$(pin_mismatches "$work/lists")" ]; then pass "dropped-check guard: a deleted list line fails the pin"; else
  fail "dropped-check guard: a deleted list line passed the pin"
fi
mutated "dropped-check guard: a narrowed event" 's/^clippy | pr,push | /clippy | pr | /'
found="$(pin_mismatches "$work/lists")"
if [ "$(printf '%s\n' "$found" | grep -c '^static-checks.list on push: ')" -eq 1 ]; then
  pass "dropped-check guard: an entry taken off the push event fails the pin"
else
  fail "dropped-check guard: an entry taken off the push event passed the pin"
  echo "$found"
fi
# The fallback is put together here so this file holds no line the
# reservations check would flag as one.
or='|''|'
mutated "dropped-check guard: an appended fallback" "s/^\\(audit | .*\\)\$/\\1 $or true/"
if [ -z "$(pin_mismatches "$work/lists")" ] && [ -n "$(swallowed_failures "$work/lists")" ]; then
  pass "dropped-check guard: a fallback appended to an entry's command is caught"
else
  fail "dropped-check guard: a fallback appended to an entry's command was not caught"
fi

echo
if [ "$fails" -eq 0 ]; then
  echo "run-suites_test: all cases passed"
  exit 0
fi
echo "run-suites_test: $fails case(s) failed"
exit 1
