#!/bin/sh
set -eu

REPO="${FARSITE_REPO:-forge18/farsite}"
VERSION="${FARSITE_VERSION:-latest}"
INSTALL_DIR="${FARSITE_INSTALL_DIR:-$HOME/.local/bin}"

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$os" in
    Darwin) os_part="apple-darwin" ;;
    Linux) os_part="unknown-linux-gnu" ;;
    *)
      printf 'Unsupported OS: %s\n' "$os" >&2
      exit 1
      ;;
  esac
  case "$arch" in
    x86_64|amd64) arch_part="x86_64" ;;
    arm64|aarch64) arch_part="aarch64" ;;
    *)
      printf 'Unsupported architecture: %s\n' "$arch" >&2
      exit 1
      ;;
  esac
  printf '%s-%s\n' "$arch_part" "$os_part"
}

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    printf 'Neither sha256sum nor shasum is available to verify checksums.\n' >&2
    exit 1
  fi
}

target="$(detect_target)"
archive="farsite-web-${target}.tar.gz"

if [ "$VERSION" = "latest" ]; then
  base_url="https://github.com/${REPO}/releases/latest/download"
else
  case "$VERSION" in
    farsite-web-*) tag="$VERSION" ;;
    v*) tag="farsite-web-${VERSION}" ;;
    *) tag="farsite-web-v${VERSION}" ;;
  esac
  base_url="https://github.com/${REPO}/releases/download/${tag}"
fi

tmpdir="$(mktemp -d)"
trap 'rm -rf "$tmpdir"' EXIT INT TERM

printf 'Downloading %s from %s...\n' "$archive" "$base_url"
curl -fsSL "${base_url}/${archive}" -o "${tmpdir}/${archive}"
curl -fsSL "${base_url}/SHA256SUMS.txt" -o "${tmpdir}/SHA256SUMS.txt"

expected="$(awk -v file="$archive" '$2 == file || $2 == "*" file { print $1; exit }' "${tmpdir}/SHA256SUMS.txt")"
if [ -z "$expected" ]; then
  printf 'Checksum entry for %s not found in SHA256SUMS.txt\n' "$archive" >&2
  exit 1
fi

actual="$(sha256_file "${tmpdir}/${archive}")"
if [ "$actual" != "$expected" ]; then
  printf 'SHA-256 mismatch for %s:\n  expected: %s\n  actual:   %s\n' "$archive" "$expected" "$actual" >&2
  exit 1
fi

tar -xzf "${tmpdir}/${archive}" -C "$tmpdir"
if [ ! -f "${tmpdir}/farsite-web" ]; then
  printf 'Expected farsite-web binary not found in archive %s\n' "$archive" >&2
  exit 1
fi

mkdir -p "$INSTALL_DIR"
install -m 0755 "${tmpdir}/farsite-web" "${INSTALL_DIR}/farsite-web"

printf 'Installed farsite-web to %s/farsite-web\n' "$INSTALL_DIR"
case ":${PATH}:" in
  *":${INSTALL_DIR}:"*) ;;
  *) printf 'Add %s to your PATH to run farsite-web directly.\n' "$INSTALL_DIR" ;;
esac
