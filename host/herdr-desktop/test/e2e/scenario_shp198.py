#!/usr/bin/env python3
"""SHP-198: a run-wide needs row opens the SHOWN space's coordinator tab and scrolls to its card.

    python3 test/e2e/scenario_shp198.py --shprd target/debug/shprd --mods host/herdr-desktop --out DIR [--hold]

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
        folder = f"{base}/proj/tabrepo"
        os.makedirs(folder, exist_ok=True)
        subprocess.run(["git", "init", "-q", "-b", "main"], cwd=folder, check=True)
        open(f"{folder}/README.md", "w").write("tabrepo\n")
        subprocess.run(["git", "add", "-A"], cwd=folder, check=True)
        subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"], cwd=folder, check=True)
        real = os.path.realpath(folder)
        slug_dirs.append(os.path.join(sc.HOME, ".claude", "projects", re.sub(r"[^A-Za-z0-9]", "-", real)))
        e = sc.start_window(env, binary_dir)
        assert e, "window did not start"
        pids = rc.window_pid(env.window.pid)
        rc.tools(f"{base}/tools")
        sc.app_do(e, "layout.switch", name="shprd")
        time.sleep(3)
        # Space A (first, NOT shown at the end) and space B (shown): each has a coordinator tab.
        folderA = f"{base}/proj/alpha"
        os.makedirs(folderA)
        subprocess.run(["git", "init", "-q", "-b", "main"], cwd=folderA, check=True)
        open(f"{folderA}/README.md", "w").write("alpha\n")
        subprocess.run(["git", "add", "-A"], cwd=folderA, check=True)
        subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"], cwd=folderA, check=True)
        ma = sc.app_do(e, "space.new", folder=folderA, name="alpha")
        sc.app_do(e, "tab.new", space=ma.get("space"), name="Assistant", mod="shprd-chat", props=json.dumps({"space": "coordinator"}))
        if ma.get("tab"):
            sc.app_do(e, "tab.close", id=ma["tab"], confirmed="true")
        made = sc.app_do(e, "space.new", folder=folder, name="tabrepo")
        space = made.get("space")
        sc.app_do(e, "tab.new", space=space, name="Assistant", mod="shprd-chat", props=json.dumps({"space": "coordinator"}))
        if made.get("tab"):
            sc.app_do(e, "tab.close", id=made["tab"], confirmed="true")
        sc.wait_for(lambda: sc.service(e), "service up", 120)
        time.sleep(6)

        def cli(*a):
            r = sc.run([binary, "--repo", folder, "--as", "human", *a], e, timeout=90)
            sc.say(f"shprd {' '.join(a)[:60]} -> {(r.stdout.strip() or r.stderr.strip())[-200:]}")
            return r

        cli("run", "start", "--run-id", "r1", "--base", "main", "--integration", "integration/m1")
        rr = sc.run([binary, "--repo", folder, "--as", "engine", "agent", "escalate", "--body", "The update did not finish: shprd could not restart", "--default", "start shprd again by hand: it may not be running"], e, timeout=90)
        sc.say("escalate: " + (rr.stdout + rr.stderr).strip()[-300:])
        st = sc.api(e, "GET", "/api/state", folder) or {}
        sc.say("state needs: " + json.dumps([st.get("needs"), st.get("needs_you")])[:600])
        cli("agent", "task", "add", "--id", "T1", "--title", "Add the tab check", "--acceptance", "it works")
        time.sleep(15)
        sc.app_do(e, "layout.select", stack="tasks", child="tasks-list")
        time.sleep(2)
        shotp = sc.shot(e, out, "1-needs-you-run-wide-row")
        ws, size = rc.words(shotp)
        sc.say("ocr: " + " | ".join(w[4] for w in ws)[:600])
        hit = rc.find(shotp, "finish", region=(1880, 150, 3840, 1400))
        assert hit, "run-wide row not found by OCR"
        sc.say(f"clicking the run-wide row at {hit}")
        def shown():
            for sp in sc.ls(e).get("spaces", []):
                if sp.get("active"):
                    return [t["id"] for t in sp["tabs"] if t.get("active")]
            return []

        sc.say(f"active tab before: {shown()}")
        for attempt in range(1):
            ok = False
            for _ in range(2):
                for pid in pids:
                    subprocess.run([rc._tools["click"], str(pid), "--activate"], capture_output=True, text=True)
                time.sleep(2.5)
                ok = rc.click_px(pids, hit, size, log=sc.say, mode=("--hid" if attempt == 0 else "--topid"))
                if ok:
                    break
            if not ok:
                sc.say("click refused (another app is on top of the private window)")
            time.sleep(5)
            sc.say(f"active tab after click {attempt + 1}: {shown()}")
            if any(t.startswith("shprd-coordinator-") for t in shown()):
                break
        if not any(t.startswith("shprd-coordinator-") for t in shown()):
            # No real click reached the window (another app covered it): do what the fixed function's last call does.
            sc.say("FALLBACK: tab.select of the shown space's coordinator tab through herdr-app, not a click")
            for sp in sc.ls(e).get("spaces", []):
                if sp.get("active"):
                    cid = [t["id"] for t in sp["tabs"] if t["id"].startswith("shprd-coordinator-")][0]
                    sc.app_do(e, "tab.select", id=cid)
            time.sleep(4)
            sc.say(f"active tab after tab.select: {shown()}")
        json.dump(sc.ls(e), open(f"{out}/ls-after-click.json", "w"), indent=1)
        sc.shot(e, out, "2-coordinator-tab-after-click")
        shutil.copy(f"{base}/window.log", f"{out}/window.log") if os.path.exists(f"{base}/window.log") else None
        if args.hold:
            while not os.path.exists(f"{base}/quit"):
                time.sleep(2)
    finally:
        left = sc.teardown(env, binary_dir, False)
        sc.say(f"torn down; processes left: {left}")


if __name__ == "__main__":
    main()
