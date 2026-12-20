// One board reader for the window's mods (D17).
//
// Every mod is its own runtime: a module's state is not shared between mods, only
// `shared`/`setShared` and the file system cross that line. So each board pane used
// to keep its own client, its own floor timer and its own change-file watcher, and
// about nine of them read the whole board every 4–5 s and again on every ledger
// write: some 200 requests a minute with nothing happening.
//
// Now one mod reads ([`BoardReader`], hosted by the footer, `shprd-chrome`, which is
// always mounted and already owns the service): it follows the shown repository's
// change file, reads `GET /api/state?since=<version>` on each bump and on a 4 s
// floor (a `304` with no body while nothing moved), and publishes one small token
// under [`FEED`] when the version or the change file moved: `{sid, boards: {<repo
// key>: {v, c}}}`. A token, never the board: `setShared` is persisted and repaints
// every mod, so it is written only when something changed, and carries no heartbeat.
//
// Every other pane ([`followFeed`]) looks at the token on a 300 ms beat — a shared
// read, no host call and no request — and reads the board itself only when the
// token names a version it does not hold, with its own version as `since`. It still
// keeps a slow floor of its own ([`PANE_FLOOR_MS`], a `304` when nothing moved), so a
// window whose footer is not mounted goes on, only slower. Each pane still reads
// the body once per change; what is gone is every read that found nothing new.
//
// Shared: the source is `mods/lib/feed.js`; `bin/sync-shared` copies it into every
// mod folder that uses it as `lib/feed.js`. Edit the source, never a copy.

import { setShared, shared } from "herdr";

import { FEED, UNCHANGED, activeFolder, attach, heldVersion, isMiss, markSwitched, normalizeFolder, publishSpace, shownSpace, singleFlight, switchBeat } from "./client.js";
import { sweep } from "./optimistic.js";
import { followDir, settingsStamp } from "./watch.js";
import { everyVisible } from "./visible.js";

/** The shared key the reader publishes its token under. */
export { FEED };
/** How often the reader asks for the board when the change file says nothing, ms. */
export const READER_FLOOR_MS = 4000;
/** How often a pane asks on its own when the reader says nothing, ms (a `304` when unchanged). */
export const PANE_FLOOR_MS = 30_000;
/** How soon a pane with no service, or whose last read failed, looks again, ms. */
export const RETRY_MS = 4000;
/** How often a pane looks at the token and at which space is shown, ms. */
export const BEAT_MS = 100;
/** How many repositories the token remembers, newest last. */
const KEYS_KEPT = 16;

/** The key a folder is published under: the normalized folder, `""` for no space. */
export function keyOf(folder) {
  return folder ? normalizeFolder(folder) : "";
}

/** The token as published, or null. */
export function readFeed(get = shared) {
  let value = null;
  try {
    value = get(FEED);
  } catch {
    return null;
  }
  return value && typeof value === "object" && typeof value.sid === "string" ? value : null;
}

/**
 * Publishes `{v, c}` for `key` on the service `sid`, only when it moved; answers
 * whether it wrote. A new service starts a new token: what the old one published
 * names nothing the new one serves.
 */
export function publish({ sid, key, v, c = null }, { get = shared, put = setShared } = {}) {
  const feed = readFeed(get);
  const boards = feed && feed.sid === sid ? { ...(feed.boards ?? {}) } : {};
  const was = boards[key];
  // `shown` is the space the reader reads now (SHP-48): a pane that switches finds its key
  // and the version the reader holds for it in one place.
  if (was && was.v === v && (was.c ?? null) === c && feed?.sid === sid && feed.shown === key) return false;
  delete boards[key];
  boards[key] = { v, c };
  const keys = Object.keys(boards);
  for (const old of keys.slice(0, Math.max(0, keys.length - KEYS_KEPT))) delete boards[old];
  put(FEED, { sid, shown: key, boards });
  return true;
}

/**
 * The window's one board reader. The footer starts it (`start(cx)` in its `init`);
 * it holds a client of its own, one change-file loop for the shown repository, the
 * last board it read per repository, and wakes a repository whose coordinator is
 * not running ([`Client.wakeCoordinator`], once here instead of once per mod, D21).
 */
export class BoardReader {
  constructor(io = {}) {
    this.client = null;
    this.key = null;
    this.boards = new Map();
    this.stamps = new Map();
    this.io = io;
  }

  /** Reads now, then on the floor, on every change-file bump and at once on a switch of space. */
  start(cx) {
    this.read(cx);
    everyVisible(cx, READER_FLOOR_MS, (cx) => this.read(cx));
    // The window's one poller of which space is shown (SHP-49): it asks Herdr, publishes the
    // word once on a change, and every pane reads that word on its own beat.
    everyVisible(cx, BEAT_MS, (cx) => {
      const folder = activeFolder();
      publishSpace(folder, this.io);
      if (this.key !== null && keyOf(folder) !== this.key) this.read(cx);
    });
  }

  /** One read at a time; a read asked for meanwhile is folded into one more. */
  read(cx) {
    return singleFlight(this, () => this.readOnce(cx));
  }

  /** One conditional read of the shown repository's board, then the token. */
  async readOnce(cx) {
    try {
      const next = await attach(this.client, { wait: (ms) => cx.sleep(ms), ...this.io, register: true });
      if (!next.client) {
        this.client = null;
        return;
      }
      if (this.client && this.client.id() !== next.client.id()) {
        this.boards.clear();
        this.stamps.clear();
      }
      this.client = next.client;
      const client = this.client;
      const key = keyOf(client.folder);
      this.key = key;
      // The first read names the folder and does not wait for the registration (SHP-47);
      // the change file is followed once the service has said where it is.
      const registering = client.registering;
      if (client.folder && !registering) this.follow(cx, client);
      else if (registering) registering.then(() => this.follow(cx, client), () => {});
      const held = this.boards.get(key) ?? null;
      const since = typeof held?.version === "string" ? held.version : null;
      let answer;
      try {
        answer = await client.state(since);
      } catch (err) {
        // A folder the service has not registered yet is a 404: the registration is
        // on its way, so ask again once it is there.
        if (!registering || err?.status !== 404) throw err;
        await registering;
        answer = await client.state(since);
      }
      const board = answer === UNCHANGED ? held : answer;
      if (!board || typeof board !== "object") return;
      if (answer !== UNCHANGED) {
        this.boards.delete(key);
        this.boards.set(key, board);
        if (this.boards.size > KEYS_KEPT) this.boards.delete(this.boards.keys().next().value);
      }
      client.wakeCoordinator(board);
      // A service older than the version check answers no `version`: its sequence is
      // the best word there is, and the panes' own floor covers the rest.
      const v = typeof board.version === "string" ? board.version : `seq:${board.seq ?? 0}`;
      publish({ sid: client.id(), key, v, c: this.stamps.get(client.dir) ?? null }, this.io);
    } catch (err) {
      // A slow read keeps the client (`attach` notices a new service by its id); a
      // refusal drops it so the next read looks again.
      if (!isMiss(err)) this.client = null;
    }
  }

  /** Follows the shown repository's change file: a bump is a read now. */
  follow(cx, client) {
    const dir = client.dir;
    followDir(
      this,
      dir,
      (change) => {
        // A transcript that grew moves neither the board nor the settings: the chats
        // follow their own transcript, and no token, repaint or read is due (ND20).
        const stamp = settingsStamp(change);
        if (this.stamps.get(dir) === stamp) return;
        this.stamps.set(dir, stamp);
        this.read(cx);
      },
      { spawn: (work) => cx.spawn(work), ...(this.io.watchIo ?? {}) },
    );
  }
}

/**
 * Hooks a pane that draws the board to the reader's token: on a [`BEAT_MS`] beat it
 * calls `owner.refresh(cx)` when the token names a board the pane does not hold (or
 * another service), and on its own floor otherwise. `onStamp(cx)` is for a pane
 * that reads something else on a change (the settings): it is called when the
 * change file moved but the board did not. A switch of space is the pane's own
 * (`switchBeat` in `lib/client.js`, run on the pane's feed beat).
 */
export function followFeed(owner, cx, options = {}) {
  owner.feedBorn = Date.now();
  everyVisible(cx, BEAT_MS, (cx) => feedBeat(owner, cx, options));
}

/** The version of the board `owner` holds for the repository `key`, or null. */
function heldFor(owner, key) {
  const board = owner.cache.map.get(key);
  return typeof board?.version === "string" && board.version !== "" ? board.version : null;
}

/**
 * One look at the token for `owner` (see [`followFeed`]); answers what it did:
 * `read`, `stamp`, `floor`, `seen` or `idle`. `owner` has `client`, `refresh(cx)`,
 * `readAt` and either a `cache` (a [`RepoCache`]) or its `state`.
 */
export function feedBeat(owner, cx, options = {}) {
  // A pane that keeps a board per space notices a switch on this same beat (SHP-49).
  if (options.switch !== false && owner.cache && switchBeat(owner, cx, options.get)) return "switch";
  const { floor = PANE_FLOOR_MS, retry = RETRY_MS, onStamp = null, get = shared, now = Date.now() } = options;
  // A press whose pane closed before the answer is nobody's to confirm: any pane ends
  // it once it is past the write deadline (D24).
  if (options.sweep !== false) {
    try {
      sweep(now, { get });
    } catch {
      // A window with no shared state yet has nothing to sweep.
    }
  }
  const feed = readFeed(get);
  const key = owner.cache ? shownSpace(options.get) : keyOf(options.folder ?? owner.client?.folder ?? activeFolder());
  const entry = feed?.boards?.[key] ?? null;
  const stamp = entry ? `${feed.sid}|${key}|${entry.v}|${entry.c ?? ""}` : null;
  if (stamp !== null && stamp !== owner.feedSeen) {
    owner.feedSeen = stamp;
    const mine = owner.client?.id?.() ?? null;
    const c = entry.c ?? null;
    // A pane that keeps a board per space compares with the board it holds for the key the
    // token names, not the one its client was last pointed at (SHP-48): after a switch the
    // client still names the space just left until its next look.
    const held = owner.cache ? heldFor(owner, key) : heldVersion(owner);
    const pointed = owner.client && owner.cache ? keyOf(owner.client.folder) : key;
    if (pointed !== key && feed.sid === mine && feed.shown === key && entry.v === held) {
      // A switch to a space whose board is held and current: the client is pointed at it,
      // and the read that does it asks the service nothing (`readBoard`).
      owner.feedTried = now;
      owner.feedStamp = entry.c ?? null;
      markSwitched(owner);
      owner.refresh(cx);
      return "read";
    }
    if (feed.sid !== mine || entry.v !== held) {
      // The board moved: a pass or a ledger write, which bump the change file too.
      // That is not a settings write, so `onStamp` is not told (each engine pass
      // re-read the settings in two panes, D45).
      owner.feedTried = now;
      owner.feedStamp = c;
      owner.refresh(cx);
      return "read";
    }
    if (owner.feedStamp === undefined) owner.feedStamp = c;
    if (c !== owner.feedStamp) {
      owner.feedStamp = c;
      onStamp?.(cx);
      return "stamp";
    }
    return "seen";
  }
  const quiet = owner.client && !owner.failure && !owner.holding ? floor : retry;
  const last = Math.max(owner.readAt ?? 0, owner.feedTried ?? 0, owner.feedBorn ?? 0);
  if (now - last >= quiet) {
    owner.feedTried = now;
    owner.refresh(cx);
    return "floor";
  }
  return "idle";
}
