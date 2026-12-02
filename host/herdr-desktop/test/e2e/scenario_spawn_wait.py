#!/usr/bin/env python3
"""SHP-142 (ND1): Start is clicked on a task whose spawn takes ~14 s; the row must not roll back to failed while it runs.

    python3 test/e2e/scenario_spawn_wait.py --shprd target/debug/shprd --mods host/herdr-desktop --out DIR [--hold]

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
    ap.add_argument("--pre-hold", action="store_true", help="hold before the clicks, for a manual look")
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
    # A claude that takes 14 s to come up once {base}/.slow exists: the spawn behind Start outlasts the old 6 s write deadline.
    shutil.copy(f"{HERE}/fake_claude.py", f"{fakebin}/fake_claude.py")
    open(f"{fakebin}/claude", "w").write(f'#!/bin/sh\nif [ -f "{base}/.slow" ]; then sleep 14; fi\nexec python3 "{fakebin}/fake_claude.py" "$@"\n')
    os.chmod(f"{fakebin}/claude", 0o755)
    zdot = f"{base}/zdot"
    os.makedirs(zdot)
    open(f"{zdot}/.zshrc", "w").write(f'export PATH="{fakebin}:{binary_dir}:$PATH"\nexport SHPRD_HOME="{env.shprd_home}"\n')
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
            'version = 1\n\n[tasks]\ntick_secs = 3600\nmin_free_gb = 1\n\n[roles.worker]\nagent = "claude"\nmodel = "sonnet"\neffort = "low"\n\n'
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
        folder = f"{base}/proj/shp142repo"
        os.makedirs(folder, exist_ok=True)
        subprocess.run(["git", "init", "-q", "-b", "main"], cwd=folder, check=True)
        open(f"{folder}/README.md", "w").write("tabrepo\n")
        subprocess.run(["git", "add", "-A"], cwd=folder, check=True)
        subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"], cwd=folder, check=True)
        real = os.path.realpath(folder)
        slug_dirs.append(os.path.join(sc.HOME, ".claude", "projects", re.sub(r"[^A-Za-z0-9]", "-", real)))
        e = sc.start_window(env, binary_dir)
        assert e, "window did not start"
        sc.app_do(e, "layout.switch", name="shprd")
        time.sleep(3)
        made = sc.app_do(e, "space.new", folder=folder, name="shp142repo")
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

        rc.tools(f"{base}/tools")
        pids = rc.window_pid(env.window.pid)
        cli("run", "start", "--run-id", "r1", "--base", "main", "--integration", "integration/m1")
        cli("agent", "task", "add", "--id", "SHP-1", "--title", "Alpha check", "--acceptance", "it works")
        time.sleep(5)
        open(f"{base}/.slow", "w").write("")
        path = sc.shot(e, out, "1-before-click-queued-with-Start")
        ws, size = rc.words(path)
        hits = [w for w in ws if w[4].strip(".,:").lower() in ("start", "srart") and w[0] > 0.9 * size[0] and w[1] < 0.3 * size[1]]
        assert hits, f"no Start button; words={[w[4] for w in ws][:80]}"
        hits.sort(key=lambda w: (w[1], w[0]))
        w = hits[0]
        t0 = time.time()
        ok = rc.click_px(pids, (w[0] + w[2] / 2, w[1] + w[3] / 2), size, log=sc.say, mode="--hid")
        assert ok, "click refused"
        for at, name in ((1, "2-at-1s"), (3, "2b-at-3s"), (9, "3-at-9s-past-the-old-6s-deadline"), (45, "4-at-45s")):
            time.sleep(max(0, t0 + at - time.time()))
            path = sc.shot(e, out, name)
            ws, size = rc.words(path)
            open(f"{out}/{name}.txt", "w").write(" ".join(x[4] for x in ws))
            sc.say(f"{name}: shot taken")
        r = cli("task", "start", "SHP-1")
        sc.say("diag start: " + (r.stdout + r.stderr)[-1500:])
        r = subprocess.run(["git", "worktree", "list"], cwd=folder, capture_output=True, text=True)
        sc.say("worktrees: " + r.stdout)
        r = cli("task", "show", "SHP-1")
    finally:
        left = sc.teardown(env, binary_dir, False)
        sc.say(f"torn down; processes left: {left}")


if __name__ == "__main__":
    main()
