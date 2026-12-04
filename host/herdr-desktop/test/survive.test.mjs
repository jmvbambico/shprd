// The desktop survives a slow read or a restart (P11): the client and the board are kept
// through a missed read, a press with no client looks for the service, a write that
// hears nothing frees its control, and a Review ends with its card.
//
//   node --import ./test/boot.mjs --test test/

import test, { afterEach } from "node:test";
import assert from "node:assert/strict";

import * as herdr from "herdr";
import { inputState } from "./stub-gpui.js";
import {
  HOLD_MS,
  ServiceError,
  canHold,
  ensureClient,
  noAnswer,
  onNoService,
  onReadError,
} from "../mods/lib/client.js";

afterEach(() => {
  herdr.SHARED.clear();
});

const board = { seq: 1, tasks: [{ id: "T1" }] };

test("a missed read keeps the client and the board under one quiet line while the service is up", () => {
  herdr.setShared("service.status", { phase: "reconnecting" });
  const client = { id: () => "one" };
  const owner = { client, state: board, readAt: Date.now(), failure: null, holding: null };
  assert.equal(onReadError(owner, noAnswer()), true);
  assert.equal(owner.client, client, "the client is not dropped on a slow read");
  assert.equal(owner.failure, null, "no blank pane");
  assert.equal(owner.holding, "Reconnecting…");
});

test("a board older than a minute, or a service that is not up, is not held", () => {
  const owner = { client: {}, state: board, readAt: Date.now() - HOLD_MS - 1 };
  herdr.setShared("service.status", { phase: "up" });
  assert.equal(canHold(owner), false);
  owner.readAt = Date.now();
  herdr.setShared("service.status", { phase: "failed" });
  assert.equal(canHold(owner), false);
  herdr.setShared("service.status", { phase: "up" });
  assert.equal(canHold(owner), true);
  assert.equal(onReadError(owner, noAnswer()), true);
  assert.equal(onNoService({ ...owner, client: {} }), true);
  assert.equal(onNoService({ client: {}, state: null }), false, "nothing to hold");
  herdr.setShared("service.status", { phase: "starting" });
  assert.equal(canHold(owner), true, "a restart in flight is held, as the status bar says reconnecting");
});

test("a refusal, unlike a slow read, drops the client and says why", () => {
  const owner = { client: {}, state: board, readAt: Date.now(), failure: null };
  onReadError(owner, new ServiceError("nope", { status: 500, code: "http" }));
  assert.equal(owner.client, null);
  assert.equal(owner.failure, "nope");
});

test("a press with no client finds the service instead of doing nothing", async () => {
  const owner = { client: null, cx: { sleep: async () => {} } };
  // No service.json in the stub's files: nothing is found, and the caller says why.
  assert.equal(await ensureClient(owner), null);
  const kept = { client: { id: () => "x" } };
  assert.equal(await ensureClient(kept), kept.client);
});

test("past the hold, a pane that still holds rows says the failure above them (ND21)", async () => {
  const { heldLine } = await import("../mods/lib/client.js");
  assert.equal(heldLine({ state: board, holding: "Reconnecting…", failure: null }), "Reconnecting…");
  assert.equal(heldLine({ state: board, holding: null, failure: "the service said 500" }), "the service said 500");
  assert.equal(heldLine({ state: null, holding: null, failure: "the service said 500" }), null, "no rows: the failure stands in their place");
  assert.equal(heldLine({ state: board, holding: null, failure: null }), null);
  const { record, walk } = await import("gpui-kit");
  const { default: Agents } = await import("../mods/shprd-agents/main.js");
  const pane = new Agents();
  pane.cx = { notify() {} };
  pane.state = board;
  pane.failure = "the service said 500";
  pane.holding = null;
  pane.icons = {};
  record(true);
  let text = "";
  try {
    text = JSON.stringify(walk(pane.render()));
  } finally {
    record(false);
  }
  assert.match(text, /the service said 500/);
});

/** Everything a pane draws as text, in one string. */
async function drawn(pane) {
  const { record, walk } = await import("gpui-kit");
  record(true);
  try {
    return JSON.stringify(walk(pane.render()));
  } finally {
    record(false);
  }
}

test("the status bar says Reconnecting… while it holds the board, and the failure past the hold (ND21)", async () => {
  const { default: Status } = await import("../mods/shprd-status/main.js");
  herdr.setSpaces([{ id: "s1", active: true, folder: "/repo/demo", branch: "main" }]);
  const bar = new Status();
  bar.cx = { notify() {} };
  bar.service = { record: { port: 1 } };
  bar.state = { run: { id: "r" }, tasks: [{ id: "T1", status: "ready" }] };
  bar.failure = null;
  bar.holding = "Reconnecting…";
  assert.match(await drawn(bar), /Reconnecting…/);
  bar.holding = null;
  bar.failure = "the service said 500";
  assert.match(await drawn(bar), /the service said 500/);
});

test("the Tasks pane keeps its rows under the held line, then under the failure past the hold (ND21)", async () => {
  const { default: Tasks } = await import("../mods/shprd-tasks/main.js");
  const { RepoCache } = await import("../mods/lib/client.js");
  herdr.setSpaces([{ id: "sp", active: true, folder: "/work/shop" }]);
  const pane = new Tasks();
  pane.cx = { notify() {}, timer: { after() {} } };
  pane.cache = new RepoCache();
  pane.shownKey = pane.cache.key();
  const old = Date.now() - 20 * 60 * 60 * 1000;
  pane.cache.set("/work/shop", {
    seq: 1,
    spaces: [{ id: "sp", name: "shop", folder: "/work/shop" }],
    tasks: [{ id: "T1", title: "Row one", status: "queued", derived: { status: "needs_you" }, added_at_ms: old, touched_at_ms: old }],
    needs: [{ seq: 1, task: "T1", body: "decide", default_action: "x", kind: "decision", actions: ["drop"] }],
  });
  pane.sync();
  pane.counts = new Map();
  pane.busy = new Map();
  pane.actionError = null;
  Object.assign(pane, {
    shut: new Set(), filter: "all", doneOpen: false, olderOpen: false, allDone: false, groupBy: "you",
    chips: [], view: "tasks", clearing: null, adding: false, searching: false,
    query: inputState({ placeholder: "Filter tasks" }), handle: {},
  });
  pane.failure = null;
  pane.holding = "Reconnecting…";
  let text = await drawn(pane);
  assert.match(text, /Reconnecting…/);
  assert.match(text, /Row one/);
  pane.holding = null;
  pane.failure = "the service said 500";
  text = await drawn(pane);
  assert.match(text, /the service said 500/, "the failure line");
  assert.match(text, /Row one/, "the rows are still drawn under it");
});

test("the tab bar says why its pills are stale (ND21)", async () => {
  const { default: Tabs } = await import("../mods/shprd-tabs/main.js");
  herdr.setSpaces([{ id: "s1", active: true, folder: "/repo/demo", tabs: [{ id: "t1", name: "zsh", active: true, panes: 1 }] }]);
  const bar = new Tabs();
  bar.cx = { notify() {} };
  bar.state = board;
  bar.settings = null;
  bar.icons = {};
  bar.failure = null;
  bar.holding = "Reconnecting…";
  assert.match(await drawn(bar), /Reconnecting…/);
  bar.holding = null;
  bar.failure = "the service said 500";
  assert.match(await drawn(bar), /the service said 500/);
});
