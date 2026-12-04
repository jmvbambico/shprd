// The layout's Look options as shprd's mods read them: Space marks, Helpers, and
// the shape of the options the layout declares.

import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { spaceMark } from "../mods/lib/spaces.js";
import { foldHelpers } from "../mods/lib/tree.js";
import { surfaceInk } from "../mods/lib/tokens.js";

const layout = JSON.parse(readFileSync(new URL("../layouts/shprd.json", import.meta.url), "utf8"));

test("the layout declares the four Look options, with shprd's own space marks", () => {
  assert.deepEqual(Object.keys(layout.options), ["pane_gaps", "sidebar_button", "space_marks", "helpers"]);
  assert.equal(layout.options.pane_gaps.default, "off");
  assert.deepEqual(layout.options.pane_gaps.choices.map((c) => c.value), ["off", "4", "8", "12"]);
  assert.equal(layout.options.space_marks.default, "dots");
  assert.deepEqual(layout.options.space_marks.choices.map((c) => c.value), ["dots", "letters", "none"]);
  assert.equal(layout.options.sidebar_button.default, "rail");
  assert.equal(layout.options.helpers.default, "show");
  assert.deepEqual(layout.cloned_from, { name: "main", version: "0.1.20" });
});

test("the layout keeps its status row and its panels", () => {
  const ids = [];
  const walk = (node) => {
    ids.push(node.id);
    (node.children ?? []).forEach(walk);
  };
  walk(layout);
  for (const id of ["status", "tasks-list", "tasks-thread", "files", "changes", "sheet"]) assert.ok(ids.includes(id), id);
  assert.match(JSON.stringify(layout), /"mod":"shprd-status"/);
  assert.equal(layout.options.pane_gaps.set["8"].main.content.pane.gap, 8);
});

test("a space mark is a dot, a letter, or nothing", () => {
  assert.equal(spaceMark("shprd · jmanager", "none"), null);
  assert.equal(spaceMark("shprd · jmanager", "dots").kind, "dot");
  assert.equal(spaceMark("shprd · jmanager", "bogus").kind, "dot");
  const letter = spaceMark("shprd · jmanager", "letters");
  assert.equal(letter.kind, "letter");
  assert.equal(letter.text, "J");
  assert.equal(spaceMark("🚀 launch", "letters").text, "🚀");
  assert.equal(spaceMark("jmanager", "dots").color, spaceMark("jmanager", "letters").color);
});

const rows = [
  { kind: "agent", id: "c", space: "s", task: null, state: "working" },
  { kind: "agent", id: "w1", space: "s", task: "T-1", state: "working" },
  { kind: "agent", id: "w2", space: "s", task: "T-2", state: "needs_you" },
  { kind: "agent", id: "w3", space: "s", task: "T-3", state: "idle" },
];

test("helpers show untouched by default and fold when the layout says so", () => {
  assert.deepEqual(foldHelpers(rows), rows);
  const folded = foldHelpers(rows, { mode: "folded" });
  assert.deepEqual(folded.map((r) => r.id), ["c", "fold-s", "w2"]);
  assert.equal(folded[1].folded, true);
  assert.equal(folded[1].name, "3 helpers");
});

test("the person's own fold per space wins over the option", () => {
  assert.deepEqual(foldHelpers(rows, { mode: "folded", overrides: { s: false } }).map((r) => r.id), ["c", "fold-s", "w1", "w2", "w3"]);
  assert.deepEqual(foldHelpers(rows, { mode: "show", overrides: { s: true } }).map((r) => r.id), ["c", "fold-s", "w2"]);
});

test("ink on a program's surface is legible both ways", () => {
  assert.equal(surfaceInk({ x: 1 }, "#000000").foreground, "#ffffff");
  assert.equal(surfaceInk({ x: 1 }, "#ffffff").foreground, "#000000");
  assert.equal(surfaceInk({ x: 1 }, "#101010").x, 1);
});

test("a panel is flush with pane gaps off and its own card with gaps on, read live", async () => {
  const { setLayoutOptions } = await import("./stub-herdr.js");
  const { flushPanel } = await import("../mods/lib/panel.js");
  setLayoutOptions({});
  assert.equal(flushPanel(), true);
  setLayoutOptions({ pane_gaps: "off" });
  assert.equal(flushPanel(), true);
  for (const gap of ["4", "8", "12"]) {
    setLayoutOptions({ pane_gaps: gap });
    assert.equal(flushPanel(), false, gap);
  }
  setLayoutOptions({});
});
