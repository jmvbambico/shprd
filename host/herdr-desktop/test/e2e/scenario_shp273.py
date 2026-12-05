#!/usr/bin/env python3
"""SHP-273: a message with a screenshot is one bubble with a chip, in the desktop chat.

    python3 test/e2e/scenario_shp273.py --shprd target/debug/shprd --mods host/herdr-desktop --out DIR

ONE private Herdr window (scenario.py's isolation: private HOME, HERDR_APP_HOME, ZDOTDIR, XDG and SHPRD
dirs, every HERDR_* / HC_* stripped, torn down by recorded pid). The agents are `fake_claude.py` (no model,
no network, and no link to the person's own ~/.claude). The coordinator's transcript holds a recorded Claude turn (the
`[Image #N]` line, shprd's attachment note, the `[Image: source]` line); the chat must show one bubble and a chip.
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

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--shprd", required=True)
    ap.add_argument("--mods", required=True)
    ap.add_argument("--out", required=True)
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
    failed = True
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
        slug = folder.replace("/", "-").replace("_", "-").replace(".", "-")
        transcript = f"{env.home}/.claude/projects/{slug}/fake-session.jsonl"
        sc.wait_for(lambda: os.path.exists(transcript) or None, "coordinator transcript", 120, 3.0)
        time.sleep(5)
        W = "leftover repo space can't be deleted"
        P = f"{folder}/.shprd/attachments/1796483719315-1/1-Screenshot_2026-12-05_at_10.15.03_PM.png"
        now = time.time()

        def at(back):
            return time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime(now - back))

        # Recorded shape of Claude Code's own lines for a pasted screenshot (tests/fixtures/claude-attachments/text-image.jsonl).
        lines = [
            {"type": "user", "isSidechain": False, "timestamp": at(60), "message": {"role": "user", "content": "Add unit conversion to tcalc."}},
            {"type": "assistant", "isSidechain": False, "timestamp": at(50), "message": {"role": "assistant", "content": [{"type": "text", "text": "On it. Anything else?"}]}},
            {"type": "user", "isSidechain": False, "timestamp": at(30), "message": {"role": "user", "content": [
                {"type": "text", "text": f"[Image #130]{W}\nAttached file (open it with your file tools):"},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo="}}]}},
            {"type": "user", "isSidechain": False, "timestamp": at(30), "isMeta": True, "message": {"role": "user", "content": [
                {"type": "text", "text": f"[Image: source: {P}]"}]}},
            {"type": "assistant", "isSidechain": False, "timestamp": at(20), "message": {"role": "assistant", "content": [{"type": "text", "text": "I will look at the screenshot now."}]}},
        ]
        with open(transcript, "w") as f:
            for line in lines:
                f.write(json.dumps(line) + "\n")
        time.sleep(10)
        chat = sc.api(e, "GET", "/api/chat?space=coordinator", folder)
        json.dump(chat, open(f"{out}/api-chat.json", "w"), indent=1)
        users = [m for m in chat.get("messages", []) if m.get("role") == "user"]
        seen = [(m.get("text"), m.get("attachments")) for m in users]
        ok = len(users) == 2 and users[1].get("text") == W and users[1].get("attachments") == [P]
        open(f"{out}/result.txt", "w").write(f"{'PASS' if ok else 'FAIL'} one user message with the words and its file, no [Image] text: {seen}\n")
        sc.say(f"api: {seen}")
        sc.app_do(e, "layout.switch", name="main")
        time.sleep(4)
        sc.app_do(e, "layout.switch", name="shprd")
        old = [t["id"] for s_ in sc.ls(e).get("spaces", []) if s_.get("id") == space for t in s_.get("tabs", []) if t.get("name") == "Assistant"]
        sc.app_do(e, "tab.new", space=space, name="Assistant", mod="shprd-chat", props=json.dumps({"space": "coordinator"}))
        for tab in old:
            sc.app_do(e, "tab.close", id=tab, confirmed="true")
        time.sleep(12)
        sc.shot(e, out, "desktop-one-bubble-with-chip")
        failed = not ok
    finally:
        left = sc.teardown(env, binary_dir, False)
        sc.say(f"torn down; processes left: {left}")
        open(f"{out}/result.txt", "a").write(f"torn down; processes left: {left}\n")
        if sc.CURRENT_BASE and os.path.exists(sc.CURRENT_BASE):
            sc.cleanup(sc.CURRENT_BASE)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
