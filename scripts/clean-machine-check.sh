#!/usr/bin/env bash
# Clean-machine check: unpack a release tarball into a temp dir and prove it
# installs and starts with nothing of the maintainer's own machine around it.
#
# Usage: scripts/clean-machine-check.sh <shprd-VERSION-TARGET.tar.gz>
#
# Everything runs with a private HOME, XDG folders and Herdr app home, and every
# HERDR_*, HC_* and TUIOS_* variable is stripped. The script refuses to start if
# a private path would equal the real one (fail closed). Prints one line per
# step and exits 0 only when every step passed. The temp dirs and the service
# it starts are always removed on the way out.
set -uo pipefail

tarball="${1:-}"
if [ -z "$tarball" ] || [ ! -f "$tarball" ]; then
  echo "usage: $0 <shprd-VERSION-TARGET.tar.gz>" >&2
  exit 2
fi
tarball="$(cd "$(dirname "$tarball")" && pwd -P)/$(basename "$tarball")"

real_home="${HOME:-}"
real_app="${HERDR_APP_HOME:-$real_home/.config/herdr-app}"
real_shprd_home="${SHPRD_HOME:-$real_home}"

root="$(mktemp -d /private/tmp/shprd-clean-machine.XXXXXX 2>/dev/null || mktemp -d "${TMPDIR:-/tmp}/shprd-clean-machine.XXXXXX")"
root="$(cd "$root" && pwd -P)"
priv_home="$root/home"
app_home="$root/app-home"
repo="$root/repo"
unpack="$root/unpack"
mkdir -p "$priv_home/.config" "$priv_home/.local/state" "$priv_home/.local/share" \
  "$priv_home/.cache" "$app_home" "$repo" "$unpack"

serve_pid=""
failed=0

cleanup() {
  if [ -n "$serve_pid" ] && kill -0 "$serve_pid" 2>/dev/null; then
    kill "$serve_pid" 2>/dev/null
    for _ in 1 2 3 4 5 6 7 8 9 10; do
      kill -0 "$serve_pid" 2>/dev/null || break
      sleep 0.3
    done
    kill -9 "$serve_pid" 2>/dev/null
  fi
  case "$root" in
    /private/tmp/shprd-clean-machine.*|*/shprd-clean-machine.*) rm -rf "$root" ;;
  esac
  if [ -e "$root" ]; then
    echo "FAIL cleanup: $root was not removed"
    exit 1
  fi
}
trap cleanup EXIT

pass() { echo "ok   $1"; }
fail() { echo "FAIL $1${2:+: $2}"; failed=1; }

# Fail closed: no private path may equal, or sit inside, a real one.
guard() {
  local name="$1" private="$2" real="$3"
  [ -z "$real" ] && return 0
  real="$(cd "$real" 2>/dev/null && pwd -P || echo "$real")"
  case "$private/" in
    "$real"/*|"$real/") echo "FAIL isolation: private $name ($private) is the real one ($real)"; exit 1 ;;
  esac
}
guard HOME "$priv_home" "$real_home"
guard HERDR_APP_HOME "$app_home" "$real_app"
guard SHPRD_HOME "$priv_home" "$real_shprd_home"
guard XDG_CONFIG_HOME "$priv_home/.config" "${XDG_CONFIG_HOME:-$real_home/.config}"
guard XDG_STATE_HOME "$priv_home/.local/state" "${XDG_STATE_HOME:-$real_home/.local/state}"
guard XDG_DATA_HOME "$priv_home/.local/share" "${XDG_DATA_HOME:-$real_home/.local/share}"
pass "isolation: private HOME, XDG and app home differ from the real ones"

# Run a command with the private environment only: every HERDR_*, HC_* and
# TUIOS_* variable stripped, and the private folders named.
clean() {
  local args=() v
  while IFS= read -r v; do
    case "$v" in HERDR_*|HC_*|TUIOS_*|SHPRD_*|XDG_*) args+=(-u "$v") ;; esac
  done < <(env | sed 's/=.*//')
  env ${args[@]+"${args[@]}"} \
    HOME="$priv_home" SHPRD_HOME="$priv_home" HERDR_APP_HOME="$app_home" \
    XDG_CONFIG_HOME="$priv_home/.config" XDG_STATE_HOME="$priv_home/.local/state" \
    XDG_DATA_HOME="$priv_home/.local/share" XDG_CACHE_HOME="$priv_home/.cache" \
    PATH="/usr/bin:/bin:/usr/sbin:/sbin" "$@"
}

# 1. Unpack.
if tar -C "$unpack" -xzf "$tarball" 2>"$root/tar.err"; then
  dir="$(find "$unpack" -mindepth 1 -maxdepth 1 -type d | head -n1)"
  missing=""
  for f in shprd shprd-tui LICENSE THIRD_PARTY_NOTICES.md; do
    [ -f "$dir/$f" ] || missing="$missing $f"
  done
  if [ -n "$dir" ] && [ -z "$missing" ] && [ -x "$dir/shprd" ]; then
    pass "unpack: shprd, shprd-tui, LICENSE and THIRD_PARTY_NOTICES.md present"
  else
    fail "unpack" "missing:${missing:- a folder}"
  fi
else
  fail "unpack" "$(cat "$root/tar.err")"
fi
bin="${dir:-/nonexistent}/shprd"
[ -x "$bin" ] || { echo "FAIL cannot continue without the shprd binary"; exit 1; }

# The version the tarball name claims.
want="$(basename "$tarball" | sed -E 's/^shprd-(.+)-[a-z0-9_]+-apple-darwin\.tar\.gz$/\1/')"

# 2. --version.
out="$(clean "$bin" --version 2>&1)"; rc=$?
if [ $rc -eq 0 ] && [ "$out" = "shprd $want" ]; then
  pass "version: $out"
else
  fail "version" "got '$out' (exit $rc), want 'shprd $want'"
fi
version="${out#shprd }"

# 3. doctor. Exit status 0 is the pass; the report is not parsed.
if out="$(clean "$bin" doctor --no-quota 2>&1)"; then
  pass "doctor: exits 0"
else
  fail "doctor" "exit $?: $(echo "$out" | tail -n 3 | tr '\n' ' ')"
fi

# 4. install herdr-desktop into the private app home.
if out="$(clean "$bin" install herdr-desktop --app-home "$app_home" 2>&1)"; then
  miss=""
  for f in layouts/shprd.json mods/shprd-tasks/main.js mods/shprd-tasks/mod.json \
           mods/shprd-tasks/lib/client.js data/shprd-desktop/manifest.json keys.json; do
    [ -f "$app_home/$f" ] || miss="$miss $f"
  done
  if [ -n "$miss" ]; then
    fail "install herdr-desktop" "files missing:$miss"
  elif ! grep -q '[^[:space:]]' "$app_home/keys.json" || ! /usr/bin/python3 -I -c \
      'import json,sys; d=json.load(open(sys.argv[1])); sys.exit(0 if d else 1)' "$app_home/keys.json"; then
    fail "install herdr-desktop" "keys.json has no keys"
  else
    pass "install herdr-desktop: layout, mods, manifest present; keys merged"
  fi
else
  fail "install herdr-desktop" "$(echo "$out" | tail -n 3 | tr '\n' ' ')"
fi

# 5. serve on a temp repo: health and the web app.
if git -C "$repo" init -q 2>/dev/null \
   && git -C "$repo" -c user.name=check -c user.email=check@example.invalid \
        commit -q --allow-empty -m init 2>/dev/null; then
  :
fi
state="$priv_home/.local/state/shprd/service.json"
clean "$bin" --repo "$repo" --home "$priv_home" serve --port 0 >"$root/serve.log" 2>&1 &
serve_pid=$!
disown "$serve_pid" 2>/dev/null
port=""
for _ in $(seq 1 100); do
  if [ -f "$state" ]; then
    port="$(/usr/bin/python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["port"])' "$state" 2>/dev/null || true)"
    [ -n "$port" ] && break
  fi
  kill -0 "$serve_pid" 2>/dev/null || break
  sleep 0.3
done
if [ -z "$port" ]; then
  fail "serve" "no service.json; log: $(tail -n 3 "$root/serve.log" | tr '\n' ' ')"
else
  health=""
  for _ in $(seq 1 30); do
    health="$(curl -fsS --max-time 3 "http://127.0.0.1:$port/api/health" 2>/dev/null)" && break
    sleep 0.3
  done
  hv="$(printf '%s' "$health" | /usr/bin/python3 -I -c 'import json,sys; print(json.load(sys.stdin).get("version",""))' 2>/dev/null)"
  if [ -n "$hv" ] && [ "$hv" = "$version" ]; then
    pass "serve: /api/health answers version $hv on port $port"
  else
    fail "serve health" "got '$health', want version $version"
  fi
  page="$(curl -fsS --max-time 5 "http://127.0.0.1:$port/" 2>/dev/null)"
  if printf '%s' "$page" | grep -qi '<div id="root"\|<script'; then
    pass "serve: / serves the web app"
  else
    fail "serve web app" "/ did not return the app's HTML"
  fi
fi

# 6. Stop everything.
if [ -n "$serve_pid" ]; then
  kill "$serve_pid" 2>/dev/null
  for _ in $(seq 1 20); do kill -0 "$serve_pid" 2>/dev/null || break; sleep 0.3; done
  if kill -0 "$serve_pid" 2>/dev/null; then
    fail "stop" "shprd serve (pid $serve_pid) still running"
  else
    pass "stop: shprd serve ended"
  fi
  serve_pid=""
fi

if [ $failed -eq 0 ]; then
  echo "PASS clean-machine check: every step passed"
  exit 0
fi
echo "FAIL clean-machine check: see the FAIL lines above"
exit 1
