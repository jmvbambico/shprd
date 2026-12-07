// The model menu's rules: what the Agents page's one "<Model> · <Effort>" button
// opens, and what picking in it writes.
//
// A port of the Herdr desktop's `mods/lib/settings.js` (the model-menu section),
// which is adapted from Shepherdr's model menu, so the window and the web agree.
// The one difference from Shepherdr is the person's own: its program tabs are a
// fixed Claude/Codex pair, and these are the programs the roster says are
// installed on this machine (`ProgramDto.installed`). An undetected program has no
// tab.
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `mods/chat-models/main.js` (the menu), `core/settings.js`
//   (`modelLabel`, `chooseModel`)
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik

import type { RosterDto, SettingsDto, SnapshotDto } from "../gen";
import { effortLevels, programOf } from "./model";

/** The words for an effort level, as Shepherdr's menu spells them. */
export const LEVEL_WORDS: Record<string, string> = {
  off: "Off",
  none: "None",
  minimal: "Minimal",
  low: "Low",
  medium: "Medium",
  high: "High",
  xhigh: "Extra high",
  max: "Max",
  ultra: "Ultra",
};

/** One effort level in words. */
export function levelWord(level: string): string {
  return LEVEL_WORDS[level] ?? level;
}

/** One model in the menu. */
export interface MenuModel {
  id: string;
  name: string;
  efforts: string[];
  defaultEffort: string | null;
  fast: boolean;
}

/** One program in the menu's dropdown: its models, levels and access modes. */
export interface MenuProgram {
  id: string;
  name: string;
  vendor: string;
  needsProvider: boolean;
  note: string | null;
  efforts: string[];
  fast: boolean;
  perms: Array<{ id: string; label: string }>;
  defaultPerm: string | null;
  models: MenuModel[];
}

/** The menu's data: `order` is the order the program dropdown lists them in. */
export interface Menus {
  order: string[];
  programs: Record<string, MenuProgram>;
}

/** A role's choice: a missing value is `null`. */
export interface Selection {
  agent: string | null;
  model: string | null;
  effort: string | null;
  fast: boolean;
  perm: string | null;
}

/** The roster's programs that are installed, in its order. */
export function detectedPrograms(roster: RosterDto | null) {
  return (roster?.programs ?? []).filter((program) => program.installed);
}

/** The menu's data from the roster: one tab per detected program, never a fixed pair. */
export function menusOf(roster: RosterDto | null): Menus {
  const menus: Menus = { order: [], programs: {} };
  for (const program of detectedPrograms(roster)) {
    menus.order.push(program.id);
    menus.programs[program.id] = {
      id: program.id,
      name: program.name,
      vendor: program.vendor,
      needsProvider: program.needs_provider,
      note: program.models_note ?? null,
      efforts: program.efforts,
      fast: program.fast,
      perms: program.permissions.map((entry) => ({ id: entry.id, label: entry.label || entry.id })),
      defaultPerm: program.default_permission ?? null,
      models: program.models.map((model) => ({
        id: model.id,
        name: model.name || model.id,
        efforts: model.efforts,
        defaultEffort: model.default_effort ?? null,
        fast: model.fast,
      })),
    };
  }
  return menus;
}

function text(document: SettingsDto | null, key: string): string | null {
  const value = document?.values.find((row) => row.key === key)?.value;
  return typeof value === "string" ? value : null;
}

/** A role's current choice, as the service resolved it. */
export function roleSelection(document: SettingsDto | null, roleId: string): Selection {
  return {
    agent: text(document, `roles.${roleId}.agent`),
    model: text(document, `roles.${roleId}.model`),
    effort: text(document, `roles.${roleId}.effort`),
    fast: document?.values.find((row) => row.key === `roles.${roleId}.fast`)?.value === true,
    perm: text(document, `roles.${roleId}.perm`),
  };
}

/** The model of a selection in a menu, or null (an id the catalog does not list). */
export function modelIn(menus: Menus, sel: Selection): MenuModel | null {
  return menus.programs[sel.agent ?? ""]?.models.find((model) => model.id === sel.model) ?? null;
}

/** The levels the Reasoning row offers: the model's own, else the program's; `[]` hides the row. */
export function levelsFor(menus: Menus, sel: Selection): string[] {
  const program = menus.programs[sel.agent ?? ""];
  if (!program) {
    return [];
  }
  const model = modelIn(menus, sel);
  return model && model.efforts.length > 0 ? model.efforts : program.efforts;
}

/** The level that applies: the chosen one, else the model's default. */
export function levelOf(menus: Menus, sel: Selection): string | null {
  return sel.effort ?? modelIn(menus, sel)?.defaultEffort ?? null;
}

/** Whether the Fast switch is offered. */
export function fastOffered(menus: Menus, sel: Selection): boolean {
  const program = menus.programs[sel.agent ?? ""];
  if (!program) {
    return false;
  }
  const model = modelIn(menus, sel);
  return model ? model.fast : program.fast;
}

/** What the role's button says: "Opus 5.5 · Medium", or "Select Harness" while nothing is chosen. */
export function selectionLabel(menus: Menus, sel: Selection, roster: RosterDto | null = null): string {
  if (!sel.agent) {
    return SELECT_HARNESS;
  }
  const program = menus.programs[sel.agent];
  const base = program?.name ?? programOf(roster, sel.agent)?.name ?? sel.agent;
  const model = modelIn(menus, sel);
  const name = sel.model ? (model?.name ?? sel.model) : base;
  const level = program ? levelOf(menus, sel) : sel.effort;
  return level ? `${name} · ${levelWord(level)}` : name;
}

/** One row of the model list. */
export interface ModelRow {
  agent: string;
  id: string;
  name: string;
  typed: boolean;
}

/**
 * The rows of the model list: the tab's models, or — once the person types — every
 * detected program's matching models, then one "Use <id>" row for the tab's program
 * (how a program that lists no models, like `pi`, gets a model at all).
 */
export function modelRows(menus: Menus, tab: string, query: string): ModelRow[] {
  const word = query.trim();
  const lower = word.toLowerCase();
  const rows: ModelRow[] = [];
  for (const agent of lower === "" ? [tab] : menus.order) {
    for (const model of menus.programs[agent]?.models ?? []) {
      if (lower === "" || model.name.toLowerCase().includes(lower) || model.id.toLowerCase().includes(lower)) {
        rows.push({ agent, id: model.id, name: model.name, typed: false });
      }
    }
  }
  // "Use <word>" unless the word is already a listed model's id or name.
  const exact = rows.some((row) => row.id.toLowerCase() === lower || row.name.toLowerCase() === lower);
  if (word !== "" && !exact) {
    // The tab's program first, then every other program that lists no models: a typed id is the
    // only way to one of its models, so typing Codex's while the tab says Pi can still choose Codex.
    const targets = [tab, ...menus.order.filter((agent) => agent !== tab && (menus.programs[agent]?.models ?? []).length === 0)];
    for (const agent of targets) {
      if (menus.programs[agent]) {
        rows.push({ agent, id: word, name: `Use ${word}`, typed: true });
      }
    }
  }
  return rows;
}

/** The selection after a model is picked: effort and speed stay where the model has them. */
export function chooseModel(menus: Menus, sel: Selection, agent: string, id: string, extra?: MenuModel): Selection {
  const next: Selection = { ...sel, agent, model: id };
  const scope: Menus = extra
    ? {
        ...menus,
        programs: {
          ...menus.programs,
          [agent]: { ...menus.programs[agent]!, models: [extra, ...(menus.programs[agent]?.models ?? [])] },
        },
      }
    : menus;
  const levels = levelsFor(scope, next);
  if (next.effort && !levels.includes(next.effort)) {
    next.effort = null;
  }
  if (!fastOffered(scope, next)) {
    next.fast = false;
  }
  if (agent !== sel.agent && !(menus.programs[agent]?.perms ?? []).some((entry) => entry.id === next.perm)) {
    next.perm = null;
  }
  return next;
}

/** One key to write; `null` takes it out of the scope's layer. */
export interface Write {
  key: string;
  value: string | boolean | string[] | null;
  /** What the key held before, to put back if a later write of the same choice is refused. */
  prior?: string | boolean | string[] | null;
}

/** The writes that take a role from one selection to another: program, model, effort, speed, access. */
export function selectionWrites(roleId: string, before: Selection, after: Selection): Write[] {
  const writes: Write[] = [];
  const put = (field: string, value: string | boolean | null, prior: string | boolean | null) =>
    writes.push({ key: `roles.${roleId}.${field}`, value, prior });
  if ((after.agent ?? null) !== (before.agent ?? null)) {
    // A new program is never asked to take the old one's model, level or access
    // mode (`pi` refuses `pi/opus`, and `ultra` is not a level it lists), so what
    // the old program had is taken out first and the new values go in after it.
    if (before.model) put("model", null, before.model);
    if (before.effort) put("effort", null, before.effort);
    if (before.fast) put("fast", false, true);
    if (before.perm) put("perm", null, before.perm);
    put("agent", after.agent ?? null, before.agent ?? null);
    if (after.model) put("model", after.model, null);
    if (after.effort) put("effort", after.effort, null);
    if (after.fast) put("fast", true, false);
    if (after.perm) put("perm", after.perm, null);
    return writes;
  }
  if ((after.model ?? null) !== (before.model ?? null)) put("model", after.model ?? null, before.model ?? null);
  if ((after.effort ?? null) !== (before.effort ?? null)) put("effort", after.effort ?? null, before.effort ?? null);
  if (after.fast !== before.fast) put("fast", after.fast, before.fast);
  if ((after.perm ?? null) !== (before.perm ?? null)) put("perm", after.perm ?? null, before.perm ?? null);
  return writes;
}

const EFFORT_ORDER = ["minimal", "low", "medium", "high", "xhigh", "max", "ultra"];

/**
 * The repository-layer writes that make what a role INHERITS from Everywhere fit
 * the program it was just switched to (the desktop planner's rule): the program's
 * first listed model, the nearest level, no speed, its default access mode. Nothing
 * is written for a value `after` sets itself, nor when the roster does not list the
 * program.
 */
export function fittingWrites(document: SettingsDto | null, roleId: string, after: Selection, roster: RosterDto | null): Write[] {
  const program = programOf(roster, after.agent);
  if (!program) {
    return [];
  }
  const inherited = (field: string): string | boolean | null => {
    const row = document?.values.find((entry) => entry.key === `roles.${roleId}.${field}`);
    if (!row) {
      return null;
    }
    const value = row.source === "repo_entry" ? row.yours : row.value;
    return typeof value === "string" || typeof value === "boolean" ? value : null;
  };
  const writes: Write[] = [];
  const key = (field: string) => `roles.${roleId}.${field}`;
  let model = after.model ?? null;
  const baseModel = inherited("model");
  if (!model && typeof baseModel === "string" && program.models.length > 0 && !program.models.some((entry) => entry.id === baseModel)) {
    model = program.models[0]!.id;
    writes.push({ key: key("model"), value: model, prior: null });
  } else if (!model && typeof baseModel === "string") {
    model = baseModel;
  }
  const levels = effortLevels(program, model);
  const baseEffort = inherited("effort");
  if (!after.effort && typeof baseEffort === "string" && levels.length > 0 && !levels.includes(baseEffort)) {
    const at = EFFORT_ORDER.indexOf(baseEffort);
    const rank = (level: string) => {
      const i = EFFORT_ORDER.indexOf(level);
      return i < 0 ? Infinity : Math.abs(i - at);
    };
    const pick = at >= 0 ? levels.reduce((best, level) => (rank(level) < rank(best) ? level : best), levels[0]!) : levels[0]!;
    writes.push({ key: key("effort"), value: pick, prior: null });
  }
  const found = program.models.find((entry) => entry.id === model);
  const fastOk = found ? found.fast === true : program.fast === true;
  if (!after.fast && inherited("fast") === true && !fastOk) {
    writes.push({ key: key("fast"), value: false, prior: null });
  }
  const perms = program.permissions;
  const basePerm = inherited("perm");
  if (!after.perm && typeof basePerm === "string" && perms.length > 0 && !perms.some((entry) => entry.id === basePerm)) {
    const pick = perms.find((entry) => entry.id === program.default_permission) ?? perms[0]!;
    writes.push({ key: key("perm"), value: pick.id, prior: null });
  }
  return writes;
}

/**
 * The settings as the Everywhere scope sees them: the person's own layer alone. A row
 * this repository sets for itself shows what the person's layer holds under it (`yours`),
 * or nothing, so a pick at Everywhere is judged on its own and never against the
 * repository's values.
 */
export function everywhereView(document: SettingsDto | null): SettingsDto | null {
  if (!document) {
    return document;
  }
  return {
    ...document,
    values: document.values.map((row) => {
      if (row.source !== "repo_entry") {
        return row;
      }
      const yours = row.yours === undefined ? null : row.yours;
      return {
        ...row,
        value: yours ?? (typeof row.value === "boolean" ? false : null),
        source: yours === null ? null : "you",
      } as typeof row;
    }),
  };
}

/**
 * The one line under a role while Everywhere is shown and the repository sets its own
 * program for it ("This repository uses Claude Code · Sonnet 5.5 for workers"), or null.
 */
export function repoNote(document: SettingsDto | null, roster: RosterDto | null, roleId: string, title: string): string | null {
  const row = (field: string) => document?.values.find((entry) => entry.key === `roles.${roleId}.${field}`);
  const agentRow = row("agent");
  if (agentRow?.source !== "repo_entry" || typeof agentRow.value !== "string") {
    return null;
  }
  const modelRow = row("model");
  const model = modelRow?.source === "repo_entry" && typeof modelRow.value === "string" ? modelRow.value : null;
  const program = programOf(roster, agentRow.value);
  const modelName = model ? (program?.models.find((entry) => entry.id === model)?.name ?? model) : null;
  const label = [program?.name ?? agentRow.value, modelName].filter(Boolean).join(" · ");
  const word = title.replace(/\s*\(s\)\s*$/, "");
  const plural = word !== title ? `${word.toLowerCase()}s` : word.toLowerCase();
  return `This repository uses ${label} for ${plural}`;
}

/** Whether a role reviews: its kind is `reviewer`, or it only reads. */
export function reviewsRole(document: SettingsDto | null, roleId: string): boolean {
  const value = (field: string) => document?.values.find((row) => row.key === `roles.${roleId}.${field}`)?.value;
  return value("kind") === "reviewer" || value("readonly") === true;
}

/**
 * `after` with an access mode the program it names offers, for a switch from
 * `before`: the old mode where the new program has it, else the program's own word
 * for it (`permission_across`), else a reviewer's read-only mode, else none. Effort
 * and speed the new program does not take are dropped. The same program keeps `after`.
 */
export function fitSelection(
  document: SettingsDto | null,
  roster: RosterDto | null,
  roleId: string,
  before: Selection | null,
  after: Selection,
  backup = false,
): Selection {
  const program = programOf(roster, after.agent);
  if (!program || !after.agent || (before?.agent ?? null) === after.agent) {
    return after;
  }
  const offers = program.permissions.map((entry) => entry.id);
  const carried = after.perm ?? before?.perm ?? null;
  const mapped = before?.perm ? program.permission_across?.[`${before.agent}:${before.perm}`] : undefined;
  let perm: string | null = null;
  if (carried !== null && offers.includes(carried)) {
    perm = carried;
  } else if (mapped && offers.includes(mapped)) {
    perm = mapped;
  } else if ((backup || before?.perm) && reviewsRole(document, roleId) && program.readonly_permission && offers.includes(program.readonly_permission)) {
    perm = program.readonly_permission;
  }
  const model = program.models.find((entry) => entry.id === after.model);
  const levels = model?.efforts.length ? model.efforts : program.efforts;
  const fastOk = model ? model.fast : program.fast;
  return {
    ...after,
    perm,
    effort: after.effort && levels.includes(after.effort) ? after.effort : null,
    fast: after.fast && fastOk,
  };
}

/** The words a refused pick is shown in: what was picked, the role, and the reason without key paths. */
export function pickRefusal(text: string, label: string, roleWord: string): string {
  let why = text.replace(/^`[^`]*` (would be refused|cannot be stored): /, "").replace(/role `[^`]*` names the model `[^`]*`: /g, "");
  const provider = /`?([\w-]+)`? needs a provider/.exec(why);
  if (provider) {
    why = `${provider[1]} needs a provider; pick one of its listed models.`;
  }
  return `${label} can't be used as ${roleWord}: ${why.replace(/`/g, "")}`;
}

/**
 * A role's writes for a choice: `selectionWrites`, and for a program switch for ONE
 * repository (`repo`) the repository's own fitting values too, because that switch
 * never touches Everywhere and what the repository inherits must fit the new program.
 */
export function switchWrites(
  document: SettingsDto | null,
  roster: RosterDto | null,
  roleId: string,
  before: Selection,
  after: Selection,
  repo: boolean,
): Write[] {
  const own = selectionWrites(roleId, before, after);
  if (!repo || (after.agent ?? null) === (before.agent ?? null)) {
    return own;
  }
  return [...own, ...fittingWrites(document, roleId, after, roster)];
}

/** A write that carries the ones sent with it, so the service judges them together. */
export interface FoldedWrite extends Write {
  also?: Write[];
}

const ROLE_FIELD = /^roles\.[^.]+\.(agent|model|effort|fast|perm)$/;

/**
 * Folds the run of a role's program, model, level, speed and access writes into ONE
 * write when it holds a program: the service judges the program and its values
 * together, since each alone does not fit the other (codex under the old access
 * mode, then that mode under claude). Anything else comes back as it was.
 */
export function foldSwitch(writes: Write[]): FoldedWrite[] {
  const start = writes.findIndex((write) => ROLE_FIELD.test(write.key));
  if (start < 0) {
    return writes;
  }
  let end = start;
  while (end < writes.length && ROLE_FIELD.test(writes[end]!.key)) {
    end += 1;
  }
  const run = writes.slice(start, end);
  if (run.length < 2 || !run.some((write) => write.key.endsWith(".agent"))) {
    return writes;
  }
  const [first, ...rest] = run;
  return [...writes.slice(0, start), { ...first!, also: rest }, ...foldSwitch(writes.slice(end))];
}

/**
 * What putting a key back would write to leave a scope's layer as it was: the value
 * that layer itself held, or `null` (take the key out) when it came from another
 * layer or nothing set it.
 */
export function priorInScope(
  document: SettingsDto | null,
  key: string,
  forRepo: boolean,
): string | boolean | string[] | null {
  const row = document?.values.find((entry) => entry.key === key);
  const value = row?.value;
  const mine = forRepo ? "repo_entry" : "you";
  return row?.source === mine && (typeof value === "string" || typeof value === "boolean" || Array.isArray(value))
    ? (value as string | boolean | string[])
    : null;
}

/** The program "Use other CLI" switches the reviewer to, or null (already another vendor, or none). */
export function otherCli(document: SettingsDto | null, roster: RosterDto | null): string | null {
  const worker = text(document, "roles.worker.agent");
  const reviewer = text(document, "roles.reviewer.agent");
  const vendor = programOf(roster, worker)?.vendor ?? null;
  if (vendor === null) {
    return null;
  }
  if (reviewer !== null && programOf(roster, reviewer)?.vendor !== vendor) {
    return null;
  }
  return detectedPrograms(roster).find((program) => program.vendor !== vendor)?.id ?? null;
}

/** Whether a coordinator is running now, from `GET /api/state`'s `live_agents`. */
export function coordinatorRunning(state: Pick<SnapshotDto, "live_agents"> | null): boolean {
  if (!state || !Array.isArray(state.live_agents)) {
    return true;
  }
  return state.live_agents.some(
    (agent) => agent.role === "coordinator" && !agent.ended_ms && agent.state !== "done",
  );
}

/** Whether the inline restart notice shows: the coordinator's choice changed here, and one is running. */
export function restartNotice(args: { changed: boolean; running: boolean }): boolean {
  return args.changed && args.running;
}

/** Whether a change to this key reaches a running coordinator only when it starts again. */
export function needsCoordinatorRestart(key: string): boolean {
  return /^roles\.coordinator\.(agent|model|effort|fast|perm)$/.test(key);
}

/** The keys of a role a repository sets for itself (what Reset puts back). */
export function repoKeysOf(document: SettingsDto | null, roleId: string): string[] {
  return (document?.values ?? [])
    .filter((row) => row.source === "repo_entry" && row.key.startsWith(`roles.${roleId}.`))
    .map((row) => row.key);
}

// -- program lines: the fallback chain of a worker or a reviewer -------------
//
// A worker or a reviewer holds an ordered list of program lines. The first is the role's own
// `agent`/`model`/`effort`/`fast`/`perm`; the rest are `roles.<role>.agents`, one
// `agent|model|effort|fast|perm` string each (the service's `WorkerLine`). A
// settings file written before lines existed has the other programs in
// `roles.<role>.fallback` (the reviewer's old picker too); they read as lines with the program's own defaults.
// The same rules as the Herdr desktop's `mods/lib/settings.js`.

function listOfKey(document: SettingsDto | null, key: string): string[] {
  const value = document?.values.find((row) => row.key === key)?.value;
  return Array.isArray(value) ? value.filter((item): item is string => typeof item === "string") : [];
}

/** One stored line (`agent|model|effort|fast|perm`, `program` or `program/model`) as a selection, or null. */
export function parseLine(raw: string): Selection | null {
  const parts = raw.split("|");
  const head = (parts.shift() ?? "").trim();
  const some = (part: string | undefined) => (part === undefined || part.trim() === "" ? null : part.trim());
  if (parts.length === 0) {
    const at = head.indexOf("/");
    const agent = at < 0 ? head : head.slice(0, at).trim();
    const model = at < 0 ? null : some(head.slice(at + 1));
    return agent === "" ? null : { agent, model, effort: null, fast: false, perm: null };
  }
  if (head === "") {
    return null;
  }
  return {
    agent: head,
    model: some(parts[0]),
    effort: some(parts[1]),
    fast: ["1", "true"].includes((parts[2] ?? "").trim()),
    perm: some(parts[3]),
  };
}

/** The string a line is stored as. */
export function encodeLine(line: Selection): string {
  return [line.agent ?? "", line.model ?? "", line.effort ?? "", line.fast ? "1" : "", line.perm ?? ""].join("|");
}

/** The worker's program lines, the default first. Empty while no program is named. */
export function workerLines(document: SettingsDto | null, roleId = "worker"): Selection[] {
  const first = roleSelection(document, roleId);
  const lines: Selection[] = first.agent ? [first] : [];
  const stored = listOfKey(document, `roles.${roleId}.agents`);
  const more = stored.length > 0 ? stored : listOfKey(document, `roles.${roleId}.fallback`);
  for (const raw of more) {
    const line = parseLine(raw);
    if (line && !lines.some((kept) => kept.agent === line.agent)) {
      lines.push(line);
    }
  }
  return lines;
}

/**
 * The writes that make a role's lines `lines`: the first into the role's own
 * fields, the rest into `agents`; the old `fallback` list is emptied when it held
 * anything, because `agents` replaces it.
 */
export function lineWrites(
  document: SettingsDto | null,
  roleId: string,
  lines: Selection[],
  roster: RosterDto | null = null,
  repo = false,
): Write[] {
  const [first, ...rest] = lines;
  const writes = first ? switchWrites(document, roster, roleId, roleSelection(document, roleId), first, repo) : [];
  const had = listOfKey(document, `roles.${roleId}.agents`);
  const next = rest.map(encodeLine);
  if (JSON.stringify(had) !== JSON.stringify(next)) {
    writes.push({ key: `roles.${roleId}.agents`, value: next, prior: had.length > 0 ? had : null });
  }
  const old = listOfKey(document, `roles.${roleId}.fallback`);
  if (old.length > 0) {
    writes.push({ key: `roles.${roleId}.fallback`, value: [], prior: old });
  }
  return writes;
}

/** The program a "+" adds a line for: the first detected program no line has, or null. */
export function nextLineProgram(document: SettingsDto | null, roster: RosterDto | null, roleId = "worker"): string | null {
  const lines = workerLines(document, roleId);
  const used = new Set(lines.map((line) => line.agent));
  // A reviewer's new line is never a program its own rule would refuse.
  const blocked = reviewBlocks(document, roster, roleId, lines.length);
  return detectedPrograms(roster).find((program) => !used.has(program.id) && !(program.id in blocked))?.id ?? null;
}

/**
 * The vendor whose model a line runs: the model's own for a program that runs
 * several vendors' models (`pi`), else the program's. Null when it is not known.
 */
export function lineVendor(roster: RosterDto | null, line: Selection): string | null {
  const program = programOf(roster, line.agent);
  if (!program) {
    return null;
  }
  if (!program.multi_model) {
    return program.vendor ?? null;
  }
  return program.models.find((model) => model.id === line.model)?.vendor ?? null;
}

/**
 * Whether a reviewer must be another vendor: the layer-resolved `review.cross_vendor`
 * row of the document, the same value the service judges a write with.
 */
export function crossVendorOn(document: SettingsDto | null): boolean {
  const row = (document?.values ?? []).find((entry) => entry.key === "review.cross_vendor");
  return row?.value !== false;
}

/** What a program the reviewer cannot use says on its row. */
export const SAME_VENDOR = "same vendor as a Worker (s) line";

/**
 * The programs a reviewer's line `at` cannot pick, with the reason: every program
 * whose own vendor is the worker's, so the cross-vendor rule can't be hit by a
 * click. The first line is held to the worker's first line; a later line to all
 * of the worker's lines (it reviews when the one before cannot). A program that
 * runs several vendors' models (`pi`) is never blocked: it gets a model of
 * another vendor. Only the `reviewer` role is held to the rule.
 */
export function reviewBlocks(
  document: SettingsDto | null,
  roster: RosterDto | null,
  roleId: string,
  at: number,
): Record<string, string> {
  if (roleId !== "reviewer" || !crossVendorOn(document)) {
    return {};
  }
  const vendors = workerLines(document, "worker")
    .map((line) => lineVendor(roster, line))
    .filter((vendor): vendor is string => Boolean(vendor));
  if (vendors.length === 0) {
    return {};
  }
  const held = at === 0 ? vendors.slice(0, 1) : vendors;
  const out: Record<string, string> = {};
  for (const program of detectedPrograms(roster)) {
    if (program.multi_model || !program.vendor) {
      continue;
    }
    if (held.every((vendor) => vendor === program.vendor)) {
      out[program.id] = SAME_VENDOR;
    }
  }
  return out;
}

/**
 * The models of a multi-model program (`pi`) a reviewer's line `at` cannot pick,
 * as `{ "<program>/<model id>": reason }`: the ones of the worker's vendor.
 */
export function reviewModelBlocks(
  document: SettingsDto | null,
  roster: RosterDto | null,
  roleId: string,
  at: number,
): Record<string, string> {
  if (roleId !== "reviewer" || !crossVendorOn(document)) {
    return {};
  }
  const vendors = workerLines(document, "worker")
    .map((line) => lineVendor(roster, line))
    .filter((vendor): vendor is string => Boolean(vendor));
  if (vendors.length === 0) {
    return {};
  }
  const held = at === 0 ? vendors.slice(0, 1) : vendors;
  const out: Record<string, string> = {};
  for (const program of detectedPrograms(roster)) {
    if (!program.multi_model) {
      continue;
    }
    for (const model of program.models ?? []) {
      if (model.vendor && held.every((vendor) => vendor === model.vendor)) {
        out[`${program.id}/${model.id}`] = SAME_VENDOR;
      }
    }
  }
  return out;
}

/**
 * A refusal in plain words for the page: no key paths, no backticks. The
 * service's own sentence stays in the state; this is what is drawn.
 */
export function plainRefusal(text: string, roster: RosterDto | null = null): string {
  const later = /later line `([^`]*)` and the worker `[^`]*` are both/.exec(text);
  if (later) {
    const id = later[1]!.split("/")[0]!;
    const name = programOf(roster, id)?.name ?? id.charAt(0).toUpperCase() + id.slice(1);
    return `${name} is the same vendor as a Worker (s) line; pick another harness for review.`;
  }
  if (/the reviewer `[^`]*` and the worker `[^`]*` are both/.test(text)) {
    return "The first Reviewer (s) line is the same vendor as a Worker (s) line; pick another harness for review.";
  }
  return text.replace(/^`[^`]*` (would be refused|cannot be stored): /, "").replace(/`/g, "");
}

/**
 * The model a program is given when it is picked without one: none for a program
 * with a default of its own, but a program that needs a provider (`pi`) has none,
 * so it gets the first listed model, preferring one of a vendor not in `avoid` (the
 * other role's vendors) so the cross-vendor rule is not broken by the pick.
 */
export function defaultModel(roster: RosterDto | null, programId: string, avoid: string[] = []): string | null {
  const program = programOf(roster, programId);
  if (!program || !program.needs_provider || program.models.length === 0) {
    return null;
  }
  const free = program.models.find((model) => !model.vendor || !avoid.includes(model.vendor));
  return (free ?? program.models[0]!).id;
}

/** The line a "+" adds to a role: the next free program with a valid default model. */
export function newLine(document: SettingsDto | null, roster: RosterDto | null, roleId = "worker"): Selection | null {
  const agent = nextLineProgram(document, roster, roleId);
  if (agent === null) {
    return null;
  }
  const other = roleId === "reviewer" ? "worker" : "reviewer";
  const avoid = crossVendorOn(document)
    ? workerLines(document, other)
        .map((line) => lineVendor(roster, line))
        .filter((vendor): vendor is string => vendor !== null)
    : [];
  return { agent, model: defaultModel(roster, agent, avoid), effort: null, fast: false, perm: null };
}

/** The lines after line `at` is replaced by `line`, or taken out when `line` is null. */
export function withLine(lines: Selection[], at: number, line: Selection | null): Selection[] {
  return line === null ? lines.filter((_, i) => i !== at) : lines.map((kept, i) => (i === at ? line : kept));
}

/** What a worker line's button says: "Claude Code · Opus 5.5 · Medium". */
export function lineLabel(menus: Menus, sel: Selection, roster: RosterDto | null = null): string {
  if (!sel.agent) {
    return SELECT_HARNESS;
  }
  const program = menus.programs[sel.agent];
  const base = program?.name ?? programOf(roster, sel.agent)?.name ?? sel.agent;
  const model = modelIn(menus, sel);
  const level = program ? levelOf(menus, sel) : sel.effort;
  return [base, sel.model ? (model?.name ?? sel.model) : null, level ? levelWord(level) : null]
    .filter(Boolean)
    .join(" · ");
}

/** Whether a role holds an ordered chain of program lines: workers and reviewers do. */
export function hasLines(roleId: string): boolean {
  return roleId === "worker" || roleId === "reviewer";
}

/** The one note, at the bottom of the Agents page, on how a chain is walked. */
export const CHAIN_NOTE =
  "For workers and reviewers, the first line is the default. If it can't go on, the next one takes over.";

/** What an empty program button says. */
export const SELECT_HARNESS = "Select Harness";
