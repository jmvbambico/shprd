// The needs-you cards' reading of the service: one card per open ask and per
// escalation, drawn in the task's chat timeline.
//
// The web's copy of the Herdr mods' `lib/asks.js`. An **ask** is a file a
// program's hook raised (`GET /api/asks`): it has choices and is answered once
// through `POST /api/asks/answer`. An **escalation** is a log line (the board's
// `needs`): the engine stopped and a person has to decide; it names the verb to
// run and offers no button.
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `mods/chat/main.js` (the question, permission and plan cards in the
//   timeline), `core/asks.js` (the queue)
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik

import type { Action, AnswerAsk, AskDto, AskKindDto, AskListDto, SnapshotDto } from "../gen";

/** The words a card's heading carries for the kind it is. */
export const KIND: Record<AskKindDto | "escalation", string> = {
  question: "Question",
  permission: "Permission",
  plan: "Plan",
  unknown: "Request",
  escalation: "Needs a decision",
};

/** One button a need's card offers: a service action the page posts through `POST /api/action`. */
export interface CardButton {
  id: string;
  label: string;
  /** The action it posts; null for a button the web has no action for (it is not drawn). */
  payload: Action | null;
  /** Whether pressing it asks first (dropping a task). */
  confirm: boolean;
  /**
   * What the page does itself when the service has no action for it: `review` opens the
   * Accept card, `reply` puts the cursor in the chat's composer (the desktop's own moves).
   */
  local?: "review" | "reply" | null;
}

/** The button moves the page makes itself (no service action behind them). */
export function localOf(id: string): "review" | "reply" | null {
  if (id === "review") {
    return "review";
  }
  return id === "reply" || id === "ask_assistant" ? "reply" : null;
}

/** The words a button of each service action id wears (the desktop's `ACTION_LABEL`). */
export const ACTION_LABEL: Record<string, string> = {
  review: "Review",
  retry: "Send back",
  retry_review: "Retry review",
  resend_brief: "Resend brief",
  drop: "Drop task\u2026",
  ask_assistant: "Ask the assistant",
  reply: "Reply",
  dismiss: "Dismiss",
  reopen: "Reopen",
  override: "Override",
  sync: "Sync",
  readmit: "Readmit",
};

/** The service action a button of this id sends for `need`, or null when it is a thing only the desktop does. */
export function payloadOf(id: string, need: { task?: string; seq: number; agent?: string }): Action | null {
  const task = need.task;
  switch (id) {
    case "retry":
      return task ? { kind: "task.retry", task } : null;
    case "retry_review":
      return task ? { kind: "task.review_again", task } : null;
    case "resend_brief":
      return task ? { kind: "task.resend_brief", task } : null;
    case "drop":
      return task ? { kind: "task.drop", task, reason: "dropped from its card" } : null;
    case "reopen":
      return task ? { kind: "task.reopen", task } : null;
    case "override":
      return task ? { kind: "task.override", task, reason: "overridden from its card" } : null;
    case "sync":
      return { kind: "run.sync" };
    case "readmit":
      return need.agent ? { kind: "agent.readmit", agent: need.agent, reason: "readmitted from its card" } : null;
    case "dismiss":
      return { kind: "need.dismiss", seq: need.seq };
    default:
      return null;
  }
}

/** One card. */
export interface Card {
  id: string;
  /** Cards with one key are one question: they are drawn as one card. */
  key: string;
  from: "ask" | "escalation";
  task: string | null;
  ask: string | null;
  kind: AskKindDto | "escalation";
  /** True for a card that only tells (`kind: "notice"`). */
  notice: boolean;
  title: string;
  text: string;
  options: { label: string; answer: string }[];
  /** The service's buttons for an escalation, each a posted action. */
  buttons: CardButton[];
  freeText: boolean;
  verb: string | null;
  default_action: string | null;
  at: number | null;
  expires: number | null;
  /** The need's sequence number, for `need.dismiss`; null for an ask. */
  seq: number | null;
}

/** Every backticked word or command in a piece of text, in order. */
export function quoted(text: unknown): string[] {
  return [...String(text ?? "").matchAll(/`([^`]+)`/g)].map((m) => (m[1] ?? "").trim());
}

/** The first `shprd …` command a card's body names, or null. */
export function verbOf(text: unknown): string | null {
  return quoted(text).find((part) => part.split(/\s+/)[0] === "shprd") ?? null;
}

/** Whether a card's answer may be typed: a question always, others only when they offer no choice. */
export function freeText(kind: AskKindDto, options: string[] | undefined): boolean {
  return kind === "question" || (options ?? []).length === 0;
}

/** The id every coordinator proposal (`shprd agent propose`) begins with. */
export const PROPOSE_PREFIX = "propose-";

/**
 * The word a proposal card's button wears: `confirm <verb> …` is Confirm and `leave it` is
 * Decline (the desktop's `proposalLabel`). The answer sent stays the choice as written; any
 * other ask keeps its choice as the label.
 */
export function proposalLabel(ask: { id?: string | null }, option: string): string {
  const text = option.trim();
  if (!String(ask.id ?? "").startsWith(PROPOSE_PREFIX)) {
    return text;
  }
  if (/^confirm(\s|$)/i.test(text)) {
    return "Confirm";
  }
  return /^leave it$/i.test(text) ? "Decline" : text;
}

/** How long an ask has left, in words, or "" when it does not expire. */
export function expiry(expiresAt: number | null | undefined, now = Date.now()): string {
  if (typeof expiresAt !== "number" || !Number.isFinite(expiresAt)) {
    return "";
  }
  const ms = expiresAt - now;
  if (ms <= 0) {
    return "expired";
  }
  if (ms < 60_000) {
    return "under a minute left";
  }
  const minutes = Math.floor(ms / 60_000);
  return minutes < 60 ? `${minutes}m left` : `${Math.floor(minutes / 60)}h left`;
}

function fromAsk(ask: AskDto): Card {
  return {
    id: `ask:${ask.task}:${ask.id}`,
    key: `ask:${ask.task}:${ask.id}`,
    from: "ask",
    task: ask.task,
    ask: ask.id,
    kind: ask.kind,
    notice: false,
    title: KIND[ask.kind] ?? KIND.question,
    text: ask.text,
    options: ask.options.map((option) => ({ label: proposalLabel(ask, option), answer: option })),
    buttons: [],
    freeText: freeText(ask.kind, ask.options),
    verb: null,
    default_action: null,
    at: Number.isFinite(ask.created_at_ms) ? ask.created_at_ms : null,
    expires: ask.expires_at_ms ?? null,
    seq: null,
  };
}

function fromNeed(need: SnapshotDto["needs"][number]): Card {
  const notice = need.kind === "notice";
  // A service that sends buttons is believed; an old one gets the command words.
  const classified = Array.isArray(need.actions) && need.actions.length > 0;
  const buttons: CardButton[] = classified
    ? need.actions.map((id) => ({
        id,
        label: ACTION_LABEL[id] ?? id,
        payload: payloadOf(id, need),
        confirm: id === "drop",
        local: localOf(id),
      }))
    : [];
  // Only a need with no actions of its own (an old service) is given Dismiss: a
  // classified card stands until the person decides it, with the buttons the service
  // chose (ND4).
  if (!classified) {
    buttons.push({ id: "dismiss", label: ACTION_LABEL.dismiss ?? "Dismiss", payload: payloadOf("dismiss", need), confirm: false, local: null });
  }
  return {
    id: `need:${need.seq}`,
    key: need.key ? need.key : `need:${need.seq}`,
    from: "escalation",
    task: need.task ?? null,
    ask: null,
    kind: "escalation",
    notice,
    title: notice ? "Notice" : KIND.escalation,
    text: need.body,
    options: [],
    buttons,
    freeText: false,
    // A card with buttons of its own does not also print the command it would have named.
    verb: classified ? null : verbOf(need.body),
    default_action: need.default_action ?? null,
    at: null,
    expires: null,
    seq: need.seq,
  };
}

/** A task's escalation card also offers Readmit for each agent of the task that the run marks dry. */
function withReadmits(card: Card, state: SnapshotDto | null): Card {
  if (card.notice || !card.task) {
    return card;
  }
  const task = (state?.tasks ?? []).find((t) => t.id === card.task);
  const dry = new Set((state?.agents ?? []).filter((a) => a.dry).map((a) => a.id));
  const seen = new Set<string>();
  const buttons = [...card.buttons];
  for (const attempt of task?.attempts ?? []) {
    const id = attempt.agent;
    if (!id || seen.has(id) || !dry.has(id)) {
      continue;
    }
    seen.add(id);
    buttons.push({
      id: `readmit:${id}`,
      label: `Readmit ${id}`,
      payload: payloadOf("readmit", { agent: id, seq: card.seq ?? 0 }),
      confirm: false,
      local: null,
    });
  }
  return { ...card, buttons };
}

/**
 * A passed task's review already wrote its verdict, and the service refuses Retry review
 * then ("the reviewer already wrote its findings"): such a card does not offer it.
 */
function withoutSpentRetry(card: Card, state: SnapshotDto | null): Card {
  if (!card.task) {
    return card;
  }
  const task = (state?.tasks ?? []).find((t) => t.id === card.task);
  if (task?.status !== "passed") {
    return card;
  }
  return { ...card, buttons: card.buttons.filter((button) => button.id !== "retry_review") };
}

/** One card out of two that share a key: their buttons are the union, their words each once. */
function merge(first: Card, next: Card): Card {
  const buttons = [...first.buttons];
  for (const button of next.buttons) {
    if (!buttons.some((have) => have.label === button.label)) {
      buttons.push(button);
    }
  }
  const text = next.text === "" || first.text.includes(next.text) ? first.text : `${first.text}\n\n${next.text}`;
  const notice = first.notice && next.notice;
  return {
    ...first,
    buttons,
    text,
    notice,
    title: notice ? "Notice" : KIND.escalation,
    verb: first.verb ?? next.verb,
    default_action: first.default_action ?? next.default_action,
    seq: first.seq ?? next.seq,
  };
}

/**
 * Every card, asks that can be answered now first (oldest first), then the
 * escalations. An escalation that names an open ask is the same decision as
 * that ask, and the ask is the half that can still be answered. A need the
 * coordinator settles itself (`for_you: false`) is told to it, not drawn as a
 * decision; cards that share a key are one card, with the union of their buttons.
 */
export function cards(state: SnapshotDto | null, asks: AskListDto | null): Card[] {
  const open = (asks?.asks ?? []).map(fromAsk);
  const ids = new Set(open.map((card) => card.ask));
  const needs = (state?.needs ?? [])
    .filter((need) => need.for_you !== false)
    .filter((need) => !quoted(need.body).some((part) => ids.has(part)))
    .map((need) => withoutSpentRetry(withReadmits(fromNeed(need), state), state));
  const out: Card[] = [];
  for (const card of [...open, ...needs]) {
    const at = out.findIndex((have) => have.key === card.key);
    const have = out[at];
    if (have) {
      out[at] = merge(have, card);
    } else {
      out.push(card);
    }
  }
  return out;
}

/** The body `POST /api/asks/answer` takes, or null when the card cannot be answered or the answer is blank. */
export function answerBody(card: Card, answer: string): AnswerAsk | null {
  if (!card.ask || !card.task) {
    return null;
  }
  const text = answer.trim();
  return text === "" ? null : { task: card.task, ask: card.ask, answer: text };
}

/** What a card says under its words: an escalation's default action, or an ask's expiry. */
export function footer(card: Card, now = Date.now()): string {
  return card.from === "escalation" ? (card.default_action ?? "") : expiry(card.expires, now);
}

/** The run-wide cards (no task): they belong in the coordinator's chat. */
export function forCoordinator(list: Card[]): Card[] {
  return list.filter((card) => card.task === null);
}

/** The cards that belong in one task's timeline. */
export function forTask(list: Card[], task: string): Card[] {
  return list.filter((card) => card.task === task);
}
