#!/usr/bin/env python3
"""SHP-272: a new space made through the New space dialog ends with one Orchestrator tab, the coordinator's.

    python3 test/e2e/scenario_shp272.py --shprd target/debug/shprd --mods host/herdr-desktop --out DIR

One private Herdr window, real clicks (realclick.py) the whole way: Spaces "+", the folder field
(typed), "Create space". The window's own order then runs (space.new, the dialog's chat-only
"Orchestrator" tab), the service opens the coordinator's tab once the stand-in `claude` shows
claude's ready screen, and the dialog's bare tab must go. The scenario fails unless the space ends
with exactly one tab titled Orchestrator and it is the coordinator's (it has a terminal).

    01-dialog             the New space dialog, folder typed
    02-new-space          the new space: one Orchestrator tab, the coordinator's
    tabs.txt              the window's listing at the end (the assertion's input)

Isolation: the same private app home, HC session and XDG dirs as `scenario.py`, a private HOME and
stand-ins for every agent program first on PATH (the `claude` one prints claude's ready frame), so
no real claude/codex ever starts. Torn down by recorded pid.
"""
import argparse
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import scenario as sc  # noqa: E402
import realclick as rc  # noqa: E402

STAND_INS = ("claude", "codex", "pi", "opencode", "kilo", "gemini", "amp")


def post(env, path, body, token_only=True, extra=None):
    svc = sc.service(env)
    headers = {"authorization": f"Bearer {svc['token']}", "content-type": "application/json", "x-shprd": "1"}
    headers.update(extra or {})
    req = urllib.request.Request(svc["base"] + path, data=json.dumps(body).encode(), headers=headers, method="POST")
    with urllib.request.urlopen(req, timeout=30) as r:
        return r.status


def repos(env):
    svc = sc.service(env)
    req = urllib.request.Request(svc["base"] + "/api/repos", headers={"authorization": f"Bearer {svc['token']}"})
    with urllib.request.urlopen(req, timeout=30) as r:
        return [x["root"] for x in json.loads(r.read().decode())["repos"]]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--shprd", required=True)
    ap.add_argument("--mods", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--max", type=int, default=900)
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
    # A private HOME and stand-in programs, first on every PATH this window builds.
    home = f"{base}/home"
    stand = f"{base}/standins"
    os.makedirs(home, exist_ok=True)
    os.makedirs(stand, exist_ok=True)
    for name in STAND_INS:
        path = f"{stand}/{name}"
        frame = "printf '%s\\n' '────────────────' '❯ Try \"how do I log an error?\"' '────────────────' ' ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents'\n"
        open(path, "w").write(f"#!/bin/sh\necho 'stand-in {name}'\n{frame if name == 'claude' else ''}exec cat\n")
        os.chmod(path, os.stat(path).st_mode | stat.S_IXUSR)
    zdot = f"{base}/zdot"
    os.makedirs(zdot, exist_ok=True)
    open(f"{zdot}/.zshrc", "w").write(f'export PATH="{stand}:{binary_dir}:$PATH"\n')
    plain_env = env.env

    def private_env(bdir):
        e = plain_env(f"{stand}:{bdir}")
        e["HOME"] = home
        e["ZDOTDIR"] = zdot
        assert e["HOME"] != sc.HOME
        return e

    env.env = private_env
    failed = False
    try:
        shutil.rmtree(env.app)
        shutil.copytree(sc.REAL_APP, env.app, ignore=shutil.ignore_patterns("herdr-app.sock", "*.sock"), symlinks=True)
        if os.path.isdir(sc.REAL_CORE):
            shutil.copytree(sc.REAL_CORE, f"{env.dirs['cfg']}/herdr-core", symlinks=True, ignore=shutil.ignore_patterns("*.sock"))
        cfg = f"{home}/.config/shprd"
        os.makedirs(cfg, exist_ok=True)
        open(f"{cfg}/settings.toml", "w").write('version = 1\n\n[roles.worker]\nagent = "claude"\n\n[roles.coordinator]\nagent = "claude"\n')
        shared_path = f"{env.app}/shared.json"
        shared = json.load(open(shared_path))
        shared["layout"] = "shprd"
        shared["spaces.picked"] = "herdr:sp0000dead0000000000000000000000000"
        json.dump(shared, open(shared_path, "w"))
        e = env.env(binary_dir)
        which = subprocess.run(["zsh", "-lic", "which claude"], env=e, capture_output=True, text=True).stdout.strip()
        sc.say(f"login shell finds claude at: {which}")
        assert which.startswith(stand), f"a real claude would start: {which}"
        r = sc.run([binary, "install", "herdr-desktop", "--from", mods, "--app-home", env.app], e, timeout=60)
        sc.say("install: " + (r.stdout.strip() or r.stderr.strip())[-200:])

        folder = f"{home}/proj/practice"
        os.makedirs(folder, exist_ok=True)
        for cmd in (["init", "-q", "-b", "main"], ["config", "user.name", "t"], ["config", "user.email", "t@t"], ["config", "commit.gpgsign", "false"]):
            subprocess.run(["git", *cmd], cwd=folder, check=True)
        open(f"{folder}/a.txt", "w").write("one\n")
        subprocess.run(["git", "add", "-A"], cwd=folder, check=True)
        subprocess.run(["git", "commit", "-qm", "seed"], cwd=folder, check=True)

        e = sc.start_window(env, binary_dir)
        assert e, "window did not start"
        sc.app_do(e, "layout.switch", name="shprd")
        time.sleep(3)
        rc.tools(f"{base}/tools")
        pids = rc.window_pid(env.window.pid)

        def click_word(word, region, what, nth=0):
            path = sc.shot(e, out, f"find-{what}")
            ws, size = rc.words(path)
            W, H = size
            hits = [w for w in ws if w[4].strip(".,:").lower() == word.lower()
                    and region[0] * W <= w[0] <= region[2] * W and region[1] * H <= w[1] <= region[3] * H]
            hits.sort(key=lambda w: (w[1], w[0]))
            assert len(hits) > nth, f"{what}: '{word}' not found; words={[w[4] for w in ws][:60]}"
            w = hits[nth]
            assert rc.click_px(pids, (w[0] + w[2] / 2, w[1] + w[3] / 2), size, log=sc.say, mode="--hid"), f"{what}: click refused"

        sc.wait_for(lambda: sc.service(e), "service up", 90)
        sc.wait_for(lambda: post(e, "/api/password", {"password": "shprd test passphrase"}) == 200, "password set", 60)
        time.sleep(3)
        # Spaces "+" (24 px square at the right of the heading): a real click at its drawn place.
        path = sc.shot(e, out, "00-window")
        ws, size = rc.words(path)
        head = [w for w in ws if w[4].strip().lower() == "spaces"]
        sc.say(f"Spaces heading at {head}; size {size}")
        assert head, "no Spaces heading"
        plus = [w for w in ws if w[4].strip() == "+" and abs(w[1] - head[0][1]) < 40 and w[0] < 0.2 * size[0]]
        if plus:
            px = (plus[0][0] + plus[0][2] / 2, plus[0][1] + plus[0][3] / 2)
        else:
            px = (0.1917 * size[0], head[0][1] + head[0][3] / 2)
        for attempt in range(4):
            assert rc.click_px(pids, px, size, log=sc.say, mode="--hid"), "+ click refused"
            time.sleep(2.5)
            path = sc.shot(e, out, "find-dialog")
            ws, size = rc.words(path)
            if any(w[4].lower().startswith("cancel") for w in ws):
                break
        assert any(w[4].lower().startswith("cancel") for w in ws), "dialog did not open"
        assert rc.click_px(pids, (0.481 * size[0], 0.469 * size[1]), size, log=sc.say, mode="--hid"), "field click refused"
        time.sleep(0.5)
        rc.type_text(pids, "/proj/practice", log=sc.say)
        time.sleep(2)
        sc.shot(e, out, "01-dialog")
        path = sc.shot(e, out, "find-create")
        size = rc.words(path)[1]
        assert rc.click_px(pids, (0.583 * size[0], 0.575 * size[1]), size, log=sc.say, mode="--hid"), "Create click refused"
        deadline = time.time() + 150
        names, final = [], None
        while time.time() < deadline:
            time.sleep(4)
            tree = sc.ls(e)
            sp = [x for x in tree.get("spaces", []) if x.get("folder") == folder or str(x.get("folder")).endswith("/proj/practice")]
            if sp:
                names = [(t.get("name"), bool(t.get("terminals"))) for t in sp[0].get("tabs", [])]
                final = tree
                if len(names) == 1 and names[0][0] == "Orchestrator" and names[0][1]:
                    break
        time.sleep(8)
        tree = sc.ls(e)
        sp = [x for x in tree.get("spaces", []) if str(x.get("folder")).endswith("/proj/practice")]
        assert sp, f"no space made: {json.dumps(tree)[:800]}"
        tabs = sp[0].get("tabs", [])
        listing = json.dumps(sp[0], indent=1)
        open(f"{out}/tabs.txt", "w").write(listing + "\n")
        sc.shot(e, out, "02-new-space")
        orch = [t for t in tabs if t.get("name") == "Orchestrator"]
        assert len(orch) == 1, f"expected exactly one Orchestrator tab, got {len(orch)}: {listing}"
        assert len(tabs) == 1, f"expected only that tab: {listing}"
        assert orch[0].get("terminals"), f"the one Orchestrator tab is not the coordinator's (no program): {listing}"
        sc.say("OK: exactly one Orchestrator tab, the coordinator's")
    finally:
        if os.environ.get("SHP272_DEBUG"):
            os.system(f"find {base} -name '*window-tabs*' -exec sh -c 'echo {{}}; cat {{}}' \\; > /private/tmp/claude-501/SHP-272/dbg-record.txt 2>&1; ls -R {base}/home/.local 2>/dev/null | head -50 >> /private/tmp/claude-501/SHP-272/dbg-record.txt")
            for route in ("/api/chat", "/api/state"):
                try:
                    open(f"/private/tmp/claude-501/SHP-272/dbg{route.replace('/', '-')}.json", "w").write(json.dumps(sc.api(e, "GET", route, folder))[:20000])
                except Exception as exc:  # noqa: BLE001
                    open("/private/tmp/claude-501/SHP-272/dbg-err.txt", "a").write(f"{route}: {exc}\n")
        left = sc.teardown(env, binary_dir, False)
        sc.say(f"torn down; left: {left}")
        failed |= bool(left)
    return 1 if failed else 0


if __name__ == "__main__":
    code = 1
    try:
        code = main()
    finally:
        if sc.CURRENT_BASE and os.path.exists(sc.CURRENT_BASE):
            sc.cleanup(sc.CURRENT_BASE)
    sys.exit(code)
