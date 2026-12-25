// Unit tests for the mod-to-service client: where it looks for a service, how it
// decides the service answering is the one the discovery file names, and how it
// follows the change file.
//
//   node --import ./test/boot.mjs --test test/          (node 22+)
//   bun test test/                                      (bun)
//
// `test/stub-herdr.js` stands in for the app's `herdr` module (its `home` and
// `readTextFile`), and every `fetch` here is a plain function: no window, no
// network, no service.

import test from "node:test";
import assert from "node:assert/strict";

import * as herdr from "herdr";
import {
  Client,
  attach,
  forgetRegistered,
  REPOS,
  sharedRepo,
  forgetWoken,
  WAKE_EVERY_MS,
  pendingDeadlines,
  singleFlight,
  ServiceError,
  baseUrl,
  changeFile,
  describe,
  discover,
  downNotice,
  forgetStateHome,
  normalizeFolder,
  repoName,
  probeStateDir,
  readServiceRecord,
  readToken,
  reason,
  serviceFile,
  stateDir,
  stateHome,
  tokenFile,
} from "../mods/lib/client.js";
import {
  changeMatters,
  followChanges,
  parseChange,
  readChange,
  sameChange,
  settingsStamp,
} from "../mods/lib/watch.js";

/** A fake `fetch`: `routes` maps a URL path to `{status, body}` or a function. */
function fakeFetch(routes) {
  const calls = [];
  const doFetch = async (url, init = {}) => {
    calls.push({ url, init });
    const path = new URL(url).pathname;
    const route = routes[path] ?? routes["*"];
    const answer = typeof route === "function" ? route(url, init) : route;
    if (!answer) throw new Error(`no route for ${path}`);
    const status = answer.status ?? 200;
    const text = answer.body === undefined ? "" : JSON.stringify(answer.body);
    return {
      ok: status >= 200 && status < 300,
      status,
      json: async () => JSON.parse(text),
      text: async () => text,
    };
  };
  doFetch.calls = calls;
  return doFetch;
}

test.beforeEach(() => herdr.reset());

// -- where the state directory is ------------------------------------------

test("the state directory follows XDG, and falls back to the home", () => {
  assert.equal(
    stateDir("/home/ana", { state: "/var/state" }),
    "/var/state/shprd",
  );
  assert.equal(stateDir("/home/ana", {}), "/home/ana/.local/state/shprd");
  // An empty XDG_STATE_HOME is unset, which is what the specification says.
  assert.equal(stateDir("/home/ana", { state: "" }), "/home/ana/.local/state/shprd");
  assert.equal(stateDir("/home/ana"), "/home/ana/.local/state/shprd");
});

test("the three files live under the state directory", () => {
  const dir = "/state/shprd";
  assert.equal(serviceFile(dir), "/state/shprd/service.json");
  assert.equal(tokenFile(dir), "/state/shprd/token");
  assert.equal(changeFile(dir), "/state/shprd/changes");
});

// -- port discovery ---------------------------------------------------------

test("service.json is accepted only with a usable port and an id", async () => {
  const good = '{"port": 7788, "id": "abc", "pid": 12, "version": "0.1.0"}';
  assert.deepEqual(
    await readServiceRecord("/f", async () => good),
    { port: 7788, id: "abc", pid: 12, version: "0.1.0", root: "", userKey: "" },
  );
  // A service names where it keeps the user key (the path, never the key).
  assert.equal(
    (await readServiceRecord("/f", async () => '{"port": 7788, "id": "abc", "user_key": "/h/.config/shprd/user.key"}')).userKey,
    "/h/.config/shprd/user.key",
  );

  const read = (text) => async () => text;
  assert.equal(await readServiceRecord("/f", read("")), null, "empty");
  assert.equal(await readServiceRecord("/f", read("not json")), null, "not JSON");
  assert.equal(await readServiceRecord("/f", read('{"id": "abc"}')), null, "no port");
  assert.equal(
    await readServiceRecord("/f", read('{"port": 0, "id": "abc"}')),
    null,
    "port zero",
  );
  assert.equal(
    await readServiceRecord("/f", read('{"port": 70000, "id": "abc"}')),
    null,
    "port too large",
  );
  assert.equal(
    await readServiceRecord("/f", read('{"port": 7788}')),
    null,
    "no id",
  );
  assert.equal(
    await readServiceRecord("/f", async () => null),
    null,
    "a missing file",
  );
});

test("a token is trimmed, and an empty one is no token", async () => {
  assert.equal(await readToken("/t", async () => "  deadbeef\n"), "deadbeef");
  assert.equal(await readToken("/t", async () => "   \n"), null);
  assert.equal(await readToken("/t", async () => null), null);
});

test("the handshake refuses a service whose id is not the record's", async () => {
  const dir = stateDir("/home/ana", {});
  herdr.putFile(serviceFile(dir), '{"port": 7788, "id": "the-one"}');
  herdr.putFile(tokenFile(dir), "secret\n");

  // Another app holds the port and answers somebody else's health.
  const squatter = fakeFetch({
    "/api/health": { body: { ok: true, id: "somebody-else" } },
  });
  assert.equal(
    await discover({ dir, fetch: squatter }),
    null,
    "a squatter must not be taken for the service",
  );
  // And it was never given the token: only health was asked.
  assert.equal(squatter.calls.length, 1);
  assert.equal(squatter.calls[0].url, "http://127.0.0.1:7788/api/health");
});

test("a service that is not there answers nothing, and is not an error", async () => {
  const dir = stateDir("/home/ana", {});
  assert.equal(await discover({ dir, fetch: fakeFetch({}) }), null);
});

test("discovery answers the address, the token and the health", async () => {
  const dir = stateDir("/home/ana", {});
  herdr.putFile(serviceFile(dir), '{"port": 7788, "id": "abc", "pid": 1}');
  herdr.putFile(tokenFile(dir), "token-1\n");
  const doFetch = fakeFetch({
    "/api/health": { body: { ok: true, id: "abc", version: "0.0.0" } },
  });

  const found = await discover({ dir, fetch: doFetch });
  assert.equal(found.base, "http://127.0.0.1:7788");
  assert.equal(found.token, "token-1");
  assert.equal(found.record.port, 7788);
  assert.equal(found.health.id, "abc");
  // It read the record, then health, then the token — in that order, so the
  // token only goes out after the id matched.
  assert.deepEqual(herdr.READS, [serviceFile(dir), tokenFile(dir)]);
});

test("a record with no token beside it is no service", async () => {
  const dir = stateDir("/home/ana", {});
  herdr.putFile(serviceFile(dir), '{"port": 7788, "id": "abc"}');
  const doFetch = fakeFetch({
    "/api/health": { body: { ok: true, id: "abc" } },
  });
  assert.equal(await discover({ dir, fetch: doFetch }), null);
});

test("discovery is probed from the home when no directory is given", async () => {
  herdr.setHome("/home/ana");
  const dir = stateDir("/home/ana", {});
  herdr.putFile(serviceFile(dir), '{"port": 9000, "id": "abc"}');
  herdr.putFile(tokenFile(dir), "token-1");
  const doFetch = fakeFetch({ "/api/health": { body: { id: "abc" } } });
  const found = await discover({ fetch: doFetch });
  assert.equal(found.base, "http://127.0.0.1:9000");
  assert.equal(baseUrl({ port: 9000 }), "http://127.0.0.1:9000");
});

test("a mod with no environment asks the shell where the state directory is", async () => {
  // Inside Herdr a mod inherits nothing of the person's shell, so
  // `$XDG_STATE_HOME` is invisible to it even though `shprd serve` obeys it.
  // The probe is how the window finds a service whose state directory moved.
  forgetStateHome();
  const asked = [];
  const run = async (command, args) => {
    asked.push([command, ...(args ?? [])]);
    return { code: 0, stdout: '{"state":"/var/state"}\n', stderr: "" };
  };
  assert.deepEqual(await stateHome(run), { state: "/var/state" });
  assert.deepEqual(asked[0], ["sh", "-c", 'printf \'{"state":"%s"}\\n\' "${XDG_STATE_HOME:-}"']);

  // It is asked once, then kept for a while: a panel calls `discover` on every
  // tick, and a shell spawn per tick is not something to spend on a path.
  await stateHome(run);
  assert.equal(asked.length, 1, "the answer is cached");
  forgetStateHome();

  // And `discover` uses it, which is the whole point: the record is looked for
  // under what the shell said, not under the XDG default.
  herdr.putFile("/var/state/shprd/service.json", '{"port": 7788, "id": "abc"}');
  herdr.putFile("/var/state/shprd/token", "token-1");
  const exec = herdr.exec;
  const found = await discover({
    run: (command, args) => run(command, args),
    fetch: fakeFetch({ "/api/health": { body: { id: "abc" } } }),
  });
  assert.equal(found.dir, "/var/state/shprd");
  assert.equal(found.base, "http://127.0.0.1:7788");
  forgetStateHome();
});

test("the state directory probe reads the shell's last line", async () => {
  const said = async (_command, _args) => ({
    code: 0,
    stdout: 'a greeting\n{"state":"/var/state"}\n',
    stderr: "",
  });
  assert.deepEqual(await probeStateDir(said), { state: "/var/state" });
  // A shell that says nothing usable is no answer, not a failure.
  assert.deepEqual(await probeStateDir(async () => ({ stdout: "" })), {});
  assert.deepEqual(await probeStateDir(async () => ({ stdout: "junk" })), {});
  assert.deepEqual(
    await probeStateDir(async () => {
      throw new Error("no shell");
    }),
    {},
  );
});

// -- the client -------------------------------------------------------------

test("every call carries the token, and a write carries x-shprd too", async () => {
  const doFetch = fakeFetch({
    "/api/state": { body: { seq: 3, tasks: [] } },
    "/api/action": { body: { ok: true, seq: 4 } },
  });
  const client = new Client(
    {
      base: "http://127.0.0.1:7788",
      dir: "/state/shprd",
      record: { port: 7788, id: "abc" },
      token: "token-1",
    },
    { fetch: doFetch },
  );

  const state = await client.state();
  assert.equal(state.seq, 3);
  assert.equal(doFetch.calls[0].init.headers.authorization, "Bearer token-1");
  assert.equal(doFetch.calls[0].init.headers["x-shprd"], undefined);

  await client.action({ kind: "task.status", task: "T1", msg: "working" });
  assert.equal(doFetch.calls[1].init.headers["x-shprd"], "1");
  assert.equal(
    doFetch.calls[1].init.headers["content-type"],
    "application/json",
  );
  assert.deepEqual(JSON.parse(doFetch.calls[1].init.body), {
    kind: "task.status",
    task: "T1",
    msg: "working",
  });
});

test("a shown repository with no running coordinator asks the service to start one, at most once in a while", async () => {
  // Only the window's one board reader asks (`lib/feed.js`, D21): a read of the board
  // asks nothing by itself.
  forgetWoken();
  let live = [];
  const calls = [];
  const doFetch = async (url, init = {}) => {
    calls.push(`${init.method ?? "GET"} ${new URL(url).pathname}`);
    const path = new URL(url).pathname;
    const body = path === "/api/state" ? { seq: 1, tasks: [], live_agents: live } : { id: "r1", root: "/p", dir: "/d" };
    return { ok: true, status: 200, text: async () => JSON.stringify(body), json: async () => body };
  };
  const client = new Client(
    { base: "http://127.0.0.1:7788", dir: "/state/shprd", record: { port: 7788, id: "abc" }, token: "t", folder: "/p", repoId: "r1" },
    { fetch: doFetch },
  );
  await client.state();
  await new Promise((resolve) => setTimeout(resolve, 5));
  assert.equal(calls.filter((c) => c === "POST /api/repos").length, 0, `a plain read wakes nothing: ${calls}`);
  client.wakeCoordinator(await client.state());
  client.wakeCoordinator(await client.state());
  await new Promise((resolve) => setTimeout(resolve, 5));
  assert.equal(calls.filter((c) => c === "POST /api/repos").length, 1, `${calls}`);
  // A running coordinator is left alone.
  forgetWoken();
  calls.length = 0;
  live = [{ role: "coordinator", program: "claude" }];
  client.wakeCoordinator(await client.state());
  await new Promise((resolve) => setTimeout(resolve, 5));
  assert.equal(calls.filter((c) => c === "POST /api/repos").length, 0, `${calls}`);
  assert.ok(WAKE_EVERY_MS >= 10_000);
});

test("starting an agent is one write to the service, with the program in it", async () => {
  const doFetch = fakeFetch({
    "/api/agents": { body: { program: "claude", name: "Claude Code", tab: "t7" } },
  });
  const client = new Client(
    {
      base: "http://127.0.0.1:7788",
      dir: "/state/shprd",
      record: { port: 7788, id: "abc" },
      token: "token-1",
    },
    { fetch: doFetch },
  );
  const opened = await client.openAgent("claude");
  assert.deepEqual(opened, { program: "claude", name: "Claude Code", tab: "t7" });
  const call = doFetch.calls[0];
  assert.equal(new URL(call.url).pathname, "/api/agents");
  assert.equal(call.init.method, "POST");
  // It is a write: the app's own header, and the token.
  assert.equal(call.init.headers["x-shprd"], "1");
  assert.equal(call.init.headers.authorization, "Bearer token-1");
  assert.deepEqual(JSON.parse(call.init.body), { program: "claude" });
});

test("a refusal is a ServiceError carrying the service's words", async () => {
  const doFetch = fakeFetch({
    "/api/action": {
      status: 422,
      body: { code: "refused", message: "a rule refused this" },
    },
  });
  const client = new Client(
    {
      base: "http://127.0.0.1:7788",
      dir: "/state/shprd",
      record: { port: 7788, id: "abc" },
      token: "token-1",
    },
    { fetch: doFetch },
  );

  await assert.rejects(
    () => client.action({ kind: "task.add", task: "T1" }),
    (err) => {
      assert.ok(err instanceof ServiceError);
      assert.equal(err.status, 422);
      assert.equal(err.code, "refused");
      assert.equal(err.message, "a rule refused this");
      assert.equal(reason(err), "a rule refused this");
      return true;
    },
  );
});

test("a read that runs out of time is no answer, and a strict read says so", async () => {
  const never = async () => new Promise(() => {});
  const bounds = [];
  // The runtime's own "give up after" helper, shortened for the test: what is
  // asserted is the bound the client asked for, not the wall clock.
  const wait = async (ms) => {
    bounds.push(ms);
    return null;
  };
  const client = new Client(
    {
      base: "http://127.0.0.1:7788",
      dir: "/state/shprd",
      record: { port: 7788, id: "abc" },
      token: "token-1",
    },
    { fetch: never, wait },
  );

  // A plain read is bounded at 4 s (`READ_WAIT`) and answers null.
  assert.equal(await client.call("GET", "/api/state"), null);
  // The shared clock sleeps in ticks; together they cover READ_WAIT.
  assert.ok(bounds.every((ms) => ms <= 500), "one short sleep at a time");
  const asked = bounds.reduce((sum, ms) => sum + ms, 0);
  assert.ok(asked >= 3990 && asked <= 4010, `a read asks for READ_WAIT, asked ${asked}`);

  // The board is not a plain read: a panel paints it, so no answer at all is a
  // failure (the M10 gate's bug 5 — a `null` board looked like "nothing new"
  // and froze the panels for ever). It throws, and the panel's `catch` drops the
  // client and looks for the service again.
  await assert.rejects(
    () => client.state(),
    (err) => {
      assert.equal(err.name, "ServiceError");
      assert.equal(err.code, "no-answer");
      assert.equal(err.status, 0);
      return true;
    },
  );

  // A write is bounded too (D3), at WRITE_WAIT: a POST nothing answers is a no-answer
  // that says the outcome is unknown, so the control that sent it is free again.
  bounds.length = 0;
  await assert.rejects(
    () => client.action({ kind: "task.status", task: "T1", msg: "x" }),
    (err) => {
      assert.equal(err.code, "no-answer");
      assert.match(err.message, /check the row before pressing again/);
      return true;
    },
  );
  const wrote = bounds.reduce((sum, ms) => sum + ms, 0);
  assert.ok(wrote >= 5990 && wrote <= 6010, `a write asks for WRITE_WAIT, asked ${wrote}`);
});

test("the long poll names the sequence and the wait it wants", async () => {
  const doFetch = fakeFetch({
    "/api/changes": { body: { seq: 9, events: [] } },
  });
  const client = new Client(
    {
      base: "http://127.0.0.1:7788",
      dir: "/state/shprd",
      record: { port: 7788, id: "abc" },
      token: "token-1",
    },
    { fetch: doFetch },
  );
  const answer = await client.changes(8, 20);
  assert.equal(answer.seq, 9);
  const url = new URL(doFetch.calls[0].url);
  assert.equal(url.pathname, "/api/changes");
  assert.equal(url.searchParams.get("since"), "8");
  assert.equal(url.searchParams.get("timeout"), "20");

  // A wait is bounded at the service (30 s) whatever the caller asks for.
  await client.changes(0, 600);
  assert.equal(
    new URL(doFetch.calls[1].url).searchParams.get("timeout"),
    "30",
  );
});

test("a 204 from the long poll is an empty answer, not a failure", async () => {
  const doFetch = fakeFetch({ "/api/changes": { status: 204, body: undefined } });
  const client = new Client(
    {
      base: "http://127.0.0.1:7788",
      dir: "/state/shprd",
      record: { port: 7788, id: "abc" },
      token: "token-1",
    },
    { fetch: doFetch },
  );
  assert.equal(await client.changes(3, 5), null);
});

test("a refusal body without words still says something", () => {
  assert.equal(describe({ code: "unauthorized" }, 401), "unauthorized");
  assert.equal(describe({ message: "  no token  " }, 401), "no token");
  assert.equal(describe(null, 500), "the service answered 500");
  assert.equal(describe(null, 0), "the service did not answer");
  assert.equal(reason(new Error("boat")), "boat");
  assert.equal(reason(null), "the service did not answer");
});

// -- the change file --------------------------------------------------------

test("the change file is parsed, and a partial one is not a change", () => {
  assert.deepEqual(parseChange('{"seq": 4, "at_ms": 100}'), { seq: 4, at: 100 });
  assert.deepEqual(parseChange('{"seq": 4, "at_ms": 100, "stamp": 90, "chat": 2}'), { seq: 4, at: 100, stamp: 90, chat: 2 });
  assert.equal(settingsStamp({ seq: 4, at: 100, stamp: 90, chat: 2 }), settingsStamp({ seq: 4, at: 250, stamp: 90, chat: 3 }), "a transcript poke is no new stamp");
  assert.notEqual(settingsStamp({ seq: 4, at: 100 }), settingsStamp({ seq: 4, at: 250 }), "an older service stamps by its write time");
  assert.deepEqual(parseChange('{"seq": 4}'), { seq: 4, at: null });
  assert.deepEqual(parseChange('{"at_ms": 100}'), { seq: null, at: 100 });
  assert.equal(parseChange(""), null);
  assert.equal(parseChange("{"), null);
  assert.equal(parseChange('{"other": 1}'), null);
  assert.equal(parseChange(null), null);
  assert.equal(sameChange({ seq: 1, at: 2 }, { seq: 1, at: 2 }), true);
  assert.equal(sameChange({ seq: 1, at: 2 }, { seq: 2, at: 2 }), false);
  assert.equal(sameChange(null, null), true);
  assert.equal(sameChange(null, { seq: 1, at: 2 }), false);
});

test("a batch matters unless it names only other files", () => {
  const dir = "/state/shprd";
  // The change file itself, by either of its spellings.
  assert.equal(changeMatters(["/state/shprd/changes"], dir), true);
  assert.equal(changeMatters(["/private/var/state/shprd/changes"], dir), true);
  // The folder itself, and an empty batch, both mean "look again".
  assert.equal(changeMatters(["/state/shprd"], dir), true);
  assert.equal(changeMatters([], dir), true);
  // The token and the discovery record are not a ledger write.
  assert.equal(changeMatters(["/state/shprd/token"], dir), false);
  assert.equal(changeMatters(["/state/shprd/service.json"], dir), false);
});

test("the change file is read through the injected reader", async () => {
  const dir = "/state/shprd";
  herdr.putFile(changeFile(dir), '{"seq": 7, "at_ms": 70}');
  assert.deepEqual(await readChange(dir), { seq: 7, at: 70 });
  // A service that never wrote one is no change, not a failure.
  assert.equal(await readChange("/nowhere"), null);
});

test("following takes the first reading as its baseline and reports only real changes", async () => {
  const dir = "/state/shprd";
  const file = changeFile(dir);
  let text = '{"seq": 1, "at_ms": 10}';
  const seen = [];
  const batches = [
    ["/state/shprd/token"], // not the change file: no re-read
    [file], // the first change
    [file], // the same content again: nothing to report
    [file, "/state/shprd/token"],
  ];
  let index = 0;
  const watch = async () => {
    const batch = batches[index++] ?? [file];
    if (index === 2) text = '{"seq": 2, "at_ms": 20}';
    if (index > batches.length + 1) {
      // End the loop the way a closed copy does: the promise never resolves.
      return new Promise(() => {});
    }
    return batch;
  };
  const read = async () => text;

  const loop = followChanges(
    dir,
    (change) => {
      seen.push(change);
      if (seen.length === 2) {
        // Two readings is all this test needs; let the loop hang like a closed
        // copy rather than reach for a timer.
      }
    },
    { read, watch },
  );
  await new Promise((resolve) => setTimeout(resolve, 30));
  // The caller has just read what the file says when the loop starts: that is not a
  // change, or every attach reads the board twice (D21).
  assert.deepEqual(seen, [{ seq: 2, at: 20 }]);
  void loop;
});

test("a watcher that rejects ends the loop instead of the panel", async () => {
  let read = 0;
  await followChanges(
    "/state/shprd",
    () => {
      read += 1;
    },
    {
      read: async () => '{"seq": 1, "at_ms": 1}',
      watch: async () => {
        throw new Error("the folder is not there");
      },
    },
  );
  assert.equal(read, 0, "the baseline is not a change, and the loop ended");
  let initial = 0;
  await followChanges(
    "/state/shprd",
    () => {
      initial += 1;
    },
    {
      initial: true,
      read: async () => '{"seq": 1, "at_ms": 1}',
      watch: async () => {
        throw new Error("the folder is not there");
      },
    },
  );
  assert.equal(initial, 1, "a caller that asks for the first reading gets it");
});

// SHPR-19: a mod's only clock is `cx.sleep` and the runtime allows 1024
// outstanding ones. Guarded calls share one sleep at a time.
test("a busy client never has more than one sleep outstanding", async () => {
  let outstanding = 0;
  let peak = 0;
  let total = 0;
  const wait = (ms) => {
    outstanding += 1;
    total += 1;
    peak = Math.max(peak, outstanding);
    return new Promise((resolve) =>
      setTimeout(() => {
        outstanding -= 1;
        resolve();
      }, ms),
    );
  };
  const client = new Client(
    { base: "http://127.0.0.1:1", dir: "/s", record: { id: "a" }, token: "t" },
    { fetch: async () => ({ ok: true, text: async () => '{"a":1}' }), wait },
  );
  for (let round = 0; round < 40; round += 1) {
    await Promise.all(Array.from({ length: 50 }, () => client.state()));
  }
  assert.equal(pendingDeadlines(), 0, "every answered call cancelled its deadline");
  assert.ok(peak <= 1, `peak outstanding sleeps was ${peak}`);
  await new Promise((r) => setTimeout(r, 700));
  assert.equal(outstanding, 0, "the clock stops when nothing waits");
  assert.ok(total < 5, `2000 calls used ${total} sleeps`);
});

test("a call that never answers still runs out", async () => {
  const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  const client = new Client(
    { base: "http://127.0.0.1:1", dir: "/s", record: { id: "a" }, token: "t" },
    { fetch: () => new Promise(() => {}), wait },
  );
  const started = Date.now();
  assert.equal(await client.call("GET", "/x", { wait: 300 }), null);
  assert.ok(Date.now() - started < 1500);
  await assert.rejects(client.call("GET", "/x", { wait: 200, strict: true }));
});

test("singleFlight never overlaps and folds callers into one rerun", async () => {
  const owner = {};
  let running = 0;
  let peak = 0;
  let runs = 0;
  const work = async () => {
    running += 1;
    runs += 1;
    peak = Math.max(peak, running);
    await new Promise((r) => setTimeout(r, 20));
    running -= 1;
  };
  await Promise.all(Array.from({ length: 10 }, () => singleFlight(owner, work)));
  assert.equal(peak, 1);
  assert.equal(runs, 2, "one run plus one folded rerun");
});

test("attach looks once more before believing a null", async () => {
  let health = 0;
  const files = {
    "/s/shprd/service.json": '{"port": 7788, "id": "abc"}',
    "/s/shprd/token": "tok",
  };
  const io = {
    dir: "/s/shprd",
    read: async (path) => files[path] ?? null,
    fetch: async () => {
      health += 1;
      return health === 1
        ? null
        : { ok: true, json: async () => ({ ok: true, id: "abc" }) };
    },
  };
  const next = await attach(null, io);
  assert.ok(next.client, "the second look found the service");
});

// -- several repositories, one service (SHPR-77) -------------------------------

/** The one service's files, and a fake `fetch` that answers health and registration. */
function oneService(extra = {}) {
  const dir = stateDir("/home/ana", {});
  herdr.setHome("/home/ana");
  herdr.putFile(serviceFile(dir), JSON.stringify({ port: 7001, id: "id-one", pid: 1 }));
  herdr.putFile(tokenFile(dir), "token-one\n");
  const registered = [];
  const doFetch = fakeFetch({
    "/api/health": { body: { id: "id-one" } },
    "/api/state": { body: { seq: 1, tasks: [] } },
    "/api/roster": { body: {} },
    ...extra,
    "/api/repos": (_url, init) => {
      const folder = JSON.parse(init.body).folder;
      registered.push(folder);
      const id = `${folder.split("/").pop()}-hash`;
      return { body: { id, root: folder, dir: `${dir}/repos/${id}` } };
    },
  });
  doFetch.registered = registered;
  return doFetch;
}

test("one record finds the one service whatever space the window shows", async () => {
  const doFetch = oneService();
  const shop = await discover({ fetch: doFetch, folder: "/work/shop" });
  const pad = await discover({ fetch: doFetch, folder: "/work/scratchpad" });
  const none = await discover({ fetch: doFetch, folder: null });
  assert.equal(shop.base, "http://127.0.0.1:7001");
  assert.equal(pad.base, shop.base, "the same service");
  assert.equal(pad.token, "token-one");
  assert.ok(none, "even with no space shown the service is there");
  assert.equal(normalizeFolder("/private/tmp/x/"), "/tmp/x");
  assert.equal(repoName("/work/shop/"), "shop");
});

test("a repository's calls name it, and a global route does not", async () => {
  const doFetch = oneService();
  forgetRegistered();
  const made = await attach(null, { fetch: doFetch, folder: "/work/shop", register: true });
  await made.client.registering;
  await made.client.state();
  await made.client.call("GET", "/api/roster");
  const urls = doFetch.calls.map((call) => call.url);
  assert.ok(urls.some((url) => url.endsWith("/api/state?repo=shop-hash")), urls.join("\n"));
  assert.ok(urls.some((url) => url.endsWith("/api/roster")), "no repo on a global route");
  assert.equal(made.client.dir, `${stateDir("/home/ana", {})}/repos/shop-hash`, "the change file is the repository's own");
});

// The service's repo-scoped route prefixes (`repos.rs` `is_scoped`).
const SERVICE_SCOPED = ["state", "changes", "asks", "chat", "terminal", "action", "graph", "tasks", "settings", "coordinator", "agents", "ws"];

test("every client call about a repository names it and every write sends x-shprd", async () => {
  // Only this test answers every route: the others fail on a call they did not expect.
  const doFetch = oneService({ "*": { body: {} } });
  forgetRegistered();
  const { client } = await attach(null, { fetch: doFetch, folder: "/work/shop", register: true });
  await client.registering;
  doFetch.calls.length = 0;
  const run = [
    () => client.graph(),
    () => client.asks(),
    () => client.answerAsk("T1", "ask-1", "yes"),
    () => client.action({ kind: "task.drop", task: "T1" }),
    () => client.addTask({ title: "t" }),
    () => client.taskChanges("T1"),
    () => client.agentOutput("a1"),
    () => client.restartCoordinator(),
    () => client.call("POST", "/api/chat", { body: {} }),
  ];
  for (const go of run) await go();
  assert.ok(doFetch.calls.length >= run.length);
  for (const { url, init } of doFetch.calls) {
    const parsed = new URL(url);
    const first = parsed.pathname.split("/")[2];
    if (SERVICE_SCOPED.includes(first)) {
      assert.equal(parsed.searchParams.get("repo"), "shop-hash", `${init.method} ${url} names its repo`);
    }
    if (init.method !== "GET") {
      assert.equal(init.headers["x-shprd"], "1", `${init.method} ${url} sends x-shprd`);
    }
  }
});

test("switching to another space re-points the client: no discovery, no health check", async () => {
  const doFetch = oneService();
  forgetRegistered();
  const made = await attach(null, { fetch: doFetch, folder: "/work/shop", register: true });
  const same = await attach(made.client, { fetch: doFetch, folder: "/work/shop", register: true });
  assert.equal(same.client, made.client);
  assert.equal(same.restarted, false);

  const moved = await attach(made.client, { fetch: doFetch, folder: "/work/scratchpad", register: true });
  assert.equal(moved.client.base, made.client.base, "the same service and token");
  assert.equal(moved.client.folder, "/work/scratchpad");
  assert.equal(moved.restarted, true, "everything kept for the repo left is thrown away");
  assert.deepEqual(doFetch.registered, ["/work/shop", "/work/scratchpad"], "each repo is registered on its first visit");

  const before = doFetch.calls.length;
  const back = await attach(moved.client, { fetch: doFetch, folder: "/work/shop", register: true });
  assert.equal(back.client.folder, "/work/shop");
  assert.equal(doFetch.calls.length, before, "a return visit makes no call at all");
  assert.equal(doFetch.registered.length, 2, "and registers nothing again");
});

test("a restarted service is found again and every repository registered again", async () => {
  const doFetch = oneService();
  forgetRegistered();
  const made = await attach(null, { fetch: doFetch, folder: "/work/shop", register: true });
  const dir = stateDir("/home/ana", {});
  herdr.putFile(serviceFile(dir), JSON.stringify({ port: 7001, id: "id-two", pid: 2 }));
  const fresh = fakeFetch({
    "/api/health": { body: { id: "id-two" } },
    "/api/repos": { body: { id: "shop-hash", root: "/work/shop", dir: `${dir}/repos/shop-hash` } },
  });
  const next = await attach(made.client, { fetch: fresh, folder: "/work/shop", register: true });
  assert.equal(next.restarted, true);
  assert.equal(next.client.id(), "id-two");
  assert.ok(fresh.calls.some((call) => call.url.endsWith("/api/repos")), "the new service is told");
});

test("a panel without a service says why in one plain sentence, never a command", () => {
  herdr.setSpaces([{ id: "s1", active: true, folder: "/work/shop" }]);
  assert.equal(downNotice(), "The shprd service is not up yet");
  herdr.setShared("service.status", { folder: "/work/shop", phase: "starting" });
  assert.equal(downNotice(), "Starting the shprd service…");
  herdr.setShared("service.status", { folder: "/work/shop", phase: "failed", reason: "no git repository" });
  assert.equal(downNotice(), "The shprd service isn't running (the reason is in the footer)");
  herdr.setSpaces([]);
  assert.equal(downNotice(), "Open a repository's space to use shprd");
  assert.doesNotMatch(downNotice("/work/shop"), /shprd serve/);
});

test("a ready task's needs-you words point at the run's pull request, never a command or the forge", async () => {
  const { desktopWords } = await import("../mods/lib/tokens.js");
  for (const body of [
    "T5 is ready to land and its merge policy asks: approve its pull request on the forge, or run `shprd approve T5`",
    "T1 is ready to land: run `shprd approve T1`",
  ]) {
    const words = desktopWords(body, "T5");
    assert.match(words, /Its run's pull request is yours to approve/);
    assert.doesNotMatch(words, /shprd approve|forge/);
  }
  assert.equal(desktopWords("which format?", "T1"), "which format?");
});

// SHPR-75: the sidebar's chevron and name always toggle, picked or not.
import { isOpen, pickOpen, toggleOpen } from "../mods/lib/spaces.js";

test("the chevron toggles a space whether or not it is the picked one", () => {
  const space = { id: "sp-scratch", plain: false };
  const open = new Map();
  assert.equal(isOpen(open, space, "sp-other"), false, "another space is picked: shut");
  toggleOpen(open, space, "sp-other");
  assert.equal(isOpen(open, space, "sp-other"), true, "its chevron opens it from the other pick");
  toggleOpen(open, space, "sp-other");
  assert.equal(isOpen(open, space, "sp-other"), false);
  assert.equal(isOpen(new Map(), space, null), true, "no pick: every one is open");
  toggleOpen(open, space, null);
  assert.equal(isOpen(open, space, null), true, "shut then opened under All spaces: a flip each time");
  assert.equal(isOpen(new Map(), { id: "h", plain: true }, null), false);
});

test("clicking the name opens a shut space and shuts the open picked one", () => {
  const space = { id: "sp-scratch", plain: false };
  const open = new Map();
  pickOpen(open, space, "sp-other");
  assert.equal(isOpen(open, space, "sp-scratch"), true);
  pickOpen(open, space, "sp-scratch");
  assert.equal(isOpen(open, space, "sp-scratch"), false, "the picked, open row's name shuts it");
  pickOpen(open, space, "sp-scratch");
  assert.equal(isOpen(open, space, "sp-scratch"), true);
});

test("dropReason trims what was typed and defaults a blank one", async () => {
  const { dropReason } = await import("../mods/lib/accept.js");
  assert.equal(dropReason("  too slow \n"), "too slow");
  assert.equal(dropReason(""), "No reason given");
  assert.equal(dropReason("   "), "No reason given");
  assert.equal(dropReason(undefined), "No reason given");
});

test("a health answer that takes 2 s (a backgrounded window) still finds the service", async () => {
  // The window's clock is throttled while it is not frontmost, so a look that
  // answers in 2-10 ms on the service's side can reach the mod 2 s later. The
  // old 1.5 s wait turned that into "service not up" while the pid was alive.
  const dir = stateDir("/home/ana", {});
  herdr.putFile(serviceFile(dir), '{"port": 7788, "id": "abc", "pid": 1}');
  herdr.putFile(tokenFile(dir), "token-1\n");
  const slow = async () => {
    await new Promise((resolve) => setTimeout(resolve, 2000));
    return { ok: true, json: async () => ({ ok: true, id: "abc", version: "0.0.0" }) };
  };
  const found = await discover({ dir, fetch: slow, wait: (ms) => new Promise((resolve) => setTimeout(resolve, ms)) });
  assert.equal(found?.record.id, "abc");
});

test("a prefixed task id (SHP-12) reads as it is, and an attempt label keeps its hyphen", async () => {
  const { ref } = await import("../mods/lib/tokens.js");
  assert.equal(ref("SHP-12"), "SHP-12");
  assert.equal(ref("JMN-3"), "JMN-3");
  assert.equal(ref("SHP-12·a2"), "SHP-12·a2");
});

test("the login password rows ask for what each change needs, and the user key is read from the person's shprd config", async () => {
  const { passwordRequest, passwordWord } = await import("../mods/lib/settings.js");
  const { userKeyFile, readUserKey, userKeyHeader, needsUserKey, settingNeedsUserKey } = await import("../mods/lib/userkey.js");
  assert.deepEqual(passwordRequest({ set: false, mode: "set", next: "a long enough password", again: "a long enough password" }).body, { password: "a long enough password" });
  assert.match(passwordRequest({ set: false, mode: "set", next: "  ", again: "  " }).error, /new password/);
  assert.match(passwordRequest({ set: false, mode: "set", next: "a", again: "b" }).error, /not the same/);
  assert.match(passwordRequest({ set: false, mode: "set", next: "short", again: "short" }).error, /12 characters/);
  assert.match(passwordRequest({ set: true, mode: "set", next: "a long enough password", again: "a long enough password" }).error, /current/);
  assert.deepEqual(passwordRequest({ set: true, mode: "set", current: "c", next: "a long enough password", again: "a long enough password" }).body, { password: "a long enough password", current: "c" });
  assert.match(passwordRequest({ set: true, mode: "clear" }).error, /current/);
  assert.deepEqual(passwordRequest({ set: true, mode: "clear", current: "c" }).body, { clear: true, current: "c" });
  assert.deepEqual(passwordRequest({ set: true, mode: "unlock", current: "c" }), { path: "/api/password/unlock", body: { password: "c" } });
  assert.match(passwordRequest({ set: true, mode: "unlock" }).error, /login password/);
  // An unreadable file sends nothing, whatever the mode (ND16).
  assert.match(passwordRequest({ set: false, mode: "set", next: "a", again: "a", unreadable: true }).error, /could not be read/);
  assert.match(passwordRequest({ set: false, mode: "unlock", current: "c" }).error, /Set a password/);
  assert.equal(passwordWord({ data: { set: false } }), "Not set");
  assert.equal(passwordWord({ data: { set: true, key: true } }), "Set");
  assert.equal(passwordWord({ data: { set: true, key: false } }), "Set · enter it once here");
  assert.equal(passwordWord({ data: { set: false, unreadable: true, path: "/s/web-auth.json" } }), "The password file could not be read: /s/web-auth.json");
  assert.equal(passwordWord(null), null);
  // The key: <home>/.config/shprd/user.key, read fresh, trimmed, sent only for Accept and Override.
  herdr.setHome("/private/tmp/shprd-test-2099-home");
  assert.equal(userKeyFile(), "/private/tmp/shprd-test-2099-home/.config/shprd/user.key");
  assert.equal(await readUserKey(), null, "no file, no key");
  assert.equal(await userKeyHeader(), null);
  herdr.putFile(userKeyFile(), "  \n");
  assert.equal(await readUserKey(), null, "an empty file is no key");
  herdr.putFile(userKeyFile(), "abc123\n");
  assert.deepEqual(await userKeyHeader(), { "x-shprd-user-key": "abc123" });
  herdr.putFile(userKeyFile(), () => {
    throw new Error("denied");
  });
  assert.equal(await readUserKey(), null, "an unreadable file is no key");
  assert.ok(needsUserKey("task.accept") && needsUserKey("task.override") && needsUserKey("run.start"));
  for (const kind of ["run.start", "run.close", "run.end", "run.approve_pr"]) assert.ok(needsUserKey(kind), kind);
  assert.ok(!needsUserKey("task.drop") && !needsUserKey("task.send_back") && !needsUserKey(undefined));
  // The merge mode and a role's permission are the person's own decision too (NS2).
  assert.ok(settingNeedsUserKey("tasks.merge") && settingNeedsUserKey("roles.worker.perm"));
  assert.ok(!settingNeedsUserKey("web.tunnel") && !settingNeedsUserKey("roles.worker.title") && !settingNeedsUserKey(undefined));
});

test("Accept and Override carry the desktop key, which needs no login password", async () => {
  const { userKeyFile, desktopKeyFile, acceptHeaders } = await import("../mods/lib/userkey.js");
  herdr.setHome("/private/tmp/shprd-test-2099-home");
  assert.equal(desktopKeyFile(), "/private/tmp/shprd-test-2099-home/.config/shprd/desktop.key");
  herdr.putFile(userKeyFile(), () => {
    throw new Error("no user key");
  });
  herdr.putFile(desktopKeyFile(), "");
  assert.equal(await acceptHeaders(), null, "no key at all sends nothing");
  herdr.putFile(desktopKeyFile(), "dk2099\n");
  assert.deepEqual(await acceptHeaders(), { "x-shprd-desktop-key": "dk2099" }, "no password set: the desktop key alone");
  herdr.putFile(userKeyFile(), "uk2099\n");
  assert.deepEqual(await acceptHeaders(), { "x-shprd-user-key": "uk2099", "x-shprd-desktop-key": "dk2099" });
});

test("putSetting with no user key says where to set the password, not 'enter it again'", async () => {
  const doFetch = oneService({
    "/api/settings": (_url, init) =>
      init.headers?.["x-shprd-user-key"]
        ? { body: { settings: [] } }
        : { status: 401, body: { code: "reauth", message: "enter your password again to do this" } },
  });
  forgetRegistered();
  const { client } = await attach(null, { fetch: doFetch, folder: "/work/shop", register: true });
  const { userKeyFile } = await import("../mods/lib/userkey.js");
  const { NO_USER_KEY } = await import("../mods/lib/client.js");
  herdr.FILES.delete(userKeyFile());
  await assert.rejects(client.putSetting("tasks.merge", "checks"), (err) => {
    assert.equal(err.code, "no-user-key");
    assert.equal(err.message, NO_USER_KEY);
    return true;
  });
});

test("SHP-44: the run verbs send the desktop key, and a refusal says what is missing, never 'enter your password'", async () => {
  const doFetch = oneService({
    "/api/action": (_url, init) =>
      init.headers?.["x-shprd-desktop-key"]
        ? { body: { ok: true } }
        : { status: 401, body: { code: "reauth", message: "enter your password again to do this" } },
  });
  forgetRegistered();
  const { client } = await attach(null, { fetch: doFetch, folder: "/work/shop", register: true });
  const { userKeyFile, desktopKeyFile } = await import("../mods/lib/userkey.js");
  const { NO_DESKTOP_KEY } = await import("../mods/lib/client.js");
  const bodies = [
    { kind: "run.start", run_id: "r2099" },
    { kind: "run.close" },
    { kind: "run.end", tasks: [] },
    { kind: "run.approve_pr", head: "0123456" },
  ];
  herdr.FILES.delete(desktopKeyFile(userKeyFile()));
  herdr.FILES.delete(userKeyFile());
  for (const body of bodies) {
    await assert.rejects(client.action(body), (err) => {
      assert.equal(err.message, NO_DESKTOP_KEY, body.kind);
      assert.doesNotMatch(err.message, /again|password prompt/);
      return true;
    });
  }
  herdr.putFile(desktopKeyFile(userKeyFile()), "dk2099\n");
  for (const body of bodies) assert.deepEqual(await client.action(body), { ok: true }, body.kind);
  const sent = doFetch.calls.filter((c) => c.url.includes("/api/action")).pop();
  assert.equal(sent.init.headers["x-shprd-desktop-key"], "dk2099");
});

test("answerAsk carries the user key, and says where to set the password without one", async () => {
  const doFetch = oneService({
    "/api/asks/answer": (_url, init) =>
      init.headers["x-shprd-user-key"]
        ? { body: { ok: true } }
        : { status: 401, body: { code: "reauth", message: "enter your password again to do this" } },
  });
  forgetRegistered();
  const { client } = await attach(null, { fetch: doFetch, folder: "/work/shop", register: true });
  const { userKeyFile } = await import("../mods/lib/userkey.js");
  const { NO_USER_KEY } = await import("../mods/lib/client.js");
  herdr.FILES.delete(userKeyFile());
  await assert.rejects(client.answerAsk("T1", "review-out-6", "take it as it is"), (err) => {
    assert.equal(err.code, "no-user-key");
    assert.equal(err.message, NO_USER_KEY);
    assert.doesNotMatch(err.message, /again/);
    return true;
  });
  herdr.putFile(userKeyFile(), "key-2099\n");
  assert.deepEqual(await client.answerAsk("T1", "review-out-6", "take it as it is"), { ok: true });
  const sent = doFetch.calls.filter((c) => c.url.includes("/api/asks/answer")).pop();
  assert.equal(sent.init.headers["x-shprd-user-key"], "key-2099");
});

test("SHP-47: only the reader registers; every other mod reads the id from the shared token", async () => {
  const doFetch = oneService();
  forgetRegistered();
  // The reader: the first client already names the folder and the POST is in flight.
  const reader = await attach(null, { fetch: doFetch, folder: "/work/shop", register: true });
  assert.equal(reader.client.repoId, null, "the reader does not wait for the registration");
  assert.ok(reader.client.registering);
  await reader.client.registering;
  assert.equal(reader.client.repoId, "shop-hash");
  assert.equal(sharedRepo("id-one", "/work/shop")?.id, "shop-hash", "the id is published");
  // Another mod: no POST at all, the id comes from the token.
  doFetch.calls.length = 0;
  const pane = await attach(null, { fetch: doFetch, folder: "/work/shop" });
  assert.equal(pane.client.repoId, "shop-hash");
  assert.equal(pane.client.dir, reader.client.dir);
  assert.equal(doFetch.calls.filter((c) => c.url.endsWith("/api/repos")).length, 0, "a pane sends no POST /api/repos");
});

test("SHP-47: a pane that looked before the reader published takes the id on its next look, with no POST", async () => {
  const doFetch = oneService();
  forgetRegistered();
  const pane = await attach(null, { fetch: doFetch, folder: "/work/shop" });
  assert.equal(pane.client.repoId, null);
  assert.equal(pane.client.folder, "/work/shop", "it names the folder meanwhile");
  herdr.setShared(REPOS, { sid: "id-one", repos: { "/work/shop": { id: "shop-hash", dir: "/d/shop-hash" } } });
  const next = await attach(pane.client, { fetch: doFetch, folder: "/work/shop" });
  assert.equal(next.client.repoId, "shop-hash");
  assert.equal(next.restarted, true);
  assert.equal(doFetch.calls.filter((c) => c.url.endsWith("/api/repos")).length, 0);
});
