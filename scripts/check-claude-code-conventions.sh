#!/usr/bin/env bash
# Checks a Claude Code release against the conventions koto depends on: the
# workflows file shape, the status words it writes, the per-session directory
# convention, the CLAUDE_CODE_SESSION_ID variable and the SessionStart hook's
# input fields. Two packages published for the release are the evidence: the
# executable in its Linux x64 npm package, and, for the hook's input, the types
# in the agent SDK package. The types are what Claude Code declares it sends,
# not the program that sends it.
#
# Up to 2.1.337 the executable holds JavaScript source text, whose string
# literals and object keys the probes look for. From 2.1.339 on it is compiled
# ahead of time and holds none, so the file shape, the status words, the
# directory and the session variable can't be looked at there. The guard then
# reports them `not checked` with a warning and still exits 0; it never calls
# them ok. One thing it can still see there: a file-shape name that stands
# nowhere in the executable any more, which fails (`gone` in the expectations
# file). Nothing automatic covers the rest there.
# scripts/smoke-native-workflows-render.sh, run by hand, shows only that one
# entry with one status is drawn, and never looks at the session variable. A
# release that has source text and lacks a name fails. The recorded release must
# have source text, so the run a pull request makes always looks at every
# convention.
#
# The SDK version is the one whose `claudeCodeVersion` in the registry names
# the release, and the downloaded package has to name the same one again.
#
# The packages are someone else's code and are never run. npm fetches the
# tarballs with install scripts disabled into a fresh temporary directory
# outside the checkout; scripts/claude_code_conventions.py, started with
# `python3 -I`, copies out only the expected members (not executable,
# size-capped) and searches their bytes for the probes in
# tests/fixtures/native-workflows/claude-code-conventions.json. The temporary
# directory is removed on exit, whatever the outcome.
#
# Usage:
#   scripts/check-claude-code-conventions.sh [--version <MAJOR.MINOR.PATCH>|latest] [--cache-dir <dir>] [--alter <slug>]
#   scripts/check-claude-code-conventions.sh --evidence <file> [--types <file>] [--alter <slug>]
#   scripts/check-claude-code-conventions.sh --self-test
#
# With no arguments it checks the release recorded in
# tests/fixtures/native-workflows/claude-code-release. --version checks the
# named release instead, and the recorded-release file isn't read. --version
# latest asks the registry for the newest release first and checks that one; the
# version it resolved to is the one every later step and the output name.
#
# --evidence scans a local Claude Code executable (one already extracted from a
# package, say) with no download; it replaces --version. --types names a local
# sdk.d.ts to go with it; without one the hook's input is not checked. Nothing
# compares the releases of the two files.
#
# --alter <slug> applies that convention's demonstration mutation (a
# same-length rename, listed in the expectations file) to an in-memory copy of
# the evidence first, so the run shows the guard failing on that convention by
# name. The slugs are file-shape, status-words, directory, session-variable and
# hook-input.
# It combines with either source. On a release where that convention isn't
# checked it exits 64, since it shows nothing there.
#
# --cache-dir <dir> keeps the downloaded tarballs in <dir>, an existing directory
# outside the repository, under the names npm pack gives them, and nothing else:
# their members are still extracted into the temporary directory. A cached
# tarball is reused only when its sha512 matches the dist.integrity the registry
# reports for the release; one that doesn't match is named, deleted and fetched
# again. The check reads a private copy of the tarball, hashed before it is
# extracted, so a run that reuses the cached file only reads it.
#
# --self-test takes no other flag and needs no network: it checks the probes
# against synthetic evidence built from the expectations file alone, then
# checks that each convention's demonstration mutation makes that convention
# fail, and that a token in an unrelated place, a name that stands only inside a
# longer one, an executable without source text and a loss there each get the
# answer they should.
#
# Output: `checking Claude Code <version>` (or `checking Claude Code executable
# <file>`), then one FAIL line per failing probe and one NOT CHECKED line per
# convention that couldn't be looked at, then `<convention>: ok`, `FAIL` or
# `not checked` for each convention, and a `warning:` line when none
# failed but one wasn't checked. In GitHub Actions the warning is an annotation
# on the run.
#
# Exit statuses:
#   0   every convention that could be checked holds (--self-test: every case
#       was caught)
#   1   at least one convention failed (--self-test: a case went uncaught)
#   2   the release, or the types published for it, could not be obtained
#       (`could not obtain ...`)
#   3   the recorded-release or expectations file is missing or malformed, or
#       the recorded release can't be checked in full
#   64  usage
#   70  the probe helper failed unexpectedly
set -euo pipefail

REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
RELEASE_FILE=tests/fixtures/native-workflows/claude-code-release
EXPECTATIONS=tests/fixtures/native-workflows/claude-code-conventions.json
HELPER=scripts/claude_code_conventions.py
# The 2.1.316 executable is 328 MB; the cap leaves room for growth while
# stopping a runaway member well before it fills a runner's disk.
MAX_MEMBER_BYTES=$((1024 * 1024 * 1024))
VERSION_RE='^[0-9]+\.[0-9]+\.[0-9]+$'

usage() {
  echo "usage: check-claude-code-conventions.sh [--version <MAJOR.MINOR.PATCH>|latest] [--cache-dir <dir>] [--alter <slug>]" >&2
  echo "       check-claude-code-conventions.sh --evidence <file> [--types <file>] [--alter <slug>]" >&2
  echo "       check-claude-code-conventions.sh --self-test" >&2
  exit 64
}

alter=""
version=""
evidence=""
types=""
cache_dir=""
self_test=0
while [ $# -gt 0 ]; do
  case "$1" in
    --alter | --version | --evidence | --types | --cache-dir)
      { [ $# -ge 2 ] && [ -n "$2" ]; } || usage
      case "$1" in
        --alter) alter=$2 ;;
        --version) version=$2 ;;
        --evidence) evidence=$2 ;;
        --types) types=$2 ;;
        --cache-dir) cache_dir=$2 ;;
      esac
      shift 2
      ;;
    --alter=* | --version=* | --evidence=* | --types=* | --cache-dir=*)
      value=${1#*=}
      [ -n "$value" ] || usage
      case "$1" in
        --alter=*) alter=$value ;;
        --version=*) version=$value ;;
        --evidence=*) evidence=$value ;;
        --types=*) types=$value ;;
        --cache-dir=*) cache_dir=$value ;;
      esac
      shift
      ;;
    --self-test)
      self_test=1
      shift
      ;;
    *)
      usage
      ;;
  esac
done
if [ -n "$alter" ] && ! [[ $alter =~ ^[a-z][a-z0-9-]*$ ]]; then
  usage
fi
if [ "$self_test" -eq 1 ] && [ -n "$alter$version$evidence$types$cache_dir" ]; then
  usage
fi
if [ -n "$evidence" ] && [ -n "$version$cache_dir" ]; then
  usage
fi
if [ -n "$types" ] && [ -z "$evidence" ]; then
  usage
fi
# The version becomes part of an npm package spec, so it is held to
# MAJOR.MINOR.PATCH (or the one word latest, resolved below to such a version)
# before anything uses it.
if [ -n "$version" ] && [ "$version" != latest ] && ! [[ $version =~ $VERSION_RE ]]; then
  echo "check-claude-code-conventions: --version takes a MAJOR.MINOR.PATCH version or latest" >&2
  exit 64
fi
# --evidence and --types are named relative to where the guard was started, not
# the repository root it moves to below.
if [ -n "$evidence" ] && [[ $evidence != /* ]]; then
  evidence="$PWD/$evidence"
fi
if [ -n "$types" ] && [[ $types != /* ]]; then
  types="$PWD/$types"
fi

# The cache directory must already exist and sit outside the repository, for
# the same reason as TMPDIR below: a package kept in the checkout could be
# committed. It is resolved to its physical path before the guard moves, so a
# relative name means the directory the guard was started in.
if [ -n "$cache_dir" ]; then
  if [ ! -d "$cache_dir" ]; then
    echo "check-claude-code-conventions: --cache-dir $cache_dir is not an existing directory" >&2
    exit 64
  fi
  cache_dir=$(cd "$cache_dir" && pwd -P)
  case "$cache_dir/" in
    "$(cd "$REPO_ROOT" && pwd -P)"/*)
      echo "check-claude-code-conventions: --cache-dir is inside the repository; point it elsewhere" >&2
      exit 64
      ;;
  esac
fi

# Relative paths from here on, so every message names the file the way the
# repository does.
cd "$REPO_ROOT"

if [ "$self_test" -eq 1 ]; then
  status=0
  python3 -I "$HELPER" self-test "$EXPECTATIONS" || status=$?
  exit "$status"
fi

# The recorded release: one line holding MAJOR.MINOR.PATCH. $(<file) drops
# trailing newlines; anything else on the line, or a second line, fails the
# match, since =~ anchors ^ and $ to the whole string. Read only when no other
# source was named, so a broken file never blocks checking another release.
recorded=0
if [ -z "$version" ] && [ -z "$evidence" ]; then
  recorded=1
  if [ ! -f "$RELEASE_FILE" ]; then
    echo "check-claude-code-conventions: $RELEASE_FILE is missing" >&2
    exit 3
  fi
  version=$(<"$RELEASE_FILE")
  if ! [[ $version =~ $VERSION_RE ]]; then
    echo "check-claude-code-conventions: $RELEASE_FILE must hold one MAJOR.MINOR.PATCH version" >&2
    exit 3
  fi
fi

# Validates the expectations file (exit 3) and the --alter slug (exit 64)
# before anything is downloaded, and reads each source's package and member.
alter_args=()
if [ -n "$alter" ]; then
  alter_args=(--alter "$alter")
fi
status=0
fields=$(python3 -I "$HELPER" expectations "$EXPECTATIONS" ${alter_args[@]+"${alter_args[@]}"}) || status=$?
if [ "$status" -ne 0 ]; then
  exit "$status"
fi
package=$(printf '%s\n' "$fields" | sed -n 1p)
member=$(printf '%s\n' "$fields" | sed -n 2p)
types_package=$(printf '%s\n' "$fields" | sed -n 3p)
types_member=$(printf '%s\n' "$fields" | sed -n 4p)

# scan <what was checked> <source>=<file>... : runs the probes and ends the
# guard with their status. The helper's status 4, nothing failed but something
# couldn't be looked at, becomes a warning, or a refusal of a recorded release.
scan() {
  local what=$1 status=0 warning
  shift
  python3 -I "$HELPER" scan "$EXPECTATIONS" "$@" ${alter_args[@]+"${alter_args[@]}"} || status=$?
  if [ "$status" -ne 4 ]; then
    exit "$status"
  fi
  if [ "$recorded" -eq 1 ]; then
    echo "check-claude-code-conventions: $RELEASE_FILE records $what, which can't be checked in full; record a release whose every convention can be" >&2
    exit 3
  fi
  warning="$what: a convention reported 'not checked' was not looked at, so this run says nothing about it. For the /workflows conventions, scripts/smoke-native-workflows-render.sh stands in, for one entry with one status; nothing automatic stands in for the session variable. See docs/guides/native-workflows-verification.md."
  if [ "${GITHUB_ACTIONS:-}" = true ]; then
    echo "::warning title=Claude Code conventions not checked::$warning"
  else
    echo "warning: $warning"
  fi
  exit 0
}

if [ -n "$evidence" ]; then
  echo "checking Claude Code executable $evidence"
  if [ ! -f "$evidence" ]; then
    echo "could not obtain Claude Code executable $evidence: not a regular file" >&2
    exit 2
  fi
  sources=("executable=$evidence")
  if [ -n "$types" ]; then
    if [ ! -f "$types" ]; then
      echo "could not obtain the types file $types: not a regular file" >&2
      exit 2
    fi
    sources+=("types=$types")
  fi
  scan "the given executable" "${sources[@]}"
fi

work=$(mktemp -d "${TMPDIR:-/tmp}/claude-code-conventions.XXXXXX")
cache_tmp=""
cleanup() {
  rm -rf "$work"
  if [ -n "$cache_tmp" ]; then
    rm -f "$cache_tmp"
  fi
}
trap cleanup EXIT
trap 'exit 130' INT TERM
# A TMPDIR inside the checkout would put the package in the repository.
case "$(cd "$work" && pwd -P)/" in
  "$(pwd -P)"/*)
    echo "check-claude-code-conventions: TMPDIR is inside the repository; point it elsewhere" >&2
    exit 64
    ;;
esac
mkdir "$work/npm"

# npm view, like npm pack below, runs from an empty directory so no project
# .npmrc applies; its answer is used only once it matches the pattern it must.
npm_view() {
  (cd "$work/npm" && npm view --silent "$@" 2>"$work/npm.err")
}

# latest is resolved once, here, and only the concrete version is used from
# now on: the header, the package spec and the cache all name the same release.
if [ "$version" = latest ]; then
  resolved=$(npm_view "$package" version) || resolved=""
  if ! [[ $resolved =~ $VERSION_RE ]]; then
    echo "could not obtain Claude Code latest: npm view $package version gave no MAJOR.MINOR.PATCH version" >&2
    exit 2
  fi
  version=$resolved
fi

echo "checking Claude Code $version"

# Which SDK version belongs to the release is the registry's to say: the one
# whose record names it in claudeCodeVersion. The version numbers run in step so
# far, but nothing promises that they will. The range matters: npm answers `*`
# with the newest version alone, and one that takes in versions without the
# field, as the early ones are, with bare version numbers. 0.3.142 has it, and
# so does every version since.
if ! npm_view --json "$types_package@>=0.3.142" version claudeCodeVersion >"$work/types-versions.json"; then
  echo "could not obtain the types for Claude Code $version: npm view $types_package failed" >&2
  exit 2
fi
status=0
types_version=$(python3 -I "$HELPER" types-version "$work/types-versions.json" "$version" 2>&1) || status=$?
if [ "$status" -ne 0 ]; then
  echo "could not obtain the types for Claude Code $version from $types_package: $types_version" >&2
  exit "$status"
fi

# Prints the file's sha512 integrity string. It runs in a command
# substitution, so a failure only empties the string, which never matches.
integrity_of() {
  python3 -I "$HELPER" integrity "$1"
}

# fetch <package> <version> <directory> <what> : npm pack into the new, empty
# <directory>, so no project .npmrc applies; npm's output stays in the work
# directory and is never echoed. An unpublished version, a registry error and
# no network all land here, and the message names what was wanted and no
# convention. Sets `tarball`.
fetch() {
  local package=$1 version=$2 dir=$3 what=$4
  mkdir "$dir"
  if ! (cd "$dir" && npm pack --ignore-scripts --silent "$package@$version" >"$work/npm.out" 2>"$work/npm.err"); then
    echo "could not obtain $what: npm pack $package@$version failed" >&2
    exit 2
  fi
  local tarballs=("$dir"/*.tgz)
  if [ "${#tarballs[@]}" -ne 1 ] || [ ! -f "${tarballs[0]}" ]; then
    echo "could not obtain $what: npm pack left no single tarball" >&2
    exit 2
  fi
  tarball=${tarballs[0]}
}

# obtain <package> <version> <name> <what> : fetches one package, through the
# cache when there is one. Sets `tarball` to a copy in the work directory.
obtain() {
  local package=$1 version=$2 name=$3 what=$4 want cache_name cached
  tarball=""
  if [ -z "$cache_dir" ]; then
    fetch "$package" "$version" "$work/pack-$name" "$what"
    return
  fi
  # The registry's record of the version decides whether a cached tarball is
  # the published one; a cache hit is never trusted on its name alone.
  want=$(npm_view "$package@$version" dist.integrity) || want=""
  if ! [[ $want =~ ^sha512-[A-Za-z0-9+/]+=*$ ]]; then
    echo "could not obtain $what: npm view $package@$version dist.integrity gave no sha512 integrity" >&2
    exit 2
  fi
  # The name npm pack gives the tarball: the scope's @ dropped, / made -.
  cache_name=${package#@}
  cache_name="${cache_name//\//-}-$version.tgz"
  cached="$cache_dir/$cache_name"
  if [ -L "$cached" ]; then
    echo "cached tarball $cached is a symbolic link; fetching again"
    rm -f "$cached"
  elif [ -e "$cached" ] && [ ! -f "$cached" ]; then
    echo "check-claude-code-conventions: $cached is in the way and is not a regular file" >&2
    exit 64
  elif [ -f "$cached" ]; then
    # Hash and extract a private copy, so what is checked is exactly what was
    # verified and the cached file itself is only read.
    cp "$cached" "$work/cached-$name.tgz"
    if [ "$(integrity_of "$work/cached-$name.tgz")" = "$want" ]; then
      tarball="$work/cached-$name.tgz"
    else
      echo "cached tarball $cached failed its integrity check against $package@$version dist.integrity; fetching again"
      rm -f "$cached" "$work/cached-$name.tgz"
    fi
  fi
  if [ -z "$tarball" ]; then
    fetch "$package" "$version" "$work/pack-$name" "$what"
    if [ "$(integrity_of "$tarball")" != "$want" ]; then
      echo "could not obtain $what: the fetched tarball failed its integrity check" >&2
      exit 2
    fi
    # Written under a temporary name and renamed, so an interrupted run never
    # leaves a partial tarball under the cached name.
    cache_tmp="$cache_dir/.$cache_name.partial.$$"
    cp "$tarball" "$cache_tmp"
    mv -f "$cache_tmp" "$cached"
    cache_tmp=""
  fi
}

# extract <member> <file> <what> : copies one member of `tarball` to <file>.
extract() {
  local status=0 reason
  reason=$(python3 -I "$HELPER" extract "$tarball" "$1" "$2" "$MAX_MEMBER_BYTES" 2>&1) || status=$?
  if [ "$status" -ne 0 ]; then
    if [ "$status" -eq 2 ]; then
      echo "could not obtain $3: $reason" >&2
    else
      echo "$reason" >&2
    fi
    exit "$status"
  fi
}

tarball=""
# The types first: they are small, so a mismatch costs no large download.
what="the types for Claude Code $version"
obtain "$types_package" "$types_version" types "$what"
extract "$types_member" "$work/types" "$what"
extract package/package.json "$work/types-package.json" "$what"
status=0
named=$(python3 -I "$HELPER" types-release "$work/types-package.json" 2>&1) || status=$?
if [ "$status" -ne 0 ]; then
  echo "could not obtain $what: $types_package@$types_version: $named" >&2
  exit "$status"
fi
if [ "$named" != "$version" ]; then
  echo "could not obtain $what: $types_package@$types_version says it belongs to Claude Code $named" >&2
  exit 2
fi

what="Claude Code $version"
obtain "$package" "$version" executable "$what"
extract "$member" "$work/executable" "$what"
# The working copy of the tarball is no longer needed; free its space before
# the scan. A cached tarball stays where it is.
rm -f "$tarball"

scan "$what" "executable=$work/executable" "types=$work/types"
