#!/usr/bin/env bash
# run-suites.sh - run every suite a CI job is responsible for, from a list
#
# One job of .github/workflows/validate.yml, validate-plugins.yml or
# eval-plugins.yml runs many suites. This runner reads the job's list file,
# runs each entry in turn, keeps going after a failure, and reports every
# entry by name: a log group per entry, an error annotation per failed entry,
# and one summary table.
#
# Usage (from the repository root):
#   scripts/ci/run-suites.sh --list <file>
#   scripts/ci/run-suites.sh --list <file> --report-not-run
#
# List format: one entry per line, five fields separated by " | ":
#
#   <name> | <events> | <paths> | <flags> | <command>
#
#   name     unique in the file; letters, digits, '.', '_' and '-'. It is what
#            the summary and the annotations print.
#   events   comma-separated subset of pr, push, schedule, dispatch.
#   paths    always '*'. This runner is serial and skips nothing by path, so
#            it refuses any other value instead of ignoring it.
#   flags    '-', or a comma-separated subset of:
#              alone       run after every entry without the flag
#              ready-only  skipped unless SUITE_READY is 1
#   command  run with `bash -eo pipefail -c` from the current directory, so a
#            command that fails before a ';' or inside a pipe fails the entry.
#            It may itself contain " | "; only the first four separators
#            split fields.
#
# Blank lines and lines starting with '#' are ignored. The whole list is
# checked before any entry runs: a malformed line exits 2 with nothing run.
#
# Changing a committed list: scripts/ci/run-suites_test.sh pins the entry
# names of every list under scripts/ci/ on each event, so adding, removing or
# renaming an entry, or changing its events, fails that test until the list's
# line in its `pins` table is edited in the same change. A new list needs a
# line there too.
#
# Environment:
#   SUITE_EVENT          pr, push, schedule or dispatch. Entries for other
#                        events are left out of the run and of the table,
#                        and a list with no entry for the event is refused:
#                        a job that runs nothing must not report a pass.
#                        Unset or empty runs every entry.
#   SUITE_READY          1 on a ready pull request and off a pull request;
#                        anything else skips `ready-only` entries.
#   GITHUB_STEP_SUMMARY  when set, the table is appended there as Markdown.
#
# Entries run one at a time in file order, the `alone` entries after the
# others. Results are exactly: passed, failed, skipped, not run.
#
# --report-not-run runs nothing. It writes the table with every entry of the
# event as `not run` and one error annotation, for a trailing `if: failure()`
# step to call when a setup step failed before the runner started.
#
# Exit codes: 0 every entry passed or was skipped (and for --report-not-run
# whenever the list is accepted); 1 an entry failed; 2 usage, or a list the
# runner refuses, with or without --report-not-run.
set -u

usage() {
  echo "usage: $0 --list <file> [--report-not-run]" >&2
  exit 2
}

list=""
report_not_run=0
while [ $# -gt 0 ]; do
  case "$1" in
    --list)
      [ $# -ge 2 ] || usage
      list="$2"
      shift 2
      ;;
    --report-not-run)
      report_not_run=1
      shift
      ;;
    *) usage ;;
  esac
done
[ -n "$list" ] || usage

refuse() {
  echo "run-suites: $1" >&2
  exit 2
}

[ -f "$list" ] || refuse "no such list: $list"

event="${SUITE_EVENT:-}"
case "$event" in
  "" | pr | push | schedule | dispatch) ;;
  *) refuse "SUITE_EVENT is '$event'; expected pr, push, schedule or dispatch" ;;
esac

trim() {
  local s="$1"
  s="${s#"${s%%[![:space:]]*}"}"
  s="${s%"${s##*[![:space:]]}"}"
  printf '%s' "$s"
}

# has_word <comma-separated list> <word>
has_word() {
  case ",$1," in *",$2,"*) return 0 ;; esac
  return 1
}

names=()
events=()
flags=()
commands=()

# Read and check the whole list before anything runs.
lineno=0
while IFS= read -r line || [ -n "$line" ]; do
  lineno=$((lineno + 1))
  stripped="$(trim "$line")"
  [ -n "$stripped" ] || continue
  case "$stripped" in "#"*) continue ;; esac

  rest="$line"
  fields=()
  for _ in 1 2 3 4; do
    case "$rest" in
      *" | "*) ;;
      *) refuse "$list:$lineno: expected five fields separated by ' | ': name, events, paths, flags, command" ;;
    esac
    fields+=("$(trim "${rest%%" | "*}")")
    rest="${rest#*" | "}"
  done
  fields+=("$(trim "$rest")")

  name="${fields[0]}"
  evs="${fields[1]}"
  paths="${fields[2]}"
  fl="${fields[3]}"
  cmd="${fields[4]}"

  for f in "$name" "$evs" "$paths" "$fl" "$cmd"; do
    [ -n "$f" ] || refuse "$list:$lineno: a field is empty"
  done
  case "$name" in
    *[!A-Za-z0-9._-]*) refuse "$list:$lineno: name '$name' has a character outside letters, digits, '.', '_' and '-'" ;;
  esac
  for n in ${names[@]+"${names[@]}"}; do
    [ "$n" != "$name" ] || refuse "$list:$lineno: name '$name' is already used"
  done
  IFS=, read -r -a parts <<<"$evs"
  for p in ${parts[@]+"${parts[@]}"}; do
    case "$p" in
      pr | push | schedule | dispatch) ;;
      *) refuse "$list:$lineno: unknown event '$p'" ;;
    esac
  done
  [ "$paths" = "*" ] || refuse "$list:$lineno: paths is '$paths'; this runner skips nothing by path and takes only '*'"
  if [ "$fl" != "-" ]; then
    IFS=, read -r -a parts <<<"$fl"
    for p in ${parts[@]+"${parts[@]}"}; do
      case "$p" in
        alone | ready-only) ;;
        *) refuse "$list:$lineno: unknown flag '$p'" ;;
      esac
    done
  fi

  names+=("$name")
  events+=("$evs")
  flags+=("$fl")
  commands+=("$cmd")
done <"$list"

[ "${#names[@]}" -gt 0 ] || refuse "$list: no entries"

# The entries of this event, the `alone` ones last, each group in file order.
order=()
for pass in rest alone; do
  for i in "${!names[@]}"; do
    if [ -n "$event" ] && ! has_word "${events[$i]}" "$event"; then
      continue
    fi
    if has_word "${flags[$i]}" alone; then
      [ "$pass" = alone ] || continue
    else
      [ "$pass" = rest ] || continue
    fi
    order+=("$i")
  done
done

# Nothing to run is not a pass: a job whose list has no entry for its event
# would otherwise end green with an empty table.
[ "${#order[@]}" -gt 0 ] || refuse "$list: no entry for the event '$event'"

results=()
seconds=()

write_table() {
  local k i
  echo
  printf '%-44s %-8s %s\n' suite result seconds
  for k in "${!order[@]}"; do
    i="${order[$k]}"
    printf '%-44s %-8s %s\n' "${names[$i]}" "${results[$k]}" "${seconds[$k]}"
  done
  if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    {
      echo "### $(basename "$list" .list)"
      echo
      echo "| suite | result | seconds |"
      echo "|---|---|---|"
      for k in "${!order[@]}"; do
        i="${order[$k]}"
        echo "| ${names[$i]} | ${results[$k]} | ${seconds[$k]} |"
      done
      echo
    } >>"$GITHUB_STEP_SUMMARY"
  fi
}

if [ "$report_not_run" -eq 1 ]; then
  for k in "${!order[@]}"; do
    results[k]="not run"
    seconds[k]="-"
  done
  echo "::error title=setup::a setup step failed before any suite of $(basename "$list") started; every suite is reported as not run"
  write_table
  exit 0
fi

failed=0
for k in "${!order[@]}"; do
  i="${order[$k]}"
  name="${names[$i]}"
  if has_word "${flags[$i]}" ready-only && [ "${SUITE_READY:-}" != "1" ]; then
    results[k]="skipped"
    seconds[k]="-"
    echo "suite $name: skipped (ready-only, and this is not a ready pull request)"
    continue
  fi
  echo "::group::$name"
  echo "+ ${commands[$i]}"
  start=$SECONDS
  # -e and pipefail: an entry written as `a; b` or `a | b` fails when `a` does.
  bash -eo pipefail -c "${commands[$i]}" </dev/null
  status=$?
  seconds[k]=$((SECONDS - start))
  echo "::endgroup::"
  if [ "$status" -eq 0 ]; then
    results[k]="passed"
    echo "suite $name: passed in ${seconds[$k]}s"
  else
    results[k]="failed"
    failed=1
    echo "::error title=$name::suite $name failed with exit status $status"
  fi
done

write_table
exit "$failed"
