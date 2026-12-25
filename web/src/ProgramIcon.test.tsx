// The program's icon on a tab and an agent row: claude's, and a dot for a program with none.

// @vitest-environment jsdom

import { cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { ProgramIcon, programId } from "./ProgramIcon";
import { AgentRows } from "./spaces/AgentList";
import type { AgentRow } from "./spaces/directory";

afterEach(cleanup);

const row = (program: string): AgentRow => ({
  key: `r:${program}`,
  repo: "r",
  space: "shprd",
  task: "SHP-1",
  title: "A task",
  role: `Worker · ${program}`,
  program,
  state: "working",
  sinceMs: undefined,
});

describe("ProgramIcon", () => {
  it("names the harness of a program/model", () => {
    expect(programId("claude/opus")).toBe("claude");
    expect(programId(null)).toBe("");
  });

  it("draws claude's icon 14 px wide in a tab", () => {
    const { container } = render(<button role="tab" className="wtab"><ProgramIcon program="claude" />SHP-1</button>);
    const icon = container.querySelector(".program-icon") as HTMLElement;
    expect(icon.dataset.program).toBe("claude");
    expect(icon.style.width).toBe("14px");
    expect(icon.querySelector("svg")).not.toBeNull();
  });

  it("draws Antigravity's own mark, not a dot", () => {
    const { container } = render(<ProgramIcon program="antigravity/gemini-4-hydrogen-high" />);
    const icon = container.querySelector(".program-icon") as HTMLElement;
    expect(icon.dataset.program).toBe("antigravity");
    expect(icon.querySelector("svg")).not.toBeNull();
  });

  it("draws the desktop's logos: claude's mascot, pi's mark, codex, opencode and kilo", () => {
    const { container } = render(
      <>
        {["claude", "pi", "codex", "opencode", "kilo"].map((p) => (
          <ProgramIcon key={p} program={p} />
        ))}
      </>,
    );
    const svgs = [...container.querySelectorAll(".program-icon svg")];
    expect(svgs).toHaveLength(5);
    expect(svgs[0]?.innerHTML).toContain("#D97757"); // the Claude mascot's orange, not a grey asterisk
    expect(svgs[1]?.querySelector("path[fill='currentColor']")).not.toBeNull(); // pi's own mark, tinted
  });

  it("draws a neutral dot for an unknown program, never an image", () => {
    const { container } = render(<ProgramIcon program="mystery" />);
    expect(container.querySelector(".program-dot")).not.toBeNull();
    expect(container.querySelector("svg, img")).toBeNull();
  });

  it("puts the icon on each agent row", () => {
    const { container } = render(<AgentRows agents={[row("claude"), row("mystery")]} grouped={false} onAgent={() => undefined} />);
    const icons = [...container.querySelectorAll(".agent-row .program-icon")];
    expect(icons.map((icon) => (icon as HTMLElement).dataset.program)).toEqual(["claude", "mystery"]);
    expect(icons[0]?.querySelector("svg")).not.toBeNull();
    expect(icons[1]?.querySelector("svg")).toBeNull();
  });
});
