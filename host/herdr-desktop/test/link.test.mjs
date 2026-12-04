// A Cmd-click on a task id or a task's pull request opens that task's tab; an unknown id
// and an ordinary URL pass to Herdr's default handling.
//
//   node --import ./test/boot.mjs --test test/

import test, { beforeEach } from "node:test";
import assert from "node:assert/strict";

import * as herdr from "herdr";
import { handleClick, taskForLink } from "../mods/lib/link.js";

const STATE = {
  spaces: [{ id: "api", name: "api", folder: "/work/api", herdr_id: "sp2" }],
  tasks: [
    { id: "SHP-188", space: "api", status: "working" },
    { id: "SHP-9", space: "api", status: "integrated", pr: { number: 12, state: "merged", url: "https://github.com/o/r/pull/12" } },
  ],
};
const board = async () => STATE;
const SPACES = [{ id: "sp2", folder: "/work/api", active: true, tabs: [{ id: "tab-main", name: "Assistant", active: true }] }];
const click = (link) => ({ link, source: { terminal: "t1", machine: null, cwd: "/work/api", pane: "p1", tab: "tab-main", space: "sp2" } });

beforeEach(() => {
  herdr.reset();
  herdr.setPanes([]);
  herdr.setSpaces(structuredClone(SPACES));
});

test("a known task id opens its tab", async () => {
  const answer = await handleClick(click({ kind: "file", raw: "SHP-188", path: null }), { board });
  assert.equal(answer, "handled");
  assert.equal(herdr.RUNS.filter((r) => r.name === "tab.new").length, 1);
});

test("an id inside a longer line of text is found", () => {
  assert.equal(taskForLink({ kind: "file", raw: "see SHP-188," }, STATE.tasks), "SHP-188");
});

test("an unknown id passes", async () => {
  assert.equal(await handleClick(click({ kind: "file", raw: "SHP-999", path: null }), { board }), "pass");
  assert.equal(herdr.RUNS.filter((r) => r.name === "tab.new").length, 0);
});

test("a task's pull request URL opens that task", async () => {
  assert.equal(taskForLink({ kind: "url", raw: "x", url: "https://github.com/o/r/pull/12" }, STATE.tasks), "SHP-9");
  assert.equal(taskForLink({ kind: "url", raw: "x", url: "https://github.com/o/r/pull/12/files" }, STATE.tasks), "SHP-9");
  const answer = await handleClick(click({ kind: "url", raw: "x", url: "https://github.com/o/r/pull/12" }), { board });
  assert.equal(answer, "handled");
});

test("an ordinary URL or another pull request passes", async () => {
  assert.equal(await handleClick(click({ kind: "url", raw: "x", url: "https://example.com/docs" }), { board }), "pass");
  assert.equal(await handleClick(click({ kind: "url", raw: "x", url: "https://github.com/o/r/pull/77" }), { board }), "pass");
  assert.equal(herdr.RUNS.filter((r) => r.name === "tab.new").length, 0);
});

test("a board that cannot be read passes", async () => {
  const answer = await handleClick(click({ kind: "file", raw: "SHP-188" }), { board: async () => { throw new Error("down"); } });
  assert.equal(answer, "pass");
});

test("a GitLab or Bitbucket pull request URL of a task opens it too", () => {
  const tasks = [
    { id: "SHP-3", pr: { url: "https://gitlab.com/g/p/-/merge_requests/5" } },
    { id: "SHP-4", pr: { url: "https://bitbucket.org/w/r/pull-requests/8" } },
  ];
  assert.equal(taskForLink({ kind: "url", url: "https://gitlab.com/g/p/-/merge_requests/5/diffs" }, tasks), "SHP-3");
  assert.equal(taskForLink({ kind: "url", url: "https://bitbucket.org/w/r/pull-requests/8" }, tasks), "SHP-4");
  assert.equal(taskForLink({ kind: "url", url: "https://gitlab.com/g/p/-/merge_requests/55" }, tasks), null);
});
