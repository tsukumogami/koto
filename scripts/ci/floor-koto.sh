#!/usr/bin/env bash
# floor-koto.sh - install and use the old koto releases CI checks against
#
# Usage:
#   scripts/ci/floor-koto.sh install <version>
#   scripts/ci/floor-koto.sh run <version> <command> [args...]
#
# `install` puts one old release in its own directory,
# $RUNNER_TEMP/koto-floor-<version>, with the binary at bin/koto. It adds
# nothing to PATH, so several releases sit side by side in one job. It then
# asks the binary for its version, prints it, and fails unless it is exactly
# the release asked for.
#
# `run` prints the same version line again, sets KOTO_FLOOR_BIN to the
# binary, and runs the command. The pin test reads KOTO_COMPAT_V0_23_BIN
# instead, so `run v0.23.0` sets that too.
#
# The releases, and how each is verified before it runs:
#   v0.12.2, v0.13.0, v0.14.1, v0.38.0, v0.59.1, v0.63.0
#            through install.sh, fetched at the commit the tag points to and
#            checked against a recorded SHA-256 (the script is the same in all
#            six; compare a new one with `git show <tag>:install.sh`).
#   v0.23.0  the release binary itself, checked against the SHA-256 in
#            tests/fixtures/koto-v0.23.0.sha256 (the release's checksums.txt).
#
# `install` retries a failed fetch or checksum check through retry_download
# (.github/actions/ci-download/retry-download.sh), so the job log names the
# download (tool `koto`, the version) when every attempt fails.
#
# Needs RUNNER_TEMP, curl and sha256sum. Exit codes: 0 done; 1 a download, a
# checksum or the version check failed; 2 usage.
set -euo pipefail

# The caller's koto settings win over a scratch HOME and could point koto at
# a real bucket. tests/script_koto_env.rs keeps this before the first koto run.
for name in KOTO_HOME $(compgen -v KOTO_SESSION_); do unset "$name"; done

usage() {
  echo "usage: $0 install <version> | run <version> <command> [args...]" >&2
  exit 2
}

[ $# -ge 2 ] || usage
action="$1"
version="$2"
shift 2

INSTALLER_SHA256=5f8c62f618f8181fa4b48e0e600e1208dddd1f0dab668a73e1b52ae7b52ba319
case "$version" in
  v0.12.2) installer_commit=1ca8c980a1cbeb032cbb93e5e4e6405e240d8fd8 ;;
  v0.13.0) installer_commit=b4db4518a841b683910cde7072bf541d8c2e659f ;;
  v0.14.1) installer_commit=8a84f91a59edc330e611640c115067daf51e7ff7 ;;
  v0.38.0) installer_commit=556f26dd27d54d2103ae676126663ef51164a9c4 ;;
  v0.59.1) installer_commit=2dc473afb43482f42403122ec3fc8633286244da ;;
  v0.63.0) installer_commit=5772269591b443b8f2bcb1810ef916ca68f8e06c ;;
  v0.23.0) installer_commit="" ;;
  *)
    echo "floor-koto: no pinned release $version" >&2
    exit 2
    ;;
esac

: "${RUNNER_TEMP:?floor-koto: RUNNER_TEMP is not set}"
dir="$RUNNER_TEMP/koto-floor-$version"
bin="$dir/bin/koto"

# Print the release's own version line and fail unless it names $version.
check_version() {
  local reported
  reported="$("$bin" version)"
  echo "koto floor $version at $bin reports: $reported"
  case "$reported" in
    "koto ${version#v} "* | "koto ${version#v}") ;;
    *)
      echo "::error::$bin reports '$reported', expected koto ${version#v}"
      exit 1
      ;;
  esac
}

case "$action" in
  install)
    [ $# -eq 0 ] || usage
    if ! command -v sha256sum >/dev/null 2>&1; then
      echo "::error::sha256sum is not on PATH; koto $version can't be verified"
      exit 1
    fi
    mkdir -p "$dir/bin"
    # Each fetch, its checksum check and the install run as one attempt of
    # retry_download (.github/actions/ci-download/retry-download.sh): up to 3
    # attempts, a mismatch counting as a failed attempt. The attempt runs as
    # an `if` condition, where `set -e` doesn't apply, so every step that must
    # not pass ends in `|| return 1`, and none `exit`s past the retry. When
    # every attempt fails the script exits 1, as before.
    # shellcheck source=SCRIPTDIR/../../.github/actions/ci-download/retry-download.sh
    . "$(dirname "${BASH_SOURCE[0]}")/../../.github/actions/ci-download/retry-download.sh"
    if [ -n "$installer_commit" ]; then
      installer="$dir/install.sh"
      install_through_installer() {
        rm -f "$installer"
        curl -fsSL -o "$installer" \
          "https://raw.githubusercontent.com/tsukumogami/koto/${installer_commit}/install.sh" || return 1
        if ! echo "${INSTALLER_SHA256}  ${installer}" | sha256sum -c -; then
          echo "::error::install.sh at ${installer_commit} does not match the recorded SHA-256"
          return 1
        fi
        KOTO_INSTALL_DIR="$dir" bash "$installer" --version="$version" --no-modify-path || return 1
      }
      retry_download koto "$version" install_through_installer || exit 1
    else
      grep ' koto-linux-amd64$' "tests/fixtures/koto-$version.sha256" >"$dir/expected.sha256"
      install_release_binary() {
        rm -f "$dir/koto-linux-amd64"
        curl -fsSL -o "$dir/koto-linux-amd64" \
          "https://github.com/tsukumogami/koto/releases/download/$version/koto-linux-amd64" || return 1
        (cd "$dir" && sha256sum -c expected.sha256) || return 1
        mv "$dir/koto-linux-amd64" "$bin" || return 1
        chmod +x "$bin" || return 1
      }
      retry_download koto "$version" install_release_binary || exit 1
    fi
    check_version
    ;;
  run)
    [ $# -ge 1 ] || usage
    check_version
    export KOTO_FLOOR_BIN="$bin"
    if [ "$version" = v0.23.0 ]; then
      export KOTO_COMPAT_V0_23_BIN="$bin"
    fi
    exec "$@"
    ;;
  *) usage ;;
esac
