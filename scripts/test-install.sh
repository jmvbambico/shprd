#!/bin/sh
# Tests scripts/install.sh against a fixture release (fake binaries, real
# tarball layout and SHA256SUMS), served from a folder through file://.
# Usage: scripts/test-install.sh [releases-dir]
#   With a releases-dir laid out like GitHub's (latest/download/SHA256SUMS and
#   download/v<version>/<tarballs>), installs those real assets instead and
#   only checks the install and the receipt (CI passes the just-built ones).
set -eu
here="$(cd "$(dirname "$0")" && pwd -P)"
installer="$here/install.sh"
root="$(mktemp -d "${TMPDIR:-/tmp}/shprd-install-test.XXXXXX")"
trap 'rm -rf "$root"' EXIT INT TERM
fail=0
ok() { printf 'ok   %s\n' "$1"; }
bad() { printf 'FAIL %s\n' "$1"; fail=1; }

case "$(uname -s)" in Darwin) os=apple-darwin ;; *) os=unknown-linux-gnu ;; esac
case "$(uname -m)" in arm64 | aarch64) arch=aarch64 ;; *) arch=x86_64 ;; esac
target="$arch-$os"

# A private HOME and PATH with no shprd on it, so the real machine is never read.
export HOME="$root/home"; mkdir -p "$HOME"
cleanpath="/usr/bin:/bin"

# run <install dir> [env...]: runs the installer, output in $root/out, status in $?.
run() {
  d="$1"; shift
  env -i HOME="$HOME" PATH="${TESTPATH:-$cleanpath}" TMPDIR="$root" SHPRD_INSTALL_DIR="$d" \
    SHPRD_RELEASES_URL="file://$releases" "$@" sh "$installer" >"$root/out" 2>&1
}

if [ $# -ge 1 ]; then
  releases="$(cd "$1" && pwd -P)"
  d="$root/real"
  run "$d" || { cat "$root/out"; bad "real assets install"; exit 1; }
  grep -q '"installer": "shprd-release"' "$d/shprd-install.json" && ok "receipt written" || bad "receipt"
  v="$("$d/shprd" --version)"; echo "$v"
  case "$v" in shprd\ *) ok "installed shprd runs" ;; *) bad "installed shprd runs" ;; esac
  test -x "$d/shprd-tui" && ok "shprd-tui installed" || bad "shprd-tui"
  exit "$fail"
fi

# --- fixture release ---
releases="$root/releases"
mkdir_release() { # version
  v="$1"; name="shprd-$v-$target"
  mkdir -p "$root/stage/$name" "$releases/download/v$v"
  for b in shprd shprd-tui; do
    printf '#!/bin/sh\necho "%s %s"\n' "$b" "$v" > "$root/stage/$name/$b"
    chmod +x "$root/stage/$name/$b"
  done
  tar -C "$root/stage" -czf "$releases/download/v$v/$name.tar.gz" "$name"
  (cd "$releases/download/v$v" && {
    # an unrelated platform's line first, as the real file has four tarballs
    echo "0000000000000000000000000000000000000000000000000000000000000000  shprd-$v-other-target.tar.gz"
    if command -v sha256sum >/dev/null 2>&1; then sha256sum "$name.tar.gz"; else shasum -a 256 "$name.tar.gz"; fi
  } > SHA256SUMS)
}
mkdir_release 0.1.0
mkdir_release 0.2.0
mkdir -p "$releases/latest/download"
cp "$releases/download/v0.2.0/SHA256SUMS" "$releases/latest/download/SHA256SUMS"

# 1. fresh install of the latest
d="$root/a/bin"
run "$d" && [ "$("$d/shprd" --version)" = "shprd 0.2.0" ] && ok "installs the latest" || { cat "$root/out"; bad "installs the latest"; }
[ -x "$d/shprd-tui" ] && ok "installs shprd-tui" || bad "installs shprd-tui"
[ "$(cat "$d/shprd-install.json")" = "{\"installer\": \"shprd-release\", \"version\": \"0.2.0\", \"target\": \"$target\"}" ] \
  && ok "writes the receipt the updater reads" || { cat "$d/shprd-install.json"; bad "receipt"; }

# 2. re-run over its own install, pinned to an older version
run "$d" SHPRD_VERSION=0.1.0 && [ "$("$d/shprd" --version)" = "shprd 0.1.0" ] \
  && grep -q '"version": "0.1.0"' "$d/shprd-install.json" && ok "re-installs over its own, pinned version" || { cat "$root/out"; bad "re-install"; }

# 3. refuses a shprd with no receipt in the folder (Homebrew/cargo)
d="$root/b/bin"; mkdir -p "$d"; printf '#!/bin/sh\necho mine\n' > "$d/shprd"; chmod +x "$d/shprd"
if run "$d"; then bad "refuses a shprd it did not install"; else
  grep -q "did not install" "$root/out" && [ "$("$d/shprd")" = mine ] && [ ! -e "$d/shprd-install.json" ] \
    && ok "refuses a shprd it did not install, changes nothing" || { cat "$root/out"; bad "refusal"; }
fi

# 4. a Homebrew-looking or cargo shprd elsewhere on PATH names the removal command
for pair in "Cellar/shprd/0.1.0/bin:brew uninstall shprd" ".cargo/bin:cargo uninstall shprd"; do
  sub="${pair%%:*}"; cmd="${pair#*:}"
  o="$root/path/$sub"; mkdir -p "$o"; printf '#!/bin/sh\necho other\n' > "$o/shprd"; chmod +x "$o/shprd"
  TESTPATH="$o:$cleanpath"; run_status=0; run "$root/c/bin" || run_status=$?; unset TESTPATH
  if [ "$run_status" = 0 ]; then bad "refuses on PATH: $sub"; else
    grep -q "$cmd" "$root/out" && [ ! -e "$root/c/bin/shprd" ] && ok "refuses a PATH shprd, says '$cmd'" || { cat "$root/out"; bad "PATH refusal $sub"; }
  fi
done

# 4b. Homebrew's bin link (/usr/local/bin or linuxbrew) points into the Cellar
o="$root/brew/Cellar/shprd/0.1.0/bin"; mkdir -p "$o" "$root/brew/bin"
printf '#!/bin/sh\necho other\n' > "$o/shprd"; chmod +x "$o/shprd"; ln -s "$o/shprd" "$root/brew/bin/shprd"
TESTPATH="$root/brew/bin:$cleanpath"; run_status=0; run "$root/c2/bin" || run_status=$?; unset TESTPATH
if [ "$run_status" = 0 ]; then bad "refuses a symlinked Homebrew shprd"; else
  grep -q "brew uninstall shprd" "$root/out" && ! grep -q "SHPRD_INSTALL_DIR" "$root/out" && [ ! -e "$root/c2/bin/shprd" ] \
    && ok "a Homebrew bin symlink says 'brew uninstall shprd'" || { cat "$root/out"; bad "symlink refusal"; }
fi

# 5. checksum mismatch installs nothing
mkdir_release 0.3.0
printf '%s  shprd-0.3.0-%s.tar.gz\n' "1111111111111111111111111111111111111111111111111111111111111111" "$target" > "$releases/download/v0.3.0/SHA256SUMS"
if run "$root/e/bin" SHPRD_VERSION=0.3.0; then bad "rejects a bad checksum"; else
  grep -q "does not match SHA256SUMS" "$root/out" && [ ! -e "$root/e/bin/shprd" ] && ok "rejects a bad checksum, installs nothing" || { cat "$root/out"; bad "checksum"; }
fi

# 6. a version with no build for this target
if run "$root/f/bin" SHPRD_VERSION=9.9.9; then bad "unknown version fails"; else ok "unknown version fails"; fi

exit "$fail"
