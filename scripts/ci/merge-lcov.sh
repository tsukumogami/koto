#!/usr/bin/env bash
# merge-lcov.sh - merge the lcov reports of validate.yml's test partitions
#
# The `tests-partition` matrix in validate.yml runs the suite once, split
# across jobs, and each job writes an lcov report of the tests it ran. This
# merges their line records into one report: a file's line is covered when
# any input covers it, with the hit counts summed, and each file's LF and LH
# are counted again from the merged lines. Only SF, DA and end_of_record are
# carried over; function and branch records are left out, since the merged
# report is only summarized and kept (Codecov gets the inputs themselves).
#
# It prints a markdown summary on stdout, for the step summary: lines found,
# lines hit and line coverage for each input and for the merged report, and
# whether every input lists the same files with the same lines found in each.
# They should, since every partition reports on the same instrumented
# binaries; a difference is reported, not treated as an error.
#
# validate.yml runs it with continue-on-error, after the step that decides the
# job's result, so a fault here can never turn Tests and Coverage red. It
# uses only POSIX awk, for Ubuntu's mawk as well as other awks.
# scripts/ci/merge-lcov_test.sh is its test.
#
# Usage: scripts/ci/merge-lcov.sh --out <merged.info> <input.info>...
# Exit code: 0 merged; 2 usage, or an input that can't be read or is empty.
set -u

usage() {
  echo "merge-lcov.sh: $1" >&2
  echo "usage: scripts/ci/merge-lcov.sh --out <merged.info> <input.info>..." >&2
  exit 2
}

out=""
inputs=()
while [ $# -gt 0 ]; do
  case "$1" in
    --out)
      [ $# -ge 2 ] || usage "--out needs a file"
      out="$2"
      shift 2
      ;;
    -*) usage "unknown option: $1" ;;
    *)
      inputs+=("$1")
      shift
      ;;
  esac
done
[ -n "$out" ] || usage "--out is required"
[ "${#inputs[@]}" -gt 0 ] || usage "no input files"
for f in "${inputs[@]}"; do
  [ -f "$f" ] && [ -r "$f" ] && [ -s "$f" ] || usage "cannot read $f, or it is empty"
done

# One awk pass over every input; a new FILENAME starts the next input. Files
# and lines are written in the order they first appear, so the same inputs
# give the same report. DA's optional checksum field is ignored.
awk -v out="$out" '
function pct(h, n) { return n > 0 ? sprintf("%.2f%%", 100 * h / n) : "n/a" }
FNR == 1 { k++; name[k] = FILENAME; sf = "" }
/^SF:/ {
  sf = substr($0, 4)
  if (!(sf in seen)) { seen[sf] = 1; files[++nf] = sf }
  if (!((k, sf) in has)) { has[k, sf] = 1; nfiles[k]++ }
  next
}
/^DA:/ && sf != "" {
  split(substr($0, 4), a, ",")
  if (!((sf, a[1]) in da)) { da[sf, a[1]] = 0; nl[sf]++; ln[sf, nl[sf]] = a[1] }
  da[sf, a[1]] += a[2]
  lf[k, sf]++; found[k]++
  if (a[2] > 0) hit[k]++
  next
}
/^end_of_record/ { sf = "" }
END {
  tf = 0; th = 0; differ = 0
  for (j = 1; j <= nf; j++) {
    f = files[j]
    print "SF:" f > out
    h = 0
    for (m = 1; m <= nl[f]; m++) {
      l = ln[f, m]
      print "DA:" l "," da[f, l] > out
      if (da[f, l] > 0) h++
    }
    print "LF:" nl[f] + 0 > out
    print "LH:" h > out
    print "end_of_record" > out
    tf += nl[f]; th += h
    # Same files, same lines found per file, in every input.
    for (i = 1; i <= k; i++)
      if (!((i, f) in has) || lf[i, f] != lf[1, f]) { differ++; break }
  }
  close(out)

  print "| Report | Files | Lines found | Lines hit | Line coverage |"
  print "|---|---:|---:|---:|---:|"
  for (i = 1; i <= k; i++)
    printf "| %s | %d | %d | %d | %s |\n", name[i], nfiles[i], found[i], hit[i], pct(hit[i], found[i])
  printf "| merged | %d | %d | %d | %s |\n", nf, tf, th, pct(th, tf)
  print ""
  if (differ == 0)
    print "Every input lists the same " nf " files, with the same lines found in each."
  else
    print "The inputs differ: " differ " of " nf " files are missing from an input or have different lines found."
}
' "${inputs[@]}" || usage "awk failed reading the inputs"
