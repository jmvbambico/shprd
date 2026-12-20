#!/usr/bin/env python3
"""SHP-47: how long a space switch takes to settle, first visit and revisit, in a private Herdr window.

    python3 test/e2e/measure_switch.py --shprd target/debug/shprd --mods host/herdr-desktop --out DIR \
        [--runs 5] [--label NAME]

Run it once per code under test (`--mods` is the host/herdr-desktop folder to install, e.g. a checkout of
main and then this branch) with the same `--shprd` build: the service is a real `shprd serve` started by the
window's own footer, so registering a repository costs what it really costs.

Method: `--runs` folders are made repositories (with a board: tasks from fixture.py) and added as spaces
with shprd's chat tab, none of them shown (`focus` false), so the first time the window shows one is its
first visit. For each space the script times `space.select` until the screen stops changing (the window's
own screenshot is the same for `--stable` reads in a row, read every ~80 ms), which is when the person sees a
finished screen. The first select of a space is its first visit; a second round of selects over the same
spaces are revisits. Prints one JSON line per measurement and a summary (median and worst); a window that
never settles is reported as the time out, never dropped.

Isolation is scenario.py's: a private window, private HC/XDG/SHPRD dirs and HOME, torn down by pid.
"""
import argparse
import hashlib
import json
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import scenario as sc  # noqa: E402
import fixture  # noqa: E402


def frame_hash(e, path):
    sc.run(["herdr-app", "shot", path], e, timeout=30)
    try:
        with open(path, "rb") as f:
            return hashlib.sha1(f.read()).hexdigest()
    except OSError:
        return None


def settle(e, scratch, started, stable, limit):
    """Seconds from `started` until `stable` screenshots in a row are identical (the first of them marks the time)."""
    last, run_start, same = None, None, 0
    while time.time() - started < limit:
        h = frame_hash(e, scratch)
        now = time.time()
        if h is not None and h == last:
            same += 1
            if same >= stable:
                return run_start - started
        else:
            last, run_start, same = h, now, 1
        time.sleep(0.08)
    return limit


def cpu_seconds(base):
    """CPU time (user+system, seconds) of every process of the private window: its process group, or any command naming `base`."""
    try:
        pgid = int(open(f"{base}/window.pid").read().strip())
    except (OSError, ValueError):
        pgid = -1
    out = subprocess.run(["ps", "-axo", "pid=,pgid=,time=,command="], capture_output=True, text=True).stdout
    total = 0.0
    for line in out.splitlines():
        parts = line.split(None, 3)
        if len(parts) < 4 or not (int(parts[1]) == pgid or base in parts[3]):
            continue
        clock = parts[2].split(":")
        secs = 0.0
        for piece in clock:
            secs = secs * 60 + float(piece)
        total += secs
    return total


def window_pids(base):
    try:
        pgid = int(open(f"{base}/window.pid").read().strip())
    except (OSError, ValueError):
        pgid = -1
    out = subprocess.run(["ps", "-axo", "pid=,pgid=,command="], capture_output=True, text=True).stdout
    return {int(l.split(None, 2)[0]) for l in out.splitlines() if len(l.split(None, 2)) == 3 and (int(l.split(None, 2)[1]) == pgid or base in l.split(None, 2)[2])}


def idle_wakeups(base, secs):
    """Idle wakeups per second of the window's processes over `secs` (top's second sample, taken `secs` after the first)."""
    pids = window_pids(base)
    out = subprocess.run(["top", "-l", "2", "-s", str(int(secs)), "-n", "500", "-stats", "pid,idlew"], capture_output=True, text=True, timeout=secs + 60).stdout
    counts = []  # idlew is a running total per process: the rate is the second sample minus the first
    for sample in out.split("PID")[1:]:
        counts.append({int(p[0]): int(p[1]) for p in (l.split() for l in sample.splitlines()) if len(p) == 2 and p[0].isdigit() and p[1].isdigit()})
    total = sum(counts[-1].get(pid, 0) - counts[0].get(pid, 0) for pid in pids) if len(counts) >= 2 else 0
    return round(total / secs, 1)


def summary(values):
    if not values:
        return {"n": 0}
    return {"n": len(values), "median_ms": round(statistics.median(values) * 1000), "worst_ms": round(max(values) * 1000),
            "all_ms": [round(v * 1000) for v in values]}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--shprd", required=True)
    ap.add_argument("--mods", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--stable", type=int, default=3, help="identical screenshots in a row that mean the screen has settled")
    ap.add_argument("--limit", type=float, default=15.0)
    ap.add_argument("--label", default="run")
    ap.add_argument("--idle", type=float, default=0.0, help="seconds of quiet to measure the window's CPU time over, once the spaces are made (SHP-49)")
    args = ap.parse_args()
    binary = os.path.abspath(args.shprd)
    binary_dir = os.path.dirname(binary)
    mods = os.path.abspath(args.mods)
    out = os.path.abspath(args.out)
    os.makedirs(out, exist_ok=True)
    base = tempfile.mkdtemp(prefix="shpe2e-", dir="/private/tmp")
    assert base.startswith("/private/tmp/shpe2e-")
    sc.CURRENT_BASE = base
    env = sc.Env(base, link_claude=False)
    for d in [env.app, env.shprd_home, *env.dirs.values()]:
        os.makedirs(d, exist_ok=True)
    scratch = f"{base}/frame.png"
    result = {"label": args.label, "mods": mods, "first": [], "revisit": []}
    try:
        shutil.rmtree(env.app)
        shutil.copytree(sc.REAL_APP, env.app, ignore=shutil.ignore_patterns("herdr-app.sock", "*.sock"), symlinks=True)
        if os.path.isdir(sc.REAL_CORE):
            shutil.copytree(sc.REAL_CORE, f"{env.dirs['cfg']}/herdr-core", symlinks=True, ignore=shutil.ignore_patterns("*.sock"))
        cfg = f"{env.shprd_home}/.config/shprd"
        os.makedirs(cfg, exist_ok=True)
        open(f"{cfg}/settings.toml", "w").write(
            'version = 1\n\n[roles.worker]\nagent = "claude"\nmodel = "sonnet"\neffort = "low"\n\n'
            '[roles.coordinator]\nagent = "claude"\nmodel = "sonnet"\nperm = "bypassPermissions"\n'
        )
        shared_path = f"{env.app}/shared.json"
        shared = json.load(open(shared_path))
        shared["layout"] = "shprd"
        shared["spaces.picked"] = "herdr:sp0000dead0000000000000000000000000"
        json.dump(shared, open(shared_path, "w"))
        e = env.env(binary_dir)
        r = sc.run([binary, "install", "herdr-desktop", "--from", mods, "--app-home", env.app], e, timeout=60)
        sc.say("install: " + (r.stdout.strip() or r.stderr.strip())[-200:])
        e = sc.start_window(env, binary_dir)
        assert e, "the private window did not start"
        sc.app_do(e, "layout.switch", name="shprd")
        time.sleep(3)

        # A first space, shown, brings the service up (the window's footer starts `shprd serve`); it is not measured.
        warm = f"{base}/proj/warm"
        os.makedirs(warm)
        subprocess.run(["git", "init", "-q"], cwd=warm, check=True)
        made = sc.app_do(e, "space.new", folder=warm, name="warm")
        sc.app_do(e, "tab.new", space=made["space"], name="Assistant", mod="shprd-chat", props=json.dumps({"space": "coordinator"}))
        if made.get("tab"):
            sc.app_do(e, "tab.close", id=made["tab"], confirmed="true")
        assert sc.wait_for(lambda: sc.service(e), "service up", 90), "the service never came up"
        time.sleep(6)

        spaces = []
        for i in range(args.runs):
            folder = f"{base}/proj/m{i}"
            fixture.seed(binary, folder, env.shprd_home, e)
            made = sc.app_do(e, "space.new", folder=folder, name=f"m{i}", focus="false")
            sc.app_do(e, "tab.new", space=made["space"], name="Assistant", mod="shprd-chat", props=json.dumps({"space": "coordinator"}), focus="false")
            if made.get("tab"):
                sc.app_do(e, "tab.close", id=made["tab"], confirmed="true")
            spaces.append(made["space"])
        time.sleep(3)

        if args.idle:
            sc.app_do(e, "space.select", id=warm_id(e, "warm"))
            settle(e, scratch, time.time(), args.stable, args.limit)
            before = cpu_seconds(base)
            result["idle_wakeups_per_s"] = idle_wakeups(base, args.idle)
            result["idle_cpu_s"] = round(cpu_seconds(base) - before, 2)
            result["idle_window_s"] = args.idle
            print(json.dumps({"label": args.label, "idle_cpu_s": result["idle_cpu_s"], "idle_wakeups_per_s": result["idle_wakeups_per_s"], "over_s": args.idle}), flush=True)

        for label, key in (("first", "first"), ("revisit", "revisit")):
            for i, space in enumerate(spaces):
                # Back to the warm space and let it settle, so each switch starts from a quiet screen.
                sc.app_do(e, "space.select", id=warm_id(e, "warm"))
                settle(e, scratch, time.time(), args.stable, args.limit)
                t0 = time.time()
                sc.app_do(e, "space.select", id=space)
                secs = settle(e, scratch, t0, args.stable, args.limit)
                result[key].append(secs)
                print(json.dumps({"label": args.label, "visit": label, "space": f"m{i}", "ms": round(secs * 1000)}), flush=True)
                if label == "first" and i == 0:
                    sc.shot(e, out, f"{args.label}-first-visit")
        result["first_summary"] = summary(result["first"])
        result["revisit_summary"] = summary(result["revisit"])
        print(json.dumps({k: result[k] for k in ("label", "first_summary", "revisit_summary")}), flush=True)
        with open(f"{out}/{args.label}.json", "w") as f:
            json.dump(result, f, indent=1)
    finally:
        left = sc.teardown(env, binary_dir, False)
        sc.say(f"torn down; left: {left}")


def warm_id(e, name):
    for sp in sc.ls(e).get("spaces", []):
        if sp.get("name") == name:
            return sp.get("id")
    raise RuntimeError("the warm space is gone")


if __name__ == "__main__":
    main()
