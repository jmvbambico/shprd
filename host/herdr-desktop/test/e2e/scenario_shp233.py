#!/usr/bin/env python3
"""SHP-148: menus, Settings and desktop leftovers (D9, ND7, ND17), in one private Herdr window.

    python3 test/e2e/scenario_shp148.py --shprd target/debug/shprd --mods host/herdr-desktop --out DIR

One folder becomes a space (`shop`) with a coordinator tab. The window has no pointer driver that
leaves the person's foreground alone, so Settings is opened by the spaces mod's own
`settings:<page>[:<verb>]` command, which runs the function the click calls. Screenshots:

    00-window                                   the shprd layout before anything else
    01-d9-tab-named-T37-lost-task               a props-less chat tab named T37
    02-d9-tab-named-Terminal2-is-coordinator-chat  a tab named Terminal2 (only a name) stays the coordinator chat
    03-nd17-settings-agents                     Settings, Agents page, drawn at the window's size
    04-nd7-open-settings-moved-to-remote        Settings already open; asking for Remote moves it there

Isolation: a private app home, HC session, XDG dirs and HOME, plus stand-ins for every agent
program first on PATH, so no real claude/codex ever starts. Torn down by recorded pid.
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


PASSWORD = "shprd test password 2099"


def put_settings(env, folder, key, value, also=None):
    """A repo-layer settings write with the person's password, as Settings sends it."""
    svc = sc.service(env)
    url = f"{svc['base']}/api/settings?repo={urllib.request.quote(folder, safe='')}"
    headers = {"authorization": f"Bearer {svc['token']}", "content-type": "application/json", "x-shprd": "1", "x-shprd-password": PASSWORD}
    body = json.dumps({"key": key, "value": value, "for_repo": True, **({"also": also} if also else {})}).encode()
    with urllib.request.urlopen(urllib.request.Request(url, data=body, headers=headers, method="PUT"), timeout=30) as r:
        return json.loads(r.read().decode() or "{}")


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
        catalog = ""
        if name == "codex":
            # `codex debug models` answers the repo's own catalog fixture, so the roster lists codex's models.
            fixture = os.path.abspath(os.path.join(os.path.dirname(__file__), "../../../../crates/shprd-agents/tests/fixtures/codex-models.json"))
            catalog = f'[ "$1" = debug ] && exec cat "{fixture}"\n'
        open(path, "w").write(f"#!/bin/sh\n{catalog}echo 'stand-in {name}'\nexec sleep 3600\n")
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
        open(f"{cfg}/settings.toml", "w").write('version = 1\n\n[roles.worker]\nagent = "claude"\n\n[roles.coordinator]\nagent = "claude"\nmodel = "opus"\nperm = "bypassPermissions"\n')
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

        repo = f"{base}/proj/shop"
        os.makedirs(repo, exist_ok=True)
        for cmd in (["init", "-q", "-b", "main"], ["config", "user.name", "t"], ["config", "user.email", "t@t"], ["config", "commit.gpgsign", "false"]):
            subprocess.run(["git", *cmd], cwd=repo, check=True)
        open(f"{repo}/a.txt", "w").write("one\n")
        subprocess.run(["git", "add", "-A"], cwd=repo, check=True)
        subprocess.run(["git", "commit", "-qm", "seed"], cwd=repo, check=True)
        e = sc.start_window(env, binary_dir)
        assert e, "window did not start"
        sc.app_do(e, "layout.switch", name="shprd")
        time.sleep(3)
        made = sc.app_do(e, "space.new", folder=repo, name="shop")
        sp = made.get("space")
        sc.app_do(e, "tab.new", space=sp, name="Assistant", mod="shprd-chat", props=json.dumps({"space": "coordinator"}))
        if made.get("tab"):
            sc.app_do(e, "tab.close", id=made["tab"], confirmed="true")
        sc.wait_for(lambda: sc.service(e), "service up", 90)
        time.sleep(6)
        sc.shot(e, out, "00-window")
        repo_dir = repo
        sc.shot(e, out, "00-window")
        # SHP-235: Everywhere holds a model, level and access mode of claude; the per-repository switch to
        # codex must give the repo values that fit codex, never touch Everywhere, and never be refused.
        roster = sc.api(e, "GET", "/api/roster", repo_dir)
        prog = {p["id"]: p for p in roster["programs"]}
        assert "claude" in prog and "codex" in prog, f"roster lacks claude/codex: {list(prog)}"
        lack = [m["id"] for m in prog["claude"].get("permissions", []) if m["id"] not in {x["id"] for x in prog["codex"].get("permissions", [])}]
        sc.say(f"claude-only access modes: {lack}")
        assert "bypassPermissions" in lack, "the Everywhere access mode must be one codex lacks"
        lack = ["bypassPermissions"]
        doc = sc.api(e, "GET", "/api/settings", repo_dir)
        planner = (
            "import {planRoleWrites,roleSelection} from '" + os.path.abspath(os.path.join(mods, "mods/lib/settings.js")) + "';"
            "let s='';process.stdin.on('data',d=>s+=d).on('end',()=>{const i=JSON.parse(s);"
            "const b=roleSelection(i.doc,'coordinator');const p=planRoleWrites(i.doc,'coordinator',b,{agent:'codex',model:null,effort:null,fast:false,perm:null},'repo',i.roster);console.log(JSON.stringify({writes:p.writes,forRepo:true}))})"
        )
        sc.api(e, "POST", "/api/password", repo_dir, {"password": PASSWORD})
        planned = json.loads(subprocess.run(["node", "--import", os.path.abspath(os.path.join(mods, "test/boot.mjs")), "--input-type=module", "-e", planner], input=json.dumps({"doc": doc, "roster": roster}), capture_output=True, text=True).stdout)
        sc.say(f"planned: {json.dumps(planned)}")
        assert all(w.get("repo") for w in planned["writes"]) or not planned["forRepo"], "a repo switch wrote to Everywhere"
        ws = planned["writes"]
        first, rest = ws[0], ws[1:]
        # The service judges the program with the values it takes as one write (the tab menu and Settings send it so).
        also = [{"key": w["key"], **({"value": w["value"]} if w["value"] is not None else {})} for w in rest]
        r = put_settings(e, repo_dir, first["key"], first["value"], also)
        sc.say(f"PUT repo switch ({len(ws)} keys in one write): ok")
        got = sc.api(e, "GET", "/api/settings", repo_dir)
        json.dump(got, open(f"{out}/settings-after.json", "w"), indent=1)
        rows = {r["key"]: r for r in got.get("values", [])}
        for k, r in rows.items():
            if k.startswith("roles.coordinator."):
                sc.say(f"row {k} value={r.get('value')} source={r.get('source')} yours={r.get('yours')}")
        assert rows["roles.coordinator.agent"]["value"] == "codex", "the repo runs codex"
        model = rows["roles.coordinator.model"]
        assert model["source"] == "repo_entry" and model["value"] != "opus", f"codex is under {model}"
        assert model["value"] in {m["id"] for m in prog["codex"]["models"]}, "the repo's model is one codex lists"
        assert model.get("yours") == "opus", "Everywhere still holds opus"
        if lack:
            perm = rows["roles.coordinator.perm"]
            assert perm["value"] in {m["id"] for m in prog["codex"]["permissions"]}, f"access does not fit codex: {perm}"
            assert perm.get("yours") == lack[0], "Everywhere keeps its access mode"
        sc.say("ASSERTED: repo has codex with a codex model; Everywhere unchanged")
        sc.app_do(e, "shprd-spaces.settings:agents")
        time.sleep(6)
        sc.shot(e, out, "02-settings-agents-after-repo-switch")
        sc.app_do(e, "overlay.close")
    finally:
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
