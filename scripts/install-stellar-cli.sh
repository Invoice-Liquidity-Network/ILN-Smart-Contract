#!/usr/bin/env bash
# Issue #1427: install the *pinned* stellar CLI from its GitHub release
# archive, verifying the download against the SHA-256 recorded in the Makefile
# (that checksum is the per-asset `digest` field of the release).
#
# Why not `cargo install stellar-cli`? It compiles whatever the dependency
# resolver picks at install time, so two developers -- and CI -- can end up
# with different CLI versions building different WASM. The pin lives in one
# place (Makefile: STELLAR_CLI_VERSION) and this script reads it from there.
#
# Usage:
#   bash scripts/install-stellar-cli.sh            # install into $INSTALL_DIR
#   INSTALL_DIR=/usr/local/bin bash scripts/install-stellar-cli.sh
#
# Env:
#   INSTALL_DIR   destination for the `stellar` binary (default: ~/.local/bin)
#   MAKEFILE      path to the Makefile holding the pin (default: repo root)
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
MAKEFILE="${MAKEFILE:-$ROOT/Makefile}"
INSTALL_DIR="${INSTALL_DIR:-$HOME/.local/bin}"

# Read a `NAME := value` assignment out of the Makefile (the pin's home).
makefile_var() {
  local name="$1"
  local value
  value="$(sed -n "s/^${name}[[:space:]]*:=[[:space:]]*//p" "$MAKEFILE" | head -n 1)"
  if [[ -z "$value" ]]; then
    echo "error: ${name} not found in ${MAKEFILE}" >&2
    exit 1
  fi
  printf '%s' "$value"
}

STELLAR_CLI_VERSION="$(makefile_var STELLAR_CLI_VERSION)"
RELEASE_URL="$(makefile_var STELLAR_CLI_RELEASE_URL)"
ASSET_PREFIX="$(makefile_var STELLAR_CLI_ASSET)"

case "$(uname -s)" in
  Linux) os="unknown-linux-gnu" ;;
  Darwin) os="apple-darwin" ;;
  *)
    echo "error: unsupported OS '$(uname -s)'; install the CLI manually from ${RELEASE_URL}" >&2
    exit 1
    ;;
esac

case "$(uname -m)" in
  x86_64) arch="x86_64" ;;
  aarch64 | arm64) arch="aarch64" ;;
  *)
    echo "error: unsupported architecture '$(uname -m)'; install the CLI manually from ${RELEASE_URL}" >&2
    exit 1
    ;;
esac

asset="${ASSET_PREFIX}-${arch}-${os}.tar.gz"
expected_sha256="$(makefile_var "STELLAR_CLI_SHA256_$(echo "${arch}_${os}" | tr '[:lower:]-' '[:upper:]_')")"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

echo "Downloading ${asset} (stellar ${STELLAR_CLI_VERSION})..."
curl --fail --silent --show-error --location \
  --output "$tmp/$asset" \
  "${RELEASE_URL}/${asset}"

if command -v sha256sum >/dev/null 2>&1; then
  actual_sha256="$(sha256sum "$tmp/$asset" | awk '{print $1}')"
else
  actual_sha256="$(shasum -a 256 "$tmp/$asset" | awk '{print $1}')"
fi

if [[ "$actual_sha256" != "$expected_sha256" ]]; then
  echo "error: checksum mismatch for ${asset}" >&2
  echo "  expected: sha256:${expected_sha256}" >&2
  echo "  actual:   sha256:${actual_sha256}" >&2
  echo "  Refusing to install. Re-fetch the release, or update the pin in ${MAKEFILE}." >&2
  exit 1
fi
echo "✅ checksum verified (sha256:${actual_sha256})"

tar -xzf "$tmp/$asset" -C "$tmp"
binary="$(find "$tmp" -type f -name stellar -perm -u+x | head -n 1)"
if [[ -z "$binary" ]]; then
  echo "error: no 'stellar' binary found inside ${asset}" >&2
  exit 1
fi

mkdir -p "$INSTALL_DIR"
install -m 0755 "$binary" "$INSTALL_DIR/stellar"

echo "✅ installed stellar ${STELLAR_CLI_VERSION} -> ${INSTALL_DIR}/stellar"
if ! command -v stellar >/dev/null 2>&1; then
  echo "⚠️  ${INSTALL_DIR} is not on PATH; add it:" >&2
  echo "    export PATH=\"${INSTALL_DIR}:\$PATH\"" >&2
fi
"$INSTALL_DIR/stellar" --version | head -n 1
