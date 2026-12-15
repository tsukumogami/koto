#!/usr/bin/env bash
# audit.sh - the static-checks `audit` entry: cargo audit against a fetched
# advisory database
#
# The RustSec advisory database is cloned through retry_download
# (.github/actions/ci-download/retry-download.sh), so a clone that fails once
# is retried and one that keeps failing fails the entry with a message naming
# the download. An attempt passes only when the clone left at least one
# advisory under crates/, so an empty or partial clone can't let the audit
# pass on no data. Only then does `cargo audit --no-fetch` run, exactly once:
# a real advisory finding fails the entry once, not as a failed download.
#
# The job installs cargo-audit (prebuilt, through the ci-download action);
# locally it needs cargo-audit and git on PATH. Run from the repository root.
#
# Exit codes: cargo audit's own status; the last clone attempt's status after
# the ::error line when every attempt failed.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=SCRIPTDIR/../../.github/actions/ci-download/retry-download.sh
. "$here/.github/actions/ci-download/retry-download.sh"

work="$(mktemp -d "${TMPDIR:-/tmp}/koto-audit.XXXXXX")"
trap 'rm -rf "$work"' EXIT
db="$work/advisory-db"

# One attempt: a fresh shallow clone that holds at least one advisory.
# shellcheck disable=SC2329 # run by retry_download, below
fetch_advisory_db() {
  rm -rf "$db"
  git clone --quiet --depth 1 https://github.com/rustsec/advisory-db.git "$db" || return 1
  [ -d "$db/crates" ] || return 1
  [ -n "$(find "$db/crates" -type f -name '*.md' -print -quit)" ] || return 1
}

retry_download rustsec-advisory-db main fetch_advisory_db

status=0
cargo audit --no-fetch --db "$db" || status=$?
exit "$status"
