#!/usr/bin/env python3
"""SHP-81: the desktop survives a slow read and a restart (audit P11: D1, D2, D3, D15, D23).

    python3 test/e2e/scenario_survive.py --shprd target/debug/shprd --mods host/herdr-desktop --out DIR [--hold]

ONE private Herdr window with two repository spaces (live.py's isolation: private HC/XDG/SHPRD dirs, a
copy of the app home, torn down by recorded pid). The agents are `fake_claude.py` (no model, no network).
Steps: a task tab opens in space A and stays open while space B is shown (D1); the private service is
hung for 12 s and Start is pressed on a cached row, which waits for the service and then runs (D2, D3);
the service is restarted and the panes keep their rows and the status bar says reconnecting (D23).
Eight shots are taken. `--hold` waits for DIR/quit before it tears down, for a manual look.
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
            time.sleep(8)
            # D2/D3: a press while every read is missing. The cached row is still there to press; the
            # press must wait for the service (not vanish) and run when it answers.
            sc.say("pressing Start on T2 while the service is hung")
            sc.app_do(e, "shprd-tasks.press:task.start:T2")
            time.sleep(1)
            sc.shot(e, out, "4-service-hung-panes-keep-rows-press-T2-Start")
            time.sleep(5)
        finally:
            os.kill(pid, 18)
        time.sleep(8)
        sc.shot(e, out, "5-service-back-T2-started-by-the-press")
        try:
            state = sc.api(e, "GET", "/api/state", folder)
            t2 = [t for t in (state.get("tasks") or []) if t.get("id") == "T2"]
            sc.say("T2 after the press: " + json.dumps(t2)[:400])
            open(f"{out}/T2-after-press.json", "w").write(json.dumps(t2, indent=1))
        except Exception as exc:  # noqa: BLE001
            sc.say(f"state read failed: {exc}")
        # D23: a real restart: stop the private service for good, shoot during, bring it back, shoot after.
        svc = json.load(open(f"{e['XDG_STATE_HOME']}/shprd/service.json"))
        pid = int(svc["pid"])
        sc.say(f"restarting the private service pid {pid}")
        os.kill(pid, 15)
        time.sleep(4)
        sc.shot(e, out, "6-restart-during-panes-keep-rows")
        proc = subprocess.Popen([binary, "serve"], env=e, stdout=open(f"{base}/serve.log", "w"), stderr=subprocess.STDOUT)
        sc.say(f"started shprd serve pid {proc.pid}")
        sc.wait_for(lambda: (sc.service(e) and json.load(open(f"{e['XDG_STATE_HOME']}/shprd/service.json")).get("pid") != pid), "service back", 60)
        time.sleep(8)
        sc.shot(e, out, "7-restart-after-panes-and-bar")
        # D1 again after the restart: switch space; the other space's task tab must remain.
        sc.app_do(e, "space.select", id=space_b)
        time.sleep(8)
        sc.app_do(e, "space.select", id=space)
        time.sleep(4)
        sc.say("T1 tab after restart + switch: " + str("T1" in json.dumps(sc.ls(e))))
        sc.shot(e, out, "8-after-restart-and-switch-T1-tab-still-there")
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
