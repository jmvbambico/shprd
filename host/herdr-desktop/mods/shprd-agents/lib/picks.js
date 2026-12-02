// The one shared key every pane reads and writes: the picked space.
//
// Three writers (the spaces list, the agents list, the Tasks pane's tidy) change
// `spaces.picked`. A writer that computed its value from a read and then puts it
// can overwrite a pick another pane made in between, so a write is a compare: read,
// edit, re-read, and when the value moved, edit again on the newer value (one retry,
// as the ops list does in optimistic.js, D24).
import { setShared, shared } from "herdr";

/** The shared key that holds the picked space's id. */
export const PICKED = "spaces.picked";

/**
 * Writes `edit(current)` as the picked space: a compare on the value with one retry.
 * `edit` answers the new id (null is "All spaces"), or `undefined` to write nothing.
 * Answers what was written, or `undefined`.
 */
export function updatePick(edit, put = setShared, get = shared) {
  for (let attempt = 0; attempt < 2; attempt += 1) {
    const seen = get(PICKED) ?? null;
    const next = edit(seen);
    if (next === undefined) return undefined;
    if ((get(PICKED) ?? null) !== seen) continue;
    put(PICKED, next);
    return next;
  }
  return undefined;
}

/** A person's pick: it wins over what was there, so it is written as it is. */
export function writePick(id, put = setShared, get = shared) {
  return updatePick(() => id, put, get);
}
