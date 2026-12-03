#!/usr/bin/env python3
"""SHP-147: live proof of ND19 (tab bar follows a switch), ND21 (a stale board says so), ND22 (Review opens Accept), ND23 (a chose word lapses).

    python3 test/e2e/scenario_shp147.py --shprd target/debug/shprd --mods host/herdr-desktop --out DIR [--hold]

ONE private Herdr window with two repository spaces (live.py's isolation: private HC/XDG/SHPRD dirs, a
copy of the app home, torn down by recorded pid). The agents are `fake_claude.py` (no model, no network).
Steps: space A and B are switched and the tab bar's board follows (ND19, 3 shots); a task tab opens and
its card's Review button opens the Accept card (ND22, 2 shots); the card says "You chose" and then has its
buttons back after 5 s (ND23, 2 shots); the private service is stopped (SIGSTOP) for about 150 s, past the
60 s hold, and the panes say the board is stale, then the service resumes (ND21, 4 shots). Eleven shots in all.
`--hold` waits for DIR/quit before it tears down, for a manual look.
"""
import argparse
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import scenario as sc  # noqa: E402
import fixture  # noqa: E402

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

        folder = f"{base}/proj/repoa"
        slug_dirs.append(os.path.join(sc.HOME, ".claude", "projects", re.sub(r"[^A-Za-z0-9]", "-", os.path.realpath(folder))))
        fixture.seed(binary, folder, env.shprd_home, e)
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

        def cli_b(*a):
            r = sc.run([binary, "--repo", folder_b, "--as", "human", *a], e, timeout=90)
            sc.say(f"[B] shprd {' '.join(a)[:60]} -> {(r.stdout.strip() or r.stderr.strip())[-200:]}")

        cli_b("run", "start", "--run-id", "rb", "--base", "main", "--integration", "integration/b")
        cli_b("agent", "task", "add", "--id", "B1", "--title", "Only in repo B", "--acceptance", "it works")
        sc.app_do(e, "space.select", id=space)
        time.sleep(3)
        # ND19: the tab bar's board follows the switch.
        sc.shot(e, out, "nd19-1-repoa-shown")
        sc.app_do(e, "space.select", id=space_b)
        time.sleep(2)
        sc.shot(e, out, "nd19-2-repob-shown-2s-after-switch")
        sc.app_do(e, "space.select", id=space)
        time.sleep(2)
        sc.shot(e, out, "nd19-3-back-in-repoa-2s-after-switch")
        # ND22, ND23: T1 is ready; its tab's card says Review.
        made = sc.app_do(e, "tab.new", space=space, name="T1", mod="shprd-chat", props=json.dumps({"space": "T1"}), focus="true")
        sc.say(f"tab.new -> {made}")
        time.sleep(8)
        sc.shot(e, out, "nd22-1-task-tab-ready-card")
        r = sc.app_do(e, "shprd-chat.button:Review")
        sc.say(f"button:Review -> {r}")
        time.sleep(3)
        sc.shot(e, out, "nd22-2-after-Review-accept-card-open")
        # ND23: the card says "You chose: Review" for 5 s, then has its buttons back.
        sc.app_do(e, "overlay.close")
        time.sleep(1)
        sc.shot(e, out, "nd23-1-card-says-you-chose-1s")
        time.sleep(7)
        sc.shot(e, out, "nd23-2-card-has-its-buttons-back-8s")
        # ND21: the service is alive but answers nothing for ~150 s (past the 60 s hold); the panes say so.
        svc = json.load(open(f"{e['XDG_STATE_HOME']}/shprd/service.json"))
        pid = int(svc["pid"])
        sc.say(f"stopping the private service pid {pid} for ~150 s")
        os.kill(pid, signal.SIGSTOP)
        try:
            time.sleep(3)
            try:
                sc.api(e, "GET", "/api/state", folder)
                sc.say("PROBE: the stopped service ANSWERED")
            except Exception as exc:  # noqa: BLE001
                sc.say(f"PROBE: the stopped service did not answer: {str(exc)[:120]}")
            time.sleep(32)
            sc.shot(e, out, "nd21-1-service-hung-35s-reconnecting")
            time.sleep(30)
            sc.shot(e, out, "nd21-2-service-hung-80s-past-the-hold")
            time.sleep(40)
            sc.shot(e, out, "nd21-2b-service-hung-150s")
        finally:
            os.kill(pid, signal.SIGCONT)
        time.sleep(8)
        sc.shot(e, out, "nd21-3-service-back")
        if args.hold:
            open(f"{base}/env.sh", "w").write("".join(f"export {k}='{v}'\n" for k, v in e.items()))
            while not os.path.exists(f"{base}/quit"):
                time.sleep(2)
    finally:
        left = sc.teardown(env, binary_dir, False)
        sc.say(f"torn down; processes left: {left}")


if __name__ == "__main__":
    main()
