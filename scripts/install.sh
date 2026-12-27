#!/bin/sh
# Install shprd from a GitHub release into a user folder. No root needed.
#
#   curl -fsSL https://github.com/jmvbambico/shprd/releases/latest/download/install.sh | sh
#
# Detects the OS and CPU, downloads the matching tarball, checks it against the
# release's SHA256SUMS, installs `shprd` and `shprd-tui`, and writes the receipt
# (`shprd-install.json`) that lets shprd upgrade itself. See docs/release.md.
#
# Environment:
#   SHPRD_INSTALL_DIR   where to install (default: $HOME/.local/bin)
#   SHPRD_VERSION       version to install, e.g. 0.1.20 (default: the latest release)
#   SHPRD_RELEASES_URL  where releases are served (default: the GitHub releases
#                       of jmvbambico/shprd); the tests point it at a fixture
set -eu

base="${SHPRD_RELEASES_URL:-https://github.com/jmvbambico/shprd/releases}"
base="${base%/}"
dir="${SHPRD_INSTALL_DIR:-${HOME:?HOME is not set}/.local/bin}"
RECEIPT="shprd-install.json"

say() { printf '%s\n' "$*"; }
die() { printf 'shprd install: %s\n' "$*" >&2; exit 1; }

command -v curl >/dev/null 2>&1 || die "curl is needed and was not found"
command -v tar >/dev/null 2>&1 || die "tar is needed and was not found"
if command -v sha256sum >/dev/null 2>&1; then
  sha256() { sha256sum "$1" | cut -d ' ' -f 1; }
elif command -v shasum >/dev/null 2>&1; then
  sha256() { shasum -a 256 "$1" | cut -d ' ' -f 1; }
else
  die "sha256sum or shasum is needed to check the download and was not found"
fi

# --- which tarball -----------------------------------------------------------
case "$(uname -s)" in
  Darwin) os=apple-darwin ;;
  Linux) os=unknown-linux-gnu ;;
  *) die "this system ($(uname -s)) is not supported: shprd has macOS and Linux builds" ;;
esac
case "$(uname -m)" in
  arm64 | aarch64) arch=aarch64 ;;
  x86_64 | amd64) arch=x86_64 ;;
  *) die "this CPU ($(uname -m)) is not supported: shprd has x86_64 and aarch64 builds" ;;
esac
target="$arch-$os"

# --- never replace a shprd this script did not install ------------------------
# A folder's shprd is ours only when the receipt sits next to it.
ours() { [ -f "$1/$RECEIPT" ] && grep -q '"installer": *"shprd-release"' "$1/$RECEIPT"; }

# Follow symlinks so Homebrew's bin link (/usr/local/bin/shprd on Intel macOS,
# /home/linuxbrew/.linuxbrew/bin/shprd on Linux) shows its Cellar target.
resolve() {
  p="$1"
  n=0
  while [ -L "$p" ] && [ "$n" -lt 20 ]; do
    t="$(readlink "$p")"
    case "$t" in /*) p="$t" ;; *) p="$(dirname "$p")/$t" ;; esac
    n=$((n + 1))
  done
  printf '%s\n' "$p"
}

refuse() {
  # $1 = path of the other shprd; $2 = "path" when it was found on PATH, where
  # installing elsewhere would not help.
  real="$(resolve "$1")"
  case "$real:$1" in
    */Cellar/* | */Homebrew/* | */.linuxbrew/* | */linuxbrew/* | /opt/homebrew/*)
      how="remove it first with: brew uninstall shprd" ;;
    */.cargo/bin/*)
      how="remove it first with: cargo uninstall shprd" ;;
    *)
      how="remove it first (delete $1)"
      [ "${2:-}" = path ] || how="$how, or install somewhere else with SHPRD_INSTALL_DIR" ;;
  esac
  die "found a shprd that this installer did not install: $1
  Replacing it could break its own updates, so nothing was changed.
  To use this installer, $how"
}

for name in shprd shprd-tui; do
  if [ -e "$dir/$name" ] || [ -L "$dir/$name" ]; then
    ours "$dir" || refuse "$dir/$name"
  fi
done
# A shprd elsewhere on PATH (Homebrew, cargo) would shadow or fight this one.
other="$(command -v shprd 2>/dev/null || true)"
if [ -n "$other" ] && [ -f "$other" ]; then
  odir="$(cd "$(dirname "$other")" && pwd -P)"
  mine="$(mkdir -p "$dir" && cd "$dir" && pwd -P)"
  if [ "$odir" != "$mine" ]; then
    refuse "$other" path
  fi
fi

# --- download and check ----------------------------------------------------------
work="$(mktemp -d "${TMPDIR:-/tmp}/shprd-install.XXXXXX")"
trap 'rm -rf "$work"' EXIT INT TERM

if [ -n "${SHPRD_VERSION:-}" ]; then
  version="${SHPRD_VERSION#v}"
  sums_url="$base/download/v$version/SHA256SUMS"
else
  sums_url="$base/latest/download/SHA256SUMS"
fi
curl -fsSL "$sums_url" -o "$work/SHA256SUMS" || die "could not download $sums_url"
if [ -z "${SHPRD_VERSION:-}" ]; then
  # The latest release's own SHA256SUMS names the version in each tarball.
  version="$(sed -n "s/^.*shprd-\\([0-9][^ ]*\\)-$target\\.tar\\.gz\$/\\1/p" "$work/SHA256SUMS" | head -n 1)"
  [ -n "$version" ] || die "the latest release has no build for $target"
fi
asset="shprd-$version-$target.tar.gz"
want="$(awk -v a="$asset" '$2 == a || $2 == "*" a { print $1; exit }' "$work/SHA256SUMS")"
[ -n "$want" ] || die "SHA256SUMS does not list $asset: there is no build of $version for $target"

say "Installing shprd $version ($target) into $dir"
curl -fsSL "$base/download/v$version/$asset" -o "$work/$asset" || die "could not download $asset"
got="$(sha256 "$work/$asset")"
[ "$got" = "$want" ] || die "$asset does not match SHA256SUMS, so it was not installed"

tar -C "$work" -xzf "$work/$asset" || die "could not unpack $asset"
src="$work/shprd-$version-$target"
for name in shprd shprd-tui; do
  [ -f "$src/$name" ] || die "$asset has no $name"
done

# --- install ---------------------------------------------------------------------
mkdir -p "$dir" || die "could not create $dir"
for name in shprd shprd-tui; do
  # Copy beside the target, then rename: a running shprd is replaced atomically.
  cp "$src/$name" "$dir/.$name.new" && chmod 755 "$dir/.$name.new" \
    && mv -f "$dir/.$name.new" "$dir/$name" || die "could not write $dir/$name"
done
printf '{"installer": "shprd-release", "version": "%s", "target": "%s"}\n' "$version" "$target" \
  > "$dir/.$RECEIPT.new" && mv -f "$dir/.$RECEIPT.new" "$dir/$RECEIPT" \
  || die "could not write the install receipt in $dir"

say "Installed shprd $version. It upgrades itself from now on (Settings > Updates)."
case ":$PATH:" in
  *":$dir:"*) ;;
  *)
    case "${SHELL:-}" in
      */zsh) rc="~/.zshrc" ;;
      */bash) if [ "$(uname -s)" = Darwin ]; then rc="~/.bash_profile"; else rc="~/.bashrc"; fi ;;
      *) rc="~/.profile" ;;
    esac
    say "Add $dir to your PATH to run it, for example:
  echo 'export PATH=\"$dir:\$PATH\"' >> $rc" ;;
esac
