// The optimistic layer (SHPR-81): a pressed action shows in every pane at once,
// holds against a refresh that still shows the old state, steps aside for the
// outcome, and rolls back with one plain line.
//
//   node --import ./test/boot.mjs --test test/

import test, { beforeEach } from "node:test";
import assert from "node:assert/strict";

import * as herdr from "herdr";
import { RepoCache, press } from "../mods/lib/client.js";
import * as opt from "../mods/lib/optimistic.js";
import { counts, rowActions, secondLine, runShort } from "../mods/lib/board.js";
import { graphRows } from "../mods/lib/tree.js";

const FOLDER = "/work/shop";
beforeEach(() => herdr.SHARED.clear());

const task = (id, status, word, extra = {}) => ({ id, title: `Task ${id}`, status, derived: { status: word }, deps: [], ...extra });
const board = () => ({
  run: { id: "r1", integration_branch: "integration/m1" },
  tasks: [task("A", "passed", "ready"), task("B", "queued", "queued", { deps: ["A"] }), task("C", "working", "working")],
  needs: [{ seq: 1, task: "A", body: "A is ready to land" }],
});

function cacheWith(raw) {
  const cache = new RepoCache();
  cache.set(FOLDER, raw);
  return cache;
}

test("Accept moves the row to Merging at once and starts the task that waited on it", () => {
  const raw = board();
  const cache = cacheWith(raw);
  const op = opt.begin({ kind: "task.accept", tasks: ["A"], board: raw, folder: FOLDER });
  assert.ok(op);
  const shown = cache.get(FOLDER);
  const by = (id) => shown.tasks.find((t) => t.id === id);
  assert.equal(by("A").derived.status, "merging");
  assert.equal(secondLine(by("A")), "Merging…");
  assert.equal(by("B").derived.status, "working", "the dependent shows as starting");
  assert.equal(secondLine(by("B")), "Starting…");
  assert.deepEqual(rowActions(by("A")), [], "no pill left on a merging row");
  assert.equal(shown.needs.length, 0, "its escalation card is gone from the chat");
  // The status bar counts what the panes now show.
  assert.ok(counts(shown).working > counts(raw).working, "the bar counts the dependent as working");
  assert.match(runShort(shown), /working/);
  // The service's own board is untouched.
  assert.equal(cache.raw(FOLDER).tasks[0].derived.status, "ready");
  assert.equal(raw.tasks[0].derived.status, "ready");
});

test("the Graph shows the pending word, and every pane that reads the shared list sees the same", () => {
  const raw = board();
  opt.begin({ kind: "task.accept", tasks: ["A"], board: raw, folder: FOLDER });
  const other = cacheWith(raw); // another pane's cache of the same board
  const rows = graphRows(other.get(FOLDER));
  assert.equal(rows.find((r) => r.id === "A").word, "Merging…");
  assert.equal(rows.find((r) => r.id === "B").word, "Starting…");
});

test("Review says Reviewing until the card closes", () => {
  const raw = board();
  const cache = cacheWith(raw);
  opt.startReview(raw.tasks[0], FOLDER);
  assert.equal(secondLine(cache.get(FOLDER).tasks[0]), "Reviewing…");
  assert.equal(cache.get(FOLDER).tasks[0].derived.status, "ready", "still Ready: Review decides nothing");
  opt.finishReview("A", FOLDER);
  assert.equal(cache.get(FOLDER).tasks[0].pending, undefined);
});

test("Stop shows Stopping…; Drop removes the row; an answered question's card goes", () => {
  const raw = board();
  const cache = cacheWith(raw);
  opt.begin({ kind: "task.stop", tasks: ["C"], board: raw, folder: FOLDER });
  const c = cache.get(FOLDER).tasks.find((t) => t.id === "C");
  assert.equal(secondLine(c), "Stopping…");
  assert.equal(c.derived.status, "needs_you");
  opt.begin({ kind: "task.drop", tasks: ["B"], board: raw, folder: FOLDER });
  assert.equal(cache.get(FOLDER).tasks.find((t) => t.id === "B").status, "dropped");
  opt.begin({ kind: "ask.answer", tasks: ["A"], board: raw, folder: FOLDER, extra: { ask: "q1", remaining: 1 } });
  assert.ok(opt.answeredAsks(FOLDER).has("A/q1"));
});

test("a refresh that still shows the old state does not undo it; one that shows the outcome wins", () => {
  const raw = board();
  const cache = cacheWith(raw);
  const op = opt.begin({ kind: "task.accept", tasks: ["A"], board: raw, folder: FOLDER });
  opt.confirm(op.id);
  // A refresh arrives with the same old state: still merging on screen.
  cache.set(FOLDER, board());
  assert.equal(cache.get(FOLDER).tasks[0].derived.status, "merging");
  // The next refresh shows the real outcome: Done, and nothing of the overlay is left on it.
  const landed = board();
  landed.tasks[0] = task("A", "integrated", "done");
  cache.set(FOLDER, landed);
  const a = cache.get(FOLDER).tasks[0];
  assert.equal(a.derived.status, "done");
  assert.equal(a.pending, undefined);
});

test("double presses are ignored, while a different verb on a confirmed task is a new decision", () => {
  const raw = board();
  const op = opt.begin({ kind: "task.accept", tasks: ["A"], board: raw, folder: FOLDER });
  assert.equal(opt.begin({ kind: "task.accept", tasks: ["A"], board: raw, folder: FOLDER }), null);
  assert.equal(opt.begin({ kind: "task.drop", tasks: ["A"], board: raw, folder: FOLDER }), null, "pending: no second verb");
  opt.confirm(op.id);
  assert.equal(opt.begin({ kind: "task.accept", tasks: ["A"], board: raw, folder: FOLDER }), null, "confirmed: same verb still a double press");
  assert.ok(opt.begin({ kind: "task.drop", tasks: ["A"], board: raw, folder: FOLDER }));
});

test("press: the effect shows before the service answers, a refusal rolls back with one plain line", async () => {
  const cache = cacheWith(board());
  const owner = { client: { folder: FOLDER }, cache, state: cache.get(FOLDER), cx: { notify() {} } };
  let seenBefore = null;
  const refused = await press(owner, {
    kind: "task.accept",
    tasks: ["A"],
    send: async () => {
      seenBefore = cache.get(FOLDER).tasks[0].derived.status;
      throw new Error("merge conflict in src/lib.rs");
    },
  });
  assert.equal(seenBefore, "merging", "the pane already showed Merging when the request went out");
  assert.equal(refused.ok, false);
  assert.equal(refused.error, "Accept A: merge conflict in src/lib.rs");
  assert.equal(owner.state.tasks[0].derived.status, "ready", "back to the true state");
  assert.equal(opt.errorLine(owner.state), "Accept A: merge conflict in src/lib.rs");
  const ok = await press(owner, { kind: "task.start", tasks: ["C"], send: async () => ({ ok: true }) });
  assert.equal(ok.ok, true);
});

test("a merge the service cannot do (a failed land after the confirm) rolls an Accept back with the reason", () => {
  const raw = board();
  const op = opt.begin({ kind: "task.accept", tasks: ["A"], board: raw, folder: FOLDER, now: 1000 });
  opt.confirm(op.id, 1000);
  const after = { ...board(), last_tick: { at_ms: 2000, failed: [{ step: "land", task: "A", error: "Couldn't merge A: conflict in src/lib.rs" }] } };
  const shown = opt.overlay(after, FOLDER, opt.read().ops, 2500);
  assert.equal(shown.tasks[0].derived.status, "ready");
  assert.equal(opt.errorLine(shown), "Couldn't merge A: conflict in src/lib.rs");
  // An old failure (before the press) is not this press's.
  const old = { ...board(), last_tick: { at_ms: 500, failed: [{ step: "land", task: "A", error: "x" }] } };
  assert.equal(opt.overlay(old, FOLDER, opt.read().ops, 2500).tasks[0].derived.status, "merging");
});

test("ops expire by their timestamps, and another repository's ops are not applied", () => {
  const raw = board();
  const op = opt.begin({ kind: "task.accept", tasks: ["A"], board: raw, folder: FOLDER, now: 0 });
  assert.equal(opt.overlay(raw, FOLDER, opt.read().ops, opt.PENDING_MS + 1).tasks[0].derived.status, "ready");
  assert.equal(opt.overlay(raw, "/work/blog", opt.read().ops, 1).tasks[0].derived.status, "ready");
  opt.confirm(op.id, 0);
  assert.equal(opt.overlay(raw, FOLDER, opt.read().ops, opt.ACCEPT_MS + 1).tasks[0].derived.status, "ready");
  assert.equal(counts(raw).total, 3);
});

test("an Accept whose merge the engine could not do shows the task as it is, with the engine's words", () => {
  const raw = board();
  const op = opt.begin({ kind: "task.accept", tasks: ["A"], board: raw, folder: FOLDER, now: 1000 });
  opt.confirm(op.id, 1000);
  // 20 s later the engine tried: the task is failed and says why.
  const after = board();
  after.tasks[0] = { ...task("A", "failed", "needs_you"), last_status: { message: "Waiting: Couldn't merge A: its work conflicts with the integration branch in 1 file" } };
  const shown = opt.overlay(after, FOLDER, opt.read().ops, 21_000);
  assert.equal(shown.tasks[0].derived.status, "needs_you", "the true state, not Merging");
  assert.equal(opt.errorLine(shown), "Couldn't merge A: its work conflicts with the integration branch in 1 file");
  // Still holding Merging at 20 s when the board has shown nothing yet.
  assert.equal(opt.overlay(board(), FOLDER, opt.read().ops, 21_000).tasks[0].derived.status, "merging");
});

test("a newer action on a confirmed task wins over the older one", () => {
  const raw = { tasks: [task("S", "queued", "to_do")] };
  const start = opt.begin({ kind: "task.start", tasks: ["S"], board: raw, folder: FOLDER });
  opt.confirm(start.id);
  const stop = opt.begin({ kind: "task.stop", tasks: ["S"], board: raw, folder: FOLDER });
  assert.ok(stop, "a different verb on a confirmed task is a new decision");
  const shown = opt.overlay(raw, FOLDER, opt.read().ops);
  assert.equal(shown.tasks[0].pending.label, "Stopping…");
});

test("a confirmed answer is not sent twice while its op lives", () => {
  const raw = board();
  const first = opt.begin({ kind: "ask.answer", tasks: ["A"], board: raw, folder: FOLDER, extra: { ask: "q1", remaining: 2 } });
  opt.confirm(first.id);
  assert.equal(opt.begin({ kind: "ask.answer", tasks: ["A"], board: raw, folder: FOLDER, extra: { ask: "q1", remaining: 2 } }), null);
});

test("SHPR-83: Accept pressed in the card a Review opened is not ignored (the Review op ends, the Accept starts)", async () => {
  const raw = board();
  const cache = cacheWith(raw);
  // The row's Review (a click), then the dialog's Accept (a click): the same task, one after the other.
  assert.ok(opt.startReview(raw.tasks[0], FOLDER));
  assert.equal(opt.startReview(raw.tasks[0], FOLDER), null, "a second Review press is still a double press");
  const owner = { client: { folder: FOLDER }, cache, state: null };
  let sent = 0;
  const out = await press(owner, { kind: "task.accept", tasks: ["A"], send: async () => (sent += 1, { ok: true }) });
  assert.equal(out.ignored, undefined, "the Accept is not turned away by the Review");
  assert.equal(out.ok, true);
  assert.equal(sent, 1);
  const live = opt.read(herdr.shared).ops.filter((op) => op.tasks.includes("A"));
  assert.deepEqual(live.map((op) => op.kind), ["task.accept"], "no Reviewing… is left under the Accept");
  assert.equal(opt.begin({ kind: "task.accept", tasks: ["A"], board: raw, folder: FOLDER }), null, "a second Accept is a double press");
});

test("a queued task with no dependency reads as queued in the Graph, whatever paths it shares", () => {
  const t3 = task("T3", "working", "working", { title: "mul and div" });
  const t4 = task("T4", "queued", "to_do", { title: "mod and pow" });
  const rows = graphRows({ tasks: [t3, t4], run: { id: "r1" } }).filter((r) => r.kind === "task");
  assert.equal(rows.find((r) => r.id === "T4").word, "queued");
  assert.equal(rows.find((r) => r.id === "T4").waits, false);
});

test("SHPR-83: a hand-in whose review kickoff was not delivered has a Retry review button, not Review or Accept", async () => {
  const stuck = task("T1", "reported", "needs_you", { derived: { status: "needs_you", need: "attention", reason: "review kickoff not delivered" } });
  const acts = rowActions(stuck);
  assert.deepEqual(acts.map((a) => [a.id, a.action]), [["retry_review", "task.review_again"], ["drop", null]]);
  // Pressing it goes through the optimistic layer like any verb.
  const raw = { run: { id: "r1" }, tasks: [stuck] };
  const cache = cacheWith(raw);
  const owner = { client: { folder: FOLDER }, cache, state: null };
  let sent = null;
  const out = await press(owner, { kind: "task.review_again", tasks: ["T1"], send: async () => (sent = "task.review_again", { ok: true }) });
  assert.equal(out.ok, true);
  assert.equal(sent, "task.review_again");
  // A passed task whose engine card is something else is unchanged.
  assert.equal(rowActions(task("T2", "passed", "ready"))[0].id, "review");
});

// -- D24: ops are never lost, a stalled Accept steps aside, an unanswered press ends --

test("two panes writing the list in the same beat both land (a compare on v with one retry)", () => {
  const raw = board();
  let store = null;
  let clobber = true;
  const get = () => store;
  // Another pane read before this one wrote and puts its own list over it just after:
  // the read-back names that pane, so this write is applied again on top of it.
  const put = (_key, value) => {
    store = value;
    if (clobber) {
      clobber = false;
      store = { v: value.v, by: "the other pane", ops: [{ id: "other", kind: "task.stop", folder: FOLDER, tasks: ["C"], items: [], phase: "pending", at: Date.now(), since: Date.now() }] };
    }
  };
  const op = opt.begin({ kind: "task.accept", tasks: ["A"], board: raw, folder: FOLDER, get, put });
  assert.ok(op);
  const ids = store.ops.map((entry) => entry.id).sort();
  assert.deepEqual(ids, [op.id, "other"].sort(), "neither op was dropped");
  assert.equal(store.v, 2);

  // A list that moved between the read and the write is read again before writing.
  let moved = true;
  let reads = 0;
  const shifting = () => {
    reads += 1;
    if (moved && reads === 2) {
      moved = false;
      store = { ...store, v: store.v + 1, by: "a third pane" };
    }
    return store;
  };
  opt.confirm(op.id, Date.now(), { get: shifting, put: (_k, value) => (store = value) });
  assert.equal(store.ops.find((entry) => entry.id === op.id).phase, "confirmed");
  assert.equal(store.v, 4, "written on top of the newer list");
});

test("a confirmed Accept that a later pass did not merge steps aside with that pass's words", () => {
  const raw = board();
  const cache = cacheWith(raw);
  const op = opt.begin({ kind: "task.accept", tasks: ["A"], board: raw, folder: FOLDER });
  const at = Date.now() - 20_000;
  opt.confirm(op.id, at);
  assert.equal(cache.get(FOLDER).tasks[0].derived.status, "merging", "no pass yet: it holds");
  // A pass that ended just after the confirm may have begun before it: not an answer.
  const early = { ...raw, last_tick: { at_ms: at + 1_000, steps: 1, failed: [] } };
  assert.equal(opt.resolved(opt.read().ops[0], early), "waiting");
  const later = {
    ...raw,
    tasks: [{ ...raw.tasks[0], derived: { status: "ready", reason: "the base is behind; sync first" } }, ...raw.tasks.slice(1)],
    last_tick: { at_ms: at + 10_000, steps: 3, failed: [] },
  };
  const shown = opt.overlay(later, FOLDER, opt.read().ops);
  assert.equal(shown.tasks[0].derived.status, "ready", "the row shows Accept again, now, not after a minute");
  assert.equal(opt.errorLine(shown), "Accepted A; not merged yet: the base is behind; sync first");
  // Landed meanwhile: the outcome wins and nothing is said.
  const landed = { ...later, tasks: [{ ...raw.tasks[0], status: "landed", derived: { status: "done" } }, ...raw.tasks.slice(1)] };
  assert.equal(opt.errorLine(opt.overlay(landed, FOLDER, opt.read().ops)), null);
});

test("a quiet board that moved past the press and still reads Ready steps an Accept aside (ND5)", () => {
  const raw = { ...board(), seq: 40 };
  const cache = cacheWith(raw);
  const op = opt.begin({ kind: "task.accept", tasks: ["A"], board: raw, folder: FOLDER });
  assert.equal(op.fromSeq, 40);
  opt.confirm(op.id, Date.now() - 10_000);
  // The same board: nothing moved, so it holds and nothing is claimed.
  assert.equal(opt.resolved(opt.read().ops[0], raw), "waiting");
  // The approval is in the log (seq moved) but the task still reads as at the press, and no
  // pass time is on the board (a 304 keeps the old one): it is held by something else.
  const after = { ...raw, seq: 41 };
  assert.equal(opt.resolved(opt.read().ops[0], after), "stalled");
  // Read as Merging by the service: the word changed, which is the outcome, not a stall.
  const merging = { ...after, tasks: [{ ...raw.tasks[0], derived: { status: "merging", reason: "Landing" } }, ...raw.tasks.slice(1)] };
  assert.equal(opt.resolved(opt.read().ops[0], merging), "waiting");
  assert.ok(cache);
});

test("a spawn verb is not called unanswered while its spawn can still be running (ND1)", () => {
  const raw = board();
  const now = Date.now();
  const start = opt.begin({ kind: "task.start", tasks: ["B"], board: raw, folder: FOLDER, now: now - 30_000 });
  assert.ok(start);
  assert.ok(opt.SPAWN_WRITE_MS > 60_000, "the spawn's own readiness wait is up to 60 s");
  assert.equal(opt.sweep(now), 0, "30 s into a start is not a failure");
  assert.equal(opt.read().ops.find((entry) => entry.id === start.id).phase, "pending");
  assert.equal(opt.sweep(now + 45_000), 1, "past the write's own deadline any pane ends it");
});

test("any pane ends a press nobody answered once it is past the write deadline", () => {
  const raw = board();
  const now = Date.now();
  const stuck = opt.begin({ kind: "task.stop", tasks: ["C"], board: raw, folder: FOLDER, now: now - opt.STALE_MS - 1 });
  const review = opt.startReview(raw.tasks[0], FOLDER, { now: now - opt.STALE_MS - 1 });
  const fresh = opt.begin({ kind: "task.start", tasks: ["B"], board: raw, folder: FOLDER, now: now - 1_000 });
  assert.ok(stuck && review && fresh);
  assert.equal(opt.sweep(now), 1);
  const ops = opt.read().ops;
  const by = (id) => ops.find((entry) => entry.id === id);
  assert.equal(by(stuck.id).phase, "failed");
  assert.equal(by(stuck.id).error, `Stop C: ${opt.UNANSWERED}`);
  assert.equal(by(review.id).phase, "pending", "a Review has no answer to wait for");
  assert.equal(by(fresh.id).phase, "pending", "a press still inside its write deadline is left to its pane");
  assert.equal(opt.sweep(now), 0, "nothing more to end: no write");
});

// -- SHP-148 ND6: a press is not dropped when another writer's list already holds it --

test("a read-back naming another writer whose list holds this op does not drop the press", () => {
  const raw = board();
  let store = null;
  let clobber = true;
  const get = () => store;
  const put = (_key, value) => {
    store = value;
    if (clobber) {
      // The other pane read after our put: its list already holds our op.
      clobber = false;
      store = { v: value.v, by: "the other pane", ops: [...value.ops] };
    }
  };
  const op = opt.begin({ kind: "task.accept", tasks: ["A"], board: raw, folder: FOLDER, get, put });
  assert.ok(op, "begin answers the op, so the press is sent");
  assert.equal(store.ops.filter((entry) => entry.id === op.id).length, 1);
});

test("ND6: a refused op is not put back by the next beat", () => {
  const raw = board();
  let store = null;
  const get = () => store;
  const put = (_key, value) => {
    store = value;
  };
  const now = Date.now();
  const op = opt.begin({ kind: "task.accept", tasks: ["A"], board: raw, folder: FOLDER, now, get, put });
  assert.ok(op);
  opt.fail(op.id, "refused", now + 100, { get, put });
  // The other runtime's write drops the failed entry; the refusal must not come back as pending.
  store = { v: store.v + 1, by: "the other runtime", ops: [] };
  opt.sweep(now + 1000, { get, put });
  assert.equal(store.ops.some((entry) => entry.id === op.id), false, "a refused op is not re-asserted");
});

test("ND6 scenario 2: an op another runtime's write overwrote is put back on the next beat", () => {
  const raw = board();
  let store = null;
  const get = () => store;
  const put = (_key, value) => {
    store = value;
  };
  const now = Date.now();
  const op = opt.begin({ kind: "task.accept", tasks: ["A"], board: raw, folder: FOLDER, now, get, put });
  assert.ok(op);
  // A second runtime that read the same version wrote last: our op is gone.
  store = { v: store.v + 1, by: "the other runtime", ops: [] };
  assert.equal(store.ops.some((entry) => entry.id === op.id), false);
  opt.sweep(now + 1000, { get, put });
  assert.equal(store.ops.filter((entry) => entry.id === op.id).length, 1, "the beat put it back");
  // An op that finished is not put back, and an old loss is left alone.
  opt.finish(op.id, { get, put });
  opt.sweep(now + 1500, { get, put });
  assert.equal(store.ops.some((entry) => entry.id === op.id), false);
});
