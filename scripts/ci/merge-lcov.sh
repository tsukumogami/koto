#!/usr/bin/env bash
# merge-lcov.sh - merge the lcov reports of validate.yml's test partitions
#
# The `tests-partition` matrix in validate.yml runs the suite once, split
# across jobs, and each job writes an lcov report of the tests it ran. This
# merges them into one report: a file's line is covered when any input covers
# it, with the hit counts summed, and each file's LF and LH are counted again
# from the merged lines. FN and FNDA are merged the same way, by function
# name. Branch records (BRDA, BRF, BRH) are dropped; validate.yml doesn't ask
# cargo llvm-cov for them, and the summary says when an input had some.
#
# It prints a markdown summary on stdout, for the step summary: lines found,
# lines hit and line coverage for each input and for the merged report, and
# whether every input lists the same files with the same lines found in each.
# They should, since every partition reports on the same instrumented
# binaries; a difference is reported, not treated as an error.
#
# validate.yml runs it with continue-on-error, after the step that decides the
# job's result, so a fault here can never turn Tests and Coverage red.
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

# One awk pass over every input. FILENAME changes mark the next input; the
# arrays keep the order in which files, lines and functions first appear, so
# the merged report is the same for the same inputs.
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
  if (!((k, sf, a[1]) in dk)) {
    dk[k, sf, a[1]] = 1; lf[k, sf]++; found[k]++
    if (a[2] > 0) { hitk[k, sf, a[1]] = 1; hit[k]++ }
  } else if (a[2] > 0 && !((k, sf, a[1]) in hitk)) {
    hitk[k, sf, a[1]] = 1; hit[k]++
  }
  next
}
/^FN:/ && sf != "" {
  i = index(substr($0, 4), ","); fl = substr($0, 4, i - 1); fname = substr($0, 4 + i)
  if (!((sf, fname) in fn)) { fn[sf, fname] = fl; nfn[sf]++; fnn[sf, nfn[sf]] = fname; fnda[sf, fname] = 0 }
  next
}
/^FNDA:/ && sf != "" {
  i = index(substr($0, 6), ","); c = substr($0, 6, i - 1); fname = substr($0, 6 + i)
  if (!((sf, fname) in fn)) { fn[sf, fname] = ""; nfn[sf]++; fnn[sf, nfn[sf]] = fname; fnda[sf, fname] = 0 }
  fnda[sf, fname] += c
  next
}
/^BR(DA|F|H):/ { branches[k]++; next }
/^end_of_record/ { sf = ""; next }
END {
  tf = 0; th = 0
  for (j = 1; j <= nf; j++) {
    f = files[j]
    print "SF:" f > out
    fh = 0
    for (m = 1; m <= nfn[f]; m++) {
      fname = fnn[f, m]
      if (fn[f, fname] != "") print "FN:" fn[f, fname] "," fname > out
    }
    for (m = 1; m <= nfn[f]; m++) {
      fname = fnn[f, m]
      print "FNDA:" fnda[f, fname] "," fname > out
      if (fnda[f, fname] > 0) fh++
    }
    print "FNF:" nfn[f] + 0 > out
    print "FNH:" fh > out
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
  }
  close(out)

  # Same files, same lines found per file, in every input.
  differ = 0
  for (j = 1; j <= nf; j++) {
    f = files[j]
    for (i = 1; i <= k; i++) {
      if (!((i, f) in has) || lf[i, f] + 0 != lf[1, f] + 0 || !((1, f) in has)) { differ++; break }
    }
  }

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
  for (i = 1; i <= k; i++)
    if (branches[i] > 0) print name[i] " had " branches[i] " branch records; the merged report leaves them out."
}
' "${inputs[@]}" || usage "awk failed reading the inputs"
