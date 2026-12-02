// The login password a person typed in the Accept dialog, kept for a while so the
// next Accept is one click.
//
// It lives in this module's memory only: never on disk, never in shared state, never
// in a message, a toast or a log. It is gone when the mod's runtime is, and after
// `GRANT_MS` it is gone anyway. A password the service refused is forgotten at once.

/** How long a typed password is kept: thirty minutes. */
export const GRANT_MS = 30 * 60 * 1000;

let held = null;

/** Keeps `password` until `now + GRANT_MS`. */
export function remember(password, now = Date.now()) {
  held = typeof password === "string" && password !== "" ? { password, until: now + GRANT_MS } : null;
}

/** The password still within its window, or null. */
export function recall(now = Date.now()) {
  if (held === null) return null;
  if (now >= held.until) {
    held = null;
    return null;
  }
  return held.password;
}

/** Drops it now. */
export function forget() {
  held = null;
}

/** The verbs that are the person's own decision, and so carry the password over the token door. */
export function needsPassword(kind) {
  return kind === "task.accept" || kind === "task.override";
}
