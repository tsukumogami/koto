#!/usr/bin/env bash
#
# run-tests_test.sh - tests for scripts/run-tests.sh's cargo test fallback
#
# Without a cargo-nextest, run-tests.sh runs `cargo test` serially. That run
# must not stop at the first failing test binary: every later binary still
# runs, and the script still exits non-zero.
#
# Each case runs a copy of run-tests.sh, with .config/nextest.toml beside it,
# over a throwaway crate built in a mktemp directory by the real cargo. The
# crate has no dependencies and two integration test binaries: a_fails, which
# fails when RUN_TESTS_FIXTURE_FAIL is set, and b_marks, which cargo runs
# after it and which writes a marker file. A `cargo` shim first on PATH fails
# `cargo nextest ...` and hands every other call to the real cargo, so the
# script takes its fallback whether or not this host has nextest.
#
# Usage: scripts/run-tests_test.sh
#
# Needs cargo and a Rust toolchain; builds offline, with no network.
# Exit 0 when every case passes, 1 otherwise.

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

pass=0
fail=0
ok() { pass=$((pass + 1)); echo "ok   $1"; }
not_ok() { fail=$((fail + 1)); echo "FAIL $1"; [ -n "${2:-}" ] && printf '%s\n' "$2" | sed 's/^/     /'; }

REAL_CARGO=$(command -v cargo) || { echo "run-tests_test: no cargo on PATH" >&2; exit 1; }

WORK=$(mktemp -d "${TMPDIR:-/tmp}/run-tests-test.XXXXXX") || { echo "mktemp failed" >&2; exit 1; }
trap 'rm -rf "$WORK"' EXIT

# --- the cargo shim -----------------------------------------------------------

mkdir -p "$WORK/bin"
cat >"$WORK/bin/cargo" <<SHIM
#!/usr/bin/env bash
if [ "\${1:-}" = nextest ]; then
  echo "error: no such command: nextest" >&2
  exit 101
fi
exec "$REAL_CARGO" "\$@"
SHIM
chmod +x "$WORK/bin/cargo"

# --- the throwaway crate ------------------------------------------------------

CRATE="$WORK/crate"
mkdir -p "$CRATE/src" "$CRATE/tests" "$CRATE/scripts" "$CRATE/.config"
cp "$SCRIPT_DIR/run-tests.sh" "$CRATE/scripts/run-tests.sh"
cp "$REPO_DIR/.config/nextest.toml" "$CRATE/.config/nextest.toml"

cat >"$CRATE/Cargo.toml" <<'TOML'
[package]
name = "run-tests-fixture"
version = "0.0.0"
edition = "2021"
publish = false

[lib]
path = "src/lib.rs"
test = false
doctest = false

[workspace]
TOML
: >"$CRATE/src/lib.rs"

cat >"$CRATE/tests/a_fails.rs" <<'RS'
#[test]
fn first_binary() {
    assert!(
        std::env::var_os("RUN_TESTS_FIXTURE_FAIL").is_none(),
        "a_fails fails on purpose"
    );
}
RS

cat >"$CRATE/tests/b_marks.rs" <<'RS'
#[test]
fn later_binary() {
    let marker = std::env::var("RUN_TESTS_FIXTURE_MARKER").unwrap();
    std::fs::write(marker, "ran\n").unwrap();
}
RS

# run-tests.sh runs `cargo test --locked`, so the lockfile has to exist first.
# The crate has no dependencies, so this needs no network.
if ! lock_out=$(cd "$CRATE" && CARGO_TARGET_DIR="$WORK/target" "$REAL_CARGO" generate-lockfile --offline 2>&1); then
  echo "run-tests_test: could not write the fixture's lockfile:" >&2
  printf '%s\n' "$lock_out" >&2
  exit 1
fi

# Runs the copied script in the crate with the shim first on PATH.
# Sets rc and out (stdout and stderr together). Its arguments are extra
# VAR=value assignments passed to env. CARGO_TERM_COLOR=never keeps cargo's
# "Running" lines plain text, which the ordering check greps; CI sets it to
# always, and the escape codes would hide the match.
run_script() {
  rm -f "$WORK/marker"
  out=$(cd "$CRATE" && env PATH="$WORK/bin:$PATH" CARGO_TARGET_DIR="$WORK/target" \
    CARGO_TERM_COLOR=never RUN_TESTS_FIXTURE_MARKER="$WORK/marker" "$@" bash scripts/run-tests.sh 2>&1)
  rc=$?
}

# --- an early binary fails ----------------------------------------------------

run_script RUN_TESTS_FIXTURE_FAIL=1

if printf '%s\n' "$out" | grep -q 'cargo-nextest not found'; then
  ok "fail case: the script took its cargo test fallback"
else
  not_ok "fail case: the script did not take its cargo test fallback" "$out"
fi

if printf '%s\n' "$out" | grep -q 'a_fails fails on purpose'; then
  ok "fail case: the first binary, a_fails, failed"
else
  not_ok "fail case: a_fails did not fail, so the case proves nothing" "$out"
fi

if [ -f "$WORK/marker" ]; then
  ok "fail case: the later binary, b_marks, still ran"
else
  not_ok "fail case: the later test binary never ran after a_fails failed" "$out"
fi

if [ "$rc" -ne 0 ]; then
  ok "fail case: the script exited non-zero ($rc)"
else
  not_ok "fail case: the script exited 0 although a test failed" "$out"
fi

# --- everything passes --------------------------------------------------------

run_script

if [ "$rc" -eq 0 ]; then
  ok "pass case: the script exited 0"
else
  not_ok "pass case: the script exited $rc with every test passing" "$out"
fi

if [ -f "$WORK/marker" ]; then
  ok "pass case: b_marks ran"
else
  not_ok "pass case: b_marks never ran" "$out"
fi

# The fail case relies on cargo running a_fails before b_marks.
first=$(printf '%s\n' "$out" | grep -nE 'Running tests/a_fails\.rs' | head -n 1 | cut -d: -f1)
second=$(printf '%s\n' "$out" | grep -nE 'Running tests/b_marks\.rs' | head -n 1 | cut -d: -f1)
if [ -n "$first" ] && [ -n "$second" ] && [ "$first" -lt "$second" ]; then
  ok "pass case: cargo ran a_fails before b_marks"
else
  not_ok "pass case: cargo did not run a_fails before b_marks" "$out"
fi

echo
echo "$pass passed, $fail failed"
[ "$fail" -eq 0 ]
