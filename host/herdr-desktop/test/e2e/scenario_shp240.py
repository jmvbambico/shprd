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

# id, title, deps, acceptance, what the seeded board makes of it
TASKS = [
    ("SHP-1", "Length units: mm, cm, m, km, in, ft, mi", [], "convert() handles every length unit", "done"),
    ("SHP-2", "Temperature: C, F and K", [], "convert() handles temperature", "working:60:Converting C, F and K"),
    ("SHP-3", "Command line: tcalc convert 5 km mi", [], "a bad unit prints one line and exits 1", "working:30:Wiring up tcalc convert"),
    ("SHP-4", "Write docs/units.md", ["SHP-3"], "one example per unit group", "queued"),
    ("SHP-5", "Tidy the test fixtures", [], "fixtures live in tests/data", "ready"),
    ("SHP-6", "Package metadata in pyproject.toml", [], "pip install -e . works", "done"),
]

# The coordinator's chat, replacing whatever the stand-in agent wrote (user turns and the engine's notices
# included): the person asks, the coordinator plans and asks one thing.
CHAT = [
    ("user", "Add unit conversion to tcalc: lengths, temperature, a command line and a docs page."),
    ("assistant", "I split that into six tasks: lengths, temperature, the command line, the docs page, a tidy-up of the test fixtures and the package metadata. Lengths and the metadata are already merged, and the docs page starts once the command line is done."),
    ("assistant", "One question before temperature goes further: should converted values be rounded, and to how many places?"),
    ("user", "Two places is fine."),
    ("assistant", "Two places it is. I told the temperature worker."),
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
            '[roles.coordinator]\nagent = "claude"\nmodel = "sonnet"\n\n[tasks]\ntick_secs = 3600\n'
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
        # The calmer stand-in agent (see fake_claude.py).
        open(f"{env.home}/.fake-polished", "w").close()
        open(f"{env.home}/.fake-working", "w").write("SHP-2\nSHP-3\n")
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
        for tid, title, deps, acc, _how in TASKS:
            extra = [x for d in deps for x in ("--dep", d)]
            cli("agent", "task", "add", "--id", tid, "--title", title, "--acceptance", acc, *extra)
        ledger = f"{folder}/.shprd/events.jsonl"

        def add_event(actor, kind, **fields):
            """Appends one event to the run's ledger the way the engine writes it (seq, time, actor, kind)."""
            last = 0
            for line in open(ledger):
                if line.strip():
                    last = json.loads(line)["seq"]
            event = {"seq": last + 1, "at_ms": int(time.time() * 1000), "actor": actor, "kind": kind, **fields}
            with open(ledger, "a") as f:
                f.write(json.dumps(event, separators=(",", ":")) + "\n")
            return last + 1

        # Two real (stand-in) workers for the Working rows.
        for tid, _title, _deps, _acc, how in TASKS:
            if how.startswith("working"):
                cli("agent", "spawn", "--task", tid, "--agent", "claude/sonnet")
                _w, pct, line = how.split(":")
                cli("task", "status", tid, "--msg", line, "--progress", pct, who=f"agent:{tid}")
        # The Done and Ready rows: the hand-in, the review's pass and (for Done) the landing, as the engine records them.
        for tid, _title, _deps, _acc, how in TASKS:
            if how not in ("done", "ready"):
                continue
            engine, agent = {"type": "engine"}, {"type": "agent", "id": f"{tid}\u00b7a1"}
            add_event(engine, "spawned", task=tid, attempt=1, agent="claude", model="sonnet", worktree=f"{env.shprd_home}/.shprd/wt/tcalc/r1/{tid}", branch=f"shprd/r1/{tid}")
            add_event(agent, "reported", task=tid, attempt=1, status="completed", summary=f"{tid} is done and its tests pass.", tests=["python -m pytest|0"], changed_paths=["tcalc/__init__.py"], commit="a1b2c3d", skills_used=[])
            asked = add_event(engine, "review_requested", task=tid, attempt=1, reviewer="codex/gpt-5", degraded=False)
            add_event(engine, "gate_passed", task=tid, attempt=1, gate="review", findings=[], source={"reviewer": "codex/gpt-5", "findings_sha256": "ab" * 32, "request_seq": asked})
            if how == "done":
                add_event(engine, "integrated", task=tid, commits=["a1b2c3d"])
        # The coordinator's chat: replace the stand-in's transcript with the curated one.
        slug = folder.replace("/", "-").replace("_", "-").replace(".", "-")
        transcript = f"{env.home}/.claude/projects/{slug}/fake-session.jsonl"
        sc.wait_for(lambda: os.path.exists(transcript) or None, "coordinator transcript", 120, 3.0)
        time.sleep(5)
        now = time.time()
        with open(transcript, "w") as f:
            for n, (role, text) in enumerate(CHAT):
                at = time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime(now - 60 * (len(CHAT) - n)))
                content = text if role == "user" else [{"type": "text", "text": text}]
                f.write(json.dumps({"type": role, "isSidechain": False, "timestamp": at, "message": {"role": role, "content": content}}) + "\n")
        time.sleep(10)
        # The window's panels and the first chat tab started before the service was ready: bounce the layout, and
        # make the chat tab again now the coordinator is up (what a person gets by opening the window later).
        sc.app_do(e, "layout.switch", name="main")
        time.sleep(4)
        sc.app_do(e, "layout.switch", name="shprd")
        old = [t["id"] for s_ in sc.ls(e).get("spaces", []) if s_.get("id") == space for t in s_.get("tabs", []) if t.get("name") == "Assistant"]
        sc.app_do(e, "tab.new", space=space, name="Assistant", mod="shprd-chat", props=json.dumps({"space": "coordinator"}))
        for tab in old:
            sc.app_do(e, "tab.close", id=tab, confirmed="true")
        sc.app_do(e, "space.select", id=space)
        time.sleep(6)
        for n in range(3):
            time.sleep(8)
            sc.shot(e, out, f"preview-raw-{n}")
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
