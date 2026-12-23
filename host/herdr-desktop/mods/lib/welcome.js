// The centre's empty screen: what a shprd space shows when its coordinator's tab
// is closed (SHP-13). Never a blank area and never another product's agent: the
// logo, four plain buttons and the keys that do the same.
//
// Pure: the window's spaces, panes and keys in, a verdict and rows out. The tab
// bar (`shprd-tabs`) decides and publishes it under [`WELCOME_KEY`]; the floating
// `shprd-welcome` mod only draws it, so no second reader of the service is made.
//
// Shared: the source is `mods/lib/welcome.js`; `bin/sync-shared` copies it into
// every mod folder that imports it. Edit the source, never a copy.

import { foreignTab, shprdCoordinatorTab } from "./tabstrip.js";
import { keyText } from "./keybinds.js";
import { FIRST_RUN_WORDS, detectedVendors, sameVendorLine } from "./firstrun.js";

/** The shared key the tab bar publishes the verdict under: `{space, folder}` or null. */
export const WELCOME_KEY = "shprd.welcome";

/** The screen's words. */
export const WELCOME_WORDS = {
  title: "The coordinator's chat is closed",
  hint: "Nothing is lost: the coordinator keeps working and its questions wait here.",
  coordinator: "Open coordinator chat",
  fresh: "Start a new coordinator",
  freshWarn: "This ends the current coordinator's chat. Your tasks and the log are kept.",
  freshConfirm: "End it and start a new coordinator",
  freshCancel: "Keep it",
  task: "New task",
  folder: "Add a folder",
};

/** The command each button runs and the keys.json action that has its key. */
export const WELCOME_BUTTONS = [
  { id: "coordinator", label: WELCOME_WORDS.coordinator, action: "shprd-tabs.open-coordinator" },
  { id: "fresh", label: WELCOME_WORDS.fresh, action: null },
  { id: "task", label: WELCOME_WORDS.task, action: "shprd-tabs.new-task" },
  { id: "folder", label: WELCOME_WORDS.folder, action: "shprd-tabs.new-space" },
];

const trim = (path) => String(path ?? "").replace(/\/+$/, "");

/** Whether the service serves this window space (by its Herdr id, else its folder). */
function served(space, rows) {
  const folder = trim(space?.folder);
  return (rows ?? []).some((row) =>
    row?.herdr_id ? row.herdr_id === space?.id : folder !== "" && trim(row?.folder) === folder,
  );
}

/**
 * Whether the shown space gets the empty screen: it is shprd's (the service
 * serves it, or it holds a coordinator tab), it has no coordinator tab of its
 * own, and nothing shprd's is on show instead — a task's tab or the person's
 * own tab keeps the centre. Another product's Assistant never counts as
 * something to show: with it active the screen is drawn.
 *
 * `servedRows` is the board's `spaces`. Returns the space's id, or null.
 */
export function welcomeWanted(space, panes, servedRows) {
  if (!space) return null;
  const tabs = space.tabs ?? [];
  const holdsOwn = tabs.some((tab) => shprdCoordinatorTab(tab) && !foreignTab(tab, panes));
  if (holdsOwn) return null;
  if (!served(space, servedRows)) return null;
  const active = tabs.find((tab) => tab?.active);
  if (active && !foreignTab(active, panes)) return null;
  return space.id ?? null;
}

/**
 * The buttons with their keys as people read them (`Ctrl+Shift+O`; `⌃⇧O` on
 * macOS), from the window's live bindings (`keys()`), so a rebound key is told
 * as it is. A button whose action has no key has an empty one.
 */
export function welcomeRows(list, { layout = "shprd", mac = false } = {}) {
  const shown = `layout:${layout}`;
  return WELCOME_BUTTONS.map((button) => {
    const found = button.action
      ? ((list ?? []).find((key) => key?.action === button.action && key.section === shown)
        ?? (list ?? []).find((key) => key?.action === button.action))
      : null;
    return { ...button, keys: found ? keyText(found.keys ?? "", mac) : "" };
  });
}

/**
 * The first-run checklist the card shows above its buttons: what is ready and what
 * is not, each not-ready line with the button that fixes it. `facts` is what the
 * card read: `ghIn` (true, false, or null when unknown), `roster` (`GET /api/roster`
 * or null before it answers) and `noCommit` (the space's repository has no commit).
 *
 * A row is `{id, done, text, action}`; `action` is `{id, label}` or null. Rows for
 * what is not known yet are left out rather than guessed.
 */
export function checklistRows({ ghIn = null, roster = null, noCommit = null } = {}) {
  const rows = [];
  if (ghIn === true) rows.push({ id: "gh", done: true, text: FIRST_RUN_WORDS.ghIn, action: null });
  else if (ghIn === false) {
    rows.push({ id: "gh", done: false, text: FIRST_RUN_WORDS.ghOut, action: { id: "gh-login", label: FIRST_RUN_WORDS.signIn } });
  }
  if (noCommit === true) {
    rows.push({
      id: "commit",
      done: false,
      text: FIRST_RUN_WORDS.noCommit,
      action: { id: "first-commit", label: FIRST_RUN_WORDS.makeCommit },
    });
  }
  if (roster) {
    const installed = (roster.programs ?? []).filter((program) => program?.installed === true);
    if (installed.length === 0) rows.push({ id: "agents", done: false, text: FIRST_RUN_WORDS.noAgent, action: null });
    for (const program of installed) {
      const hint = String(program.signin_hint ?? "").trim();
      rows.push({
        id: `agent-${program.id}`,
        done: false,
        text: `${program.name ?? program.id} found`,
        action: hint ? { id: `agent-login:${program.id}`, label: FIRST_RUN_WORDS.signIn } : null,
      });
    }
    const line = sameVendorLine(roster);
    if (line && detectedVendors(roster).length === 1) rows.push({ id: "vendor", done: false, text: line, action: null });
  }
  return rows;
}
