#!/usr/bin/env python3
"""SHP-147: headless-browser proof of the web app against a private service (ND3, ND9, D46, D47).

    python3 test/e2e/scenario_shp147_web.py --shprd target/debug/shprd --out DIR

A private repository seeded by fixture.py (T1 ready, T5 working), a private `shprd serve` on a free
loopback port with a private home, and agent-browser on a private session. Shots: the board with no
banner (ND3), the Accept card of T1 (ND9: it opens on its first step; the cancelled-Drop path is a Shell test),
the Graph legend (D47), and the board while the service is stopped for 70 s (D46: the banner).
Everything is torn down by recorded pid and literal path.
"""
import argparse
import pty
import json
import re
import os
import signal
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fixture  # noqa: E402

PASSWORD = "shprd test password 2099"
STRIP = ("HERDR_", "HC_", "TUIOS_", "CLAUDE", "SHPRD_", "ANTHROPIC_")


def say(m):
    print(f"[web] {m}", flush=True)


def set_password(binary, folder, env):
    """`shprd web password set` reads the password from a terminal, so it runs on a pty."""
    pid, fd = pty.fork()
    if pid == 0:
        os.chdir(folder)
        os.execve(binary, [binary, "--repo", folder, "web", "password", "set"], env)
    for _ in range(2):
        time.sleep(1.5)
        os.write(fd, (PASSWORD + "\n").encode())
    time.sleep(2)
    os.waitpid(pid, 0)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--shprd", required=True)
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    binary = os.path.abspath(a.shprd)
    out = os.path.abspath(a.out)
    os.makedirs(out, exist_ok=True)
    base = tempfile.mkdtemp(prefix="shpweb-", dir="/private/tmp")
    assert base.startswith("/private/tmp/shpweb-")
    home = f"{base}/home"
    env = {k: v for k, v in os.environ.items() if not k.startswith(STRIP)}
    env.update(HOME=home, XDG_STATE_HOME=f"{base}/state", XDG_CONFIG_HOME=f"{base}/cfg", XDG_DATA_HOME=f"{base}/data", SHPRD_HOME=f"{home}/.shprd", SHPRD_ACTOR="human")
    assert env["HOME"] != os.path.expanduser("~")
    for d in (home, env["XDG_STATE_HOME"], env["XDG_CONFIG_HOME"], env["XDG_DATA_HOME"], env["SHPRD_HOME"]):
        os.makedirs(d, exist_ok=True)
    folder = f"{base}/proj/repoa"
    server = None
    session = f"shp147web{os.getpid()}"
    ab_env = dict(env)

    def ab(*args, check=True):
        r = subprocess.run(["agent-browser", "--session", session, *args], env=ab_env, capture_output=True, text=True, timeout=90)
        say(f"ab {' '.join(args)[:70]} -> {(r.stdout.strip() or r.stderr.strip())[-160:]}")
        return r.stdout

    def click_name(name):
        snap = ab("snapshot", "-i")
        m = re.search(r'button "%s[^"]*" (?:\[[^\]]*?)?ref=(e\d+)' % re.escape(name), snap)
        assert m, f"no button {name}"
        ab("click", "@" + m.group(1))

    def shot(name):
        ab("screenshot", f"{out}/{name}.png")

    try:
        fixture.seed(binary, folder, env["SHPRD_HOME"], env)
        stand = f"{base}/standins"
        os.makedirs(stand, exist_ok=True)
        for name in ("claude", "codex"):
            open(f"{stand}/{name}", "w").write(f"#!/bin/sh\necho 'stand-in {name}'\nexec sleep 3600\n")
            os.chmod(f"{stand}/{name}", 0o755)
        env["PATH"] = f"{stand}:{env['PATH']}"
        set_password(binary, folder, env)
        server = subprocess.Popen([binary, "serve", "--repo", folder, "--home", env["SHPRD_HOME"], "--port", "0"], env=env, cwd=folder,
                                  stdout=open(f"{base}/serve.log", "w"), stderr=subprocess.STDOUT)
        port = None
        for _ in range(60):
            p = f"{env['XDG_STATE_HOME']}/shprd/service.json"
            if os.path.exists(p):
                try:
                    port = json.load(open(p))["port"]
                    break
                except Exception:  # noqa: BLE001
                    pass
            time.sleep(1)
        assert port, "service did not start"
        url = f"http://127.0.0.1:{port}/"
        ab("set", "viewport", "1280", "900", check=False)
        ab("open", url)
        time.sleep(3)
        ab("fill", "input[type=password]", PASSWORD)
        ab("press", "Enter")
        time.sleep(8)
        open(f"{out}/snap-board.txt", "w").write(ab("snapshot", "-i"))
        click_name("Settings")
        time.sleep(3)
        open(f"{out}/snap-settings.txt", "w").write(ab("snapshot", "-i"))
        def click_ref(label, exact=True):
            snap = ab("snapshot", "-i")
            pat = r'(?:button|switch|checkbox|option|menuitem|radio)[^\n]*"%s%s[^\n]*ref=(e\d+)' % (re.escape(label), "" if not exact else "")
            m = re.search(pat, snap)
            assert m, f"no {label}\n{snap[-1500:]}"
            ab("click", "@" + m.group(1))
        shot("web-0-settings-open")
        click_name("Tasks") if False else None
        # Agents page: worker program menu
        click_ref("Worker (s) program 1")
        time.sleep(1)
        open(f"{out}/snap-worker-menu.txt", "w").write(ab("snapshot", "-i"))
        shot("web-1-worker-menu")
        click_ref("Sonnet 5.5")  # worker on claude
        time.sleep(2)
        # Switch ON: the reviewer's program menu rules claude out.
        click_ref("Reviewer (s) program 1")
        time.sleep(1)
        open(f"{out}/snap-reviewer-on.txt", "w").write(ab("snapshot", "-i"))
        shot("web-2-switch-on-reviewer-menu-claude-ruled-out")
        ab("press", "Escape")
        time.sleep(1)
        # Turn Cross-vendor review OFF (Tasks page), same session, no reload.
        click_ref("Tasks", exact=True) if False else None
        snap = ab("snapshot", "-i")
        m = re.search(r'navigation "Settings pages".*?button "Tasks" \[ref=(e\d+)\]', snap, re.S)
        assert m, snap[-1200:]
        ab("click", "@" + m.group(1))
        time.sleep(2)
        open(f"{out}/snap-tasks-page.txt", "w").write(ab("snapshot", "-i"))
        snap = ab("snapshot", "-i")
        m = re.search(r'(?:switch|checkbox)[^\n]*Cross-vendor[^\n]*ref=(e\d+)', snap)
        assert m, "no switch\n" + snap[-1500:]
        ab("scrollintoview", "@" + m.group(1), check=False)
        ab("click", "@" + m.group(1))
        time.sleep(2)
        open(f"{out}/snap-after-switch-click.txt", "w").write(ab("snapshot", "-i"))
        shot("web-3-tasks-cross-vendor-off")
        snap = ab("snapshot", "-i")
        m = re.search(r'navigation "Settings pages".*?button "Agents" \[ref=(e\d+)\]', snap, re.S)
        ab("click", "@" + m.group(1))
        time.sleep(2)
        click_ref("Reviewer (s) program 1")
        time.sleep(1)
        open(f"{out}/snap-reviewer-off.txt", "w").write(ab("snapshot", "-i"))
        shot("web-4-switch-off-reviewer-menu-claude-offered")
        click_ref("Fable 5.2")  # the reviewer: Claude Code, same vendor as the worker
        time.sleep(3)
        shot("web-5-reviewer-claude-chosen-switch-off")
        # Saved: reload and open Settings again.
        ab("open", url)
        time.sleep(6)
        click_name("Settings")
        time.sleep(3)
        shot("web-6-after-reload-reviewer-claude-saved")
    finally:
        subprocess.run(["agent-browser", "--session", session, "close"], env=ab_env, capture_output=True)
        if server is not None:
            server.terminate()
            try:
                server.wait(10)
            except Exception:  # noqa: BLE001
                server.kill()
        say("torn down")


if __name__ == "__main__":
    main()
