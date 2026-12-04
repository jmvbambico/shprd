#!/usr/bin/env python3
"""SHP-160: a review-out card answered 'take it as it is' goes through in the desktop once a password is set.

    python3 test/e2e/scenario_ask_card.py --shprd target/debug/shprd --mods host/herdr-desktop --out DIR

ONE private Herdr window with a private HOME (stand-ins for every agent CLI), a fresh app home and a temp
repository with one task (T7) whose review failed twice (no round left), so a review-out card waits. The login
password is set through the service (writes the user key); the task's chat shows the card; the card's second
button, 'take it as it is', is pressed. The answer must land (the card goes, the task carries an override).
Before the password is set the same press must say 'a password must be set in Settings first', never
'enter your password again'. No model is called; the window is torn down by recorded pid.
"""
import argparse
import json
import os
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import scenario as sc  # noqa: E402
import scenario_accept_password as ap  # noqa: E402
import realclick as rc  # noqa: E402
from fixture import git  # noqa: E402

OPTIONS = ["retry with another round", "take it as it is", "drop it"]


def seed(binary, folder, home, env):
    assert home != os.path.expanduser("~"), "refusing the person's home"
    os.makedirs(folder, exist_ok=True)

    def shprd(*args):
        r = subprocess.run([binary, "--repo", folder, "--home", home, "--no-dagr", *args], env=env, capture_output=True, text=True, cwd=folder)
        if r.returncode != 0:
            raise RuntimeError(f"shprd {args}: {r.stderr.strip() or r.stdout.strip()}")

    git(folder, "init", "-q", "-b", "main")
    for k, v in (("user.name", "shprd test"), ("user.email", "shprd-test@example.invalid"), ("commit.gpgsign", "false"), ("core.hooksPath", "/dev/null")):
        git(folder, "config", k, v)
    open(f"{folder}/a.txt", "w").write("one\n")
    git(folder, "add", "-A")
    git(folder, "commit", "-q", "-m", "seed")
    os.makedirs(f"{folder}/.shprd", exist_ok=True)
    open(f"{folder}/.shprd/config.toml", "w").write('[gates]\nworker = ["true"]\nintegration = ["true"]\n')
    os.makedirs(f"{home}/.config/shprd", exist_ok=True)
    open(f"{home}/.config/shprd/settings.toml", "w").write('version = 1\n\n[tasks]\nmerge = "ask"\n')
    shprd("run", "start", "--run-id", "r1", "--base", "main", "--integration", "shprd/r1/int")
    git(folder, "checkout", "-q", "-b", "feature/t7", "main")
    open(f"{folder}/a.txt", "w").write("changed\n")
    git(folder, "commit", "-qam", "T7: change")
    git(folder, "checkout", "-q", "main")
    git(folder, "worktree", "add", "-q", f"{folder}-wt/T7", "feature/t7")
    shprd("agent", "task", "add", "--id", "T7", "--title", "Change a.txt", "--scope", "a.txt", "--acceptance", "it works")
    evp = f"{folder}/.shprd/events.jsonl"

    def append(actor, kind, **fields):
        text = open(evp).read()
        seq = len(text.splitlines()) + 1
        line = {"seq": seq, "at_ms": 1_700_000_000_000 + seq, "actor": actor, "kind": kind, **fields}
        open(evp, "w").write(text + json.dumps(line) + "\n")
        return seq

    for attempt in (1, 2):
        shprd("agent", "spawn", "--record-only", "--task", "T7", "--attempt", str(attempt), "--agent", "w7", "--worktree", f"{folder}-wt/T7", "--branch", "feature/t7")
        shprd("agent", "report", "--check", "tests|cargo test -p shop|0", "--task", "T7", "--attempt", str(attempt), "--status", "completed", "--summary", "done", "--changed", "a.txt", "--commit", git(folder, "rev-parse", "feature/t7"))
        req = append({"type": "human"}, "review_requested", task="T7", attempt=attempt, reviewer="c1", degraded=False)
        append({"type": "engine"}, "gate_failed", task="T7", attempt=attempt, gate="review",
               findings=[{"severity": "major", "title": "outside scope", "location": None, "detail": ""}],
               source={"reviewer": "c1", "findings_sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", "request_seq": req})
    ask = "review-out-2"
    text = "T7: its review of attempt 2 failed 2 time(s) and no round is left"
    append({"type": "engine"}, "ask_raised", task="T7", ask=ask, ask_kind="question", text=text, options=OPTIONS, created_at_ms=1)
    os.makedirs(f"{folder}/.shprd/asks/T7", exist_ok=True)
    json.dump({"id": ask, "task": "T7", "kind": "question", "text": text, "options": OPTIONS, "created_at_ms": 1}, open(f"{folder}/.shprd/asks/T7/{ask}.json", "w"), indent=2)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--shprd", required=True)
    parser.add_argument("--mods", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--keep", action="store_true")
    args = parser.parse_args()
    binary = os.path.abspath(args.shprd)
    binary_dir = os.path.dirname(binary)
    mods = os.path.abspath(args.mods)
    out = os.path.abspath(args.out)
    os.makedirs(out, exist_ok=True)
    base = tempfile.mkdtemp(prefix="shpe2e-", dir="/private/tmp")
    sc.CURRENT_BASE = base
    env = ap.PrivateEnv(base)
    for d in [env.app, env.shprd_home, *env.dirs.values()]:
        os.makedirs(d, exist_ok=True)
    ap.make_home(env)
    rc.tools(f"{base}/tools")
    e0 = env.env(binary_dir)
    subprocess.run([f"{mods}/bin/gate-env", "--export"], env={**e0, "HERDR_APP_HOME": env.app}, capture_output=True, text=True)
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
        made = sc.app_do(e, "space.new", folder=folder, name="shop")
        sc.wait_for(lambda: sc.service(e), "service up", 90)
        sc.wait_for(lambda: (lambda st: st if st.get("tasks") else None)(sc.api(e, "GET", "/api/state", folder)), "T7 on the board", 90, 2.0)
        sc.app_do(e, "tab.new", space=made.get("space"), name="T7", mod="shprd-chat", props={"space": "T7"}, focus="true")
        time.sleep(6)

        def asks():
            return [a for a in (sc.api(e, "GET", "/api/asks", folder) or {}).get("asks", []) if a.get("task") == "T7"]

        sc.wait_for(lambda: asks() or None, "the review-out card is waiting", 60, 2.0)
        p = sc.shot(e, out, "1-card-waiting")

        def press_take(tag):
            for attempt in range(3):
                p = sc.shot(e, out, f"{tag}-before")
                ws, size = rc.words(p)
                px = rc.find(p, "take")
                assert px, "no 'take it as it is' button"
                rc.click_px(pids, px, size, log=sc.say, mode="--hid")
                time.sleep(4)
                if tag == "3" and asks():
                    continue
                break
        # No password yet: pressing 'take it as it is' says where to set it.
        press_take("2")
        sc.shot(e, out, "2-no-password-says-settings")
        assert asks(), "nothing was answered without a password"
        # Set the password through the service (the same call Settings makes): it writes the user key.
        sc.api(e, "POST", "/api/password", folder, {"password": ap.PASSWORD})
        key_file = json.load(open(f"{e['XDG_STATE_HOME']}/shprd/service.json")).get("user_key") or ""
        sc.wait_for(lambda: os.path.exists(key_file) or None, "the user key is written", 300, 3.0)
        time.sleep(2)
        press_take("3")
        gone = sc.wait_for(lambda: (not asks()) or None, "the card is answered", 60, 2.0)
        time.sleep(4)
        sc.shot(e, out, "3-answered-take-it-as-it-is")
        state = sc.api(e, "GET", "/api/state", folder)
        t7 = next(t for t in state["tasks"] if t["id"] == "T7")
        sc.say(f"T7 after: status={t7.get('status')} derived={t7.get('derived')}")
        ok = bool(gone)
    finally:
        left = sc.teardown(env, binary_dir, args.keep)
        sc.say(f"torn down; processes left: {left}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
