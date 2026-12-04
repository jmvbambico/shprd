#!/usr/bin/env python3
"""SHP-224: shprd Settings has a Look page; a real click on Pane gaps 8 changes the window and Herdr's own Settings > Look.

    python3 test/e2e/scenario_shp224.py --shprd target/debug/shprd --mods host/herdr-desktop --out DIR [--hold]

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
import realclick as rc  # noqa: E402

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
        shared_path = f"{env.app}/shared.json"
        shared = json.load(open(shared_path))
        shared["layout"] = "shprd"
        shared["spaces.picked"] = "herdr:sp0000dead0000000000000000000000000"
        json.dump(shared, open(shared_path, "w"))
        e = env.env(binary_dir)
        r = sc.run([binary, "install", "herdr-desktop", "--from", mods, "--app-home", env.app], e, timeout=60)
        sc.say("install: " + (r.stdout.strip() or r.stderr.strip())[-200:])
        folder = f"{base}/proj/tabrepo"
        os.makedirs(folder, exist_ok=True)
        subprocess.run(["git", "init", "-q", "-b", "main"], cwd=folder, check=True)
        e = sc.start_window(env, binary_dir)
        assert e, "window did not start"
        sc.app_do(e, "layout.switch", name="shprd")
        time.sleep(3)
        sc.app_do(e, "space.new", folder=folder, name="tabrepo")
        time.sleep(5)
        settings_path = f"{env.app}/settings.json"
        st = json.load(open(settings_path))
        st.setdefault("layouts", {})["shprd"] = {"pane_gaps": "off"}
        json.dump(st, open(settings_path, "w"))
        time.sleep(3)
        sc.app_do(e, "mod.open", name="shprd-settings")
        time.sleep(4)
        rc.tools(f"{base}/tools")
        pids = rc.window_pid(env.window.pid)
        p0 = sc.shot(e, out, "0-settings-open")
        ws0, size0 = rc.words(p0)
        nav = [w for w in ws0 if w[4].strip() == "Look" and w[0] < size0[0] * 0.4]
        assert nav, "Look nav row not found"
        assert rc.click_px(pids, (nav[0][0] + nav[0][2] / 2, nav[0][1] + nav[0][3] / 2), size0, log=sc.say, mode="--hid")
        time.sleep(3)
        sc.shot(e, out, "1-shprd-settings-look")
        path = sc.shot(e, out, "1b-for-click")
        ws, size = rc.words(path)
        # OCR cannot read a lone "8"; the segment sits in the Pane gaps row, at this place in the shot.
        w = (1766 / 2576 * size[0] - 5, 236 / 1449 * size[1] - 5, 10, 10)
        ok = rc.click_px(pids, (w[0] + w[2] / 2, w[1] + w[3] / 2), size, log=sc.say, mode="--hid")
        assert ok, "real click refused"
        time.sleep(5)
        sc.shot(e, out, "2-after-gaps-8-shprd-settings")
        sc.say("settings.json layouts: " + json.dumps(json.load(open(settings_path)).get("layouts")))
        sc.app_do(e, "overlay.close")
        time.sleep(2)
        sc.app_do(e, "app.settings", section="look")
        time.sleep(4)
        sc.shot(e, out, "3-herdr-settings-look")
        if args.hold:
            open(f"{base}/env.sh", "w").write("".join(f"export {k}='{v}'\n" for k, v in e.items()))
            sc.say(f"HOLD base={base}")
            while not os.path.exists(f"{base}/quit"):
                time.sleep(2)
    finally:
        left = sc.teardown(env, binary_dir, False)
        sc.say(f"torn down; processes left: {left}")
        shutil.rmtree(base, ignore_errors=True)


if __name__ == "__main__":
    main()
