// Polling that pauses while the window is hidden (Herdr 0.1.19 `window()?.visible`).
//
// A hidden window (minimized, covered, another Space, a sleeping display) draws
// nothing, so a mod that asks the service or Herdr on a timer only burns CPU and
// requests. `everyVisible` is `cx.timer.every` for such a poll: it makes no call
// while the window is hidden, and the first look after it shows again runs the
// poll at once instead of waiting out the rest of its period.
//
// `window()` is null when there is no window (`herdr-app check`); that reads as
// visible, so nothing is paused there.
//
// Shared: the source is `mods/lib/visible.js`; `bin/sync-shared` copies it into
// every mod folder as `lib/visible.js`. Edit the source, never a copy.

import { window } from "herdr";

/** How often the hidden/visible state is looked at, so a show is caught within this. */
export const VISIBLE_PROBE_MS = 500;

/** Whether the window is being presented (true when `window()` is unknown). */
export function windowVisible(read = window) {
  try {
    return read()?.visible !== false;
  } catch {
    return true;
  }
}

/**
 * Runs `fn(cx)` every `ms` like `cx.timer.every`, but only while the window is
 * visible; the first tick after a hidden spell runs it at once. `io.visible` and
 * `io.now` are for a test. Answers the timer handle.
 */
export function everyVisible(cx, ms, fn, io = {}) {
  const visible = io.visible ?? windowVisible;
  const now = io.now ?? Date.now;
  let last = now();
  let hidden = false;
  return cx.timer.every(Math.min(ms, VISIBLE_PROBE_MS), (tick) => {
    if (!visible()) {
      hidden = true;
      return;
    }
    const at = now();
    if (!hidden && ms > VISIBLE_PROBE_MS && at - last < ms) return;
    hidden = false;
    last = at;
    return fn(tick);
  });
}
