#!/usr/bin/env bash
# Pack one target's release binaries: shprd-<version>-<target>.tar.gz in <outdir>.
# Usage: pack-release.sh <version> <target> <outdir> [bindir]
# <version> has no leading v; <bindir> defaults to target/<target>/release.
set -euo pipefail
version="${1:?version}"; target="${2:?target}"; outdir="${3:?outdir}"
bindir="${4:-target/$target/release}"
name="shprd-${version}-${target}"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/$name" "$outdir"
cp "$bindir/shprd" "$bindir/shprd-tui" LICENSE THIRD_PARTY_NOTICES.md "$stage/$name/"
tar -C "$stage" -czf "$outdir/$name.tar.gz" "$name"
echo "$outdir/$name.tar.gz"
