// The xterm.js widget's hardening, against a recording stand-in for xterm.

// @vitest-environment jsdom

import { beforeEach, describe, expect, it, vi } from "vitest";

interface Recorded {
  options: { linkHandler?: { activate: (event: unknown, uri: string) => void } } & Record<string, unknown>;
  osc: Array<[number, () => boolean]>;
  writes: string[];
  resized: Array<[number, number]>;
  viewportY: number;
  baseY: number;
  scrolled: number[];
  onScroll: (() => void) | null;
  pending: Array<() => void>;
  data: ((data: string) => void) | null;
}

const made: Recorded[] = [];

vi.mock("@xterm/xterm", () => ({
  Terminal: class {
    readonly rec: Recorded;
    readonly parser = {
      registerOscHandler: (id: number, handler: () => boolean) => {
        this.rec.osc.push([id, handler]);
      },
    };
    constructor(options: Recorded["options"]) {
      this.rec = { options, osc: [], writes: [], resized: [], data: null, viewportY: 0, baseY: 0, scrolled: [], onScroll: null, pending: [] };
      made.push(this.rec);
    }
    open() {}
    onData(handler: (data: string) => void) {
      this.rec.data = handler;
    }
    resize(cols: number, rows: number) {
      this.rec.resized.push([cols, rows]);
    }
    get buffer() {
      return { active: this.rec };
    }
    onScroll(handler: () => void) {
      this.rec.onScroll = handler;
    }
    scrollToBottom() {
      this.rec.scrolled.push(this.rec.baseY);
      this.rec.viewportY = this.rec.baseY;
    }
    scrollToLine(line: number) {
      this.rec.scrolled.push(line);
      this.rec.viewportY = line;
    }
    write(text: string, done?: () => void) {
      this.rec.writes.push(text);
      if (done) {
        this.rec.pending.push(done);
      }
    }
    focus() {}
    dispose() {}
  },
}));

import { MAX_COLS, MAX_ROWS, openLink, sizeOf, xtermScreen } from "./screen";

beforeEach(() => {
  made.length = 0;
});

describe("sizeOf", () => {
  it("never draws smaller than 80x24, and grows to fit the screen", () => {
    expect(sizeOf("hi")).toEqual({ cols: 80, rows: 24 });
    expect(sizeOf(`${"x".repeat(120)}\n`, 42)).toEqual({ cols: 120, rows: 42 });
  });

  it("caps the grid, so a huge line or a huge screen cannot allocate without bound", () => {
    expect(sizeOf("x".repeat(1024 * 1024))).toEqual({ cols: MAX_COLS, rows: 24 });
    expect(sizeOf("", 100_000)).toEqual({ cols: 80, rows: MAX_ROWS });
  });
});

describe("openLink", () => {
  it("opens web pages in a new tab with no opener, and nothing else", () => {
    const open = vi.fn();
    expect(openLink("https://example.com/a", open)).toBe(true);
    expect(open).toHaveBeenCalledWith("https://example.com/a", "_blank", "noopener,noreferrer");
    for (const uri of ["javascript:alert(1)", "file:///etc/passwd", "ssh://h", "data:text/html,x"]) {
      expect(openLink(uri, open)).toBe(false);
    }
    expect(open).toHaveBeenCalledTimes(1);
  });
});

describe("xtermScreen", () => {
  it("swallows OSC 52 so a pane cannot write the clipboard", () => {
    xtermScreen(document.createElement("div"), () => undefined);
    const [[id, handler]] = made[0]!.osc as [[number, () => boolean]];
    expect(id).toBe(52);
    expect(handler()).toBe(true);
  });

  it("routes link clicks through the http(s) check", () => {
    const open = vi.spyOn(window, "open").mockImplementation(() => null);
    xtermScreen(document.createElement("div"), () => undefined);
    const handler = made[0]!.options.linkHandler!;
    handler.activate({}, "javascript:alert(1)");
    expect(open).not.toHaveBeenCalled();
    handler.activate({}, "https://example.com");
    expect(open).toHaveBeenCalledWith("https://example.com", "_blank", "noopener,noreferrer");
    open.mockRestore();
  });

  it("keeps a scrollback and redraws without wiping it by hand", () => {
    xtermScreen(document.createElement("div"), () => undefined);
    expect(made[0]!.options.scrollback).toBe(5000);
  });

  it("draws a screen in one write and resizes only when the size changes", () => {
    const shown = xtermScreen(document.createElement("div"), () => undefined);
    shown.show("a\nb");
    shown.show("a\nc");
    expect(made[0]!.writes).toEqual(["\x1bc" + "a\r\nb", "\x1bc" + "a\r\nc"]);
    expect(made[0]!.resized).toEqual([[80, 24]]);
  });

  it("follows new output at the bottom, and keeps the place when scrolled up", () => {
    const shown = xtermScreen(document.createElement("div"), () => undefined);
    const rec = made[0]!;
    const seen: boolean[] = [];
    shown.onBottom((b) => seen.push(b));
    // At the bottom: the frame lands on the new bottom.
    rec.baseY = 100;
    rec.viewportY = 100;
    shown.show("a");
    rec.baseY = 120;
    rec.pending.pop()!();
    expect(rec.viewportY).toBe(120);
    // Scrolled up to line 40: a new frame keeps line 40.
    rec.viewportY = 40;
    shown.show("a\nb");
    rec.baseY = 130;
    rec.viewportY = 0; // the reset puts the view at the top for a moment
    rec.pending.pop()!();
    expect(rec.viewportY).toBe(40);
    expect(seen).toEqual([true, false]);
    // The page's button jumps down.
    shown.scrollToBottom();
    expect(rec.viewportY).toBe(130);
  });

  it("writes only the end of the screen for a patch, and redraws whole when it cannot", () => {
    const shown = xtermScreen(document.createElement("div"), () => undefined);
    const rec = made[0]!;
    shown.show("a\nb\nc");
    // Pure append: a new line, nothing erased.
    shown.show("a\nb\nc\nd", { back: 0, tail: "d" });
    // The last two lines are replaced.
    shown.show("a\nb\nx\ny", { back: 2, tail: "x\ny" });
    // One line replaced: no cursor move up.
    shown.show("a\nb\nx\nz", { back: 1, tail: "z" });
    expect(rec.writes).toEqual([
      "\x1bc" + "a\r\nb\r\nc",
      "\r\n" + "d",
      "\x1b[1A\r\x1b[J" + "x\r\ny",
      "\r\x1b[J" + "z",
    ]);
    // A region taller than the box, or a line wider than the grid: the whole screen again.
    shown.show("a\nb", { back: 99, tail: "b" });
    shown.show(`${"w".repeat(500)}\nq`, { back: 0, tail: "q" });
    expect(rec.writes.slice(4).every((w) => w.startsWith("\x1bc"))).toBe(true);
    expect(rec.writes).toHaveLength(6);
  });

  it("follows at the bottom after a patch and leaves a scrolled-up view alone", () => {
    const shown = xtermScreen(document.createElement("div"), () => undefined);
    const rec = made[0]!;
    rec.baseY = 100;
    rec.viewportY = 100;
    shown.show("a");
    rec.pending.pop()!();
    shown.show("a\nb", { back: 0, tail: "b" });
    rec.baseY = 101;
    rec.pending.pop()!();
    expect(rec.viewportY).toBe(101);
    rec.viewportY = 40;
    shown.show("a\nb\nc", { back: 0, tail: "c" });
    rec.baseY = 102;
    rec.pending.pop()!();
    expect(rec.viewportY).toBe(40);
  });

  it("hands the keyboard's data to the caller", () => {
    const got: string[] = [];
    xtermScreen(document.createElement("div"), (d) => got.push(d));
    made[0]!.data?.("x");
    expect(got).toEqual(["x"]);
  });
});
