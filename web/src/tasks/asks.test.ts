// The ask cards' reading of the service.

import { describe, expect, it } from "vitest";

import { answerBody, cards, footer, forCoordinator,
  forTask, freeText, verbOf } from "./asks";
import { ask, snapshot, task } from "./fixtures";

describe("cards", () => {
  it("draws an ask once: an escalation that names an open ask is dropped", () => {
    const state = snapshot([], {
      needs: [
        { task: "T1", body: "Answer the card `q1`, then run `shprd drop T1 --reason x`", default_action: "wait", seq: 1, kind: "decision", actions: [], key: "", for_you: true },
        { task: "T1", body: "Review spent: run `shprd retry T1`", default_action: "", seq: 2, kind: "decision", actions: [], key: "", for_you: true },
      ],
    });
    const list = cards(state, { asks: [ask("T1", "q1", { options: ["yes", "no"], kind: "permission" })] });
    expect(list.map((c) => c.id)).toEqual(["ask:T1:q1", "need:2"]);
    expect(list[1]?.verb).toBe("shprd retry T1");
    expect(forTask(list, "T1")).toHaveLength(2);
    expect(forTask(list, "T2")).toHaveLength(0);
  });

  it("builds the answer body only for an ask with words", () => {
    const [card] = cards(snapshot([]), { asks: [ask("T1", "q1")] });
    expect(answerBody(card!, "  main ")).toEqual({ task: "T1", ask: "q1", answer: "main" });
    expect(answerBody(card!, "  ")).toBeNull();
    const [esc] = cards(snapshot([], { needs: [{ task: "T1", body: "x", default_action: "", seq: 1, kind: "decision", actions: [], key: "", for_you: true }] }), null);
    expect(answerBody(esc!, "y")).toBeNull();
    expect(footer(esc!)).toBe("");
  });

  it("types an answer where the card takes words", () => {
    expect(freeText("question", ["a"])).toBe(true);
    expect(freeText("permission", ["yes", "no"])).toBe(false);
    expect(freeText("plan", [])).toBe(true);
    expect(verbOf("nothing here")).toBeNull();
  });
});

describe("need cards", () => {
  const need = (seq: number, key: string, extra = {}) => ({
    task: "T1",
    body: `body ${seq}`,
    default_action: "",
    seq,
    kind: "decision" as const,
    actions: [],
    key,
    for_you: true,
    ...extra,
  });

  it("merges needs that share a key into one card with each button once", () => {
    const list = cards(
      snapshot([], { needs: [need(1, "k", { actions: ["review", "drop"] }), need(2, "k", { actions: ["review", "dismiss"] })] }),
      { asks: [] },
    );
    expect(list).toHaveLength(1);
    expect(list[0]!.buttons.map((b) => b.label)).toEqual(["Review", "Drop task\u2026", "Dismiss"]);
    expect(list[0]!.text).toBe("body 1\n\nbody 2");
  });

  it("hides Retry review on a passed task, whose review already wrote its verdict", () => {
    const moved = need(1, "k", { actions: ["retry_review", "drop"] });
    const passed = task("T1", "needs_you", { status: "passed" });
    const [spent] = cards(snapshot([passed], { needs: [moved] }), { asks: [] });
    expect(spent!.buttons.map((b) => b.id)).toEqual(["drop"]);
    const reported = task("T1", "needs_you", { status: "reported" });
    const [fresh] = cards(snapshot([reported], { needs: [moved] }), { asks: [] });
    expect(fresh!.buttons.map((b) => b.id)).toEqual(["retry_review", "drop"]);
    const [reopen] = cards(snapshot([passed], { needs: [need(2, "k2", { actions: ["reopen", "drop"] })] }), { asks: [] });
    expect(reopen!.buttons.map((b) => b.label)).toEqual(["Reopen", "Drop task\u2026"]);
  });

  it("adds no Dismiss to a card the service classified, only to one with no actions (ND4)", () => {
    const [ready] = cards(snapshot([], { needs: [need(1, "k1", { actions: ["review"] })] }), { asks: [] });
    expect(ready!.buttons.map((b) => b.id)).toEqual(["review"]);
    const [old] = cards(snapshot([], { needs: [need(2, "k2", { actions: [] })] }), { asks: [] });
    expect(old!.buttons.map((b) => b.id)).toEqual(["dismiss"]);
  });

  it("makes a button of each action, with the payload it posts", () => {
    const [card] = cards(snapshot([], { needs: [need(5, "k", { actions: ["retry", "dismiss", "ask_assistant"] })] }), { asks: [] });
    expect(card!.buttons.map((b) => b.payload)).toEqual([
      { kind: "task.retry", task: "T1" },
      { kind: "need.dismiss", seq: 5 },
      null,
    ]);
    expect(card!.verb).toBeNull();
    // ask_assistant has no service action: the page moves the cursor to the composer.
    expect(card!.buttons.map((b) => b.local)).toEqual([null, null, "reply"]);
  });

  it("names the page's own moves: review opens Accept, reply and ask_assistant focus the composer", () => {
    const [card] = cards(snapshot([], { needs: [need(6, "k", { actions: ["review", "reply", "ask_assistant"] })] }), { asks: [] });
    expect(card!.buttons.map((b) => [b.id, b.payload, b.local])).toEqual([
      ["review", null, "review"],
      ["reply", null, "reply"],
      ["ask_assistant", null, "reply"],
    ]);
  });

  it("offers Readmit for each dry agent of the card's task", () => {
    const state = snapshot([], { needs: [need(7, "k", { actions: ["retry"] })] });
    state.tasks = [{ id: "T1", attempts: [{ agent: "a1" }, { agent: "a1" }, { agent: "a2" }] } as never];
    state.agents = [{ id: "a1", dry: true }, { id: "a2", dry: false }] as never;
    const [card] = cards(state, { asks: [] });
    const readmit = card!.buttons.filter((b) => b.label.startsWith("Readmit"));
    expect(readmit.map((b) => b.payload)).toEqual([
      { kind: "agent.readmit", agent: "a1", reason: "readmitted from its card" },
    ]);
  });

  it("titles a notice, draws no card for a need the coordinator settles, and carries the seq", () => {
    const list = cards(
      snapshot([], { needs: [need(3, "a", { kind: "notice" }), need(4, "b", { for_you: false })] }),
      { asks: [] },
    );
    expect(list.map((c) => c.title)).toEqual(["Notice"]);
    expect(list.map((c) => c.seq)).toEqual([3]);
  });

  it("puts a run-wide need (no task) in the coordinator's chat", () => {
    const list = cards(snapshot([], { needs: [need(6, "w", { task: undefined })] }), { asks: [] });
    expect(forCoordinator(list).map((c) => c.id)).toEqual(["need:6"]);
    expect(forTask(list, "T1")).toHaveLength(0);
  });
});
