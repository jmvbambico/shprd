#!/usr/bin/env bash
# Render the Homebrew formula for a release tag from its SHA256SUMS.
# Usage: render.sh <tag> [SHA256SUMS] > Formula/shprd.rb
# <tag> is like v0.1.0; SHA256SUMS defaults to ./SHA256SUMS (the release asset).
set -euo pipefail
tag="${1:?usage: render.sh <tag> [SHA256SUMS]}"
sums="${2:-SHA256SUMS}"
here="$(cd "$(dirname "$0")" && pwd)"
version="${tag#v}"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || { echo "bad tag: $tag" >&2; exit 1; }

sum_for() {
  local file="shprd-${version}-$1.tar.gz" s
  s="$(awk -v f="$file" '$2 == f { print $1 }' "$sums")"
  [[ "$s" =~ ^[0-9a-f]{64}$ ]] || { echo "no sha256 for $file in $sums" >&2; exit 1; }
  echo "$s"
}
arm="$(sum_for aarch64-apple-darwin)"
intel="$(sum_for x86_64-apple-darwin)"

sed -e "s/@VERSION@/${version}/g" \
    -e "s/@SHA256_ARM64@/${arm}/" \
    -e "s/@SHA256_X86_64@/${intel}/" \
    "$here/shprd.rb.in"
