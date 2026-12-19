import { describe, expect, it } from "vitest";

import type { ChatDto } from "../gen";
import { ask, snapshot } from "../tasks/fixtures";
import { cards } from "../tasks/asks";
import { scrollDown } from "./chatModel";
import { COORDINATOR, FOLD, plainText, KEEP, attachmentName, empty, fold, folding, normalize, outgoing, timeline, toolLine, when } from "./chatModel";

function page(over: Partial<ChatDto> = {}): ChatDto {
  return {
    space: "coordinator",
    program: "claude",
    session: "s1",
    messages: [],
    cursor: "c1",
    more: false,
    older: null,
    note: null,
    question: null,
    failure: null,
    ...over,
  };
}

const say = (text: string, role = "assistant") => ({ role, text, tools: [], at_ms: 1 });

describe("fold", () => {
  it("appends what came after the cursor", () => {
    const one = fold(null, page({ messages: [say("a")], cursor: "c1" }));
    const two = fold(one, page({ messages: [say("b")], cursor: "c2" }));
    expect(two.messages.map((m) => m.text)).toEqual(["a", "b"]);
    expect(two.cursor).toBe("c2");
  });

  it("keeps what the service told the agent as news, not as the person's words", () => {
    const held = fold(null, page({ messages: [say("T7 needs you: pick one", "news")] }));
    expect(held.messages[0]?.role).toBe("news");
  });

  it("starts over when the agent began a new session", () => {
    const one = fold(null, page({ messages: [say("old")] }));
    const two = fold(one, page({ session: "s2", messages: [say("new")] }));
    expect(two.messages.map((m) => m.text)).toEqual(["new"]);
  });

  it("keeps the newest KEEP messages", () => {
    const many = Array.from({ length: KEEP + 5 }, (_, i) => say(`m${i}`));
    const held = fold(null, page({ messages: many }));
    expect(held.messages).toHaveLength(KEEP);
    expect(held.messages[0]?.text).toBe("m5");
  });

  it("keeps the note of the last page, and the program once known", () => {
    const one = fold(null, page({ program: "claude", messages: [say("a")] }));
    const two = fold(one, page({ program: null, note: "nothing new" }));
    expect(two.program).toBe("claude");
    expect(two.note).toBe("nothing new");
  });
});

describe("outgoing", () => {
  it("trims, and sends nothing for nothing", () => {
    expect(outgoing("T1", "  hi  ")).toEqual({ space: "T1", text: "hi" });
    expect(outgoing("T1", "  \n ")).toBeNull();
    expect(outgoing("", "hi")).toEqual({ space: COORDINATOR, text: "hi" });
  });
});

describe("folding", () => {
  it("never folds a short reply", () => {
    expect(folding("short")).toEqual({ text: "short", foldable: false, folded: false });
  });

  it("folds a tall reply to its first lines and opens on request", () => {
    const tall = Array.from({ length: 40 }, (_, i) => `line ${i}`).join("\n");
    const folded = folding(tall);
    expect(folded.folded).toBe(true);
    expect(folded.text.split("\n")).toHaveLength(FOLD);
    expect(folding(tall, true)).toEqual({ text: tall, foldable: true, folded: false });
  });
});

describe("words", () => {
  it("states a tool call and a time", () => {
    expect(toolLine({ name: "Bash", summary: " ls " })).toBe("Bash · ls");
    expect(toolLine({ name: "Read", summary: "" })).toBe("Read");
    expect(when(null)).toBe("");
    expect(when(0)).toBe("");
    expect(when(new Date(2026, 10, 18, 9, 5).getTime())).toBe("09:05");
    expect(empty("T1").space).toBe("T1");
  });
});

describe("timeline", () => {
  it("puts a card before the first message written after it, and the rest at the end", () => {
    const chat = fold(
      null,
      page({ space: "T1", messages: ["a", "b", "c"].map((text, i) => ({ ...say(text), at_ms: 1000 * (i + 1) })) }),
    );
    const list = cards(snapshot([]), { asks: [ask("T1", "q1", { created_at_ms: 1500 }), ask("T1", "q2", { created_at_ms: 9000 })] });
    const rows = timeline(chat, list);
    expect(rows.map((r) => (r.kind === "message" ? r.message.text : r.kind === "card" ? `card:${r.card.ask}` : r.kind))).toEqual([
      "top",
      "a",
      "card:q1",
      "b",
      "c",
      "card:q2",
    ]);
  });
});

describe("SHP-114 chat rows", () => {
  it("does not say 'Start of conversation' while earlier history is unloaded", () => {
    const held = fold(null, page({ messages: [say("a")], older: "o1" }));
    expect(timeline(held).some((r) => r.kind === "top")).toBe(false);
    expect(timeline(fold(null, page({ messages: [say("a")] }))).some((r) => r.kind === "top")).toBe(true);
  });

  it("gives two tool-only messages different keys", () => {
    const tool = (summary: string) => ({ role: "assistant", text: "", tools: [{ name: "Bash", summary }], at_ms: 1 });
    const held = fold(null, page({ messages: [tool("ls"), tool("pwd"), tool("pwd")] }));
    const keys = timeline(held).map((r) => r.key);
    expect(new Set(keys).size).toBe(keys.length);
  });

  it("keeps the question the agent's terminal waits on", () => {
    const question = { id: "q", questions: [{ header: "Pick", question: "Which?", options: [], multi_select: false }] };
    expect(fold(null, page({ question })).question).toEqual(question);
  });
});

import { prepend as prependEarlier } from "./chatModel";
describe("prepend", () => {
  it("puts an earlier page first and moves the older cursor", () => {
    const held = { ...empty("coordinator"), session: "s", cursor: "c9", older: "o1", messages: [normalize({ role: "user", text: "later", tools: [], at_ms: 2 } as never)] };
    const answer = { space: "coordinator", session: "s", messages: [{ role: "user", text: "earlier", tools: [], at_ms: 1 }], cursor: "c9", more: false, older: null, note: null, question: null, program: null } as never;
    const next = prependEarlier(held, answer);
    expect(next.messages.map((m) => m.text)).toEqual(["earlier", "later"]);
    expect(next.older).toBeNull();
    expect(next.cursor).toBe("c9");
  });
});

describe("attached files", () => {
  it("keeps a message's file paths and names a chip without the service's number", () => {
    const message = normalize({ role: "user", text: "see", tools: [], at_ms: null, attachments: ["/r/.shprd/attachments/17-1/2-shot one.png", ""] });
    expect(message.attachments).toEqual(["/r/.shprd/attachments/17-1/2-shot one.png"]);
    expect(attachmentName(message.attachments?.[0] ?? "")).toBe("shot one.png");
    expect(normalize({ role: "user", text: "x", tools: [], at_ms: null } as never).attachments).toEqual([]);
  });

  it("makes a files-only message a row of its own", () => {
    const rows = timeline({ ...empty("coordinator"), messages: [normalize({ role: "user", text: "", tools: [], at_ms: null, attachments: ["/a/1-b.png"] })] }, []);
    expect(rows.filter((row) => row.kind === "message")).toHaveLength(1);
  });
});

import { WINDOW, WINDOW_MAX, WINDOW_STEP, afterAppend, afterPrepend, growDown, growUp, newestWindow, settle, windowRange } from "./chatModel";
describe("the drawn window", () => {
  it("starts on the newest rows", () => {
    expect(windowRange(newestWindow(), 5000)).toEqual({ start: 4940, end: 5000 });
    expect(windowRange(newestWindow(), 10)).toEqual({ start: 0, end: 10 });
  });

  it("grows upward by a step and keeps the bottom until the cap", () => {
    let win = newestWindow();
    win = growUp(win, 5000);
    expect(windowRange(win, 5000)).toEqual({ start: 4900, end: 5000 });
    win = growUp(growUp(growUp(win, 5000), 5000), 5000);
    expect(win.size).toBe(WINDOW_MAX);
    expect(windowRange(win, 5000)).toEqual({ start: 4780, end: 4960 });
  });

  it("stops growing at the first row", () => {
    const win = growUp({ size: 60, below: 0 }, 40);
    expect(win).toEqual({ size: 60, below: 0 });
  });

  it("shrinks back to the newest rows when scrolled down", () => {
    let win = { size: WINDOW_MAX, below: 80 };
    win = growDown(win);
    expect(win).toEqual({ size: WINDOW_MAX, below: 40 });
    win = growDown(win);
    expect(win).toEqual(newestWindow());
    expect(growDown({ size: 120, below: 0 })).toEqual(newestWindow());
    expect(WINDOW).toBe(60);
    expect(WINDOW_STEP).toBe(40);
  });

  it("goes straight to the newest rows when the reader is at the foot of a slice with newer rows left out", () => {
    expect(scrollDown({ size: WINDOW_MAX, below: 100 }, 10)).toEqual(newestWindow());
    expect(scrollDown({ size: WINDOW_MAX, below: 100 }, 200)).toEqual({ size: WINDOW_MAX, below: 60 });
    expect(scrollDown({ size: WINDOW, below: 0 }, 0)).toEqual({ size: WINDOW, below: 0 });
  });

  it("takes a page fetched above the window into it, so it is drawn", () => {
    // At the start of 200 held rows; a page of 50 lands in front: 250 rows, the window still begins at 0.
    let win = { size: 60, below: 0 };
    win = afterPrepend(win, 50);
    expect(windowRange(win, 250)).toEqual({ start: 140, end: 250 });
    expect(win.size).toBe(110);
    // Two pages in a row from the top: the second is taken too, capped at WINDOW_MAX.
    win = afterPrepend(win, 50);
    expect(win.size).toBe(WINDOW_MAX - 20);
    win = afterPrepend(win, 50);
    expect(win).toEqual({ size: WINDOW_MAX, below: 30 });
  });

  it("keeps the drawn slice still when rows arrive while reading history", () => {
    const win = { size: 60, below: 100 };
    const before = windowRange(win, 500);
    const next = afterAppend(win, 2);
    expect(windowRange(next, 502)).toEqual(before);
    expect(afterAppend(newestWindow(), 2)).toEqual(newestWindow());
  });

  it("drops earlier pages held in front and points older back at them", () => {
    const base = { ...empty("coordinator"), session: "s", cursor: "c9", older: "o1", messages: [normalize(say("now") as never)] };
    const answer = (text: string, older: string | null) => ({ space: "coordinator", session: "s", messages: [say(text)], cursor: "c9", more: false, older, note: null, question: null, program: null }) as never;
    const loaded = prependEarlier(prependEarlier(base, answer("p1", "o2")), answer("p2", null));
    expect(loaded.messages.map((m) => m.text)).toEqual(["p2", "p1", "now"]);
    const trimmed = settle(loaded);
    expect(trimmed.messages.map((m) => m.text)).toEqual(["now"]);
    expect(trimmed.older).toBe("o1");
    expect(trimmed.extended).toBe(false);
    expect(settle(trimmed)).toBe(trimmed);
  });
});

import { fillStep } from "./chatModel";
describe("a window that does not fill the scroller", () => {
  const short = { scrollHeight: 300, clientHeight: 800 };
  it("does nothing once the content overflows or the view has no size", () => {
    expect(fillStep(newestWindow(), 5000, "o1", { scrollHeight: 900, clientHeight: 800 })).toBeNull();
    expect(fillStep(newestWindow(), 5000, "o1", { scrollHeight: 0, clientHeight: 0 })).toBeNull();
  });
  it("grows the window while rows are held above it", () => {
    expect(fillStep(newestWindow(), 5000, "o1", short)).toBe("grow");
  });
  it("fetches the older page when the window already starts at the oldest held row", () => {
    expect(fillStep(newestWindow(), 30, "o1", short)).toBe("fetch");
  });
  it("stops at the start of the record", () => {
    expect(fillStep(newestWindow(), 30, null, short)).toBeNull();
    expect(fillStep(newestWindow(), 30, "", short)).toBeNull();
  });
});

describe("a message sent mid-turn", () => {
  it("shows by its send time, none lost or doubled, and stays put as the turn streams in", () => {
    const at = (text: string, at_ms: number | null, role = "assistant") => ({ role, text, tools: [], at_ms, attachments: [] });
    let chat = fold(null, page({ messages: [at("step", 100), at("later reply", 300), at("news", null, "news")], cursor: "c1" }));
    chat = fold(chat, page({ messages: [at("also this", 200, "user")], cursor: "c2" }));
    const order = () => timeline(chat).flatMap((r) => (r.kind === "message" ? [r.message.text] : []));
    expect(order()).toEqual(["step", "also this", "later reply", "news"]);
    chat = fold(chat, page({ messages: [at("newest", 400)], cursor: "c3" }));
    expect(order()).toEqual(["step", "also this", "later reply", "news", "newest"]);
  });
});

describe("plainText", () => {
  it("keeps snake_case, file names and globs", () => {
    expect(plainText("edit my_file_name.rs and snake_case_word")).toBe("edit my_file_name.rs and snake_case_word");
    expect(plainText("match *.rs and *.ts files")).toBe("match *.rs and *.ts files");
  });
  it("still drops real emphasis", () => {
    expect(plainText("a *bold* and _it_ and **strong** and __also__ word")).toBe("a bold and it and strong and also word");
    expect(plainText("`my_file.rs` is *new*")).toBe("my_file.rs is new");
  });
});
