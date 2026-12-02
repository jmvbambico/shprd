// The desktop survives a slow read or a restart (P11): the client and the board are kept
// through a missed read, a press with no client looks for the service, a write that
// hears nothing frees its control, and a Review ends with its card.
//
//   node --import ./test/boot.mjs --test test/

import test, { afterEach } from "node:test";
import assert from "node:assert/strict";

import * as herdr from "herdr";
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
