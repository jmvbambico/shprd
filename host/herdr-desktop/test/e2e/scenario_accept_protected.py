#!/usr/bin/env python3
"""SHP-50: a ready task on a protected path is For you with a working Accept, by REAL clicks.

    python3 test/e2e/scenario_accept_protected.py --shprd target/debug/shprd --mods host/herdr-desktop --out DIR

ONE private Herdr window (scenario.py's isolation: private HC/XDG/SHPRD dirs, a copy of the app home, torn
down by recorded pid). The fixture is `fixture.py`'s recipe with one task, T1, whose branch changes AGENTS.md
(a protected path T1 did not declare) under `merge = "auto"`: the engine must wait for the person. The Tasks
pane is shot (T1 under For you with its Accept pill), the row Accept is clicked, the card's Accept is clicked, and the
pane is shot again once T1 is merging or done. No agent starts and no model is called.
"""
import argparse
import json
import os
import shutil
import sys
import tempfile
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import scenario as sc  # noqa: E402
import realclick as rc  # noqa: E402
from fixture import git  # noqa: E402
from scenario83 import dialog_accept, row_action  # noqa: E402
import subprocess  # noqa: E402


def seed(binary, folder, home, env):
    """A repository with a run and T1: reviewed, ready, its branch changing AGENTS.md."""
    assert home != os.path.expanduser("~"), "refusing the person's home"
    os.makedirs(folder, exist_ok=True)

    def shprd(*args, actor=None):
        cmd = [binary, "--repo", folder, "--home", home, "--no-dagr"] + (["--as", actor] if actor else [])
        r = subprocess.run([*cmd, *args], env=env, capture_output=True, text=True, cwd=folder)
        if r.returncode != 0:
            raise RuntimeError(f"shprd {args}: {r.stderr.strip() or r.stdout.strip()}")

    git(folder, "init", "-q", "-b", "main")
    for k, v in (("user.name", "e2e"), ("user.email", "e2e@example.invalid"), ("commit.gpgsign", "false"), ("core.hooksPath", "/dev/null")):
        git(folder, "config", k, v)
    for name in ("a.txt", "AGENTS.md"):
        open(f"{folder}/{name}", "w").write("one\n")
    git(folder, "add", "-A")
    git(folder, "commit", "-q", "-m", "seed")
    os.makedirs(f"{folder}/.shprd", exist_ok=True)
    open(f"{folder}/.shprd/config.toml", "w").write('[gates]\nworker = ["true"]\nintegration = ["true"]\n')
    os.makedirs(f"{home}/.config/shprd", exist_ok=True)
    open(f"{home}/.config/shprd/settings.toml", "w").write('version = 1\n\n[tasks]\nmerge = "auto"\n')
    shprd("run", "start", "--run-id", "r1", "--base", "main", "--integration", "shprd/r1/int")
    git(folder, "checkout", "-q", "-b", "feature/t1", "main")
    open(f"{folder}/AGENTS.md", "w").write("changed by the task\n")
    git(folder, "add", "--", "AGENTS.md")
    git(folder, "commit", "-q", "-m", "t1: AGENTS.md")
    git(folder, "checkout", "-q", "main")
    git(folder, "worktree", "add", "-q", f"{folder}-wt/T1", "feature/t1")
    shprd("agent", "task", "add", "--id", "T1", "--title", "Change the agents file", "--scope", "x.txt", "--acceptance", "it works")
    shprd("agent", "spawn", "--record-only", "--task", "T1", "--attempt", "1", "--agent", "w1", "--worktree", f"{folder}-wt/T1", "--branch", "feature/t1")
    shprd("agent", "report", "--check", "tests|true|0", "--task", "T1", "--attempt", "1", "--status", "completed", "--summary", "done", "--changed", "AGENTS.md", "--commit", git(folder, "rev-parse", "feature/t1"))
    path = f"{folder}/.shprd/events.jsonl"
    text = open(path).read()
    seq = len(text.splitlines()) + 1
    line = '{"seq":%d,"at_ms":%d,"actor":{"type":"human"},"kind":"review_requested","task":"T1","attempt":1,"reviewer":"c1","degraded":false}' % (seq, 1_700_000_000_000 + seq)
    open(path, "w").write(text + line + "\n")
    shprd("agent", "gate", "pass", "--task", "T1", "--attempt", "1", "--gate", "lint")
    packet = f"{home}/.shprd/reviews/r1/T1-a1"
    os.makedirs(packet, exist_ok=True)
    open(f"{packet}/findings.json", "w").write("[]")
    shprd("agent", "review-verdict", "--task", "T1", "--attempt", "1", actor="engine")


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
    assert base.startswith("/private/tmp/shpe2e-")
    sc.CURRENT_BASE = base
    env = sc.Env(base)
    for d in [env.app, env.shprd_home, *env.dirs.values()]:
        os.makedirs(d, exist_ok=True)
    rc.tools(f"{base}/tools")
    shutil.rmtree(env.app)
    shutil.copytree(sc.REAL_APP, env.app, ignore=shutil.ignore_patterns("herdr-app.sock", "*.sock"), symlinks=True)
    if os.path.isdir(sc.REAL_CORE):
        shutil.copytree(sc.REAL_CORE, f"{env.dirs['cfg']}/herdr-core", symlinks=True, ignore=shutil.ignore_patterns("*.sock"))
    cfg = f"{env.shprd_home}/.config/shprd"
    os.makedirs(cfg, exist_ok=True)
    open(f"{cfg}/settings.toml", "w").write(
        'version = 1\n\n[roles.worker]\nagent = "claude"\nmodel = "sonnet"\neffort = "low"\n\n'
        '[roles.reviewer]\nagent = "codex"\nmodel = "gpt-6-luna"\nperm = "auto"\n'
    )
    shared_path = f"{env.app}/shared.json"
    shared = json.load(open(shared_path))
    shared["layout"] = "shprd"
    shared["spaces.picked"] = "herdr:sp0000dead0000000000000000000000000"
    json.dump(shared, open(shared_path, "w"))
    e = env.env(binary_dir)
    r = sc.run([binary, "install", "herdr-desktop", "--from", mods, "--app-home", env.app], e, timeout=60)
    sc.say("install: " + (r.stdout.strip() or r.stderr.strip())[-200:])
    folder = f"{base}/proj/shop"
    seed(binary, folder, env.shprd_home, e)
    started = time.time()
    e = sc.start_window(env, binary_dir)
    if not e:
        sc.say("window did not start")
        sc.teardown(env, binary_dir, args.keep)
        return 1
    ok = False
    try:
        pids = rc.window_pid(env.window.pid)
        sc.app_do(e, "layout.switch", name="shprd")
        time.sleep(3)
        sc.app_do(e, "space.new", folder=folder, name="shop")
        sc.wait_for(lambda: sc.service(e), "service up", 90)
        sc.wait_for(lambda: (lambda st: st if st.get("tasks") else None)(sc.api(e, "GET", "/api/state", folder)), "T1 on the board", 90, 2.0)
        sc.run(["herdr-app", "do", "layout.select", "--stack", "tasks", "--child", "tasks-list"], e, timeout=20)
        time.sleep(6)
        t1 = {t["id"]: t for t in sc.api(e, "GET", "/api/state", folder)["tasks"]}["T1"]
        sc.say(f"T1 before: derived={t1['derived']} awaits_accept={t1.get('awaits_accept')}")

        def click(px, size, what):
            sent = rc.click_px(pids, px, size, log=sc.say, mode="--hid")
            sc.say(f"real click on {what}: {'sent' if sent else 'REFUSED'}")
            return sent

        p = sc.shot(e, out, "1-for-you-with-accept")
        px, size = row_action(p, "T1", "Accept")
        if not px:  # OCR misreads the pill: it is the word just left of the row's "Reopen" pill
            ws, size = rc.words(p)
            reopen = [w for w in ws if w[4] == "Reopen" and w[0] > 0.59 * size[0]]
            assert len(reopen) == 1, "no Reopen pill to find the Accept pill by"
            r = reopen[0]
            left = [w for w in ws if abs(w[1] - r[1]) < 20 and w[0] < r[0] and r[0] - w[0] < 300]
            assert left, "no Accept pill left of Reopen"
            w = max(left, key=lambda q: q[0])
            px = (w[0] + w[2] / 2, w[1] + w[3] / 2)
        apx = None
        for attempt in range(3):  # the first click may only focus the window
            click(px, size, f"T1 row Accept (try {attempt + 1})")
            time.sleep(3)
            p = sc.shot(e, out, "2-accept-card")
            apx, size = dialog_accept(p)
            if apx:
                break
        assert apx, "no Accept button on the card"
        click(apx, size, "T1 Accept")

        def moved():
            x = {t["id"]: t for t in sc.api(e, "GET", "/api/state", folder)["tasks"]}["T1"]
            return x if x["derived"]["status"] in ("merging", "done") or x["status"] == "integrated" else None

        after = sc.wait_for(moved, "T1 merging or done", 90, 2.0)
        sc.shot(e, out, "3-after-accept")
        sc.say(f"T1 after: {after and after['derived']}")
        ok = bool(after)
    finally:
        left = sc.teardown(env, binary_dir, args.keep)
        sc.say(f"torn down; processes left: {left}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
