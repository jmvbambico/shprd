#!/usr/bin/env python3
"""SHP-25: a task's tab wears its worker's harness icon and shows that worker's own chat.

    python3 test/e2e/scenario_tasktab.py --shprd target/debug/shprd --mods host/herdr-desktop --out DIR [--hold]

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
        def mkrepo(name):
            f = f"{base}/proj/{name}"
            os.makedirs(f, exist_ok=True)
            subprocess.run(["git", "init", "-q", "-b", "main"], cwd=f, check=True)
            open(f"{f}/README.md", "w").write(name + "\n")
            subprocess.run(["git", "add", "-A"], cwd=f, check=True)
            subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"], cwd=f, check=True)
            slug_dirs.append(os.path.join(sc.HOME, ".claude", "projects", re.sub(r"[^A-Za-z0-9]", "-", os.path.realpath(f))))
            return f

        folder = mkrepo("repoa")
        folder_b = mkrepo("repob")
        e = sc.start_window(env, binary_dir)
        assert e, "window did not start"
        sc.app_do(e, "layout.switch", name="shprd")
        time.sleep(3)
        made = sc.app_do(e, "space.new", folder=folder, name="repoa")
        space = made.get("space")
        sc.app_do(e, "tab.new", space=space, name="Assistant", mod="shprd-chat", props=json.dumps({"space": "coordinator"}))
        if made.get("tab"):
            sc.app_do(e, "tab.close", id=made["tab"], confirmed="true")
        madeb = sc.app_do(e, "space.new", folder=folder_b, name="repob")
        space_b = madeb.get("space")
        sc.app_do(e, "tab.new", space=space_b, name="Assistant", mod="shprd-chat", props=json.dumps({"space": "coordinator"}))
        if madeb.get("tab"):
            sc.app_do(e, "tab.close", id=madeb["tab"], confirmed="true")
        sc.wait_for(lambda: sc.service(e), "service up", 120)
        time.sleep(6)

        def cli(*a):
            r = sc.run([binary, "--repo", folder, "--as", "human", *a], e, timeout=90)
            sc.say(f"shprd {' '.join(a)[:60]} -> {(r.stdout.strip() or r.stderr.strip())[-200:]}")
            return r

        cli("run", "start", "--run-id", "r1", "--base", "main", "--integration", "integration/m1")
        for i in (1, 2, 3):
            cli("agent", "task", "add", "--id", f"T{i}", "--title", f"Survive check {i}", "--acceptance", "it works")
        cli("agent", "spawn", "--task", "T1", "--agent", "claude/sonnet")
        time.sleep(10)
        # D1: T1's chat tab opens in repoa's space; the window then shows repob's space for longer
        # than the tabs mod's 5 s read.
        sc.app_do(e, "space.select", id=space)
        time.sleep(2)
        made = sc.app_do(e, "tab.new", space=space, name="T1", mod="shprd-chat", props=json.dumps({"space": "T1"}), focus="true")
        sc.say(f"tab.new -> {made}")
        time.sleep(6)
        sc.shot(e, out, "1-task-tab-open-in-repoa")
        sc.app_do(e, "space.select", id=space_b)
        time.sleep(14)
        sc.shot(e, out, "2-repob-shown-after-14s")
        sc.app_do(e, "space.select", id=space)
        time.sleep(4)
        data = sc.ls(e)
        json.dump(data, open(f"{out}/ls-after-switch-back.json", "w"), indent=1)
        sc.say("T1 tab still open in repoa: " + str("T1" in json.dumps(data)))
        sc.shot(e, out, "3-back-in-repoa-T1-tab-still-there")
        # D23: the service hangs for 12 s (one slow read, then a longer miss); the panes keep their rows.
        svc = json.load(open(f"{e['XDG_STATE_HOME']}/shprd/service.json"))
        pid = int(svc["pid"])
        sc.say(f"stopping the private service pid {pid} for 14 s")
        os.kill(pid, 19)
        try:
            time.sleep(14)
            sc.shot(e, out, "4-service-hung-panes-keep-rows")
        finally:
            os.kill(pid, 18)
        time.sleep(5)
        sc.shot(e, out, "5-service-back")
        if args.hold:
            open(f"{base}/env.sh", "w").write("".join(f"export {k}='{v}'\n" for k, v in e.items()))
            sc.say(f"HOLD base={base} folder={folder}")
            while not os.path.exists(f"{base}/quit"):
                time.sleep(2)
    finally:
        left = sc.teardown(env, binary_dir, False)
        sc.say(f"torn down; processes left: {left}")


if __name__ == "__main__":
    main()
