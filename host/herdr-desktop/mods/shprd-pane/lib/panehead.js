// The pane header's fitting rule (SHP-218): what the chat/terminal header shows
// at a given width. Pure: no window, no I/O, so it is tested at each width.
//
// Left to right: agent name, folder, git branch, state, Chat/Terminal switch.
// The name and the switch never shrink. When space runs out, the folder is
// shortened from the middle first, then the branch, then the state becomes its
// icon only.

/** Rough width of one character at the header's label size, px. */
export const CHAR_PX = 7;
/** The gap between header items, px. */
export const GAP_PX = 8;
/** Side padding of the header, px, both sides together. */
export const PAD_PX = 20;
/** The least a shortened folder or branch keeps, in characters. */
export const MIN_FOLDER = 5;
export const MIN_BRANCH = 6;

/** `text` cut from the middle to at most `max` characters, with an ellipsis. */
export function midCut(text, max) {
  const s = String(text ?? "");
  if (s.length <= max) return s;
  if (max <= 1) return "…";
  const keep = max - 1;
  const tail = Math.ceil(keep / 2);
  const head = keep - tail;
  return `${s.slice(0, head)}…${s.slice(s.length - tail)}`;
}

/**
 * What to draw: `{ folder, branch, stateIconOnly }`.
 *
 * `width` is the header's width; `name` and `switchWidth` are fixed; `state` is
 * the state's word ("Working…", "Needs you") or "" when at rest; `stateIcon` is
 * the icon's width. `folder` / `branch` may be empty.
 */
export function fitHeader({ width, name, folder = "", branch = "", state = "", switchWidth = 0, stateIcon = 14 }) {
  const chars = (n) => n * CHAR_PX;
  const branchText = branch ? `⎇ ${branch}` : "";
  let room = (width ?? Infinity) - PAD_PX - chars(String(name).length) - switchWidth;
  const out = { folder, branch: branchText, stateIconOnly: false };
  if (!Number.isFinite(room)) return out;
  const stateWidth = () => (state ? (out.stateIconOnly ? stateIcon : chars(state.length)) : 0);
  const used = () => {
    const parts = [out.folder ? chars(out.folder.length) : 0, out.branch ? chars(out.branch.length) : 0, stateWidth()].filter((n) => n > 0);
    // Gaps: name|first, between parts, last|switch.
    return parts.reduce((a, b) => a + b, 0) + GAP_PX * (parts.length + (switchWidth ? 1 : 0));
  };
  // 1. the folder, from the middle.
  if (used() > room && out.folder) {
    const over = used() - room;
    const target = Math.max(MIN_FOLDER, out.folder.length - Math.ceil(over / CHAR_PX));
    out.folder = midCut(out.folder, target);
  }
  // 2. then the branch.
  if (used() > room && out.branch) {
    const over = used() - room;
    const target = Math.max(MIN_BRANCH + 2, out.branch.length - Math.ceil(over / CHAR_PX));
    out.branch = `⎇ ${midCut(branch, target - 2)}`;
  }
  // 3. then the state is its icon only.
  if (used() > room && state) out.stateIconOnly = true;
  return out;
}
