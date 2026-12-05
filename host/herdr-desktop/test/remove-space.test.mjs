// SHP-195: Remove space does nothing and says so when no service answers (MD1);
// only New space brings a removed folder back (MD2).

import test from "node:test";
import assert from "node:assert/strict";

import { Client } from "../mods/lib/client.js";

const cx = {
  sleep: () => new Promise(() => {}),
  notify: () => {},
  spawn: () => {},
  focus_handle: () => ({ focus: () => {} }),
  timer: { after: () => ({ cancel: () => {} }), every: () => ({ cancel: () => {} }) },
};

const NOT_ANSWERING = "shprd is not answering; the space was not removed";

async function spacesMod() {
  const herdr = await import("herdr");
  const { default: Spaces } = await import("../mods/shprd-spaces/main.js");
  herdr.reset();
  const mod = new Spaces();
  mod.init({}, cx);
  return { herdr, mod };
}

test("MD1: yesRemove with no service closes nothing and says shprd is not answering", async () => {
  const { herdr, mod } = await spacesMod();
  mod.client = null;
  herdr.setSpaces([{ id: "sp1", folder: "/a/shop", active: true }]);
  await mod.yesRemove({ overlay: "ov", space: "sp1", folder: "/a/shop" });
  assert.deepEqual(herdr.RUNS.filter((c) => c.name === "space.close"), []);
  assert.deepEqual(herdr.CLOSED, [], "the dialog stays up");
  assert.deepEqual(herdr.SHARED.get("spaces.removal"), { busy: false, refusal: NOT_ANSWERING });
});

test("MD1: yesRemove with a service forgets the folder, then closes the space by id and by folder", async () => {
  const { herdr, mod } = await spacesMod();
  const removed = [];
  mod.client = { removeRepo: async (f) => removed.push(f) };
  herdr.setSpaces([
    { id: "sp1", folder: "/a/shop", active: true },
    { id: "sp7", folder: "/a/shop/", active: false },
    { id: "sp2", folder: "/a/other", active: false },
  ]);
  await mod.yesRemove({ overlay: "ov", space: "sp1", folder: "/a/shop" });
  assert.deepEqual(removed, ["/a/shop"]);
  assert.deepEqual(
    herdr.RUNS.filter((c) => c.name === "space.close").map((c) => c.args.id).sort(),
    ["sp1", "sp7"],
  );
});

function recorder() {
  const calls = [];
  const fetch = async (url, init) => {
    calls.push({ url, body: init.body ? JSON.parse(init.body) : null });
    return { ok: true, status: 200, json: async () => ({ id: "r1", dir: "/d" }), text: async () => "{}" };
  };
  const client = new Client(
    { base: "http://127.0.0.1:1", dir: "/d", record: { id: "x" }, token: "t" },
    { fetch },
  );
  return { calls, client };
}

test("MD2: a pane showing a folder registers without the restore flag", async () => {
  const { calls, client } = recorder();
  await client.register("/a/shop");
  assert.deepEqual(calls.at(-1).body, { folder: "/a/shop" });
  client.folder = "/a/shop";
  client.wakeCoordinator({ live_agents: [] });
  await new Promise((r) => setTimeout(r, 10));
  assert.deepEqual(calls.at(-1).body, { folder: "/a/shop" });
});

test("MD2: New space registers its folder with the restore flag", async () => {
  const herdr = await import("herdr");
  const { default: NewSpace } = await import("../mods/shprd-newspace/main.js");
  herdr.reset();
  const mod = new NewSpace();
  mod.init({}, cx);
  const { calls, client } = recorder();
  mod.client = client;
  await mod.restoreRepo("/a/shop");
  assert.deepEqual(calls.at(-1).body, { folder: "/a/shop", restore: true });
});

// SHP-272: a space whose folder was deleted from a temp dir is offered for removal.
import { GONE, inTempDir, menuItems as spaceMenuItems } from "../mods/lib/spaces.js";

test("only temp-dir folders are offered for removal, and the menu says the folder is gone", () => {
  assert.equal(inTempDir("/private/tmp/shprd-x"), true);
  assert.equal(inTempDir("/tmp/a/b"), true);
  assert.equal(inTempDir("/var/folders/ab/T/x"), true);
  assert.equal(inTempDir("/Users/me/projects/x"), false);
  assert.equal(inTempDir("/Volumes/usb/x"), false);
  assert.equal(inTempDir("/private/tmpfoo"), false);
  assert.equal(inTempDir("/Volumes/t/x", "/Volumes/t"), true);
  assert.deepEqual(spaceMenuItems({ served: true, gone: true }), [{ id: "remove", label: `Remove space… (${GONE})` }]);
  assert.equal(spaceMenuItems({ plain: true, gone: true }).at(-1).label, `Remove space… (${GONE})`);
  assert.equal(spaceMenuItems({ plain: true }).at(-1).label, "Remove space…");
});
