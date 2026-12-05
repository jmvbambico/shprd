import { describe, expect, it } from "vitest";

import type { ChatDto } from "../gen";
import { ask, snapshot } from "../tasks/fixtures";
import { cards } from "../tasks/asks";
import { COORDINATOR, FOLD, KEEP, attachmentName, empty, fold, folding, normalize, outgoing, timeline, toolLine, when } from "./chatModel";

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
    const question = { id: "q", header: "Pick", question: "Which?", options: [], multi_select: false, more: 0, answerable: false };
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
