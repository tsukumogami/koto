#!/usr/bin/env bash
# merge-lcov_test.sh - tests for scripts/ci/merge-lcov.sh
#
# Merges small lcov fixtures and checks the union of lines and functions, the
# summed hit counts, the recounted LF and LH, the summary table, the
# agreement line both ways, and the usage errors.
#
# validate.yml runs it in the Tests and Coverage job with continue-on-error:
# it warns about a fault in the merge and never turns the job red.
#
# Usage: bash scripts/ci/merge-lcov_test.sh  (from any directory)
# Exit code: 0 when every case passes; 1 otherwise.
set -u

here="$(cd "$(dirname "$0")" && pwd)"
script="$here/merge-lcov.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

fails=0
pass() { echo "PASS: $1"; }
fail() {
  echo "FAIL: $1"
  fails=$((fails + 1))
}
# expect <description> <file> <fixed string> : the file holds the line.
expect() {
  if grep -qxF -- "$3" "$2"; then pass "$1"; else fail "$1: no line '$3' in $2"; fi
}

# Partition 1 ran a test that covers lines 1 and 2 of a.rs and calls f.
printf '%s\n' \
  'SF:/src/a.rs' 'FN:1,f' 'FN:3,g' 'FNDA:4,f' 'FNDA:0,g' \
  'DA:1,4' 'DA:2,1' 'DA:3,0' 'DA:4,0' 'LF:4' 'LH:2' 'end_of_record' \
  'SF:/src/b.rs' 'DA:1,0' 'DA:2,0' 'LF:2' 'LH:0' 'end_of_record' >"$work/p1.info"
# Partition 2 ran a test that covers lines 1 and 3 of a.rs and calls g.
printf '%s\n' \
  'SF:/src/a.rs' 'FN:1,f' 'FN:3,g' 'FNDA:0,f' 'FNDA:2,g' \
  'DA:1,1' 'DA:2,0' 'DA:3,2' 'DA:4,0' 'LF:4' 'LH:2' 'end_of_record' \
  'SF:/src/b.rs' 'DA:1,0' 'DA:2,5' 'LF:2' 'LH:1' 'end_of_record' >"$work/p2.info"

if bash "$script" --out "$work/merged.info" "$work/p1.info" "$work/p2.info" >"$work/summary.md" 2>"$work/err"; then
  pass "merges two inputs"
else
  fail "merges two inputs: exit $? $(cat "$work/err")"
fi
expect "hit counts are summed" "$work/merged.info" 'DA:1,5'
expect "a line either input hits is hit" "$work/merged.info" 'DA:3,2'
expect "a line neither input hits stays at zero" "$work/merged.info" 'DA:4,0'
expect "function calls are summed" "$work/merged.info" 'FNDA:4,f'
expect "a function either input calls is called" "$work/merged.info" 'FNDA:2,g'
expect "functions hit are recounted" "$work/merged.info" 'FNH:2'
expect "lines found are recounted" "$work/merged.info" 'LF:4'
expect "lines hit are recounted for a.rs" "$work/merged.info" 'LH:3'
expect "lines hit are recounted for b.rs" "$work/merged.info" 'LH:1'
if [ "$(grep -c '^SF:' "$work/merged.info")" = 2 ] && [ "$(grep -c '^end_of_record' "$work/merged.info")" = 2 ]; then
  pass "one record per file"
else
  fail "one record per file: $(grep -c '^SF:' "$work/merged.info") SF lines"
fi
expect "the summary gives each input's figures" "$work/summary.md" "| $work/p1.info | 2 | 6 | 2 | 33.33% |"
expect "the summary gives the merged figure" "$work/summary.md" '| merged | 2 | 6 | 4 | 66.67% |'
expect "inputs that agree say so" "$work/summary.md" 'Every input lists the same 2 files, with the same lines found in each.'

# A third input missing b.rs and with an extra line in a.rs.
printf '%s\n' 'SF:/src/a.rs' 'DA:1,0' 'DA:2,0' 'DA:3,0' 'DA:4,0' 'DA:5,1' 'end_of_record' 'BRDA:1,0,0,1' >"$work/p3.info"
bash "$script" --out "$work/m3.info" "$work/p1.info" "$work/p3.info" >"$work/s3.md" 2>&1
expect "inputs that differ say how many files" "$work/s3.md" 'The inputs differ: 2 of 2 files are missing from an input or have different lines found.'
expect "dropped branch records are named" "$work/s3.md" "$work/p3.info had 1 branch records; the merged report leaves them out."

# Usage errors exit 2.
for args in "" "--out" "--out $work/x.info" "--out $work/x.info $work/missing.info" "--bogus $work/p1.info"; do
  # shellcheck disable=SC2086 # the cases are word lists on purpose
  bash "$script" $args >/dev/null 2>&1
  rc=$?
  if [ "$rc" = 2 ]; then pass "usage error exits 2: '$args'"; else fail "usage error exits 2: '$args' gave $rc"; fi
done
: >"$work/empty.info"
bash "$script" --out "$work/x.info" "$work/empty.info" >/dev/null 2>&1
rc=$?
if [ "$rc" = 2 ]; then pass "an empty input exits 2"; else fail "an empty input exits 2: gave $rc"; fi

if [ "$fails" -eq 0 ]; then
  echo "all merge-lcov cases passed"
  exit 0
fi
echo "$fails merge-lcov case(s) failed"
exit 1
