// The desktop's fixtures must model the service that exists (D49): `api-state.json`
// is a real `GET /api/state` from a private `shprd serve` over a throwaway repo
// (run m99, three fake "shprd test" tasks, captured 2026-12-01 from this branch's
// build), and every fixture's task statuses are the service's own words
// (`crates/shprd-core/src/state.rs`). A board has exactly one space (`live.rs`).

import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { fileURLToPath } from "node:url";

import { isOver } from "../mods/lib/board.js";
import { STATUS_TABLE } from "../mods/lib/status-table.js";

const dir = fileURLToPath(new URL("./fixtures/", import.meta.url));
const WORDS = ["queued", "working", "reported", "passed", "failed", "integrated", "dropped"];
const load = (name) => JSON.parse(readFileSync(dir + name, "utf8"));

test("the captured /api/state has one space and only service words", () => {
  const state = load("api-state.json");
  assert.equal(state.spaces.length, 1);
  for (const task of state.tasks) {
    assert.ok(WORDS.includes(task.status), task.status);
    assert.ok(task.derived.status in STATUS_TABLE, task.derived.status);
    assert.equal(isOver(task), false);
    assert.equal(task.space, state.spaces[0].id);
  }
});

test("every fixture's task statuses are service words", () => {
  for (const name of readdirSync(dir).filter((n) => n.endsWith(".json"))) {
    for (const task of load(name).tasks ?? []) {
      if (typeof task.status !== "string") continue;
      assert.ok(WORDS.includes(task.status), `${name}: ${task.status}`);
    }
  }
});
