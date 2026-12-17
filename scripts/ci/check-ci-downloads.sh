#!/usr/bin/env bash
# check-ci-downloads.sh -- keep CI tool downloads on the retrying install path.
#
# Reads every .github/workflows/*.y*ml and .github/actions/**/action.y*ml and
# prints one `<file>:<line>: <reason>` line per finding, for:
#   - a `uses:` of tsukumogami/tsuku/.github/actions/setup-tsuku anywhere but
#     .github/actions/ci-download/action.yml, which wraps it in a retry;
#   - a `run:` line holding `tsuku install` that doesn't also name
#     retry-download.sh or retry_download (the helper beside that action);
#   - a `run:` holding `tsuku install` with no non-empty GITHUB_TOKEN in its
#     step, job or workflow `env:` (an action's step needs it in its own env).
# Comment lines in a `run:` body are skipped. `tsuku` and `install` match with
# any whitespace between them.
#
# It guards against drift by people working in good faith, not against
# someone set on getting past it: an install spelled through a variable, or
# a line that names the helper in a trailing comment, isn't caught. Review is
# the control for those.
#
# ALLOWLIST below holds `<file> <job> <step>` triples (job `-` for an action)
# whose findings are skipped. It is empty.
#
# Usage: scripts/ci/check-ci-downloads.sh
# CHECK_CI_DOWNLOADS_ROOT points it at another tree; it is for the tests.
#
# Requires mikefarah yq v4 and jq.
#
# Exit codes: 0 clean, 1 findings, 2 yq or jq missing or a file that can't be
# read.

set -uo pipefail

ALLOWLIST=(
)

ROOT=${CHECK_CI_DOWNLOADS_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)}
ACTION_FILE=.github/actions/ci-download/action.yml

if ! command -v yq >/dev/null 2>&1 || ! yq --version 2>/dev/null | grep -q 'version v4'; then
  echo "check-ci-downloads: yq (mikefarah v4) is required" >&2
  exit 2
fi
if ! command -v jq >/dev/null 2>&1; then
  echo "check-ci-downloads: jq is required" >&2
  exit 2
fi

T=$(mktemp -d "${TMPDIR:-/tmp}/check-ci-downloads.XXXXXX") || {
  echo "check-ci-downloads: no temporary directory" >&2
  exit 2
}
trap 'rm -rf "$T"' EXIT

# One object per step: its job (`-` for an action), name, the line and text of
# its `uses:` and `run:`, the style of the `run:` scalar, and the token in
# scope.
# shellcheck disable=SC2016 # yq and jq expressions, not shell
STEPS_WORKFLOW='
  ((.env.GITHUB_TOKEN // "") | tostring) as $wf
  | [(.jobs // {}) | to_entries | .[] | .key as $job | .value as $j
     | (($j | .env.GITHUB_TOKEN // "") | tostring) as $jt
     | ($j.steps // []) | to_entries | .[] | .key as $i | .value
     | {"job": $job, "step": (.name // .id // ("step " + (($i + 1) | tostring))),
        "uses": (.uses // ""), "uses_line": (.uses | line),
        "run": (.run // ""), "run_line": (.run | line), "run_style": (.run | style),
        "token": ((.env.GITHUB_TOKEN // "") | tostring), "job_token": $jt, "wf_token": $wf}]'
# shellcheck disable=SC2016
STEPS_ACTION='
  [(.runs.steps // []) | to_entries | .[] | .key as $i | .value
   | {"job": "-", "step": (.name // .id // ("step " + (($i + 1) | tostring))),
      "uses": (.uses // ""), "uses_line": (.uses | line),
      "run": (.run // ""), "run_line": (.run | line), "run_style": (.run | style),
      "token": ((.env.GITHUB_TOKEN // "") | tostring), "job_token": "", "wf_token": ""}]'

# Findings as `<line>\t<job>\t<step>\t<reason>`.
# shellcheck disable=SC2016
FILTER='
def install_re: "(^|[^A-Za-z0-9_.-])tsuku[\"'"'"']?\\s+install($|[\\s\"'"'"';&|)])";
def helper_re: "retry-download\\.sh|retry_download";
.[]
| select(type == "object" and has("job") and has("step"))
| . as $s
| (
    (select(($s.uses | test("^tsukumogami/tsuku/\\.github/actions/setup-tsuku(@|$)")) and ($is_action_file | not))
     | "\($s.uses_line)\t\($s.job)\t\($s.step)\tsetup-tsuku used outside \($action_file); use that action with setup-tsuku: true"),
    (($s.run | split("\n")) as $lines
     | (if ($s.run_style == "literal" or $s.run_style == "folded") then 1 else 0 end) as $off
     | [range(0; $lines | length) | select(($lines[.] | test("^\\s*#") | not) and ($lines[.] | test(install_re)))] as $hits
     | (
         ($hits[] | select(($lines[.] | test(helper_re)) | not)
          | "\($s.run_line + $off + .)\t\($s.job)\t\($s.step)\ttsuku install not run through retry-download.sh"),
         (select(($hits | length) > 0 and (($s.token + $s.job_token + $s.wf_token) | length) == 0)
          | "\($s.run_line + $off + $hits[0])\t\($s.job)\t\($s.step)\ttsuku install with no GITHUB_TOKEN in its step, job or workflow env")
       ))
  )'

allowed() {
  local file=$1 job=$2 step=$3 entry
  for entry in "${ALLOWLIST[@]+"${ALLOWLIST[@]}"}"; do
    [ "$entry" = "$file $job $step" ] && return 0
  done
  return 1
}

files=()
for f in "$ROOT"/.github/workflows/*.yml "$ROOT"/.github/workflows/*.yaml; do
  [ -f "$f" ] && files+=("$f")
done
while IFS= read -r f; do
  files+=("$f")
done < <(find "$ROOT/.github/actions" -type f \( -name action.yml -o -name action.yaml \) 2>/dev/null | LC_ALL=C sort)

rc=0
for f in "${files[@]+"${files[@]}"}"; do
  name=${f#"$ROOT"/}
  case "$name" in
    .github/actions/*) expr=$STEPS_ACTION ;;
    *) expr=$STEPS_WORKFLOW ;;
  esac
  if ! yq -o=json "$expr" "$f" >"$T/steps.json" 2>"$T/err"; then
    echo "check-ci-downloads: could not read $name: $(head -c 300 "$T/err")" >&2
    exit 2
  fi
  is_action_file=false
  [ "$name" = "$ACTION_FILE" ] && is_action_file=true
  if ! jq -r --argjson is_action_file "$is_action_file" --arg action_file "$ACTION_FILE" \
    "$FILTER" "$T/steps.json" >"$T/found.tsv" 2>"$T/err"; then
    echo "check-ci-downloads: could not check $name: $(head -c 300 "$T/err")" >&2
    exit 2
  fi
  while IFS=$'\t' read -r line job step reason; do
    [ -n "$line" ] || continue
    allowed "$name" "$job" "$step" && continue
    echo "$name:$line: $reason (job $job, step \"$step\")"
    rc=1
  done <"$T/found.tsv"
done

exit "$rc"
