#!/usr/bin/env bash
# session-list-build-checks.sh - koto-session-list can't reach storage or the network
#
# The first half of the `session-list` entry of
# scripts/ci/release-suites.list. It checks the crate's build graph and the
# release binary's imports. The same pattern run on koto must match, so a
# renamed crate or a changed cargo tree format can't turn the check into a
# pass. Each command's output is captured before it is searched, so a failing
# cargo tree or nm fails the script under `set -e` rather than handing grep
# an empty input that reads as a pass.
#
# Usage: scripts/ci/session-list-build-checks.sh <koto> <koto-session-list>
#   (from the repository root; the two release binaries)
# Exit code: 0 when both checks pass; 1 otherwise; 2 usage.
set -euo pipefail

# The caller's koto settings win over a scratch HOME and could point koto at
# a real bucket. tests/script_koto_env.rs keeps this before the first koto run.
for name in KOTO_HOME $(compgen -v KOTO_SESSION_); do unset "$name"; done

if [ $# -ne 2 ]; then
  echo "usage: $0 <koto> <koto-session-list>" >&2
  exit 2
fi
koto_bin="$1"
list_bin="$2"

banned='^(rust-s3|rustls[^ ]*|attohttpc|http|url|ratatui|crossterm) '
list_tree="$(cargo tree --locked -p koto-session-list -e normal,build --prefix none)"
koto_tree="$(cargo tree --locked -p koto -e normal,build --prefix none)"
if grep -E "$banned" <<<"$list_tree"; then
  echo "::error::koto-session-list's build graph holds the crates above"
  exit 1
fi
if ! grep -qE "$banned" <<<"$koto_tree"; then
  echo "::error::the pattern matched nothing in koto's own build graph"
  exit 1
fi
echo "PASS: no storage, TLS, HTTP or terminal crate"

imports() { nm -D --undefined-only "$1" | awk '{print $NF}' | sed 's/@.*//'; }
list_syms="$(imports "$list_bin")"
koto_syms="$(imports "$koto_bin")"
if grep -xE 'connect|socket|getaddrinfo' <<<"$list_syms"; then
  echo "::error::koto-session-list imports the calls above"
  exit 1
fi
if ! grep -qxE 'connect|socket|getaddrinfo' <<<"$koto_syms"; then
  echo "::error::the symbol check found no network call in koto itself"
  exit 1
fi
echo "PASS: no connect, socket or getaddrinfo import"
