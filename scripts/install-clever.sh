#!/usr/bin/env bash
# Install the Clever toolchain pinned by ./clever-toolchain from its GitHub release archive,
# checked against a SHA-256 recorded here, into DEST (default: $HOME/.cache/clever-hot-reload/clever).
#
#   bin_dir=$(scripts/install-clever.sh [DEST])
#   export PATH="$bin_dir:$PATH"
#
# Prints the toolchain's absolute bin directory on stdout (a relative DEST is taken from the
# calling directory); progress goes to stderr; any failure exits non-zero with nothing on stdout.
# Nothing else is changed: no shell profiles, no PATH, no ~/.clever. Rerunning with the toolchain
# already in place only re-checks `clever --version`. That check runs from / with
# CLEVER_TOOLCHAIN, CLEVER_TOOLCHAIN_VERSION and CLEVER_STD cleared, so neither the caller's
# environment nor a clever-toolchain file above the calling directory can change its answer.
#
# The version comes from ./clever-toolchain (the single pin). The table below must hold a
# checksum for that version and this platform, or the install fails: a new pin needs its
# checksums added here, taken from the release's `.sha256` sidecars and checked against the
# GitHub release asset digests.
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)

# version-platform  sha256  size_in_bytes
# Source: https://github.com/cleverlang/cleverlang/releases/tag/v0.4.2 (asset digests and the
# matching clever-0.4.2-<platform>.tar.gz.sha256 sidecars).
CHECKSUMS=(
  "0.4.2-linux-x86_64 82b28b7fae7463f1cb8c0c39a6be0add281a404849df7d1221b2d78c9f387ec8 20933063"
  "0.4.2-linux-arm64 c2a9332b87719a7c0f15ac38d64df156f70866bfdcf2de55c92e778b2fd09b83 20599797"
)
RELEASE_URL=https://github.com/cleverlang/cleverlang/releases/download

die() { echo "install-clever: $*" >&2; exit 1; }
say() { echo "install-clever: $*" >&2; }

[ "$#" -le 1 ] || die "usage: scripts/install-clever.sh [DEST]"
dest=${1-${XDG_CACHE_HOME:-$HOME/.cache}/clever-hot-reload/clever}
[ -n "$dest" ] || die "DEST is empty"
if [[ $dest != /* ]]; then dest=$PWD/$dest; fi

version=$(sed -e 's/#.*//' -e 's/[[:space:]]//g' "$repo_root/clever-toolchain" | grep -v '^$' | head -n 1)
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "clever-toolchain holds no version: '$version'"

case "$(uname -s):$(uname -m)" in
  Linux:x86_64) platform=linux-x86_64 ;;
  Linux:aarch64 | Linux:arm64) platform=linux-arm64 ;;
  *) die "no pinned Clever archive for $(uname -s) $(uname -m)" ;;
esac

expected_sha256="" expected_size=""
for entry in "${CHECKSUMS[@]}"; do
  read -r key sha256 size <<<"$entry"
  if [ "$key" = "$version-$platform" ]; then expected_sha256=$sha256 expected_size=$size; fi
done
[ -n "$expected_sha256" ] \
  || die "no pinned checksum for clever $version ($platform); add it to CHECKSUMS in scripts/install-clever.sh"

top=clever-$version-$platform
install_dir=$dest/$top
check_version() {
  local output
  output=$(cd / && env -u CLEVER_TOOLCHAIN -u CLEVER_TOOLCHAIN_VERSION -u CLEVER_STD \
    "$install_dir/bin/clever" --version) || return 1
  case "$output" in
    "clever $version "* | "clever $version") say "$output"; return 0 ;;
    *) say "unexpected version output: $output"; return 1 ;;
  esac
}

if [ -x "$install_dir/bin/clever" ] && check_version; then
  echo "$install_dir/bin"
  exit 0
fi

for tool in curl tar sha256sum mktemp; do
  command -v "$tool" >/dev/null || die "missing $tool"
done
mkdir -p -- "$dest"
staging=$(mktemp -d "$dest/.staging.XXXXXX")
trap 'rm -rf -- "$staging"' EXIT
archive=$staging/$top.tar.gz
url=$RELEASE_URL/v$version/$top.tar.gz

say "downloading $url"
curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
  --connect-timeout 15 --max-time 600 --retry 3 --output "$archive" "$url"

actual_size=$(stat -c %s "$archive")
[ "$actual_size" = "$expected_size" ] || die "size mismatch: got $actual_size, expected $expected_size"
echo "$expected_sha256  $archive" | sha256sum --check --strict --quiet - \
  || die "SHA-256 mismatch for $top.tar.gz"
say "sha256 ok: $expected_sha256"

# Every member must be a plain file or directory under the one top directory: no absolute
# paths, no `..`, no links or devices.
unset TAR_OPTIONS
types=$(tar -tvzf "$archive" | cut -c1 | LC_ALL=C sort -u | tr -d '\n')
case "$types" in - | d | -d | d-) ;; *) die "archive has members that are not plain files or directories ($types)" ;; esac
tar -tzf "$archive" | LC_ALL=C awk -v top="$top" '
  $0 ~ /^\// || $0 ~ /(^|\/)\.\.(\/|$)/ { bad = 1 }
  $0 != top && $0 != top "/" && index($0, top "/") != 1 { bad = 1 }
  END { exit bad }' || die "archive has a path outside $top/"

mkdir -- "$staging/unpacked"
tar -xzf "$archive" -C "$staging/unpacked" --no-same-owner
[ -f "$staging/unpacked/$top/bin/clever" ] && [ -f "$staging/unpacked/$top/toolchain.toml" ] \
  || die "archive is not a Clever toolchain"

rm -rf -- "$install_dir"
mv -- "$staging/unpacked/$top" "$install_dir"
check_version || die "installed clever does not report version $version"
echo "$install_dir/bin"
