#!/usr/bin/env bash
# check-release-required-checks.sh - hold the release gate's list to real jobs
#
# prepare-release.yml passes a required-checks list to shirabe's reusable
# release workflow, which refuses a release unless the newest result of each
# named check on the release commit is a success. A name that no job produces
# would refuse every release; a name two jobs share collapses to whichever
# finished last. This check fails on either before the list reaches a release.
#
# A listed name must be the check-run name of a job in a workflow that runs on
# every push to main: a push trigger that covers main, with no paths or
# paths-ignore filter. A pull request's own checks never run on the merge
# commit, and a path-filtered workflow skips some commits, so neither counts.
# Check-run names are worked out as GitHub does: the job's name (its id when it
# has none), and for a matrix job one name per combination, either with the
# matrix values substituted into the name or appended in parentheses. A name
# that still holds an expression after that (a matrix built from another job's
# output, say) can't be known here and matches nothing.
#
# The list must not be empty: an empty list turns the gate off.
#
# Usage: scripts/check-release-required-checks.sh [caller] [workflows-dir]
#   caller defaults to .github/workflows/prepare-release.yml,
#   workflows-dir to the caller's directory.
# Exit: 0 every name matches exactly one job; 1 a name fails (each printed);
# 2 usage, or a file yq can't read. Needs yq (mikefarah v4) and jq.
set -euo pipefail

caller=${1:-.github/workflows/prepare-release.yml}
dir=${2:-$(dirname "$caller")}

for t in yq jq; do
  if ! command -v "$t" >/dev/null; then
    echo "check-release-required-checks: $t is required" >&2
    exit 2
  fi
done
if [ ! -f "$caller" ] || [ ! -d "$dir" ]; then
  echo "check-release-required-checks: no caller at $caller or no directory $dir" >&2
  exit 2
fi

# The list from the job that calls shirabe's release.yml.
if ! list=$(yq -o=json '.' "$caller" | jq -r '
    [.jobs[] | select((.uses // "") | test("/\\.github/workflows/release\\.yml@"))]
    | if length == 1 then .[0].with["required-checks"] // "" else error("expected one job calling release.yml, found \(length)") end'); then
  echo "check-release-required-checks: cannot read the required-checks list from $caller" >&2
  exit 2
fi

names=()
while IFS= read -r line; do
  line=$(printf '%s' "$line" | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//')
  [ -n "$line" ] && names+=("$line")
done <<<"$list"

if [ "${#names[@]}" -eq 0 ]; then
  echo "empty: $caller passes no required-checks, so the release gate is off"
  exit 1
fi

# Every check-run name produced by an always-run push workflow, one per line.
# Unknowable names (still holding an expression) are dropped.
JQ_JOBS='
def on_obj:
  if type == "string" then {(.): null}
  elif type == "array" then (map({(.): null}) | add)
  else . end;
def covers_main:
  if . == null then true
  else ((.branches // null) as $b | (."branches-ignore" // null) as $i
        | (($b == null) or ($b | index("main") != null))
          and (($i == null) or ($i | index("main") == null))
          and (has("paths") | not) and (has("paths-ignore") | not)
          and (((has("tags") or has("tags-ignore")) and (has("branches") | not)) | not))
  end;
def combos($m):
  if $m == null then [null]
  elif ($m | type) != "object" then []
  else
    ($m | del(.include, .exclude)) as $axes
    | if ($axes | length) == 0 then
        (($m.include // []) | if type == "array" and all(type == "object") then . else [] end)
      elif (($m.include // []) | length) > 0 or (($m.exclude // []) | length) > 0 then []
      elif ([$axes[] | type] | all(. == "array")) | not then []
      else reduce ($axes | to_entries[]) as $e ([{}];
             [.[] as $c | $e.value[] | $c + {($e.key): .}])
      end
  end;
def subst($c):
  reduce ($c | to_entries[]) as $e (.;
    gsub("\\$\\{\\{\\s*matrix\\." + $e.key + "\\s*\\}\\}"; ($e.value | tostring)));
(.on | on_obj) as $on
| if ($on | has("push")) and ($on.push | covers_main) then
    .jobs | to_entries[] | select(.value.uses == null)
    | (.value.name // .key) as $n
    | combos(.value.strategy.matrix) as $cs
    | $cs[] as $c
    | if $c == null then $n
      elif ($n | test("\\$\\{\\{")) then ($n | subst($c))
      else "\($n) (\([$c[] | tostring] | join(", ")))"
      end
    | select(test("\\$\\{\\{") | not)
  else empty end'

produced=""
for wf in "$dir"/*.yml "$dir"/*.yaml; do
  [ -f "$wf" ] || continue
  if ! out=$(yq -o=json '.' "$wf" | jq -r "$JQ_JOBS"); then
    echo "check-release-required-checks: cannot read $wf" >&2
    exit 2
  fi
  [ -n "$out" ] && produced+="$out"$'\n'
done

fail=0
for n in "${names[@]}"; do
  count=$(printf '%s' "$produced" | grep -cxF -- "$n" || true)
  if [ "$count" -eq 0 ]; then
    echo "unknown: '$n' is not a job of any workflow that runs on every push to main"
    fail=1
  elif [ "$count" -gt 1 ]; then
    echo "ambiguous: '$n' is the name of $count always-run push jobs; the gate would read only the newest"
    fail=1
  fi
done
exit "$fail"
