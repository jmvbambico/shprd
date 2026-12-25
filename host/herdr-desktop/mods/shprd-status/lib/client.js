// The mod-to-service client: find `shprd serve`, prove it is the one the
// discovery file names, and then talk to it with the token from the state
// directory.
//
// This is Shepherdr's pattern (`lib/local.js`, `lib/bridge.js`, `lib/service.js`),
// ported because the Herdr mod runtime leaves no other transport open:
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `lib/local.js` (port and token discovery, the `id` handshake),
//   `lib/bridge.js` (its poll-and-reconcile shape), `service/main.ts` (the
//   discovery files a window reads)
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik
//
// What is shprd's own here: ONE service for every repository (SHPR-77), with one
// state directory, `$XDG_STATE_HOME/shprd` (else under `<home>/.local/state`), one
// `service.json`, one token and one port. A mod reads that one record; a call
// about a repository names it with `?repo=<id or folder>` ([`Client.call`]), so
// switching the window to another space only changes which repository a panel's
// calls name: nothing is discovered, started or health-checked again. A repository
// is registered with the service once per service start (`POST /api/repos`, which
// answers at once and gives the directory its `changes` file is in). `GET
// /api/health` answers `{ok, id, version}`, a write needs `x-shprd: 1` beside the
// bearer token, and the service touches `<repo dir>/changes` after every ledger
// write so a mod can watch a file instead of guessing when to read again
// (`lib/watch.js`).
//
// A mod has no environment of its own (the M7ef spike measured it), so the state
// directory is found by asking this computer's shell once (`probeStateDir`).
// Until that answers, XDG's defaults are used, which is the same place unless
// the person moved `$XDG_STATE_HOME`.
//
// **No timers.** A Herdr mod's `setTimeout` throws; the runtime's only clock is
// `cx.timer`/`cx.sleep`, so every wait here is passed in as `io.wait(ms)`
// (`cx.sleep` in a mod, a real timer in a test) and a missing one means "wait as
// long as the call takes".
//
// Shared: the source is `mods/lib/client.js`; `bin/sync-shared` copies it into
// every mod folder as `lib/client.js`. Edit the source, never a copy.
//
// # A service that restarted, and a panel that must not freeze
//
// `GET /api/state` against a service that has gone away does **not** throw: a
// guarded read runs out of time and answers `null` (the M10 gate's bug 5). A mod
// that treated that `null` as "nothing new" kept painting the boards of a
// service that was gone, for ever, while the new one had moved on. So there are
// two rules here, and every mod follows them:
//
// - **[`attach`]**: the client is keyed on the discovery record's `id`. Before a
//   panel reads, `attach` compares the `service.json` on disk with the id its
//   client was made from; a different id — a restarted service, even one that
//   took the same port — is a new client, and the panel re-reads everything.
// - **A read that must not paint stale is strict** ([`Client.call`]'s `strict`
//   option, which is what `state()` and `asks()` use): a read that runs out of
//   time is a **failure** (a [`noAnswer`]), not an empty answer. The panel's
//   `catch` drops the client, the next look rediscovers, and the panel fills in
//   again.

import { exec, home, readTextFile, setShared, shared, spaces } from "herdr";

import { acceptHeaders, needsUserKey, settingNeedsUserKey, userKeyFile, userKeyHeader } from "./userkey.js";
import * as optimistic from "./optimistic.js";
import { everyVisible } from "./visible.js";

/** The first look at a service gives up after this many ms. */
export const HEALTH_WAIT = 6000;
/** A read gives up after this many ms, so one slow call never wedges a panel. */
export const READ_WAIT = 4000;
/** A write is one event, so it may take longer than a read. */
export const WRITE_WAIT = 6000;
/**
 * How long the roster may take.
 *
 * It is the one read that can start a program — a program that lists its own
 * models answers only when its CLI does — so it is bounded by four programs'
 * listings, not by a file read. The service bounds each listing itself; this is
 * the outer bound a page waits under.
 */
export const ROSTER_WAIT = 20_000;
/** How long the long poll waits at the service before it answers `204`. */
export const POLL_WAIT = 20;

/**
 * What a conditional read answers when the service said `304`: the caller's copy
 * is still the board, and no body was sent (D17).
 */
export const UNCHANGED = Object.freeze({ unchanged: true });

/** The error a failed call raises, carrying what the service said. */
export class ServiceError extends Error {
  /**
   * @param {string} message what went wrong, in words a person can read
   * @param {{status?: number, code?: string, detail?: unknown}} [info] the answer
   */
  constructor(message, info = {}) {
    super(message);
    this.name = "ServiceError";
    this.status = info.status ?? 0;
    this.code = info.code ?? "failed";
    this.detail = info.detail ?? null;
  }
}

/**
 * The error a failed read raises when the reason is that nothing answered.
 *
 * It is distinct from a [`ServiceError`] carrying a status: a refusal (a 422, a
 * 401) is the service talking, and a panel keeps its client; no answer at all is
 * how a service that restarted or died looks, and the client must go.
 */
export function noAnswer(message = "the service did not answer") {
  return new ServiceError(message, { status: 0, code: "no-answer" });
}

/**
 * `work`, or [`noAnswer`] when it answers nothing at all.
 *
 * A read a panel must not paint stale goes through this: `null` from a guarded
 * call means the wait ran out, which is exactly what a dead service looks like.
 */
export async function answered(work, message) {
  const answer = await work;
  if (answer === null || answer === undefined) throw noAnswer(message);
  return answer;
}

/**
 * The state directory a service's discovery files live in, from a home and the
 * caller's XDG answers.
 *
 * `xdg` is what the shell said: `{state}` or `{}` when it said nothing usable.
 * An empty `$XDG_STATE_HOME` is unset, which is what the XDG specification says.
 */
export function stateDir(homeDir, xdg = {}) {
  const base = xdg?.state || `${homeDir}/.local/state`;
  return `${base}/shprd`;
}

/** Where `service.json` is, under a state directory. */
export function serviceFile(dir) {
  return `${dir}/service.json`;
}

/** Where the bearer token is, under a state directory. */
export function tokenFile(dir) {
  return `${dir}/token`;
}

/**
 * Where the service touches a file after every ledger write, under a state
 * directory. A mod watches the *folder* and reads this file, because a Herdr
 * mod only gets "something under this folder changed".
 */
export function changeFile(dir) {
  return `${dir}/changes`;
}

/** The shell snippet that answers this computer's shprd paths, as one JSON line. */
export const PROBE = 'printf \'{"state":"%s"}\\n\' "${XDG_STATE_HOME:-}"';

/**
 * Asks this computer's shell where its state directory is, or `{}` when the
 * shell cannot say.
 *
 * `run` is `exec` from `herdr`; the last line of its stdout is the answer, so a
 * shell profile that prints a greeting does not break the parse.
 */
export async function probeStateDir(run = exec) {
  const result = await run("sh", ["-c", PROBE]).catch(() => null);
  const text = String(result?.stdout ?? "").trim();
  const line = text === "" ? "" : text.split("\n").pop();
  try {
    const answer = JSON.parse(line || "null");
    return answer && typeof answer === "object" ? answer : {};
  } catch {
    return {};
  }
}

/** How long the shell's answer is kept before it is asked again, ms. */
export const PROBE_MS = 30_000;

/** The last answer the shell gave, and when it gave it. */
let probed = null;

/**
 * This computer's XDG answers, as the shell sees them.
 *
 * A mod has no environment: it inherits nothing of the person's shell, so
 * `$XDG_STATE_HOME` is invisible to it even though `shprd serve` obeys it (the
 * M7ef spike measured that a mod may `exec` but reads no environment of its
 * own). Shepherdr's `lib/dirs.js` solves it the same way — ask `sh -c` once and
 * keep the answer for a while — and so does this: the shell's last line, cached
 * for [`PROBE_MS`], and a failed probe is no answer at all.
 */
export async function stateHome(run = exec) {
  const now = Date.now();
  if (probed !== null && now - probed.at < PROBE_MS) return probed.xdg;
  const xdg = await probeStateDir(run);
  probed = { xdg, at: now };
  return xdg;
}

/** Forgets the shell's answer, so the next call asks again. */
export function forgetStateHome() {
  probed = null;
}

/**
 * Checks the text of a `service.json`: `{port, id, pid, version, root}` or null.
 *
 * A file that names no usable port is not a service: a stale or half-written
 * record must leave a mod looking rather than dialling whatever holds a port.
 */
export function parseServiceRecord(text) {
  if (typeof text !== "string" || text.trim() === "") return null;
  let record;
  try {
    record = JSON.parse(text);
  } catch {
    return null;
  }
  if (!record || typeof record !== "object") return null;
  const port = record.port;
  if (!Number.isInteger(port) || port <= 0 || port > 65535) return null;
  if (typeof record.id !== "string" || record.id === "") return null;
  return {
    port,
    id: record.id,
    pid: Number.isInteger(record.pid) ? record.pid : 0,
    version: typeof record.version === "string" ? record.version : "",
    root: typeof record.root === "string" ? record.root : "",
    // Where the service keeps the person's user key (the path only; `userkey.js`).
    userKey: typeof record.user_key === "string" ? record.user_key : "",
  };
}

/**
 * Reads and checks `service.json`: `{port, id, pid, version, root, userKey}` or null.
 *
 * `read` is injected so a test can drive it without Herdr (`readTextFile`
 * otherwise).
 */
export async function readServiceRecord(path, read = readTextFile) {
  const text = await read(path).catch(() => null);
  return parseServiceRecord(text);
}

/**
 * A folder as it is compared: no trailing slash, and macOS's `/private` prefix of
 * `/var`, `/tmp` and `/etc` taken off (a service reports the real path, a space
 * often the symlinked one).
 */
export function normalizeFolder(folder) {
  let text = String(folder ?? "").trim();
  while (text.length > 1 && text.endsWith("/")) text = text.slice(0, -1);
  return text.replace(/^\/private(?=\/(var|tmp|etc)(\/|$))/, "");
}

/** The last part of a folder: the repository's name, as a person calls it. */
export function repoName(folder) {
  const text = normalizeFolder(folder);
  return text.split("/").filter(Boolean).pop() ?? "";
}

/**
 * The git branch of `folder`, read from the repository's own files, or null.
 *
 * Herdr's own `space.branch` is empty for a space whose folder it did not detect
 * as a repository, so the status bar reads `.git/HEAD` itself: from the folder or
 * the nearest parent that has one, following a worktree's `.git` file to its real
 * git folder. A detached head is its short hash. `read` is `readTextFile`
 * unless a test supplies its own.
 */
export async function gitBranch(folder, read = readTextFile) {
  let dir = normalizeFolder(folder);
  // A folder outside any repository costs sixteen failed reads (eight parents,
  // two files each) on every refresh, and the answer does not change between
  // two refreshes a second apart: "no branch" is remembered for a while.
  const remembered = NOT_A_REPO.get(dir);
  if (remembered !== undefined && Date.now() - remembered < NOT_A_REPO_TTL_MS) return null;
  for (let depth = 0; dir && depth < 8; depth += 1) {
    const dotgit = `${dir}/.git`;
    let head = await read(`${dotgit}/HEAD`).catch(() => null);
    // A worktree has no `.git` folder, only a file naming one.
    if (head == null) {
      const pointer = await read(dotgit).catch(() => null);
      const target = /^gitdir:\s*(.+)$/m.exec(pointer ?? "")?.[1]?.trim();
      if (target) {
        const gitDir = target.startsWith("/") ? target : `${dir}/${target}`;
        head = await read(`${gitDir}/HEAD`).catch(() => null);
      }
    }
    if (head != null) {
      const line = String(head).trim();
      const named = /^ref:\s*refs\/heads\/(.+)$/.exec(line);
      if (named) return named[1];
      return /^[0-9a-f]{7,}$/.test(line) ? line.slice(0, 7) : null;
    }
    const cut = dir.lastIndexOf("/");
    if (cut <= 0) break;
    dir = dir.slice(0, cut);
  }
  NOT_A_REPO.set(normalizeFolder(folder), Date.now());
  return null;
}

/** How long "this folder is in no repository" is remembered, ms. */
const NOT_A_REPO_TTL_MS = 10_000;

/** The folders last found to be in no repository, and when. */
const NOT_A_REPO = new Map();

/** The folder of the space the window shows, or null. */
export function activeFolder() {
  try {
    const space = (spaces() ?? []).find((entry) => entry.active);
    // A space on another machine has a folder on *that* machine: it is never a
    // repository of the local service.
    if (space?.machine) return null;
    return space?.folder ? String(space.folder) : null;
  } catch {
    return null;
  }
}

/**
 * What a panel last read, per repository, for the window's life (SHPR-78).
 *
 * Switching spaces points a panel at another repository: with one slot for "the
 * board" it had nothing to draw until the new read came back, and `null` read as
 * "No tasks yet". Each repository keeps its own last answer, so a switch shows
 * that repository's last board at once and the read refreshes it in place; only a
 * repository never read before has nothing, and a panel says "Loading…" for it.
 *
 * Keys are the normalized folder (`normalizeFolder`), `""` for no space.
 */
export class RepoCache {
  constructor() {
    this.map = new Map();
    this.memo = new Map();
  }

  /** The key of `folder` (default: the space the window shows). */
  key(folder = activeFolder()) {
    return folder ? normalizeFolder(folder) : "";
  }

  /**
   * The board for `folder` as the panes show it: what the service last said with
   * the task actions still waiting for it applied (SHPR-81, [`optimistic`]), or
   * null when none was read yet. The service's own board is never changed ([`raw`]).
   */
  get(folder = activeFolder()) {
    const key = this.key(folder);
    const board = this.map.get(key) ?? null;
    if (board === null) return null;
    const { v, ops } = optimistic.read();
    if (ops.length === 0) return board;
    // The same board and the same ops give the same answer, for a second at most
    // (an op's age is part of it), so drawing again costs nothing.
    const stamp = `${v}:${Math.floor(Date.now() / 1000)}`;
    const memo = this.memo.get(key);
    if (memo && memo.board === board && memo.stamp === stamp) return memo.shown;
    const shown = optimistic.overlay(board, key, ops);
    this.memo.set(key, { board, stamp, shown });
    return shown;
  }

  /** The board exactly as the service said it, or null. */
  raw(folder = activeFolder()) {
    return this.map.get(this.key(folder)) ?? null;
  }

  /** Remembers an answer for `folder`. */
  set(folder, value) {
    this.map.set(this.key(folder), value);
  }

  /** Whether `folder` has been read at least once. */
  has(folder = activeFolder()) {
    return this.map.has(this.key(folder));
  }
}

/**
 * The per-repository state of a panel that reads `GET /api/state`, as four small
 * steps so every such panel does the same thing on a switch of space (SHPR-78):
 *
 * - [`adoptCache`] in `init`: the panel gets a [`RepoCache`] and its shown key;
 * - [`remember`] after a read: the board is kept for the repository it was read
 *   for, and drawn only if that is the shown one;
 * - [`syncRepo`] at the top of `render`: after a switch, `state` is the shown
 *   repository's last board (or null while it was never read: the panel says
 *   "Loading…", never an empty state), once per switch;
 * - [`switchBeat`] on the pane's feed beat (`feedBeat`): a switch is noticed on
 *   that beat (the chrome's own 100 ms beat publishes the word, then the pane's next 100 ms
 *   beat reads it: within ~200 ms at worst) and read at once, not at the next floor tick,
 *   with no timer of its own;
 * - [`forgetAll`] when no service answers: an old board is not painted for it.
 */
export function adoptCache(owner) {
  owner.cache = new RepoCache();
  owner.shownKey = owner.cache.key();
}

/** Points `owner.state` at the shown repository's cached board, once per switch. */
export function syncRepo(owner) {
  if (!owner.cache) return;
  const key = owner.cache.key();
  if (key !== owner.shownKey) {
    owner.shownKey = key;
    owner.failure = null;
  }
  // Drawn again every time: a task action pressed in another pane changes what
  // the shown board says (`tasks.optimistic`), and `setShared` re-renders every mod.
  owner.state = owner.cache.get();
}

/**
 * Keeps a board for the repository `client` read it from, drawing it when that one is shown.
 *
 * [`UNCHANGED`] (a `304`) keeps the board held, the same object, so nothing drawn
 * from it is rebuilt, and only says the read was answered (`readAt`, which is what
 * [`canHold`] measures). Answers whether the board changed, so a pane repaints only
 * when it did (D19).
 */
export function remember(owner, client, board) {
  if (board === UNCHANGED) {
    owner.readAt = Date.now();
    owner.holding = null;
    return false;
  }
  if (!owner.cache) {
    owner.state = board;
    owner.readAt = Date.now();
    owner.holding = null;
    return true;
  }
  owner.cache.set(client?.folder ?? null, board);
  owner.readAt = Date.now();
  owner.holding = null;
  if (owner.cache.key(client?.folder ?? null) === owner.cache.key()) {
    owner.shownKey = owner.cache.key();
    owner.state = owner.cache.get();
  }
  return true;
}

/** The `version` of the board `owner` holds for `client`'s repository, or null when it holds none. */
export function heldVersion(owner, client = owner.client) {
  const board = owner.cache ? owner.cache.raw(client?.folder ?? null) : owner.state;
  return typeof board?.version === "string" && board.version !== "" ? board.version : null;
}

/**
 * Reads the board for `client`'s repository as a conditional read: the service
 * sends no body when the version held is still its own (D17). Answers whether the
 * board changed ([`remember`]).
 */
export async function readBoard(owner, client = owner.client) {
  const held = heldVersion(owner, client);
  // The first read after a switch of space (SHP-48): when the reader's token already names
  // the version this pane holds for that space, the board on screen is current and nothing
  // is asked. Only a switch skips; every other read (a floor, an action) goes to the service.
  const switched = owner.__switched === true;
  owner.__switched = false;
  if (switched && held !== null && tokenNames(client, held)) return remember(owner, client, UNCHANGED);
  return remember(owner, client, await client.state(held));
}

/** The shared key the board reader publishes its token under (`lib/feed.js`). */
export const FEED = "board.feed";

/** Notes that `owner`'s next [`readBoard`] follows a switch of space, so it may use the token. */
export function markSwitched(owner) {
  owner.__switched = true;
}

/** Whether the reader's token says the board of `client`'s repository is at `version` on this service. */
export function tokenNames(client, version, get = shared) {
  let feed = null;
  try {
    feed = get(FEED);
  } catch {
    return false;
  }
  const key = client?.folder ? normalizeFolder(client.folder) : "";
  // Only the shown space's entry is live: the reader follows that space's change file alone,
  // so another key keeps the version from its last shown visit and may be stale.
  return Boolean(feed && feed.sid === client.id() && feed.shown === key && feed.boards?.[key]?.v === version);
}

/**
 * The line a pane draws above the rows it still holds: "Reconnecting…" while the
 * hold lasts, then the failure itself once it ends (ND21). A pane with no board
 * says its failure in place of the rows, so no line is asked of it here.
 */
export function heldLine(owner) {
  if (owner.holding) return owner.holding;
  return owner.state && owner.failure ? owner.failure : null;
}

/** Throws every cached board away: the service they came from is gone. */
export function forgetAll(owner) {
  adoptCache(owner);
  owner.state = null;
}

/** The shared key the one space poller publishes the shown space under (SHP-49). */
export const SPACE = "space.shown";

/**
 * The key of the space the window shows (`""` for none), read from the word the footer
 * publishes ([`publishSpace`]): a shared read, no host call. With no footer word yet
 * it asks Herdr itself.
 */
export function shownSpace(get = shared) {
  try {
    const word = get(SPACE);
    if (word && typeof word.key === "string") return word.key;
  } catch {
    // No shared state yet: ask Herdr.
  }
  const folder = activeFolder();
  return folder ? normalizeFolder(folder) : "";
}

/**
 * The window's one space poller calls this on each look: writes the shown space under
 * [`SPACE`] only when it moved, which repaints every mod once. Answers whether it wrote.
 */
export function publishSpace(folder = activeFolder(), { get = shared, put = setShared } = {}) {
  const key = folder ? normalizeFolder(folder) : "";
  let held = null;
  try {
    held = get(SPACE);
  } catch {
    held = null;
  }
  if (held && held.key === key) return false;
  put(SPACE, { key, at: Date.now() });
  return true;
}

/**
 * One look at which space is shown, for a pane's existing beat (SHP-49: no timer of its
 * own): on a switch it draws the cached board and reads at once. Answers whether it switched.
 */
export function switchBeat(owner, cx, get = shared) {
  if (!owner.cache || owner.shownKey === undefined || shownSpace(get) === owner.shownKey) return false;
  syncRepo(owner);
  markSwitched(owner);
  cx.notify();
  owner.refresh(cx);
  return true;
}

/** The verbs' words for a refusal line: "Accept SHPR-3: <why>". */
const VERB_NAMES = {
  "task.accept": "Accept",
  "task.start": "Start",
  "task.retry": "Retry",
  "task.review_again": "Retry review",
  "task.stop": "Stop",
  "task.drop": "Drop",
  "task.reopen": "Reopen",
  "task.override": "Override",
  "run.sync": "Sync",
  "run.pause": "Pause",
  "run.resume": "Resume",
  "task.drop_many": "Drop",
  "ask.answer": "Answer",
  "task.resend_brief": "Resend brief",
  "need.dismiss": "Dismiss",
};

/**
 * Presses one task action through the optimistic layer (SHPR-81), the one way every
 * pane does it.
 *
 * The effect shows in every pane before `send` has been called; `send()` posts it.
 * When the service answers it is confirmed; when it refuses (or nothing answers) the
 * effect is rolled back to the true state and one plain line says why. A press on a
 * task that already has an action under way is ignored.
 *
 * `owner` is the pane (`owner.client`, `owner.cache`); answers `{ignored}`, `{ok,
 * reply, op}` or `{ok: false, error, reason, op}` where `error` is that plain line ("Accept SHPR-3: <why>") and `reason` is the why alone. The
 * caller redraws; it is never thrown.
 */
export async function press(owner, { kind, tasks, send, extra = {} }) {
  const client = owner.client;
  const folder = client?.folder ?? null;
  const board = owner.cache?.raw(folder) ?? owner.state ?? null;
  const op = optimistic.begin({ kind, tasks, board, folder, extra });
  if (op === null) return { ignored: true };
  if (owner.cache) owner.state = owner.cache.get(folder);
  owner.cx?.notify?.();
  try {
    const reply = await send();
    optimistic.confirm(op.id);
    if (owner.cache) owner.state = owner.cache.get(folder);
    return { ok: true, reply, op };
  } catch (err) {
    // One line: the service's first sentence, cut where it turns into a path or a git dump.
    const said = reason(err).split(/\s+\(|\s+\/(?:private|Users|var|tmp)/)[0].trim();
    const why = said.length > 160 ? `${said.slice(0, 157)}…` : said;
    const line = `${VERB_NAMES[kind] ?? "Action"} ${tasks[0] ?? ""}: ${why}`.replace(/\s+:/, ":");
    optimistic.fail(op.id, line);
    if (owner.cache) owner.state = owner.cache.get(folder);
    return { ok: false, error: line, reason: why, op };
  }
}

/** What a card says when no login password was set in Settings yet (SHP-124). */
export const NO_USER_KEY = "A password must be set in Settings first to answer this here.";

/** What a run-strip press says when the desktop has no key to send (the service has not written it yet). */
export const NO_DESKTOP_KEY = "This window has no key yet: restart the shprd service to press this here.";

/** The terminal the one service runs in (`hc` takes 1-32 of `a-z 0-9 - _`). */
export const SERVICE_TERMINAL = "shprd-service";

/**
 * The name of the terminal an earlier version ran one repository's service in:
 * the footer ends those (they hold a shell and nothing else once the service is
 * migrated away) the first time the one service is up.
 */
export function terminalName(folder) {
  const path = normalizeFolder(folder);
  let hash = 0x811c9dc5;
  for (let i = 0; i < path.length; i += 1) {
    hash ^= path.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  const name = (repoName(path).toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "") || "repo").slice(0, 14);
  return `sv-${name}-${hash.toString(16).padStart(8, "0")}`;
}

/** The sentence a dead service's last words give: the last line, without colour codes. */
export function lastReason(text) {
  const lines = String(text ?? "")
    .replace(/\u001b\[[0-9;?]*[A-Za-z]/g, "")
    .split("\n")
    .map((line) => line.trim())
    .filter(Boolean);
  const hit = [...lines].reverse().find((line) => /error|refus|cannot|could not|failed|not a /i.test(line));
  return (hit ?? lines.pop() ?? "").replace(/^error:\s*/i, "").slice(0, 160);
}

/** The shared key the footer publishes the shown repository's service state under. */
export const SERVICE_STATUS = "service.status";

/**
 * The shared key the chat publishes under when a message could not be sent
 * (`{folder, text}`, or `null` once one is), so the sidebar's foot says why in the
 * same plain words the chat does.
 */
export const SEND_PROBLEM = "chat.problem";

/**
 * Words for a service that is not answering, for the folder the window shows.
 *
 * The footer owns starting the service and publishes how it is going; every
 * other panel says that in one plain sentence instead of telling the person to run
 * a command. `folder` defaults to the shown space's.
 */
export function downNotice(folder = activeFolder()) {
  if (!folder) return "Open a repository's space to use shprd";
  const status = shared(SERVICE_STATUS);
  if (status?.phase === "starting") return "Starting the shprd service…";
  if (status?.phase === "reconnecting") return "Reconnecting to the shprd service…";
  if (status?.phase === "failed") {
    // The footer says why in full; every other panel only points at it.
    return "The shprd service isn't running (the reason is in the footer)";
  }
  return "The shprd service is not up yet";
}

/** How long a board read stays drawn while the service is being replaced (D23). */
export const HOLD_MS = 60_000;

/** Whether `err` is "nothing answered" (a slow read, a restart) and not the service refusing. */
export function isMiss(err) {
  return err instanceof ServiceError && err.code === "no-answer";
}

/**
 * Whether a panel may keep drawing the board it has: the service is up or being
 * reconnected (the footer says so under [`SERVICE_STATUS`] as `up`, `reconnecting` or `starting`), and what was read is
 * younger than [`HOLD_MS`]. `owner.state` is the shown board, `owner.readAt` when it was read.
 */
export function canHold(owner) {
  if (!owner.state) return false;
  const phase = shared(SERVICE_STATUS)?.phase;
  // "starting" is the footer's word for a restart in flight; the status bar calls it reconnecting too.
  if (phase !== "up" && phase !== "reconnecting" && phase !== "starting") return false;
  return Date.now() - (owner.readAt ?? 0) < HOLD_MS;
}

/**
 * What a panel does when a read misses (D2, D23): a slow read or a restart keeps its
 * client (`attach` already notices a new service by its id) and keeps drawing the
 * cached board under one quiet line, `owner.holding`; any other failure is `owner.failure`.
 * Returns true when the miss was held.
 */
export function onReadError(owner, err) {
  owner.holding = null;
  if (isMiss(err)) {
    // The client stays: `attach` reads `service.json` before the next read and swaps it
    // when the service is a new one.
    if (canHold(owner)) {
      owner.holding = "Reconnecting…";
      owner.failure = null;
      return true;
    }
    owner.failure = reason(err);
    return false;
  }
  owner.client = null;
  owner.failure = reason(err);
  return false;
}

/**
 * When no service answers at all: keeps the cached board under a quiet line while it may
 * ([`canHold`]) and returns true; else the caller throws the board away.
 */
export function onNoService(owner) {
  owner.client = null;
  if (!canHold(owner)) {
    owner.holding = null;
    return false;
  }
  owner.holding = "Reconnecting…";
  owner.failure = null;
  return true;
}

/**
 * The client a verb sends with (D2): the panel's own, or one found now. A press while the
 * panel has no client looks for the service instead of doing nothing; null when none is up.
 */
export async function ensureClient(owner) {
  if (owner.client) return owner.client;
  const cx = owner.cx;
  try {
    const next = await attach(null, cx ? { wait: (ms) => cx.sleep(ms) } : {});
    if (next.client) owner.client = next.client;
  } catch {
    // Said by the caller as the notice below.
  }
  return owner.client ?? null;
}

/**
 * Reads the bearer token, or null when there is none.
 *
 * It is trimmed: the service writes it with a trailing newline, and a header
 * with a newline in it is not the token.
 */
export async function readToken(path, read = readTextFile) {
  const text = await read(path).catch(() => null);
  if (typeof text !== "string") return null;
  const token = text.trim();
  return token === "" ? null : token;
}

/** The address a record names, as a base URL with no trailing slash. */
export function baseUrl(record) {
  return `http://127.0.0.1:${record.port}`;
}

/**
 * One JSON GET, or null on a transport failure, a non-JSON answer, or a wait
 * that ran out.
 */
async function getJson(doFetch, url, wait) {
  const call = (async () => {
    const answer = await doFetch(url);
    if (!answer || !answer.ok) return null;
    return await answer.json();
  })().catch(() => null);
  return wait ? guard(call, wait, HEALTH_WAIT) : call;
}

/**
 * `work`, or null once `wait(ms)` resolves first.
 *
 * Inside a mod `wait` is `cx.sleep`, which is the only clock a mod has
 * (`setTimeout` throws there); a test passes a real `setTimeout`. A `work` that
 * rejects later must not become an unhandled rejection, so its failure is
 * swallowed here: the call site says what to show.
 */
function guard(work, wait, ms) {
  const deadline = after(wait, ms);
  const settled = work.then(
    (value) => value,
    () => null,
  );
  return Promise.race([settled, deadline.promise.then(() => null)])
    .catch(() => null)
    .finally(() => deadline.cancel());
}

/** What a write that ran out of time says: the outcome is unknown, so the row is looked at first. */
export const WRITE_UNKNOWN = "shprd did not answer; check the row before pressing again";

/** `call`, or a [`noAnswer`] with [`WRITE_UNKNOWN`] once `wait(ms)` resolves first; a rejection passes through. */
async function boundedWrite(call, wait, ms) {
  const deadline = after(wait, ms);
  call.catch(() => {});
  try {
    const won = await Promise.race([call.then((value) => ({ value })), deadline.promise.then(() => null)]);
    if (won === null) throw noAnswer(WRITE_UNKNOWN);
    return won.value;
  } finally {
    deadline.cancel();
  }
}

/** How long the shared clock sleeps at most, so a nearer deadline is met late by this much. */
export const TICK_MS = 500;

const deadlines = new Set();
let ticking = false;
let latestWait = null;
let skew = 0;

/**
 * One deadline on the shared clock: `{promise, cancel}`.
 *
 * A mod's only clock is `cx.sleep`, and the runtime allows 1024 outstanding host
 * tasks per mod. A `cx.sleep(ms)` per guarded call left every sleep outstanding
 * until it ran out, long after its call had answered, and a busy panel reached
 * the limit in minutes ("cx.sleep(ms) exceeded the per-runtime outstanding host
 * task limit"). So all deadlines in this copy share **one** sleep at a time, of
 * at most [`TICK_MS`], that exists only while a deadline is waiting; a call that
 * answers cancels its deadline and leaves nothing behind.
 */
export function after(wait, ms) {
  latestWait = wait;
  let entry;
  const promise = new Promise((resolve) => {
    entry = { at: Date.now() + skew + ms, resolve };
  });
  deadlines.add(entry);
  tick();
  return {
    promise,
    cancel() {
      deadlines.delete(entry);
    },
  };
}

/** How many deadlines are waiting on the shared clock (for the stress test). */
export function pendingDeadlines() {
  return deadlines.size;
}

function expire(now) {
  for (const entry of [...deadlines]) {
    if (entry.at <= now) {
      deadlines.delete(entry);
      entry.resolve();
    }
  }
}

function tick() {
  if (ticking) return;
  ticking = true;
  (async () => {
    try {
      while (deadlines.size > 0) {
        const now = Date.now() + skew;
        let next = Infinity;
        for (const entry of deadlines) next = Math.min(next, entry.at);
        const nap = Math.max(10, Math.min(TICK_MS, next - now));
        const began = Date.now();
        await latestWait(nap);
        // A wait that returns has let `nap` pass, whatever the clock says (a
        // test's instant wait must still run a deadline out, not spin): the
        // shortfall is kept as skew so later deadlines see the same time.
        skew += Math.max(0, nap - (Date.now() - began));
        expire(Date.now() + skew);
      }
    } catch {
      // The copy that owned the clock is gone: nothing will wake these, so they
      // all run out now rather than hang a panel for ever.
      expire(Infinity);
    } finally {
      ticking = false;
      // A deadline added while the loop was ending still needs a clock.
      if (deadlines.size > 0) tick();
    }
  })();
}

/**
 * Runs `work` unless a run is in flight, in which case one more run is queued
 * for when it ends; any number of callers meanwhile share that one.
 *
 * A refresh started by the timer, by the change file and by a button must not
 * overlap: each one used to hold its own reads and sleeps.
 */
export function singleFlight(owner, work) {
  if (owner.__flight) {
    owner.__again = true;
    return owner.__flight;
  }
  owner.__flight = (async () => {
    try {
      do {
        owner.__again = false;
        await work();
      } while (owner.__again);
    } finally {
      owner.__flight = null;
    }
  })();
  return owner.__flight;
}

/**
 * Finds the one service: `{base, dir, record, token, health, folder}` or null
 * when none is running.
 *
 * There is one service for every repository, so there is one record to read,
 * `<state>/shprd/service.json`; `folder` is only the space the window shows, kept
 * for the [`Client`] made from the answer.
 *
 * The `id` check is the point of the handshake (Shepherdr's GitHub #635): a
 * record left behind by a service that died names a port something else may now
 * hold, and only the service that wrote the record answers its `id`. The token
 * is read *after* that check, so a squatter never receives it.
 *
 * `io` is `{read, fetch, wait, dir, folder, run}` when a caller supplies its own
 * (a test); the defaults are Herdr's `readTextFile` and the mod runtime's `fetch`.
 * `io.dir` names the state directory outright and skips the shell's answer.
 */
export async function discover(io = {}) {
  const read = io.read ?? readTextFile;
  const doFetch = io.fetch ?? fetch;
  const folder = io.folder === undefined ? activeFolder() : io.folder;
  let dir = io.dir;
  if (!dir) {
    const xdg = io.xdg ?? (await stateHome(io.run));
    dir = stateDir(home(), xdg);
  }
  const record = await readServiceRecord(serviceFile(dir), read);
  if (!record) return null;
  const base = baseUrl(record);
  const health = await getJson(doFetch, `${base}/api/health`, io.wait ?? null);
  if (!health || health.id !== record.id) return null;
  const token = await readToken(tokenFile(dir), read);
  if (!token) return null;
  return { base, dir, record, token, health, folder: folder ?? null };
}

/** The routes that are about one repository: they carry `?repo=` (see the service's `repos.rs`). */
const SCOPED = /^\/api\/(state|changes|asks|chat|terminal|action|graph|tasks|settings|coordinator|agents|ws)(\/|\?|$)/;

/** Repositories this copy has already registered, by service id and folder, so a switch back is free. */
const registered = new Map();

/**
 * One service, as a mod uses it: reads, writes and the long poll.
 *
 * A client is made from a `discover()` result and reused. When the service
 * restarts, its `id` changes and every call fails at the gate: the mod drops the
 * client and calls `discover()` again rather than holding a dead port.
 */
/** How often a repository with no running coordinator is asked to start one, at most. */
export const WAKE_EVERY_MS = 20_000;

/**
 * When each repository (by service and id) was last asked, in epoch milliseconds.
 *
 * Module state is per mod (each mod has its own copy of this file), so only the
 * window's one board reader asks ([`wakeCoordinator`] is called from `lib/feed.js`):
 * eight copies used to each send their own `POST /api/repos` (D21).
 */
const woken = new Map();

/** Forgets when repositories were asked to start their coordinator (a test's). */
export function forgetWoken() {
  woken.clear();
}

export class Client {
  /**
   * @param {{base: string, dir: string, record: object, token: string, folder?: string}} found
   *   what `discover` answered
   * @param {{fetch?: Function, wait?: Function}} [io] the runtime's own `fetch`
   *   and its "give up after" helper; a test passes its own
   */
  constructor(found, io = {}) {
    this.base = found.base;
    // The service's own directory (record and token); `dir` is where the shown
    // repository's change file is, once it is registered.
    this.serviceDir = found.dir;
    this.dir = found.repoDir ?? found.dir;
    this.repoId = found.repoId ?? null;
    this.record = found.record;
    this.folder = found.folder ?? null;
    this.token = found.token;
    this.fetch = io.fetch ?? fetch;
    this.wait = io.wait ?? null;
    /** While the window's reader is registering this folder: the promise, else null. */
    this.registering = null;
  }

  /**
   * The same service for another folder: nothing is found or checked again, only
   * which repository this client's calls name changes.
   */
  forFolder(folder, repo = null) {
    const next = Object.create(Client.prototype);
    Object.assign(next, this, {
      folder: folder ?? null,
      repoId: repo?.id ?? null,
      dir: repo?.dir ?? this.serviceDir,
      registering: null,
    });
    return next;
  }

  /**
   * `POST /api/repos`: tell the service the window shows this folder. It answers
   * at once with `{id, root, dir}`; the service prepares the repository's space and
   * coordinator in the background. It is idempotent, so a repeat is only an answer.
   */
  async register(folder = this.folder, { restore = false } = {}) {
    // `restore` brings back a space the person removed; only New space sends it.
    return this.call("POST", "/api/repos", { body: restore ? { folder, restore: true } : { folder } });
  }

  /**
   * `PUT /api/repos`: the folders of every space the window has. The service
   * serves exactly these (plus any it was started for): a repository whose space
   * was closed stops being ticked.
   */
  syncRepos(folders) {
    return this.call("PUT", "/api/repos", { body: { folders } });
  }

  /** The path with the repository this client shows named, for a repo-scoped route. */
  scoped(path) {
    const name = this.repoId ?? this.folder;
    if (!name || !SCOPED.test(path)) return path;
    return `${path}${path.includes("?") ? "&" : "?"}repo=${encodeURIComponent(name)}`;
  }

  /** The headers every call carries; a write adds `x-shprd: 1`. */
  headers(write = false) {
    const headers = { authorization: `Bearer ${this.token}` };
    if (write) {
      headers["content-type"] = "application/json";
      headers["x-shprd"] = "1";
    }
    return headers;
  }

  /**
   * This client's identity: the `id` in the `service.json` it was made from.
   *
   * [`attach`] compares it with the record on disk to notice a restart, so a
   * panel can tell "the service I was talking to" from "the service there is
   * now" without waiting for a call to fail.
   */
  id() {
    return this.record?.id ?? null;
  }

  /**
   * One call, answered as JSON (or `null` when a read ran out of time).
   *
   * A refusal is a [`ServiceError`] carrying what the service said, because the
   * person needs the words ("a transition rule refused this") and not a status
   * code. A read that ran out of time answers `null` unless `strict` is set, in
   * which case it throws [`noAnswer`]: a panel that must not paint stale asks
   * for that, because a service that went away is exactly a read that never
   * answers.
   */
  async call(method, path, { body = null, wait = READ_WAIT, strict = false, headers = null, writeWait = WRITE_WAIT } = {}) {
    const write = method !== "GET";
    const url = `${this.base}${this.scoped(path)}`;
    const init = { method, headers: { ...this.headers(write), ...(headers ?? {}) } };
    if (body !== null) init.body = JSON.stringify(body);
    const call = (async () => {
      let answer;
      let text;
      try {
        answer = await this.fetch(url, init);
        // A read that names a folder the window's reader has not registered yet (SHP-47) is
        // refused as an unknown repo until its POST answers: ask again for a moment, so the
        // pane never flashes a failure for a registration that is a few ms away.
        for (let n = 0; n < 12 && answer.status === 404 && !write && !this.repoId && this.folder; n++) {
          await new Promise((done) => setTimeout(done, 150));
          answer = await this.fetch(url, init);
        }
        // A conditional read whose version is current: nothing was sent, the
        // caller's copy stands ([`UNCHANGED`]).
        if (answer.status === 304) return UNCHANGED;
        text = await answer.text();
      } catch (err) {
        // The connection was refused or dropped (a service restarting, D32): that
        // is nothing answering, not the service refusing, so it is a
        // [`noAnswer`] — for a write, one whose outcome is unknown — and a
        // caller never undoes or reports it as a refusal.
        if (err instanceof ServiceError) throw err;
        throw noAnswer(write ? WRITE_UNKNOWN : undefined);
      }
      let parsed = null;
      if (typeof text === "string" && text.trim() !== "") {
        try {
          parsed = JSON.parse(text);
        } catch {
          parsed = null;
        }
      }
      if (!answer.ok) {
        throw new ServiceError(describe(parsed, answer.status), {
          status: answer.status,
          code: parsed?.code ?? "http",
          detail: parsed,
        });
      }
      return parsed;
    })();
    if (!this.wait) return call;
    // A write is bounded too (D3): a POST a dying service accepted and never answered would
    // freeze the control that sent it. Its refusal is kept (a rejection is the service
    // talking); only a wait that ran out is a [`noAnswer`], and the outcome is then unknown.
    if (write) return boundedWrite(call, this.wait, writeWait);
    const bounded = guard(call, this.wait, wait);
    return strict ? answered(bounded) : bounded;
  }

  /**
   * `POST /api/chat/upload?name=…`: keeps `bytes` in the service's uploads folder and
   * answers the id a chat message names in `attachments[].upload`.
   */
  async upload(name, bytes) {
    const url = `${this.base}${this.scoped(`/api/chat/upload?name=${encodeURIComponent(name)}`)}`;
    const headers = { ...this.headers(true), "content-type": "application/octet-stream" };
    let answer;
    let text;
    try {
      answer = await this.fetch(url, { method: "POST", headers, body: bytes });
      text = await answer.text();
    } catch {
      throw noAnswer(WRITE_UNKNOWN);
    }
    let parsed = null;
    try {
      parsed = JSON.parse(text);
    } catch {
      parsed = null;
    }
    if (!answer.ok) throw new ServiceError(describe(parsed, answer.status), { status: answer.status, code: parsed?.code ?? "http", detail: parsed });
    return parsed?.upload;
  }

  /**
   * `GET /api/state`: the whole board, folded now.
   *
   * A panel paints this, so it is read strictly: the answer is the board or a
   * [`noAnswer`], never `null` left to be mistaken for "nothing new" (bug 5 of
   * the M10 gate: a panel kept painting a service that had restarted).
   *
   * `since` is the `version` of the board the caller holds: when it is still the
   * service's, the answer is [`UNCHANGED`] and no body is sent (D17). Waking a
   * coordinator is the window's one reader's job (`lib/feed.js`), not every read's.
   */
  async state(since = null) {
    const path = since ? `/api/state?since=${encodeURIComponent(since)}` : "/api/state";
    return this.call("GET", path, { strict: true });
  }

  /**
   * `GET /api/live-agents`: every repository's live agents in one answer (the
   * sidebar's Agents list shows them across all spaces). `since` is the `version`
   * the caller holds: still the service's, the answer is [`UNCHANGED`], no body.
   */
  async liveAgents(since = null) {
    const path = since ? `/api/live-agents?since=${encodeURIComponent(since)}` : "/api/live-agents";
    return this.call("GET", path, { strict: true });
  }

  /**
   * A shown repository whose service lists no running coordinator is told it is
   * shown again (`POST /api/repos`, which prepares the space and starts the
   * coordinator and does nothing when one runs). The first look at a space does
   * this once; a coordinator that ended afterwards (stopped by hand, or a space
   * the window held under another layout) is the case this covers, so a space
   * never stays without one. At most once per [`WAKE_EVERY_MS`] per repository,
   * and never awaited: the board does not wait for it.
   */
  wakeCoordinator(board) {
    if (!this.folder || !Array.isArray(board?.live_agents)) return;
    if (board.live_agents.some((agent) => agent.role === "coordinator" && !agent.ended_ms)) return;
    const key = `${this.base}|${this.repoId ?? this.folder}`;
    const now = Date.now();
    if (now - (woken.get(key) ?? 0) < WAKE_EVERY_MS) return;
    woken.set(key, now);
    Promise.resolve(this.register(this.folder)).catch(() => {});
  }

  /**
   * `GET /api/graph`: where the graph's program is and the command that draws
   * the run.
   *
   * The service answers with what the binary found (`graph.dagr`, `PATH`, the
   * herdr plugin), so a mod never probes the machine itself: a mod has no
   * environment, and running `dagr check` from one would be a second answer to
   * the question the service already answered.
   */
  graph() {
    return this.call("GET", "/api/graph");
  }

  /** `GET /api/asks`: every card still waiting for the person. */
  asks() {
    return this.call("GET", "/api/asks", { strict: true });
  }

  /** `POST /api/asks/answer`: answer one card, exactly once. */
  async answerAsk(task, ask, answer) {
    // Taking a review as it is, dropping, confirming a proposal are the person's own
    // decision: the service wants the user key (read fresh, as Accept does) on every
    // card answer. With none, say where to set the password, never "enter it again".
    const headers = await this.userKeyHeader();
    try {
      return await this.call("POST", "/api/asks/answer", { body: { task, ask, answer }, headers });
    } catch (err) {
      if (headers === null && err?.code === "reauth") {
        throw new ServiceError(NO_USER_KEY, { status: err.status ?? 401, code: "no-user-key" });
      }
      throw err;
    }
  }

  /**
   * `POST /api/chat/answer`: answer the dialog a space's terminal waits on, one
   * entry of `answers` per question: `{ options: [n, …], text? }`, the choices
   * counted from 1. The service presses the keys the dialog takes.
   */
  answerQuestion(space, id, { answers = [] } = {}) {
    return this.call("POST", "/api/chat/answer", { body: { space, id, answers } });
  }

  /** `POST /api/action`: one of the person's actions on a task. */
  async action(payload) {
    // Accept and override are the person's own decision: over this token the service
    // also wants the user key Settings had it write when the login password was set
    // (`userkey.js`). It is read fresh and sent in a header, never in the body.
    // Accept and override also carry the desktop key, which needs no password.
    const headers = needsUserKey(payload?.kind) ? await acceptHeaders(this.record?.userKey || userKeyFile()) : null;
    // A spawn verb answers when the agent is up (up to a minute), so its write waits that long.
    const writeWait = optimistic.SPAWN_KINDS.has(payload?.kind) ? optimistic.SPAWN_WRITE_MS : WRITE_WAIT;
    try {
      return await this.call("POST", "/api/action", { body: payload, headers, writeWait });
    } catch (err) {
      // A refused run-strip press says what is missing in one line, never "enter your
      // password again" (the desktop has no prompt for it).
      if (headers === null && err?.code === "reauth" && String(payload?.kind ?? "").startsWith("run.") && needsUserKey(payload.kind)) {
        throw new ServiceError(NO_DESKTOP_KEY, { status: err.status ?? 401, code: "no-user-key" });
      }
      throw err;
    }
  }

  /** `POST /api/action` `need.dismiss`: take one notice or decision card off the board. */
  dismissNeed(seq) {
    return this.action({ kind: "need.dismiss", seq });
  }

  /** `POST /api/action` `task.resend_brief`: type the task's brief into its agent again. */
  resendBrief(task) {
    return this.action({ kind: "task.resend_brief", task });
  }

  /**
   * `POST /api/tasks`: add one task, as `shprd agent task add` does.
   *
   * The service names it from the title when `body.id` is left out, so a form
   * that asks for a title, a scope and an acceptance line needs nothing else;
   * `deps` (task ids it waits for) is passed through.
   */
  addTask(body) {
    return this.call("POST", "/api/tasks", { body });
  }

  /**
   * `GET /api/tasks/<id>/changes`: the task's branch against its base.
   *
   * It reads git rather than the fold, so it is slower than a snapshot read and
   * asked for the one task a card is showing, never for the board.
   */
  taskChanges(id) {
    return this.call("GET", `/api/tasks/${encodeURIComponent(id)}/changes`);
  }

  /**
   * `GET /api/agents/{id}/output`: the agent's recent screen, as text.
   *
   * It is the read-only fallback of a thread's Terminal view, for an agent whose
   * terminal the window cannot show (it has ended, or lives on another machine).
   */
  agentOutput(id, lines = 120) {
    return this.call("GET", `/api/agents/${encodeURIComponent(id)}/output?lines=${lines}`);
  }

  /**
   * `GET /api/repos`: every served repository with the number of tasks its ledger
   * holds (`tasks`). One light call tells a window which repositories are empty
   * before it has read any board, so a first visit shows "No tasks yet" or "Loading".
   */
  repos() {
    return this.call("GET", "/api/repos");
  }

  /**
   * `POST /api/repos/remove`: the person removes a space from shprd (SHP-163). The
   * service forgets the repository for good, or refuses in words when it has an
   * unfinished task or a live worker or reviewer. It wants the user key, as Accept
   * does; no file, branch or worktree is deleted.
   */
  async removeRepo(folder) {
    const headers = await this.userKeyHeader();
    try {
      return await this.call("POST", "/api/repos/remove", { body: { folder }, headers });
    } catch (err) {
      if (headers === null && err?.code === "reauth") {
        throw new ServiceError(NO_USER_KEY, { status: err.status ?? 401, code: "no-user-key" });
      }
      throw err;
    }
  }

  /** `GET /api/settings`: every key, its value and the layer it came from. */
  settings() {
    return this.call("GET", "/api/settings");
  }

  /** `PUT /api/settings`: write one key, and answer the settings as they now are. */
  async putSetting(key, value, forRepo = null, also = null) {
    const body = { key };
    if (value !== null && value !== undefined) body.value = value;
    if (forRepo) body.for_repo = forRepo;
    // More keys of the same layer, judged together with this one.
    if (also?.length) {
      body.also = also.map((more) => (more.value === null || more.value === undefined ? { key: more.key } : { key: more.key, value: more.value }));
    }
    // The merge mode and a role's permission are the person's own decision: over
    // the token the service also wants the user key (`userkey.js`).
    const needs = settingNeedsUserKey(key) || (also ?? []).some((more) => settingNeedsUserKey(more.key));
    const headers = needs ? await this.userKeyHeader() : null;
    try {
      return await this.call("PUT", "/api/settings", { body, headers });
    } catch (err) {
      // With no user key the service answers "enter your password again": say where
      // to set the password instead (as `answerAsk` does).
      if (needs && headers === null && err?.code === "reauth") {
        throw new ServiceError(NO_USER_KEY, { status: err.status ?? 401, code: "no-user-key" });
      }
      throw err;
    }
  }

  /** The user key as a header, read fresh, or null with none. */
  userKeyHeader() {
    return userKeyHeader(this.record?.userKey || userKeyFile());
  }

  /** `POST /api/tunnels/start`: over the token a public tunnel carries the user key. */
  async startTunnel(provider) {
    const headers = await this.userKeyHeader();
    return this.call("POST", "/api/tunnels/start", { body: { provider }, headers });
  }

  /**
   * `GET /api/roster`: the programs a role may run, with the models and effort
   * levels each one's catalog and harness table say it takes.
   *
   * It reads the shipped data and may ask a program for its own model listing,
   * so it can take a moment the first time; a page reads it once and keeps it.
   */
  roster() {
    return this.call("GET", "/api/roster", { wait: ROSTER_WAIT });
  }

  /**
   * `POST /api/agents`: start a program's tab, as the tab bar's "+" menu asks.
   *
   * The service opens it — a mod starts no program — and answers the tab it
   * opened: `{program, name, tab}`. The roster's `installed` is what says whether
   * a program can be asked for at all.
   */
  openAgent(program, space = null) {
    const body = space ? { program, space } : { program };
    return this.call("POST", "/api/agents", { body });
  }

  /**
   * `POST /api/coordinator/restart`: end the space's coordinator and start it
   * again from its role, in the same tab. A new program or model reaches a
   * coordinator that is running only this way.
   */
  restartCoordinator() {
    return this.call("POST", "/api/coordinator/restart", { body: {} });
  }

  /**
   * The question the coordinator's terminal waits on (`GET /api/chat`'s `question`), or
   * null: the Tasks pane shows it as a card whether or not the coordinator's tab is open.
   */
  async coordinatorQuestion() {
    const page = await this.call("GET", "/api/chat?space=coordinator");
    return page?.question ?? null;
  }

  /**
   * `POST /api/coordinator/open`: open the coordinator's chat. A running coordinator
   * whose tab was closed gets its tab back (the same tab, the same conversation),
   * one is started when none runs, and its tab is shown. It is the empty screen's
   * "Open coordinator chat" and the "+" menu's row of the same name.
   */
  openCoordinator() {
    return this.call("POST", "/api/coordinator/open", { body: {} });
  }

  /** `GET /api/prompts`: every template this machine has, without its words. */
  prompts() {
    return this.call("GET", "/api/prompts");
  }

  /** `GET /api/prompts/:id`: one role prompt's words. */
  prompt(id) {
    return this.call("GET", `/api/prompts/${encodeURIComponent(id)}`);
  }

  /** `PUT /api/prompts/:id`: the person's words over that prompt's file. */
  putPrompt(id, text) {
    return this.call("PUT", `/api/prompts/${encodeURIComponent(id)}`, {
      body: { text },
    });
  }

  /**
   * `DELETE /api/prompts/:id`: the shipped words put back over an edit.
   *
   * It is the only route that replaces the person's words, and it does so with
   * the words this build ships (`shprd prompts reset`), never with text a page
   * sends.
   */
  resetPrompt(id) {
    return this.call("DELETE", `/api/prompts/${encodeURIComponent(id)}`);
  }

  /**
   * `GET /api/changes?since=<seq>`: the events after `seq`, or `null` when the
   * wait ran out (`204`, which is not a failure: nothing happened yet).
   *
   * The wait is bounded at the service (`timeout` seconds, 30 at most) and the
   * client waits a little longer than that for the answer.
   */
  changes(since = 0, timeout = POLL_WAIT) {
    const bounded = Math.max(1, Math.min(30, Math.floor(timeout)));
    const path = `/api/changes?since=${encodeURIComponent(since)}&timeout=${bounded}`;
    return this.call("GET", path, { wait: (bounded + 5) * 1000 });
  }
}

/**
 * The service a panel should talk to now, and whether anything it kept is stale.
 *
 * A panel keeps one [`Client`] between reads, and a `shprd serve` that restarted
 * is a different service: its `id` is new, its port may be the same one, and its
 * board has moved on. Waiting for a call to fail is not enough to notice — a
 * guarded read against a dead port answers `null` and looks like nothing new
 * (the M10 gate's bug 5) — so the discovery record on disk is read before every
 * read of the board, and a record that names another `id` (or is gone) is a
 * restart.
 *
 * A window that moves to another repository's space is **not** a restart: it is
 * the same service and the same token, so the answer is the same client pointed at
 * the other repository (`restarted: true`, because what the panel kept belongs to
 * the one it left). The first visit to a repository registers it (one quick
 * `POST /api/repos`); every later visit costs nothing at all.
 *
 * `current` is the panel's client, or `null` when it has none yet. `io` is what
 * [`discover`] takes (`read`, `fetch`, `wait`, `dir`, `run`), so a test drives
 * this with a table of files and a fake fetch.
 *
 * The answer is `{client, restarted}`: `client` is `null` when no service is
 * running, `restarted` is true when the panel's old client is no longer the
 * service on disk, or no longer the repository shown, and every cache it kept must
 * be thrown away.
 */
export async function attach(current, io = {}) {
  const read = io.read ?? readTextFile;
  const make = (found) => new Client(found, { fetch: io.fetch, wait: io.wait });
  // One empty answer is not "not running": a busy service misses a health check
  // now and then, so a null is looked for once more before it is believed.
  const find = async () => (await discover(io)) ?? (await discover(io));
  const folder = io.folder === undefined ? activeFolder() : io.folder;
  if (!current) {
    const found = await find();
    return { client: found ? await shown(make(found), folder, io) : null, restarted: false };
  }
  const record = await readServiceRecord(serviceFile(current.serviceDir), read);
  if (!record || record.id !== current.id()) {
    const found = await find();
    return { client: found ? await shown(make(found), folder, io) : null, restarted: true };
  }
  if ((folder ?? null) !== (current.folder ?? null)) {
    return { client: await shown(current, folder, io), restarted: true };
  }
  if (folder && !current.repoId && !current.registering && io.register === true) {
    // The reader's registration failed or answered no id: try again on this look.
    return { client: await shown(current, folder, io), restarted: false };
  }
  if (folder && !current.repoId && !current.registering) {
    // This client named the folder before the reader had published its id: take it now.
    const entry = sharedRepo(current.id(), normalizeFolder(folder), io.get ?? shared);
    if (entry) return { client: current.forFolder(folder, entry), restarted: true };
  }
  return { client: current, restarted: false };
}

/**
 * `client` pointed at `folder`'s repository, registering it the first time this
 * copy sees it on this service. A folder that cannot be registered (not a folder)
 * is the error a panel shows.
 */
async function shown(client, folder, io = {}) {
  if (!folder) return client.forFolder(null);
  // The shown Herdr space is part of the key: a folder whose space was closed and added
  // again is a new space, and the service dropped the repository when the first one closed,
  // so it must be told again (it prepares the space's coordinator when it is shown).
  let space = "";
  try {
    space = String((spaces() ?? []).find((entry) => entry.active)?.id ?? "");
  } catch {
    space = "";
  }
  const folderKey = normalizeFolder(folder);
  if (io.register !== true) {
    // Every mod but the window's one reader (SHP-47): the repository id is read from
    // the token the reader published. Until it is there the client names the folder
    // (`?repo=<folder>`), which the service resolves once the reader has registered it;
    // `attach` upgrades the client when the token appears.
    const entry = sharedRepo(client.id(), folderKey, io.get ?? shared);
    return entry ? client.forFolder(folder, entry) : client.forFolder(folder);
  }
  const key = `${client.id()}|${folderKey}|${space}`;
  const repo = registered.get(key);
  if (repo) {
    publishRepo(client.id(), folderKey, repo, io);
    return client.forFolder(folder, repo);
  }
  // The reader's first read does not wait for this: the client names the folder now, and
  // takes the id and directory when the service answers (`registering`).
  const next = client.forFolder(folder);
  next.registering = client
    .forFolder(folder)
    .register(folder)
    .then((answer) => {
      const found = { id: answer?.id ?? null, dir: answer?.dir ?? null };
      if (found.id) {
        registered.set(key, found);
        next.repoId = found.id;
        next.dir = found.dir ?? next.dir;
        publishRepo(client.id(), folderKey, found, io);
      }
    })
    .finally(() => {
      next.registering = null;
    });
  // A failure is the reader's to see (`Client.registered`); it is never an unhandled rejection.
  next.registering.catch(() => {});
  return next;
}

/** The shared key the reader publishes the repository ids it registered under. */
export const REPOS = "board.repos";

/** The `{id, dir}` the reader published for `key` on service `sid`, or null. */
export function sharedRepo(sid, key, get = shared) {
  let value = null;
  try {
    value = get(REPOS);
  } catch {
    return null;
  }
  const entry = value && value.sid === sid ? value.repos?.[key] : null;
  return entry && typeof entry.id === "string" && entry.id !== "" ? { id: entry.id, dir: entry.dir ?? null } : null;
}

/** Publishes `repo` for `key` on `sid`, only when it moved: one write, then none. */
export function publishRepo(sid, key, repo, io = {}) {
  const get = io.get ?? shared;
  const put = io.put ?? setShared;
  const was = sharedRepo(sid, key, get);
  if (was && was.id === repo.id && was.dir === (repo.dir ?? null)) return false;
  let value = null;
  try {
    value = get(REPOS);
  } catch {
    value = null;
  }
  const repos = value && value.sid === sid ? { ...(value.repos ?? {}) } : {};
  delete repos[key];
  repos[key] = { id: repo.id, dir: repo.dir ?? null };
  for (const old of Object.keys(repos).slice(0, -32)) delete repos[old];
  put(REPOS, { sid, repos });
  return true;
}

/** Forgets which repositories were registered, so the next look registers them again. */
export function forgetRegistered() {
  registered.clear();
}

/** One sentence from a refusal body, for a toast or an inline error. */export function describe(body, status = 0) {
  if (body && typeof body === "object") {
    const message = body.message ?? body.error;
    if (typeof message === "string" && message.trim() !== "") return message.trim();
    if (typeof body.code === "string") return body.code;
  }
  if (typeof body === "string" && body.trim() !== "") return body.trim();
  return status > 0 ? `the service answered ${status}` : "the service did not answer";
}

/**
 * Whether `client` is still the service that answers its `id` at `/api/health`.
 *
 * [`attach`] reads the discovery record, which is the cheap check and catches a
 * restart that wrote a new one. This is the other half: a service killed outright
 * leaves its record behind, and the only honest answer then is whether anything
 * answers that record's `id` any more. A long poll that fails is checked with
 * this before it is retried, so a dead port is looked for again rather than
 * spun on.
 */
export async function alive(client) {
  const health = await getJson(client.fetch, `${client.base}/api/health`, client.wait);
  return Boolean(health && health.id === client.id());
}

/** One sentence for whatever a failed call threw, so a panel can show it. */
export function reason(err) {
  if (err instanceof ServiceError) return err.message;
  const text = err?.message ?? String(err ?? "");
  return text.trim() === "" ? "the service did not answer" : plainWords(text.trim());
}

/**
 * One plain sentence for what a command said. `hc` answers a failure as a JSON
 * document (`{"error":{"kind","message","hint"}}`); a person is shown its message,
 * and a program that could not be found is said as that, not as an errno.
 */
export function plainWords(text) {
  let message = String(text ?? "").trim();
  let kind = "";
  try {
    const doc = JSON.parse(message);
    if (doc?.error?.message) {
      message = String(doc.error.message);
      kind = String(doc.error.kind ?? "");
    }
  } catch {
    // not JSON: the words stand as they are.
  }
  const missing = message.match(/cannot start "([^"]+)": No such file or directory/i);
  if (missing || kind === "spawn_failed") {
    const name = missing ? missing[1] : "the program";
    return `${name} isn't installed where Herdr can find it`;
  }
  return message;
}

/** Directories a program is looked for in when the app's own PATH is minimal (a Dock launch). */
export function fallbackDirs(base) {
  const home = String(base ?? "").replace(/\/+$/, "");
  return [
    ...(home ? [`${home}/.cargo/bin`, `${home}/.local/bin`, `${home}/.bun/bin`] : []),
    "/opt/homebrew/bin",
    "/usr/local/bin",
    "/usr/bin",
    "/bin",
    "/usr/sbin",
    "/sbin",
  ];
}

/**
 * Where `shprd` is and what PATH it should run with.
 *
 * herdr-core starts a terminal's program with the PATH the core itself was
 * started under, and the app is launched from the Dock, not from a shell, so a bare
 * `shprd` is "No such file or directory" (SHPR-72). The person's own login shell is
 * asked for its PATH (the marker lines survive a banner in the rc files), the
 * fallback directories are added behind it, and `shprd` is looked for in all of
 * them. The same PATH is handed to the service so the programs it starts
 * (`claude`, `codex`, `pi`, `git`) are found the way the person's terminal finds
 * them. `{bin: null}` says nothing was found; `looked` lists where.
 */
export async function resolveShprd(run = exec, base = home()) {
  let login = "";
  let found = "";
  try {
    const shell = await run("/bin/zsh", [
      "-lic",
      'printf "\n@@PATH@@%s@@\n" "$PATH"; printf "@@BIN@@%s@@\n" "$(command -v shprd 2>/dev/null)"',
    ]);
    const out = String(shell?.stdout ?? "");
    login = out.match(/@@PATH@@(.*?)@@/)?.[1] ?? "";
    found = out.match(/@@BIN@@(.*?)@@/)?.[1] ?? "";
  } catch {
    // no login shell to ask: the fallback directories are what is left.
  }
  const dirs = [];
  for (const dir of [...login.split(":"), ...fallbackDirs(base)]) {
    if (dir.startsWith("/") && !dirs.includes(dir)) dirs.push(dir);
  }
  const executable = async (path) => {
    const probe = await run("test", ["-x", path]).catch(() => null);
    return probe?.code === 0;
  };
  let bin = null;
  if (found.startsWith("/") && (await executable(found))) bin = found;
  for (const dir of dirs) {
    if (bin) break;
    if (await executable(`${dir}/shprd`)) bin = `${dir}/shprd`;
  }
  return { bin, path: dirs.join(":"), looked: dirs };
}
