// Unit tests for the footer's service row: how it starts `shprd serve`, and why
// it must be `hc run --bg` rather than the app's own `exec`.
//
//   node --import ./test/boot.mjs --test test/
//   bun test --preload ./test/boot-bun.mjs test/
//
// The claim under test is the one that matters: the start must not be a bounded
// `machine.exec`, because that is documented "everything it starts dies with it"
// (M7ef §2.3). `hc run --bg` starts a herdr-core terminal and answers at once,
// so the server outlives the call. `test/stub-herdr.js` records every `hc` call;
// nothing here needs a Herdr window, a core or a service.

import test from "node:test";
import assert from "node:assert/strict";

import * as herdr from "herdr";
import Chrome from "../mods/shprd-chrome/main.js";
import { SEND_PROBLEM, SERVICE_TERMINAL, terminalName } from "../mods/shprd-chrome/lib/client.js";

/** A context that answers `cx.sleep`, `cx.notify` and `cx.timer`. */
function context() {
  const after = [];
  const every = [];
  return {
    cx: {
      sleep: async () => {},
      notify: () => {},
      timer: {
        every: (ms, fn) => {
          every.push({ ms, fn });
          return { cancel: () => {} };
        },
        after: (ms, fn) => {
          after.push({ ms, fn });
          return { cancel: () => {} };
        },
      },
      spawn: () => ({ cancel: () => {} }),
    },
    after,
    every,
  };
}

/** What the app's `exec` answers: a login shell with `shprd` in cargo's bin, `test -x` yes for it only. */
function shell(bin = "/Users/me/.cargo/bin/shprd") {
  return async (command, args) => {
    if (command === "/bin/zsh") {
      // a banner in the rc files comes first; the markers still parse.
      return { code: 0, stdout: `neofetch banner\n\n@@PATH@@/Users/me/.cargo/bin:/usr/bin@@\n@@BIN@@${bin}@@\n`, stderr: "" };
    }
    if (command === "test") return { code: args[1] === bin ? 0 : 1, stdout: "", stderr: "" };
    return { code: 0, stdout: "", stderr: "" };
  };
}

/** A footer whose first look found nothing, so the start row is live. */
async function footer() {
  herdr.reset();
  herdr.setHome("/home/ana");
  herdr.setSpaces([{ id: "s1", active: true, folder: "/repo/demo" }]);
  herdr.setExec(shell());
  const run = context();
  const view = new Chrome();
  view.cx = run.cx;
  view.service = null;
  view.folder = "/repo/demo";
  return { view, ...run };
}

test("the start is hc run --bg, never the app's bounded exec", async () => {
  const { view } = await footer();
  await view.start();

  const run = herdr.HC_CALLS.find((args) => args[0] === "run");
  assert.ok(run, "a terminal was started");
  // `--bg` is the whole point: `hc run` without it waits on the program, and the
  // app's `exec` would kill it when the call ends.
  assert.ok(run.includes("--bg"), `the start asks the core to come back: ${run}`);
  assert.ok(run.includes("--keep"), "a lost program leaves a shell, not a restart");
  assert.ok(run.includes("--no-parent"), "the service is nobody's child");
  const name = run[run.indexOf("--name") + 1];
  assert.equal(name, SERVICE_TERMINAL, "one terminal for the one service");
  assert.match(name, /^[a-z0-9_-]{1,32}$/, "a name hc accepts");
  assert.equal(
    run[run.indexOf("--cwd") + 1],
    "/home/ana/.local/state/shprd",
    "its folder is its own state directory, never a repository",
  );
  // herdr-core's PATH lacks ~/.cargo/bin (SHPR-72): the program is named by its
  // path and carries the login shell's PATH, never a bare `shprd`.
  const after = run.slice(run.indexOf("--") + 1);
  assert.equal(after[0], "/usr/bin/env");
  assert.match(after[1], /^PATH=\/Users\/me\/\.cargo\/bin:/);
  assert.deepEqual(after.slice(2), ["/Users/me/.cargo/bin/shprd", "serve"]);
  // A kept terminal that outlived its service holds the name: it is ended first.
  assert.deepEqual(herdr.HC_CALLS[0], ["kill", name]);
});

test("the terminals an earlier version named per repository stay apart (they are ended once)", () => {
  assert.notEqual(terminalName("/work/shop"), terminalName("/work/scratchpad"));
  assert.notEqual(terminalName("/work/shop"), terminalName("/other/shop"));
  assert.equal(terminalName("/work/shop/"), terminalName("/work/shop"));
});

test("a start that fails says why, in the row, and does not retry every look", async () => {
  const { view } = await footer();
  herdr.setHc(async (args) =>
    args[0] === "run" ? { code: 1, stdout: "", stderr: "no such folder: /repo/demo\nmore text" } : { code: 0, stdout: "", stderr: "" },
  );
  await view.start();
  assert.equal(view.failure, "no such folder: /repo/demo", "the first line, not the stack");
  assert.equal(view.service, null);
  assert.equal(herdr.shared("service.status").phase, "failed");
  assert.equal(herdr.shared("service.status").reason, "no such folder: /repo/demo", "the bar's chip reads it");

  // The next look inside the retry window starts nothing.
  const before = herdr.HC_CALLS.length;
  await view.check(view.cx);
  assert.equal(herdr.HC_CALLS.length, before, "a failed repository waits before it is tried again");
});

test("a service that dies at once is explained by what it said", async () => {
  const { view } = await footer();
  herdr.setHc(async (args) =>
    args[0] === "read"
      ? { code: 0, stdout: "starting\nError: a shprd service is already running for /repo/demo\n", stderr: "" }
      : { code: 0, stdout: "", stderr: "" },
  );
  await view.start();
  assert.equal(view.failure, "a shprd service is already running for /repo/demo");
});

test("SHPR-70: a folder that is not a git repository is served all the same", async () => {
  // The service makes the repository at the person's first chat message; the
  // footer never refuses a folder, and never makes one by showing it.
  const { view } = await footer();
  const base = shell();
  herdr.setExec(async (command, args, options) =>
    command === "git" ? { code: 128, stdout: "", stderr: "fatal: not a git repository" } : base(command, args, options),
  );
  await view.start();
  assert.ok(herdr.HC_CALLS.some((args) => args[0] === "run"), "the service was started for it");
  assert.ok(!String(view.failure ?? "").includes("not a git repository"), `no refusal: ${view.failure}`);
});


test("a window with no service starts the one by itself; an up service is left alone", async () => {
  const { view } = await footer();
  await view.check(view.cx);
  assert.ok(herdr.HC_CALLS.some((args) => args[0] === "run"), `loading the layout starts the service: ${view.failure}`);

  const second = await footer();
  second.view.service = null;
  second.view.starting = true;
  const calls = herdr.HC_CALLS.length;
  await second.view.check(second.view.cx);
  assert.equal(herdr.HC_CALLS.length, calls, "no second start while one is starting");
});

test("the service starts with no space shown: it is not tied to one", async () => {
  const { view } = await footer();
  herdr.setSpaces([]);
  await view.check(view.cx);
  assert.ok(herdr.HC_CALLS.some((args) => args[0] === "run"), "started");
});

test("switching spaces starts nothing and only changes the repository the row names", async () => {
  const { view } = await footer();
  view.service = { base: "http://127.0.0.1:7001", dir: "/s", record: { id: "x", port: 7001 }, token: "t" };
  herdr.setSpaces([
    { id: "s1", active: false, folder: "/repo/demo" },
    { id: "s2", active: true, folder: "/repo/other" },
  ]);
  view.folder = "/repo/other";
  const calls = herdr.HC_CALLS.length;
  view.publish();
  assert.equal(herdr.shared("service.status").repo, "other");
  view.folder = "/repo/demo";
  view.publish();
  assert.equal(herdr.shared("service.status").repo, "demo");
  assert.equal(herdr.HC_CALLS.length, calls, "no start, no kill");
});

test("the footer tells the service every space's folder, once per change", async () => {
  const { view } = await footer();
  view.service = { base: "http://127.0.0.1:7001", dir: "/s", record: { id: "x", port: 7001 }, token: "t" };
  herdr.setSpaces([
    { id: "s1", active: true, folder: "/repo/demo" },
    { id: "s2", active: false, folder: "/repo/other/" },
    { id: "s3", active: false, folder: "/repo/demo" },
  ]);
  const sent = [];
  const real = globalThis.fetch;
  globalThis.fetch = async (url, init) => {
    sent.push({ url, init });
    return { ok: true, status: 200, text: async () => "{}", json: async () => ({}) };
  };
  try {
    await view.sync();
  } finally {
    globalThis.fetch = real;
  }
  assert.equal(sent.length, 1);
  assert.equal(sent[0].init.method, "PUT");
  assert.ok(sent[0].url.endsWith("/api/repos"));
  assert.deepEqual(JSON.parse(sent[0].init.body), { folders: ["/repo/demo", "/repo/other"] });
});

test("a start that the core is already serving is not run twice", async () => {
  const { view } = await footer();
  view.starting = true;
  await view.start();
  assert.equal(herdr.HC_CALLS.length, 0, "a second click while starting does nothing");
});

// -- the footer's rows -----------------------------------------------------

test("the footer's rows are the app's settings, shprd's own, and Add machine", async () => {
  const { view } = await footer();
  const actions = view.actions(herdr.theme());
  assert.deepEqual(
    actions.map((action) => action.id),
    ["settings", "shprd", "machine"],
    "Shepherdr's three rows: Add machine is back where the service row was",
  );
  assert.equal(actions[2].word, "Add machine");
  actions[2].onClick();
  assert.deepEqual(herdr.RUNS.at(-1), { name: "mod.open", args: { name: "machine-add" } });
});

test("a space on another machine is never sent to the service as a repository", async () => {
  const { view } = await footer();
  view.service = { base: "http://127.0.0.1:7001", dir: "/s", record: { id: "x", port: 7001 }, token: "t" };
  herdr.setSpaces([
    { id: "s1", active: false, folder: "/repo/demo", machine: null },
    { id: "s2", active: true, folder: "/home/other/repo", machine: "box" },
  ]);
  const sent = [];
  const real = globalThis.fetch;
  globalThis.fetch = async (url, init) => {
    sent.push({ url, init });
    return { ok: true, status: 200, text: async () => "{}", json: async () => ({}) };
  };
  try {
    await view.sync();
  } finally {
    globalThis.fetch = real;
  }
  assert.deepEqual(JSON.parse(sent[0].init.body), { folders: ["/repo/demo"] });
});

test("the shprd row opens the settings window over the layout, not a panel tab", async () => {
  const { view } = await footer();
  const row = view.actions(herdr.theme()).find((action) => action.id === "shprd");
  row.onClick();

  assert.equal(herdr.OVERLAYS.length, 1, "one overlay");
  const overlay = herdr.OVERLAYS[0];
  // Shepherdr's own `openSettings()`: a dialog of the settings mod, most of the
  // window's height, with the frame left to the mod.
  assert.equal(overlay.mod, "shprd-settings");
  assert.equal(overlay.kind, "dialog");
  assert.equal(overlay.frame, "none");
  assert.equal(overlay.width, 860);
  assert.equal(overlay.height, 0.92);
  assert.equal(overlay.props.page, undefined, "no page asked for: the window opens on Agents");
  // Nothing was asked of the side panel: the settings are a window now.
  assert.deepEqual(
    herdr.RUNS.filter((call) => call.name.startsWith("layout.")),
    [],
  );
});

test("the app's own settings row is still the app's", async () => {
  const { view } = await footer();
  const row = view.actions(herdr.theme()).find((action) => action.id === "settings");
  row.onClick();
  assert.deepEqual(herdr.RUNS, [{ name: "app.settings", args: undefined }]);
  assert.deepEqual(herdr.OVERLAYS, [], "and opens no overlay of ours");
});

test("a record whose process is alive is never killed or restarted", async () => {
  const { view } = await footer();
  herdr.setHome("/home/ana");
  herdr.putFile("/home/ana/.local/state/shprd/service.json", JSON.stringify({ port: 7001, id: "x", pid: 4242, root: "/repo/demo" }));
  herdr.setExec(async (command, args) => (command === "kill" ? { code: 0, stdout: "", stderr: "" } : { code: 0, stdout: "", stderr: "" }));
  await view.start();
  assert.equal(herdr.HC_CALLS.length, 0, "a busy service is left alone");
  assert.equal(view.failure, null);
});

test("a shprd that is nowhere is said in one plain sentence, and nothing is started", async () => {
  const { view } = await footer();
  herdr.setExec(async () => ({ code: 1, stdout: "", stderr: "" }));
  await view.start();
  assert.match(view.failure, /^shprd isn't installed where Herdr can find it \(looked in /);
  assert.ok(!herdr.HC_CALLS.some((args) => args[0] === "run"), "no terminal was started");
  assert.equal(herdr.shared("service.status").phase, "failed");
});

test("hc's JSON spawn error reads as a sentence, not as JSON", async () => {
  const { view } = await footer();
  herdr.setHc(async (args) =>
    args[0] === "run"
      ? { code: 1, stdout: "", stderr: JSON.stringify({ error: { hint: "check the program name and cwd", kind: "spawn_failed", message: 'cannot start "shprd": No such file or directory (os error 2)' } }) }
      : { code: 0, stdout: "", stderr: "" },
  );
  await view.start();
  assert.equal(view.failure, "shprd isn't installed where Herdr can find it");
});

test("a look that throws shows a reason in the footer, never silence", async () => {
  const { view } = await footer();
  view.service = { record: { port: 1 } };
  view.inspect = async () => {
    throw new Error("the list broke");
  };
  await view.check(view.cx);
  assert.equal(view.failure, "the list broke");
  assert.equal(view.service, null, "a stale service is not shown as up");
  assert.equal(herdr.shared("service.status").phase, "failed");
});

const STATE = "/home/ana/.local/state/shprd";

/** A footer that last saw a service, whose next look misses (the health answer never comes). */
async function missedLook({ pid = 4242, alive = true } = {}) {
  const { view } = await footer();
  herdr.putFile(`${STATE}/service.json`, JSON.stringify({ port: 7001, id: "x", pid, root: "/repo/demo" }));
  herdr.putFile(`${STATE}/token`, "t");
  herdr.setExec(async (command) =>
    command === "kill" ? { code: alive ? 0 : 1, stdout: "", stderr: "" } : { code: 0, stdout: "", stderr: "" },
  );
  globalThis.fetch = async () => {
    throw new Error("a slow look");
  };
  return view;
}

test("a missed look while the pid is alive keeps showing up, and starts or kills nothing", async () => {
  const view = await missedLook();
  const was = { record: { id: "x", port: 7001 }, base: "http://127.0.0.1:7001", token: "t", dir: STATE };
  view.service = was;
  view.synced = "x";
  await view.inspect(view.cx);
  assert.equal(view.service, was, "the service it had is still shown");
  assert.equal(herdr.shared("service.status").phase, "up");
  assert.equal(herdr.HC_CALLS.length, 0, "no kill, no start");
});

test("a window that never saw the service says reconnecting while its pid is alive, never Starting", async () => {
  const view = await missedLook();
  await view.inspect(view.cx);
  assert.equal(herdr.shared("service.status").phase, "reconnecting");
  assert.equal(herdr.HC_CALLS.length, 0);
});

test("a probe that cannot run does not make a service dead", async () => {
  const view = await missedLook();
  herdr.setExec(async () => {
    throw new Error("exec is slow");
  });
  await view.inspect(view.cx);
  assert.equal(herdr.HC_CALLS.length, 0);
});

test("a dead pid starts a new service", async () => {
  const view = await missedLook({ alive: false });
  herdr.setExec(async (command, args) => {
    if (command === "kill") return { code: 1, stdout: "", stderr: "" };
    return shell()(command, args);
  });
  await view.inspect(view.cx);
  assert.ok(herdr.HC_CALLS.some((args) => args[0] === "run"), "the footer starts one");
});

test("while a service restart is replacing the service the footer starts nothing", async () => {
  const view = await missedLook({ alive: false });
  herdr.putFile(`${STATE}/restarting`, String(Math.floor(Date.now() / 1000)));
  await view.inspect(view.cx);
  assert.equal(herdr.HC_CALLS.length, 0, "the helper starts it");
  assert.equal(herdr.shared("service.status").phase, "reconnecting");
  // A mark that was left behind long ago does not hold the footer back.
  herdr.putFile(`${STATE}/restarting`, String(Math.floor(Date.now() / 1000) - 3600));
  herdr.setExec(async (command, args) => (command === "kill" ? { code: 1, stdout: "", stderr: "" } : shell()(command, args)));
  await view.inspect(view.cx);
  assert.ok(herdr.HC_CALLS.some((args) => args[0] === "run"), "a stale mark is ignored");
});

test("ND24: a restart mark older than a minute no longer holds the footer's start back", async () => {
  const view = await missedLook({ alive: false });
  herdr.putFile(`${STATE}/restarting`, String(Math.floor(Date.now() / 1000) - 90));
  herdr.setExec(async (command, args) => (command === "kill" ? { code: 1, stdout: "", stderr: "" } : shell()(command, args)));
  await view.inspect(view.cx);
  assert.ok(herdr.HC_CALLS.some((args) => args[0] === "run"), "a new service that never came up does not hold it for 150 s");
});

// -- the bottom bar's service chip -------------------------------------------

test("the bottom bar's chip reads 'shprd · up' or red 'shprd · down', and the run sits at the right", async () => {
  const { default: Status } = await import("../mods/shprd-status/main.js");
  const { record, walk } = await import("./stub-gpui.js");
  herdr.reset();
  herdr.setSpaces([{ id: "s1", active: true, folder: "/repo/demo", branch: "feat/x" }]);
  const texts = (root) => walk(root).flatMap((node) => node.kids.filter((kid) => typeof kid === "string"));
  record(true);
  try {
    const bar = new Status();
    bar.cx = context().cx;
    bar.state = null;
    bar.service = { record: { port: 1 } };
    let words = texts(bar.render());
    bar.state = { run: { id: "m12b" }, tasks: [{ id: "T1", status: "ready" }] };
    const ordered = texts(bar.render());
    const at = (w) => ordered.findIndex((x) => String(x).startsWith(w));
    assert.ok(at("This computer") < at("shprd · up") && at("shprd · up") < at("run m12b") && at("run m12b") < at("feat/x"), `order: ${ordered}`);
    bar.state = null;
    assert.ok(words.includes("shprd · up"), `up: ${words}`);
    assert.ok(!words.some((w) => w.endsWith("· shprd")), "no trailing repo name");
    assert.ok(walk(bar.render()).some((node) => node.idv === "status-service"));
    assert.ok(JSON.stringify(walk(bar.render())).includes("plug.svg"), "the chip wears the plug icon");
    bar.service = null;
    bar.failure = null;
    words = texts(bar.render());
    assert.ok(words.includes("shprd · down"), `down: ${words}`);
    assert.ok(words.includes("This computer"));
    assert.ok(words.indexOf("This computer") < words.indexOf("shprd · down") && words.indexOf("shprd · down") < words.indexOf("feat/x"), "chip after the machine, branch after the chip");
    // Herdr names no branch: the bar reads the repository's HEAD itself.
    herdr.setSpaces([{ id: "s1", active: true, folder: "/repo/demo" }]);
    herdr.putFile("/repo/demo/.git/HEAD", "ref: refs/heads/feat/head\n");
    await bar.readBranch();
    assert.equal(bar.branch, "feat/head");
    assert.ok(texts(bar.render()).includes("feat/head"), "branch from HEAD shows");
  } finally {
    record(false);
  }
});

test("gitBranch reads HEAD in a folder, a parent, a worktree's .git file, and a detached head", async () => {
  const { gitBranch } = await import("../mods/lib/client.js");
  const files = {
    "/r/.git/HEAD": "ref: refs/heads/main\n",
    "/w/.git": "gitdir: /r/.git/worktrees/w\n",
    "/r/.git/worktrees/w/HEAD": "ref: refs/heads/shprd/x\n",
    "/d/.git/HEAD": "0123456789abcdef0123456789abcdef01234567\n",
  };
  const read = async (path) => (path in files ? files[path] : Promise.reject(new Error("no")));
  assert.equal(await gitBranch("/r", read), "main");
  assert.equal(await gitBranch("/r/sub/dir", read), "main");
  assert.equal(await gitBranch("/w", read), "shprd/x");
  assert.equal(await gitBranch("/d", read), "0123456");
  assert.equal(await gitBranch("/none", read), null);
});

test("the tab bar's paint sweeps no tab and puts back no panel: its own beat does (D19)", async () => {
  const { default: Tabs } = await import("../mods/shprd-tabs/main.js");
  herdr.reset();
  herdr.setSpaces([{ id: "s1", active: true, folder: "/repo/demo", tabs: [{ id: "t1", name: "zsh", active: true, panes: 1 }] }]);
  const bar = new Tabs();
  bar.cx = context().cx;
  bar.state = null;
  bar.settings = null;
  bar.icons = {};
  const calls = [];
  bar.syncPanel = () => calls.push("syncPanel");
  const before = herdr.HC_CALLS.length;
  bar.render();
  bar.render();
  assert.deepEqual(calls, [], "render does not sync the panel");
  assert.equal(herdr.HC_CALLS.length, before, "render runs no command");
  bar.look();
  assert.deepEqual(calls, ["syncPanel"], "the beat's look does");
});

test("the tab bar follows a switch of space: it draws the shown repository's board and keys its feed on it (ND19)", async () => {
  const { default: Tabs } = await import("../mods/shprd-tabs/main.js");
  const { feedBeat } = await import("../mods/lib/feed.js");
  herdr.reset();
  const space = (id, folder, active) => ({ id, active, folder, tabs: [{ id: `${id}t`, name: "zsh", active: true, panes: 1 }] });
  herdr.setSpaces([space("a", "/repo/a", true), space("b", "/repo/b", false)]);
  const bar = new Tabs();
  const ctx = context();
  bar.init({}, ctx.cx);
  const boardA = { version: "a1", tasks: [{ id: "A1", status: "needs_you" }] };
  const boardB = { version: "b1", tasks: [{ id: "B1", status: "working" }] };
  bar.cache.set("/repo/a", boardA);
  bar.cache.set("/repo/b", boardB);
  bar.render();
  assert.equal(bar.state, boardA, "A is shown");
  herdr.setSpaces([space("a", "/repo/a", false), space("b", "/repo/b", true)]);
  bar.refresh = () => {};
  for (const timer of ctx.every) timer.fn(ctx.cx);
  assert.equal(bar.state, boardB, "one beat after the switch the bar draws B, not A's board for up to 30 s");
  const seen = [];
  feedBeat(bar, ctx.cx, { get: () => ({ sid: "s", boards: { "/repo/b": { v: "b2" } } }), now: 1_000, sweep: false });
  assert.equal(bar.feedSeen.split("|")[1], "/repo/b", "the feed token is read for B");
  void seen;
});

test("ND24: a look hung past its deadline does not hold the footer for good", async () => {
  const view = await missedLook({ alive: false });
  view.looking = true;
  view.lookAt = Date.now() - 60_000;
  herdr.putFile(`${STATE}/restarting`, String(Math.floor(Date.now() / 1000) - 3600));
  herdr.setExec(async (command, args) => (command === "kill" ? { code: 1, stdout: "", stderr: "" } : shell()(command, args)));
  await view.inspect(view.cx);
  assert.ok(herdr.HC_CALLS.some((args) => args[0] === "run"), "a new look ran");
  assert.equal(view.looking, false);
});
