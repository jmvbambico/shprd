// A Cmd/Ctrl-click in a terminal on a task id or a task's pull-request link opens
// that task's tab (SHP-216). Herdr's `link_handlers` selects this mod; anything it
// does not know answers "pass", so Herdr's own handling runs unchanged.
//
// Pure matching is `taskForLink`; `handleClick` reads the board of the clicked
// terminal's repository once and opens the tab with `openTaskChat` (the same click
// rule as the list, graph and Jump). Shared: edit this file, then `bin/sync-shared`.

import { spaces } from "herdr";

import { attach } from "./client.js";
import { openTaskChat } from "./panel.js";
import { herdrSpaceOf } from "./tree.js";

/** A task id as the board writes it: `SHP-188`. */
export const ID_PATTERN = /(?<![A-Za-z0-9-])[A-Z][A-Z0-9]*-\d+(?![A-Za-z0-9-])/g;

/** A pull-request URL: `https://github.com/o/r/pull/12` (a trailing path or query is fine). */
const PR_PATTERN = /^https?:\/\/[^/\s]+\/[^/\s]+\/[^/\s]+\/pull\/\d+(?:[/?#].*)?$/;

const trimUrl = (url) => String(url ?? "").replace(/\/+$/, "");

/**
 * The task a clicked link names, or null. A task id in the link's text counts only when
 * it is one of the board's tasks (`tasks`); a pull-request URL counts only when it is the
 * `pr.url` of a task (compared after dropping a trailing slash, query and fragment).
 */
export function taskForLink(link, tasks) {
  const list = Array.isArray(tasks) ? tasks : [];
  if (list.length === 0 || !link) return null;
  const byId = new Map(list.map((task) => [String(task?.id), task]));
  if (link.kind === "url") {
    const url = String(link.url ?? link.raw ?? "");
    const pr = PR_PATTERN.exec(url);
    if (!pr) return null;
    const bare = trimUrl(url.replace(/[?#].*$/, "")).replace(/\/pull\/(\d+)\/.*$/, "/pull/$1");
    const hit = list.find((task) => task?.pr?.url && trimUrl(task.pr.url) === bare);
    return hit ? String(hit.id) : null;
  }
  const text = String(link.raw ?? link.path ?? "");
  for (const match of text.matchAll(ID_PATTERN)) {
    if (byId.has(match[0])) return match[0];
  }
  return null;
}

/** The folder of the Herdr space a click came from, or null (then the shown space is used). */
function folderOf(source) {
  const list = spaces() ?? [];
  const space = list.find((entry) => entry?.id === source?.space);
  return space && !space.machine && space.folder ? String(space.folder) : null;
}

/**
 * Reads the board for the clicked terminal's repository and opens the task's tab.
 * `io.board(folder)` is the board reader (a test's fake); answers `"handled"` or `"pass"`.
 * Any failure to read passes the click on.
 */
export async function handleClick(click, io = {}) {
  try {
    const folder = folderOf(click?.source);
    const state = await (io.board ?? readState)(folder);
    const task = taskForLink(click?.link, state?.tasks);
    if (!task) return "pass";
    const row = state.tasks.find((entry) => entry.id === task);
    openTaskChat({ task, herdr: herdrSpaceOf(state, row?.space ?? null, spaces() ?? []) });
    return "handled";
  } catch {
    return "pass";
  }
}

async function readState(folder) {
  const { client } = await attach(null, folder ? { folder } : {});
  return client ? client.state() : null;
}
