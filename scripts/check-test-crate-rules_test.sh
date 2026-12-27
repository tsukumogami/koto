#!/usr/bin/env bash
#
# check-test-crate-rules_test.sh - the test-crate rules check, on the tree, on
# the shared cases, and from the pre-commit hook
#
# The first case runs the check against this repository, so one CI step covers
# both the scan and its own regressions. Then it runs on every tree of
# tests/fixtures/test-crate-rules.txt, whose header has the format, and must
# refuse the files each case names and no other. tests/test_home_env.rs and
# tests/koto_command_env.rs hold the suite's own rules to the same cases. Last,
# scripts/pre-commit runs in a scratch repository, with a stand-in cargo.
#
# Usage: scripts/check-test-crate-rules_test.sh
#
# Exit 0 when every case passes, 1 otherwise. Needs git.

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHECK="$SCRIPT_DIR/check-test-crate-rules.sh"
CASES="$SCRIPT_DIR/../tests/fixtures/test-crate-rules.txt"

PASS_COUNT=0
FAIL_COUNT=0
pass() { echo "PASS: $*"; PASS_COUNT=$((PASS_COUNT + 1)); }
fail() { echo "FAIL: $*"; FAIL_COUNT=$((FAIL_COUNT + 1)); }

WORKDIR=$(mktemp -d "${TMPDIR:-/tmp}/test-crate-rules.XXXXXX") || { echo "mktemp failed" >&2; exit 1; }
trap 'rm -rf "$WORKDIR"' EXIT

# check <root>: runs the check over a tree; sets OUT and RC, and REFUSED to
# the "<rule> <path>" pairs it printed, sorted.
OUT=""
RC=0
REFUSED=""
check() {
  OUT=$(bash "$CHECK" "$1" 2>&1)
  RC=$?
  REFUSED=$(printf '%s\n' "$OUT" | sed -n 's/^\([^ ]*\): \[\([a-z-]*\)\] .*/\2 \1/p' | LC_ALL=C sort)
}

# --- the tree -----------------------------------------------------------------

out=$(bash "$CHECK" 2>&1)
rc=$?
if [ "$rc" -eq 0 ] && [ -z "$out" ]; then
  pass "the repository's test files keep both rules"
else
  fail "the repository's test files break a rule (exit $rc):
$out"
fi

# --- the shared cases ---------------------------------------------------------

# read_cases <file> <out>: writes case <n>'s files to <out>/<n>/tree, its name
# to <out>/<n>/name and its refused files to <out>/<n>/refused. Any line it
# can't place is an error, so a damaged file is never read as fewer cases.
read_cases() {
  local line n=0 file="" dir="" path
  while IFS= read -r line || [ -n "$line" ]; do
    case "$line" in
      "== case: "?*)
        n=$((n + 1))
        file=""
        dir="$2/$n"
        mkdir -p "$dir/tree"
        [ "$n" -eq 1 ] || cp -R "$2/1/tree/." "$dir/tree"
        printf '%s\n' "${line#== case: }" >"$dir/name"
        : >"$dir/refused"
        ;;
      "== refused: test-home "?* | "== refused: koto-command "?*)
        if [ -z "$dir" ] || [ -n "$file" ]; then echo "out of place: $line"; return 1; fi
        printf '%s\n' "${line#== refused: }" >>"$dir/refused"
        ;;
      "== file: "?*)
        if [ -z "$dir" ]; then echo "out of place: $line"; return 1; fi
        path="${line#== file: }"
        file="$dir/tree/$path"
        mkdir -p "$(dirname "$file")"
        : >"$file"
        ;;
      "== "*) echo "not understood: $line"; return 1 ;;
      *)
        if [ -n "$file" ]; then
          printf '%s\n' "$line" >>"$file"
        elif [ -n "$dir" ] && [ -n "$line" ]; then
          echo "out of place: $line"
          return 1
        fi
        ;;
    esac
  done <"$1"
  [ "$n" -gt 0 ] || { echo "no case in $1"; return 1; }
}

mkdir "$WORKDIR/cases"
if ! out=$(read_cases "$CASES" "$WORKDIR/cases" 2>&1); then
  fail "tests/fixtures/test-crate-rules.txt could not be read: $out"
fi

clean=0
for_home=0
for_command=0
i=1
while [ -d "$WORKDIR/cases/$i" ]; do
  dir="$WORKDIR/cases/$i"
  name=$(cat "$dir/name")
  want=$(LC_ALL=C sort "$dir/refused")
  want_rc=1
  if [ -z "$want" ]; then
    want_rc=0
    clean=$((clean + 1))
  fi
  case "$want" in *test-home*) for_home=$((for_home + 1)) ;; esac
  case "$want" in *koto-command*) for_command=$((for_command + 1)) ;; esac
  check "$dir/tree"
  if [ "$RC" -eq "$want_rc" ] && [ "$REFUSED" = "$want" ]; then
    pass "$name: ${want:-let through}"
  else
    fail "$name: expected exit $want_rc and [$want], got exit $RC: [$OUT]"
  fi
  i=$((i + 1))
done
if [ "$clean" -ge 1 ] && [ "$for_home" -ge 1 ] && [ "$for_command" -ge 1 ]; then
  pass "the cases hold trees that pass and trees each rule refuses"
else
  fail "the cases hold $clean trees that pass, $for_home for test-home and $for_command for koto-command; each must be at least 1"
fi

# A case file that is damaged, empty or missing is an error.
damaged() { # <name> <text>
  printf '%s' "$2" >"$WORKDIR/damaged.txt"
  mkdir "$WORKDIR/damaged-$1"
  if read_cases "$WORKDIR/damaged.txt" "$WORKDIR/damaged-$1" >/dev/null 2>&1; then
    fail "a case file with $1 was read as if it were whole"
  else
    pass "a case file with $1 is an error"
  fi
}
damaged nothing ""
damaged only-comments "# a comment
"
damaged an-unknown-instruction "== case: a
== refuse: test-home tests/case.rs
"
damaged an-unknown-rule "== case: a
== refused: home tests/case.rs
"
damaged a-file-before-any-case "== file: tests/case.rs
"
if read_cases "$WORKDIR/no-such-file" "$WORKDIR/cases" >/dev/null 2>&1; then
  fail "a missing case file was read as if it were whole"
else
  pass "a missing case file is an error"
fi

# --- what it says -------------------------------------------------------------

says() { # <label> <text the output must hold, one line or more>
  if [[ "$OUT" == *"$2"* ]]; then pass "$1"; else fail "$1: not in [$OUT]"; fi
}
tree="$WORKDIR/says"
cp -R "$WORKDIR/cases/1/tree" "$tree"
echo 'env!("CARGO_BIN_EXE_koto")' >"$tree/tests/case.rs"
check "$tree"
says "a missing include names the file" 'tests/case.rs: [test-home] '
says "a missing include gives the line to add" '#[path = "support/test_home.rs"]'
says "a missing include names the module for a file that runs koto" 'if it runs koto, the same two for koto_command'
says "a bypass names the file" 'tests/case.rs: [koto-command] '
says "a bypass names the helpers to use" 'koto_command::koto() or koto_command::koto_std()'
echo '' >"$tree/src/lib.rs"
check "$tree"
says "src/lib.rs is told to include the module for tests only" '    #[cfg(test)]
    #[path = "../tests/support/test_home.rs"]'

# --- trees and arguments it can't check ---------------------------------------

exits_2() { # <label> <arguments...>
  local label="$1"
  shift
  bash "$CHECK" "$@" >/dev/null 2>&1
  RC=$?
  if [ "$RC" -eq 2 ]; then pass "$label exits 2"; else fail "$label exited $RC, expected 2"; fi
}
mkdir -p "$WORKDIR/empty" "$WORKDIR/one/tests"
echo '#[path = "support/test_home.rs"]' >"$WORKDIR/one/tests/a.rs"
exits_2 "a tree with no tests/" "$WORKDIR/empty"
exits_2 "a tree with one crate" "$WORKDIR/one"
exits_2 "a missing root" "$WORKDIR/no-such-dir"
exits_2 "a second argument" "$WORKDIR" "$WORKDIR"

# --- the pre-commit hook ------------------------------------------------------

# The caller may be a git hook itself, whose GIT_* variables would send these
# commands to its own repository.
for name in $(compgen -v GIT_); do unset "$name"; done
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1

REPO="$WORKDIR/repo"
cp -R "$WORKDIR/cases/1/tree" "$REPO"
mkdir -p "$REPO/scripts" "$WORKDIR/bin"
cp "$CHECK" "$REPO/scripts/"
echo "readme" >"$REPO/README"
# The stand-in formatter: records that it ran, and replaces a marker.
cat >"$WORKDIR/bin/cargo" <<'EOF'
#!/bin/sh
echo "cargo $*" >>"$HOOK_LOG"
for f in tests/*.rs; do
  sed 's/UNFORMATTED/formatted/' "$f" >"$f.new" && cat "$f.new" >"$f"
  unlink "$f.new"
done
EOF
chmod +x "$WORKDIR/bin/cargo"
export HOOK_LOG="$WORKDIR/hook.log"
: >"$HOOK_LOG"

in_repo() { git -C "$REPO" -c user.name=t -c user.email=t@example.com -c commit.gpgsign=false "$@"; }
{
  in_repo init -q &&
    in_repo add . &&
    in_repo commit -q -m base &&
    cp "$SCRIPT_DIR/pre-commit" "$REPO/.git/hooks/pre-commit" &&
    chmod +x "$REPO/.git/hooks/pre-commit"
} || fail "the scratch repository could not be made"

# commit: tries to commit what is staged; sets OUT and RC.
commit() {
  : >"$HOOK_LOG"
  OUT=$(PATH="$WORKDIR/bin:$PATH" in_repo commit -q -m change 2>&1)
  RC=$?
}
stopped() { # <label> <text the output must hold>
  if [ "$RC" -ne 0 ] && grep -q -F -- "$2" <<<"$OUT"; then
    pass "hook: $1 is stopped"
  else
    fail "hook: $1: expected a stopped commit saying [$2], got exit $RC: [$OUT]"
  fi
  in_repo reset -q --hard
}
went_through() { # <label>
  if [ "$RC" -eq 0 ]; then pass "hook: $1 goes through"; else
    fail "hook: $1: exit $RC: [$OUT]"
    in_repo reset -q --hard
  fi
}

echo 'fn a() {}' >"$REPO/tests/new.rs"
in_repo add tests/new.rs
commit
stopped "a crate without the include" 'tests/new.rs: [test-home] '

printf '%s\n' '#[path = "support/koto_command.rs"]' 'mod koto_command;' \
  'fn a() { Command::new(koto_command::koto_bin()); }' >"$REPO/tests/new.rs"
in_repo add tests/new.rs
commit
stopped "a command built without the helpers" 'tests/new.rs: [koto-command] '

in_repo mv tests/support/koto_command.rs tests/support/renamed.rs
commit
stopped "a rename that breaks a rule" 'tests/support/renamed.rs: [koto-command] '

printf '%s\n' '#[path = "support/test_home.rs"]' 'mod test_home;' '// UNFORMATTED' >"$REPO/tests/new.rs"
in_repo add tests/new.rs
commit
went_through "a crate with the include"
if [ "$(cat "$HOOK_LOG")" = "cargo fmt" ] && in_repo show HEAD:tests/new.rs | grep -q '^// formatted$'; then
  pass "hook: formats and stages the result"
else
  fail "hook: the committed file is not the formatted one: [$(cat "$HOOK_LOG")] [$(in_repo show HEAD:tests/new.rs)]"
fi

echo 'fn a() {}' >"$REPO/tests/unfinished.rs"
echo '// more' >>"$REPO/tests/new.rs"
in_repo add tests/new.rs
commit
went_through "a good commit beside an unstaged file that breaks a rule"

in_repo add -N tests/unfinished.rs
echo '// more' >>"$REPO/tests/new.rs"
in_repo add tests/new.rs
commit
went_through "a good commit beside such a file marked with git add -N"
in_repo reset -q

# A git of which one command fails: the message names that one.
REAL_GIT=$(command -v git)
cat >"$WORKDIR/bin/git" <<EOF
#!/bin/sh
[ "\$1" = "\$BROKEN" ] && exit 128
exec "$REAL_GIT" "\$@"
EOF
chmod +x "$WORKDIR/bin/git"
for broken in diff hash-object checkout-index; do
  echo '// more' >>"$REPO/tests/new.rs"
  in_repo add tests/new.rs
  OUT=$(cd "$REPO" && BROKEN=$broken PATH="$WORKDIR/bin:$PATH" sh .git/hooks/pre-commit 2>&1)
  RC=$?
  stopped "a commit where git $broken fails" "commit stopped: git $broken could not"
done
unlink "$WORKDIR/bin/git"

# From here on the check itself is one that can only fail, so a commit goes
# through only when the hook doesn't start it.
echo 'echo "stand-in check ran"; exit 2' >"$REPO/scripts/check-test-crate-rules.sh"
echo "more" >>"$REPO/README"
in_repo add README
commit
went_through "a commit with no Rust file, without starting the check,"
if [ -s "$HOOK_LOG" ]; then fail "hook: a commit with no Rust file ran cargo"; else pass "hook: a commit with no Rust file runs no cargo"; fi

echo '// again' >>"$REPO/tests/new.rs"
in_repo add tests/new.rs
commit
stopped "a commit the check can't check" 'could not check the staged test files'

in_repo rm -q scripts/check-test-crate-rules.sh
commit
stopped "a commit that removes the check" 'it removes scripts/check-test-crate-rules.sh'
in_repo rm -q --cached scripts/check-test-crate-rules.sh
commit
stopped "a commit that removes the check but keeps the file" 'it removes scripts/check-test-crate-rules.sh'

unlink "$REPO/scripts/check-test-crate-rules.sh"
echo '// again' >>"$REPO/tests/new.rs"
in_repo add tests/new.rs
commit
stopped "a test commit with the check gone from the work tree" 'is missing from the work tree'

# A branch from before the check, made without the hook.
unlink "$REPO/.git/hooks/pre-commit"
in_repo rm -q scripts/check-test-crate-rules.sh
in_repo commit -q -m "a branch without the check"
cp "$SCRIPT_DIR/pre-commit" "$REPO/.git/hooks/pre-commit"
echo '// again' >>"$REPO/tests/new.rs"
in_repo add tests/new.rs
commit
went_through "a test commit on a branch without the check"

echo
echo "Results: $PASS_COUNT passed, $FAIL_COUNT failed"
[ "$FAIL_COUNT" -eq 0 ] || exit 1
exit 0
