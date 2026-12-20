// SHP-104 (D17, D19, D21): one board reader for the window's mods, a token in shared
// state, conditional reads, and change-file loops that never pile up.

import test from "node:test";
import assert from "node:assert/strict";

import * as herdr from "herdr";
import {
  Client,
  RepoCache,
  UNCHANGED,
  forgetRegistered,
  forgetWoken,
  heldVersion,
  markSwitched,
  publishSpace,
  readBoard,
  remember,
  shownSpace,
  switchBeat,
  serviceFile,
  stateDir,
  tokenFile,
} from "../mods/lib/client.js";
import { BoardReader, FEED, PANE_FLOOR_MS, RETRY_MS, feedBeat, publish, readFeed } from "../mods/lib/feed.js";
import { followDir, stopFollowing } from "../mods/lib/watch.js";

test.beforeEach(() => {
  herdr.reset();
  forgetRegistered();
  forgetWoken();
});

/** A fetch that answers `/api/state` with `board` (or a 304 when `since` names its version). */
function boardFetch(state) {
  const calls = [];
  const doFetch = async (url, init = {}) => {
    const parsed = new URL(url);
    calls.push(`${init.method ?? "GET"} ${parsed.pathname}${parsed.search}`);
    let status = 200;
    let body = {};
    if (parsed.pathname === "/api/health") body = { id: state.id ?? "id-one" };
    else if (parsed.pathname === "/api/repos") body = { id: "shop-hash", root: "/work/shop", dir: "/s/shprd/repos/shop-hash" };
    else if (parsed.pathname === "/api/state") {
      if (parsed.searchParams.get("since") === state.board.version) status = 304;
      else body = state.board;
    }
    const text = status === 304 ? "" : JSON.stringify(body);
    return { ok: status >= 200 && status < 300, status, text: async () => text, json: async () => JSON.parse(text) };
  };
  doFetch.calls = calls;
  return doFetch;
}

function makeClient(doFetch) {
  return new Client(
    { base: "http://127.0.0.1:7001", dir: "/s/shprd", repoDir: "/s/shprd/repos/shop-hash", repoId: "shop-hash", record: { port: 7001, id: "id-one" }, token: "t", folder: "/work/shop" },
    { fetch: doFetch },
  );
}

test("a board read names the version held and a 304 keeps the very board drawn", async () => {
  const state = { board: { seq: 3, version: "v1", tasks: [{ id: "T1" }] } };
  const doFetch = boardFetch(state);
  const client = makeClient(doFetch);
  const owner = { client, cache: new RepoCache() };
  herdr.setSpaces([{ id: "s1", active: true, folder: "/work/shop" }]);
  owner.shownKey = owner.cache.key();
  assert.equal(await readBoard(owner), true, "the first read is a board");
  assert.equal(heldVersion(owner), "v1");
  const drawn = owner.cache.raw("/work/shop");
  owner.readAt = 0;
  assert.equal(await readBoard(owner), false, "the second is a 304");
  assert.ok(doFetch.calls.at(-1).includes("since=v1"), doFetch.calls.at(-1));
  assert.equal(owner.cache.raw("/work/shop"), drawn, "the same object: nothing drawn from it is rebuilt");
  assert.ok(Date.now() - owner.readAt < 1000, "an answered 304 still counts as a read (a held board may be drawn)");
  assert.equal(remember(owner, client, UNCHANGED), false);
});

test("the token is written only when the board or the change file moved", () => {
  const sid = "id-one";
  assert.equal(publish({ sid, key: "/work/shop", v: "v1", c: null }), true);
  assert.equal(publish({ sid, key: "/work/shop", v: "v1", c: null }), false, "the same token is no write (every write repaints every mod)");
  assert.equal(publish({ sid, key: "/work/shop", v: "v1", c: "2:20" }), true, "a settings write moves the stamp");
  assert.equal(publish({ sid, key: "/work/pad", v: "w1" }), true);
  assert.deepEqual(Object.keys(readFeed().boards), ["/work/shop", "/work/pad"]);
  publish({ sid: "id-two", key: "/work/shop", v: "v9" });
  assert.deepEqual(readFeed(), { sid: "id-two", shown: "/work/shop", boards: { "/work/shop": { v: "v9", c: null } } }, "a new service starts a new token");
  assert.equal(publish({ sid: "id-two", key: "/work/pad", v: "w1" }), true);
  assert.equal(readFeed().shown, "/work/pad", "the token names the space the reader shows");
  assert.equal(publish({ sid: "id-two", key: "/work/shop", v: "v9" }), true, "a switch back to a space with the same board still moves `shown`");
});

test("a pane reads when the token names a board it lacks, and otherwise only on its slow floor", () => {
  herdr.setSpaces([{ id: "s1", active: true, folder: "/work/shop" }]);
  const reads = [];
  const stamps = [];
  const cache = new RepoCache();
  const owner = {
    client: { id: () => "id-one", folder: "/work/shop" },
    cache,
    failure: null,
    holding: null,
    readAt: 1_000,
    refresh: () => reads.push(Date.now()),
  };
  cache.set("/work/shop", { version: "v1" });
  const opts = { onStamp: () => stamps.push(1) };
  // Nothing published yet: nothing to do until the floor.
  assert.equal(feedBeat(owner, null, { ...opts, now: 2_000 }), "idle");
  herdr.setShared(FEED, { sid: "id-one", boards: { "/work/shop": { v: "v1", c: null } } });
  assert.equal(feedBeat(owner, null, { ...opts, now: 2_300 }), "seen", "the board held is the board published");
  assert.equal(feedBeat(owner, null, { ...opts, now: 2_600 }), "idle");
  herdr.setShared(FEED, { sid: "id-one", boards: { "/work/shop": { v: "v2", c: null } } });
  assert.equal(feedBeat(owner, null, { ...opts, now: 2_900 }), "read");
  assert.equal(reads.length, 1);
  assert.equal(feedBeat(owner, null, { ...opts, now: 3_200 }), "idle", "one read per token, not one per beat");
  cache.set("/work/shop", { version: "v2" });
  herdr.setShared(FEED, { sid: "id-one", boards: { "/work/shop": { v: "v2", c: "7:70" } } });
  assert.equal(feedBeat(owner, null, { ...opts, now: 3_500 }), "stamp", "the change file moved, the board did not");
  assert.equal(stamps.length, 1);
  assert.equal(reads.length, 1);
  owner.readAt = 3_500;
  assert.equal(feedBeat(owner, null, { ...opts, now: 3_500 + PANE_FLOOR_MS - 1 }), "idle");
  assert.equal(feedBeat(owner, null, { ...opts, now: 3_500 + PANE_FLOOR_MS }), "floor", "the pane's own floor, for a window with no reader");
  // A pane whose read failed looks again soon, but not on every beat.
  owner.failure = "down";
  const t0 = 3_500 + PANE_FLOOR_MS;
  assert.equal(feedBeat(owner, null, { ...opts, now: t0 + 300 }), "idle");
  assert.equal(feedBeat(owner, null, { ...opts, now: t0 + RETRY_MS }), "floor");
  assert.equal(feedBeat(owner, null, { ...opts, now: t0 + RETRY_MS + 300 }), "idle");
  // Another service: read, whatever the version says.
  owner.failure = null;
  herdr.setShared(FEED, { sid: "id-two", boards: { "/work/shop": { v: "v2", c: "7:70" } } });
  assert.equal(feedBeat(owner, null, { ...opts, now: t0 + RETRY_MS + 600 }), "read");
});

test("the one reader reads conditionally, publishes once per change and wakes a coordinator once", async () => {
  const dir = stateDir("/home/ana", {});
  herdr.setHome("/home/ana");
  herdr.putFile(serviceFile(dir), JSON.stringify({ port: 7001, id: "id-one", pid: 1 }));
  herdr.putFile(tokenFile(dir), "t\n");
  herdr.setSpaces([{ id: "s1", active: true, folder: "/work/shop" }]);
  const state = { board: { seq: 1, version: "v1", tasks: [], live_agents: [] } };
  const doFetch = boardFetch(state);
  const writes = [];
  const io = {
    fetch: doFetch,
    get: herdr.shared,
    put: (key, value) => {
      if (key === FEED) writes.push(value);
      herdr.setShared(key, value);
    },
    watchIo: { read: async () => null, watch: () => new Promise(() => {}) },
  };
  const reader = new BoardReader(io);
  const cx = { sleep: (ms) => new Promise((resolve) => setTimeout(resolve, Math.min(ms, 5))), spawn: (work) => work(cx), timer: { every() {} } };
  await reader.read(cx);
  await reader.read(cx);
  await reader.read(cx);
  await new Promise((resolve) => setTimeout(resolve, 10));
  const reads = doFetch.calls.filter((call) => call.startsWith("GET /api/state"));
  assert.equal(reads.length, 3);
  assert.ok(reads[1].includes("since=v1") && reads[2].includes("since=v1"), reads.join("\n"));
  assert.equal(writes.length, 1, "one token for one board, however often it is read");
  assert.deepEqual(readFeed().boards["/work/shop"], { v: "v1", c: null });
  assert.equal(doFetch.calls.filter((call) => call === "POST /api/repos").length, 2, "one registration plus one wake, not one per read");
  state.board = { seq: 2, version: "v2", tasks: [{ id: "T1" }], live_agents: [{ role: "coordinator" }] };
  await reader.read(cx);
  assert.equal(writes.length, 2);
  assert.equal(readFeed().boards["/work/shop"].v, "v2");
});

test("a change-file loop is one per owner: a round trip between spaces leaves one, and the old wait is cancelled", async () => {
  const owner = {};
  const pending = [];
  const cancelled = [];
  const io = {
    read: async () => '{"seq": 1, "at_ms": 1}',
    watch: (dir) => {
      let settle;
      const wait = new Promise((resolve) => {
        settle = resolve;
      });
      wait.cancel = () => {
        cancelled.push(dir);
        settle([]);
      };
      pending.push(dir);
      return wait;
    },
  };
  const seen = [];
  const loops = [];
  loops.push(followDir(owner, "/a", () => seen.push("a"), io));
  await new Promise((resolve) => setTimeout(resolve, 5));
  assert.equal(followDir(owner, "/a", () => seen.push("a2"), io), false, "the same folder is already followed");
  loops.push(followDir(owner, "/b", () => seen.push("b"), io));
  await new Promise((resolve) => setTimeout(resolve, 5));
  loops.push(followDir(owner, "/a", () => seen.push("a3"), io));
  await new Promise((resolve) => setTimeout(resolve, 5));
  assert.deepEqual(cancelled, ["/a", "/b"], "each switch ends the loop it leaves at once");
  // The first two loops have ended; only the newest is still waiting.
  const ended = await Promise.race([Promise.all(loops.slice(0, 2)).then(() => true), new Promise((resolve) => setTimeout(() => resolve(false), 20))]);
  assert.equal(ended, true, "the loops left behind are over, not parked");
  stopFollowing(owner);
  assert.deepEqual(cancelled, ["/a", "/b", "/a"]);
  assert.deepEqual(seen, [], "no loop reported its baseline");
});

test("a transcript poke is no read: no state request and no token for it (ND20)", async () => {
  const dir = stateDir("/home/ana", {});
  herdr.setHome("/home/ana");
  herdr.putFile(serviceFile(dir), JSON.stringify({ port: 7001, id: "id-one", pid: 1 }));
  herdr.putFile(tokenFile(dir), "t\n");
  herdr.setSpaces([{ id: "s1", active: true, folder: "/work/shop" }]);
  const state = { board: { seq: 1, version: "v1", tasks: [], live_agents: [] } };
  const doFetch = boardFetch(state);
  const writes = [];
  // The service writes the change file ten times while an agent streams: the stamp
  // stays, the time and the transcript counter move.
  const files = [
    '{"seq":1,"at_ms":100,"stamp":100}',
    ...Array.from({ length: 10 }, (_, n) => `{"seq":1,"at_ms":${200 + n},"stamp":100,"chat":${n + 1}}`),
    '{"seq":2,"at_ms":400,"stamp":400,"chat":10}',
  ];
  let at = 0;
  const io = {
    fetch: doFetch,
    get: herdr.shared,
    put: (key, value) => {
      if (key === FEED) writes.push(value);
      herdr.setShared(key, value);
    },
    watchIo: { read: async () => files[Math.min(at, files.length - 1)], watch: () => new Promise((resolve) => (at < files.length ? setTimeout(() => resolve([`${dir}/changes`]), 3) : undefined)) },
  };
  const reader = new BoardReader(io);
  const cx = { sleep: (ms) => new Promise((resolve) => setTimeout(resolve, Math.min(ms, 5))), spawn: (work) => work(cx), timer: { every() {} } };
  await reader.read(cx);
  const before = doFetch.calls.filter((call) => call.startsWith("GET /api/state")).length;
  const loop = reader.follow(cx, reader.client);
  for (; at < files.length; at += 1) await new Promise((resolve) => setTimeout(resolve, 15));
  await new Promise((resolve) => setTimeout(resolve, 30));
  const reads = doFetch.calls.filter((call) => call.startsWith("GET /api/state")).length - before;
  assert.ok(reads <= 2, `the first stamp and the real change read, the ten transcript pokes do not: ${reads} reads`);
  stopFollowing(reader);
  void loop;
});

// -- SHP-148 ND24: a watch that rejected does not leave the folder "followed" for good --

test("a rejected watch ends the loop and the next followDir starts a new one", async () => {
  const owner = {};
  const io = { read: async () => null, watch: () => Promise.reject(new Error("tree too large")) };
  const first = followDir(owner, "/a", () => {}, io);
  await first;
  const again = followDir(owner, "/a", () => {}, io);
  assert.notEqual(again, false, "the dead loop is not mistaken for a live one");
  await again;
});

test("SHP-48: a switch to a space whose board is held and current asks the service nothing", async () => {
  herdr.setSpaces([{ id: "s1", active: true, folder: "/work/pad" }]);
  const calls = [];
  const client = { id: () => "id-one", folder: "/work/pad", state: async (since) => (calls.push(since), UNCHANGED) };
  const owner = { client, cache: new RepoCache(), failure: null, holding: null };
  owner.cache.set("/work/pad", { version: "w1" });
  herdr.setShared(FEED, { sid: "id-one", shown: "/work/pad", boards: { "/work/pad": { v: "w1", c: null } } });
  // No switch: a read goes to the service (a floor or an action), token or not.
  await readBoard(owner, client);
  assert.deepEqual(calls, ["w1"]);
  // A switch with the token naming the held version: drawn from the cache, no request.
  markSwitched(owner);
  assert.equal(await readBoard(owner, client), false);
  assert.deepEqual(calls, ["w1"], "the warm switch sent nothing");
  // The next read is an ordinary one again.
  await readBoard(owner, client);
  assert.equal(calls.length, 2);
  // A switch with a stale token (the reader saw a newer board): the service is asked.
  herdr.setShared(FEED, { sid: "id-one", shown: "/work/pad", boards: { "/work/pad": { v: "w2", c: null } } });
  markSwitched(owner);
  await readBoard(owner, client);
  assert.equal(calls.length, 3);
});

test("SHP-48: the beat after a switch repoints a pane whose held board is current, without a mismatch read", () => {
  herdr.setSpaces([{ id: "s1", active: true, folder: "/work/pad" }]);
  const reads = [];
  const cache = new RepoCache();
  cache.set("/work/pad", { version: "w1" });
  const owner = { client: { id: () => "id-one", folder: "/work/shop" }, cache, failure: null, holding: null, readAt: 1_000, refresh: () => reads.push(owner.__switched) };
  herdr.setShared(FEED, { sid: "id-one", shown: "/work/pad", boards: { "/work/pad": { v: "w1", c: null } } });
  assert.equal(feedBeat(owner, null, { now: 2_000 }), "read");
  assert.deepEqual(reads, [true], "the look is flagged a switch, so it reads from the token");
});

test("SHP-48: a token entry for a space the reader is not showing is not trusted at a switch", async () => {
  herdr.setSpaces([{ id: "s1", active: true, folder: "/work/pad" }]);
  const calls = [];
  const client = { id: () => "id-one", folder: "/work/pad", state: async (since) => (calls.push(since), UNCHANGED) };
  const owner = { client, cache: new RepoCache(), failure: null, holding: null };
  owner.cache.set("/work/pad", { version: "w1" });
  // The reader shows another space: its entry for /work/pad is from an old visit.
  herdr.setShared(FEED, { sid: "id-one", shown: "/work/shop", boards: { "/work/pad": { v: "w1", c: null }, "/work/shop": { v: "s1", c: null } } });
  markSwitched(owner);
  await readBoard(owner, client);
  assert.deepEqual(calls, ["w1"], "the service is asked (a 304 when unchanged)");
  // The beat does not skip either.
  const reads = [];
  const cache = new RepoCache();
  cache.set("/work/pad", { version: "w1" });
  const o2 = { client: { id: () => "id-one", folder: "/work/shop" }, cache, failure: null, holding: null, readAt: 1_000, refresh: () => reads.push(o2.__switched) };
  feedBeat(o2, null, { now: 2_000 });
  assert.notDeepEqual(reads, [true]);
});

test("SHP-49: one poller publishes the shown space once per change; panes read the word, not Herdr", () => {
  assert.equal(publishSpace("/work/pad"), true);
  assert.equal(publishSpace("/work/pad"), false, "no write while it has not moved");
  assert.equal(shownSpace(), "/work/pad");
  // Herdr now says another space, but a pane reads only the published word.
  herdr.setSpaces([{ id: "s2", active: true, folder: "/work/shop" }]);
  assert.equal(shownSpace(), "/work/pad");
  assert.equal(publishSpace("/work/shop"), true);
  assert.equal(shownSpace(), "/work/shop");
});

test("SHP-49: a pane notices a switch on its feed beat, with no timer of its own", () => {
  herdr.setSpaces([{ id: "s1", active: true, folder: "/work/pad" }]);
  const cache = new RepoCache();
  const reads = [];
  let notified = 0;
  const owner = { client: null, cache, shownKey: "/work/pad", failure: null, holding: null, readAt: 1_000, refresh: () => reads.push(owner.__switched) };
  const cx = { notify: () => notified++ };
  publishSpace("/work/pad");
  assert.equal(switchBeat(owner, cx), false);
  publishSpace("/work/shop");
  herdr.setSpaces([{ id: "s2", active: true, folder: "/work/shop" }]);
  assert.equal(feedBeat(owner, cx, { now: 2_000 }), "switch");
  assert.equal(owner.shownKey, "/work/shop");
  assert.deepEqual(reads, [true]);
  assert.equal(notified, 1);
});
