#!/bin/sh
# Rebuild shprd from the commit that just landed on the integration branch,
# install it, and restart the running service on it.
#
# This is the shprd repository's own `after_land` hook (see `.shprd/config.toml`
# and docs/hooks.md). It is for whoever develops shprd, not part of the app: the
# engine runs it, detached, in the repository root after a task lands, with
#
#   SHPRD_LANDED_COMMIT       the integration branch's head after the landing
#                             (refused unless it is the fetched tip of
#                             SHPRD_INTEGRATION_BRANCH or an ancestor of it)
#   SHPRD_INTEGRATION_BRANCH  the branch it landed on
#   SHPRD_REPO                the repository root
#
# Steps: check the commit out in a temporary worktree, build web/dist, build the
# release binaries (shprd and shprd-tui, one cargo call) with the pinned toolchain
# and a version from `git describe`, keep the previous binaries as `shprd.prev`
# and `shprd-tui.prev`, swap the new ones in with one rename each, install the
# Herdr desktop shprd carries, and run `shprd service restart`. When the
# restart's health check fails the previous binaries go back and the service is
# restarted again. shprd-tui is installed next to shprd, also when it is not
# there yet.
#
# Optional overrides: SHPRD_INSTALL_PATH (default ~/.cargo/bin/shprd),
# SHPRD_UPDATE_WORK (default ~/.shprd/self-update), SHPRD_UPDATE_LOCK_WAIT
# (seconds to wait for a live lock, default 3600) and SHPRD_UPDATE_LOCK_POLL.

set -eu

repo="${SHPRD_REPO:-$(pwd)}"
commit="${SHPRD_LANDED_COMMIT:?SHPRD_LANDED_COMMIT is not set}"
branch="${SHPRD_INTEGRATION_BRANCH:-}"
bin="${SHPRD_INSTALL_PATH:-$HOME/.cargo/bin/shprd}"
prev="$bin.prev"
tui="$(dirname "$bin")/shprd-tui"
tui_prev="$tui.prev"
work="${SHPRD_UPDATE_WORK:-$HOME/.shprd/self-update}"
wt="$work/wt"

say() { printf '%s self-update: %s\n' "$(date '+%Y-%m-%dT%H:%M:%S')" "$*"; }

mkdir -p "$work"

# One update at a time. A landing that arrives meanwhile starts another run of
# this script, which waits its turn here, builds the then-current head and, when
# that is the commit already installed, finds nothing to do below.
lock="$work/lock"
waited=0
lock_wait="${SHPRD_UPDATE_LOCK_WAIT:-3600}"
lock_poll="${SHPRD_UPDATE_LOCK_POLL:-5}"
until mkdir "$lock" 2>/dev/null; do
  # A lock that is not a folder (the empty file the removed in-app updater left
  # behind), or a folder with no readable pid, or one whose pid is gone, is stale.
  if [ ! -d "$lock" ]; then
    rm -f "$lock"
    continue
  fi
  holder="$(cat "$lock/pid" 2>/dev/null || true)"
  if [ -z "$holder" ] || ! kill -0 "$holder" 2>/dev/null; then
    rm -rf "$lock"
    continue
  fi
  waited=$((waited + lock_poll))
  if [ "$waited" -gt "$lock_wait" ]; then
    say "another update held the lock for $lock_wait seconds; giving up"
    exit 1
  fi
  sleep "$lock_poll"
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

# Never install a build that would replace a newer one: the commit must be the
# fetched tip of the integration branch or one of its ancestors. A task merged
# outside shprd once handed this script its own, stale head, and the installed
# shprd lost every task landed before it.
if [ -z "$branch" ]; then
  say "refusing to install $commit: SHPRD_INTEGRATION_BRANCH is not set, so there is no branch to check it against"
  exit 1
fi
{
  if ! git -C "$repo" fetch --quiet origin "+refs/heads/$branch:refs/remotes/origin/$branch"; then
    say "refusing to install $commit: the fetch of $branch failed, so the tip of $branch cannot be trusted and $commit might be behind it"
    exit 1
  fi
  if ! tip="$(git -C "$repo" rev-parse --verify --quiet "refs/remotes/origin/$branch^{commit}")"; then
    say "refusing to install $commit: the tip of $branch could not be read, so it cannot be told whether $commit is behind it"
    exit 1
  fi
  if ! git -C "$repo" merge-base --is-ancestor "$commit" "$tip"; then
    say "refusing to install $commit: it is not the tip of $branch ($tip) or an ancestor of it, so installing it could replace a newer build"
    exit 1
  fi
}

if [ -f "$bin.commit" ] && [ "$(cat "$bin.commit")" = "$commit" ]; then
  say "already built from $commit; nothing to do"
  exit 0
fi

git -C "$repo" worktree remove --force "$wt" >/dev/null 2>&1 || rm -rf "$wt"
git -C "$repo" worktree prune
git -C "$repo" worktree add --detach "$wt" "$commit"

desc="$(git -C "$wt" describe --tags --always)"
# Turn `git describe` into semver build metadata, so a build ahead of a release
# is never read as a pre-release of it by the update check:
#   v0.1.2 -> 0.1.2, v0.1.2-21-g5b655fce -> 0.1.2+21.g5b655fce,
#   5b655fce (no tag) -> 0.0.0+g5b655fce.
case "$desc" in
  v[0-9]*-[0-9]*-g*) version="$(printf '%s' "${desc#v}" | sed -E 's/^(.*)-([0-9]+)-(g[0-9a-f]+)$/\1+\2.\3/')" ;;
  v[0-9]*) version="${desc#v}" ;;
  [0-9]*.[0-9]*) version="$desc" ;;
  *) version="0.0.0+g$desc" ;;
esac
say "building $version"

# web/dist is embedded in a release build, so it is built first.
(cd "$wt/web" && npm ci && npm run build)

# `rustup which cargo` run inside the worktree honours its rust-toolchain.toml;
# the first `cargo` on PATH may not (Homebrew's ignores the pin).
cargo="$(cd "$wt" && rustup which cargo)"
# Pin the channel for every rustc and cargo call, including the build scripts and
# proc-macros compiled from ~/.cargo/registry: the rustup proxy there would
# otherwise fall back to the default toolchain (E0514 against the shared target).
channel="$(sed -n 's/^[[:space:]]*channel[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$wt/rust-toolchain.toml" | head -n 1)"
[ -n "$channel" ] || { say "no channel in $wt/rust-toolchain.toml"; exit 1; }
export RUSTUP_TOOLCHAIN="$channel"
export CARGO_TARGET_DIR="$work/target"
(cd "$wt" && SHPRD_VERSION="$version" "$cargo" build --release -p shprd -p shprd-tui)

built="$CARGO_TARGET_DIR/release/shprd"
[ -f "$built" ] || { say "the build left no binary at $built"; exit 1; }
built_tui="$CARGO_TARGET_DIR/release/shprd-tui"
[ -f "$built_tui" ] || { say "the build left no binary at $built_tui"; exit 1; }

# Keep what runs now as shprd.prev (a hard link, so the live path never has a
# moment with no binary), then swap the new one in with one atomic rename.
cp "$built" "$bin.new"
chmod 755 "$bin.new"
cp "$built_tui" "$tui.new"
chmod 755 "$tui.new"
if [ -e "$bin" ]; then
  rm -f "$prev"
  ln "$bin" "$prev"
fi
if [ -e "$tui" ]; then
  rm -f "$tui_prev"
  ln "$tui" "$tui_prev"
fi
mv -f "$bin.new" "$bin"
mv -f "$tui.new" "$tui"
say "installed $version at $bin and $tui"

"$bin" install herdr-desktop --allow-agent

if "$bin" service restart; then
  echo "$commit" >"$bin.commit"
  say "done: shprd runs $version"
  exit 0
fi

say "the new shprd did not come up healthy; putting the previous one back"
if [ -e "$tui_prev" ]; then
  mv -f "$tui_prev" "$tui"
fi
if [ -e "$prev" ]; then
  mv -f "$prev" "$bin"
  "$bin" install herdr-desktop --allow-agent || true
  "$bin" service restart || say "the previous shprd did not come up either: start it by hand"
else
  say "there is no $prev to go back to: start shprd by hand"
fi
exit 1
