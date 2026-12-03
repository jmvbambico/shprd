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
        subprocess.run([binary, "--repo", folder, "--home", env["SHPRD_HOME"], "dagr", "sync"], env=env, cwd=folder, capture_output=True, timeout=60)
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
        say(f"serving {url}")
        ab("set", "viewport", "1280", "800", check=False)
        ab("open", url)
        time.sleep(3)
        ab("fill", "input[type=password]", PASSWORD)
        ab("press", "Enter")
        time.sleep(30)
        shot("web-1-board-no-banner-nd3")
        shot("web-2-board-t1-ready")
        # ND9 (card starts on its first step; the Drop-then-toast leak itself is a test, see handin).
        click_name("Accept T1")
        time.sleep(3)
        shot("web-3-accept-card-first-step-nd9")
        ab("open", url)
        time.sleep(4)
        click_name("Graph")
        time.sleep(3)
        shot("web-4-graph-legend-d47")
        click_name("Chat")
        time.sleep(3)
        shot("web-5-chat-cards-d50")
        click_name("Tasks")
        time.sleep(2)
        # D46: the service goes away for 40 s; the board keeps its rows and says it cannot reach shprd.
        server.terminate()
        server.wait(10)
        time.sleep(40)
        shot("web-9-service-down-40s-d46-banner")
        server = subprocess.Popen([binary, "serve", "--repo", folder, "--home", env["SHPRD_HOME"], "--port", str(port)], env=env, cwd=folder,
                                  stdout=open(f"{base}/serve2.log", "w"), stderr=subprocess.STDOUT)
        time.sleep(25)
        shot("web-10-service-back-banner-gone")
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
