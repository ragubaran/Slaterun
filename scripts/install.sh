#!/bin/sh
# Install a prebuilt `slaterun` binary from GitHub Releases (macOS & Linux, x86_64 & arm64).
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/ragubaran/slaterun/main/scripts/install.sh | sh
set -eu

REPO="${SLATERUN_REPO:-ragubaran/slaterun}"
INSTALL_DIR="${SLATERUN_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${SLATERUN_VERSION:-latest}"

os="$(uname -s)"
arch="$(uname -m)"

case "$os" in
  Linux)  os_target="unknown-linux-gnu" ;;
  Darwin) os_target="apple-darwin" ;;
  *)
    echo "error: unsupported OS '$os' (Slaterun supports Linux and macOS; use WSL2 on Windows)" >&2
    exit 1
    ;;
esac

case "$arch" in
  x86_64|amd64)  arch_target="x86_64" ;;
  arm64|aarch64) arch_target="aarch64" ;;
  *)
    echo "error: unsupported architecture '$arch'" >&2
    exit 1
    ;;
esac

target="${arch_target}-${os_target}"

if [ "$VERSION" = "latest" ]; then
  VERSION="$(curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest" \
    | sed -n 's/.*"tag_name":[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)"
  if [ -z "$VERSION" ]; then
    echo "error: could not resolve latest release tag from ${REPO}; set SLATERUN_VERSION=v0.1.0 or use 'cargo install --path .'" >&2
    exit 1
  fi
fi

archive="slaterun-${VERSION}-${target}.tar.gz"
base_url="https://github.com/${REPO}/releases/download/${VERSION}"
tmpdir="$(mktemp -d)"
trap 'rm -rf "$tmpdir"' EXIT INT TERM

echo "Downloading ${archive} from ${REPO} (${VERSION})..."
curl -fsSL "${base_url}/${archive}" -o "${tmpdir}/${archive}"
curl -fsSL "${base_url}/SHA256SUMS" -o "${tmpdir}/SHA256SUMS"

expected="$(grep " ${archive}\$" "${tmpdir}/SHA256SUMS" | awk '{print $1}')"
if [ -n "$expected" ]; then
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "${tmpdir}/${archive}" | awk '{print $1}')"
  else
    actual="$(shasum -a 256 "${tmpdir}/${archive}" | awk '{print $1}')"
  fi
  if [ "$expected" != "$actual" ]; then
    echo "error: SHA256 mismatch for ${archive} (expected ${expected}, got ${actual})" >&2
    exit 1
  fi
fi

tar -xzf "${tmpdir}/${archive}" -C "$tmpdir"
mkdir -p "$INSTALL_DIR"
install -m 0755 "${tmpdir}/slaterun-${VERSION}-${target}/slaterun" "${INSTALL_DIR}/slaterun"

echo "Installed slaterun (${VERSION}) to ${INSTALL_DIR}/slaterun"
case ":${PATH}:" in
  *":${INSTALL_DIR}:"*) ;;
  *) echo "note: add ${INSTALL_DIR} to your PATH: export PATH=\"${INSTALL_DIR}:\$PATH\"" ;;
esac
