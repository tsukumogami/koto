#!/usr/bin/env bash
# audit_test.sh - checks scripts/ci/audit.sh with git and cargo stubbed
#
# The stubs sit first on PATH: `git` writes what the case asks for into the
# clone's destination (an empty directory, a crates/ with no advisory, a good
# clone, or a failure before a good clone), and `cargo` records each call and
# exits with CARGO_STATUS. Pauses are zero. Checks that an empty or partial
# clone fails every attempt with the ::error line and never runs cargo audit,
# that a clone failing once is retried, and that an advisory finding fails
# the entry once with cargo's status and no download message.
#
# Usage: scripts/ci/audit_test.sh   (exit 0 when every case passes)
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

failures=0
fail() { echo "FAIL: $1"; failures=$((failures + 1)); }
pass() { echo "PASS: $1"; }

mkdir "$work/bin"
cat >"$work/bin/git" <<'STUB'
#!/usr/bin/env bash
n=$(($(cat "$AUDIT_STUB_DIR/git-calls") + 1))
echo "$n" >"$AUDIT_STUB_DIR/git-calls"
dest="${!#}"
mode="$AUDIT_STUB_GIT"
if [ "$mode" = flaky ]; then
  if [ "$n" -eq 1 ]; then exit 128; fi
  mode=good
fi
case "$mode" in
  fail) exit 128 ;;
  empty) mkdir -p "$dest" ;;
  no-advisories) mkdir -p "$dest/crates/somecrate" ;;
  good) mkdir -p "$dest/crates/somecrate" && echo advisory >"$dest/crates/somecrate/RUSTSEC-2020-0001.md" ;;
esac
STUB
cat >"$work/bin/cargo" <<'STUB'
#!/usr/bin/env bash
echo "$*" >>"$AUDIT_STUB_DIR/cargo-calls"
exit "${CARGO_STATUS:-0}"
STUB
chmod +x "$work/bin/git" "$work/bin/cargo"

# run_case <git mode> <cargo status>: sets out, status, git_calls, cargo_calls.
run_case() {
  echo 0 >"$work/git-calls"
  : >"$work/cargo-calls"
  status=0
  out="$(env -u CI_INJECT_DOWNLOAD_FAILURE PATH="$work/bin:$PATH" AUDIT_STUB_DIR="$work" \
    AUDIT_STUB_GIT="$1" CARGO_STATUS="$2" RETRY_DOWNLOAD_PAUSES="0 0" \
    bash "$root/scripts/ci/audit.sh" 2>&1)" || status=$?
  git_calls="$(cat "$work/git-calls")"
  cargo_calls="$(wc -l <"$work/cargo-calls" | tr -d ' ')"
}

error_line='::error title=download::downloading rustsec-advisory-db main failed after 3 attempts'

for mode in empty no-advisories fail; do
  run_case "$mode" 0
  if [ "$status" -ne 0 ] && [ "$git_calls" -eq 3 ] && [ "$cargo_calls" -eq 0 ] &&
    printf '%s\n' "$out" | grep -qxF "$error_line"; then
    pass "a clone that is $mode fails all 3 attempts, names the download and never runs cargo audit"
  else
    fail "clone $mode: status $status, git calls $git_calls, cargo calls $cargo_calls; output: $out"
  fi
done

run_case good 0
if [ "$status" -eq 0 ] && [ "$git_calls" -eq 1 ] && [ "$cargo_calls" -eq 1 ] && [ -z "$out" ] &&
  grep -qE '^audit --no-fetch --db .*/advisory-db$' "$work/cargo-calls"; then
  pass "a good clone runs cargo audit --no-fetch --db once, silently"
else
  fail "good clone: status $status, git calls $git_calls, cargo calls $cargo_calls; output: $out; cargo: $(cat "$work/cargo-calls")"
fi

run_case flaky 0
if [ "$status" -eq 0 ] && [ "$git_calls" -eq 2 ] && [ "$cargo_calls" -eq 1 ] &&
  printf '%s\n' "$out" | grep -qxF '::warning title=download::rustsec-advisory-db main: attempt 1 of 3 failed; retrying in 0s'; then
  pass "a clone that fails once is retried, then the audit runs once"
else
  fail "flaky clone: status $status, git calls $git_calls, cargo calls $cargo_calls; output: $out"
fi

run_case good 1
if [ "$status" -eq 1 ] && [ "$git_calls" -eq 1 ] && [ "$cargo_calls" -eq 1 ] &&
  ! printf '%s\n' "$out" | grep -q 'download'; then
  pass "an advisory finding fails the entry once, with cargo's status and no download message"
else
  fail "advisory finding: status $status, git calls $git_calls, cargo calls $cargo_calls; output: $out"
fi

if [ "$failures" -ne 0 ]; then
  echo "audit_test: $failures case(s) failed"
  exit 1
fi
echo "audit_test: all cases passed"
