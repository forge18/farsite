#!/bin/sh
set -eu

REPO="${FARSITE_REPO:-forge18/farsite}"
VERSION="${FARSITE_VERSION:-latest}"
INSTALL_DIR="${FARSITE_INSTALL_DIR:-$HOME/.local/bin}"

raw_tool="${1:-${FARSITE_TOOL:-farsite-web}}"
case "$raw_tool" in
  web|farsite-web) TOOL="farsite-web" ;;
  game|farsite-game) TOOL="farsite-game" ;;
  *)
    printf 'Unsupported tool: %s (expected web/farsite-web or game/farsite-game)\n' "$raw_tool" >&2
    exit 1
    ;;
esac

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

resolve_latest_tag() {
  curl -fsSL "https://api.github.com/repos/${REPO}/releases?per_page=30" \
    | tr ',' '\n' \
    | awk -v prefix="${TOOL}-v" '
        /"tag_name"[[:space:]]*:/ {
          line = $0
          sub(/.*"tag_name"[[:space:]]*:[[:space:]]*"/, "", line)
          sub(/".*/, "", line)
          tag = line
        }
        /"draft"[[:space:]]*:[[:space:]]*false/ {
          if (index(tag, prefix) == 1) {
            print tag
            exit
          }
        }
      '
}

target="$(detect_target)"
archive="${TOOL}-${target}.tar.gz"

if [ -n "${FARSITE_BASE_URL:-}" ]; then
  base_url="${FARSITE_BASE_URL%/}"
elif [ "$VERSION" = "latest" ]; then
  tag="$(resolve_latest_tag)"
  if [ -z "$tag" ]; then
    printf 'Could not find a published %s release in %s\n' "$TOOL" "$REPO" >&2
    exit 1
  fi
  base_url="https://github.com/${REPO}/releases/download/${tag}"
else
  case "$VERSION" in
    "${TOOL}-"*) tag="$VERSION" ;;
    v*) tag="${TOOL}-${VERSION}" ;;
    *) tag="${TOOL}-v${VERSION}" ;;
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
if [ ! -f "${tmpdir}/${TOOL}" ]; then
  printf 'Expected %s binary not found in archive %s\n' "$TOOL" "$archive" >&2
  exit 1
fi

mkdir -p "$INSTALL_DIR"
install -m 0755 "${tmpdir}/${TOOL}" "${INSTALL_DIR}/${TOOL}"

printf 'Installed %s to %s/%s\n' "$TOOL" "$INSTALL_DIR" "$TOOL"
case ":${PATH}:" in
  *":${INSTALL_DIR}:"*) ;;
  *) printf 'Add %s to your PATH to run %s directly.\n' "$INSTALL_DIR" "$TOOL" ;;
esac
