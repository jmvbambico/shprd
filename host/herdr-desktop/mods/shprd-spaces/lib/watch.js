// Watching a change file instead of polling blind.
//
// A Herdr mod cannot use `setTimeout` (calling it throws) and cannot read a
// stream (`fetch` is buffered, and `WebSocket`/`EventSource` are undefined), so
// the live arm of a panel is `watchFolder` plus `cx.timer.every` as the floor.
// The M7ef spike measured both on a real window (§2.11): `watchFolder` woke 14–20
// times over 20 s on a file rewritten every 2 s, and `cx.timer.every` has
// ~50–125 ms granularity.
//
// The shape is Shepherdr's inbox watcher (`mods/tabs-tasks/inbox.js`): watch a
// folder, read what changed, keep a timer as the fallback arm.
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `mods/tabs-tasks/inbox.js`
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik
//
// shprd's own change file: `shprd serve` rewrites `<state>/shprd/changes` after
// every ledger write, and the file holds `{"seq": <n>, "at_ms": <n>}`
// (`crates/shprd-server/src/changes.rs`). It is the one thing a mod can follow
// with no HTTP call at all, and a write by `shprd` on a command line — a worker's
// `shprd task status`, a program's ask hook — bumps it too.
//
// Shared: the source is `mods/lib/watch.js`; `bin/sync-shared` copies it into
// every mod folder as `lib/watch.js`. Edit the source, never a copy.

import { readTextFile, watchFolder } from "herdr";

import { changeFile } from "./client.js";

/** What the change file holds, or null when it is absent or unreadable. */
export function parseChange(text) {
  if (typeof text !== "string" || text.trim() === "") return null;
  try {
    const value = JSON.parse(text);
    if (!value || typeof value !== "object") return null;
    const seq = Number.isInteger(value.seq) ? value.seq : null;
    const at = Number.isInteger(value.at_ms) ? value.at_ms : null;
    if (seq === null && at === null) return null;
    // `stamp` is when the last write that was not a growing transcript happened and
    // `chat` counts transcript pokes (ND20); a service older than that has neither.
    const stamp = Number.isInteger(value.stamp) ? value.stamp : null;
    const chat = Number.isInteger(value.chat) ? value.chat : null;
    const change = { seq, at: at === null ? null : at };
    if (stamp !== null) change.stamp = stamp;
    if (chat !== null) change.chat = chat;
    return change;
  } catch {
    return null;
  }
}

/**
 * The word for "something other than a growing transcript changed": the board's
 * sequence and the stamp of the last such write. A service older than the stamp
 * gives its write time, which every poke moves.
 */
export function settingsStamp(change) {
  return `${change.seq ?? ""}:${change.stamp ?? change.at ?? ""}`;
}

/** Whether two readings of the change file say the same thing. */
export function sameChange(left, right) {
  if (left === null || right === null) return left === right;
  return left.seq === right.seq && left.at === right.at && (left.stamp ?? null) === (right.stamp ?? null) && (left.chat ?? null) === (right.chat ?? null);
}

/**
 * Whether a batch of changed paths is worth a re-read.
 *
 * `watchFolder` answers absolute paths, and the state directory holds the token
 * and the discovery record too, so a batch that names only those is not a ledger
 * write. An empty batch, and a batch naming the folder itself, both mean "look
 * again", which is what `watchFolder` documents.
 */
export function changeMatters(paths, dir, name = "changes") {
  if (!Array.isArray(paths) || paths.length === 0) return true;
  const full = `${dir}/${name}`.replace(/\/+/g, "/");
  return paths.some((path) => {
    const text = String(path ?? "").replace(/\/+$/, "");
    if (text === dir || text === full) return true;
    // macOS reports a `/var/...` path in its resolved `/private/var/...` form
    // (the M7ef spike saw exactly that), so the tail is what is portable.
    return text.endsWith(`/${name}`);
  });
}

/**
 * Reads the change file once: `{seq, at}` or null.
 *
 * `read` is Herdr's `readTextFile` unless a caller supplies its own, which is how
 * the unit test drives this without an app.
 */
export async function readChange(dir, read = readTextFile) {
  return parseChange(await read(changeFile(dir)).catch(() => null));
}

/**
 * Follows the change file for as long as the copy lives.
 *
 * `onChange(change)` is called whenever the file really moved. The file's content
 * when the loop starts is its baseline, not a change: the caller has just read
 * whatever it shows (D21: every attach used to read the board twice). The loop ends
 * when `io.stop()` says so, when the copy is closed and the runtime stops its `cx`
 * uses, or when a watch rejects (a tree too large, a folder not made yet), since the
 * timer is the floor. `io.onWatch(handle)` is given each pending watch, so whoever
 * stops the loop can cancel the wait it is parked on rather than leave it to the
 * folder's next change.
 */
export async function followChanges(dir, onChange, io = {}) {
  const read = io.read ?? readTextFile;
  const watch = io.watch ?? watchFolder;
  let last = await readChange(dir, read);
  if (io.initial && last !== null) onChange(last);
  try {
    for (;;) {
      if (io.stop?.()) return;
      const pending = watch(dir);
      io.onWatch?.(pending);
      const paths = await pending;
      if (io.stop?.()) return;
      if (!changeMatters(paths, dir)) continue;
      const change = await readChange(dir, read);
      if (change === null || sameChange(change, last)) continue;
      last = change;
      onChange(change);
    }
  } catch {
    return;
  }
}

/**
 * Follows `dir`'s change file for `owner`, one loop at a time (D21).
 *
 * Each loop holds a token of its own, not the directory: after a round trip
 * between spaces (A, B, A) the first A loop used to read as current again and live
 * on beside a second one, each holding a `watchFolder` and reading on every bump.
 * A new folder ends the old loop at once by cancelling the watch it waits on.
 * Answers false when `dir` is already followed.
 */
export function followDir(owner, dir, onChange, io = {}) {
  const current = owner.__follow ?? null;
  if (current !== null && current.dir === dir) return false;
  current?.cancel();
  const token = {
    dir,
    pending: null,
    cancel() {
      try {
        this.pending?.cancel?.();
      } catch {
        // A watch that already settled has nothing to cancel.
      }
    },
  };
  owner.__follow = token;
  const loop = followChanges(dir, onChange, {
    ...io,
    stop: () => owner.__follow !== token,
    onWatch: (pending) => {
      token.pending = pending;
    },
  }).finally(() => {
    // A watch that rejected ended the loop: the owner is no longer following, so
    // the next call starts one again instead of answering "already followed" for
    // good (ND24).
    if (owner.__follow === token) owner.__follow = null;
  });
  return io.spawn ? io.spawn(() => loop) : loop;
}

/** Ends `owner`'s change-file loop, if it has one. */
export function stopFollowing(owner) {
  const current = owner.__follow ?? null;
  owner.__follow = null;
  current?.cancel();
}
