#!/usr/bin/env python3
"""SHP-215: shprd's entries in Herdr's command palette, by a private window with real clicks and keys.

    python3 test/e2e/scenario_shp215.py --shprd target/debug/shprd --mods host/herdr-desktop --out DIR

Private HOME, app home and stand-in harnesses (as scenario_accept_password); a temp repository with two ready
tasks. Shots: the palette filtered to "shprd" (three entries); Open task's picker and the task tab it opens;
Accept task's picker and the Accept dialog it opens. The window is torn down by recorded pid.
"""
import argparse
import json
import os
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import scenario as sc  # noqa: E402
import realclick as rc  # noqa: E402
from scenario_accept_password import PrivateEnv, make_home, seed  # noqa: E402


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--shprd", required=True)
    ap.add_argument("--mods", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--keep", action="store_true")
    args = ap.parse_args()
    binary = os.path.abspath(args.shprd)
    binary_dir = os.path.dirname(binary)
    mods = os.path.abspath(args.mods)
    out = os.path.abspath(args.out)
    os.makedirs(out, exist_ok=True)
    base = tempfile.mkdtemp(prefix="shpe2e-", dir="/private/tmp")
    sc.CURRENT_BASE = base
    env = PrivateEnv(base)
    for d in [env.app, env.shprd_home, *env.dirs.values()]:
        os.makedirs(d, exist_ok=True)
    make_home(env)
    rc.tools(f"{base}/tools")
    e0 = env.env(binary_dir)
    r = subprocess.run([f"{mods}/bin/gate-env", "--export"], env={**e0, "HERDR_APP_HOME": env.app}, capture_output=True, text=True)
    sc.say("gate-env: " + (r.stdout.strip() or r.stderr.strip())[-120:])
    shared_path = f"{env.app}/shared.json"
    shared = json.load(open(shared_path)) if os.path.exists(shared_path) else {}
    shared["layout"] = "shprd"
    json.dump(shared, open(shared_path, "w"))
    e = env.env(binary_dir)
    r = sc.run([binary, "install", "herdr-desktop", "--from", mods, "--app-home", env.app], e, timeout=60)
    sc.say("install: " + (r.stdout.strip() or r.stderr.strip())[-200:])
    folder = f"{base}/proj/shop"
    seed(binary, folder, env.shprd_home, e)
    e = sc.start_window(env, binary_dir)
    if not e:
        sc.teardown(env, binary_dir, args.keep)
        return 1
    ok = False
    try:
        pids = rc.window_pid(env.window.pid)
        sc.app_do(e, "layout.switch", name="shprd")
        time.sleep(3)
        sc.app_do(e, "space.new", folder=folder, name="shop")
        sc.wait_for(lambda: sc.service(e), "service up", 90)
        sc.wait_for(lambda: (lambda st: st if len(st.get("tasks", [])) >= 2 else None)(sc.api(e, "GET", "/api/state", folder)), "tasks", 90, 2.0)
        sc.run(["herdr-app", "do", "layout.select", "--stack", "tasks", "--child", "tasks-list"], e, timeout=20)
        time.sleep(5)

        def click(px, size, what):
            sent = rc.click_px(pids, px, size, log=sc.say, mode="--hid")
            sc.say(f"click on {what}: {'sent' if sent else 'REFUSED'}")
            return sent

        def palette(tag):
            sc.app_do(e, "app.palette")
            time.sleep(2)
            rc.type_text(pids, "shprd:")
            time.sleep(2)
            return sc.shot(e, out, tag)

        def pick_entry(query, task, tag):
            # Keys, not clicks: the private window may sit under another app's window.
            sc.app_do(e, "app.palette")
            time.sleep(2)
            rc.type_text(pids, " " + query)  # the first key of a typed run is dropped by the field
            time.sleep(2)
            sc.shot(e, out, f"{tag}-palette-filtered")
            rc.type_text(pids, "\n")
            time.sleep(4)
            sc.shot(e, out, f"{tag}-picker")
            rc.type_text(pids, " " + task)
            time.sleep(2)
            sc.shot(e, out, f"{tag}-picker-filtered")
            rc.type_text(pids, "\n")
            time.sleep(6)

        # 1. Palette: the three entries.
        p = palette("1-palette-three-entries")
        ws, _ = rc.words(p)
        sc.say("palette words: " + " ".join(w[4] for w in ws)[:400])
        sc.app_do(e, "app.palette")  # closes it
        time.sleep(1)
        # 2. Open task…
        pick_entry("Open task", "T1", "2")
        sc.shot(e, out, "3-task-tab-opened")
        tabs = json.dumps(sc.ls(e))
        sc.say(f"T1 tab present: {'T1' in tabs}")
        assert "T1" in tabs
        # 3. Accept task…
        pick_entry("Accept task", "T2", "4")
        sc.shot(e, out, "5-accept-dialog")
        sc.app_do(e, "overlay.close")
        ok = True
    finally:
        left = sc.teardown(env, binary_dir, args.keep)
        sc.say(f"torn down; processes left: {left}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
