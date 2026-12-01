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
#   v0.12.2, v0.14.1, v0.38.0  through install.sh, fetched at the commit the
#                              tag points to and checked against a recorded
#                              SHA-256 (the script is the same in all three).
#   v0.23.0                    the release binary itself, checked against the
#                              SHA-256 in tests/fixtures/koto-v0.23.0.sha256
#                              (the release's checksums.txt).
#
# Needs RUNNER_TEMP, curl and sha256sum. Exit codes: 0 done; 1 a download, a
# checksum or the version check failed; 2 usage.
set -euo pipefail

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
  v0.14.1) installer_commit=8a84f91a59edc330e611640c115067daf51e7ff7 ;;
  v0.38.0) installer_commit=556f26dd27d54d2103ae676126663ef51164a9c4 ;;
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
    if [ -n "$installer_commit" ]; then
      installer="$dir/install.sh"
      curl -fsSL -o "$installer" \
        "https://raw.githubusercontent.com/tsukumogami/koto/${installer_commit}/install.sh"
      if ! echo "${INSTALLER_SHA256}  ${installer}" | sha256sum -c -; then
        echo "::error::install.sh at ${installer_commit} does not match the recorded SHA-256"
        exit 1
      fi
      KOTO_INSTALL_DIR="$dir" bash "$installer" --version="$version" --no-modify-path
    else
      curl -fsSL -o "$dir/koto-linux-amd64" \
        "https://github.com/tsukumogami/koto/releases/download/$version/koto-linux-amd64"
      grep ' koto-linux-amd64$' "tests/fixtures/koto-$version.sha256" >"$dir/expected.sha256"
      (cd "$dir" && sha256sum -c expected.sha256)
      mv "$dir/koto-linux-amd64" "$bin"
      chmod +x "$bin"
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
