// Reading the board: the web's copy of the Herdr mods' `lib/board.js` and
// `lib/tokens.js`.
//
// The service folds the ledger and derives each task's word itself, so the web
// never decides what a task is doing: it shows `derived.status`, `derived.need`
// and `derived.reason` as they arrive. These functions are the same rules the
// Tasks panel on the desktop follows, so a row, the CLI's `status` and the
// phone never disagree.
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `core/tasks.js` (the row's second line), `mods/tasks/main.js`
//   (`STATUS`, the grouping order, the filter row, the search)
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik

import { STATUS_TABLE, type StatusGlyph, type StatusTone } from "../gen/statusTable";
import { PROPOSE_PREFIX, proposalLabel } from "./asks";
import type { AskDto, AttemptDto, DerivedStatusDto, IntegrationPrDto, NeedKindDto, NeedsYouDto, ReviewDto, SnapshotDto, TaskDto, TaskModeDto } from "../gen";

/** The tone a status is drawn in. */
export type Tone = StatusTone | "red";

/** The shape of the glyph that sits beside a task's word. */
export type Glyph = StatusGlyph;

/**
 * The eight words, each with its tone and glyph: the one table generated from
 * `shprd-views` (`gen/statusTable.ts`), the same the desktop reads.
 */
export const STATUS: Record<DerivedStatusDto, { word: string; tone: Tone; glyph: Glyph }> = {
  ...STATUS_TABLE,
  // A status a newer service added.
  unknown: { word: "Newer status", tone: "dim", glyph: "ring" },
};

/** The eight, in the order a list groups them. */
export const STATUS_ORDER: DerivedStatusDto[] = [
  "needs_you",
  "ready",
  "working",
  "merging",
  "queued",
  "scheduled",
  "to_do",
  "done",
];

/** Why a task reads *Needs you*, by the API's `derived.need`. */
export const NEED: Record<NeedKindDto, string> = {
  attention: "Only you can settle this",
  asks: "Asks you something",
  reply: "Waits for your reply",
  stopped: "Agent stopped",
  provider: "Its provider cut it off",
  unknown: "Needs you (newer service)",
};

/** A task reference as a person reads it, capped so a row keeps its second line. */
export function ref(id: string | null | undefined, max = 14): string {
  const text = String(id ?? "");
  return text.length > max ? `${text.slice(0, max - 1)}…` : text;
}

/** Whether a search names the integration pull-request row (its words, base or branch). */
/** What the pull request carries, as one line: tasks landed, reviews, overrides, checks. */
export function prSummary(pr: IntegrationPrDto): string {
  const sum = pr.summary;
  const n = pr.landed;
  const parts = [`${n} ${n === 1 ? "task" : "tasks"} landed on ${pr.branch}`];
  if (sum) {
    parts.push(`${sum.reviewed} of ${sum.tasks.length} reviewed`);
    parts.push(sum.overrides === 0 ? "no overrides" : `${sum.overrides} ${sum.overrides === 1 ? "override" : "overrides"}`);
    parts.push(sum.checks_passed && pr.head ? `checks passed at ${pr.head.slice(0, 7)}` : "checks not confirmed");
  } else if (pr.head) {
    parts.push(`checked at ${pr.head.slice(0, 7)}`);
  }
  return parts.join(" · ");
}

/** Said under Approve & merge: what happens on a pull request the person opened themselves. */
export const APPROVE_NOTE =
  "Approves with your GitHub sign-in, then merges. If you opened this pull request yourself, GitHub allows no review, so it merges without one, as an admin if GitHub's rules require it.";

export function prFound(pr: IntegrationPrDto, query: string): boolean {
  return matches(query, "Review the pull request into", pr.base, pr.branch);
}

/** One status, or `to_do` for a word this build does not know. */
export function look(task: TaskDto | null | undefined): { word: string; tone: Tone; glyph: Glyph } {
  const word = task?.derived?.status;
  return (word !== undefined && STATUS[word]) || STATUS.to_do;
}

/** How many characters a row's second line may hold. */
export const LINE_MAX = 40;

/** How many characters the engine's "Waiting: …" line may hold. */
export const WAITING_MAX = 120;

/** Cuts `text` to `max` characters, ending in an ellipsis when it was cut. */
export function cut(text: unknown, max = LINE_MAX): string {
  const value = String(text ?? "").trim();
  return value.length > max ? `${value.slice(0, max - 1)}…` : value;
}

/**
 * A task's second line: the card's own reason, then why it needs the person,
 * then the agent's last progress line, then its title.
 */
export function secondLine(task: TaskDto | null | undefined): string {
  const derived = task?.derived;
  // A done task says it is done: its report's summary, else the word. Never what
  // its agent last said, which was true only while it worked.
  if (derived?.status === "done") {
    return doneLine(task);
  }
  const said = derived?.reason ?? (derived?.need ? NEED[derived.need] : null);
  if (said) {
    return cut(said);
  }
  // A task that handed in is past its agent's progress line: that line is the
  // last thing the worker said while working, and stale once a reviewer runs.
  const handed = handedInLine(task);
  if (handed) {
    return handed;
  }
  const line = task?.last_status?.message;
  if (line) {
    // The engine's own "Waiting: <why>" line keeps the room it was written with.
    return cut(line, line.startsWith("Waiting: ") ? WAITING_MAX : LINE_MAX);
  }
  return cut(task?.title ?? "");
}

/** The second line of a done task: its latest report's summary, else "Done". */
export function doneLine(task: TaskDto | null | undefined): string {
  const summaries = (task?.attempts ?? [])
    .map((a) => a.report?.summary ?? "")
    .filter((text) => text.trim() !== "");
  const last = summaries[summaries.length - 1];
  return last ? cut(last.replace(/\s+/g, " ")) : "Done";
}

/**
 * What a task that handed its work in is waiting on, in a word: its review, its
 * gates or the person. Null for a task still being worked on.
 */
export function handedInLine(task: TaskDto | null | undefined): string | null {
  if (task?.status === "passed") {
    return "Reviewed";
  }
  if (task?.status !== "reported") {
    return null;
  }
  const latest = (task.attempts ?? [])[task.attempts.length - 1];
  const reviewed = (latest?.gates ?? []).some((gate) => gate.gate === "review");
  return (latest?.reviews ?? []).length > 0 && !reviewed ? "In review" : "Running its gates";
}

/** The percent an agent reported while it worked; null once it handed in, so a stale one is not drawn. */
export function progressOf(task: TaskDto | null | undefined): number | undefined {
  return handedInLine(task) === null && task?.derived?.status !== "done" ? task?.last_status?.progress : undefined;
}

/** Whether a task still wants drawing: a dropped task is history. */
export function isLive(task: TaskDto | null | undefined): boolean {
  return task?.status !== "dropped";
}

/**
 * Whether a task's need is the person's: theirs unless the service says the
 * coordinator settles it itself (`for_you: false`). A payload without the field is
 * an old service's: mine. The one rule the badge, For you, the side panel and the
 * toasts share (the desktop's `forYou`).
 */
export function isMine(task: TaskDto | null | undefined): boolean {
  return task?.derived?.for_you !== false;
}

/** The counts a badge shows, over the live tasks. */
export function counts(state: SnapshotDto | null): { needs: number; ready: number; total: number } {
  const tally = { needs: 0, ready: 0, total: 0 };
  for (const task of state?.tasks ?? []) {
    if (!isLive(task)) {
      continue;
    }
    tally.total += 1;
    if (task.derived.status === "ready") {
      tally.ready += 1;
    }
  }
  tally.needs = needsYou(state).count;
  return tally;
}

/**
 * The person's needs list and its count: the service's `needs_you`, so the badge and
 * the list are one thing. An old service sends none; then it is counted here by the
 * rule it uses (the person's needs-you tasks, the pull request, run-wide decisions).
 */
export function needsYou(state: SnapshotDto | null): NeedsYouDto {
  if (state?.needs_you) {
    return state.needs_you;
  }
  const items: NeedsYouDto["items"] = [];
  if (state?.integration_pr) {
    items.push({ kind: "integration_pr", key: "", text: `Review the pull request into ${state.integration_pr.base}` });
  }
  for (const task of state?.tasks ?? []) {
    if (!isLive(task)) {
      continue;
    }
    if (task.derived.status === "needs_you" && isMine(task)) {
      items.push({ kind: "task", task: task.id, key: "", text: task.derived.reason ?? task.title });
    } else if (task.derived.status === "ready") {
      items.push({ kind: "ready", task: task.id, key: "", text: task.derived.reason ?? task.title });
    }
  }
  const seen = new Set<string>();
  for (const need of state?.needs ?? []) {
    const key = need.key ? need.key : `need:${need.seq}`;
    if (need.task || need.for_you === false || need.kind === "notice" || seen.has(key)) {
      continue;
    }
    seen.add(key);
    items.push({ kind: "run_wide", key, text: need.body.split("\n")[0] ?? "" });
  }
  return { count: items.filter((item) => item.kind !== "ready").length, items };
}

/** How long an open task may sit untouched before the board calls it old (3 hours). */
export const STALE_MS = 3 * 60 * 60 * 1000;

/** Words of an open, waiting task: not started, so it can be an old leftover. */
const WAITING_WORDS: string[] = ["to_do", "scheduled", "queued"];

/**
 * The ids of the old leftovers: not-started tasks untouched for [`STALE_MS`],
 * plus a not-started task that waits on one of them. A task with an open ask is
 * never old: the person owes it an answer. Same rule as the desktop's `staleIds`.
 */
export function staleIds(state: SnapshotDto | null, now = Date.now()): Set<string> {
  const tasks = (state?.tasks ?? []).filter(isLive);
  const stale = new Set<string>();
  const asking = new Set((state?.asks ?? []).map((ask) => ask.task));
  for (const task of tasks) {
    const touched = task.touched_at_ms;
    if (asking.has(task.id) || !Number.isFinite(touched) || touched <= 0) {
      continue;
    }
    if (WAITING_WORDS.includes(task.derived.status) && now - touched >= STALE_MS) {
      stale.add(task.id);
    }
  }
  let grew = true;
  while (grew) {
    grew = false;
    for (const task of tasks) {
      if (stale.has(task.id) || !WAITING_WORDS.includes(task.derived.status)) {
        continue;
      }
      if ((task.deps ?? []).some((dep) => stale.has(dep))) {
        stale.add(task.id);
        grew = true;
      }
    }
  }
  return stale;
}

/** Newest first: a task added later sorts before one added earlier. */
export function newestFirst(a: TaskDto, b: TaskDto): number {
  return (b.added_at_ms ?? 0) - (a.added_at_ms ?? 0);
}

/** Done rows a group shows before "Show N more". */
export const DONE_SHOWN = 5;

/** The words a filter chip may name besides "all". */
export const FILTER_PRIMARY: DerivedStatusDto[] = ["needs_you", "working", "ready"];

/** Whether every word of `query` is somewhere in one of `fields` (case-blind, any order). */
export function matches(query: string, ...fields: unknown[]): boolean {
  const words = String(query ?? "")
    .toLowerCase()
    .split(/\s+/)
    .filter((w) => w !== "");
  if (words.length === 0) {
    return true;
  }
  const hay = fields
    .filter((f) => f !== null && f !== undefined)
    .map((f) => String(f).toLowerCase())
    .join("\n");
  return words.every((w) => hay.includes(w));
}

/** Whether the search finds `task`: id, title, second line, status word, PR number. */
export function found(task: TaskDto, query: string): boolean {
  const word = STATUS[task.derived.status]?.word ?? null;
  const pr = task.pr?.number ? `#${task.pr.number}` : null;
  return matches(query, task.id, task.title, secondLine(task), word, pr);
}

/** One chip of the filter row. */
export interface Chip {
  key: DerivedStatusDto;
  word: string;
  count: number;
}

/** The live tasks per word, in list order, leaving out words nobody is in. */
export function statusCounts(state: SnapshotDto | null): Chip[] {
  const by = new Map<DerivedStatusDto, number>(STATUS_ORDER.map((w) => [w, 0]));
  for (const task of state?.tasks ?? []) {
    if (isLive(task) && by.has(task.derived.status)) {
      by.set(task.derived.status, (by.get(task.derived.status) ?? 0) + 1);
    }
  }
  return STATUS_ORDER.filter((w) => (by.get(w) ?? 0) > 0).map((w) => ({
    key: w,
    word: STATUS[w].word,
    count: by.get(w) ?? 0,
  }));
}

/** The chips drawn (Needs you, Working, Ready, when they have rows) and the ones under "More". */
export function filterChips(state: SnapshotDto | null): { primary: Chip[]; more: Chip[] } {
  const rows = statusCounts(state);
  return {
    primary: FILTER_PRIMARY.map((k) => rows.find((r) => r.key === k)).filter(
      (r): r is Chip => r !== undefined,
    ),
    more: rows.filter((r) => !FILTER_PRIMARY.includes(r.key)),
  };
}

/** One folding group of the list. */
export interface Group {
  key: string;
  label: string;
  top: boolean;
  tasks: TaskDto[];
  count: number;
  shut: boolean;
  cut: number;
  more: boolean;
  flat?: boolean;
  /** The integration pull request, drawn as the last row of "For you". */
  integration?: IntegrationPrDto;
  /** The run-wide needs (no task), drawn as rows of "For you": each opens the coordinator's chat. */
  runWide?: { key: string; text: string; sub: string }[];
}

/**
 * The words under a run-wide row: the need's own second line, else what the
 * coordinator does by default. The key is `needsYou`'s (`need:<seq>` when none).
 */
function runWideSub(state: SnapshotDto | null, key: string): string {
  const need = (state?.needs ?? []).find((n) => (n.key ? n.key : `need:${n.seq}`) === key);
  if (!need) {
    return "";
  }
  const rest = need.body.split("\n").slice(1).join(" ").trim();
  return rest !== "" ? rest : need.default_action;
}

/** What the list takes besides the board. */
export interface ListOptions {
  query?: string;
  filter?: string;
  shut?: ReadonlySet<string>;
  doneOpen?: boolean;
  allDone?: boolean;
  /** Whether the folded "Older" group is open. */
  olderOpen?: boolean;
  /** The clock, for what counts as old. */
  now?: number;
}

/**
 * What the Tasks list draws.
 *
 * - `all`: "For you" first (needs you, then Ready), then each other word in
 *   order; Done is one line ("N done") until `doneOpen`.
 * - a status word: that word's tasks, flat, under no heading.
 * - a query: every finding, Done included, none folded.
 */
export function listView(
  state: SnapshotDto | null,
  { query = "", filter = "all", shut = new Set<string>(), doneOpen = false, allDone = false, olderOpen = false, now = Date.now() }: ListOptions = {},
): { groups: Group[]; doneLine: { count: number; label: string } | null } {
  const searching = query.trim() !== "";
  const live = (state?.tasks ?? []).filter(isLive).filter((t) => !searching || found(t, query));
  const word = (t: TaskDto) => t.derived.status;
  // Newest first inside a word, so what was just added is on top.
  const newest = (list: TaskDto[]) => [...list].sort(newestFirst);
  const make = (key: string, label: string, tasks: TaskDto[], flat = false): Group => {
    const done = key === "done";
    const all = searching || allDone;
    const hidden = done && !all && tasks.length > DONE_SHOWN ? tasks.length - DONE_SHOWN : 0;
    return {
      key,
      label,
      top: key === "you",
      count: tasks.length,
      shut: !searching && (key === "older" ? !olderOpen : shut.has(key)),
      cut: hidden,
      more: done && tasks.length > DONE_SHOWN,
      tasks: hidden > 0 ? tasks.slice(0, tasks.length - hidden) : tasks,
      ...(flat ? { flat: true } : {}),
    };
  };
  if (filter !== "all" && filter in STATUS) {
    const tasks = newest(live.filter((t) => word(t) === filter));
    return {
      groups: tasks.length === 0 ? [] : [make(`flat-${filter}`, STATUS[filter as DerivedStatusDto].word, tasks, true)],
      doneLine: null,
    };
  }
  const groups: Group[] = [];
  const mine = isMine;
  // Old leftovers leave the groups for one folded "Older" group at the bottom; a
  // search still finds them in place.
  const old = searching ? new Set<string>() : staleIds(state, now);
  const rest = live.filter((t) => !old.has(t.id));
  const you = newest([
    ...rest.filter((t) => word(t) === "needs_you" && mine(t)),
    ...rest.filter((t) => word(t) === "ready"),
  ]);
  const pr = state?.integration_pr && (!searching || prFound(state.integration_pr, query)) ? state.integration_pr : null;
  const runWide = needsYou(state)
    .items.filter((item) => item.kind === "run_wide")
    .filter((item) => !searching || item.text.toLowerCase().includes(query.trim().toLowerCase()))
    .map((item) => ({ key: item.key, text: item.text, sub: runWideSub(state, item.key) }));
  if (you.length > 0 || pr || runWide.length > 0) {
    const group = make("you", "For you", you);
    if (runWide.length > 0) {
      group.runWide = runWide;
      group.count += runWide.length;
    }
    if (pr) {
      group.integration = pr;
      group.count += 1;
    }
    groups.push(group);
  }
  // What the coordinator settles itself stays visible, under its own heading.
  const theirs = newest(rest.filter((t) => word(t) === "needs_you" && !mine(t)));
  if (theirs.length > 0) {
    groups.push(make("coordinator", "With the coordinator", theirs));
  }
  let doneLine: { count: number; label: string } | null = null;
  // A word this build does not know (a newer service) reads as To do rather than
  // sitting in no group at all.
  const known = (t: TaskDto): DerivedStatusDto => (t.derived.status in STATUS ? t.derived.status : "to_do");
  for (const w of STATUS_ORDER) {
    if (w === "needs_you" || w === "ready") {
      continue;
    }
    const tasks = newest(rest.filter((t) => known(t) === w));
    if (tasks.length === 0) {
      continue;
    }
    if (w === "done" && !searching && !doneOpen) {
      doneLine = { count: tasks.length, label: `${tasks.length} done` };
      continue;
    }
    groups.push(make(w, STATUS[w].word, tasks));
  }
  const older = newest(live.filter((t) => old.has(t.id)));
  if (older.length > 0) {
    groups.push(make("older", "Older", older));
  }
  return { groups, doneLine };
}

/** The task a selection names, from the board it is read from (null once it left). */
export function taskById(state: SnapshotDto | null, id: string | null | undefined): TaskDto | null {
  if (!id) {
    return null;
  }
  return (state?.tasks ?? []).find((task) => task.id === id) ?? null;
}

/** The newest attempt of a task, when it has one. */
export function attempt(task: TaskDto | null | undefined): AttemptDto | null {
  const attempts = task?.attempts ?? [];
  return attempts.length === 0 ? null : (attempts[attempts.length - 1] ?? null);
}

/** A task's latest review, when one was dispatched. */
export function review(task: TaskDto | null | undefined): ReviewDto | null {
  const reviews = attempt(task)?.reviews ?? [];
  return reviews.length === 0 ? null : (reviews[reviews.length - 1] ?? null);
}

/** The one act a row offers. `action` is null for Review, which opens the Accept card. */
export interface RowAct {
  id: "review" | "start" | "retry" | "stop" | "drop" | "reopen" | "answer";
  label: string;
  action: "task.start" | "task.retry" | "task.reopen" | "task.stop" | null;
  /** For `answer`: the proposal ask it answers, and the choice it sends. */
  ask?: string;
  answer?: string;
}

/**
 * The open coordinator proposal (`shprd agent propose`) on a task, or null. A proposal is a
 * decision whatever state its task is in (queued, waiting, stuck), so a row reads it first.
 */
export function openProposal(asks: readonly AskDto[] | null | undefined, task: Pick<TaskDto, "id">): AskDto | null {
  return (
    (asks ?? []).find((ask) => ask.task === task.id && ask.id.startsWith(PROPOSE_PREFIX) && ask.options.length > 0) ?? null
  );
}

/** The word on a review button, on a row and in the thread head alike (the desktop's `rowVerb`). */
export function rowVerb(task: TaskDto): "Review" | "Reopen" | "Override" {
  // The service decides it once (`row_action`); no row offers an Accept.
  if (task.row_action === "reopen") return "Reopen";
  if (task.row_action === "override") return "Override";
  return "Review";
}

/**
 * The one act a row offers — or nothing. A verb is offered only where the
 * engine's rules would accept it.
 */
export function rowActions(task: TaskDto | null | undefined, asks?: readonly AskDto[] | null): RowAct[] {
  if (!task || !isLive(task)) {
    return [];
  }
  // A coordinator's proposal on the task, in any state: its Confirm and Decline are the
  // row's acts, so the person decides it where they read it.
  const proposal = openProposal(asks, task);
  if (proposal) {
    return proposal.options.map((option) => ({
      id: "answer",
      label: proposalLabel(proposal, option),
      action: null,
      ask: proposal.id,
      answer: option,
    }));
  }
  const word = task.derived.status;
  const status = task.status;
  // A task that is stuck (stopped, failed, waiting on the person) can be given
  // up from its row. Drop needs a reason, so it opens the card's Drop step.
  const drop: RowAct[] =
    status === "failed" || word === "needs_you" ? [{ id: "drop", label: "Drop", action: null }] : [];
  const handedIn = status === "passed" || status === "reported";
  // Review only where the row reads Ready, or needs the person about a hand-in:
  // a task the engine is landing (merging) or still gating has nothing to review.
  // A Ready row whose landing is withheld says why in its line and offers what works
  // instead: Reopen (a send-back for a failed task) and Drop, never a button that is refused.
  if (word === "ready" && typeof task.accept_blocked === "string" && task.accept_blocked !== "") {
    return [
      { id: "reopen", label: "Reopen", action: status === "failed" ? "task.retry" : "task.reopen" },
      { id: "drop", label: "Drop", action: null },
    ];
  }
  if (word === "ready" || (handedIn && word === "needs_you")) {
    return [{ id: "review", label: rowVerb(task), action: null }, ...(word === "needs_you" ? drop : [])];
  }
  if (handedIn) {
    return [];
  }
  if (status === "queued" && (word === "to_do" || word === "scheduled")) {
    return [{ id: "start", label: "Start", action: "task.start" }];
  }
  if (status === "failed") {
    return [{ id: "retry", label: "Retry", action: "task.retry" }, ...drop];
  }
  if (status === "working" && word === "working") {
    return [{ id: "stop", label: "Stop", action: "task.stop" }];
  }
  return drop;
}

/** The word a research or chat task wears on the board; null for a code task. */
export function modeLabel(task: Pick<TaskDto, "mode"> | null | undefined): string | null {
  switch (task?.mode) {
    case "research":
      return "Research";
    case "chat":
      return "Chat";
    default:
      return null;
  }
}

/** What the add-task form says about its fields. */
export interface NewTaskCheck {
  title: string;
  scope: string[];
  acceptance: string[];
  deps: string[];
  why: string;
  ready: boolean;
}

/**
 * The add-task form's reading of its fields: a title, the paths it may change
 * (comma separated) and what must be true when it is done (semicolon separated).
 */
export function newTask(
  body: { title?: string; scope?: string; acceptance?: string; deps?: string; mode?: TaskModeDto },
  known: readonly string[] | null = null,
): NewTaskCheck {
  const title = String(body.title ?? "").trim();
  const split = (text: string | undefined, sep: string) =>
    String(text ?? "")
      .split(sep)
      .map((part) => part.trim())
      .filter((part) => part !== "");
  const scope = split(body.scope, ",");
  const acceptance = split(body.acceptance, ";");
  const deps = [...new Set(String(body.deps ?? "").split(/[\s,]+/).filter((id) => id !== ""))];
  const unknown = known === null ? [] : deps.filter((id) => !known.includes(id));
  const why =
    title === ""
      ? "A task needs a title"
      : scope.length === 0 && (body.mode ?? "code") === "code"
        ? "Name the folder or path it may change"
        : acceptance.length === 0
          ? "Say what must be true when it is done"
          : unknown.length > 0
            ? `No task named ${unknown.join(", ")} to wait for`
            : "";
  return { title, scope, acceptance, deps, why, ready: why === "" };
}

/** How long ago `at` was: `just now`, `4m ago`, `2h ago`. */
export function since(at: number, now = Date.now()): string {
  const ms = Number.isFinite(at) ? now - at : 0;
  if (ms < 45_000) {
    return "just now";
  }
  const minutes = Math.floor(ms / 60_000);
  if (minutes < 60) {
    return `${minutes}m ago`;
  }
  const hours = Math.floor(minutes / 60);
  if (hours < 24) {
    return `${hours}h ago`;
  }
  return `${Math.floor(hours / 24)}d ago`;
}
