#!/usr/bin/env python3
"""SHP-28: four REAL clicks (Tasks row, Graph node, sidebar task, Agents row) each land on that task's own chat tab.

    python3 test/e2e/scenario_clicks.py --shprd target/debug/shprd --mods host/herdr-desktop --out DIR [--hold]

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
        sc.app_do(e, "layout.switch", name="shprd")
        time.sleep(3)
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
        cli("agent", "task", "add", "--id", "SHP-1", "--title", "Alpha check", "--acceptance", "it works")
        cli("agent", "task", "add", "--id", "SHP-2", "--title", "Bravo check", "--acceptance", "it works")
        cli("agent", "spawn", "--task", "SHP-1", "--agent", "claude/sonnet")
        time.sleep(10)
        cli("agent", "spawn", "--task", "SHP-2", "--agent", "claude/sonnet")
        time.sleep(12)
        sc.shot(e, out, "0-ready")
        json.dump(sc.ls(e), open(f"{out}/ls-ready.json", "w"), indent=1)
        if args.pre_hold:
            open(f"{base}/env.sh", "w").write("".join(f"export {k}='{v}'\n" for k, v in e.items()))
            sc.say(f"HOLD base={base} folder={folder}")
            while not os.path.exists(f"{base}/quit"):
                time.sleep(2)
        rc.tools(f"{base}/tools")
        pids = rc.window_pid(env.window.pid)
        results = []

        def tabs():
            return [t for sp in sc.ls(e).get("spaces", []) if "tabrepo" in str(sp.get("name")) for t in sp.get("tabs", [])]

        def shoot_text(name):
            path = sc.shot(e, out, name)
            ws, size = rc.words(path)
            return path, ws, size

        def real_click(path, ws, size, word, region, what):
            """Clicks the OCR'd word `word` inside region (fractions of the shot) with a real mouse click."""
            W, H = size
            hits = [w for w in ws if w[4].strip(".,:").lower() == word.lower()
                    and region[0] * W <= w[0] <= region[2] * W and region[1] * H <= w[1] <= region[3] * H]
            hits.sort(key=lambda w: (w[1], w[0]))
            assert hits, f"{what}: '{word}' not found in region {region}; words={[w[4] for w in ws][:60]}"
            w = hits[0]
            ok = rc.click_px(pids, (w[0] + w[2] / 2, w[1] + w[3] / 2), size, log=sc.say, mode="--hid")
            assert ok, f"{what}: real click refused"

        def settle(task_id, shot_name, what, expect_tabs):
            """After the click: the active tab is that task's, its chat shows 'Message the agent'."""
            ok, why = False, ""
            for _ in range(10):
                time.sleep(2)
                tl = tabs()
                act = [t for t in tl if t.get("active")]
                path, ws, size = shoot_text(shot_name)
                texts = " ".join(w[4] for w in ws)
                names = [t.get("name") for t in tl]
                ok = bool(act) and task_id in str(act[0].get("name")) and "Message the agent" in texts.replace("  ", " ") \
                    and "Message the coordinator" not in texts and len(tl) == expect_tabs
                why = f"active={act[0].get('name') if act else None} tabs={names} agent-composer={'Message the agent' in texts}"
                if ok:
                    break
            sc.say(f"{what}: {'OK' if ok else 'FAIL'} {why}")
            results.append((what, ok, why))

        def back_to_orchestrator():
            tl = tabs()
            orch = [t for t in tl if t.get("name") == "Orchestrator"]
            assert orch, "no Orchestrator tab"
            sc.app_do(e, "tab.select", id=orch[0]["id"])
            time.sleep(2)

        # 1. Tasks row (SHP-1)
        path, ws, size = shoot_text("pre1")
        real_click(path, ws, size, "Alpha", (0.73, 0.1, 1.0, 0.4), "Tasks row")
        settle("SHP-1", "e1-tasks-row", "1 Tasks row -> SHP-1", 2)
        # 2. Graph node (SHP-2)
        back_to_orchestrator()
        path, ws, size = shoot_text("pre2")
        # the Graph switch of the side panel (display 1553,74 of 2000x1255; OCR reads the word unreliably)
        rc.click_px(pids, (1553 / 2000 * size[0], 74 / 1255 * size[1]), size, log=sc.say, mode="--hid")
        time.sleep(3)
        path, ws, size = shoot_text("pre2b")
        real_click(path, ws, size, "Bravo", (0.73, 0.1, 1.0, 0.9), "Graph node")
        settle("SHP-2", "e2-graph-node", "2 Graph node -> SHP-2", 3)
        # 3. Sidebar task under the space (SHP-1; its tab exists: it is reused, not duplicated)
        back_to_orchestrator()
        path, ws, size = shoot_text("pre3")
        # the caret at the right edge of the space row (display 378,106 of 2000x1255) expands the space's tasks
        rc.click_px(pids, (378 / 2000 * size[0], 106 / 1255 * size[1]), size, log=sc.say, mode="--hid")
        time.sleep(2)
        path, ws, size = shoot_text("pre3b")
        real_click(path, ws, size, "SHP-1", (0.0, 0.05, 0.2, 0.55), "sidebar task")
        settle("SHP-1", "e3-sidebar-task", "3 sidebar task -> SHP-1 (reused)", 3)
        # 4. Agents list row (SHP-2; reused)
        back_to_orchestrator()
        path, ws, size = shoot_text("pre4")
        real_click(path, ws, size, "SHP-2", (0.0, 0.55, 0.2, 0.9), "Agents row")
        settle("SHP-2", "e4-agents-list", "4 Agents row -> SHP-2 (reused)", 3)
        json.dump(results, open(f"{out}/clicks.json", "w"), indent=1)
        if not all(r[1] for r in results):
            sys.exit(1)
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
