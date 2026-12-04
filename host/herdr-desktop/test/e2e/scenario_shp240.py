#!/usr/bin/env python3
"""SHP-240: takes preview.png for host/herdr-desktop/RECIPE.md.

    python3 test/e2e/scenario_shp240.py --shprd target/debug/shprd --mods host/herdr-desktop --out DIR

ONE private Herdr window (scenario.py's isolation: private HOME, HERDR_APP_HOME, ZDOTDIR, XDG and SHPRD
dirs, every HERDR_* / HC_* stripped, torn down by recorded pid). The agents are `fake_claude.py` (no model,
no network, and no link to the person's own ~/.claude). One temp repo gets tasks in several states and a
coordinator chat with a few messages; the shprd layout is shown with its default Look.
"""
import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import scenario as sc  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))

ASK = {
    "questions": [
        {
            "header": "Rounding",
            "question": "Should temperature results be rounded, and to how many places?",
            "options": [{"label": "One place", "description": "21.5 C"}, {"label": "Two places", "description": "21.55 C"}],
            "multiSelect": False,
        }
    ]
}

TASKS = [
    ("SHP-1", "Length units: mm, cm, m, km, in, ft, mi", [], "convert() handles every length unit"),
    ("SHP-2", "Temperature: C, F and K", [], "convert() handles temperature"),
    ("SHP-3", "Command line: tcalc convert 5 km mi", [], "a bad unit prints one line and exits 1"),
    ("SHP-4", "Write docs/units.md", ["SHP-3"], "one example per unit group"),
    ("SHP-5", "Tidy the test fixtures", [], "fixtures live in tests/data"),
]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--shprd", required=True)
    ap.add_argument("--mods", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--hold", action="store_true", help="wait for OUT/quit before tearing down, with env.sh written")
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
    fakebin = f"{base}/fakebin"
    os.makedirs(fakebin)
    shutil.copy(f"{HERE}/fake_claude.py", f"{fakebin}/claude")
    os.chmod(f"{fakebin}/claude", 0o755)
    zdot = f"{base}/zdot"
    os.makedirs(zdot)
    open(f"{zdot}/.zshrc", "w").write(f'export PATH="{fakebin}:{binary_dir}:$PATH"\nPROMPT=\'%# \'\n')
    plain_env = env.env

    def with_zdot(bdir):
        e = plain_env(bdir)
        e["ZDOTDIR"] = zdot
        e["PATH"] = f"{fakebin}:{e['PATH']}"
        return e

    env.env = with_zdot
    plain_zshrc = env.write_zshrc

    def zshrc_with_stand_in(bdir):
        # Herdr's core does not pass ZDOTDIR on: its login PATH comes from the private HOME's .zshrc, so the stand-in goes there too.
        plain_zshrc(bdir)
        with open(f"{env.home}/.zshrc", "a") as f:
            f.write(f'export PATH="{fakebin}:$PATH"\n')

    env.write_zshrc = zshrc_with_stand_in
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
        open(f"{cfg}/config.toml", "w").write('[roster]\nworkers = ["claude/sonnet"]\n')
        # The service Herdr's core starts does not get SHPRD_HOME: it reads the private HOME's own config.
        home_cfg = f"{env.home}/.config/shprd"
        os.makedirs(home_cfg, exist_ok=True)
        for name in ("settings.toml", "config.toml"):
            shutil.copy(f"{cfg}/{name}", f"{home_cfg}/{name}")
        shared_path = f"{env.app}/shared.json"
        shared = json.load(open(shared_path))
        shared["layout"] = "shprd"
        shared["spaces.picked"] = "herdr:sp0000dead0000000000000000000000000"
        json.dump(shared, open(shared_path, "w"))
        # The default Look: no pane gaps, dots. Drop any value the copied settings carry for them.
        settings_path = f"{env.app}/settings.json"
        if os.path.exists(settings_path):
            s = json.load(open(settings_path))
            for k in ("layout_options", "layouts"):
                s.pop(k, None)
            json.dump(s, open(settings_path, "w"))
        e = env.env(binary_dir)
        r = sc.run([binary, "install", "herdr-desktop", "--from", mods, "--app-home", env.app], e, timeout=60)
        sc.say("install: " + (r.stdout.strip() or r.stderr.strip())[-200:])
        folder = f"{base}/proj/tcalc"
        os.makedirs(folder, exist_ok=True)
        subprocess.run(["git", "init", "-q", "-b", "main"], cwd=folder, check=True)
        open(f"{folder}/README.md", "w").write("tcalc\n")
        subprocess.run(["git", "add", "-A"], cwd=folder, check=True)
        subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"], cwd=folder, check=True)
        e = sc.start_window(env, binary_dir)
        assert e, "window did not start"
        sc.app_do(e, "layout.switch", name="shprd")
        time.sleep(3)
        made = sc.app_do(e, "space.new", folder=folder, name="tcalc")
        space = made.get("space")
        sc.app_do(e, "tab.new", space=space, name="Assistant", mod="shprd-chat", props=json.dumps({"space": "coordinator"}))
        if made.get("tab"):
            sc.app_do(e, "tab.close", id=made["tab"], confirmed="true")
        sc.wait_for(lambda: sc.service(e), "service up", 120)
        time.sleep(8)

        def cli(*a, who="human"):
            r = sc.run([binary, "--repo", folder, "--as", who, *a], e, timeout=90)
            sc.say(f"shprd {' '.join(a)[:70]} -> {(r.stdout.strip() or r.stderr.strip())[-160:]}")
            return r

        cli("run", "start", "--run-id", "r1", "--base", "main", "--integration", "integration/m1")
        for tid, title, deps, acc in TASKS:
            extra = [x for d in deps for x in ("--dep", d)]
            cli("agent", "task", "add", "--id", tid, "--title", title, "--acceptance", acc, *extra)
        for tid in ("SHP-1", "SHP-2"):
            cli("agent", "spawn", "--task", tid, "--agent", "claude/sonnet")
        time.sleep(15)
        cli("task", "status", "SHP-1", "--msg", "Writing convert() and its tests", "--progress", "60", who="agent:SHP-1")
        wt = [p for p in (f"{env.shprd_home}/.shprd/wt/tcalc/r1/SHP-2",) if os.path.isdir(p)]
        sc.say(f"SHP-2 worktree: {wt}")
        if wt and os.environ.get("SHP240_ASK"):
            json.dump(ASK, open(f"{wt[0]}/.fake-ask", "w"))
        # The coordinator's chat: a few lines.
        for text in (
            "Add unit conversion to tcalc: lengths, then temperature, then a command line and docs.",
            "Ask me before you round temperatures.",
        ):
            sc.wait_for(lambda: sc.api(e, "POST", "/api/chat", folder, {"space": "coordinator", "text": text}) or {"ok": True}, "chat send", 40, 4.0)
            time.sleep(3)
        time.sleep(15)
        # The fake agent never answers, so the coordinator's replies go into its transcript by hand.
        slug = folder.replace("/", "-").replace("_", "-").replace(".", "-")
        transcript = f"{env.home}/.claude/projects/{slug}/fake-session.jsonl"
        with open(transcript, "a") as f:
            for text in (
                "On it. I split that into four tasks: lengths, temperature, the command line, and the docs. The docs wait for the command line.",
                "Before temperatures: should results be rounded, and to how many places?",
            ):
                line = {"type": "assistant", "isSidechain": False, "timestamp": time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime()),
                        "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}}
                f.write(json.dumps(line) + "\n")
        # The window's panels and the first chat tab started before the service was ready: bounce the layout, and make
        # the chat tab again now the coordinator is up (what a person gets by opening the window later).
        sc.app_do(e, "layout.switch", name="main")
        time.sleep(4)
        sc.app_do(e, "layout.switch", name="shprd")
        old = [t["id"] for s_ in sc.ls(e).get("spaces", []) if s_.get("id") == space for t in s_.get("tabs", []) if t.get("name") == "Assistant"]
        sc.app_do(e, "tab.new", space=space, name="Assistant", mod="shprd-chat", props=json.dumps({"space": "coordinator"}))
        for tab in old:
            sc.app_do(e, "tab.close", id=tab, confirmed="true")
        sc.app_do(e, "space.select", id=space)
        time.sleep(4)
        json.dump(sc.ls(e), open(f"{out}/ls.json", "w"), indent=1)
        for n in range(4):
            time.sleep(20)
            sc.shot(e, out, f"preview-raw-{n}")
        sc.say("shot taken")
        if args.hold:
            open(f"{base}/env.sh", "w").write("".join(f"export {k}='{v}'\n" for k, v in e.items()))
            sc.say(f"HOLD base={base}")
            while not os.path.exists(f"{out}/quit"):
                time.sleep(2)
    finally:
        left = sc.teardown(env, binary_dir, False)
        sc.say(f"torn down; processes left: {left}")


if __name__ == "__main__":
    main()
