#!/usr/bin/env bash
# retry-download.sh -- run a tool download, retrying it when it fails.
#
# A download that fails once (a release asset that returns an error, a rate
# limited API listing) should not fail the job, and one that keeps failing
# should fail it with a message that names the download, not a test.
#
# Executed:
#   retry-download.sh --tool <name> --version <version|latest> -- <command> [args...]
# Sourced:
#   . retry-download.sh
#   retry_download <tool> <version> <command> [args...]
# The sourced form takes a shell function name as the command, so several
# commands can run as one attempt. The command runs as an `if` condition, so
# `set -e` doesn't stop such a function at a failing line: end each step it
# must not pass with `|| return 1`.
#
# Up to 3 attempts, pausing 10 seconds before the second and 60 before the
# third. An attempt that is refused fails at once, so the last one starts 70
# seconds after the first, and a server that is down for about a minute doesn't
# fail the job. Two places can't use this helper and carry the pauses
# themselves: the inline copy in .github/workflows/check-template-freshness.yml
# and the two-attempt installs in action.yml. scripts/ci/retry-download_test.sh
# fails when they differ. RETRY_DOWNLOAD_PAUSES (space-separated seconds)
# overrides the pauses; it exists for the tests, and no workflow sets it.
#
# Exit status: 0 when an attempt succeeds; otherwise the last attempt's
# non-zero status, after the ::error line; 64 on a usage error.
#
# Output: the command's own output, plus at most these lines, and nothing on
# the happy path:
#   download: injected failure for <tool> <version> on attempt 1 of 3
#   ::warning title=download::<tool> <version>: attempt <n> of 3 failed; retrying in <s>s
#   ::error title=download::downloading <tool> <version> failed after 3 attempts
# The tool and version are escaped (% CR LF) so a value can't start another
# workflow command. The helper never prints the command, its arguments or an
# environment value.
#
# CI_INJECT_DOWNLOAD_FAILURE=true (exactly) makes attempt 1 fail without
# running the command, so a hand-triggered run can show the retry working.
# Workflows set it only on a workflow_dispatch that asks for it.

_retry_download_escape() {
  local s=$1
  s=${s//%/%25}
  s=${s//$'\r'/%0D}
  s=${s//$'\n'/%0A}
  printf '%s' "$s"
}

retry_download() {
  if [ "$#" -lt 3 ] || [ -z "$1" ] || [ -z "$2" ]; then
    echo "usage: retry_download <tool> <version> <command> [args...]" >&2
    return 64
  fi
  local tool version max_attempts=3 attempt=1 status=0 pause
  local -a pauses
  tool=$(_retry_download_escape "$1")
  version=$(_retry_download_escape "$2")
  shift 2
  read -r -a pauses <<< "${RETRY_DOWNLOAD_PAUSES:-10 60}"

  while :; do
    if [ "$attempt" -eq 1 ] && [ "${CI_INJECT_DOWNLOAD_FAILURE:-}" = "true" ]; then
      echo "download: injected failure for ${tool} ${version} on attempt 1 of ${max_attempts}"
      status=1
    elif "$@"; then
      return 0
    else
      status=$?
    fi
    if [ "$attempt" -ge "$max_attempts" ]; then
      echo "::error title=download::downloading ${tool} ${version} failed after ${max_attempts} attempts"
      return "$status"
    fi
    pause=${pauses[$((attempt - 1))]:-${pauses[${#pauses[@]} - 1]:-60}}
    echo "::warning title=download::${tool} ${version}: attempt ${attempt} of ${max_attempts} failed; retrying in ${pause}s"
    sleep "$pause"
    attempt=$((attempt + 1))
  done
}

_retry_download_main() {
  local tool="" version="" have_sep=0
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --tool)
        [ "$#" -ge 2 ] || break
        tool=$2
        shift 2
        ;;
      --version)
        [ "$#" -ge 2 ] || break
        version=$2
        shift 2
        ;;
      --)
        have_sep=1
        shift
        break
        ;;
      *)
        break
        ;;
    esac
  done
  if [ -z "$tool" ] || [ -z "$version" ] || [ "$have_sep" -ne 1 ] || [ "$#" -lt 1 ]; then
    echo "usage: retry-download.sh --tool <name> --version <version|latest> -- <command> [args...]" >&2
    return 64
  fi
  retry_download "$tool" "$version" "$@"
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  set -euo pipefail
  _retry_download_main "$@"
  exit $?
fi
