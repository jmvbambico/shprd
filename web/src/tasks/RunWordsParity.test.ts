// The run strip's words must be the same on the desktop board and in the web app:
// every state word, button label, busy word and confirm text.

import { describe, expect, it } from "vitest";

import main from "../../../host/herdr-desktop/mods/shprd-tasks/main.js?raw";
import web from "./RunStrip.tsx?raw";
import { NO_TASKS, runStripModel } from "./RunStrip";
import { board, snapshot } from "./fixtures";

const loaders = import.meta.glob("../../../host/herdr-desktop/mods/lib/board.js");

async function desktopLib() {
  const load = Object.values(loaders)[0];
  return (await load!()) as {
    RUN_WORDS: Record<string, string | ((...args: never[]) => string)>;
    runStrip: (state: unknown) => Record<string, unknown> | null;
  };
}

describe("run strip words: desktop = web", () => {
  it("every button label and busy word is written in both", () => {
    const labels = [
      "Pause", "Pausing…", "Resume", "Resuming…", "Close run", "Closing…", "End run", "Ending…",
      "Start run", "Starting…", "Start fresh", "Review PR", "Cancel",
    ];
    for (const label of labels) {
      expect(main, `desktop: ${label}`).toMatch(new RegExp(`"[^"]*${label}"`));
      expect(web, `web: ${label}`).toMatch(new RegExp(`["{>]\\s*${label}\\s*["<}]|"${label}"|^\\s*${label}$`, "m"));
    }
  });

  it("the busy words are Closing… and Ending… in both", () => {
    expect(main).toContain('this.endBusy ? "Closing…" : "Close run"');
    expect(main).toContain('this.endBusy ? "Ending…" : "End run"');
    expect(web).toContain('busy === "Close run" ? "Closing…" : "Close run"');
    expect(web).toContain('busy === "End run" ? "Ending…" : "End run"');
  });

  it("the state words, tones, actions and notes agree for every state", async () => {
    const { runStrip } = await desktopLib();
    const leaves = [{ task: "SHP-4", status: "working" }];
    const states = [
      snapshot([], { integration_pr: { base: "main", branch: "integration/r1", landed: 2, url: "https://example.test/pull/1", summary: { tasks: ["T1", "T2"], reviewed: 2, overrides: 0, checks_passed: true } }, run_end: { can_close: true, leaves } }),
      snapshot([], { integration_pr: { base: "main", branch: "integration/r1", landed: 2, summary: { tasks: ["T1", "T2"], reviewed: 2, overrides: 0, checks_passed: true } } }),
      snapshot([], { run_end: { can_close: false, leaves } }),
      snapshot([], { paused: true, run_end: { can_close: false, leaves } }),
      snapshot([], { run_end: { can_close: true, leaves: [] } }),
      snapshot([], { finished: true }),
    ];
    for (const state of states) {
      expect(runStrip(state)).toEqual(runStripModel(board(state).state));
    }
  });

  it("the confirm texts are the same strings", async () => {
    const { RUN_WORDS } = await desktopLib();
    expect(RUN_WORDS.noTasks).toBe(NO_TASKS);
    expect(RUN_WORDS.noTasks).toBe("No tasks yet. Tell the coordinator what you want built.");
    expect(web).toContain(String(RUN_WORDS.startLead));
    expect(web).toContain(String(RUN_WORDS.endTail));
    expect(web).toContain("Close run {model.id}? Every task landed or was dropped. Nothing is thrown away.");
    expect(web).toContain("End run {model.id}? {leaves.length}");
    const f = RUN_WORDS as Record<string, (...a: unknown[]) => string>;
    expect(f.close!("r1", "note")).toBe("Close run r1? Every task landed or was dropped. Nothing is thrown away. note.");
    expect(f.endLead!("r1", 1)).toBe("End run r1? 1 task isn't finished:");
    expect(f.endLead!("r1", 2)).toBe("End run r1? 2 tasks aren't finished:");
    expect(f.endLine!({ task: "SHP-4", status: "working" })).toBe("SHP-4, working");
  });
});
