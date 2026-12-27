#!/usr/bin/env bash
#
# check-test-crate-rules.sh - the two rules a new test file most often breaks,
# checked in about a second and without a cargo build
#
#   test-home     every tests/*.rs includes tests/support/test_home.rs, itself
#                 or through koto_command.rs or host_session.rs, so its tests
#                 run with a HOME of their own. Those two modules and
#                 src/lib.rs must include test_home.rs too.
#   koto-command  no file under tests/ but tests/support/koto_command.rs
#                 builds a koto command without that module's helpers, which
#                 take the caller's KOTO_SESSION_* variables out.
#
# The authority on both is the test suite:
# every_test_crate_gets_the_test_home_module in tests/test_home_env.rs and
# every_test_builds_its_koto_command_through_the_helper in
# tests/koto_command_env.rs. This check says the same thing sooner, from
# scripts/pre-commit and from the static checks. tests/fixtures/test-crate-rules.txt
# keeps them in step: scripts/check-test-crate-rules_test.sh holds this script to
# the wanted result of each case there, and the two test files hold both their
# own rule and this script to it. Change a pattern here and there together,
# with a case that shows the difference.
#
# Like those tests, it reads each file with its whitespace taken out, so an
# attribute or a call that rustfmt split over lines still counts, and it reads
# text, not Rust: a match in a comment counts too. Only ASCII whitespace is
# taken out here, as awk knows no other: a call split by another kind, which
# rustfmt never writes, is refused by the tests only.
#
# Usage:
#   scripts/check-test-crate-rules.sh          the repository's own tree
#   scripts/check-test-crate-rules.sh ROOT     the same paths under ROOT
#
# Each refused file is printed as "path: [rule] what is wrong; what to do".
# Exit 0 when there is none, 1 when there is one or more, 2 on a usage error or
# when there was nothing to read. Runs on Bash 3.2 and any POSIX awk and find.

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

case "${1:-}" in
  -h|--help) sed -n '2,/^$/{s/^# \{0,1\}//;p;}' "$0"; exit 0 ;;
esac

if [ "$#" -gt 1 ]; then
  echo "usage: check-test-crate-rules.sh [ROOT]" >&2
  exit 2
fi
cd "${1:-$SCRIPT_DIR/..}" || exit 2

[ -d tests ] || { echo "check-test-crate-rules.sh: no tests/ directory under $PWD; nothing was read" >&2; exit 2; }
# -L and ?*.rs pick the files the tests pick: they follow links, and to them a
# file named only ".rs" has no extension.
if ! FILES=$(find -L tests -type f -name '?*.rs' | LC_ALL=C sort); then
  echo "check-test-crate-rules.sh: listing $PWD/tests failed" >&2
  exit 2
fi
# The tests refuse a tree with fewer than two crates too: it means the search
# is broken, not that every crate is fine.
if [ "$(printf '%s\n' "$FILES" | grep -c '^tests/[^/]*$')" -lt 2 ]; then
  echo "check-test-crate-rules.sh: fewer than two test crates under $PWD/tests; nothing was checked" >&2
  exit 2
fi
[ -f src/lib.rs ] && FILES="src/lib.rs
$FILES"

# squashed: one line per file, its path, a tab, and its text without
# whitespace. An empty file gives no line.
squashed() {
  printf '%s\n' "$FILES" | tr '\n' '\0' | LC_ALL=C xargs -0 awk '
    FNR == 1 { if (open) printf "\n"; open = 1; printf "%s\t", FILENAME }
    { gsub(/[ \t\r\f\v]/, ""); printf "%s", $0 }
    END { if (open) printf "\n" }'
}

# The second awk reads the file list, an empty line, then the squashed files,
# so a file that gave no line still counts as including nothing.
if ! FOUND=$({ printf '%s\n\n' "$FILES"; squashed; } | LC_ALL=C awk '
  function bypass(file, what) {
    printf "%s: [koto-command] %s; build the command with koto_command::koto() or koto_command::koto_std() from tests/support/koto_command.rs, and pass a process that runs koto itself through koto_command::scrub()\n", file, what
  }
  function no_home(file, what) {
    printf "%s: [test-home] %s; add these lines to it%s:\n%s    #[path = \"%s\"]\n    mod test_home;\n", file, what, (file ~ /^tests\/[^\/]*$/ ? ", or, if it runs koto, the same two for koto_command in place of test_home" : ""), (file == "src/lib.rs" ? "    #[cfg(test)]\n" : ""), line_for(file)
  }
  function line_for(file) {
    if (file == "src/lib.rs") return "../tests/support/test_home.rs"
    if (file ~ /^tests\/support\//) return "test_home.rs"
    return "support/test_home.rs"
  }
  !listed && $0 == "" { listed = 1; next }
  !listed { files[++n] = $0; next }
  {
    tab = index($0, "\t")
    file = substr($0, 1, tab - 1)
    text = substr($0, tab + 1)
    if (text ~ /#\[path="(\.\.\/tests\/)?(support\/)?test_home\.rs"\]/) home[file] = 1
    if (text ~ /#\[path="(\.\.\/tests\/)?(support\/)?(koto_command|host_session)\.rs"\]/) carried[file] = 1
    if (file == "src/lib.rs" || file == "tests/support/koto_command.rs") next
    if (text ~ /cargo_bin\("koto"\)/)
      bypass(file, "names the binary through assert_cmd")
    if (text ~ /CARGO_BIN_EXE_koto/)
      bypass(file, "names the binary through the path variable Cargo sets")
    if (text ~ /Command::new\(&?(crate::)?koto_command::koto_bin\(\)/)
      bypass(file, "builds a Command on the path koto_bin() returns")
  }
  END {
    for (i = 1; i <= n; i++)
      if (files[i] ~ /^tests\/[^\/]*$/ && !(files[i] in home) && !(files[i] in carried))
        no_home(files[i], "includes none of support/test_home.rs, support/koto_command.rs and support/host_session.rs, so its tests run with the HOME of whoever runs them")
    split("tests/support/koto_command.rs tests/support/host_session.rs src/lib.rs", carriers, " ")
    for (i = 1; i <= 3; i++)
      if (!(carriers[i] in home))
        no_home(carriers[i], "no longer includes test_home.rs, so the tests that rely on it run with the HOME of whoever runs them")
  }'); then
  echo "check-test-crate-rules.sh: reading $PWD/tests failed" >&2
  exit 2
fi

[ -z "$FOUND" ] && exit 0
printf '%s\n' "$FOUND"
exit 1
