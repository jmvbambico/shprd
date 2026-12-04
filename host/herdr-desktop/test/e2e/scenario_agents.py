#!/usr/bin/env python3
"""SHP-164: the Agents list holds every space's agents; Grouped folds them per space; a click on another space's row switches to it.

    python3 test/e2e/scenario_agents.py --shprd target/debug/shprd --mods host/herdr-desktop --out DIR [--hold]

ONE private Herdr window (live.py's isolation: private HC/XDG/SHPRD dirs, a copy of the app home, torn
down by recorded pid). The agents are `fake_claude.py` (no model, no network). Steps: a run with one task,
its worker spawned, the task opened from the Tasks list; then the window's own list of tabs and panes is
read and the shots are taken. `--hold` waits for DIR/quit before it tears down, for a manual look.
"""
import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import scenario as sc  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--shprd", required=True)
    ap.add_argument("--mods", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--hold", action="store_true")
    ap.add_argument("--stale", action="store_true", help="SHP-203: make beta's board build really slow (a git that sleeps there) and shoot the stale note")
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
    fakebin = f"{base}/fakebin"
    os.makedirs(fakebin)
    shutil.copy(f"{HERE}/fake_claude.py", f"{fakebin}/claude")
    os.chmod(f"{fakebin}/claude", 0o755)
    slow_flag = f"{base}/slow-beta"
    with open(f"{fakebin}/git", "w") as f:
        # Inert until `slow-beta` exists; then every git run in beta's folder takes 30 s, so beta's board build is slow for real.
        f.write(f'#!/bin/sh\nif [ -f "{slow_flag}" ]; then case "$PWD $*" in *"/proj/beta"*) sleep 30;; esac; fi\nexec /usr/bin/git "$@"\n')
    os.chmod(f"{fakebin}/git", 0o755)
    zdot = f"{base}/zdot"
    os.makedirs(zdot)
    open(f"{zdot}/.zshrc", "w").write(f'export PATH="{fakebin}:{binary_dir}:$PATH"\n')
    plain_env = env.env

    def with_zdot(bdir):
        e = plain_env(bdir)
        e["ZDOTDIR"] = zdot
        e["PATH"] = f"{fakebin}:{e['PATH']}"
        return e

    env.env = with_zdot
    slug_dirs = []
    try:
        shutil.rmtree(env.app)
        shutil.copytree(sc.REAL_APP, env.app, ignore=shutil.ignore_patterns("herdr-app.sock", "*.sock"), symlinks=True)
        if os.path.isdir(sc.REAL_CORE):
            shutil.copytree(sc.REAL_CORE, f"{env.dirs['cfg']}/herdr-core", symlinks=True, ignore=shutil.ignore_patterns("*.sock"))
        cfg = f"{env.shprd_home}/.config/shprd"
        os.makedirs(cfg, exist_ok=True)
        open(f"{cfg}/settings.toml", "w").write(
            'version = 1\n\n[roles.worker]\nagent = "claude"\nmodel = "sonnet"\neffort = "low"\n\n'
            '[roles.coordinator]\nagent = "claude"\nmodel = "sonnet"\n'
        )
        shared_path = f"{env.app}/shared.json"
        shared = json.load(open(shared_path))
        shared["layout"] = "shprd"
        shared["spaces.picked"] = "herdr:sp0000dead0000000000000000000000000"
        json.dump(shared, open(shared_path, "w"))
        e = env.env(binary_dir)
        r = sc.run([binary, "install", "herdr-desktop", "--from", mods, "--app-home", env.app], e, timeout=60)
        sc.say("install: " + (r.stdout.strip() or r.stderr.strip())[-200:])
        folders = {}
        for name in ("alpha", "beta"):
            folder = f"{base}/proj/{name}"
            os.makedirs(folder, exist_ok=True)
            subprocess.run(["git", "init", "-q", "-b", "main"], cwd=folder, check=True)
            open(f"{folder}/README.md", "w").write(f"{name}\n")
            subprocess.run(["git", "add", "-A"], cwd=folder, check=True)
            subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"], cwd=folder, check=True)
            slug_dirs.append(os.path.join(sc.HOME, ".claude", "projects", re.sub(r"[^A-Za-z0-9]", "-", os.path.realpath(folder))))
            folders[name] = folder
        w = sc.run(["zsh", "-lc", "which claude"], e, timeout=20)
        sc.say("claude resolves to: " + w.stdout.strip())
        assert fakebin in w.stdout, "the stand-in is not first on PATH"
        e = sc.start_window(env, binary_dir)
        assert e, "window did not start"
        sc.app_do(e, "layout.switch", name="shprd")
        time.sleep(3)
        spaces = {}
        for name, folder in folders.items():
            made = sc.app_do(e, "space.new", folder=folder, name=name)
            space = made.get("space")
            spaces[name] = space
            sc.app_do(e, "tab.new", space=space, name="Assistant", mod="shprd-chat", props=json.dumps({"space": "coordinator"}))
            if made.get("tab"):
                sc.app_do(e, "tab.close", id=made["tab"], confirmed="true")
            sc.wait_for(lambda: sc.service(e), "service up", 120)
            time.sleep(6)

        def cli(folder, *a):
            r = sc.run([binary, "--repo", folder, "--as", "human", *a], e, timeout=90)
            sc.say(f"shprd {' '.join(a)[:60]} -> {(r.stdout.strip() or r.stderr.strip())[-200:]}")
            return r

        for name, folder in folders.items():
            cli(folder, "run", "start", "--run-id", "r1", "--base", "main", "--integration", "integration/m1")
            cli(folder, "agent", "task", "add", "--id", "T1", "--title", f"Task of {name}", "--acceptance", "it works")
            cli(folder, "agent", "spawn", "--task", "T1", "--agent", "claude/sonnet")
        time.sleep(12)
        # Back to the first space: the shown repository is alpha, so beta's agents are "another space".
        sc.app_do(e, "space.select", id=spaces["alpha"])
        time.sleep(3)
        live = sc.api(e, "GET", "/api/live-agents", folders["alpha"])
        json.dump(live, open(f"{out}/live-agents.json", "w"), indent=1)
        ids = {}
        for repo in live.get("repos", []):
            for agent in repo["view"]["live_agents"]:
                ids[(repo["view"]["spaces"][0]["name"], agent["role"])] = agent["id"]
        sc.say(f"agents: {ids}")
        sc.shot(e, out, "1-ungrouped")
        sc.app_do(e, "shprd-agents.grouped")
        time.sleep(3)
        sc.shot(e, out, "2-grouped")
        before = [s.get("active") for s in sc.ls(e).get("spaces", [])]
        sc.say(f"spaces before click: {json.dumps(sc.ls(e))[:600]}")
        target = ids.get(("beta", "worker"))
        sc.app_do(e, "shprd-agents.open:" + str(target))
        time.sleep(6)
        json.dump(sc.ls(e), open(f"{out}/ls-after-click.json", "w"), indent=1)
        sc.shot(e, out, "3-after-click-beta-row")
        if args.stale:
            open(slow_flag, "w").close()
            sc.say("beta's git is now slow: its next board build overruns the budget")
            time.sleep(45)
            sc.shot(e, out, "4-stale-note")
            stale = sc.api(e, "GET", "/api/live-agents", folders["alpha"])
            json.dump(stale, open(f"{out}/live-agents-stale.json", "w"), indent=1)
            sc.say("stale flags: " + json.dumps([[r["repo"], r.get("stale")] for r in stale.get("repos", [])]))
        if args.hold:
            open(f"{base}/env.sh", "w").write("".join(f"export {k}='{v}'\n" for k, v in e.items()))
            sc.say(f"HOLD base={base}")
            while not os.path.exists(f"{base}/quit"):
                time.sleep(2)
    finally:
        left = sc.teardown(env, binary_dir, False)
        sc.say(f"torn down; processes left: {left}")


if __name__ == "__main__":
    main()
