// The terminal widget: xterm.js, configured to be a window onto a pane.
//
// It never decides what a pane does and never resizes one: the service pushes
// the pane's whole screen, and this draws it at the size the screen needs (so a
// line the agent wrapped stays wrapped as it was) inside a box that scrolls.
//
// Hardening, each of them a rule of M7d §4:
//
// - **OSC 52 is swallowed**: a program in the pane may not write the person's
//   clipboard, so the sequence is handled (and ignored) before xterm sees it;
// - **links are web pages only**: an OSC 8 hyperlink is opened only when its
//   address is http(s), in a new tab with no opener;
// - the keyboard's data goes to `onData` and from there through
//   `inputToMessages`, which caps a paste.

import { Terminal } from "@xterm/xterm";

import { safeTerminalLink } from "./terminalSession";

/** The least columns and rows a screen is drawn at. */
const MIN_COLS = 80;
const MIN_ROWS = 24;

/** The most columns and rows a screen is drawn at: a longer line wraps, so a 1 MiB line cannot allocate a 1 MiB grid. */
export const MAX_COLS = 400;
export const MAX_ROWS = 400;

/**
 * What changed at the end of the screen last shown: its last `back` lines are
 * replaced by `tail` (lines joined by `\n`, never empty). `back` is 0 for lines
 * that were only appended.
 */
export interface Patch {
  back: number;
  tail: string;
}

/** What the view needs from a drawn terminal; a test passes a fake. */
export interface Screen {
  /**
   * Draws the pane's screen, `text` being the whole of it. With a `patch` (what
   * changed since the last call) only that is written, when the drawing allows;
   * otherwise the whole screen is drawn again.
   */
  show(text: string, patch?: Patch): void;
  /** Scrolls to the newest line and follows output again. */
  scrollToBottom(): void;
  /** Tells `listener` whether the view sits at the bottom, whenever that changes. */
  onBottom(listener: (atBottom: boolean) => void): void;
  /** Gives the keyboard to the terminal. */
  focus(): void;
  /** Releases it. */
  dispose(): void;
}

/** Makes a [`Screen`] inside `host`; `onData` gets what the keyboard sends. */
export type ScreenFactory = (host: HTMLElement, onData: (data: string) => void) => Screen;

/** How many lines of history the terminal keeps to scroll back through. */
export const SCROLLBACK = 5000;

/** The columns `text` needs; the rows are the window the box shows, the rest is scrollback. */
export function sizeOf(text: string, rows = MIN_ROWS): { cols: number; rows: number } {
  const widest = text.split("\n").reduce((most, line) => Math.max(most, line.length), 0);
  return {
    cols: Math.min(MAX_COLS, Math.max(MIN_COLS, widest)),
    rows: Math.min(MAX_ROWS, Math.max(MIN_ROWS, rows)),
  };
}

/** Opens a hyperlink a pane's program wrote, when it is a web page. */
export function openLink(uri: string, open: (url: string, target: string, features: string) => unknown): boolean {
  if (!safeTerminalLink(uri)) {
    return false;
  }
  open(uri, "_blank", "noopener,noreferrer");
  return true;
}

/** The real thing: xterm.js. */
export const xtermScreen: ScreenFactory = (host, onData) => {
  const term = new Terminal({
    convertEol: true,
    cursorBlink: false,
    cursorStyle: "bar",
    scrollback: SCROLLBACK,
    // A concrete list: xterm measures a cell with it, and a CSS variable does not resolve there.
    fontFamily: 'ui-monospace, SFMono-Regular, "SF Mono", Menlo, Consolas, monospace',
    fontSize: 12,
    allowProposedApi: false,
    linkHandler: {
      activate: (_event, uri) => {
        openLink(uri, (url, target, features) => window.open(url, target, features));
      },
    },
    theme: { background: "#1b1f24", foreground: "#abb2bf", cursor: "#61afef" },
  });
  // OSC 52 sets the clipboard: handled here, and so never acted on.
  term.parser.registerOscHandler(52, () => true);
  term.open(host);
  term.onData(onData);
  let size = { cols: 0, rows: 0 };
  let drawing = false;
  let last = "";
  let listener: ((atBottom: boolean) => void) | null = null;
  const atBottom = () => term.buffer.active.viewportY >= term.buffer.active.baseY;
  term.onScroll(() => {
    if (!drawing) {
      listener?.(atBottom());
    }
  });
  /** The rows that fill the box the terminal sits in; the least when it cannot be measured. */
  const fit = () => {
    const box = host.parentElement;
    const screen = host.querySelector<HTMLElement>(".xterm-screen");
    if (!box || !screen || size.rows === 0 || screen.clientHeight === 0) {
      return MIN_ROWS;
    }
    return Math.floor((box.clientHeight - 12) / (screen.clientHeight / size.rows));
  };
  // A box that changes size (a rotated phone, a resized window) refits the rows.
  const watcher = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(() => size.rows > 0 && api.show(last));
  if (host.parentElement) {
    watcher?.observe(host.parentElement);
  }
  /** Whether `patch` can be written over what is drawn: same grid, a region inside the box, no wrapped line. */
  const patchable = (before: string, text: string, patch: Patch) => {
    const grid = sizeOf(text, fit());
    if (grid.cols !== size.cols || grid.rows !== size.rows || patch.back > size.rows) {
      return false;
    }
    const old = before.split("\n");
    if (patch.back > old.length) {
      return false;
    }
    const region = old.slice(old.length - patch.back);
    return [...region, ...patch.tail.split("\n")].every((line) => line.length <= size.cols);
  };
  const api: Screen = {
    show(text, patch) {
      const before = last;
      last = text;
      if (patch && size.rows > 0 && patchable(before, text, patch)) {
        const follow = atBottom();
        drawing = true;
        // Only the end moves: go up to where the change starts, clear from there
        // and write the new end. Lines pushed off the top join the scrollback by
        // themselves, and the scrollback and the person's place stay as they are.
        const start = patch.back > 0 ? `${patch.back > 1 ? `\x1b[${patch.back - 1}A` : ""}\r\x1b[J` : "\r\n";
        term.write(`${start}${patch.tail.replace(/\n/g, "\r\n")}`, () => {
          if (follow) {
            term.scrollToBottom();
          }
          drawing = false;
          listener?.(atBottom());
        });
        return;
      }
      if (size.rows === 0) {
        // The first frame: draw the grid once so a row can be measured, then fit it.
        size = sizeOf(text);
        term.resize(size.cols, size.rows);
      }
      const next = sizeOf(text, fit());
      if (next.cols !== size.cols || next.rows !== size.rows) {
        term.resize(next.cols, next.rows);
        size = next;
      }
      const buffer = term.buffer.active;
      const follow = atBottom();
      const kept = buffer.viewportY;
      drawing = true;
      // One write: reset (which empties the scrollback too), then draw the whole
      // history, so it refills the scrollback. Nothing flickers between frames,
      // and the view goes back to where the person was.
      term.write(`\x1bc${text.replace(/\n/g, "\r\n")}`, () => {
        if (follow) {
          term.scrollToBottom();
        } else {
          term.scrollToLine(Math.min(kept, term.buffer.active.baseY));
        }
        drawing = false;
        listener?.(atBottom());
      });
    },
    scrollToBottom() {
      term.scrollToBottom();
    },
    onBottom(next) {
      listener = next;
    },
    focus() {
      term.focus();
    },
    dispose() {
      watcher?.disconnect();
      term.dispose();
    },
  };
  return api;
};
