#!/usr/bin/env python3
"""SHP-124: Accept finishes in the desktop once the login password is set in Settings, by REAL clicks and keys.

    python3 test/e2e/scenario_accept_password.py --shprd target/debug/shprd --mods host/herdr-desktop --out DIR

ONE private Herdr window with a private HOME (so no real agent CLI, credential or config is reachable: the five
harness names are stand-ins that print a line and sleep), a fresh app home, and a temp repository with two ready
tasks that each change a protected path (.github/workflows/*.yml) under `merge = "auto"`, so the engine waits for
the person. Shots: the Tasks pane with the decision card; the Accept popup's one Settings line when no password is set
(no password field); Settings opened from it and the password set (both boxes masked), which writes the user key
(~/.config/shprd/user.key, 0600); a desktop restart; T1's Accept then going straight through with no prompt; T2
accepted with one press. No browser is opened and no model is called. The window is torn down by recorded pid.
"""
import argparse
import os
import shutil
import subprocess
import sys
import tempfile
import time
import json

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import scenario as sc  # noqa: E402
import realclick as rc  # noqa: E402
from fixture import git  # noqa: E402
from scenario83 import dialog_accept, row_action  # noqa: E402

PASSWORD = "shprd test password 2099"
HARNESSES = ("claude", "codex", "pi", "opencode", "kilo")


class PrivateEnv(sc.Env):
    """`scenario.Env` with a private HOME and the stand-ins first on every PATH."""

    def __init__(self, base):
        super().__init__(base)
        self.home = f"{base}/home"
        self.standins = f"{base}/standins"

    def env(self, binary_dir):
        e = super().env(binary_dir)
        e["HOME"] = self.home
        e["PATH"] = f"{self.standins}:{e['PATH']}"
        assert e["HOME"] != sc.HOME and e["HOME"].startswith("/private/tmp/shpe2e-")
        return e


def make_home(env):
    os.makedirs(env.standins, exist_ok=True)
    os.makedirs(env.home, exist_ok=True)
    for name in HARNESSES:
        path = f"{env.standins}/{name}"
        open(path, "w").write(f"#!/bin/sh\necho 'stand-in {name}: no model is called'\nexec sleep 100000\n")
        os.chmod(path, 0o755)
    # herdr-core builds each terminal's PATH from the login shell: put the stand-ins first there too.
    line = f'export PATH="{env.standins}:$PATH"\n'
    for rcfile in (".zprofile", ".zshrc", ".zshenv", ".profile", ".bash_profile"):
        open(f"{env.home}/{rcfile}", "w").write(line)
    out = subprocess.run(["zsh", "-lc", "which claude codex pi opencode kilo"], env={"HOME": env.home, "PATH": "/usr/bin:/bin:/opt/homebrew/bin"}, capture_output=True, text=True).stdout.split()
    assert all(p.startswith(env.standins) for p in out) and len(out) == 5, f"stand-ins are not first on the login PATH: {out}"


def seed(binary, folder, home, env):
    assert home != os.path.expanduser("~"), "refusing the person's home"
    os.makedirs(folder, exist_ok=True)

    def shprd(*args, actor=None):
        cmd = [binary, "--repo", folder, "--home", home, "--no-dagr"] + (["--as", actor] if actor else [])
        r = subprocess.run([*cmd, *args], env=env, capture_output=True, text=True, cwd=folder)
        if r.returncode != 0:
            raise RuntimeError(f"shprd {args}: {r.stderr.strip() or r.stdout.strip()}")

    git(folder, "init", "-q", "-b", "main")
    for k, v in (("user.name", "shprd test"), ("user.email", "shprd-test@example.invalid"), ("commit.gpgsign", "false"), ("core.hooksPath", "/dev/null")):
        git(folder, "config", k, v)
    os.makedirs(f"{folder}/.github/workflows", exist_ok=True)
    for name in ("a.txt", ".github/workflows/deploy.yml", "AGENTS.md"):
        open(f"{folder}/{name}", "w").write("one\n")
    git(folder, "add", "-A")
    git(folder, "commit", "-q", "-m", "seed")
    os.makedirs(f"{folder}/.shprd", exist_ok=True)
    open(f"{folder}/.shprd/config.toml", "w").write('[gates]\nworker = ["true"]\nintegration = ["true"]\n')
    os.makedirs(f"{home}/.config/shprd", exist_ok=True)
    open(f"{home}/.config/shprd/settings.toml", "w").write('version = 1\n\n[tasks]\nmerge = "auto"\n')
    shprd("run", "start", "--run-id", "r1", "--base", "main", "--integration", "shprd/r1/int")
    for tid, path in (("T1", ".github/workflows/deploy.yml"), ("T2", "AGENTS.md")):
        branch = f"feature/{tid.lower()}"
        git(folder, "checkout", "-q", "-b", branch, "main")
        open(f"{folder}/{path}", "w").write("changed by the task\n")
        git(folder, "add", "--", path)
        git(folder, "commit", "-q", "-m", f"{tid}: {path}")
        git(folder, "checkout", "-q", "main")
        git(folder, "worktree", "add", "-q", f"{folder}-wt/{tid}", branch)
        shprd("agent", "task", "add", "--id", tid, "--title", f"Change {os.path.basename(path)}", "--scope", "x.txt", "--acceptance", "it works")
        shprd("agent", "spawn", "--record-only", "--task", tid, "--attempt", "1", "--agent", f"w{tid}", "--worktree", f"{folder}-wt/{tid}", "--branch", branch)
        shprd("agent", "report", "--check", "tests|cargo test -p shop|0", "--task", tid, "--attempt", "1", "--status", "completed", "--summary", "done", "--changed", path, "--commit", git(folder, "rev-parse", branch))
        evp = f"{folder}/.shprd/events.jsonl"
        text = open(evp).read()
        seq = len(text.splitlines()) + 1
        line = '{"seq":%d,"at_ms":%d,"actor":{"type":"human"},"kind":"review_requested","task":"%s","attempt":1,"reviewer":"c1","degraded":false}' % (seq, 1_700_000_000_000 + seq, tid)
        open(evp, "w").write(text + line + "\n")
        shprd("agent", "gate", "pass", "--task", tid, "--attempt", "1", "--gate", "lint")
        try:
            shprd("agent", "review-verdict", "--task", tid, "--attempt", "1", actor="engine")
        except RuntimeError as err:
            # The packet folder is keyed by the repository; the refusal names where it looks.
            import re

            m = re.search(r"reading findings from (\S+)/findings\.json", str(err))
            assert m and m[1].startswith(home), str(err)
            os.makedirs(m[1], exist_ok=True)
            open(f"{m[1]}/findings.json", "w").write("[]")
            shprd("agent", "review-verdict", "--task", tid, "--attempt", "1", actor="engine")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--shprd", required=True)
    ap.add_argument("--mods", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--keep", action="store_true")
    args = ap.parse_args()
    binary = os.path.abspath(args.shprd)
    binary_dir = os.path.dirname(binary)
    mods = os.path.abspath(args.mods)
    out = os.path.abspath(args.out)
    os.makedirs(out, exist_ok=True)
    base = tempfile.mkdtemp(prefix="shpe2e-", dir="/private/tmp")
    sc.CURRENT_BASE = base
    env = PrivateEnv(base)
    for d in [env.app, env.shprd_home, *env.dirs.values()]:
        os.makedirs(d, exist_ok=True)
    make_home(env)
    rc.tools(f"{base}/tools")
    # A fresh app home with the first-run screens answered: nothing of the person's is copied.
    e0 = env.env(binary_dir)
    r = subprocess.run([f"{mods}/bin/gate-env", "--export"], env={**e0, "HERDR_APP_HOME": env.app}, capture_output=True, text=True)
    sc.say("gate-env: " + (r.stdout.strip() or r.stderr.strip())[-120:])
    import json

    shared_path = f"{env.app}/shared.json"
    shared = json.load(open(shared_path)) if os.path.exists(shared_path) else {}
    shared["layout"] = "shprd"
    json.dump(shared, open(shared_path, "w"))
    e = env.env(binary_dir)
    r = sc.run([binary, "install", "herdr-desktop", "--from", mods, "--app-home", env.app], e, timeout=60)
    sc.say("install: " + (r.stdout.strip() or r.stderr.strip())[-200:])
    folder = f"{base}/proj/shop"
    seed(binary, folder, env.shprd_home, e)
    e = sc.start_window(env, binary_dir)
    if not e:
        sc.say("window did not start")
        sc.teardown(env, binary_dir, args.keep)
        return 1
    ok = False
    try:
        pids = rc.window_pid(env.window.pid)
        sc.app_do(e, "layout.switch", name="shprd")
        time.sleep(3)
        sc.app_do(e, "space.new", folder=folder, name="shop")
        sc.wait_for(lambda: sc.service(e), "service up", 90)
        sc.wait_for(lambda: (lambda st: st if len(st.get("tasks", [])) >= 2 else None)(sc.api(e, "GET", "/api/state", folder)), "T1,T2 on the board", 90, 2.0)
        # The coordinator and every terminal run a stand-in, never a real agent.
        ps = subprocess.run(["ps", "-axo", "pid,command"], capture_output=True, text=True).stdout
        real = [ln for ln in ps.splitlines() if env.base in ln and any(f"/{n} " in ln or ln.endswith(f"/{n}") for n in HARNESSES) and env.standins not in ln]
        assert not real, f"a real agent CLI is running: {real}"
        sc.run(["herdr-app", "do", "layout.select", "--stack", "tasks", "--child", "tasks-list"], e, timeout=20)
        time.sleep(5)

        def click(px, size, what):
            sent = rc.click_px(pids, px, size, log=sc.say, mode="--hid")
            sc.say(f"click on {what}: {'sent' if sent else 'REFUSED'}")
            return sent

        def tasks():
            return {t["id"]: t for t in sc.api(e, "GET", "/api/state", folder)["tasks"]}

        def moved(tid):
            x = tasks()[tid]
            return x if x["derived"]["status"] in ("merging", "done") or x["status"] == "integrated" else None

        def open_dialog(tid, tag):
            p = sc.shot(e, out, f"tasks-{tid}-{tag}")
            px, size = row_action(p, tid, "Accept")
            if not px:
                px, size = row_action(p, tid, "Review")
            assert px, f"no pill on {tid}'s row"
            for attempt in range(3):
                click(px, size, f"{tid} row pill (try {attempt + 1})")
                time.sleep(3)
                p = sc.shot(e, out, f"dialog-{tid}-{tag}")
                apx, size = dialog_accept(p)
                if apx:
                    return apx, size
            raise AssertionError("no Accept button on the card")

        # 1. The Tasks pane: T1 and T2 waiting for the person; the card's words, as the service has them.
        sc.shot(e, out, "1-decision-card")
        needs = [n for n in (sc.api(e, "GET", "/api/state", folder) or {}).get("needs", []) or []]
        sc.say(f"decision card words: {[n.get('body') for n in needs if isinstance(n, dict)][:2]}")
        for tid in ("T1", "T2"):
            sc.say(f"{tid} reason: {tasks()[tid]['derived'].get('reason')}")

        # 2. No password yet: Accept on T1 is refused, and the popup shows one line and Open Settings.
        apx, size = open_dialog("T1", "first")
        sc.shot(e, out, "2a-accept-popup-protected-path")
        click(apx, size, "T1 Accept (no password yet)")
        time.sleep(4)
        p = sc.shot(e, out, "2b-popup-settings-line")
        ws, size = rc.words(p)
        words = [w[4] for w in ws]
        sc.say(f"popup words after the refused Accept: {words[-40:]}")
        assert "Settings" in " ".join(words), "the popup names Settings"
        assert not any(w.lower().strip(".,") in ("browser", "web", "forge") for w in words if w), "no web, browser or forge"
        assert tasks()["T1"]["status"] != "integrated", "nothing landed"

        # 3. Open Settings from the popup: Settings > Remote, the Login password row.
        op = rc.find(p, "Open", nth=-1)
        assert op, "no Open Settings button in the popup"
        click(op, size, "Open Settings")
        time.sleep(4)
        p = sc.shot(e, out, "3a-settings-from-popup")
        if not rc.find(p, "Tunnel"):
            rx = rc.find(p, "Remote")
            if rx:
                click(rx, size, "Settings > Remote")
                time.sleep(3)
            p = sc.shot(e, out, "3a-settings-from-popup")
        # The Remote page reads the service first ("Reading the login password…"): wait for the row.
        def row_up():
            q = sc.shot(e, out, "3a-settings-from-popup")
            return q if rc.find(q, "New") else None

        p = sc.wait_for(row_up, "the Login password row", 120, 3.0)
        ws, size = rc.words(p)
        px1 = rc.find(p, "New")  # the "New password" label; its masked box sits just below it
        assert px1, "no first password box on the Login password row"
        click((px1[0], px1[1] + 28), size, "first password box")
        rc.type_text(pids, PASSWORD, log=sc.say)
        p = sc.shot(e, out, "3b-settings-typed-first")
        ag = rc.find(p, "again")
        assert ag, "no second password box on the Login password row"
        click((ag[0], ag[1] + 28), size, "second password box")
        rc.type_text(pids, PASSWORD, log=sc.say)
        p = sc.shot(e, out, "3c-settings-set-both-masked")
        st = rc.find(p, "Set", nth=-1)  # the button, below the row title "Set one"
        assert st, "no Set button"
        click(st, size, "Set")
        # A debug build hashes slowly (argon2): wait for the service to say it is set.
        sc.wait_for(lambda: (sc.api(e, "GET", "/api/password", folder) or {}).get("set"), "the password is set", 300, 3.0)
        time.sleep(4)
        p = sc.shot(e, out, "3d-settings-set")
        # The service names its key file in service.json (the path only), as the mods read it.
        record = json.load(open(f"{e['XDG_STATE_HOME']}/shprd/service.json"))
        key_file = record.get("user_key") or ""
        assert key_file.endswith("/.config/shprd/user.key") and key_file.startswith(base), f"service.json names {key_file!r}"
        assert sc.wait_for(lambda: os.path.exists(key_file), "the user key is written in the shprd config", 60, 1.0), "no user key file"
        assert "user_key\": \"" not in open(key_file).read() and open(key_file).read().strip() not in json.dumps(record), "the key is never in service.json"
        mode = os.stat(key_file).st_mode & 0o777
        sc.say(f"user key file: {key_file} mode {oct(mode)}")
        assert mode == 0o600, f"the user key file is {oct(mode)}"
        assert not key_file.startswith(folder), "the key is never under the repository"

        # 4. Restart the desktop: the window goes and comes back; nothing is kept in a mod's memory.
        sc.stop_window(env)
        sc.say("desktop stopped")
        time.sleep(3)
        e = sc.start_window(env, binary_dir)
        assert e, "the window came back"
        pids = rc.window_pid(env.window.pid)
        sc.app_do(e, "layout.switch", name="shprd")
        time.sleep(3)
        if not sc.service(e):
            sc.app_do(e, "space.new", folder=folder, name="shop")
        sc.wait_for(lambda: sc.service(e), "service up after the restart", 120)
        sc.wait_for(lambda: (lambda st: st if len(st.get("tasks", [])) >= 2 else None)(sc.api(e, "GET", "/api/state", folder)), "T1,T2 on the board again", 90, 2.0)
        sc.run(["herdr-app", "do", "layout.select", "--stack", "tasks", "--child", "tasks-list"], e, timeout=20)
        time.sleep(5)
        sc.shot(e, out, "4-after-restart")

        # 5. T1 again, after the restart: the card's Accept goes straight through, no prompt.
        after = None
        for attempt in range(3):  # the first click after a window comes up may only focus it
            apx, size = open_dialog("T1", f"after-restart-{attempt + 1}")
            sc.shot(e, out, "5a-t1-popup-after-restart")
            click(apx, size, f"T1 Accept (after restart, try {attempt + 1})")
            try:
                after = sc.wait_for(lambda: moved("T1"), "T1 merging or done", 60, 2.0)
            except Exception:
                after = None
            if after:
                break
        sc.shot(e, out, "5b-t1-landed-after-restart")
        sc.say(f"T1 after: {after and after['derived']}")
        # 6. T2: its card from the row, then one press of Accept in it; no password asked.
        sc.run(["herdr-app", "do", "layout.select", "--stack", "tasks", "--child", "tasks-list"], e, timeout=20)
        time.sleep(3)
        apx, size = open_dialog("T2", "set")
        sc.shot(e, out, "6a-t2-card-no-prompt")
        after2 = None
        for attempt in range(3):
            click(apx, size, f"T2 Accept (try {attempt + 1})")
            try:
                after2 = sc.wait_for(lambda: moved("T2"), "T2 merging or done", 60, 2.0)
            except Exception:
                after2 = None
            if after2:
                break
        sc.shot(e, out, "6-t2-landed-no-prompt")
        sc.say(f"T2 after: {after2 and after2['derived']}")
        # No browser was opened by any of it.
        ps = subprocess.run(["ps", "-axo", "command"], capture_output=True, text=True).stdout
        browsers = [ln for ln in ps.splitlines() if env.base in ln and any(b in ln for b in ("Safari", "Chrome", "firefox", "/usr/bin/open"))]
        assert not browsers, f"a browser was opened: {browsers}"
        ok = bool(after and after2)
    finally:
        left = sc.teardown(env, binary_dir, args.keep)
        sc.say(f"torn down; processes left: {left}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
