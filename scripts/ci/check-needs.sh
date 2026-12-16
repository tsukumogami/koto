#!/usr/bin/env bash
# check-needs.sh - the result rule of validate.yml's `validate` job
#
# `validate` needs six jobs and passes only when each one succeeded. The one
# exception is Cloud Integration Tests (`cloud-integration`), which is skipped
# on a draft pull request: with `--draft true` its `skipped` is accepted, and
# the script says so in the log and the step summary, so nobody reads a green
# check as the cloud tests having run. Every other result, `cancelled` and
# `skipped` included, fails the check and is named.
#
# The six job names live here, so an edit that drops one from the workflow's
# arguments fails as a usage error instead of passing unchecked. The workflow
# computes the draft flag; the script never reads a GitHub event payload.
# scripts/ci/check-needs_test.sh runs it over the case matrix.
#
# Usage: scripts/ci/check-needs.sh --draft <true|false> <job>=<result>...
#   --draft is required. Only the literal `true` means a draft pull request;
#   any other value, empty included, means not a draft.
#   One <job>=<result> per needed job, each of the six exactly once.
# Exit code: 0 every result accepted; 1 a result was not accepted;
# 2 usage error (no --draft, a job missing, repeated or unknown, or an
# argument without `=`).
set -u

jobs="tests static-checks debug-suites msrv release-suites cloud-integration"
exempt_line="Cloud Integration Tests was skipped and is exempt because this pull request is a draft"

usage() {
  echo "check-needs.sh: $1" >&2
  echo "usage: scripts/ci/check-needs.sh --draft <true|false> <job>=<result>..." >&2
  echo "jobs: $jobs (each exactly once)" >&2
  exit 2
}

have_draft=0
draft=""
# The results, one "<job>=<result>" line each, in the order given. Plain
# text rather than an associative array, so the script runs on bash 3.2 too.
given=""
# result_of <job> : prints the job's result; exits 1 when it was not given.
result_of() {
  printf '%s' "$given" | awk -F= -v j="$1" '$1 == j { sub(/^[^=]*=/, ""); print; f = 1 } END { exit !f }'
}
while [ $# -gt 0 ]; do
  case "$1" in
    --draft)
      [ $# -ge 2 ] || usage "--draft needs a value"
      have_draft=1
      draft="$2"
      shift 2
      ;;
    --draft=*)
      have_draft=1
      draft="${1#--draft=}"
      shift
      ;;
    *=*)
      job="${1%%=*}"
      case " $jobs " in
        *" $job "*) ;;
        *) usage "unknown job: $job" ;;
      esac
      ! result_of "$job" >/dev/null || usage "job given twice: $job"
      given="$given$1
"
      shift
      ;;
    *)
      usage "argument without '=': $1"
      ;;
  esac
done
[ "$have_draft" -eq 1 ] || usage "--draft is required"
for job in $jobs; do
  result_of "$job" >/dev/null || usage "job missing: $job"
done

rejected=0
exempt=0
for job in $jobs; do
  r="$(result_of "$job")"
  if [ "$r" = "success" ]; then
    continue
  fi
  if [ "$job" = "cloud-integration" ] && [ "$r" = "skipped" ] && [ "$draft" = "true" ]; then
    exempt=1
    continue
  fi
  echo "::error::$job result was $r; validate requires success"
  rejected=$((rejected + 1))
done

if [ "$rejected" -gt 0 ]; then
  echo "validate failed: $rejected needed job(s) did not succeed"
  exit 1
fi
if [ "$exempt" -eq 1 ]; then
  echo "::notice title=Cloud Integration Tests exempt::$exempt_line"
  if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    echo "$exempt_line" >>"$GITHUB_STEP_SUMMARY"
  fi
fi
echo "validate passed: every needed job's result was accepted"
