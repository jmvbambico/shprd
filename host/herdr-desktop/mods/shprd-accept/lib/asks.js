// The needs-you cards' reading of the service: one card per open ask and per
// escalation, each with the answer it takes.
//
// Shepherdr draws question, permission, plan and secret cards inline in the
// conversation; shprd keeps the same cards in two places, because the run records
// two different things:
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `mods/chat/main.js` (the question, permission, plan and secret cards
//   in the timeline: the question, the numbered options, the free-text answer),
//   `core/asks.js` (the queue and its open/answered split)
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik
//
// An **ask** is a file a program's hook raised (`GET /api/asks`): it has choices,
// it is answered exactly once through `POST /api/asks/answer`, and the hook that
// wrote it is waiting for that answer.
//
// An **escalation** is a log line (`GET /api/state`'s `needs`): the engine stopped
// and a person has to decide. Some are plain decisions; the ones a spent review
// leaves after its answer name the verb a person still has to run (M10.0,
// `shprd_views::cards`), and this module reads that verb out of the words so a
// card can show it on its own line.
//
// A card a person answers that leaves them a verb is therefore drawn once, from
// its ask, and the escalation behind it is dropped by [`cards`]: two cards for one
// decision would offer an answer the service has already consumed.
//
// Shared: the source is `mods/lib/asks.js`; `bin/sync-shared` copies it into
// every mod folder as `lib/asks.js`. Edit the source, never a copy.

/** The words a card's heading carries: a card the person decides, or one that only tells. */
export const HEADING = {
  decision: "Needs a decision",
  notice: "Notice",
};

/** The words a card's heading carried before every card had a kind (kept for readers of old cards). */
export const KIND = {
  question: HEADING.decision,
  permission: HEADING.decision,
  plan: HEADING.decision,
  escalation: HEADING.decision,
};

/** The two sections a panel draws, in order: what can be answered, then what a person must do. */
export const SECTION = {
  ask: "Waiting for your answer",
  escalation: "Needs a decision",
};

/** Every backticked word or command in a piece of text, in order. */
export function quoted(text) {
  return [...String(text ?? "").matchAll(/`([^`]+)`/g)].map((match) => match[1].trim());
}

/**
 * The commands a card's body names, in order.
 *
 * Cards write a verb as a backticked `shprd …` command ("you answered `drop it`,
 * so run `shprd drop T1 --reason …`"), so a backticked segment that starts with
 * the binary's name is a command and everything else — a choice, an ask id — is
 * not.
 */
export function commands(text) {
  return quoted(text).filter((part) => part.split(/\s+/)[0] === "shprd");
}

/** The first command a card's body names, or null. */
export function verbOf(text) {
  return commands(text)[0] ?? null;
}

/**
 * The service action one command is, when the service has one.
 *
 * `POST /api/action` can record a task and a progress line; everything else a
 * card names — dropping a task, overriding a gate, spawning an attempt — is a
 * person's own verb on the command line, so the card shows it as words and
 * offers no button. A button that did nothing would be worse than the words.
 */
export function actionFor(command) {
  const parts = String(command ?? "").trim().split(/\s+/);
  if (parts[0] !== "shprd" || parts[1] !== "task" || parts[2] !== "status") return null;
  const task = parts[3];
  if (!task || task.startsWith("--")) return null;
  const at = parts.indexOf("--msg");
  if (at === -1 || at + 1 >= parts.length) return null;
  const msg = parts.slice(at + 1).join(" ").replace(/^["']|["']$/g, "");
  if (msg.trim() === "") return null;
  return { kind: "task.status", task, msg };
}

/**
 * Whether a card's answer may be typed as well as clicked.
 *
 * A question always takes words — that is what a question is for — and a
 * permission or a plan takes them only when it offers no choice, because a yes or
 * a no with a free-text box beside it invites an answer the hook cannot read as
 * either.
 */
export function freeText(kind, options) {
  if (kind === "question") return true;
  return (options ?? []).length === 0;
}

/** How long an ask has left, in words, or "" when it does not expire. */
export function expiry(expiresAt, now = Date.now()) {
  if (!Number.isFinite(expiresAt)) return "";
  const ms = expiresAt - now;
  if (ms <= 0) return "expired";
  if (ms < 60_000) return "under a minute left";
  const minutes = Math.floor(ms / 60_000);
  if (minutes < 60) return `${minutes}m left`;
  return `${Math.floor(minutes / 60)}h left`;
}

/** The label a button of each service action id wears (the service's own table). */
export const ACTION_LABEL = {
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

/** What a button says while its press is in flight, by action id. */
export const ACTION_BUSY = {
  review: "Opening\u2026",
  retry: "Sending back\u2026",
  retry_review: "Retrying review\u2026",
  resend_brief: "Resending\u2026",
  drop: "Dropping\u2026",
  ask_assistant: "Asking\u2026",
  reply: "Replying\u2026",
  dismiss: "Dismissing\u2026",
  reopen: "Reopening\u2026",
  override: "Overriding\u2026",
  sync: "Syncing\u2026",
  readmit: "Readmitting\u2026",
};

/** The busy word of a button that answers an ask. */
export const ANSWER_BUSY = "Sending\u2026";

/** The button word of a choice an ask offers: the choice as written. */
export function choiceLabel(option) {
  return String(option ?? "").trim();
}

/**
 * The key of an ask: cards with one key are one question. A service that sends
 * one is believed; otherwise every ask is its own question.
 */
export function askKey(ask) {
  if (typeof ask?.key === "string" && ask.key !== "") return ask.key;
  return `ask:${ask?.task ?? ""}:${String(ask?.id ?? "")}`;
}

/** The id every coordinator proposal (`shprd agent propose`) begins with. */
export const PROPOSE_PREFIX = "propose-";

/**
 * The word a proposal card's button wears: `confirm <verb> …` is Confirm and
 * `leave it` is Decline. The answer sent stays the choice as written. Any other
 * ask keeps its choice as the label.
 */
export function proposalLabel(ask, option) {
  const text = choiceLabel(option);
  if (!String(ask?.id ?? "").startsWith(PROPOSE_PREFIX)) return text;
  if (/^confirm(\s|$)/i.test(text)) return "Confirm";
  if (/^leave it$/i.test(text)) return "Decline";
  return text;
}

/** One button that answers one ask with one of its choices. */
function answerButton(ask, option) {
  const label = proposalLabel(ask, option);
  return {
    id: `answer:${ask.id}:${option}`,
    label,
    busy: ANSWER_BUSY,
    chose: label,
    kind: "answer",
    task: ask.task ?? null,
    ask: ask.id ?? null,
    answer: option,
  };
}

/** The service action a button of this id sends for `need`, or null when it is a thing the window does. */
function payloadOf(id, need) {
  switch (id) {
    case "retry":
      return need.task ? { kind: "task.retry", task: need.task } : null;
    case "retry_review":
      return need.task ? { kind: "task.review_again", task: need.task } : null;
    case "resend_brief":
      return need.task ? { kind: "task.resend_brief", task: need.task } : null;
    case "drop":
      return need.task ? { kind: "task.drop", task: need.task, reason: "dropped from its card" } : null;
    case "reopen":
      return need.task ? { kind: "task.reopen", task: need.task } : null;
    case "override":
      return need.task ? { kind: "task.override", task: need.task, reason: "overridden from its card" } : null;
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

/** One button for one action id of an escalation. */
function actionButton(id, need) {
  const label = ACTION_LABEL[id] ?? String(id);
  return {
    id: `action:${id}:${need.seq}`,
    label,
    busy: ACTION_BUSY[id] ?? "Working\u2026",
    chose: label.replace(/\u2026$/, ""),
    kind: "action",
    action: id,
    task: need.task ?? null,
    seq: need.seq,
    payload: payloadOf(id, need),
    confirm: id === "drop",
  };
}

/** One card from one open ask. */
function fromAsk(ask) {
  const options = (ask.options ?? []).map((option) => ({ label: proposalLabel(ask, option), answer: option }));
  return {
    id: `ask:${ask.task}:${ask.id}`,
    key: askKey(ask),
    from: "ask",
    task: ask.task ?? null,
    ask: ask.id ?? null,
    asks: [ask.id].filter(Boolean),
    kind: ask.kind ?? "question",
    notice: false,
    title: HEADING.decision,
    text: ask.text ?? "",
    options,
    buttons: (ask.options ?? []).map((option) => answerButton(ask, option)),
    freeText: freeText(ask.kind, ask.options),
    verb: null,
    action: null,
    actionLabel: "Run",
    default_action: null,
    ifNothing: "",
    at: Number.isFinite(ask.created_at_ms) ? ask.created_at_ms : null,
    expires: Number.isFinite(ask.expires_at_ms) ? ask.expires_at_ms : null,
  };
}

/** The word a card's buttons are answered with when they press keys in a terminal. */
export const TERMINAL_BUSY = "Answering\u2026";

/**
 * The cards for the dialog an agent's terminal waits on (`GET /api/chat`'s
 * `question`): one card per question, each with its header, the question, every
 * option with what it means (and its preview), and a box for the person's own
 * words. They are answered together through `POST /api/chat/answer`, which
 * presses the dialog's own keys, so they are cards of the chat's own space and
 * not asks of the run.
 *
 * Every card carries the dialog's id (`question`), its place (`index` of
 * `total`), whether it takes several choices (`multi`), and `last`, the card
 * that holds the Send row. A dialog of one pick-one question is `lone`: a press
 * on an option answers it at once.
 */
export function questionCards(dialog, space) {
  const questions = Array.isArray(dialog?.questions) ? dialog.questions : [];
  if (!dialog || questions.length === 0) return [];
  const task = space === "coordinator" ? null : space;
  return questions.map((question, index) => {
    const multi = question.multi_select === true;
    const header = String(question.header ?? "").trim();
    return {
      id: `terminal:${dialog.id}:${index}`,
      key: `terminal:${dialog.id}:${index}`,
      from: "terminal",
      task,
      space,
      ask: null,
      asks: [],
      question: dialog.id,
      index,
      total: questions.length,
      multi,
      last: index === questions.length - 1,
      lone: questions.length === 1 && !multi,
      kind: "question",
      notice: false,
      title: header === "" ? "Question" : header,
      text: question.question ?? "",
      options: (question.options ?? []).map((option, at) => ({
        label: choiceLabel(option.label),
        description: String(option.description ?? ""),
        preview: String(option.preview ?? ""),
        answer: at + 1,
      })),
      buttons: [],
      freeText: false,
      verb: null,
      action: null,
      actionLabel: "",
      default_action: null,
      ifNothing: "",
      at: null,
      expires: null,
    };
  });
}

/**
 * What the person has answered so far, as the body `POST /api/chat/answer`
 * takes, and which questions still lack an answer.
 *
 * `picks[i]` are question i's chosen option numbers (from 1) and `texts[i]` its
 * typed words. A pick-one question answers with its words when it has any (a
 * press on an option clears them, so the two never meet), else with its pick; a
 * pick-several one sends its ticks and its words both.
 */
export function dialogAnswers(cards, picks, texts) {
  const answers = [];
  const missing = [];
  cards.forEach((card, i) => {
    const text = String(texts?.[i] ?? "").trim();
    const chosen = [...new Set(picks?.[i] ?? [])].sort((a, b) => a - b);
    if (card.multi) {
      if (chosen.length === 0 && text === "") missing.push(i);
      answers.push({ options: chosen, ...(text === "" ? {} : { text }) });
    } else if (text !== "") {
      answers.push({ options: [], text });
    } else if (chosen.length > 0) {
      answers.push({ options: [chosen[chosen.length - 1]] });
    } else {
      missing.push(i);
      answers.push({ options: [] });
    }
  });
  return { answers, missing };
}

/** The body a spawn records when the brief never reached the agent. */
export const BRIEF_LOST = "brief not delivered";

/**
 * What a card says it will do if nobody answers, or "" when it should say nothing.
 *
 * A default that names a command (a backtick in it) is a thing the person has to do,
 * and the card has a button for that; only a plain default is worth a line.
 */
export function ifNothing(defaultAction) {
  const text = String(defaultAction ?? "").trim();
  if (text === "" || text.includes("`")) return "";
  return `If you do nothing: ${text}`;
}

/** One card from one escalation in the snapshot's `needs`. */
function fromNeed(need) {
  const command = verbOf(need.body);
  // A service that sends buttons is believed; one that does not (an old service) gets
  // the single button the card has always had.
  const classified = Array.isArray(need.actions) && need.actions.length > 0;
  const notice = need.kind === "notice";
  // A lost brief has a button: the service types it into the agent again, and the
  // card goes once that worked.
  const resend = need.body === BRIEF_LOST && need.task;
  const action = resend ? { kind: "task.resend_brief", task: need.task } : actionFor(command);
  const actionLabel = resend ? "Resend" : "Run";
  const buttons = classified
    ? need.actions.map((id) => actionButton(id, need))
    : action
      ? [{ id: `action:run:${need.seq}`, label: actionLabel, busy: "Running\u2026", chose: actionLabel, kind: "action", action: "run", task: need.task ?? null, seq: need.seq, payload: action, confirm: false }]
      : [];
  return {
    id: `need:${need.seq}`,
    key: typeof need.key === "string" && need.key !== "" ? need.key : `need:${need.seq}`,
    seq: need.seq,
    from: "escalation",
    task: need.task ?? null,
    ask: null,
    asks: [],
    kind: "escalation",
    notice,
    title: notice ? HEADING.notice : HEADING.decision,
    text: need.body ?? "",
    options: [],
    buttons,
    freeText: false,
    // A card with buttons of its own does not also print the command it would have named.
    verb: classified ? null : command,
    action,
    actionLabel,
    default_action: need.default_action ?? null,
    ifNothing: notice ? "" : ifNothing(need.default_action),
    at: null,
    expires: null,
  };
}

/** A task's escalation card also offers Readmit for each agent of the task that the run marks dry. */
function withReadmits(card, state) {
  if (card.notice || !card.task) return card;
  const task = (state?.tasks ?? []).find((t) => t?.id === card.task);
  const dry = new Set((state?.agents ?? []).filter((a) => a?.dry).map((a) => a.id));
  const seen = new Set();
  const buttons = [...card.buttons];
  for (const attempt of task?.attempts ?? []) {
    const id = attempt?.agent;
    if (!id || seen.has(id) || !dry.has(id)) continue;
    seen.add(id);
    buttons.push({
      id: `action:readmit-${id}:${card.seq}`,
      label: `Readmit ${id}`,
      busy: ACTION_BUSY.readmit,
      chose: `Readmit ${id}`,
      kind: "action",
      action: "readmit",
      task: card.task,
      seq: card.seq,
      payload: payloadOf("readmit", { agent: id }),
      confirm: false,
    });
  }
  return { ...card, buttons };
}

/**
 * A passed task's review already wrote its verdict, and the service refuses Retry review
 * then ("the reviewer already wrote its findings"): such a card does not offer it.
 */
function withoutSpentRetry(card, state) {
  if (!card.task) return card;
  const task = (state?.tasks ?? []).find((t) => t?.id === card.task);
  if (task?.status !== "passed") return card;
  return { ...card, buttons: card.buttons.filter((button) => button.action !== "retry_review") };
}

/**
 * Whether an escalation names an ask that is still open.
 *
 * A spent review's card repeats the ask id it offers ("answer the card `…`"), so
 * a card whose body names one of the open asks is the same decision as that ask —
 * and the ask is the half that can still be answered.
 */
export function namesOpenAsk(body, ids) {
  return quoted(body).some((part) => ids.has(part));
}

/** One card out of two that share a key: their buttons are the union, their words each once. */
function merge(first, next) {
  const buttons = [...first.buttons];
  for (const button of next.buttons) {
    if (!buttons.some((have) => have.label === button.label)) buttons.push(button);
  }
  const text = first.text.includes(next.text) || next.text === "" ? first.text : `${first.text}\n\n${next.text}`;
  const lead = first.from === "ask" ? first : next.from === "ask" ? next : first;
  return {
    ...first,
    from: lead.from,
    ask: first.ask ?? next.ask,
    asks: [...first.asks, ...next.asks],
    options: [...first.options, ...next.options.filter((option) => !first.options.some((have) => have.label === option.label))],
    buttons,
    text,
    notice: first.notice && next.notice,
    title: first.notice && next.notice ? HEADING.notice : HEADING.decision,
    freeText: first.freeText || next.freeText,
    ifNothing: first.ifNothing || next.ifNothing,
    default_action: first.default_action ?? next.default_action,
    verb: first.verb ?? next.verb,
    at: first.at ?? next.at,
    expires: first.expires ?? next.expires,
  };
}

/**
 * Every card the panel draws, in the order it draws them: the asks that can be
 * answered now, oldest first, then the escalations, oldest first. Cards that share
 * a key are one card (the first one's place), with the union of their buttons.
 *
 * `asks` is `GET /api/asks`, `state` is `GET /api/state`; either may be null while
 * the service has not answered yet, which is a panel with nothing to show rather
 * than a failure.
 */
export function cards(state, asks) {
  const open = (asks?.asks ?? []).map(fromAsk);
  const ids = new Set(open.map((card) => card.ask));
  // A card the coordinator settles (an operational card about the run itself,
  // `for_you: false`) is told to it as news and is drawn nowhere a person decides.
  const needs = (state?.needs ?? [])
    .filter((need) => need.for_you !== false)
    .filter((need) => !namesOpenAsk(need.body, ids))
    .map((need) => withoutSpentRetry(withReadmits(fromNeed(need), state), state));
  const out = [];
  for (const card of [...open, ...needs]) {
    const at = out.findIndex((have) => have.key === card.key);
    if (at === -1) out.push(card);
    else out[at] = merge(out[at], card);
  }
  return out;
}

/** The cards of one section, in the order [`cards`] put them. */
export function section(cards, from) {
  return (cards ?? []).filter((card) => card.from === from);
}

/** How many cards of each kind there are, for a heading or a badge. */
export function tally(cards) {
  const counted = { ask: 0, escalation: 0, total: 0 };
  for (const card of cards ?? []) {
    counted[card.from] = (counted[card.from] ?? 0) + 1;
    counted.total += 1;
  }
  return counted;
}

/**
 * The body `POST /api/asks/answer` takes for one card and one answer, or null
 * when the card cannot be answered (an escalation) or the answer is blank.
 */
export function answerBody(card, answer, ask = null) {
  const id = ask ?? card?.ask;
  if (!id || !card?.task) return null;
  const text = String(answer ?? "").trim();
  if (text === "") return null;
  return { task: card.task, ask: id, answer: text };
}

/**
 * What a card says under its words: "If you do nothing: …" for a decision whose
 * default is a plain sentence, and nothing otherwise (no grey default, no countdown).
 */
export function footer(card) {
  return card?.ifNothing ?? "";
}

/**
 * The cards that belong in one chat's timeline (Shepherdr draws a task's cards in
 * that task's thread): a task's own, or — for the coordinator's chat — the run's,
 * the ones with no task. The Asks panel is gone, so every card has to land in
 * exactly one of these.
 */
export function forSpace(list, space) {
  const wanted = space === "coordinator" ? null : space;
  return (list ?? []).filter((card) => (card.task ?? null) === wanted);
}

/**
 * The card the status bar's *Needs you* takes a person to: the oldest waiting
 * item. The service lists asks and escalations oldest first, and [`cards`] keeps
 * that order (asks, then escalations), so the first card is the oldest; a notice
 * only tells, so it is taken only when nothing else waits. Null when nothing does.
 */
export function oldestCard(state, asks = null) {
  const list = cards(state, asks ?? { asks: state?.asks ?? [] });
  return list.find((card) => !card.notice) ?? list[0] ?? null;
}

/**
 * The task whose entry the Tasks pane outlines when the *Needs you* badge or pill
 * is pressed: the oldest waiting card's task, else the first needs-you task the
 * service has no card for yet. Null when it is run-wide or nothing waits.
 */
export function needTask(state, asks = null) {
  const card = oldestCard(state, asks);
  if (card) return card.task ?? null;
  // A card the coordinator owns (`for_you: false`) is drawn nowhere a person
  // decides, so the pill must not land there: it looks for a task that is
  // really theirs. When the only need is the integration pull request (a
  // run-wide card) there is no task to outline, and the pill lands nowhere.
  return (
    (state?.tasks ?? []).find(
      (entry) => entry?.derived?.status === "needs_you" && entry?.derived?.for_you !== false,
    )?.id ?? null
  );
}
