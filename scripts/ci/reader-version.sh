#!/usr/bin/env bash
# reader-version.sh - koto and koto-session-reader release under one version
#
# The first half of the `reader-version` entry of
# scripts/ci/static-checks.list. A dependent pins koto-session-reader by
# koto's release tag, so the two versions must match and the crate must
# declare no path dependency.
#
# Usage: scripts/ci/reader-version.sh  (from the repository root)
# Exit code: 0 when both hold; 1 otherwise. Needs cargo and jq.
set -euo pipefail
meta="$(cargo metadata --no-deps --format-version 1 --locked)"
versions="$(jq -r '.packages[] | select(.name == "koto" or .name == "koto-session-reader") | "\(.name) \(.version)"' <<<"$meta")"
echo "$versions"
if [ "$(printf '%s\n' "$versions" | grep -c .)" -ne 2 ]; then
  echo "::error::cargo metadata does not list both koto and koto-session-reader"
  exit 1
fi
if [ "$(printf '%s\n' "$versions" | awk '{ print $2 }' | sort -u | wc -l)" -ne 1 ]; then
  echo "::error::koto and koto-session-reader have different versions"
  exit 1
fi
paths="$(jq -r '.packages[] | select(.name == "koto-session-reader") | .dependencies[] | select(.path != null) | .name' <<<"$meta")"
if [ -n "$paths" ]; then
  echo "::error::koto-session-reader declares a path dependency: $(printf '%s\n' "$paths" | tr '\n' ' ')"
  exit 1
fi
echo "PASS: one version, no path dependency in koto-session-reader"
