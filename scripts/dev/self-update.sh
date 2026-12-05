#!/bin/sh
# Rebuild shprd from the commit that just landed on the integration branch,
# install it, and restart the running service on it.
#
# This is the shprd repository's own `after_land` hook (see `.shprd/config.toml`
# and docs/hooks.md). It is for whoever develops shprd, not part of the app: the
# engine runs it, detached, in the repository root after a task lands, with
#
#   SHPRD_LANDED_COMMIT       the integration branch's head after the landing
#   SHPRD_INTEGRATION_BRANCH  the branch it landed on
#   SHPRD_REPO                the repository root
#
# Steps: check the commit out in a temporary worktree, build web/dist, build the
# release binary with the pinned toolchain and a version from `git describe`,
# keep the previous binary as `shprd.prev`, swap the new one in with one rename,
# install the Herdr desktop it carries, and run `shprd service restart`. When the
# restart's health check fails the previous binary goes back and the service is
# restarted again.
#
# Optional overrides: SHPRD_INSTALL_PATH (default ~/.cargo/bin/shprd) and
# SHPRD_UPDATE_WORK (default ~/.shprd/self-update).

set -eu

repo="${SHPRD_REPO:-$(pwd)}"
commit="${SHPRD_LANDED_COMMIT:?SHPRD_LANDED_COMMIT is not set}"
branch="${SHPRD_INTEGRATION_BRANCH:-}"
bin="${SHPRD_INSTALL_PATH:-$HOME/.cargo/bin/shprd}"
prev="$bin.prev"
work="${SHPRD_UPDATE_WORK:-$HOME/.shprd/self-update}"
wt="$work/wt"

say() { printf '%s self-update: %s\n' "$(date '+%Y-%m-%dT%H:%M:%S')" "$*"; }

mkdir -p "$work"

# One update at a time. A landing that arrives meanwhile starts another run of
# this script, which waits its turn here, builds the then-current head and, when
# that is the commit already installed, finds nothing to do below.
lock="$work/lock"
waited=0
until mkdir "$lock" 2>/dev/null; do
  holder="$(cat "$lock/pid" 2>/dev/null || true)"
  if [ -n "$holder" ] && ! kill -0 "$holder" 2>/dev/null; then
    rm -rf "$lock"
    continue
  fi
  waited=$((waited + 5))
  if [ "$waited" -gt 3600 ]; then
    say "another update held the lock for an hour; giving up"
    exit 1
  fi
  sleep 5
done
echo $$ >"$lock/pid"

cleanup() {
  git -C "$repo" worktree remove --force "$wt" >/dev/null 2>&1 || rm -rf "$wt"
  git -C "$repo" worktree prune >/dev/null 2>&1 || true
  rm -rf "$lock"
}
trap cleanup EXIT

say "updating to $commit${branch:+ ($branch)}"

# The commit may only exist on the remote when a forge merged it.
if ! git -C "$repo" cat-file -e "$commit^{commit}" 2>/dev/null; then
  git -C "$repo" fetch --quiet origin ${branch:+"$branch"} || true
fi
git -C "$repo" cat-file -e "$commit^{commit}"

if [ -f "$bin.commit" ] && [ "$(cat "$bin.commit")" = "$commit" ]; then
  say "already built from $commit; nothing to do"
  exit 0
fi

git -C "$repo" worktree remove --force "$wt" >/dev/null 2>&1 || rm -rf "$wt"
git -C "$repo" worktree prune
git -C "$repo" worktree add --detach "$wt" "$commit"

version="$(git -C "$wt" describe --tags --always)"
say "building $version"

# web/dist is embedded in a release build, so it is built first.
(cd "$wt/web" && npm ci && npm run build)

# `rustup which cargo` run inside the worktree honours its rust-toolchain.toml;
# the first `cargo` on PATH may not (Homebrew's ignores the pin).
cargo="$(cd "$wt" && rustup which cargo)"
export CARGO_TARGET_DIR="$work/target"
(cd "$wt" && SHPRD_VERSION="$version" "$cargo" build --release -p shprd)

built="$CARGO_TARGET_DIR/release/shprd"
[ -f "$built" ] || { say "the build left no binary at $built"; exit 1; }

# Keep what runs now as shprd.prev (a hard link, so the live path never has a
# moment with no binary), then swap the new one in with one atomic rename.
cp "$built" "$bin.new"
chmod 755 "$bin.new"
if [ -e "$bin" ]; then
  rm -f "$prev"
  ln "$bin" "$prev"
fi
mv -f "$bin.new" "$bin"
say "installed $version at $bin"

"$bin" install herdr-desktop --allow-agent

if "$bin" service restart; then
  echo "$commit" >"$bin.commit"
  say "done: shprd runs $version"
  exit 0
fi

say "the new shprd did not come up healthy; putting the previous one back"
if [ -e "$prev" ]; then
  mv -f "$prev" "$bin"
  "$bin" install herdr-desktop --allow-agent || true
  "$bin" service restart || say "the previous shprd did not come up either: start it by hand"
else
  say "there is no $prev to go back to: start shprd by hand"
fi
exit 1
