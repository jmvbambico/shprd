#!/usr/bin/env python3
"""SHP-251: the web Updates page against a private service, with a newer release stubbed.

    python3 test/e2e/scenario_shp251_web.py --shprd target/debug/shprd --out DIR

A private repository seeded by fixture.py, a stub release list on a free loopback port
(`SHPRD_RELEASES_URL` points the service at it, so GitHub is never asked), a private `shprd serve`
with a private home, and agent-browser on a private session. Shots: the Updates page after Check now
found a newer release, and after the stub went away (Could not check, never Up to date).
"""
import argparse
import http.server
import json
import os
import re
import subprocess
import sys
import tempfile
import threading
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fixture  # noqa: E402
import scenario_shp147_web as web  # noqa: E402

RELEASES = [
    {"tag_name": "v9.9.0", "prerelease": False, "draft": False},
    {"tag_name": "v0.1.0", "prerelease": False, "draft": False},
]


def say(m):
    print(f"[web251] {m}", flush=True)


class Stub(http.server.BaseHTTPRequestHandler):
    def do_GET(self):  # noqa: N802
        body = json.dumps(RELEASES).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--shprd", required=True)
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    binary = os.path.abspath(a.shprd)
    out = os.path.abspath(a.out)
    os.makedirs(out, exist_ok=True)
    base = tempfile.mkdtemp(prefix="shpweb251-", dir="/private/tmp")
    assert base.startswith("/private/tmp/shpweb251-")
    home = f"{base}/home"
    env = {k: v for k, v in os.environ.items() if not k.startswith(web.STRIP)}
    env.update(HOME=home, XDG_STATE_HOME=f"{base}/state", XDG_CONFIG_HOME=f"{base}/cfg", XDG_DATA_HOME=f"{base}/data", SHPRD_HOME=f"{home}/.shprd", SHPRD_ACTOR="human")
    assert env["HOME"] != os.path.expanduser("~")
    for d in (home, env["XDG_STATE_HOME"], env["XDG_CONFIG_HOME"], env["XDG_DATA_HOME"], env["SHPRD_HOME"]):
        os.makedirs(d, exist_ok=True)
    stub = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Stub)
    threading.Thread(target=stub.serve_forever, daemon=True).start()
    env["SHPRD_RELEASES_URL"] = f"http://127.0.0.1:{stub.server_address[1]}/releases"
    folder = f"{base}/proj/repoa"
    server = None
    session = f"shp251web{os.getpid()}"

    def ab(*args):
        r = subprocess.run(["agent-browser", "--session", session, *args], env=env, capture_output=True, text=True, timeout=90)
        say(f"ab {' '.join(args)[:70]} -> {(r.stdout.strip() or r.stderr.strip())[-160:]}")
        return r.stdout

    def click_name(name, role="button"):
        snap = ab("snapshot", "-i")
        m = re.search(r'%s "%s[^"]*" (?:\[[^\]]*?)?ref=(e\d+)' % (role, re.escape(name)), snap)
        assert m, f"no {role} {name}: {snap[-600:]}"
        ab("click", "@" + m.group(1))

    try:
        fixture.seed(binary, folder, env["SHPRD_HOME"], env)
        web.set_password(binary, folder, env)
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
        ab("set", "viewport", "1280", "800")
        ab("open", url)
        time.sleep(3)
        ab("fill", "input[type=password]", web.PASSWORD)
        ab("press", "Enter")
        time.sleep(20)
        click_name("Settings")
        time.sleep(2)
        click_name("Updates")
        time.sleep(2)
        click_name("Check now")
        time.sleep(3)
        ab("screenshot", f"{out}/web-updates-newer-release.png")
        stub.shutdown()
        stub.server_close()
        click_name("Check now")
        time.sleep(4)
        ab("screenshot", f"{out}/web-updates-could-not-check.png")
    finally:
        subprocess.run(["agent-browser", "--session", session, "close"], env=env, capture_output=True)
        if server is not None:
            server.terminate()
            try:
                server.wait(10)
            except Exception:  # noqa: BLE001
                server.kill()
        say("torn down")
        subprocess.run(["rm", "-rf", base])


if __name__ == "__main__":
    main()
