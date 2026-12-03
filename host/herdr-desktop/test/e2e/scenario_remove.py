#!/usr/bin/env python3
"""SHP-163: remove a space from the sidebar, in one private Herdr window, with no pointer.

    python3 test/e2e/scenario_remove.py --shprd target/debug/shprd --mods host/herdr-desktop --out DIR

Two folders become spaces: `scratchpad` (a repository with no task: removable) and `busy`
(a run with unfinished tasks, no program running: refused). The window has no pointer driver
that leaves the person's foreground alone, so the row menu and its question are driven by the
spaces mod's own commands (`herdr-app do shprd-spaces.menu:<space>`, `menu-pick:remove`,
`confirm-yes`, `confirm-ok`), each of which runs the function the click calls. Screenshots:

    01-sidebar            both spaces listed
    02-menu               the scratchpad's menu with Remove space…
    03-question           "Remove “scratchpad”?" and what stays
    04-sidebar-after      scratchpad gone from the sidebar (and `GET /api/repos`)
    05-refusal            the busy space refused, naming its unfinished tasks

Isolation: the same private app home, HC session and XDG dirs as `scenario.py`, plus a private
HOME and stand-ins for every agent program first on PATH, so no real claude/codex ever starts
(a coordinator is prepared as soon as a space with a run is shown). Torn down by recorded pid.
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


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--shprd", required=True)
    ap.add_argument("--mods", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--max", type=int, default=900)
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
    # A private HOME and stand-in programs, first on every PATH this window builds.
    home = f"{base}/home"
    stand = f"{base}/standins"
    os.makedirs(home, exist_ok=True)
    os.makedirs(stand, exist_ok=True)
    for name in STAND_INS:
        path = f"{stand}/{name}"
        open(path, "w").write(f"#!/bin/sh\necho 'stand-in {name}'\nexec sleep 3600\n")
        os.chmod(path, os.stat(path).st_mode | stat.S_IXUSR)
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
        shutil.rmtree(env.app)
        shutil.copytree(sc.REAL_APP, env.app, ignore=shutil.ignore_patterns("herdr-app.sock", "*.sock"), symlinks=True)
        if os.path.isdir(sc.REAL_CORE):
            shutil.copytree(sc.REAL_CORE, f"{env.dirs['cfg']}/herdr-core", symlinks=True, ignore=shutil.ignore_patterns("*.sock"))
        cfg = f"{env.shprd_home}/.config/shprd"
        os.makedirs(cfg, exist_ok=True)
        open(f"{cfg}/settings.toml", "w").write('version = 1\n\n[roles.worker]\nagent = "claude"\n\n[roles.coordinator]\nagent = "claude"\n')
        shared_path = f"{env.app}/shared.json"
        shared = json.load(open(shared_path))
        shared["layout"] = "shprd"
        shared["spaces.picked"] = "herdr:sp0000dead0000000000000000000000000"
        json.dump(shared, open(shared_path, "w"))
        e = env.env(binary_dir)
        which = subprocess.run(["zsh", "-lic", "which claude"], env=e, capture_output=True, text=True).stdout.strip()
        sc.say(f"login shell finds claude at: {which}")
        assert which.startswith(stand), f"a real claude would start: {which}"
        r = sc.run([binary, "install", "herdr-desktop", "--from", mods, "--app-home", env.app], e, timeout=60)
        sc.say("install: " + (r.stdout.strip() or r.stderr.strip())[-200:])

        scratch = f"{base}/proj/scratchpad"
        busy = f"{base}/proj/busy"
        os.makedirs(scratch, exist_ok=True)
        subprocess.run(["git", "init", "-q", "-b", "main"], cwd=scratch, check=True)
        open(f"{scratch}/README.md", "w").write("scratch\n")
        subprocess.run(["git", "add", "-A"], cwd=scratch, check=True)
        subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-qm", "init"], cwd=scratch, check=True)
        # A run with two unfinished tasks and no program running (nothing is spawned).
        os.makedirs(busy, exist_ok=True)
        for cmd in (["init", "-q", "-b", "main"], ["config", "user.name", "t"], ["config", "user.email", "t@t"], ["config", "commit.gpgsign", "false"]):
            subprocess.run(["git", *cmd], cwd=busy, check=True)
        open(f"{busy}/a.txt", "w").write("one\n")
        subprocess.run(["git", "add", "-A"], cwd=busy, check=True)
        subprocess.run(["git", "commit", "-qm", "seed"], cwd=busy, check=True)
        base_cmd = [binary, "--repo", busy, "--home", env.shprd_home, "--no-dagr"]
        sc.run([*base_cmd, "run", "start", "--run-id", "r1", "--base", "main", "--integration", "shprd/r1/int"], e, cwd=busy, check=True)
        for tid in ("T1", "T2"):
            sc.run([*base_cmd, "agent", "task", "add", "--id", tid, "--title", f"shprd test {tid}", "--scope", "a.txt", "--acceptance", "it works"], e, cwd=busy, check=True)

        e = sc.start_window(env, binary_dir)
        assert e, "window did not start"
        sc.app_do(e, "layout.switch", name="shprd")
        time.sleep(3)
        spaces = {}
        for name, folder in (("scratchpad", scratch), ("busy", busy)):
            made = sc.app_do(e, "space.new", folder=folder, name=name)
            spaces[name] = made.get("space")
            # The New space dialog's own order: shprd's chat tab first, then the window's own tab closes.
            sc.app_do(e, "tab.new", space=spaces[name], name="Assistant", mod="shprd-chat", props=json.dumps({"space": "coordinator"}))
            if made.get("tab"):
                sc.app_do(e, "tab.close", id=made["tab"], confirmed="true")
        sc.wait_for(lambda: sc.service(e), "service up", 90)
        # The person's password: the user key the service writes for it is what the removal sends.
        sc.wait_for(lambda: post(e, "/api/password", {"password": "shprd test passphrase"}) == 200, "password set", 60)
        sc.wait_for(lambda: scratch in repos(e) and busy in repos(e), "both repositories served", 90)
        time.sleep(6)
        sc.shot(e, out, "01-sidebar")

        sc.say(f"spaces now: {json.dumps(sc.ls(e))[:600]}")

        def remove_flow(name, shots):
            sc.say(f"menu on {name}")
            sc.app_do(e, f"shprd-spaces.menu:{name}")
            time.sleep(2)
            if shots:
                sc.shot(e, out, "02-menu")
            sc.app_do(e, "shprd-spaces.menu-pick:remove")
            time.sleep(2)
            if shots:
                sc.shot(e, out, "03-question")
            sc.app_do(e, "shprd-spaces.confirm-yes")
            time.sleep(5)

        # The busy space first: its menu and question are the shots, then its refusal.
        remove_flow("busy", True)
        sc.shot(e, out, "05-refusal")
        still = busy in repos(e)
        sc.say(f"busy space refused and still served: {still}")
        failed |= not still
        sc.app_do(e, "shprd-spaces.confirm-ok")
        time.sleep(2)
        # Then the scratchpad: removed for good.
        remove_flow("scratchpad", False)
        gone = sc.wait_for(lambda: scratch not in repos(e), "scratchpad removed from the service", 60)
        time.sleep(4)
        sc.shot(e, out, "04-sidebar-after")
        sc.say(f"scratchpad forgotten by the service: {bool(gone)}; folder still on disk: {os.path.isdir(scratch)}; spaces: {json.dumps(sc.ls(e))[:400]}")
        failed |= not (bool(gone) and os.path.isdir(scratch))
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
