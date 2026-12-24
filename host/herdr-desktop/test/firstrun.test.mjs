// The first-run checklist (SHP-21): GitHub sign-in, the first commit, a GitHub repo
// for a new space, and the one-vendor line.

import test from "node:test";
import assert from "node:assert/strict";

import {
  FIRST_RUN_WORDS,
  createGithubRepo,
  ghSignedIn,
  hasNoCommit,
  makeFirstCommit,
  offersGithub,
  openAgentLogin,
  openGhLogin,
  sameVendorLine,
} from "../mods/lib/firstrun.js";
import { checklistRows } from "../mods/lib/welcome.js";

const roster = (...programs) => ({ programs });
const claude = { id: "claude", name: "Claude Code", installed: true, vendor: "anthropic", signin_hint: "claude auth login" };
const codex = { id: "codex", name: "Codex", installed: true, vendor: "openai", signin_hint: "codex login" };
const pi = { id: "pi", name: "pi", installed: false, vendor: "multi" };

test("gh signed out is told plainly, installed-or-not is never called signed out", async () => {
  assert.equal(await ghSignedIn(async () => ({ code: 0 })), true);
  assert.equal(await ghSignedIn(async () => ({ code: 1 })), false);
  assert.equal(await ghSignedIn(async () => ({ code: 127 })), null, "no gh: unknown");
  assert.equal(await ghSignedIn(async () => Promise.reject(new Error("x"))), null);
  assert.equal(FIRST_RUN_WORDS.ghOut, "No GitHub sign-in: tasks merge locally");
});

test("Sign in opens a pane that runs the login", () => {
  const calls = [];
  const run = (name, args) => calls.push({ name, args });
  openGhLogin(run);
  assert.equal(calls[0].name, "tab.new");
  assert.deepEqual(calls[0].args.argv, ["/bin/zsh", "-lic", "gh auth login"]);
  openAgentLogin(run, claude);
  assert.deepEqual(calls[1].args.argv.slice(-1), ["claude auth login"]);
  assert.equal(openAgentLogin(run, pi), null, "no hint, no pane");
});

test("a repository with no commit is found, and the first commit is made without git jargon", async () => {
  const seen = [];
  const exec = (head) => async (cmd, args) => {
    seen.push(args.join(" "));
    if (args[0] === "rev-parse" && args[1] === "--is-inside-work-tree") return { code: 0, stdout: "true\n" };
    return { code: head ? 0 : 128, stdout: "" };
  };
  assert.equal(await hasNoCommit(exec(false), "/r"), true);
  assert.equal(await hasNoCommit(exec(true), "/r"), false);
  assert.equal(await hasNoCommit(async () => ({ code: 128, stdout: "" }), "/r"), null, "not a repo");
  await makeFirstCommit(async (cmd, args) => (seen.push(args.join(" ")), { code: 0 }), "/r");
  assert.ok(seen.at(-1).includes("commit -q --allow-empty -m First commit"));
  await assert.rejects(
    makeFirstCommit(async () => ({ code: 1, stderr: "Author identity unknown\n" }), "/r"),
    /Couldn't make the first commit: Author identity unknown/,
  );
});

test("Create GitHub repo is offered only for a repo with gh signed in, and runs gh repo create", async () => {
  assert.equal(offersGithub(true, true), true);
  assert.equal(offersGithub(true, false), false);
  assert.equal(offersGithub(true, null), false);
  assert.equal(offersGithub(false, true), false);
  let got = null;
  await createGithubRepo(async (_c, args, options) => ((got = { args, options }), { code: 0 }), "/home/me/shop");
  assert.deepEqual(got.args.slice(-9), ["repo", "create", "shop", "--private", "--source", ".", "--remote", "origin", "--push"]);
  assert.equal(got.options.cwd, "/home/me/shop");
  await assert.rejects(createGithubRepo(async () => ({ code: 1, stderr: "name taken" }), "/x/shop"), /Couldn't create the GitHub repo: name taken/);
});

test("one detected vendor says review will be same-vendor, two or none say nothing", () => {
  assert.equal(sameVendorLine(roster(claude, pi)), "Only Anthropic agents were found, so review will be same-vendor.");
  assert.equal(sameVendorLine(roster(claude, codex)), null);
  assert.equal(sameVendorLine(roster(pi)), null);
  assert.equal(sameVendorLine(null), null);
});

test("the Welcome card is a checklist with Sign in buttons", () => {
  const rows = checklistRows({ ghIn: false, noCommit: true, roster: roster(claude, pi) });
  const by = Object.fromEntries(rows.map((row) => [row.id, row]));
  assert.equal(by.gh.text, FIRST_RUN_WORDS.ghOut);
  assert.equal(by.gh.action.id, "gh-login");
  assert.equal(by.commit.action.label, "Make the first commit");
  assert.equal(by["agent-claude"].action.id, "agent-login:claude");
  assert.equal(by["agent-pi"], undefined, "an undetected program has no row");
  assert.match(by.vendor.text, /same-vendor/);
  assert.deepEqual(checklistRows({}), [], "nothing known, nothing drawn");
  assert.equal(checklistRows({ ghIn: true }).at(0).action, null);
  assert.equal(checklistRows({ roster: roster() }).at(0).id, "agents");
});
