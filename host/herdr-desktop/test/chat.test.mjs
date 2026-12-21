// Unit tests for the coordinator's chat: the view model that folds a page into
// rows, and the panel that sends a turn.
//
//   node --import ./test/boot.mjs --test test/       (node 22+)
//   bun test --preload ./test/boot-bun.mjs test/     (bun)
//
// The pure half is `mods/lib/chat.js`; the panel half drives the mod's own
// `send` and `refresh` with a client that records its calls, so nothing here
// needs a window, a service or a transcript.

import { FocusPool } from "../mods/lib/focuspool.js";
import { readFileSync } from "node:fs";
import test from "node:test";
import assert from "node:assert/strict";

import * as herdr from "herdr";
import { record, walk } from "gpui-kit";
import Chat, { onScrollbar } from "../mods/shprd-chat/main.js";
import { changeFile, serviceFile } from "../mods/lib/client.js";
import { stopFollowing } from "../mods/lib/watch.js";
import {
  BUBBLE_MAX,
  CHAT_MOD,
  COORDINATOR,
  FOLD,
  FOLD_TALL,
  PARK_LABEL,
  WORDS,
  agentOf,
  coordinatorDown,
  firstCard,
  folding,
  literal,
  markdownOf,
  messageKey,
  segments,
  COPIED_MS,
  paneChat,
  taskOfTab,
  taskTerminal,
  safeLink,
  spaceOf,
  spaceOfTab,
  timeline,
  toolsSummary,
  agentLabel,
  typed,
  KEEP,
  NEAR_BOTTOM,
  WINDOW,
  WINDOW_STEP,
  anchorWindow,
  atBottom,
  growWindow,
  settle,
  shrinkWindow,
  windowed,
  bubble,
  splitQuote,
  empty,
  fold,
  foldOlder,
  header,
  latest,
  mine,
  nextCursor,
  outgoing,
  status,
  toolLine,
  when,
} from "../mods/lib/chat.js";
import { inputState, ScrollHandle } from "./stub-gpui.js";
import { forSpace, cards as cardsOf, dialogAnswers, questionCards } from "../mods/lib/asks.js";

/** A context that answers `cx.sleep`, `cx.notify`, `cx.spawn` and `cx.timer`. */
function context() {
  const every = [];
  const spawns = [];
  return {
    cx: {
      sleep: async () => {},
      notify: () => {},
      timer: {
        every: (ms, fn) => {
          every.push({ ms, fn });
          return { cancel: () => {} };
        },
      },
      spawn: (work) => {
        spawns.push(work);
        return { cancel: () => {} };
      },
    },
    every,
    spawns,
  };
}

/** One page as `GET /api/chat` answers it. */
function page(overrides = {}) {
  return {
    space: COORDINATOR,
    program: "pi",
    session: "s1",
    messages: [{ role: "assistant", text: "It landed T1.", tools: [], at_ms: 0 }],
    cursor: "s1@10",
    more: false,
    note: null,
    ...overrides,
  };
}

test("a page is appended to what the panel holds", () => {
  const first = fold(empty(), page());
  assert.equal(first.messages.length, 1);
  assert.equal(first.cursor, "s1@10");
  const second = fold(
    first,
    page({
      messages: [{ role: "user", text: "And T2?", tools: [] }],
      cursor: "s1@20",
    }),
  );
  assert.deepEqual(
    second.messages.map((message) => message.text),
    ["It landed T1.", "And T2?"],
  );
  assert.equal(second.cursor, "s1@20");
  assert.equal(second.program, "pi");
});

test("a new session starts the panel over rather than gluing two conversations", () => {
  const first = fold(empty(), page());
  const second = fold(first, page({ session: "s2", messages: [{ role: "user", text: "fresh" }] }));
  assert.deepEqual(
    second.messages.map((message) => message.text),
    ["fresh"],
  );
  assert.equal(second.session, "s2");
});

test("what the service told the agent stays news, and is not the person's side", () => {
  const chat = fold(empty(), page({ messages: [{ role: "news", text: "T7 needs you: pick one", tools: [] }] }));
  assert.equal(chat.messages[0].role, "news");
  assert.equal(mine(chat.messages[0]), false);
});

test("a message keeps its shape even when the service left a field out", () => {
  const chat = fold(empty(), page({ messages: [{ role: "assistant", text: "hi" }] }));
  assert.deepEqual(chat.messages[0], {
    role: "assistant",
    text: "hi",
    tools: [],
    at_ms: null,
    attachments: [],
  });
});

test("the panel keeps a bounded tail of a long conversation", () => {
  let chat = empty();
  chat = fold(chat, page({ cursor: "s1@1", older: "s1@0", messages: [{ role: "user", text: "m0" }] }));
  const burst = [];
  for (let n = 1; n < KEEP + 20; n += 1) burst.push({ role: "user", text: `m${n}` });
  chat = fold(chat, page({ cursor: "s1@2", messages: burst }));
  assert.equal(chat.messages.length, KEEP);
  assert.equal(chat.messages[0].text, "m20");
  assert.equal(chat.messages[KEEP - 1].text, `m${KEEP + 19}`);
  // Trimmed: the next read is a fresh first read, and earlier history stays reachable.
  assert.equal(chat.cursor, "");
  assert.equal(chat.older, "s1@0");
  assert.equal(timeline(chat)[0].kind, "older");
  const again = fold(chat, page({ cursor: "s1@9", older: "s1@5", messages: [{ role: "user", text: "fresh" }] }));
  assert.deepEqual(again.messages.map((m) => m.text), ["fresh"], "the first read replaces, never duplicates");
  assert.equal(again.older, "s1@5");
});

test("latest is the tail a short panel draws, oldest first", () => {
  const chat = {
    messages: [1, 2, 3, 4, 5].map((n) => ({ role: "user", text: `m${n}` })),
  };
  assert.deepEqual(
    latest(chat, 2).map((message) => message.text),
    ["m4", "m5"],
  );
  assert.deepEqual(latest(empty(), 3), []);
});

test("a tool call reads as one line, and the person's side is the right one", () => {
  assert.equal(toolLine({ name: "Bash", summary: "shprd tick --once" }), "Bash · shprd tick --once");
  assert.equal(toolLine({ name: "read" }), "read");
  assert.equal(mine({ role: "user" }), true);
  assert.equal(mine({ role: "assistant" }), false);
});

test("a long bubble is folded at a row length", () => {
  assert.equal(bubble("short"), "short");
  const long = bubble("x".repeat(BUBBLE_MAX + 50));
  assert.equal(long.length, BUBBLE_MAX);
  assert.ok(long.endsWith("…"));
  assert.equal(bubble(""), "");
});

test("an empty chat says what it is waiting for, and the service's note wins", () => {
  assert.equal(status(empty()), "Nothing yet.");
  assert.equal(status(fold(empty(), page())), null);
  assert.equal(
    status(fold(empty(), page({ messages: [], note: "pi has not run in /work/repo yet" }))),
    "pi has not run in /work/repo yet",
  );
});

test("only words worth sending are sent, and they name a space", () => {
  assert.deepEqual(outgoing(COORDINATOR, "  hello  "), { space: COORDINATOR, text: "hello" });
  assert.deepEqual(outgoing("T1", "hi"), { space: "T1", text: "hi" });
  assert.equal(outgoing(COORDINATOR, "   "), null);
  assert.equal(outgoing(COORDINATOR, ""), null);
});

test("the header names the program and the session, and the time is a clock", () => {
  assert.equal(header(empty()), "Coordinator");
  assert.equal(header(fold(empty(), page({ session: null }))), "pi · no session yet");
  assert.match(header(fold(empty(), page())), /^pi · s1/);
  assert.equal(when(null), "");
  assert.equal(when(0), "");
  assert.match(when(1_700_000_000_000), /^\d\d:\d\d$/);
});

test("the next request asks from the cursor the last page answered with", () => {
  assert.equal(nextCursor(empty()), "");
  assert.equal(nextCursor(fold(empty(), page())), "s1@10");
});

/**
 * A panel whose client records every call.
 *
 * `answer` is what a GET answers, or a list of answers given out in order, so a
 * test can prove a page with `more` is followed by another call. The client has
 * an `id()` and a `service.json` on disk naming the same one, because every panel
 * now asks `attach` before it reads whether the service it holds is still the one
 * that is running; a client with no record beside it would look like a restart.
 */
function panel(answers = [page()]) {
  // A change-file watch that waits, as Herdr's does: the stub's default answers at once,
  // which a followed change file (the chat's own transcript follow) would spin on.
  herdr.setWatch(() => new Promise(() => {}));
  const run = context();
  const calls = [];
  const queue = Array.isArray(answers) ? answers.slice() : [answers];
  herdr.putFile(serviceFile("/state"), '{"port": 7788, "id": "abc"}');
  const client = {
    dir: "/state",
    serviceDir: "/state",
    record: { port: 7788, id: "abc" },
    id: () => "abc",
    state: async () => ({ tasks: [], needs: [] }),
    asks: async () => ({ asks: [] }),
    answerAsk: async (task, ask, answer) => {
      calls.push({ method: "ANSWER", path: "/api/asks/answer", body: { task, ask, answer } });
      return { ok: true };
    },
    call: async (method, path, options = {}) => {
      calls.push({ method, path, body: options.body ?? null });
      if (method === "GET") return queue.length > 1 ? queue.shift() : queue[0];
      return { space: options.body?.space ?? COORDINATOR, sent: true };
    },
  };
  const view = new Chat();
  view.cx = run.cx;
  view.cx.focus_handle ??= () => ({ is_focused: () => false });
  view.handles = new FocusPool(() => view.cx.focus_handle(), 2);
  view.ensureHandles(WINDOW);
  view.space = COORDINATOR;
  view.client = client;
  view.chat = empty();
  view.failure = null;
  view.refusal = null;
  view.sending = false;
  view.watching = true;
  view.opened = new Set();
  view.answering = null;
  view.answerRefusal = null;
  view.typing = null;
  view.draft = null;
  view.input = inputState({ placeholder: "Message the coordinator" });
  return { view, calls, ...run };
}

test("opening a card's answer box focuses it, and a refresh leaves it there", async () => {
  const { view } = panel([page({ messages: [] })]);
  const focused = [];
  view.input.focus = () => focused.push("composer");
  view.draft = inputState({ placeholder: "Type your answer" });
  view.draft.focus = () => focused.push("answer");
  const later = [];
  view.cx.timer.after = (ms, fn) => later.push(fn);
  view.type({ id: "ask-1" });
  assert.deepEqual(focused, ["answer"], "the box takes the keyboard when it opens");
  for (const fn of later) fn();
  assert.deepEqual(focused, ["answer", "answer"], "and again once it is drawn");
  await view.refresh();
  assert.equal(focused.includes("composer"), false, "a refresh never hands focus to the composer");
  // Closing the box before the timer fires does not focus a box that is gone.
  view.type({ id: "ask-1" });
  focused.length = 0;
  for (const fn of later) fn();
  assert.deepEqual(focused, []);
});

test("a submit types the composer's words into the coordinator and clears it", async () => {
  const { view, calls } = panel([page({ messages: [] })]);
  view.input.set_value("  what landed?  ");
  await view.send();
  const posted = calls.find((call) => call.method === "POST");
  assert.deepEqual(posted.body, { space: COORDINATOR, text: "what landed?" });
  assert.equal(view.input.value(), "", "the composer is empty after a send");
  assert.equal(view.failure, null);
});

test("an empty composer sends nothing at all", async () => {
  const { view, calls } = panel([page({ messages: [] })]);
  view.input.set_value("   ");
  await view.send();
  assert.equal(calls.filter((call) => call.method === "POST").length, 0);
});

test("a refused turn keeps the words and says why", async () => {
  const { view } = panel([page({ messages: [] })]);
  view.input.set_value("hello");
  view.client.call = async (method) => {
    if (method === "GET") return page({ messages: [] });
    const error = new Error("no open pane for the coordinator");
    error.name = "ServiceError";
    throw error;
  };
  await view.send();
  assert.equal(view.input.value(), "hello", "a refused line is retyped, not lost");
  assert.equal(view.refusal, "no open pane for the coordinator");
  assert.equal(view.sending, false);
});

test("a page is read from the cursor, and a page with more is followed at once", async () => {
  const first = page({ messages: [{ role: "user", text: "one" }], cursor: "s1@5", more: true });
  const second = page({ messages: [{ role: "user", text: "two" }], cursor: "s1@9", more: false });
  const { view, calls } = panel([first, second]);
  await view.refresh();
  const reads = calls.filter((call) => call.method === "GET");
  assert.equal(reads.length, 2, "the second page is asked for at once");
  assert.equal(reads[0].path, `/api/chat?space=coordinator&since=`);
  assert.equal(reads[1].path, `/api/chat?space=coordinator&since=s1%405`);
  assert.deepEqual(
    view.chat.messages.map((message) => message.text),
    ["one", "two"],
  );
});

test("a service that is not there says so in the panel rather than throwing", async () => {
  const { view } = panel([page({ messages: [] })]);
  view.client.call = async () => {
    const error = new Error("the service did not answer");
    error.name = "ServiceError";
    throw error;
  };
  await view.refresh();
  assert.equal(view.failure, "the service did not answer");
  assert.equal(view.client, null, "a dead client is dropped so the next look rediscovers");
});

// -- the full-size chat (M11 U4) ---------------------------------------------

/** A repository's coordinator space and one task's, as Herdr lists them. */
const SPACES = [
  { id: "sp1", name: "shprd · repo", tabs: [{ id: "tb1" }] },
  { id: "sp2", name: "shprd · repo · run1 · T1", tabs: [{ id: "tb2" }, { id: "tb3" }] },
  { id: "sp3", name: "scratch", tabs: [{ id: "tb4" }] },
];

test("a reply folds past FOLD_TALL lines to its first FOLD, and opens whole", () => {
  const short = "one\ntwo";
  assert.deepEqual(folding(short), { text: short, foldable: false, folded: false });
  const long = Array.from({ length: FOLD_TALL + 10 }, (_, n) => `line ${n}`).join("\n");
  const shown = folding(long);
  assert.equal(shown.folded, true);
  assert.equal(shown.foldable, true);
  assert.equal(shown.text.split("\n").length, FOLD);
  const open = folding(long, true);
  assert.deepEqual({ text: open.text, folded: open.folded, foldable: open.foldable }, { text: long, folded: false, foldable: true });
  assert.equal(WORDS.showMore, "Show more");
  assert.equal(WORDS.showLess, "Show less");
});

test("markup in what an agent wrote is text, in code and out of it", () => {
  assert.equal(literal("use <b>x</b> & &amp; more"), "use \\<b>x\\</b> & \\&amp; more");
  assert.equal(literal("see `<b>` and\n```\n<i>\n```"), "see `<b>` and\n```\n<i>\n```");
  const person = { role: "user" };
  assert.equal(typed("a\nb"), "a  \nb");
  assert.equal(typed("```\na\nb\n```"), "```\na\nb\n```");
  assert.equal(markdownOf(person, "a\nb <c>"), "a  \nb \\<c>");
  assert.equal(markdownOf({ role: "assistant" }, "a\nb"), "a\nb");
});

test("only web links are opened from a bubble", () => {
  assert.equal(safeLink("https://example.com/a?b=1"), true);
  assert.equal(safeLink("http://localhost:3000"), true);
  for (const bad of ["file:///etc/passwd", "javascript:alert(1)", "ssh://host", "mailto:a@b.c", "x", "", null, "https://a b"]) {
    assert.equal(safeLink(bad), false, String(bad));
  }
});

/** A card as `lib/asks.js` makes it. */
function waiting(over = {}) {
  return { id: "ask:T1:a1", from: "ask", task: "T1", ask: "a1", at: null, ...over };
}

test("a message sent mid-turn shows by its send time, none lost or doubled, and stays put as the turn streams in", () => {
  const reply = { role: "assistant", text: "later reply", at_ms: 300 };
  const first = { role: "assistant", text: "step", tools: [{ name: "Bash", summary: "ls" }], at_ms: 100 };
  const sent = { role: "user", text: "also this", at_ms: 200 };
  const undated = { role: "news", text: "news", at_ms: null };
  let chat = fold(empty("T1"), page({ space: "T1", messages: [first, reply, undated], cursor: "c1" }));
  chat = fold(chat, page({ space: "T1", messages: [sent], cursor: "c2" }));
  const order = (c) => timeline(c).filter((r) => r.kind === "message").map((r) => r.message.text);
  assert.deepEqual(order(chat), ["step", "also this", "later reply", "news"]);
  const times = timeline(chat).filter((r) => r.kind === "message" && r.message.at_ms !== null).map((r) => r.message.at_ms);
  assert.deepEqual(times, [...times].sort((a, b) => a - b));
  assert.equal(timeline(chat).filter((r) => r.kind === "tools").length, 1);
  chat = fold(chat, page({ space: "T1", messages: [{ role: "assistant", text: "newest", at_ms: 400 }], cursor: "c3" }));
  assert.deepEqual(order(chat), ["step", "also this", "later reply", "news", "newest"]);
});

test("the timeline puts waiting cards among the messages by time, and the rest last", () => {
  const chat = fold(
    empty("T1"),
    page({
      space: "T1",
      messages: [
        { role: "user", text: "go", at_ms: 100 },
        { role: "assistant", text: "done", at_ms: 300 },
      ],
    }),
  );
  const rows = timeline(chat, [waiting({ id: "late", at: 900 }), waiting({ id: "mid", at: 200 }), waiting({ id: "none" })]);
  assert.deepEqual(
    rows.map((row) => row.kind === "card" ? row.key : row.kind),
    ["top", "message", "mid", "message", "late", "none"],
  );
  assert.equal(firstCard(rows), 2);
  assert.equal(firstCard(timeline(chat, [])), -1);
  // A chat that has older pages to read has no "Start of conversation" yet.
  assert.equal(timeline({ ...chat, more: true, older: "s1@9" }, []).some((row) => row.kind === "top"), false);
});

test("a card belongs to its task's chat, and the run's to the coordinator's", () => {
  const list = [waiting(), waiting({ id: "need:3", from: "escalation", task: null }), waiting({ id: "other", task: "T2" })];
  assert.deepEqual(forSpace(list, "T1").map((card) => card.id), ["ask:T1:a1"]);
  assert.deepEqual(forSpace(list, "coordinator").map((card) => card.id), ["need:3"]);
  assert.deepEqual(forSpace(list, "T9"), []);
});

test("every card the Asks panel drew is in exactly one chat", () => {
  const state = { needs: [{ seq: 3, task: "T1", body: "decide", default_action: "wait" }, { seq: 4, task: null, body: "run level" }] };
  const asks = { asks: [{ task: "T2", id: "q", kind: "question", text: "which?", options: [] }] };
  const all = cardsOf(state, asks);
  const homes = all.map((card) => ["coordinator", "T1", "T2"].filter((space) => forSpace(all, space).includes(card)));
  assert.deepEqual(homes.map((home) => home.length), [1, 1, 1]);
});

test("the space a chat shows is the thread's task, a pane's own, or the coordinator's", () => {
  assert.equal(spaceOf({ props: { thread: true }, thread: { task: "T4" } }), "T4");
  assert.equal(spaceOf({ props: { thread: true }, thread: null }), null);
  assert.equal(spaceOf({ props: { space: "T2" } }), "T2");
  assert.equal(spaceOf({ props: {}, lost: true }), null);
  assert.equal(spaceOf({ props: {} }), COORDINATOR);
});

test("a tab's chat space is its task, the coordinator, or none", () => {
  assert.equal(spaceOfTab("tb1", SPACES), COORDINATOR);
  assert.equal(spaceOfTab("tb3", SPACES), "T1");
  assert.equal(spaceOfTab("tb4", SPACES), null);
  assert.equal(spaceOfTab("nope", SPACES), null);
});

test("the switch is drawn on agent panes of a chat space, and on a chat with a live agent", () => {
  const agent = { pane: "p1", terminal: "t1", tab: "tb2", status: "idle" };
  assert.deepEqual(paneChat({ pane: agent, spaces: SPACES }), { chatMode: false, agent: "t1", space: "T1", canSwitch: true });
  const coordinator = { pane: "p2", terminal: "t2", tab: "tb1", status: "working" };
  assert.equal(paneChat({ pane: coordinator, spaces: SPACES }).space, COORDINATOR);
  assert.equal(paneChat({ pane: { ...agent, status: null }, spaces: SPACES }).canSwitch, false, "a shell has no chat");
  assert.equal(paneChat({ pane: { ...agent, tab: "tb4" }, spaces: SPACES }).canSwitch, false, "another space has none");
  const parked = [{ address: "t1", state: "live", labels: { [PARK_LABEL]: "p9" } }];
  const chat = { pane: "p9", terminal: null, mod: CHAT_MOD, tab: "tb2" };
  assert.deepEqual(paneChat({ pane: chat, terminals: parked, spaces: SPACES }), {
    chatMode: true,
    agent: "t1",
    space: "T1",
    canSwitch: true,
    chatOnly: false,
    taskTab: false,
  });
  assert.equal(agentOf("p9", [{ ...parked[0], state: "gone" }]), null, "a dead agent has nothing to go back to");
  assert.equal(paneChat({ pane: chat, terminals: [], spaces: SPACES }).canSwitch, false);
});

test("SHP-25: a task's tab is found by its name and its agent's labels, with no pane props", () => {
  const spaces = [{ id: "sp", tabs: [{ id: "shprd-coordinator-sp", name: "Orchestrator" }, { id: "tbT", name: "T1" }] }];
  const live = [{ address: "tw", state: "live", labels: { "shprd.task": "T1", "shprd.role": "worker" } }];
  assert.equal(taskOfTab("tbT", spaces, live), "T1");
  assert.equal(taskOfTab("shprd-coordinator-sp", spaces, live), null, "never the coordinator's");
  assert.equal(taskOfTab("tbT", spaces, []), null, "a name that no agent carries is not a task");
  // The chat pane lists no props and nothing is parked behind it: still T1's chat, with its worker to switch to.
  const chat = { pane: "p1", mod: CHAT_MOD, tab: "tbT" };
  assert.deepEqual(paneChat({ pane: chat, terminals: live, spaces }), { chatMode: true, agent: "tw", space: "T1", canSwitch: true, chatOnly: true, taskTab: true });
  // The reviewer's terminal wins while it runs.
  const both = [...live, { address: "tr", state: "live", labels: { "shprd.task": "T1", "shprd.role": "reviewer" } }];
  assert.equal(taskTerminal("T1", both), "tr");
  assert.equal(taskTerminal("T1", [{ ...live[0], state: "gone" }]), null);
  // Back on the terminal view, the tab is still T1's, not the coordinator's.
  const term = { pane: "p2", terminal: "tw", tab: "tbT", status: "idle" };
  assert.equal(paneChat({ pane: term, terminals: live, spaces }).space, "T1");
});

test("the thread's chat reads the task it is shown and starts over for another", async () => {
  const { view, calls } = panel([page({ space: "T1", messages: [{ role: "assistant", text: "hi" }], cursor: "s1@4" })]);
  herdr.setProps({ thread: true });
  herdr.setShared("tasks.thread", { task: "T1", title: "one" });
  view.thread = true;
  view.fixed = null;
  view.space = "T1";
  await view.refresh();
  assert.equal(calls.find((call) => call.method === "GET").path, "/api/chat?space=T1&since=");
  assert.equal(view.chat.messages.length, 1);
  herdr.setShared("tasks.thread", { task: "T2", title: "two" });
  view.follow_space();
  assert.equal(view.space, "T2");
  assert.equal(view.chat.messages.length, 0, "a different task is a different conversation");
  assert.equal(view.chat.cursor, "");
});

test("an answer turned away because another is still going out says so on the card (SHP-23)", async () => {
  herdr.SHARED.clear();
  const { view } = panel();
  const card = { id: "ask:T1:a1", task: "T1", ask: "a1" };
  let release;
  view.client.answerAsk = () => new Promise((resolve) => (release = resolve));
  const first = view.answer(card, "Yes");
  await new Promise((resolve) => setTimeout(resolve, 0));
  // The same task, pressed again before the first came back: it is ignored by the
  // op layer, and used to vanish without a word.
  view.answering = null;
  await view.answer(card, "Yes");
  assert.match(view.answerRefusal?.text ?? "", /still being sent/);
  assert.equal(view.answerRefusal.card, "ask:T1:a1");
  release({});
  await first;
  herdr.SHARED.clear();
});

test("a card is answered through the service, once, and a refusal stays on the card", async () => {
  const { view, calls } = panel();
  const card = { id: "ask:T1:a1", task: "T1", ask: "a1" };
  await view.answer(card, "  Yes  ");
  assert.deepEqual(calls.find((call) => call.method === "ANSWER").body, { task: "T1", ask: "a1", answer: "Yes" });
  herdr.SHARED.clear(); // the first answer's op would (rightly) block a second press of the same card
  const { view: refused } = panel();
  refused.client.answerAsk = async () => {
    const error = new Error("the ask was already answered");
    error.name = "ServiceError";
    throw error;
  };
  await refused.answer(card, "Yes");
  assert.deepEqual(refused.answerRefusal, { card: "ask:T1:a1", text: "the ask was already answered" });
  assert.equal(refused.answering, null);
  // Nothing is sent for a blank answer.
  const { view: blank, calls: blankCalls } = panel();
  await blank.answer(card, "   ");
  assert.equal(blankCalls.some((call) => call.method === "ANSWER"), false);
});

test("a message's key is stable, so its fold state survives a page", () => {
  const message = { role: "assistant", text: "hello world", at_ms: 5 };
  assert.equal(messageKey(message), messageKey({ ...message }));
  assert.notEqual(messageKey(message), messageKey({ ...message, role: "user" }));
});

// -- the layout (M11 U4) -------------------------------------------------------

const LAYOUT = JSON.parse(readFileSync(new URL("../layouts/shprd.json", import.meta.url), "utf8"));

/** The layout node called `id`, or null. */
function node(id, at = LAYOUT) {
  if (at?.id === id) return at;
  for (const child of at?.children ?? []) {
    const found = node(id, child);
    if (found) return found;
  }
  return null;
}

test("the thread opens on its chat; the Asks panel and the sidebar's coordinator are gone", () => {
  const body = node("tasks-thread-body");
  assert.equal(body.active, "tasks-thread-chat");
  assert.deepEqual(
    body.children.map((child) => child.id),
    ["tasks-thread-chat", "tasks-thread-term", "tasks-thread-stream", "tasks-thread-pr", "tasks-thread-artifacts"],
  );
  assert.deepEqual(node("tasks-thread-chat").content, { mod: "shprd-chat", props: { thread: true } });
  assert.equal(node("asks"), null, "the cards are in the thread now");
  assert.equal(node("coordinator"), null, "the coordinator's chat is its pane's Chat view");
  const text = JSON.stringify(LAYOUT);
  assert.equal(text.includes("shprd-asks"), false);
  assert.equal(text.includes("shprd-coordinator"), false);
});

test("SHPR-69: the coordinator's chat says plainly when shprd's coordinator is not running", () => {
  const none = { live_agents: [] };
  assert.equal(coordinatorDown(COORDINATOR, none), WORDS.coordinatorDown);
  // Only another product's agent is in the space: shprd's list has no coordinator, so it still says so.
  const worker = { live_agents: [{ role: "worker", state: "working" }] };
  assert.equal(coordinatorDown(COORDINATOR, worker), WORDS.coordinatorDown);
  const ended = { live_agents: [{ role: "coordinator", state: "done", ended_ms: 5 }] };
  assert.equal(coordinatorDown(COORDINATOR, ended), WORDS.coordinatorDown);
  const running = { live_agents: [{ role: "coordinator", state: "idle" }] };
  assert.equal(coordinatorDown(COORDINATOR, running), null);
  // SHPR-70: pi's turn ended and its state reads done, but the process is alive
  // (no ended_ms): between two turns is up, not "not running".
  const between = { live_agents: [{ role: "coordinator", state: "done" }] };
  assert.equal(coordinatorDown(COORDINATOR, between), null);
  // A task's chat, and a state that does not say, are left alone.
  assert.equal(coordinatorDown("T1", none), null);
  assert.equal(coordinatorDown(COORDINATOR, null), null);
});

test("a run of tool calls is one folded row, and a reply's words end the run", () => {
  const bash = (summary) => ({ name: "Bash", summary });
  const chat = fold(
    empty(),
    page({
      messages: [
        { role: "user", text: "go", tools: [], at_ms: 1 },
        { role: "assistant", text: "", tools: [bash("ls"), { name: "Read", summary: "a.py" }], at_ms: 2 },
        { role: "assistant", text: "", tools: [bash("pwd")], at_ms: 3 },
        { role: "assistant", text: "Done.", tools: [bash("git log")], at_ms: 4 },
      ],
    }),
  );
  const rows = timeline(chat, []);
  const kinds = rows.map((row) => row.kind);
  assert.deepEqual(kinds, ["top", "message", "tools", "message", "tools"]);
  assert.equal(rows[2].calls.length, 3);
  assert.equal(toolsSummary(rows[2].calls), "Read a file, ran 2 commands");
  assert.equal(toolsSummary([bash("x")]), "Ran a command");
  assert.deepEqual(rows[3].message.tools, []);
});

test("an shprd agent's header says whose it is", () => {
  assert.equal(agentLabel("Claude Code"), "shprd · claude");
  assert.equal(agentLabel(""), "shprd");
});

test("the person's typed line breaks stay breaks", () => {
  assert.equal(markdownOf({ role: "user" }, "a\n1. b\n2. c"), "a  \n1. b  \n2. c");
});

// SHPR-80: a conversation never read says "Loading…" only briefly, never for ever.
test("an unread conversation says Loading only at first; later it is the empty chat (SHPR-80)", () => {
  const { view } = panel();
  view.loaded = new Set();
  view.slot = "k|coordinator";
  view.failure = null;
  const realNow = Date.now;
  record(true);
  try {
    // The Loading block holds one child (its words); the empty chat a title and a line.
    const kids = (el) => walk(el)[0].kids.length;
    view.slotSince = realNow();
    assert.equal(kids(view.blank({}, null)), 1, "Loading…");
    Date.now = () => realNow() + 10_000;
    assert.equal(kids(view.blank({}, null)), 2, "after a few seconds, never a spinner: the empty chat");
    view.loaded.add(view.slot);
    Date.now = realNow;
    assert.equal(kids(view.blank({}, null)), 2, "a conversation that was read and is empty");
  } finally {
    record(false);
    Date.now = realNow;
  }
});

test("a read given up on changes nothing if it finishes late (SHPR-80)", async () => {
  const { view } = panel([page({ messages: [{ role: "assistant", text: "late" }], cursor: "s1@4" })]);
  let release;
  view.client.state = () => new Promise((resolve) => { release = () => resolve({ tasks: [{ id: "OLD" }], needs: [] }); });
  view.gen = 1;
  const read = view.readOnce(view.cx, 1);
  await new Promise((resolve) => setTimeout(resolve, 20));
  view.gen = 2; // bounded() gave up on it and a newer read owns the state
  const before = view.state;
  release();
  await read;
  assert.equal(view.state, before, "the stale read left the board alone");
  // The conversation is read first, while this read still owned the view, so it is
  // already folded in before the board read is given up on.
  assert.equal(view.chat.messages.length, 1, "the conversation read while it was current stays");
});

// --- optimistic echo (m11-chat-latency) ---

import { echoOf, isAsking, nameSent, normalize, settleEchoes, withEchoes } from "../mods/lib/chat.js";

test("a send shows the turn and empties the composer before the service answers", async () => {
  const { view } = panel([page({ messages: [] })]);
  let release;
  view.client.call = (method, path) =>
    method === "GET"
      ? Promise.resolve(page({ messages: [] }))
      : new Promise((resolve) => {
          release = () => resolve({ sent: true });
        });
  view.input.set_value("what landed?");
  const pending = view.send();
  assert.equal(view.input.value(), "", "the composer is empty at once");
  const shown = withEchoes(view.chat, view.myEchoes()).messages;
  assert.deepEqual(shown.map((m) => [m.role, m.text]), [["user", "what landed?"]], "the turn shows before the POST returns");
  release();
  await pending;
});

test("the transcript's copy replaces the echo: no duplicate, no flicker", async () => {
  const { view } = panel([page({ messages: [], cursor: "s1@1" })]);
  view.input.set_value("what landed?");
  await view.send();
  const texts = () => withEchoes(view.chat, view.myEchoes()).messages.map((m) => m.text);
  assert.deepEqual(texts(), ["what landed?"], "the echo is the only copy until the transcript holds the turn");
  view.client.call = async () => page({ messages: [{ role: "user", text: "what landed?", at_ms: Date.now() + 5 }], cursor: "s1@2" });
  await view.pull(COORDINATOR, view.slot);
  assert.deepEqual(texts(), ["what landed?"], "then the transcript's alone");
  assert.equal(view.myEchoes().length, 0);
});

test("a late delivery failure is drawn over a chat with messages, the words come back and the echo is marked failed", async () => {
  const { view } = panel([page({ cursor: "s1@1" })]);
  await view.pull(COORDINATOR, view.slot);
  view.input.set_value("what landed?");
  await view.send();
  assert.equal(view.input.value(), "", "emptied while the send is in flight");
  const failure = "Your last message was not delivered: the pane is gone. Nothing was sent";
  view.client.call = async () => page({ messages: [], cursor: "s1@1", failure });
  await view.pull(COORDINATOR, view.slot);
  assert.equal(view.chat.messages.length > 0, true, "the chat has messages, so the note would not be drawn");
  assert.equal(view.refusal, failure, "the line is shown");
  assert.equal(view.input.value(), "what landed?", "the words are back in the composer");
  const echo = view.myEchoes()[0];
  assert.equal(echo.failed, true, "the echo is marked failed");
  const shown = withEchoes(view.chat, view.myEchoes()).messages.at(-1).text;
  assert.match(shown, /what landed\?\n.*not delivered/);
  const was = withEchoes(view.chat, [{ ...echo, failed: false }]).messages.at(-1);
  assert.notEqual(messageKey(withEchoes(view.chat, view.myEchoes()).messages.at(-1)), messageKey(was), "the failed echo has its own row key, so a window draws the mark");
  assert.equal(settleEchoes([echo], [], echo.at_ms + 10 * 60_000).length, 1, "a failed echo outlives the two minutes");
});

test("two identical turns keep two echoes, and one transcript line settles only one", () => {
  const a = echoOf({ text: "ok" }, 1000);
  const b = echoOf({ text: "ok" }, 1001);
  const left = settleEchoes([a, b], [{ role: "user", text: "ok" }], 1002);
  assert.deepEqual(left, [b]);
  assert.deepEqual(settleEchoes([a], [{ role: "assistant", text: "ok" }], 1002), [a], "only the person's lines confirm");
});

test("an echo the transcript never confirms goes after two minutes; an attachment echo names its files", () => {
  const a = echoOf({ text: "hi", attachments: [{ path: "/t/shot.png", name: "shot.png" }] }, 0);
  assert.equal(a.shown, "hi");
  assert.deepEqual(a.chips, [{ path: "/t/shot.png", name: "shot.png" }], "the echo draws its files as chips, not as text");
  assert.deepEqual(settleEchoes([a], [], 60_000), [a]);
  assert.deepEqual(settleEchoes([a], [], 130_000), []);
  const filesOnly = echoOf({ text: "", attachments: [{ path: "/t/shot.png", name: "shot.png" }] }, 0);
  assert.deepEqual(settleEchoes([filesOnly], [{ role: "user", text: "", attachments: ["/w/shot.png"] }], 1), []);
});

test("a refused send takes the echo away and gives the words and files back", async () => {
  const { view } = panel([page({ messages: [] })]);
  view.files = [{ path: "/t/a.png", name: "a.png" }];
  view.input.set_value("hello");
  view.client.call = async (method) => {
    if (method === "GET") return page({ messages: [] });
    throw new Error("no open pane for the coordinator");
  };
  await view.send();
  assert.equal(view.myEchoes().length, 0, "no echo of a turn that was not sent");
  assert.equal(view.input.value(), "hello");
  assert.deepEqual(view.files, [{ path: "/t/a.png", name: "a.png" }]);
  assert.equal(view.refusal, "no open pane for the coordinator");
});

test("a send is posted exactly once, and a second Enter on the emptied composer sends nothing", async () => {
  const { view, calls } = panel([page({ messages: [] })]);
  view.input.set_value("once");
  const first = view.send();
  const second = view.send();
  await Promise.all([first, second]);
  assert.equal(calls.filter((c) => c.method === "POST").length, 1);
});

test("a page read twice from one cursor is folded once", async () => {
  const answer = page({ messages: [{ role: "assistant", text: "hi", at_ms: 1 }], cursor: "s1@3" });
  const { view } = panel([answer]);
  await Promise.all([view.pull(COORDINATOR, view.slot), view.pull(COORDINATOR, view.slot)]);
  assert.equal(view.chat.messages.length, 1);
});

test("a refused send keeps words typed while it was in flight, with the refused words before them", async () => {
  const { view } = panel([page({ messages: [] })]);
  view.input.set_value("first");
  view.client.call = async (method) => {
    if (method === "GET") return page({ messages: [] });
    view.input.set_value("second");
    throw new Error("no open pane");
  };
  await view.send();
  assert.equal(view.input.value(), "first\nsecond");
});

test("a read of one conversation never settles another conversation's echo", async () => {
  const { view } = panel([page({ messages: [{ role: "user", text: "same words", at_ms: Date.now() + 1 }], cursor: "s1@1" })]);
  view.echoes = [{ ...echoOf({ text: "same words" }), slot: "other-slot", sent: true }];
  await view.pull(COORDINATOR, view.slot);
  assert.equal(view.echoes.length, 1);
});

test("an echo is confirmed by the same turn, not by a longer line that starts alike or one from before the send", () => {
  const a = echoOf({ text: "ok" }, 100_000);
  assert.deepEqual(settleEchoes([a], [{ role: "user", text: "ok then, and also more" }], 100_001), [a], "a prefix is another message");
  assert.deepEqual(settleEchoes([a], [{ role: "user", text: "ok", at_ms: 1000 }], 100_001), [a], "an older line is another turn");
  assert.deepEqual(settleEchoes([a], [{ role: "user", text: "ok", at_ms: 100_500 }], 100_501), []);
  const withFile = echoOf({ text: "see", attachments: [{ path: "/t/s.png", name: "s.png" }] }, 100_000);
  assert.deepEqual(settleEchoes([withFile], [{ role: "user", text: "see", attachments: ["/w/s.png"] }], 100_001), []);
  assert.deepEqual(settleEchoes([withFile], [{ role: "user", text: "see s.png" }], 100_001), [withFile], "other words, no match");
});

test("a refusal shows only on the conversation the send came from", async () => {
  const { view } = panel([page({ messages: [] })]);
  view.input.set_value("hello");
  view.client.call = async (method) => {
    if (method === "GET") return page({ messages: [] });
    view.slot = "another-slot";
    throw new Error("no open pane");
  };
  await view.send();
  assert.equal(view.refusal, null);
});

test("a first read opens at the newest messages and older pages go in front, in order", async () => {
  const tail = page({
    messages: [{ role: "user", text: "m3" }, { role: "assistant", text: "m4" }],
    cursor: "s1@40",
    older: "s1@20",
  });
  const earlier = page({ messages: [{ role: "user", text: "m1" }, { role: "assistant", text: "m2" }], cursor: "s1@40", older: "s1@8" });
  const first = page({ messages: [{ role: "user", text: "m0" }], cursor: "s1@40", older: null });
  const { view, calls } = panel([tail]);
  await view.refresh();
  assert.deepEqual(view.chat.messages.map((m) => m.text), ["m3", "m4"]);
  assert.equal(view.chat.older, "s1@20");
  assert.equal(timeline(view.chat, [])[0].kind, "older");
  // A forward page leaves the older cursor and the order alone.
  view.client.call = async (method, path) => {
    calls.push({ method, path });
    if (path.includes("before=s1%4020")) return earlier;
    if (path.includes("before=s1%408")) return first;
    return page({ messages: [{ role: "assistant", text: "m5" }], cursor: "s1@50" });
  };
  await view.refresh();
  assert.equal(view.chat.older, "s1@20");
  await view.loadOlder();
  assert.deepEqual(view.chat.messages.map((m) => m.text), ["m1", "m2", "m3", "m4", "m5"]);
  assert.equal(view.chat.cursor, "s1@50", "going back never moves the forward cursor");
  await view.loadOlder();
  assert.deepEqual(view.chat.messages.map((m) => m.text), ["m0", "m1", "m2", "m3", "m4", "m5"]);
  assert.equal(view.chat.older, null);
  assert.equal(timeline(view.chat, [])[0].kind, "top");
  // A reload (a new panel) opens at the newest again, not the beginning.
  const again = panel([tail]);
  await again.view.refresh();
  assert.equal(again.calls.find((c) => c.method === "GET").path, "/api/chat?space=coordinator&since=");
  assert.deepEqual(again.view.chat.messages.map((m) => m.text), ["m3", "m4"]);
});

test("loaded history is not trimmed away by new messages", () => {
  let chat = fold(empty(), page({ messages: [{ role: "user", text: "z" }], older: "s1@3" }));
  chat = foldOlder(chat, page({ messages: [{ role: "user", text: "y" }], older: null }));
  for (let n = 0; n < KEEP + 5; n += 1) chat = fold(chat, page({ messages: [{ role: "user", text: `n${n}` }] }));
  assert.equal(chat.messages[0].text, "y");
  assert.equal(foldOlder(chat, page({ session: "other" })), chat, "another session's page is dropped");
});

test("a pressed button shows its busy word at once, then what was chosen; a refusal restores the card", async () => {
  const { view } = panel();
  const [card] = cardsOf(
    { needs: [] },
    { asks: [{ id: "a1", task: "T1", kind: "question", text: "which?", options: ["CLI only", "Both"], created_at_ms: 1 }] },
  );
  let release;
  view.client.answerAsk = () => new Promise((resolve) => { release = () => resolve({ ok: true }); });
  const pending = view.choose(card, card.buttons[0]);
  const busy = view.pressed.get(card.id);
  assert.deepEqual({ label: busy.label, busy: busy.busy, phase: busy.phase }, { label: "CLI only", busy: "Sending…", phase: "busy" });
  release();
  await pending;
  assert.equal(view.pressed.get(card.id).phase, "chose");
  assert.equal(view.pressed.get(card.id).label, "CLI only");

  herdr.SHARED.clear();
  const { view: refused } = panel();
  refused.client.answerAsk = async () => {
    const error = new Error("the ask was already answered");
    error.name = "ServiceError";
    throw error;
  };
  await refused.choose(card, card.buttons[1]);
  assert.equal(refused.pressed.has(card.id), false, "the card is back with its buttons");
  assert.deepEqual(refused.answerRefusal, { card: card.id, text: "the ask was already answered" });
});

test("a notice's Dismiss posts need.dismiss, and a Drop asks twice", async () => {
  const { view } = panel();
  const actions = [];
  view.client.action = async (payload) => { actions.push(payload); return { ok: true }; };
  const [notice, decision] = cardsOf(
    {
      needs: [
        { seq: 5, task: "T1", body: "back in the queue", default_action: "x", kind: "notice", actions: ["dismiss"], key: "need:5" },
        { seq: 6, task: "T2", body: "pick", default_action: "y", kind: "decision", actions: ["drop"], key: "need:6" },
      ],
    },
    { asks: [] },
  );
  await view.choose(notice, notice.buttons[0]);
  assert.deepEqual(actions, [{ kind: "need.dismiss", seq: 5 }]);
  await view.choose(decision, decision.buttons[0]);
  assert.equal(actions.length, 1, "the first press only arms the drop");
  await view.choose(decision, decision.buttons[0]);
  assert.equal(actions[1].kind, "task.drop");
});

// ---- a question the agent's terminal waits on ---------------------------------

const QUESTION = {
  id: "toolu_host",
  questions: [
    {
      header: "Host",
      question: "Can I set this repo's host to herdr-desktop?",
      options: [
        { label: "Yes, set it (Recommended)", description: "Set host = herdr-desktop now.", preview: "" },
        { label: "No", description: "Leave it on auto.", preview: "" },
      ],
      multi_select: false,
    },
  ],
};

/** A dialog of three questions: pick-one, pick-several with a preview, pick-one. */
const THREE = {
  id: "toolu_three",
  questions: [
    {
      header: "Host",
      question: "Which host?",
      options: [
        { label: "Fly", description: "edge", preview: "" },
        { label: "Render", description: "simple", preview: "" },
      ],
      multi_select: false,
    },
    {
      header: "Extras",
      question: "Which extras?",
      options: [
        { label: "Logs", description: "tail them", preview: "$ logs --tail\n  ok" },
        { label: "Metrics", description: "graph them", preview: "" },
        { label: "Alerts", description: "page me", preview: "" },
      ],
      multi_select: true,
    },
    {
      header: "Region",
      question: "Which region?",
      options: [
        { label: "eu", description: "Europe", preview: "" },
        { label: "us", description: "America", preview: "" },
      ],
      multi_select: false,
    },
  ],
};

/** The words and the clickable elements of every card the chat draws for `question`. */
function drawCards(view, question = view.chat.question) {
  const cards = questionCards(question, view.space);
  view.shown = cards;
  record(true);
  try {
    const trees = cards.map((card) => view.card(herdr.theme(), { red: "#f00", amber: "#fa0", green: "#0f0" }, card));
    const nodes = trees.flatMap((tree) => walk(tree));
    const words = nodes.flatMap((node) => node.kids.filter((kid) => typeof kid === "string"));
    return { cards, words, nodes };
  } finally {
    record(false);
  }
}

/** A chat view showing `question`, with its dialog state made as a poll would. */
function asked(question) {
  const { view, calls } = panel([page({ question })]);
  view.chat = fold(empty(), page({ question }));
  view.syncDialog();
  const sent = [];
  view.client.answerQuestion = async (space, id, how) => {
    sent.push({ space, id, how });
    return { answered: true };
  };
  return { view, calls, sent };
}

test("a page carries the waiting dialog, and the next page that has none closes it", () => {
  const held = fold(empty(), page({ question: QUESTION }));
  assert.equal(held.question.id, "toolu_host");
  assert.equal(fold(held, page({ question: null })).question, null);
});

test("a dialog is one card per question: header, text, each option with its words, a press each", () => {
  const { view } = asked(QUESTION);
  const drawn = drawCards(view);
  assert.equal(drawn.cards.length, 1);
  assert.equal(drawn.cards[0].from, "terminal");
  assert.equal(drawn.cards[0].lone, true);
  for (const word of ["Host", "Can I set this repo's host to herdr-desktop?", "Yes, set it (Recommended)", "Set host = herdr-desktop now.", "No", "Leave it on auto."]) {
    assert.ok(drawn.words.includes(word), `the card says ${word}`);
  }
  assert.equal(forSpace(drawn.cards, COORDINATOR).length, 1, "it is the coordinator's chat's card");
  assert.equal(forSpace(drawn.cards, "T1").length, 0, "and no task's");
});

test("a lone pick-one question answers at once on a press of an option, and its cards close", async () => {
  const { view, sent } = asked(QUESTION);
  await view.pick(drawCards(view).cards[0], 2);
  assert.deepEqual(sent, [{ space: COORDINATOR, id: "toolu_host", how: { answers: [{ options: [2] }] } }]);
  assert.equal(view.chat.question, null, "the cards close");
  assert.equal(isAsking(herdr.shared("shprd.chat.asking"), COORDINATOR), false, "and the Needs you mark goes");
  // The record has not caught up yet: the same question must not bring the cards back.
  await view.refresh();
  assert.equal(view.chat.question, null);
});

test("a three-question dialog shows all three cards at once, each with its header and options", () => {
  const { view } = asked(THREE);
  const drawn = drawCards(view);
  assert.deepEqual(drawn.cards.map((c) => [c.index, c.total, c.multi, c.last]), [
    [0, 3, false, false],
    [1, 3, true, false],
    [2, 3, false, true],
  ]);
  for (const word of ["Which host?", "Which extras?", "Which region?", "Tail them".toLowerCase(), "Europe", "$ logs --tail\n  ok", "Host \u00b7 1 of 3", "Extras \u00b7 2 of 3 \u00b7 pick several"]) {
    assert.ok(drawn.words.includes(word), `the cards say ${word}`);
  }
  assert.ok(drawn.words.includes("\u2610"), "a pick-several option has a checkbox");
  assert.ok(drawn.words.includes("\u25cb"), "a pick-one option has a radio");
});

test("the answers are given in any order, sent together once every question has one, in dialog order", async () => {
  const { view, sent } = asked(THREE);
  const card = (i) => drawCards(view).cards[i];
  // Last question first, then the pick-several (two ticks), and Send is not ready yet.
  view.pick(card(2), 2);
  view.pick(card(1), 3);
  view.pick(card(1), 1);
  await view.sendDialog(card(2));
  assert.deepEqual(sent, [], "a question is missing, so nothing is sent");
  assert.match(view.answerRefusal.text, /question 1/);
  view.pick(card(0), 1);
  view.pick(card(0), 2);
  await view.sendDialog(card(2));
  assert.deepEqual(sent, [
    { space: COORDINATOR, id: "toolu_three", how: { answers: [{ options: [2] }, { options: [1, 3] }, { options: [2] }] } },
  ]);
  assert.equal(view.chat.question, null);
});

test("a pick-several option is ticked and unticked by pressing it again", () => {
  const { view } = asked(THREE);
  const card = drawCards(view).cards[1];
  view.pick(card, 2);
  view.pick(card, 2);
  assert.deepEqual(view.dlg.picks[1], []);
  view.pick(card, 2);
  assert.deepEqual(view.dlg.picks[1], [2]);
});

test("a typed answer goes as words for its question beside the others' choices", async () => {
  const { view, sent } = asked(THREE);
  const cards = drawCards(view).cards;
  view.pick(cards[0], 1);
  view.dlg.inputs[1].set_value("  only audit logs ");
  view.pick(cards[2], 1);
  view.dlg.inputs[2].set_value("ap-south");
  await view.sendDialog(cards[2]);
  assert.deepEqual(sent[0].how.answers, [{ options: [1] }, { options: [], text: "only audit logs" }, { options: [], text: "ap-south" }]);
});

test("dialogAnswers: pressing an option drops its words, words beat a stale pick, both go for pick-several", () => {
  const cards = questionCards(THREE, COORDINATOR);
  assert.deepEqual(dialogAnswers(cards, [[1], [2, 1], []], ["", "words", "later"]), {
    answers: [{ options: [1] }, { options: [1, 2], text: "words" }, { options: [], text: "later" }],
    missing: [],
  });
  assert.deepEqual(dialogAnswers(cards, [[], [], []], ["", "", " "]).missing, [0, 1, 2]);
});

test("a refusal leaves every card in place with the reason in one line, and nothing is lost", async () => {
  const { view } = asked(THREE);
  view.client.answerQuestion = async () => {
    const error = new Error("that question is not waiting any more. Nothing was answered");
    error.name = "ServiceError";
    throw error;
  };
  const cards = drawCards(view).cards;
  view.pick(cards[0], 1);
  view.pick(cards[1], 1);
  view.dlg.inputs[2].set_value("words");
  await view.sendDialog(cards[2]);
  assert.equal(view.answerRefusal.text, "that question is not waiting any more. Nothing was answered");
  assert.equal(view.answerRefusal.card, cards[2].id);
  assert.equal(view.answering, null);
  assert.equal(view.chat.question.id, "toolu_three", "a refused answer leaves the cards");
  assert.deepEqual(view.dlg.picks.slice(0, 2), [[1], [1]], "and what was picked");
  assert.equal(view.dlg.inputs[2].value(), "words", "and what was typed");
});

test("a send while a question waits shows no host error, keeps the words, and sends them once it is answered", async () => {
  const { view, calls } = asked(QUESTION);
  view.input.set_value("also, check the gate");
  await view.send();
  assert.equal(calls.filter((c) => c.method === "POST").length, 0, "nothing reaches the host");
  assert.match(view.refusal, /question is waiting above/i);
  assert.doesNotMatch(view.refusal, /herdr-core|terminal\.send|blocked/);
  assert.equal(view.input.value(), "also, check the gate", "the typed text stays");
  // Answered: the held message goes.
  await view.answerTerminal(questionCards(QUESTION, COORDINATOR)[0], { answers: [{ options: [1] }] });
  const posted = calls.filter((c) => c.method === "POST" && c.path === "/api/chat");
  assert.deepEqual(posted.map((c) => c.body.text), ["also, check the gate"]);
  assert.equal(view.refusal, null);
});

test("the Needs you mark is on while the cards are shown and goes when the terminal answered them", () => {
  const { view } = asked(THREE);
  assert.equal(isAsking(herdr.shared("shprd.chat.asking"), COORDINATOR), true, "cards shown, mark on");
  // Answered in the terminal meanwhile: the next page has no question.
  view.chat = fold(view.chat, page({ question: null }));
  view.syncDialog();
  assert.equal(isAsking(herdr.shared("shprd.chat.asking"), COORDINATOR), false, "cards gone, mark gone");
  assert.equal(view.dlg, null);
  assert.equal(isAsking({ [COORDINATOR]: Date.now() - 60_000 }, COORDINATOR), false, "a flag nobody renewed lapses");
});

test("a typed question_waiting from the service is the same held send, not the raw error", async () => {
  const { view } = panel([page({ messages: [] })]);
  view.input.set_value("hello");
  view.client.call = async (method) => {
    if (method === "GET") return page({ messages: [] });
    const error = new Error("a question is waiting above: answer it first. Your message was not sent");
    error.name = "ServiceError";
    error.code = "question_waiting";
    throw error;
  };
  await view.send();
  assert.equal(view.input.value(), "hello");
  assert.match(view.refusal, /question is waiting above/i);
  assert.equal(view.holdSend, view.slot);
  assert.deepEqual(view.echoes ?? [], [], "no echo of a line that was not sent");
});

test("the Needs you pill's request lands the chat on its card, once, and only for its own space", () => {
  const { view } = panel([page({ question: QUESTION })]);
  view.pinned = null;
  herdr.setShared("shprd.chat.focus", { space: "T9", at: Date.now() });
  view.focusCard();
  assert.equal(view.pinned, null, "another space's request is not this chat's");
  herdr.setShared("shprd.chat.focus", { space: COORDINATOR, at: Date.now() + 1 });
  view.focusCard();
  assert.equal(view.pinned, "card");
  view.pinned = null;
  view.focusCard();
  assert.equal(view.pinned, null, "the same request is acted on once");
});

test("the Needs you pill scrolls the chat to the question card and outlines it", () => {
  const msgs = Array.from({ length: 6 }, (_, i) => ({ id: `m${i}`, role: "assistant", text: `line ${i}`, at: 1 }));
  const { view } = panel([page({ question: QUESTION, messages: msgs })]);
  view.chat = fold(empty(), page({ question: QUESTION, messages: msgs }));
  view.scroll = ScrollHandle.new();
  const list = questionCards(QUESTION, COORDINATOR);
  const rows = timeline(view.chat, list);
  const cardAt = rows.findIndex((row) => row.kind === "card");
  assert.ok(cardAt > 0, "the card is a row after the messages");
  view.drawn = { rows: rows.length, cards: 1 };
  view.pinned = null;
  view.reveal(rows, list);
  assert.deepEqual(view.scroll.revealed, [], "nothing moves by itself");
  herdr.setShared("shprd.chat.focus", { space: COORDINATOR, at: Date.now() + 5 });
  view.focusCard();
  assert.ok(Date.now() < view.litUntil, "the card is outlined");
  view.reveal(rows, list);
  assert.deepEqual(view.scroll.revealed, [cardAt], "the chat scrolls to the card's row");
});

test("a question answered but still pending after the grace is shown disabled, never answered twice", async () => {
  const { view } = asked(QUESTION);
  await view.answerTerminal(questionCards(QUESTION, COORDINATOR)[0], { answers: [{ options: [1] }] });
  assert.equal(view.answered(QUESTION.id), true, "hidden while the record catches up");
  const realNow = Date.now;
  try {
    Date.now = () => realNow() + 7000;
    // A slow program, not a press that did not take: the card comes back, but
    // pressing it again would type its keys blind into whatever shows then.
    assert.equal(view.answered(QUESTION.id), false, "the card is back");
    assert.equal(view.answeredQ, QUESTION.id, "and it knows it was answered");
    const again = await view.answerTerminal(questionCards(QUESTION, COORDINATOR)[0], { answers: [{ options: [2] }] });
    assert.equal(again, undefined);
    assert.equal(view.answeredQ, QUESTION.id, "a second press is refused");
  } finally {
    Date.now = realNow;
  }
});

import { SEND_REFUSED, sendWords } from "../mods/lib/chat.js";

test("a host-refused send reads as plain words", () => {
  assert.equal(sendWords("this host refused the send: not allowed"), SEND_REFUSED);
  assert.equal(sendWords("the service did not answer"), "the service did not answer");
});

test("an open review-out ask draws a card with its three answers, through the chat pane's renderer", async () => {
  const ask = {
    id: "review-out-2",
    task: "OUT",
    kind: "question",
    text: "OUT: its review failed; answer the card `review-out-2`",
    options: ["retry with another round", "take it as it is", "drop it"],
  };
  const board = { tasks: [{ id: "OUT", derived: { status: "needs_you" } }], asks: [ask], needs: [] };
  const [made] = cardsOf(board, { asks: [ask] }).filter((card) => card.task === "OUT");
  assert.ok(made, "the open ask makes a card");
  const { view } = panel();
  record(true);
  let nodes;
  try {
    nodes = walk(view.card(herdr.theme(), { red: "#f00", amber: "#fa0", green: "#0f0" }, made));
  } finally {
    record(false);
  }
  const words = nodes.flatMap((node) => node.kids.filter((kid) => typeof kid === "string")).join("\n");
  for (const choice of ["retry with another round", "take it as it is", "drop it"]) {
    assert.ok(words.includes(choice), `the drawn card offers "${choice}"`);
  }
  assert.ok(nodes.some((node) => node.idv === `chat-card-${made.id}`), "the card is drawn");
});

test("a chat pane showing a task inside the coordinator's tab reads the task, not the coordinator", () => {
  const taskChat = { pane: "p7", terminal: null, mod: CHAT_MOD, tab: "tb1", props: { space: "T1" } };
  const view = paneChat({ pane: taskChat, terminals: [], spaces: SPACES });
  assert.equal(view.space, "T1");
  assert.equal(view.chatOnly, true, "no agent is parked behind it");
  const plain = paneChat({ pane: { ...taskChat, props: {} }, terminals: [], spaces: SPACES });
  assert.equal(plain.space, COORDINATOR, "without props it still follows its tab");
});

test("Show terminal in a pane fixed to a task opens that task's terminal in the thread", () => {
  herdr.reset();
  herdr.setProps({ space: "T1" });
  const { view } = panel();
  view.fixed = "T1";
  view.space = "T1";
  view.showTerminal();
  assert.equal(herdr.SHARED.has("shprd.pane.terminal"), false, "no request for a pane to act on");
  assert.ok(herdr.RUNS.some((r) => r.name === "layout.select" && r.args?.child === "tasks-thread-term"));
  herdr.reset();
  view.fixed = null;
  view.space = COORDINATOR;
  view.showTerminal();
  assert.equal(herdr.SHARED.get("shprd.pane.terminal").space, COORDINATOR, "the coordinator still asks its own pane");
});

// -- reads on change (SHP-104: D18, D45) ---------------------------------------

test("a pass moves only the board: the chat reads the board, not its conversation or settings", async () => {
  const { view, calls, cx } = panel([page()]);
  view.loaded = new Set();
  let boards = 0;
  view.client.state = async () => {
    boards += 1;
    return { version: "v1", tasks: [], asks: [] };
  };
  await view.refresh();
  const chats = () => calls.filter((call) => call.method === "GET" && call.path.startsWith("/api/chat")).length;
  assert.equal(chats(), 1);
  const settle = () => new Promise((resolve) => setTimeout(resolve, 5));
  const token = (v, c) => herdr.setShared("board.feed", { sid: "abc", boards: { "": { v, c } } });

  token("v1", "1:1");
  view.beat(cx);
  await settle();
  assert.equal(chats(), 1, "the first look at the token is no reason to read");

  // A pass: the board's version and the change file move together.
  token("v2", "2:2");
  view.beat(cx);
  await settle();
  assert.equal(chats(), 1, "the conversation is not read for a pass");
  assert.ok(!view.settingsDue, "nor the settings");
  assert.ok(boards >= 2, "the board is");

  // The change file alone: the agent's record grew (the service's poke) or a settings write.
  view.client.state = async () => ({ version: "v2", tasks: [], asks: [] });
  view.state = { version: "v2", tasks: [], asks: [] };
  token("v2", "3:3");
  view.beat(cx);
  await settle();
  assert.equal(chats(), 2, "a poke reads the conversation at once");

  // The timer inside the slow floor reads no conversation while the reader is live.
  await view.refresh(cx, "floor");
  assert.equal(chats(), 2);
  // A send or a switch reads it whatever the floor.
  await view.refresh();
  assert.equal(chats(), 3);
});

test("a growing transcript reads the chat alone: the chat follows the change file's chat counter (ND20)", async () => {
  const { view, calls, cx } = panel([page(), page(), page(), page()]);
  view.loaded = new Set();
  view.client.state = async () => ({ version: "v1", tasks: [], asks: [] });
  await view.refresh();
  const chats = () => calls.filter((call) => call.method === "GET" && call.path.startsWith("/api/chat")).length;
  const before = chats();
  const settle = (ms = 20) => new Promise((resolve) => setTimeout(resolve, ms));
  let n = 0;
  const write = (chat) => herdr.putFile(changeFile("/state"), JSON.stringify({ seq: 1, at_ms: 100 + chat, stamp: 100, chat }));
  write(1);
  herdr.setWatch(() => new Promise((resolve) => setTimeout(() => resolve([changeFile("/state")]), 3)));
  view.followTranscript({ ...cx, spawn: (work) => work });
  await settle();
  assert.equal(chats(), before, "the first look at the file is only a baseline");
  for (n = 2; n <= 3; n += 1) {
    write(n);
    await settle();
  }
  assert.ok(chats() > before, "a transcript poke reads the conversation");
  assert.ok(!view.settingsDue, "and never the settings");
  herdr.setWatch(() => new Promise(() => {}));
  stopFollowing(view);
});

test("a paint starts no read and works out no conversation: that is the beat's (D19)", () => {
  const { view } = panel([page()]);
  view.thread = true;
  view.fixed = null;
  view.drawn = { rows: 0, cards: 0 };
  view.pinned = null;
  const calls = [];
  for (const name of ["follow_space", "refresh", "forget"]) view[name] = () => {
    calls.push(name);
    return Promise.resolve();
  };
  view.render();
  view.render();
  assert.deepEqual(calls, [], "render calls none of follow_space, refresh, forget");
  view.beat(view.cx);
  assert.ok(calls.includes("follow_space"), "the beat is where the thread follows the open task");
  assert.ok(calls.includes("refresh"), "and where a stale chat catches up");
});

test("a card's Review opens the Accept card, and a chose word lapses so the card has its buttons back (ND22, ND23)", async () => {
  herdr.OVERLAYS.length = 0;
  const { view } = panel();
  view.state = { tasks: [{ id: "T9", title: "nine", status: "ready" }] };
  const card = { id: "need:9", title: "Ready", text: "t", buttons: [
    { label: "Review", action: "review", task: "T9" },
    { label: "Dismiss", action: "dismiss", payload: { kind: "need.dismiss", seq: 9 } },
  ] };
  await view.choose(card, card.buttons[0]);
  assert.equal(herdr.OVERLAYS.length, 1, "the Accept card opened");
  assert.equal(herdr.OVERLAYS[0].mod, "shprd-accept");
  assert.equal(herdr.OVERLAYS[0].props.task, "T9");
  assert.equal(view.pressOf(card.id).phase, "chose");
  const real = Date.now;
  try {
    Date.now = () => real() + 6000;
    assert.equal(view.pressOf(card.id), null, "the card draws its buttons again");
  } finally {
    Date.now = real;
  }
});

test("the `button:<label>` command presses the shown card's button as a click does (live proof hook)", async () => {
  herdr.OVERLAYS.length = 0;
  const { view } = panel();
  view.state = { tasks: [{ id: "T8", title: "eight", status: "ready" }] };
  const card = { id: "need:8", title: "Ready", text: "t", buttons: [{ label: "Review", action: "review", task: "T8" }] };
  view.shown = [card];
  view.command("button:Review", null);
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(herdr.OVERLAYS.length, 1, "the Accept card opened");
});

// -- SHP-148 D9: a task id with no dash is still a task's name --

test("D9: a tab named T37 is a task's, not the coordinator's", async () => {
  const { looksLikeTask } = await import("../mods/lib/chat.js");
  assert.equal(looksLikeTask("T37"), true);
  assert.equal(looksLikeTask("SHP-12"), true);
  assert.equal(looksLikeTask("Terminal"), false);
  assert.equal(looksLikeTask("api"), false);
  // Ordinary tab names that end in digits are not ids.
  for (const name of ["Terminal2", "main3", "claude2", "zsh1"]) assert.equal(looksLikeTask(name), false, name);
});

test("D9: a lone props-less chat pane's own tab is used, not the shown one", () => {
  herdr.setSpaces([{ id: "sp", active: true, tabs: [{ id: "tabA", name: "Terminal", active: true }, { id: "tabB", name: "T37" }] }]);
  herdr.setPanes([{ pane: "c1", mod: "shprd-chat", tab: "tabB" }]);
  const view = new Chat();
  assert.equal(view.ownTab()?.id, "tabB");
  herdr.setPanes([{ pane: "c1", mod: "shprd-chat", tab: "tabB" }, { pane: "c2", mod: "shprd-chat", tab: "tabA" }]);
  assert.equal(view.ownTab()?.id, "tabA", "two such panes: the shown tab stands in");
  herdr.setPanes([]);
  herdr.setSpaces([]);
});

// -- SHP-265: a code block's copy icon -------------------------------------------

test("SHP-265: segments split fenced code and lone commands from prose, and copy the exact text", () => {
  const text = "Run this:\n```sh\nshprd run start\nshprd tick\n```\nthen\n`shprd status`\nand `inline` stays prose.";
  const parts = segments(text);
  assert.deepEqual(
    parts.map((part) => part.kind),
    ["prose", "code", "prose", "code", "prose"],
  );
  assert.equal(parts[1].copy, "shprd run start\nshprd tick", "no fence markers and no newline added");
  assert.equal(parts[1].text, "```sh\nshprd run start\nshprd tick\n```");
  assert.equal(parts[3].copy, "shprd status");
  assert.equal(parts[4].text, "and `inline` stays prose.");
  // A reply still arriving: an unclosed fence runs to the end.
  assert.equal(segments("```\nls -la").at(0).copy, "ls -la");
  // Words alone are one prose part, untouched.
  assert.deepEqual(segments("just words\n\nmore"), [{ kind: "prose", text: "just words\n\nmore" }]);
  assert.equal(COPIED_MS, 2000);
});

test("SHP-265: the copy icon writes the block's text, turns into a check for 2 s and has a Copy tooltip", () => {
  const { view } = panel();
  const copies = [];
  const timers = [];
  view.cx.write_to_clipboard = (text) => copies.push(text);
  view.cx.timer = { after: (ms, fn) => (timers.push({ ms, fn }), { cancel() {} }) };
  const message = { role: "assistant", text: "x", at_ms: 1, tools: [] };
  const draw = () => {
    record(true);
    const body = view.body(herdr.theme(), "k", message, "Run:\n```sh\nls -la\n```");
    record(false);
    return walk(body);
  };
  const icon = () => draw().find((node) => node.idv === "chat-copy-k-1");
  assert.equal(icon().tip, "Copy");
  assert.ok(icon().kids.length === 1);
  const before = JSON.stringify(icon().kids[0].__node?.src ?? icon().kids[0]);
  icon().click({}, view.cx);
  assert.deepEqual(copies, ["ls -la"]);
  assert.equal(timers.at(-1).ms, COPIED_MS);
  assert.notEqual(JSON.stringify(icon().kids[0].__node?.src ?? icon().kids[0]), before, "the icon is the check now");
  timers.at(-1).fn();
  assert.equal(JSON.stringify(icon().kids[0].__node?.src ?? icon().kids[0]), before);
});

// What the service's reader hands over for the recorded Claude turns of
// `crates/shprd-agents/tests/fixtures/claude-attachments/*.jsonl`: Claude rewrote
// the pasted path to `[Image #N]` and recorded the path on a line of its own, and
// the reader folds that to the person's words plus the files' paths.
const SHOT = "/Users/x/repo/.shprd/attachments/1796483719315-1/1-Screenshot_2026-12-05_at_10.15.03_PM.png";

test("an echo settles against the line Claude rewrote: words and files, no duplicate bubble", () => {
  const sent = echoOf({ text: "leftover repo space can't be deleted", attachments: [{ path: "/Users/x/Desktop/Screenshot 2026-12-05 at 10.15.03 PM.png", name: "Screenshot 2026-12-05 at 10.15.03 PM.png" }] }, 100_000);
  const turn = normalize({ role: "user", text: "leftover repo space can't be deleted", at_ms: 100_200, attachments: [SHOT] });
  assert.deepEqual(settleEchoes([sent], [turn], 100_300), []);
  assert.deepEqual(turn.attachments, [{ path: SHOT, name: "Screenshot_2026-12-05_at_10.15.03_PM.png" }], "the chip carries the file's name and path");
  const drawn = withEchoes({ messages: [turn] }, settleEchoes([sent], [turn], 100_300)).messages;
  assert.equal(drawn.length, 1, "one sent message is one bubble");
});

test("an image alone and two images each settle one echo", () => {
  const alone = echoOf({ text: "", attachments: [{ path: "/t/Screenshot 2026-12-05 at 10.15.03 PM.png", name: "Screenshot 2026-12-05 at 10.15.03 PM.png" }] }, 100_000);
  assert.deepEqual(settleEchoes([alone], [normalize({ role: "user", text: "", at_ms: 100_100, attachments: [SHOT] })], 100_200), []);
  const two = echoOf({ text: "compare these", attachments: [{ path: "/t/a.png", name: "a.png" }, { path: "/t/b.png", name: "b.png" }] }, 100_000);
  const turn = normalize({ role: "user", text: "compare these", at_ms: 100_100, attachments: ["/x/1-a.png", "/x/2-b.png"] });
  assert.deepEqual(settleEchoes([two], [turn], 100_200), []);
  const one = normalize({ role: "user", text: "compare these", at_ms: 100_100, attachments: ["/x/1-a.png"] });
  assert.deepEqual(settleEchoes([two], [one], 100_200), [two], "a different number of files is another message");
});

test("an echo is matched on the file count, not the names (SHP-4: the stored name is not the one the person saw)", () => {
  const sent = echoOf({ text: "see", attachments: [{ path: "/t/a.png", name: "a.png" }] }, 100_000);
  const same = normalize({ role: "user", text: "see", at_ms: 100_100, attachments: ["/x/1-a.png"] });
  const other = normalize({ role: "user", text: "see", at_ms: 100_100, attachments: ["/x/1-other.png"] });
  assert.deepEqual(settleEchoes([sent], [same], 100_200), []);
  assert.deepEqual(settleEchoes([sent], [other], 100_200), [], "a renamed stored copy is still this turn");
  const two = normalize({ role: "user", text: "see", at_ms: 100_100, attachments: ["/x/1-a.png", "/x/2-b.png"] });
  assert.deepEqual(settleEchoes([sent], [two], 100_200), [sent], "another number of files: another turn");
});

test("an echo no line matches is dropped after its grace once a line of its turn exists; a plain echo is not", () => {
  const sent = echoOf({ text: "words Claude changed", attachments: [{ path: "/t/a.png", name: "a.png" }] }, 100_000);
  const odd = normalize({ role: "user", text: "something else entirely", at_ms: 100_400 });
  assert.deepEqual(settleEchoes([sent], [odd], 105_000), [sent], "inside the grace the echo waits");
  assert.deepEqual(settleEchoes([sent], [odd], 120_000), [], "after it, the line of its turn replaces the echo");
  assert.deepEqual(settleEchoes([sent], [], 120_000), [sent], "no line of its turn yet: still waiting");
  assert.deepEqual(settleEchoes([sent], [normalize({ role: "user", text: "old", at_ms: 1000 })], 120_000), [sent], "an older line is another turn");
});

test("a message of only files is a row of its own", () => {
  const rows = timeline({ messages: [normalize({ role: "user", text: "", attachments: [SHOT], at_ms: 5 })] });
  assert.equal(rows.filter((r) => r.kind === "message").length, 1);
});

const many = (n, from = 0) => Array.from({ length: n }, (_, i) => ({ role: "user", text: `w${from + i}`, at_ms: from + i }));

test("the window grows on top by a step, never beyond what is held, and shrinks to the newest rows", () => {
  assert.equal(growWindow(WINDOW, 500), WINDOW + WINDOW_STEP);
  assert.equal(growWindow(WINDOW, WINDOW + 5), WINDOW + 5);
  assert.equal(growWindow(0, 0), 0);
  assert.equal(shrinkWindow(500), WINDOW);
  assert.equal(shrinkWindow(7), 7);
  assert.equal(shrinkWindow(500, 10), 10);
});

test("a window keeps its top message when messages come in at the end or in front", () => {
  const chat = fold(empty(), page({ messages: many(200), older: "s1@0" }));
  const top = chat.messages[200 - 80];
  assert.equal(anchorWindow(chat.messages, top), 80);
  const more = fold(chat, page({ messages: many(5, 200) }));
  assert.equal(anchorWindow(more.messages, top), 85, "new messages at the end are not a reason to move the top");
  const older = foldOlder(chat, page({ messages: many(30, -30), older: null }));
  assert.equal(anchorWindow(older.messages, top), 80, "an older page in front does not draw more than was drawn");
  assert.equal(anchorWindow(chat.messages, null), WINDOW);
  assert.equal(anchorWindow(chat.messages, { text: "gone" }), WINDOW, "a replaced top starts the window over");
});

test("a window that does not reach the oldest message has no older or start row", () => {
  const chat = fold(empty(), page({ messages: many(200), older: "s1@0" }));
  const kinds = (c) => timeline(c, []).map((r) => r.kind);
  assert.equal(windowed(chat, 60).messages.length, 60);
  assert.equal(windowed(chat, 60).messages.at(-1).text, "w199");
  assert.ok(!kinds(windowed(chat, 60)).includes("older"));
  assert.ok(!kinds(windowed(chat, 60)).includes("top"));
  assert.equal(kinds(windowed(chat, 200))[0], "older", "the whole of what is held reaches the older cursor");
  assert.equal(windowed(chat, 500), chat);
  assert.equal(kinds(windowed({ ...chat, older: null }, 200))[0], "top", "the real start");
});

test("held messages stay within KEEP while reading back, and back at the bottom the newest page returns", () => {
  let chat = fold(empty(), page({ cursor: "s1@4000", messages: many(KEEP - 10, 4000), older: "s1@3000" }));
  chat = foldOlder(chat, page({ messages: many(50, 3950), older: "s1@2900" }));
  assert.equal(chat.messages.length, KEEP);
  assert.equal(chat.messages[0].text, "w3950");
  assert.equal(chat.detached, true);
  assert.equal(chat.cursor, "", "the dropped newest end is read again later");
  assert.equal(chat.older, "s1@2900");
  // A forward page while detached does not move what is shown.
  const quiet = fold(chat, page({ cursor: "s1@4100", messages: many(3, 9000), older: "s1@1" }));
  assert.equal(quiet.messages, chat.messages);
  assert.equal(quiet.older, "s1@2900");
  const back = settle(chat);
  assert.equal(back.detached, false);
  assert.equal(back.cursor, "");
  assert.equal(back.expanded, false);
  // The next read is the newest page again and replaces what was held.
  const fresh = fold(back, page({ cursor: "s1@4100", messages: many(40, 4060), older: "s1@4059" }));
  assert.equal(fresh.messages.length, 40);
  assert.equal(fresh.messages[0].text, "w4060");
  assert.equal(fresh.older, "s1@4059");
  const small = fold(empty(), page({ messages: many(10) }));
  assert.equal(settle(small), small, "a chat within KEEP is unchanged");
});

test("at the bottom means the end of the content is in view", () => {
  assert.ok(atBottom({ y: 0, view: 500, content: 300 }), "nothing to scroll");
  assert.ok(atBottom({ y: 4500, view: 500, content: 5000 }));
  assert.ok(!atBottom({ y: 4500 - NEAR_BOTTOM - 1, view: 500, content: 5000 }));
  assert.ok(!atBottom({ y: 100, view: 500, content: 5000 }));
});

test("the view draws the newest window, grows it near the top keeping the first row, and shrinks back at the bottom", () => {
  const { view } = panel();
  view.chat = fold(empty(), page({ messages: many(200), older: null }));
  let spot = { y: 0, view: 500, content: 5000 };
  view.scroll = ScrollHandle.new();
  view.scroll.offset = () => ({ x: 0, y: spot.y });
  view.scroll.viewport_size = () => ({ width: 300, height: spot.view });
  view.scroll.content_size = () => ({ width: 300, height: spot.content });
  view.pinned = null;
  const drawn = () => timeline(view.windowOf(view.chat), []).filter((r) => r.kind === "message");
  assert.equal(drawn().length, WINDOW, "opens on the newest window");
  view.reveal(timeline(view.windowOf(view.chat), []), []);
  // Scrolled up, near the top: the next window is drawn, the old first row held.
  view.wheel({ delta: { x: 0, y: 40 } });
  spot = { y: 50, view: 500, content: 5000 };
  const first = view.firstKey;
  view.watchScroll();
  assert.equal(view.following, false);
  assert.equal(view.hold, first);
  assert.equal(drawn().length, WINDOW + WINDOW_STEP);
  // A message arriving while scrolled up does not move the window's top.
  const top = view.topMsg;
  view.chat = fold(view.chat, page({ messages: many(2, 300) }));
  assert.equal(drawn().length, WINDOW + WINDOW_STEP + 2);
  assert.equal(view.topMsg, top);
  // Back at the bottom: the newest rows again.
  view.letGoUntil = 0;
  spot = { y: 4500, view: 500, content: 5000 };
  view.watchScroll();
  assert.equal(view.following, true);
  assert.equal(drawn().length, WINDOW);
});

test("at the top of a window that holds every message, the older page is read by itself, one at a time, with a quiet line meanwhile", async () => {
  const older = page({ messages: many(30, -30), older: null });
  const { view } = panel([page({ messages: many(70), older: "s1@0" }), older]);
  await view.refresh();
  view.scroll = ScrollHandle.new();
  view.scroll.offset = () => ({ x: 0, y: 0 });
  view.scroll.viewport_size = () => ({ width: 300, height: 500 });
  view.scroll.content_size = () => ({ width: 300, height: 5000 });
  view.pinned = null;
  view.following = false;
  view.win = 70;
  const rowKinds = () => timeline(view.windowOf(view.chat), []).map((r) => r.kind);
  assert.equal(rowKinds()[0], "older");
  const real = view.client.call.bind(view.client);
  let asked = 0;
  view.client.call = (...args) => {
    asked += 1;
    return real(...args);
  };
  view.watchScroll();
  assert.equal(view.loadingOlder, true, "the read started");
  view.watchScroll();
  await new Promise((resolve) => setTimeout(resolve, 5));
  assert.equal(view.chat.messages.length, 100, "the page went in front");
  assert.equal(view.chat.older, null);
  assert.equal(view.loadingOlder, false);
  assert.equal(view.windowOf(view.chat).messages.length, 70, "the drawn window did not jump to the whole page");
  assert.equal(asked, 1, "one read for the older page, not one per tick");
});

test("a full window follows a new reply to the bottom, keeps a growing reply at its end, and leaves a scrolled-up person alone", () => {
  const { view } = panel();
  view.chat = fold(empty(), page({ messages: many(WINDOW + 5), older: null }));
  view.scroll = ScrollHandle.new();
  let spot = { y: 4500, view: 500, content: 5000 };
  view.scroll.offset = () => ({ x: 0, y: spot.y });
  view.scroll.viewport_size = () => ({ width: 300, height: spot.view });
  view.scroll.content_size = () => ({ width: 300, height: spot.content });
  view.pinned = null;
  view.following = true;
  view.drawn = { rows: 0, cards: 0 };
  const draw = () => {
    const rows = timeline(view.windowOf(view.chat), []);
    view.reveal(rows, []);
    return rows;
  };
  const first = draw();
  view.scroll.revealed = [];
  // A reply while at the bottom: the window slides (same row count) yet the view follows.
  view.chat = fold(view.chat, page({ messages: many(1, 900) }));
  const next = draw();
  assert.equal(next.length, first.length, "the full window slides, it does not grow");
  assert.deepEqual(view.scroll.revealed, [next.length], "the newest reply is scrolled to");
  // The reply streams: same key, more text.
  view.scroll.revealed = [];
  const last = view.chat.messages[view.chat.messages.length - 1];
  view.chat = { ...view.chat, messages: [...view.chat.messages.slice(0, -1), { ...last, text: `${last.text} and much more words` }] };
  const grown = draw();
  assert.deepEqual(view.scroll.revealed, [grown.length], "a growing reply keeps the view at its end");
  // Scrolled up: a new message does not move the view.
  view.following = false;
  view.scroll.revealed = [];
  view.chat = fold(view.chat, page({ messages: many(1, 901) }));
  draw();
  assert.deepEqual(view.scroll.revealed, []);
});

test("a chat opened with messages lands at its end on the first draw", () => {
  const { view } = panel();
  view.chat = fold(empty(), page({ messages: many(WINDOW + 5), older: null }));
  view.scroll = ScrollHandle.new();
  view.scroll.offset = () => ({ x: 0, y: 0 });
  view.scroll.viewport_size = () => ({ width: 300, height: 500 });
  view.scroll.content_size = () => ({ width: 300, height: 5000 });
  // The state a chat opens with (the constructor's own): asked to go to the bottom, following, nothing drawn yet.
  view.pinned = "bottom";
  view.hold = null;
  view.following = true;
  view.drawn = { rows: 0, cards: 0 };
  view.scroll.revealed = [];
  const rows = timeline(view.windowOf(view.chat), []);
  view.reveal(rows, []);
  assert.deepEqual(view.scroll.revealed, [rows.length], "the first draw scrolls to the end");
});


/** A chat mounted on a fake scroll view whose offsets a test moves. */
function follower() {
  const { view } = panel();
  view.chat = fold(empty(), page({ messages: many(WINDOW + 5), older: null }));
  view.scroll = ScrollHandle.new();
  const spot = { y: 4500, view: 500, content: 5000 };
  view.scroll.offset = () => ({ x: 0, y: spot.y });
  view.scroll.viewport_size = () => ({ width: 300, height: spot.view });
  view.scroll.content_size = () => ({ width: 300, height: spot.content });
  view.pinned = null;
  view.hold = null;
  view.following = true;
  view.drawn = { rows: 0, cards: 0 };
  // One frame: the draw (reveal scrolls to the end when following), then the 60 ms poll.
  const frame = () => {
    const rows = timeline(view.windowOf(view.chat), []);
    view.scroll.revealed = [];
    view.reveal(rows, []);
    const scrolled = view.scroll.revealed.length > 0;
    if (scrolled) spot.y = Math.max(0, spot.content - spot.view);
    view.watchScroll();
    return { rows, scrolled };
  };
  frame();
  return { view, spot, frame };
}

const tools = (id, n = 1) => ({ id, role: "agent", kind: "tools", text: "", calls: Array.from({ length: n }, (_, i) => ({ id: `${id}-${i}`, name: "Bash", detail: "ls" })) });

test("SHP-303: a five-reply turn with tool rows and pauses stays at the end after every reply", () => {
  const { view, spot, frame } = follower();
  for (let n = 1; n <= 5; n += 1) {
    view.chat = fold(view.chat, page({ messages: many(1, 1000 * n) }));
    spot.content += 700; // the reply laid out tall
    const { scrolled } = frame();
    assert.ok(scrolled, `reply ${n} is scrolled to`);
    // The layout lands after the scroll: taller, the view where it was, and the offset even drifting up as heights are measured.
    spot.content += 300;
    spot.y -= 40;
    frame(); // the poll sees it off the bottom and asks for the end
    frame(); // the next draw goes there
    assert.equal(view.following, true, `still following after reply ${n} was measured`);
    assert.equal(atBottom({ y: spot.y, view: spot.view, content: spot.content }), true, `reply ${n}'s end is in view`);
    // The tool row, then the pause with the working footer changing the view's height.
    view.chat = fold(view.chat, page({ messages: many(1, 1000 * n + 50) }));
    spot.content += 60;
    frame();
    spot.view -= 24;
    spot.y = Math.max(0, spot.y - 5);
    frame();
    spot.view += 24;
    frame();
    frame();
    for (let tick = 0; tick < 3; tick += 1) frame();
    assert.equal(atBottom({ y: spot.y, view: spot.view, content: spot.content }), true, `the tool row of reply ${n} is in view`);
    assert.equal(view.following, true);
  }
});

test("SHP-303: only the person's wheel-up lets go; later replies do not move the view; reaching the bottom follows again", async () => {
  const { view, spot, frame } = follower();
  view.chat = fold(view.chat, page({ messages: many(1, 900) }));
  spot.content += 700;
  frame();
  // The person wheels up (a positive delta.y): following is off at once, with no offset read.
  view.wheel({ delta: { x: 0, y: 40 } });
  assert.equal(view.following, false);
  spot.y -= 600;
  frame();
  assert.equal(view.following, false, "away from the bottom, still not following");
  const at = spot.y;
  for (let n = 1; n <= 3; n += 1) {
    view.chat = fold(view.chat, page({ messages: many(1, 910 + n) }));
    spot.content += 700;
    const { scrolled } = frame();
    assert.equal(scrolled, false, `reply ${n} does not move the view`);
  }
  assert.equal(spot.y, at);
  // A wheel down is not a reason to follow; the bottom is.
  view.wheel({ delta: { x: 0, y: -40 } });
  assert.equal(view.following, false);
  view.letGoUntil = 0;
  spot.y = spot.content - spot.view;
  frame();
  assert.equal(view.following, true, "back at the bottom follows again");
  view.chat = fold(view.chat, page({ messages: many(1, 930) }));
  spot.content += 700;
  assert.ok(frame().scrolled, "and the next reply is scrolled to");
});

test("SHP-303: a press on the scrollbar that ends away from the bottom lets go", () => {
  const { view, spot, frame } = follower();
  view.grabbedAt = Date.now();
  spot.y -= 800;
  view.watchScroll();
  assert.equal(view.following, false);
  view.grabbedAt = 0;
  view.chat = fold(view.chat, page({ messages: many(1, 940) }));
  assert.equal(frame().scrolled, false);
});

test("SHP-303: a grab whose release never arrived does not block following at the bottom", () => {
  const { view, spot, frame } = follower();
  view.grabbedAt = Date.now();
  spot.y -= 800;
  view.watchScroll();
  assert.equal(view.following, false);
  // The release landed outside the list: grabbedAt is still set. Back at the bottom follows.
  view.letGoUntil = 0;
  spot.y = spot.content - spot.view;
  view.watchScroll();
  assert.equal(view.following, true);
  view.wheel({ delta: { x: 0, y: -10 } });
  assert.equal(view.grabbedAt, 0, "a wheel ends a stale grab");
  assert.equal(view.pressedAt, 0);
  view.chat = fold(view.chat, page({ messages: many(1, 950) }));
  spot.content += 700;
  assert.ok(frame().scrolled);
});

test("SHP-303: a press on a row control while following keeps following and the end in view", () => {
  const { view, spot, frame } = follower();
  // A press inside the rows, away from the right-edge strip: not a grab.
  const bounds = { x: 0, y: 0, width: 600, height: 400 };
  view.grabbedAt = onScrollbar({ bounds, position: { x: 300, y: 200 } }) ? Date.now() : 0;
  assert.equal(view.grabbedAt, 0);
  // "Show more" grows the row; layout drifts the offset up.
  spot.content += 500;
  spot.y -= 200;
  frame();
  frame();
  assert.equal(view.following, true);
  assert.equal(atBottom({ y: spot.y, view: spot.view, content: spot.content }), true);
  // A press on the strip is a grab.
  assert.equal(onScrollbar({ bounds, position: { x: 595, y: 200 } }), true);
  assert.equal(onScrollbar({ position: { x: 595, y: 200 } }), false, "unknown geometry is not a grab");
});

test("SHP-303: a press then an offset move up with no size change lets go; with a size change it does not", () => {
  const { view, spot, frame } = follower();
  view.pressedAt = Date.now();
  view.watchScroll();
  spot.y -= 800;
  view.watchScroll();
  assert.equal(view.following, false);
  const b = follower();
  b.view.pressedAt = Date.now();
  b.view.watchScroll();
  b.spot.content -= 400;
  b.spot.y -= 800;
  b.frame();
  b.frame();
  assert.equal(b.view.following, true);
});

test("SHP-303: a collapse of an earlier message while following keeps the end in view", () => {
  const { view, spot, frame } = follower();
  // The collapse measured shorter and the offset was clamped up under it: layout, not the person.
  spot.content -= 900;
  spot.y = spot.content - spot.view - 300;
  frame();
  frame();
  assert.equal(view.following, true);
  assert.equal(atBottom({ y: spot.y, view: spot.view, content: spot.content }), true);
});

test("SHP-303: a task opened at its waiting card stays at the card through ticks and new rows; reaching the bottom follows again", () => {
  const { view, spot } = follower();
  const list = questionCards(QUESTION, COORDINATOR);
  const frameWith = () => {
    const rows = timeline(view.windowOf(view.chat), list);
    view.scroll.revealed = [];
    view.reveal(rows, list);
    return { rows, revealed: view.scroll.revealed.slice() };
  };
  view.pinned = "card";
  const { rows, revealed } = frameWith();
  const cardAt = rows.findIndex((row) => row.kind === "card");
  assert.deepEqual(revealed, [cardAt], "opens at the card");
  assert.equal(view.following, false, "looking at the card is not following the end");
  // The scroll lands at the card (far from the bottom); the settle window passes.
  spot.y = 1200;
  view.settleUntil = 0;
  for (let tick = 0; tick < 4; tick += 1) {
    view.watchScroll();
    assert.equal(view.pinned, null, `tick ${tick} does not ask for the end`);
  }
  for (let n = 1; n <= 3; n += 1) {
    view.chat = fold(view.chat, page({ messages: many(1, 960 + n) }));
    spot.content += 700;
    assert.deepEqual(frameWith().revealed, [], `new row ${n} does not move the view`);
    view.watchScroll();
    assert.equal(view.pinned, null);
  }
  assert.equal(spot.y, 1200);
  // Reaching the bottom follows again.
  spot.y = spot.content - spot.view;
  view.letGoUntil = 0;
  view.watchScroll();
  assert.equal(view.following, true);
  view.chat = fold(view.chat, page({ messages: many(1, 990) }));
  spot.content += 700;
  assert.ok(frameWith().revealed.length > 0, "the next reply is scrolled to");
});

test("bare-named spaces: served or coordinator-tab spaces are the coordinator's, tasks by task tab", () => {
  const bare = [
    { id: "sp1", name: "shop", folder: "/r/shop", tabs: [{ id: "tb1" }] },
    { id: "sp2", name: "own", folder: "/r/own", tabs: [{ id: "tb2" }] },
    { id: "sp3", name: "shop", folder: "/r/other", tabs: [{ id: "shprd-coordinator-sp3" }, { id: "tb9", name: "T1" }] },
  ];
  const served = [{ id: "s1", name: "shop", folder: "/r/shop/", herdr_id: "" }];
  assert.equal(spaceOfTab("tb1", bare, served), COORDINATOR, "served by folder");
  assert.equal(spaceOfTab("tb1", bare, [{ id: "s1", herdr_id: "sp1" }]), COORDINATOR, "served by herdr_id");
  assert.equal(spaceOfTab("tb2", bare, served), null, "a person's own space stays other");
  assert.equal(spaceOfTab("shprd-coordinator-sp3", bare), COORDINATOR, "holds the coordinator tab");
  const pane = { mod: "shprd-chat", tab: "tb1", pane: "p1", terminal: "t1", status: "idle", props: {} };
  const view = paneChat({ pane: { ...pane, mod: "terminal" }, spaces: bare, served });
  assert.equal(view.canSwitch, true);
  assert.equal(view.space, COORDINATOR);
  assert.equal(spaceOfTab("tb1", SPACES), COORDINATOR, "the old shprd · name still works");
  // A task's tab in a bare-named served space resolves to its task.
  const withTask = [{ id: "sp1", name: "tcalc", folder: "/r/tcalc", tabs: [{ id: "tb0" }, { id: "tbT", name: "SHP-12" }] }];
  const servedCalc = [{ id: "s1", name: "tcalc", folder: "/r/tcalc", herdr_id: "sp1" }];
  const live = [{ address: "tw", state: "live", labels: { "shprd.task": "SHP-12", "shprd.role": "worker" } }];
  assert.equal(taskOfTab("tbT", withTask, live), "SHP-12");
  const taskPane = { pane: "p2", mod: CHAT_MOD, tab: "tbT" };
  const taskView = paneChat({ pane: taskPane, terminals: live, spaces: withTask, served: servedCalc });
  assert.equal(taskView.space, "SHP-12");
  assert.equal(taskView.taskTab, true);
  assert.equal(taskView.canSwitch, true);
});

// ---- SHP-7: reply to a message ----

/** Draws the row of `message` and answers its recorded elements. */
function drawRow(view, message) {
  const row = timeline(fold(empty(), page({ messages: [message] })), []).find((r) => r.kind === "message");
  view.handleSlot = 0;
  record(true);
  try {
    return { row, nodes: walk(view.message(herdr.theme(), row)) };
  } finally {
    record(false);
  }
}

const SAID = { role: "assistant", text: "The build is\nfinished and green.", tools: [], at_ms: 1 };

test("hovering a bubble shows Reply beside it, and pressing it quotes that message above the composer", () => {
  const { view } = panel([page()]);
  let drawn = drawRow(view, SAID);
  assert.equal(drawn.nodes.some((n) => n.kids.includes("↩ Reply")), false, "no Reply until the pointer is over the row");
  const hover = drawn.nodes.find((n) => n.hover).hover;
  hover(true, { notify() {} });
  drawn = drawRow(view, SAID);
  const reply = drawn.nodes.find((n) => n.kids.includes("↩ Reply"));
  assert.ok(reply?.click, "Reply is a button");
  reply.click({}, { notify() {}, stop_propagation() {} });
  assert.deepEqual(view.quote, { author: "the coordinator", excerpt: "The build is finished and green.", key: drawn.row.key });
  record(true);
  try {
    const strip = walk(view.quoteStrip(herdr.theme()));
    const words = strip.flatMap((n) => n.kids.filter((k) => typeof k === "string"));
    assert.ok(words.includes("the coordinator") && words.includes("The build is finished and green."));
    // The × cancels it, and so does Esc in the composer.
    strip.find((n) => n.idv === "chat-quote-x").click({}, { notify() {}, stop_propagation() {} });
    assert.equal(view.quote, null);
    assert.equal(view.quoteStrip(herdr.theme()), null);
  } finally {
    record(false);
  }
  // The person's own message can be replied to too, and is named "You".
  view.reply({ message: { role: "user", text: "ship it" }, key: "k" });
  assert.equal(view.quote.author, "You");
  view.cancelQuote();
  assert.equal(view.quote, null);
});

test("the Reply control is labelled, focusable, and Enter or Space press it; a focused row shows it without hover", () => {
  const { view } = panel([page()]);
  const focused = new Set();
  let rendering = false;
  view.cx.focus_handle = () => {
    assert.equal(rendering, false, "no focus handle is created during render");
    const h = { is_focused: () => focused.has(h) };
    return h;
  };
  view.handles = new FocusPool(() => view.cx.focus_handle(), 2);
  view.ensureHandles(4);
  rendering = true;
  let drawn = drawRow(view, SAID);
  assert.equal(drawn.nodes.some((n) => n.kids.includes("↩ Reply")), false);
  focused.add(view.handles.get(0, 0));
  drawn = drawRow(view, SAID);
  const reply = drawn.nodes.find((n) => n.kids.includes("↩ Reply"));
  assert.ok(reply, "a focused row shows Reply with no hover");
  assert.equal(reply.tip, "Reply to this message");
  assert.ok(reply.keydown, "Reply handles keys");
  for (const key of ["enter", " "]) {
    view.cancelQuote();
    reply.keydown({ key }, { notify() {}, stop_propagation() {} });
    assert.equal(view.quote?.excerpt, "The build is finished and green.", `${JSON.stringify(key)} presses Reply`);
  }
  view.cancelQuote();
  reply.keydown({ key: "a" }, { notify() {}, stop_propagation() {} });
  assert.equal(view.quote, null);
});

test("Reply works from the keyboard: the quote command replies to the newest message", () => {
  const { view } = panel([page()]);
  view.chat = fold(empty(), page({ messages: [{ ...SAID, text: "older" }, { ...SAID, text: "newest", at_ms: 2 }] }));
  view.shownRows = timeline(view.chat, []);
  view.command("quote", view.cx);
  assert.equal(view.quote.excerpt, "newest");
  view.command("quote:2", view.cx);
  assert.equal(view.quote.excerpt, "older");
  view.command("unquote", view.cx);
  assert.equal(view.quote, null);
});

test("a reply is sent with the quote as a '> ' block before the words, and the strip is cleared", async () => {
  const { view, calls } = panel([page({ messages: [] })]);
  view.quote = { author: "the coordinator", excerpt: "The build is finished and green.", key: "k" };
  view.input.set_value("  great  ");
  await view.send();
  const posted = calls.find((call) => call.method === "POST");
  assert.equal(posted.body.text, "> the coordinator: The build is finished and green.\n\ngreat");
  assert.equal(view.quote, null);
  assert.equal(outgoing(COORDINATOR, "", [], { author: "a", excerpt: "b" }), null, "a quote alone is not a message");
  const withFile = outgoing(COORDINATOR, "see", [{ path: "/x/a.png", name: "a.png" }], { author: "a", excerpt: "b" });
  assert.equal(withFile.text, "> a: b\n\nsee");
  assert.equal(withFile.attachments.length, 1, "it works with attachments");
});

test("a refused reply gives the quote back with the words", async () => {
  const { view } = panel([page({ messages: [] })]);
  view.quote = { author: "You", excerpt: "x", key: "k" };
  view.input.set_value("hello");
  view.client.call = async () => {
    const error = new Error("no open pane");
    error.name = "ServiceError";
    throw error;
  };
  await view.send();
  assert.equal(view.input.value(), "hello");
  assert.equal(view.quote.excerpt, "x");
});

test("a sent reply draws its quote compactly above the words and does not say it twice", () => {
  const { view } = panel([page()]);
  const sent = { role: "user", text: "> the coordinator: The build is finished.\n\ngreat work", tools: [], at_ms: 1 };
  const { nodes } = drawRow(view, sent);
  const words = nodes.flatMap((n) => n.kids.filter((k) => typeof k === "string"));
  assert.equal(words.filter((w) => w.includes("The build is finished.")).length, 1, "the quote shows once");
  assert.ok(nodes.some((n) => String(n.idv).startsWith("chat-quoted-")));
  assert.equal(words.some((w) => w.includes("> ")), false, "no raw '> ' marker");
  assert.deepEqual(splitQuote(sent.text), { quote: { author: "the coordinator", excerpt: "The build is finished." }, body: "great work" });
  assert.deepEqual(splitQuote("plain"), { quote: null, body: "plain" });
});

test("SHP-4: an echo with an attachment is confirmed when the stored name and the blank lines differ", () => {
  const sent = { text: "first\n\nsecond", attachments: [{ path: "/Users/x/Desktop/Screenshot 2026-12-09 at 11.54.10 AM.png", name: "Screenshot 2026-12-09 at 11.54.10 AM.png" }] };
  const echo = echoOf(sent, 1000);
  const line = { role: "user", at_ms: 1500, text: "first\nsecond", attachments: ["/run/att/3-Screenshot_2026-12-09_at_11.58.35_AM.png"] };
  assert.deepEqual(settleEchoes([echo], [line], 1600), [], "one bubble, not two");
  // the same turn again with an uploaded file (no path)
  const up = echoOf({ text: "hi", attachments: [{ upload: "u1", name: "Screenshot 2026-12-09 at 11.54.10 AM.png" }] }, 1000);
  assert.deepEqual(settleEchoes([up], [{ role: "user", at_ms: 1500, text: "hi", attachments: ["/a/1-x_y.png"] }], 1600), []);
  // a different number of files is another turn
  assert.equal(settleEchoes([echo], [{ ...line, attachments: ["/a/1.png", "/a/2.png"] }], 1600).length, 1);
});

test("a confirmed message keeps the file name the person saw, with a blank line in the words", () => {
  const seen = "Screenshot 2026-12-09 at 11.54.10 AM.png";
  const sent = echoOf({ text: "look\n\nhere", attachments: [{ path: "/Users/x/Desktop/" + seen, name: seen }] }, 100_000);
  const turn = normalize({ role: "user", text: "look\nhere", at_ms: 100_200, attachments: [SHOT] });
  const [shown] = nameSent([sent], [turn]);
  assert.deepEqual(shown.attachments, [{ path: SHOT, name: seen }], "the stored path, the sent name");
  assert.deepEqual(settleEchoes([sent], [shown], 100_300), [], "and the echo is gone: one bubble");
  assert.equal(nameSent([], [turn])[0], turn, "a message nobody sent is untouched");
});

test("rows past the first window already have row and Reply handles once the messages are held, none made in render", () => {
  const { view } = panel([page()]);
  let rendering = false;
  const focused = new Set();
  view.cx.focus_handle = () => {
    assert.equal(rendering, false, "no focus handle is created during render");
    const h = { is_focused: () => focused.has(h) };
    return h;
  };
  view.handles = new FocusPool(() => view.cx.focus_handle(), 2);
  const messages = Array.from({ length: WINDOW + 40 }, (_, i) => ({ role: "assistant", text: `m${i}`, tools: [], at_ms: i + 1 }));
  view.chat = { ...view.chat, messages };
  view.syncHandles();
  assert.ok(view.handles.size >= WINDOW + 40);
  // Keyboard focus reaches a row past the first window: render shows its Reply.
  const slot = WINDOW + 10;
  focused.add(view.handles.get(slot, 0));
  const row = timeline(fold(empty(), page({ messages: [SAID] })), []).find((r) => r.kind === "message");
  view.handleSlot = slot;
  rendering = true;
  record(true);
  let nodes;
  try {
    nodes = walk(view.message(herdr.theme(), row));
  } finally {
    record(false);
  }
  assert.ok(nodes.find((n) => n.kids.includes("↩ Reply")), "a keyboard-focused row past the first window shows Reply");
});

test("Reply is reachable by keyboard on a row past 600: Tab through the rows, Enter presses Reply, no handle made in render", () => {
  const { view } = panel([page()]);
  view.thread = true;
  view.fixed = null;
  view.drawn = { rows: 0, cards: 0 };
  view.pinned = null;
  let rendering = false;
  const focused = new Set();
  view.cx.focus_handle = () => {
    assert.equal(rendering, false, "no focus handle is created during render");
    const h = { is_focused: () => focused.has(h) };
    return h;
  };
  view.handles = new FocusPool(() => view.cx.focus_handle(), 2);
  const messages = Array.from({ length: 700 }, (_, i) => ({ role: "assistant", text: `m${i}`, tools: [], at_ms: i + 1 }));
  view.chat = fold(empty(), page({ messages }));
  view.syncHandles();
  // The person has scrolled up through the whole chat: the drawn window holds every row.
  view.following = false;
  view.win = 700;
  view.topMsg = view.chat.messages[0];
  // Draws the view and lists the controls that take focus, in draw order.
  const drawStops = () => {
    rendering = true;
    record(true);
    try {
      return walk(view.render()).filter((n) => n.focus);
    } finally {
      record(false);
      rendering = false;
    }
  };
  // The window's Tab key: focus moves to the next control after the one holding it.
  const tabFrom = (stops) => {
    const at = stops.findIndex((n) => focused.has(n.focus));
    const next = stops[at + 1];
    assert.ok(next, "Tab finds a next stop");
    focused.clear();
    focused.add(next.focus);
  };
  // Start a few rows before message 650 (all past row 600), then Tab forward to its Reply.
  // Each Tab draws the 700-row view once; starting at row 600 made ~100 full draws, which
  // outran the test runner's 5 s limit.
  drawStops();
  const key650 = view.shownRows.filter((r) => r.kind === "message")[650].key;
  focused.add(view.handles.get(647, 0));
  let reply = null;
  for (let step = 0; step < 60 && reply === null; step++) {
    const stops = drawStops();
    const on = stops.find((n) => focused.has(n.focus));
    assert.ok(on, "a stop holds focus");
    if (on.idv === `chat-reply-${key650}`) reply = on;
    else tabFrom(stops);
  }
  assert.ok(reply, "Tab reaches the Reply of the row at 650");
  assert.ok(reply.kids.includes("↩ Reply") && reply.keydown, "that Reply is shown and handles keys");
  reply.keydown({ key: "enter" }, { notify() {}, stop_propagation() {} });
  assert.equal(view.quote?.excerpt, "m650", "Enter on the focused Reply quotes message 650");
  assert.ok(view.handles.size >= 700);
});

// Herdr refuses cx.focus_handle() while a view renders. The stub View enforces it at
// runtime (test/stub-gpui.js), so these render the whole chat, not a source scan.
function manyRows(n) {
  return Array.from({ length: n }, (_, i) => ({ role: i % 2 ? "user" : "assistant", text: `message ${i}`, tools: [], at_ms: i + 1 }));
}

test("rendering a chat with more rows than WINDOW, keyboard focus past the first window, creates no focus handle", () => {
  const { view } = panel([page()]);
  view.thread = true;
  view.fixed = null;
  view.drawn = { rows: 0, cards: 0 };
  view.pinned = null;
  let made = 0;
  const focused = new Set();
  view.cx.focus_handle = () => {
    made += 1;
    const h = { is_focused: () => focused.has(h) };
    return h;
  };
  view.chat = fold(empty(), page({ messages: manyRows(WINDOW + 40) }));
  view.handles = new FocusPool(() => view.cx.focus_handle(), 2);
  view.syncHandles();
  const before = made;
  view.win = WINDOW + 30;
  view.syncHandles();
  focused.add(view.handles.get(WINDOW + 5, 0));
  focused.add(view.handles.get(WINDOW + 20, 1));
  const after = made;
  view.render();
  view.render();
  assert.equal(made, after, "render made no handle");
  assert.ok(after >= before && view.handles.size >= WINDOW + 30);
});

test("the guard fails a render that calls ensureHandles", () => {
  const { view } = panel([page()]);
  view.thread = true;
  view.fixed = null;
  view.drawn = { rows: 0, cards: 0 };
  view.pinned = null;
  view.chat = fold(empty(), page({ messages: manyRows(3) }));
  view.cx.focus_handle = () => ({ is_focused: () => false });
  const render = view.render;
  // A render that tops the pool up, as the regression did.
  view.render = function bad(...a) {
    return render.apply(this, a);
  };
  const View = Object.getPrototypeOf(Chat.prototype).constructor;
  class Bad extends View {
    render() {
      this.handles = new FocusPool(() => this.cx.focus_handle(), 2);
      this.ensureHandles(2);
      return null;
    }
  }
  Bad.prototype.ensureHandles = Chat.prototype.ensureHandles;
  const bad = new Bad();
  bad.cx = view.cx;
  bad.handles = new FocusPool(() => bad.cx.focus_handle(), 2);
  assert.throws(() => bad.render(), /focus_handle\(\) cannot run during render/);
});

test("SHP-20: the coordinator's chat switches to its terminal whatever the tab is named or the park label says", () => {
  // Live: the space is bare-named `shprd`, the coordinator's terminal sits in a tab titled `Claude Code`,
  // and the chat pane id changed with a layout reload, so no park label matches it.
  const spaces = [{ id: "sp1", name: "shprd", folder: "/r/shprd", tabs: [{ id: "tab-9", name: "Claude Code" }] }];
  const terminals = [
    { address: "t3f4", state: "live", labels: { "shprd.role": "coordinator", "herdr.space": "sp1", "shprd.chat": "pOLD" } },
    { address: "tx", state: "live", labels: { "shprd.role": "coordinator", "herdr.space": "sp2" } },
  ];
  const chat = { pane: "pNEW", mod: CHAT_MOD, tab: "tab-9", props: {} };
  const view = paneChat({ pane: chat, terminals, spaces });
  assert.equal(view.canSwitch, true);
  assert.equal(view.agent, "t3f4");
  assert.equal(view.chatOnly, false);
  assert.equal(paneChat({ pane: chat, terminals: [{ ...terminals[0], state: "gone" }], spaces }).canSwitch, false, "not running: no switch");
  // A task's chat is unchanged.
  const task = [{ id: "sp1", name: "shprd", tabs: [{ id: "tbT", name: "T1" }] }];
  const worker = [{ address: "tw", state: "live", labels: { "shprd.task": "T1", "shprd.role": "worker" } }, terminals[0]];
  const t = paneChat({ pane: { pane: "p5", mod: CHAT_MOD, tab: "tbT" }, terminals: worker, spaces: task });
  assert.equal(t.agent, "tw");
  assert.equal(t.taskTab, true);
});

test("plain text keeps snake_case, file names and globs, and drops real emphasis", async () => {
  const { plainText } = await import("../mods/lib/chat.js");
  assert.equal(plainText("edit my_file_name.rs and snake_case_word"), "edit my_file_name.rs and snake_case_word");
  assert.equal(plainText("match *.rs and *.ts files"), "match *.rs and *.ts files");
  assert.equal(plainText("a *bold* and _it_ and **strong** and __also__ word"), "a bold and it and strong and also word");
  assert.equal(plainText("`my_file.rs` is *new*"), "my_file.rs is new");
});

test("a quote is plain text, clipped to two whole lines ending in an ellipsis", async () => {
  const { plainText, excerptOf, clipLines, splitQuote } = await import("../mods/lib/chat.js");
  assert.equal(plainText("**Changed now:**\n- **Review rounds**"), "Changed now: Review rounds");
  assert.equal(plainText("before\n---\nafter"), "before after");
  assert.equal(plainText("a\n***\n___\n- - -\nb"), "a b");
  assert.equal(
    excerptOf("**Changed now:**\n\n- **Review rounds**\n- `code` [a link](http://x)\n\n# Head\n\n| a | b |\n|---|---|\n| 1 | 2 |"),
    "Changed now: Review rounds code a link Head a b 1 2",
  );
  assert.equal(splitQuote("> the coordinator: **Changed now:** - **Review rounds**\n\nok").quote.excerpt, "Changed now: Review rounds");
  assert.deepEqual(clipLines("short words", 20), ["short words"]);
  const clipped = clipLines("one two three four five six seven eight nine ten", 14);
  assert.equal(clipped.length, 2);
  assert.ok(clipped[1].endsWith("…") && clipped.every((l) => l.length <= 14), JSON.stringify(clipped));
  assert.equal(clipped[0], "one two three");
  assert.deepEqual(clipLines("a b c d", 10, 2), ["a b c d"]);
});

test("SHP-49: a wheel starts a short burst of quick scroll looks, then they stop", () => {
  const { view } = panel([page()]);
  const queue = [];
  view.cx.timer = { after: (ms, fn) => queue.push({ ms, fn }), every: () => {} };
  let looks = 0;
  view.watchScroll = () => looks++;
  view.wheel({ delta: { x: 0, y: -10 } });
  view.wheel({ delta: { x: 0, y: -10 } });
  assert.equal(queue.length, 1, "a second event extends the burst, it starts no second chain");
  assert.equal(queue[0].ms, 60);
  queue.shift().fn();
  assert.equal(looks, 1);
  assert.equal(queue.length, 1, "the burst goes on while it is live");
  view.burstUntil = 0;
  queue.shift().fn();
  assert.equal(queue.length, 0, "and ends when it runs out");
  assert.equal(view.bursting, false);
});
