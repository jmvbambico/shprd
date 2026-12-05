#!/usr/bin/env python3
"""SHP-242: Settings › Remote tunnel — Off, Failed, On, and On with the QR shown, in one private Herdr window.

    python3 test/e2e/scenario_shp241.py --shprd target/debug/shprd --mods host/herdr-desktop --out DIR

One folder becomes a space (`shop`) with a coordinator tab. The window has no pointer driver that
leaves the person's foreground alone, so Settings is opened by the spaces mod's own
`settings:<page>[:<verb>]` command, which runs the function the click calls. Screenshots:

    tunnel-1-off, tunnel-2-failed, tunnel-3-on, tunnel-4-on-qr

A stand-in `cloudflared` (first on PATH) prints a fake link, or fails, by the mode in `cloudflared.mode`.
Show QR is a real click (realclick.py), which only reaches the private window.
"""
import argparse
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import scenario as sc  # noqa: E402
import realclick as rc  # noqa: E402

STAND_INS = ("claude", "codex", "pi", "opencode", "kilo", "gemini", "amp")


def post(env, path, body, token_only=True, extra=None):
    svc = sc.service(env)
    headers = {"authorization": f"Bearer {svc['token']}", "content-type": "application/json", "x-shprd": "1"}
    headers.update(extra or {})
    req = urllib.request.Request(svc["base"] + path, data=json.dumps(body).encode(), headers=headers, method="POST")
    with urllib.request.urlopen(req, timeout=30) as r:
        return r.status


def repos(env):
    svc = sc.service(env)
    req = urllib.request.Request(svc["base"] + "/api/repos", headers={"authorization": f"Bearer {svc['token']}"})
    with urllib.request.urlopen(req, timeout=30) as r:
        return [x["root"] for x in json.loads(r.read().decode())["repos"]]


PASSWORD = "shprd test password 2099"


def put_settings(env, folder, key, value, also=None):
    """A repo-layer settings write with the person's password, as Settings sends it."""
    svc = sc.service(env)
    url = f"{svc['base']}/api/settings?repo={urllib.request.quote(folder, safe='')}"
    headers = {"authorization": f"Bearer {svc['token']}", "content-type": "application/json", "x-shprd": "1", "x-shprd-password": PASSWORD}
    body = json.dumps({"key": key, "value": value, "for_repo": True, **({"also": also} if also else {})}).encode()
    with urllib.request.urlopen(urllib.request.Request(url, data=body, headers=headers, method="PUT"), timeout=30) as r:
        return json.loads(r.read().decode() or "{}")


def start(env, mode_file, mode, user_key):
    open(mode_file, "w").write(mode)
    svc = sc.service(env)
    headers = {"authorization": f"Bearer {svc['token']}", "content-type": "application/json", "x-shprd": "1", "x-shprd-user-key": user_key}
    req = urllib.request.Request(svc["base"] + "/api/tunnels/start", data=json.dumps({"provider": "cloudflared"}).encode(), headers=headers, method="POST")
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            return r.status, r.read().decode()[:200]
    except urllib.error.HTTPError as err:
        return err.code, err.read().decode()[:300]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--shprd", required=True)
    ap.add_argument("--mods", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()
    binary = os.path.abspath(args.shprd)
    binary_dir = os.path.dirname(binary)
    mods = os.path.abspath(args.mods)
    out = os.path.abspath(args.out)
    os.makedirs(out, exist_ok=True)
    base = tempfile.mkdtemp(prefix="shpe2e-", dir="/private/tmp")
    assert base.startswith("/private/tmp/shpe2e-")
    sc.CURRENT_BASE = base
    env = sc.Env(base)
    for d in [env.app, env.shprd_home, *env.dirs.values()]:
        os.makedirs(d, exist_ok=True)
    home = f"{base}/home"
    stand = f"{base}/standins"
    os.makedirs(home, exist_ok=True)
    os.makedirs(stand, exist_ok=True)
    mode_file = f"{base}/cloudflared.mode"
    open(mode_file, "w").write("ok")
    for name in STAND_INS:
        path = f"{stand}/{name}"
        open(path, "w").write(f"#!/bin/sh\necho 'stand-in {name}'\nexec sleep 3600\n")
        os.chmod(path, os.stat(path).st_mode | stat.S_IXUSR)
    cf = f"{stand}/cloudflared"
    open(cf, "w").write(
        "#!/bin/sh\n"
        '[ "$1" = "--version" ] && { echo "cloudflared version 2026.12.0 (built 2026-12-01-1200 UTC)"; exit 0; }\n'
        f'if [ "$(cat {mode_file})" = fail ]; then echo "ERR failed to reach the Cloudflare edge: connection refused" >&2; exit 1; fi\n'
        "echo 'INF |  https://shprd-test-2099.trycloudflare.com  |' >&2\n"
        "exec sleep 3600\n"
    )
    os.chmod(cf, os.stat(cf).st_mode | stat.S_IXUSR)
    zdot = f"{base}/zdot"
    os.makedirs(zdot, exist_ok=True)
    open(f"{zdot}/.zshrc", "w").write(f'export PATH="{stand}:{binary_dir}:$PATH"\n')
    plain_env = env.env

    def private_env(bdir):
        e = plain_env(f"{stand}:{bdir}")
        e["HOME"] = home
        e["ZDOTDIR"] = zdot
        assert e["HOME"] != sc.HOME
        return e

    env.env = private_env
    failed = False
    try:
        rc.tools(f"{base}/tools")
        shutil.rmtree(env.app)
        shutil.copytree(sc.REAL_APP, env.app, ignore=shutil.ignore_patterns("herdr-app.sock", "*.sock"), symlinks=True)
        if os.path.isdir(sc.REAL_CORE):
            shutil.copytree(sc.REAL_CORE, f"{env.dirs['cfg']}/herdr-core", symlinks=True, ignore=shutil.ignore_patterns("*.sock"))
        cfg = f"{home}/.config/shprd"
        os.makedirs(cfg, exist_ok=True)
        open(f"{cfg}/settings.toml", "w").write('version = 1\n\n[roles.worker]\nagent = "claude"\n\n[roles.coordinator]\nagent = "claude"\nmodel = "opus"\nperm = "bypassPermissions"\n')
        shared_path = f"{env.app}/shared.json"
        shared = json.load(open(shared_path))
        shared["layout"] = "shprd"
        shared["spaces.picked"] = "herdr:sp0000dead0000000000000000000000000"
        json.dump(shared, open(shared_path, "w"))
        e = env.env(binary_dir)
        r = sc.run([binary, "install", "herdr-desktop", "--from", mods, "--app-home", env.app], e, timeout=60)
        sc.say("install: " + (r.stdout.strip() or r.stderr.strip())[-200:])
        repo = f"{base}/proj/shop"
        os.makedirs(repo, exist_ok=True)
        for cmd in (["init", "-q", "-b", "main"], ["config", "user.name", "t"], ["config", "user.email", "t@t"], ["config", "commit.gpgsign", "false"]):
            subprocess.run(["git", *cmd], cwd=repo, check=True)
        open(f"{repo}/a.txt", "w").write("one\n")
        subprocess.run(["git", "add", "-A"], cwd=repo, check=True)
        subprocess.run(["git", "commit", "-qm", "seed"], cwd=repo, check=True)
        e = sc.start_window(env, binary_dir)
        assert e, "window did not start"
        pids = rc.window_pid(env.window.pid)
        sc.app_do(e, "layout.switch", name="shprd")
        time.sleep(3)
        made = sc.app_do(e, "space.new", folder=repo, name="shop")
        sp = made.get("space")
        sc.app_do(e, "tab.new", space=sp, name="Assistant", mod="shprd-chat", props=json.dumps({"space": "coordinator"}))
        if made.get("tab"):
            sc.app_do(e, "tab.close", id=made["tab"], confirmed="true")
        sc.wait_for(lambda: sc.service(e), "service up", 90)
        time.sleep(6)
        sc.api(e, "POST", "/api/password", repo, {"password": PASSWORD})
        user_key = open(f"{home}/.config/shprd/user.key").read().strip()
        sc.app_do(e, "shprd-spaces.settings:remote")
        time.sleep(8)
        sc.shot(e, out, "tunnel-1-off")
        sc.say(f"fail start: {start(e, mode_file, 'fail', user_key)}")
        time.sleep(11)
        sc.shot(e, out, "tunnel-2-failed")
        sc.say(f"ok start: {start(e, mode_file, 'ok', user_key)}")
        time.sleep(11)
        sc.shot(e, out, "tunnel-3-on")
        p = sc.shot(e, out, "tunnel-3b-find")
        hit = rc.find(p, "Show", nth=0)
        sc.say(f"Show QR found at {hit}")
        if hit:
            size = rc.words(p)[1]
            sc.say(f"click: {rc.click_px(pids, hit, size, log=sc.say, mode='--hid')}")
            time.sleep(2)
        sc.shot(e, out, "tunnel-4-on-qr")
        sc.app_do(e, "overlay.close")
    finally:
        left = sc.teardown(env, binary_dir, False)
        sc.say(f"torn down; left: {left}")
        failed |= bool(left)
    return 1 if failed else 0


if __name__ == "__main__":
    code = 1
    try:
        code = main()
    finally:
        if sc.CURRENT_BASE and os.path.exists(sc.CURRENT_BASE):
            sc.cleanup(sc.CURRENT_BASE)
    sys.exit(code)
