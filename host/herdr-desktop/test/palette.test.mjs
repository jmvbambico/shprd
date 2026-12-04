// shprd's entries in Herdr's command palette: the list (held to mod.json), the pick lists,
// and what each entry's action does. Accept opens the same dialog the Tasks pane opens.

import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { PALETTE, jumpItems, pickMode, pickTarget } from "../mods/lib/jump.js";
import { PICK_KEY, paletteCommand, runPick } from "../mods/lib/panel.js";
import { OVERLAYS, RUNS, SHARED } from "./stub-herdr.js";

const STATE = JSON.parse(readFileSync(new URL("./fixtures/state.json", import.meta.url), "utf8"));

test("the palette lists Accept task…, Open task… and New task…, and mod.json says the same", () => {
  assert.deepEqual(PALETTE.map((e) => e.title), ["shprd: Accept task…", "shprd: Open task…", "shprd: New task…"]);
  const mod = JSON.parse(readFileSync(new URL("../mods/shprd-tabs/mod.json", import.meta.url), "utf8"));
  assert.deepEqual(mod.palette, PALETTE);
  assert.ok(PALETTE.every((e) => e.command.startsWith("shprd-tabs.")));
});

test("Accept lists only Ready tasks, Open every live task, never a space", () => {
  const accept = jumpItems(STATE, [], "", "accept");
  assert.deepEqual(accept.map((i) => i.id), ["T2"]);
  const open = jumpItems(STATE, [], "", "open");
  assert.ok(open.length > 1 && open.every((i) => i.kind === "task"));
  assert.ok(open.some((i) => i.id === "T2"));
});

test("New task opens the add-task form request, as the keys do", () => {
  RUNS.length = 0;
  SHARED.delete("tasks.add");
  assert.equal(paletteCommand("palette-new"), true);
  assert.equal(typeof SHARED.get("tasks.add").at, "number");
});

test("Accept and Open ask Jump to open in their mode, once and fresh", () => {
  for (const mode of ["accept", "open"]) {
    RUNS.length = 0;
    assert.equal(paletteCommand(`palette-${mode}`), true);
    assert.equal(SHARED.get(PICK_KEY).mode, mode);
    assert.deepEqual(RUNS.at(-1), { name: "mod.open", args: { name: "shprd-jump" } });
    assert.equal(pickMode(SHARED.get(PICK_KEY)), mode);
  }
  assert.equal(pickMode({ mode: "open", at: Date.now() - 60_000 }), null);
  assert.equal(pickMode({ mode: null, at: Date.now() }), null);
  assert.equal(paletteCommand("new-task"), false);
});

test("picking in Accept opens the Accept dialog with the Tasks pane's press", () => {
  const row = jumpItems(STATE, [], "", "accept")[0];
  OVERLAYS.length = 0;
  runPick(pickTarget("accept", row), STATE.tasks.find((t) => t.id === "T2"));
  const dialog = OVERLAYS.at(-1);
  assert.equal(dialog.mod, "shprd-accept");
  assert.equal(dialog.modal, true);
  assert.equal(dialog.props.task, "T2");
  assert.equal(dialog.props.press, "task.accept");
});

test("picking in Open opens the task's tab, not a dialog", () => {
  const row = jumpItems(STATE, [], "", "open").find((i) => i.id === "T1");
  OVERLAYS.length = 0;
  RUNS.length = 0;
  runPick(pickTarget("open", row), null, null);
  assert.equal(OVERLAYS.length, 0);
  assert.ok(RUNS.some((c) => c.name === "tab.new" || c.name === "tab.select"), JSON.stringify(RUNS));
});
