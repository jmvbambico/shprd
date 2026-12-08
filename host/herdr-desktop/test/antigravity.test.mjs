// Antigravity (`agy`, vendor google) in the desktop's Settings: the program is
// offered by the pickers, its models and permission modes are listed in the
// model menu, and its vendor counts as different from the others for review.
//
//   node --import ./test/boot.mjs --test test/
//
// `fixtures/antigravity-program.json` is the roster entry `shprd serve` builds
// from data/harness/antigravity.toml for agy 1.5.25 (the four models `agy models`
// lists, the `--effort` levels, the modes of `[permissions]`); it is added to the
// roster fixture here, so the other tests' program order is unchanged.

import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

import * as herdr from "herdr";
import { record, walk, click } from "gpui-kit";

import ModelMenu from "../mods/shprd-models/main.js";
import {
  detectedPrograms,
  menusOf,
  nextLineProgram,
  programChoices,
  programOf,
  reviewBlocks,
} from "../mods/lib/settings.js";
import { OWN_HARNESS_ICONS, harnessIcons } from "../mods/lib/panel.js";

const fixture = (name) =>
  JSON.parse(readFileSync(fileURLToPath(new URL(`./fixtures/${name}`, import.meta.url)), "utf8"));
const ROSTER = fixture("roster.json");
ROSTER.programs.unshift(fixture("antigravity-program.json"));
const SETTINGS = fixture("settings.json");

const cx = {
  sleep: () => new Promise(() => {}),
  notify: () => {},
  focus_handle: () => ({ focus: () => {} }),
  spawn: () => ({ cancel: () => {} }),
  timer: { after: () => ({ cancel: () => {} }), every: () => ({ cancel: () => {} }) },
};

test("the program picker offers Antigravity, a google program", () => {
  const choices = programChoices(ROSTER);
  assert.deepEqual(choices[0], { value: "antigravity", label: "Antigravity", hint: "google" });
  assert.equal(programOf(ROSTER, "antigravity").vendor, "google");
  assert.ok(detectedPrograms(ROSTER).some((program) => program.id === "antigravity"));
});

test("Antigravity's tab lists its models, its levels and its permission modes", () => {
  const menus = menusOf(ROSTER);
  assert.ok(menus.order.includes("antigravity"));
  const agy = menus.programs.antigravity;
  assert.deepEqual(
    agy.models.map((model) => model.id),
    ["gemini-4-hydrogen-high", "gemini-4-hydrogen-xhigh", "gemini-4-hydrogen-medium", "gemini-4-hydrogen-low"],
  );
  assert.deepEqual(agy.efforts, ["low", "medium", "high", "xhigh", "max"]);
  assert.deepEqual(
    agy.perms.map((mode) => mode.id),
    ["plan", "accept-edits", "auto", "sandbox", "full"],
  );
  assert.equal(agy.defaultPerm, "plan");
});

test("the model menu draws Antigravity's models and picking it switches the tab", () => {
  herdr.reset();
  record(true);
  const menus = menusOf(ROSTER);
  herdr.setProps({
    mode: "models",
    key: "line:worker:0",
    overlay: "ov-9",
    current: { agent: "claude", model: "haiku", effort: null, fast: false, perm: null },
    menus,
    icons: {},
    width: 460,
    height: 500,
    taken: [],
  });
  const menu = new ModelMenu();
  menu.init({}, cx);
  const ids = () => walk(menu.render()).map((node) => node.idv).filter(Boolean);
  assert.ok(click(menu.render(), "program-select").stopped);
  assert.ok(ids().includes("program-antigravity"), "Antigravity is in the dropdown");
  assert.ok(click(menu.render(), "program-antigravity").stopped);
  assert.equal(menu.tab, "antigravity");
  assert.ok(ids().some((id) => id.startsWith("m-antigravity-")), "its models are listed");
});

test("a reviewer cannot be Antigravity when the worker is, and can be when the worker is Claude", () => {
  const document = structuredClone(SETTINGS);
  const row = document.values.find((entry) => entry.key === "roles.worker.agent");
  row.value = "antigravity";
  const blocked = reviewBlocks(document, ROSTER, "reviewer", 0);
  assert.deepEqual(Object.keys(blocked), ["antigravity"]);
  assert.match(blocked.antigravity, /same vendor as a Worker/);
  assert.notEqual(nextLineProgram(document, ROSTER, "reviewer"), "antigravity");
  row.value = "claude";
  assert.equal(reviewBlocks(document, ROSTER, "reviewer", 0).antigravity, undefined);
});

test("Herdr has no icon for Antigravity, so shprd's own is used and Herdr's wins when it has one", () => {
  assert.ok(OWN_HARNESS_ICONS.antigravity.icon.endsWith("/antigravity.svg"));
  assert.deepEqual(harnessIcons([]).antigravity, OWN_HARNESS_ICONS.antigravity);
  const herdrs = harnessIcons([{ key: "antigravity", icon: "x.svg", tint: false }]);
  assert.equal(herdrs.antigravity.icon, "x.svg");
});
