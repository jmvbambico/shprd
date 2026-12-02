// The accept grant: what Accept and Override carry so they go straight through.
//
// The person types the login password in Settings > Remote > Login password (to set
// it, change it, or unlock), and the service answers with a grant: a random secret
// that stands for "the person was here" for at most twelve hours. Accept and Override
// send it in `X-Shprd-Grant`; the bearer token on its own never lands a task (S34).
//
// Where it lives: memory only, never a file and never `shared.json`. Each mod is its
// own runtime with its own memory (the host's `sessionStorage` is per mod too), so the
// Accept popup pairs with Settings: it makes a random secret once, keeps it here, and
// hands Settings only the secret's SHA-256 (`pairing()`, through Open Settings' props).
// Settings sends that hash with the password, the service makes it a grant, and the
// popup's Accept carries the secret. Settings' own grant (from a set, change or
// unlock) lives in Settings' `sessionStorage`, gone when the desktop exits. Nothing
// here is put in a message, a toast or a log. A grant the service refused is
// forgotten at once.
//
// Shared: the source is `mods/lib/grant.js`; `bin/sync-shared` copies it into every
// mod folder as `lib/grant.js`. Edit the source, never a copy.

import { createHash, randomBytes } from "crypto";

/** The longest a grant is kept here: twelve hours, as the service caps it. */
export const GRANT_MS = 12 * 60 * 60 * 1000;

/** The `sessionStorage` key. */
const KEY = "shprd.accept-grant";

// Where no host storage exists (a test run), the module's own memory stands in.
let fallback = null;
// This runtime's pairing secret and its hash, made the first time it is asked for.
let paired = null;

/**
 * This runtime's pairing: `{ secret, hash }`. The secret stays in this module's
 * memory and is what Accept sends; only the hash ever leaves (to Settings).
 */
export function pairing() {
  if (paired === null) {
    const secret = randomBytes(32).toString("hex");
    paired = { secret, hash: createHash("sha256").update(secret).digest("hex") };
  }
  return paired;
}

/** Whether `value` is a pairing hash (64 lowercase hex). */
export function isPairHash(value) {
  return typeof value === "string" && /^[0-9a-f]{64}$/.test(value);
}

function storage() {
  try {
    return globalThis.sessionStorage ?? null;
  } catch {
    return null;
  }
}

function read() {
  const store = storage();
  if (store === null) return fallback;
  try {
    const text = store.getItem(KEY);
    return text ? JSON.parse(text) : null;
  } catch {
    return null;
  }
}

function write(value) {
  const store = storage();
  if (store === null) {
    fallback = value;
    return;
  }
  try {
    if (value === null) store.removeItem(KEY);
    else store.setItem(KEY, JSON.stringify(value));
  } catch {
    fallback = value;
  }
}

/**
 * Keeps `grant` for `expiresIn` seconds (as the service said), never past
 * [`GRANT_MS`]. Anything that is not a grant clears it.
 */
export function remember(grant, expiresIn = GRANT_MS / 1000, now = Date.now()) {
  if (typeof grant !== "string" || grant === "") {
    write(null);
    return;
  }
  const life = Math.min(GRANT_MS, Math.max(0, Number(expiresIn) || 0) * 1000);
  write({ grant, until: now + life });
}

/** The grant still within its time, or null. */
export function recall(now = Date.now()) {
  const held = read();
  if (!held || typeof held.grant !== "string") return null;
  if (now >= Number(held.until)) {
    write(null);
    return null;
  }
  return held.grant;
}

/** When the held grant ends (ms since the epoch), or null with none. */
export function unlockedUntil(now = Date.now()) {
  return recall(now) === null ? null : Number(read().until);
}

/** Drops it now (a refusal, a cleared password, or Lock). */
export function forget() {
  write(null);
}

/** Drops the pairing too (the service refused it): the next Open Settings makes a new one. */
export function forgetPairing() {
  paired = null;
}

/** The verbs that are the person's own decision, and so carry the grant over the token door. */
export function needsGrant(kind) {
  return kind === "task.accept" || kind === "task.override";
}

/** The header that carries the grant (or this runtime's paired secret), when one is held. */
export function grantHeader(now = Date.now()) {
  const grant = recall(now) ?? paired?.secret ?? null;
  return grant ? { "x-shprd-grant": grant } : null;
}
