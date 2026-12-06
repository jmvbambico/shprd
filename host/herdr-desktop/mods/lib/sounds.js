// Sounds: which of Herdr's two attention sounds an event on the board asks for,
// and when it is kept quiet.
//
// Herdr plays "done" and "blocked" itself for agents that report their status;
// shprd's workers do not, so the desktop is silent unless a mod asks
// (`playSound`). The toasts mod already follows the service's events once, so it
// asks here: events and the snapshot in, the sounds to play out.
//
// - `blocked`: something became the person's (a needs-you card, an ask waiting, a
//   failed gate) or a task is ready to Accept.
// - `done`: a task landed, or its work was handed in and needs nothing from the
//   person.
//
// Kept quiet (pure rules, tested with fixtures):
// - an event is told once (`seen`), and never one at or before `floor`, the
//   sequence the board was at when the window attached or came back;
// - one sound per kind per `MIN_GAP_MS`, so several landing together are one sound;
// - not while the window is focused on that task's thread (as Herdr does);
// - not when either switch is off: shprd's `sounds.enabled` or Herdr's own.
//
// Shared: the source is `mods/lib/sounds.js`; `bin/sync-shared` copies it into
// every mod folder that imports it. Edit the source, never a copy.

import { attempt, forYou } from "./board.js";
import { canReview } from "./accept.js";
import { newsItems } from "./toasts.js";
import { isOver } from "./tokens.js";

/** The least time between two sounds of one kind, ms. */
export const MIN_GAP_MS = 5000;
/** How many told events the gate remembers. */
export const SEEN_KEPT = 500;

/** The events that can mean a task's work was handed in. */
const HANDIN = new Set(["reported", "gate_passed", "review_skipped", "task_pr_opened"]);

/**
 * The sounds a batch of events asks for, before any quiet rule: `[{ key, kind,
 * task, seq }]`, where `key` names the thing told (so one hand-in told by three
 * events is one sound).
 */
export function wanted(events, state) {
  const out = [];
  const news = new Map(newsItems(events, state).map((item) => [item.id, item]));
  for (const change of events ?? []) {
    const seq = Number(change?.seq);
    if (!Number.isFinite(seq)) continue;
    const task = String(change?.task ?? "");
    const item = news.get(`ev:${change.seq}`);
    if (item) {
      // A needs-you card or a failed gate is the person's; a landing is done.
      const kind = item.level === "success" ? "done" : "blocked";
      out.push({ key: `ev:${seq}`, kind, task, seq });
      continue;
    }
    if (!HANDIN.has(change?.kind) || !task) continue;
    const row = (state?.tasks ?? []).find((entry) => entry?.id === task);
    const latest = attempt(row);
    if (!row || isOver(row) || latest?.report?.status !== "completed") continue;
    const key = `handin:${task}:${latest.n ?? (row.attempts ?? []).length}`;
    if (canReview(row)) out.push({ key, kind: "blocked", task, seq });
    else if (!forYou(row)) out.push({ key, kind: "done", task, seq });
  }
  return out;
}

/** A gate that decides, event by event, which sounds really play. */
export function createGate({ gap = MIN_GAP_MS } = {}) {
  return {
    gap,
    floor: 0,
    seen: new Set(),
    last: { done: -Infinity, blocked: -Infinity },
  };
}

/** Raises the floor: events up to `seq` are history, never a sound. */
export function arm(gate, seq) {
  if (Number.isInteger(seq) && seq > gate.floor) gate.floor = seq;
}

/**
 * The kinds to play for `asks` (from [`wanted`]): at most one per kind.
 * `ctx` is `{ now, on, focusedTask }`; `on` is false when either switch is off.
 * A told event is marked seen even when it is kept quiet, so it never sounds late.
 */
export function take(gate, asks, ctx) {
  const play = [];
  for (const ask of asks) {
    if (ask.seq <= gate.floor || gate.seen.has(ask.key)) continue;
    gate.seen.add(ask.key);
    if (gate.seen.size > SEEN_KEPT) gate.seen.delete(gate.seen.values().next().value);
    if (!ctx.on) continue;
    if (ctx.focusedTask && ctx.focusedTask === ask.task) continue;
    if (ctx.now - gate.last[ask.kind] < gate.gap) continue;
    gate.last[ask.kind] = ctx.now;
    play.push(ask.kind);
  }
  return play;
}

/** Whether Herdr's own settings leave sounds on (they are on unless `sounds.enabled` is false). */
export function herdrSoundsOn(settings) {
  return settings?.sounds?.enabled !== false;
}

/** Whether a `/api/settings` document leaves shprd's sounds on (on unless the row says false). */
export function shprdSoundsOn(document) {
  const row = (document?.values ?? []).find((entry) => entry?.key === "sounds.enabled");
  return row?.value !== false;
}

/**
 * The task whose thread the window is looking at, or "": the window is active and
 * visible and the selected space is that task's. `window` is Herdr's `window()`,
 * `tasks` is `spaceIndex(spaces()).tasks`.
 */
export function focusedTask(window, tasks) {
  if (!window || window.active === false || window.visible === false) return "";
  for (const [id, space] of tasks ?? []) if (space?.active) return id;
  return "";
}
