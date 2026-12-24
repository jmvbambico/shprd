// The user key: the person's login, as a file, for the person-only door.
//
// The bearer token is readable by any process of the person's user, agents included,
// so on its own it never lands or overrides a task (S34). When the person sets the
// login password in Settings > Remote (or types it there once when it is already
// set), the service writes a random key to `~/.config/shprd/user.key` (mode 0600).
// The mods read it the way they read the token and send it in `X-Shprd-User-Key`
// with Accept and Override; the service checks it. It has no expiry and survives
// restarts; changing the password replaces it and clearing the password removes it.
//
// Any process running as the person can read the file: that is the person's choice,
// so a click in the desktop needs no password prompt. The key is never put in a
// message, a toast, a log or a request body.
//
// Shared: the source is `mods/lib/userkey.js`; `bin/sync-shared` copies it into every
// mod folder as `lib/userkey.js`. Edit the source, never a copy.

import { home, readTextFile } from "herdr";

/** The header that carries the key. */
export const USER_KEY_HEADER = "x-shprd-user-key";

/**
 * Where the key is under a home folder: `<home>/.config/shprd/user.key`. The client
 * prefers the path the service names in `service.json` (`user_key`), which is the
 * same file under the service's own home (`SHPRD_HOME` or `HOME`); this is the
 * fallback for a service too old to name it.
 */
export function userKeyFile(dir = home()) {
  return `${dir}/.config/shprd/user.key`;
}

/** The header that carries the desktop key. */
export const DESKTOP_KEY_HEADER = "x-shprd-desktop-key";

/**
 * Where the desktop key is: next to the user key (`desktop.key` in the same folder).
 * The service writes it with no login password, so a click in this window can Accept
 * or Override; it is no use for anything else, and never for the web.
 */
export function desktopKeyFile(userKeyPath = userKeyFile()) {
  return userKeyPath.replace(/[^/]*$/, "desktop.key");
}

/** The verbs that are the person's own decision, and so carry the user key and the desktop key. */
export function needsUserKey(kind) {
  return (
    kind === "task.accept" ||
    kind === "task.override" ||
    kind === "run.start" ||
    kind === "run.close" ||
    kind === "run.end" ||
    kind === "run.approve_pr"
  );
}

/**
 * The settings keys whose write is the person's own decision, so the write
 * carries the key too: the merge mode (what lands unwatched) and a role's
 * permission mode (what an agent may run).
 */
export function settingNeedsUserKey(key) {
  if (typeof key !== "string") return false;
  return key === "tasks.merge" || (key.startsWith("roles.") && key.endsWith(".perm"));
}

/**
 * Reads the key, or null when there is none (no password set yet, or cleared). It is
 * read fresh each time, so a key written by Settings a moment ago counts at once.
 */
export async function readUserKey(path = userKeyFile(), read = readTextFile) {
  const text = await Promise.resolve()
    .then(() => read(path))
    .catch(() => null);
  if (typeof text !== "string") return null;
  const key = text.trim();
  return key === "" ? null : key;
}

/** The header with the key, or null with none. */
export async function userKeyHeader(path = userKeyFile(), read = readTextFile) {
  const key = await readUserKey(path, read);
  return key ? { [USER_KEY_HEADER]: key } : null;
}

/**
 * The headers Accept and Override carry: the user key when a login password was set,
 * and the desktop key the service wrote on its own. Either passes; none gives null.
 */
export async function acceptHeaders(userKeyPath = userKeyFile(), read = readTextFile) {
  const out = {};
  const user = await readUserKey(userKeyPath, read);
  if (user) out[USER_KEY_HEADER] = user;
  const desktop = await readUserKey(desktopKeyFile(userKeyPath), read);
  if (desktop) out[DESKTOP_KEY_HEADER] = desktop;
  return Object.keys(out).length === 0 ? null : out;
}
