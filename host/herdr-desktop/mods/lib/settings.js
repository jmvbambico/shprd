// The settings page's reading of `GET /api/settings` and `GET /api/roster`: one
// row per role field, each value with the layer it came from, and the choices the
// pickers offer.
//
// Shepherdr's window draws its own settings page from one settings object and
// saves on every click (no Save step); this module keeps that rule and changes
// only where the data comes from:
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `mods/shepherdr-settings/main.js` (the page's `row()`/`scopeLine()`
//   anatomy, the role row's model button, the write-with-no-Save-step rule),
//   `core/settings.js` (`roleSel`, `chooseModel`, `modelLabel`)
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik
//
// shprd's own shape: the service resolves the layers and prints every value with
// the layer that answered it (`GET /api/settings`), and the pickers' choices come
// from the harness table and the model catalogs (`GET /api/roster`). So this
// file never decides what a role is set to — it reads what the service resolved
// — and never invents a program, a model or an effort level.
//
// Shared: the source is `mods/lib/settings.js`; `bin/sync-shared` copies it into
// every mod folder as `lib/settings.js`. Edit the source, never a copy.

import { reason } from "./client.js";
import { ROLE_DEFAULTS } from "./tokens.js";

/**
 * The layer words the service's `source` names, verbatim.
 *
 * They are `shprd_core::settings::Source::label()`'s words, so a page and
 * `shprd settings show` say the same thing about the same value.
 */
export const LAYER = {
  task: "this task",
  repo_entry: "this repo",
  you: "you",
  legacy: "your old config file",
  repo_file: "the repo's file",
  built_in: "built in",
};

/** The word a value with no layer gets: nothing sets it. */
export const UNSET_LAYER = "nothing sets it";

/** The role ids this build ships, in their default order (`BUILTIN_ROLES`). */
export const BUILTIN = ["coordinator", "worker", "reviewer"];

/** What the Agents page heads a built-in role with, until the person names it: a worker and a reviewer are lists. */
export const HEADINGS = { worker: "Worker (s)", reviewer: "Reviewer (s)" };

/** The three fields a role's pick is made of, in the order a page draws them. */
export const PICKS = ["agent", "model", "effort"];

/**
 * What one pick is called, the one line under it, and the words under an empty
 * one: the three parts of Shepherdr's row anatomy (a title, a line about it, and
 * the value at the right).
 */
export const PICK = {
  agent: {
    label: "Program",
    about: "The program this role runs.",
    empty: "Not chosen yet",
  },
  model: {
    label: "Model",
    about: "Which of the program's models it runs, or its own default.",
    empty: "The program's default",
  },
  effort: {
    label: "Effort",
    about: "How hard the program thinks, where it offers levels.",
    empty: "The program's default",
  },
};

/** The words for what one write did (`SettingsOutcomeDto`). */
export const OUTCOME = {
  stored: "Saved",
  equal_to_inherited: "That is what it inherits anyway, so the override here was removed",
  removed: "Removed: it inherits again",
  was_unset: "It was already unset",
};

/** The role id a `roles.<id>.<field>` key names, or null for another key. */
export function roleOf(key) {
  const match = /^roles\.([^.]+)\.([^.]+)$/.exec(String(key ?? ""));
  return match ? { id: match[1], field: match[2] } : null;
}

/** The words a source shows beside its value. */
export function layerOf(source) {
  return LAYER[source] ?? UNSET_LAYER;
}

/** Every settings row, by key, as the page reads it. */
function rowsOf(document) {
  const rows = new Map();
  for (const row of document?.values ?? []) rows.set(row.key, row);
  return rows;
}

/** The value of one row when it is text (a program, a model, a level). */
function textOf(row) {
  return typeof row?.value === "string" ? row.value : null;
}

/** The value of one row when it is a list of words (`roles.order`). */
function listOf(row) {
  return Array.isArray(row?.value) ? row.value.filter((item) => typeof item === "string") : null;
}

/**
 * The role ids the page shows, in the order the settings resolve them.
 *
 * `roles.order` always resolves — the built-in layer sets it — so a page with no
 * settings file at all still shows the four roles this build ships. A role whose
 * keys are in the document but not in the order is appended rather than lost: a
 * half-written order must not hide a role the person made.
 */
export function roleIds(document) {
  const rows = rowsOf(document);
  const order = listOf(rows.get("roles.order")) ?? [...BUILTIN];
  const seen = new Set(order);
  const extra = [];
  for (const key of rows.keys()) {
    const found = roleOf(key);
    if (found && !seen.has(found.id)) {
      seen.add(found.id);
      extra.push(found.id);
    }
  }
  return [...order, ...extra];
}

/** One program from the roster, by id, or null. */
export function programOf(roster, id) {
  if (!id) return null;
  return (roster?.programs ?? []).find((program) => program.id === id) ?? null;
}

/** The choices a program picker offers: every program, with its vendor. */
export function programChoices(roster) {
  return (roster?.programs ?? []).map((program) => ({
    value: program.id,
    label: program.name,
    hint: program.vendor,
  }));
}

/**
 * The choices a model picker offers for one program.
 *
 * The first choice is the program's own default, which is what an unset model
 * means; the rest are the models its catalog lists. A program that lists no
 * model still offers the default, and its `models_note` says why the rest is
 * missing (a page then offers a typed id).
 */
export function modelChoices(program) {
  if (!program) return [];
  const choices = [{ value: null, label: PICK.model.empty, hint: null }];
  for (const model of program.models ?? []) {
    choices.push({
      value: model.id,
      label: model.name === model.id ? model.id : model.name,
      hint: model.name === model.id ? null : model.id,
    });
  }
  return choices;
}

/**
 * The effort levels a model takes, or the program's own levels when the catalog
 * does not say: `[]` when there is nothing to pick, which a page reads as "this
 * program takes no effort level" rather than drawing an empty menu.
 */
export function effortLevels(program, model) {
  if (!program) return [];
  const found = (program.models ?? []).find((choice) => choice.id === model);
  if (found?.efforts?.length) return found.efforts;
  return program.efforts ?? [];
}

/** The choices an effort picker offers for one program and model. */
export function effortChoices(program, model) {
  const levels = effortLevels(program, model);
  if (levels.length === 0) return [];
  return [
    { value: null, label: PICK.effort.empty, hint: null },
    ...levels.map((level) => ({ value: level, label: level, hint: null })),
  ];
}

/**
 * One pick: what it is set to, the layer that set it, and what it may become.
 *
 * `value` is what a write would store (a string), and `display` is what the row
 * shows — the program's name rather than its id, the model's name rather than
 * its id where the catalog names another. `note` is the one line a picker adds
 * under itself when there is something to say: a program that lists no models,
 * a model that needs its provider, no program picked yet.
 */
function pickOf(role, field, rows, roster) {
  const key = `roles.${role.id}.${field}`;
  const row = rows.get(key);
  const agentRow = rows.get(`roles.${role.id}.agent`);
  const agent = textOf(agentRow);
  const model = textOf(rows.get(`roles.${role.id}.model`));
  const program = programOf(roster, agent);
  const value = textOf(row);
  const base = {
    field,
    key,
    label: PICK[field].label,
    about: PICK[field].about,
    value,
    source: row?.source ?? null,
    layer: layerOf(row?.source),
  };
  if (field === "agent") {
    return {
      ...base,
      display: program?.name ?? value ?? PICK.agent.empty,
      choices: programChoices(roster),
      note: value === null ? "Pick the program this role runs; nothing is chosen yet." : null,
    };
  }
  if (field === "model") {
    return {
      ...base,
      display: value ?? PICK.model.empty,
      choices: modelChoices(program),
      note: !program
        ? "Pick a program first."
        : program.needs_provider && !value
          ? `${program.name} wants the provider in the id: provider/model`
          : (program.models_note ?? null),
    };
  }
  return {
    ...base,
    display: value ?? PICK.effort.empty,
    choices: effortChoices(program, model),
    note: !program
      ? "Pick a program first."
      : effortLevels(program, model).length === 0
        ? `${program.name} takes no effort level.`
        : null,
  };
}

/**
 * Every role the page draws, in order: its identity, its picks and whether it is
 * one this build ships.
 *
 * The identity (title, about, kind) is read from the resolved settings, so a
 * person's own title or a custom role's line shows exactly as the service
 * resolved it; nothing here writes those fields, and the page draws them as the
 * words the role has rather than as controls.
 */
export function roles(document, roster) {
  const rows = rowsOf(document);
  return roleIds(document).map((id) => {
    const titleRow = rows.get(`roles.${id}.title`);
    const stored = (textOf(titleRow) ?? "").trim();
    // What the person reads: their own name for the role, else its built-in word,
    // else its id (the service's `display_title`).
    // The service reports the built-in word as a built-in row: that one is headed
    // "Worker (s)"; a name the person set stands as they wrote it.
    const named = stored !== "" && titleRow?.source !== "built_in";
    const title = named ? stored : HEADINGS[id] || ROLE_DEFAULTS[id] || id;
    const name = {
      key: `roles.${id}.title`,
      value: stored,
      fallback: HEADINGS[id] ?? ROLE_DEFAULTS[id] ?? id,
      source: titleRow?.source ?? null,
      layer: layerOf(titleRow?.source),
    };
    const about = textOf(rows.get(`roles.${id}.about`)) ?? "";
    const kind = textOf(rows.get(`roles.${id}.kind`)) ?? "helper";
    const readonly = rows.get(`roles.${id}.readonly`)?.value === true;
    const prompt = textOf(rows.get(`roles.${id}.prompt`)) ?? "";
    // The prompt a role starts with, when it is one of the templates (`prompt:<id>`).
    const promptId = prompt.startsWith("prompt:") ? prompt.slice("prompt:".length) : null;
    const base = { id, title, name, about, kind, readonly, promptId, custom: !BUILTIN.includes(id) };
    return {
      ...base,
      picks: PICKS.map((field) => pickOf(base, field, rows, roster)),
      ...extrasOf(base, rows, roster),
    };
  });
}

/**
 * The rest of a role's fields as controls: Fast and Permissions.
 *
 * Each is offered only where it means something, so none is drawn dead:
 * Fast where the role's program has a fast mode, Permissions where its harness
 * table lists access modes. A worker's and a reviewer's several programs are
 * their lines, `workerLines`.
 */
function extrasOf(role, rows, roster) {
  const agentRow = rows.get(`roles.${role.id}.agent`);
  const agent = textOf(agentRow);
  const program = programOf(roster, agent);
  const out = { fast: null, perm: null };
  const fastRow = rows.get(`roles.${role.id}.fast`);
  if (program?.fast === true) {
    out.fast = {
      key: `roles.${role.id}.fast`,
      label: "Fast mode",
      about: `${program.name}'s higher-priority mode: quicker, at a higher price.`,
      value: fastRow?.value === true,
      display: fastRow?.value === true ? "On" : "Off",
      source: fastRow?.source ?? null,
      layer: layerOf(fastRow?.source),
    };
  }
  const permRow = rows.get(`roles.${role.id}.perm`);
  if (program && (program.permissions ?? []).length > 0) {
    const value = textOf(permRow);
    const fallbackId = program.default_permission ?? null;
    const named = (id) => program.permissions.find((entry) => entry.id === id)?.label ?? id;
    out.perm = {
      key: `roles.${role.id}.perm`,
      label: "Permissions",
      about: "How much the program may do without asking.",
      value,
      display: value ? named(value) : fallbackId ? `${named(fallbackId)} (the program's default)` : PICK.effort.empty,
      source: permRow?.source ?? null,
      layer: layerOf(permRow?.source),
      choices: [
        { value: null, label: fallbackId ? `${named(fallbackId)} (default)` : PICK.effort.empty, hint: null },
        ...program.permissions.map((entry) => ({ value: entry.id, label: entry.label, hint: null })),
      ],
    };
  }
  return out;
}

// -- program lines: the fallback chain of a worker or a reviewer -------------
//
// A worker or a reviewer holds an ordered list of program lines. The first is the role's own
// `agent`/`model`/`effort`/`fast`/`perm`; the rest are `roles.<role>.agents`, one
// `agent|model|effort|fast|perm` string each (the service's `WorkerLine`). A
// settings file written before lines existed has the other programs in
// `roles.<role>.fallback` (the reviewer's old picker too); they read as lines with the program's own defaults.

/** One stored line (`agent|model|effort|fast|perm`, or `program`, or `program/model`) as a selection, or null. */
export function parseLine(text) {
  const raw = String(text ?? "");
  const parts = raw.split("|");
  const head = parts.shift().trim();
  const some = (part) => (part === undefined || part.trim() === "" ? null : part.trim());
  if (parts.length === 0) {
    const at = head.indexOf("/");
    const agent = at < 0 ? head : head.slice(0, at).trim();
    const model = at < 0 ? null : some(head.slice(at + 1));
    return agent === "" ? null : { agent, model, effort: null, fast: false, perm: null };
  }
  if (head === "") return null;
  return {
    agent: head,
    model: some(parts[0]),
    effort: some(parts[1]),
    fast: ["1", "true"].includes((parts[2] ?? "").trim()),
    perm: some(parts[3]),
  };
}

/** The string a line is stored as. */
export function encodeLine(line) {
  return [line.agent, line.model ?? "", line.effort ?? "", line.fast ? "1" : "", line.perm ?? ""].join("|");
}

/**
 * The worker's program lines, first (the default) first: `[{ agent, model, effort,
 * fast, perm }]`. Empty while the worker names no program. A program is listed once.
 */
export function workerLines(document, roleId = "worker") {
  const rows = rowsOf(document);
  const first = roleSelection(document, roleId);
  const lines = first.agent ? [first] : [];
  const stored = listOf(rows.get(`roles.${roleId}.agents`)) ?? [];
  const more = stored.length > 0 ? stored : (listOf(rows.get(`roles.${roleId}.fallback`)) ?? []);
  for (const text of more) {
    const line = parseLine(text);
    if (line && !lines.some((kept) => kept.agent === line.agent)) lines.push(line);
  }
  return lines;
}

/**
 * The writes that make a role's lines `lines`: the first line into the role's own
 * fields, the rest into `agents`. The old `fallback` list is emptied when it held
 * anything, because `agents` replaces it. A write that changes nothing is left out.
 */
export function lineWrites(document, roleId, lines) {
  const before = roleSelection(document, roleId);
  const [first, ...rest] = lines;
  const writes = first ? selectionWrites(roleId, before, first) : [];
  const rows = rowsOf(document);
  const had = listOf(rows.get(`roles.${roleId}.agents`)) ?? [];
  const next = rest.map(encodeLine);
  if (JSON.stringify(had) !== JSON.stringify(next)) {
    writes.push({ key: `roles.${roleId}.agents`, value: next, prior: had.length > 0 ? had : null });
  }
  const old = listOf(rows.get(`roles.${roleId}.fallback`)) ?? [];
  if (old.length > 0) writes.push({ key: `roles.${roleId}.fallback`, value: [], prior: old });
  return writes;
}

/**
 * The writes that switch the coordinator to `program` from the tab menu, which has
 * no "Applies to" control: they go to the layer that answers the program now (the
 * repo's own entry, else the person's), and nothing is written when the settings
 * could not be read (`unread`), since the layer and the old model are then unknown
 * (ND11).
 *
 * @returns {{ writes: object[], blocked: string|null, forRepo: boolean, unread: boolean }}
 */
export function coordinatorSwitch(settings, program, roster = null) {
  if (!settings) return { writes: [], blocked: null, forRepo: false, unread: true };
  const rows = settings.values ?? [];
  const value = (key) => rows.find((item) => item?.key === key)?.value ?? null;
  const before = {
    agent: value("roles.coordinator.agent"),
    model: value("roles.coordinator.model"),
    effort: value("roles.coordinator.effort"),
    fast: value("roles.coordinator.fast") === true,
    perm: value("roles.coordinator.perm"),
  };
  const after = { agent: program, model: null, effort: null, fast: false, perm: null };
  const forRepo = rows.find((item) => item?.key === "roles.coordinator.agent")?.source === "repo_entry";
  const plan = planRoleWrites(settings, "coordinator", before, after, forRepo ? "repo" : "you", roster);
  return { ...plan, forRepo, unread: false };
}

/**
 * [`lineWrites`] for a scope: the first line goes through [`planRoleWrites`], the
 * one planner every caller shares, so Settings, the tab menu and the chat give the
 * same writes for the same switch (MD15).
 *
 * @returns {{ writes: object[], blocked: string|null }}
 */
export function lineWritesIn(document, roleId, lines, repo, roster = null) {
  const all = lineWrites(document, roleId, lines);
  const own = new Set(["agent", "model", "effort", "fast", "perm"].map((field) => `roles.${roleId}.${field}`));
  const head = all.filter((write) => own.has(write.key));
  const rest = all.filter((write) => !own.has(write.key));
  const before = roleSelection(document, roleId);
  const after = lines[0] ?? before;
  const plan = planRoleWrites(document, roleId, before, after, repo ? "repo" : "you", roster);
  return { writes: [...(head.length > 0 ? plan.writes : []), ...rest], blocked: null };
}

/**
 * The settings as the Everywhere scope sees them: the person's own layer alone. A row
 * this repository sets for itself shows what the person's layer holds under it (`yours`),
 * or nothing, so a pick at Everywhere is judged on its own and never against the
 * repository's values.
 */
export function everywhereView(document) {
  if (!document || !Array.isArray(document.values)) return document;
  return {
    ...document,
    values: document.values.map((row) => {
      if (row?.source !== "repo_entry") return row;
      const yours = row.yours === undefined ? null : row.yours;
      return { ...row, value: yours ?? (typeof row.value === "boolean" ? false : null), source: yours === null ? null : "you" };
    }),
  };
}

/**
 * The one line under a role while Everywhere is shown and the repository sets its
 * own program for it ("This repository uses Claude Code · Sonnet for workers"), or null.
 */
export function repoNote(document, roster, roleId, title = roleId) {
  const rows = rowsOf(document);
  const agentRow = rows.get(`roles.${roleId}.agent`);
  if (agentRow?.source !== "repo_entry") return null;
  const modelRow = rows.get(`roles.${roleId}.model`);
  const agent = textOf(agentRow);
  const model = modelRow?.source === "repo_entry" ? textOf(modelRow) : null;
  if (!agent) return null;
  const menus = menusOf(roster);
  const word = String(title).replace(/\s*\(s\)\s*$/, "");
  const plural = word !== String(title) ? `${word.toLowerCase()}s` : word.toLowerCase();
  const known = menus.programs[agent];
  const modelName = model ? (modelIn(menus, { agent, model })?.name ?? model) : null;
  const label = [known?.name ?? programOf(roster, agent)?.name ?? agent, modelName].filter(Boolean).join(" · ");
  return `This repository uses ${label} for ${plural}`;
}

/** Whether a role reviews: its kind is `reviewer`, or it only reads. */
export function reviewsRole(document, roleId) {
  const rows = rowsOf(document);
  return textOf(rows.get(`roles.${roleId}.kind`)) === "reviewer" || rows.get(`roles.${roleId}.readonly`)?.value === true;
}

/**
 * The line `after` with an access mode the program it names offers, for a switch
 * from `before`. The mode stays when the new program has it; else the program's
 * own word for the old one (`permissions.across`); else a reviewer's read-only
 * mode (on a backup line, or where the old line held a mode); else none (the program's default). Effort and speed the new program
 * does not take are dropped. The same program keeps `after` as it is.
 */
export function fitSelection(document, roster, roleId, before, after, backup = false) {
  if (!after?.agent || (before?.agent ?? null) === after.agent) return after;
  const program = programOf(roster, after.agent);
  if (!program) return after;
  const offers = (program.permissions ?? []).map((entry) => entry.id);
  const mapped = before?.perm ? (program.permission_across ?? {})[`${before.agent}:${before.perm}`] : null;
  let perm = null;
  if (offers.includes(after.perm ?? before?.perm)) perm = after.perm ?? before.perm;
  else if (mapped && offers.includes(mapped)) perm = mapped;
  // A first line's mode is the role's own `perm`, which only the person may write (a password), so a
  // reviewer gets its read-only mode there only when the old line held a mode; a backup line holds it in its text.
  else if ((backup || before?.perm) && reviewsRole(document, roleId) && program.readonly_permission && offers.includes(program.readonly_permission)) {
    perm = program.readonly_permission;
  }
  const model = (program.models ?? []).find((entry) => entry.id === after.model);
  const levels = model?.efforts?.length ? model.efforts : (program.efforts ?? []);
  const known = (program.models ?? []).length > 0 && model;
  return {
    ...after,
    perm,
    effort: after.effort && levels.includes(after.effort) ? after.effort : null,
    fast: after.fast && (known ? model.fast === true : program.fast === true),
  };
}

/** The words a refused pick is shown in: what was picked, the role, and the service's reason without key paths. */
export function pickRefusal(text, label, roleWord) {
  let why = String(text ?? "")
    .replace(/^`[^`]*` (would be refused|cannot be stored): /, "")
    .replace(/role `[^`]*` names the model `[^`]*`: /g, "");
  const provider = /`?([\w-]+)`? needs a provider/.exec(why);
  if (provider) why = `${provider[1]} needs a provider; pick one of its listed models.`;
  why = why.replace(/`/g, "");
  return `${label} can't be used as ${roleWord}: ${why}`;
}

/** The program a "+" adds a line for: the first detected program no line has, or null. */
export function nextLineProgram(document, roster, roleId = "worker") {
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
export function lineVendor(roster, line) {
  const program = programOf(roster, line?.agent);
  if (!program) return null;
  if (!program.multi_model) return program.vendor ?? null;
  return program.models.find((model) => model.id === line.model)?.vendor ?? null;
}

/**
 * Whether a reviewer must be another vendor: the layer-resolved `review.cross_vendor`
 * row of the document (this repository's entry over the person's own), the same
 * value the service judges a write with. On unless a layer turned it off.
 */
export function crossVendorOn(document) {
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
export function reviewBlocks(document, roster, roleId, at) {
  if (roleId !== "reviewer" || !crossVendorOn(document)) return {};
  const vendors = workerLines(document, "worker")
    .map((line) => lineVendor(roster, line))
    .filter(Boolean);
  if (vendors.length === 0) return {};
  const held = at === 0 ? vendors.slice(0, 1) : vendors;
  const out = {};
  for (const program of detectedPrograms(roster)) {
    if (program.multi_model || !program.vendor) continue;
    if (held.every((vendor) => vendor === program.vendor)) out[program.id] = SAME_VENDOR;
  }
  return out;
}

/**
 * The models of a multi-model program (`pi`) a reviewer's line `at` cannot pick,
 * as `{ "<program>/<model id>": reason }`: the ones of the worker's vendor.
 */
export function reviewModelBlocks(document, roster, roleId, at) {
  if (roleId !== "reviewer" || !crossVendorOn(document)) return {};
  const vendors = workerLines(document, "worker")
    .map((line) => lineVendor(roster, line))
    .filter(Boolean);
  if (vendors.length === 0) return {};
  const held = at === 0 ? vendors.slice(0, 1) : vendors;
  const out = {};
  for (const program of detectedPrograms(roster)) {
    if (!program.multi_model) continue;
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
 * service's own sentence stays in `refused()`; this is what is drawn.
 */
export function plainRefusal(text, roster = null) {
  const raw = String(text ?? "");
  const later = /later line `([^`]*)` and the worker `[^`]*` are both/.exec(raw);
  if (later) {
    const id = later[1].split("/")[0];
    const name = programOf(roster, id)?.name ?? id.charAt(0).toUpperCase() + id.slice(1);
    return `${name} is the same vendor as a Worker (s) line; pick another harness for review.`;
  }
  if (/the reviewer `[^`]*` and the worker `[^`]*` are both/.test(raw)) {
    return "The first Reviewer (s) line is the same vendor as a Worker (s) line; pick another harness for review.";
  }
  return raw.replace(/^`[^`]*` (would be refused|cannot be stored): /, "").replace(/`/g, "");
}

/**
 * The model a program is given when it is picked without one: none for a program
 * with a default of its own, but a program that needs a provider (`pi`) has none,
 * so it gets the first listed model, preferring one of a vendor not in `avoid` (the
 * other role's vendors) so the cross-vendor rule is not broken by the pick.
 */
export function defaultModel(roster, programId, avoid = []) {
  const program = programOf(roster, programId);
  if (!program || !program.needs_provider || program.models.length === 0) return null;
  const free = program.models.find((model) => !model.vendor || !avoid.includes(model.vendor));
  return (free ?? program.models[0]).id;
}

/** The line a "+" adds to a role: the next free program with a valid default model. */
export function newLine(document, roster, roleId = "worker") {
  const agent = nextLineProgram(document, roster, roleId);
  if (agent === null) return null;
  const other = roleId === "reviewer" ? "worker" : "reviewer";
  const avoid = crossVendorOn(document)
    ? workerLines(document, other)
        .map((line) => lineVendor(roster, line))
        .filter(Boolean)
    : [];
  return { agent, model: defaultModel(roster, agent, avoid), effort: null, fast: false, perm: null };
}

/** The lines after line `at` (0-based) is replaced by `line`, or taken out when `line` is null. */
export function withLine(lines, at, line) {
  if (line === null) return lines.filter((_, i) => i !== at);
  if (at >= lines.length) return [...lines, line];
  return lines.map((kept, i) => (i === at ? line : kept));
}

/**
 * What a worker line's button says: "Claude Code · Opus 5.5 · Medium". The program
 * leads, because a worker's lines are programs; a model the line leaves at the
 * program's default is left out.
 */
export function lineLabel(menus, sel, roster = null) {
  if (!sel?.agent) return SELECT_HARNESS;
  const program = menus?.programs?.[sel.agent];
  const base = program?.name ?? programOf(roster, sel.agent)?.name ?? sel.agent;
  const model = modelIn(menus, sel);
  const level = program ? levelOf(menus, sel) : sel.effort;
  return [base, sel.model ? (model?.name ?? sel.model) : null, level ? levelWord(level) : null]
    .filter(Boolean)
    .join(" · ");
}

/** Whether a role holds an ordered chain of program lines: workers and reviewers do. */
export function hasLines(roleId) {
  return roleId === "worker" || roleId === "reviewer";
}

/** The one note, at the bottom of the Agents page, on how a chain is walked. */
export const CHAIN_NOTE =
  "For workers and reviewers, the first line is the default. If it can't go on, the next one takes over.";

/** What an empty program button says. */
export const SELECT_HARNESS = "Select Harness";

/**
 * The order `roles.order` would have after `id` is added, or null when the id
 * cannot be a role or is already there.
 *
 * Adding a role is one write: the id in the order is what makes the role exist,
 * and the built-in layer it then resolves from is `shprd_core`'s own defaults
 * for a role it does not ship (`helper`, its title the id, its own prompt file).
 * The id rule is the core's (`check_role_id`): letters, digits, `-` or `_`, and
 * not `order`, which is the list itself.
 */
export function withRole(document, id) {
  const wanted = String(id ?? "").trim();
  if (!/^[A-Za-z0-9_-]+$/.test(wanted) || wanted === "order") return null;
  const order = roleIds(document);
  if (order.includes(wanted)) return null;
  return [...order, wanted];
}

/**
 * The writes that take a role the person made out of the settings: every key the
 * document shows for it from a layer a write can clear, in that layer, then the
 * order. A role exists while a layer names one of its fields, so only the order
 * written would leave it standing and it would come straight back.
 */
export function removeRoleWrites(document, id) {
  const writes = [];
  const set = (value) => value !== null && value !== undefined;
  for (const row of document?.values ?? []) {
    const found = roleOf(row.key);
    if (!found || found.id !== id) continue;
    // A key set in both layers shows the repo's value and keeps the person's
    // under it (`yours`): both go, or the role comes back from the one left (D30).
    if (row.source === "repo_entry") {
      writes.push({ key: row.key, value: null, for_repo: true });
      if (set(row.yours)) writes.push({ key: row.key, value: null, for_repo: false });
    } else if (row.source === "you") writes.push({ key: row.key, value: null, for_repo: false });
  }
  const order = (document?.values ?? []).find((row) => row.key === "roles.order");
  const without = withoutRole(document, id);
  if (order?.source === "repo_entry") {
    writes.push({ key: "roles.order", value: without, for_repo: true });
    // The person's own list under it loses the role too.
    if (set(order.yours)) {
      const yours = (Array.isArray(order.yours) ? order.yours : []).filter((role) => role !== id);
      writes.push({ key: "roles.order", value: yours, for_repo: false });
    }
  } else if (order?.source === "you") writes.push({ key: "roles.order", value: without, for_repo: false });
  else writes.push({ key: "roles.order", value: without });
  return writes;
}

/** The order `roles.order` would have without `id`. */
export function withoutRole(document, id) {
  return roleIds(document).filter((role) => role !== id);
}

/**
 * What a refused write says, verbatim.
 *
 * The service refuses a cross-vendor review, an unchecked role, a value a key
 * does not take and a settings file it cannot read, each in its own sentence —
 * and the person needs that sentence, not a summary of it. So the text is passed
 * through exactly, and only the key it was about travels beside it, so the row
 * that was refused can be marked.
 */
export function refused(key, error) {
  return { key, text: reason(error) };
}

/** What one accepted write did, in words a page can show. */
export function outcomeOf(reply) {
  const word = reply?.outcome ?? "stored";
  return { outcome: word, text: OUTCOME[word] ?? "Saved" };
}

/** What the Prompts page calls a prompt: the built-in ones by their words, any other by its id. */
export function promptName(id) {
  return { assistant: "Assistant", worker: "Worker", reviewer: "Reviewer", backup: "Takeover" }[id] ?? id;
}

/** The templates page's rows: one per prompt this machine has. */
export function promptRows(list) {
  return (list?.prompts ?? []).map((prompt) => ({
    id: prompt.id,
    name: promptName(prompt.id),
    about: prompt.about ?? "a prompt of your own",
    path: prompt.path,
    state: prompt.state ?? null,
    shipped: prompt.shipped === true,
    problem: prompt.problem ?? null,
    word: prompt.problem
      ? "Unreadable"
      : prompt.state === "edited"
        ? "Edited"
        : "Default",
    edited: prompt.state === "edited",
  }));
}

/**
 * One prompt's row for the editor's header: what the file is and what saving
 * does to it.
 *
 * `saved` is the answer a save or a reset gave, when one just happened; its
 * words say whether the file is the default text now, so a person never has to
 * guess whether Reset did anything.
 */
export function promptLine(prompt, saved = null) {
  const at = saved ?? prompt;
  if (!at) return "";
  return at.state === "edited"
    ? "Your words: an edit is never replaced by an upgrade."
    : "The default words: saving your own stores them over this file.";
}

/**
 * What the roles page says about the settings as a whole: the service's own
 * refusals and the reason the roles could not be checked, when either is there.
 *
 * Both are read straight from the document: a page that hid them would invite a
 * person to work in a pair of roles the engine will refuse at the next review.
 * The service's effort-level *warnings* are not on this answer — its check runs
 * without the catalogs, which is what a warning about a level needs — so the
 * page does not pretend to show them.
 */
export function health(document) {
  return {
    problems: document?.problems ?? [],
    notChecked: document?.not_checked ?? null,
  };
}

// -- the dialog's frame ------------------------------------------------------
//
// Settings is a window, not a tab (Shepherdr's own `openSettings()`): a list of
// pages on the left, the page on the right, and on the left of each page that a
// repository can own the level its writes go to. The pages, the level switch and
// the rows are data here so the dialog, the tests and the words a person reads
// are one thing.
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `mods/shepherdr-settings/core/settings.js` (`SECTIONS`, `LEVEL`,
//   `TITLE`), `mods/shepherdr-settings/main.js` (`levelBar`, `row`, `scopeLine`)
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik

/**
 * The window's pages, in the order its list draws them.
 *
 * Shepherdr's list is Agents, Tasks, Autopilot, Notify, Secrets, Machines,
 * Window, Web; shprd has four of those subjects today (`Remote` is Shepherdr's
 * Web). A page shprd has nothing to put in is not invented: the list is the
 * window's, and a person reading it is reading what is there.
 *
 * `icon` is the line icon beside the page's name (`mods/shprd-tabs/icons`).
 * `repo: true` marks a page whose settings a repository can own, which is what
 * puts the level switch over it.
 */
export const PAGES = [
  { id: "agents", title: "Agents", icon: "bot", repo: true },
  { id: "tasks", title: "Tasks", icon: "list-checks", repo: true },
  { id: "prompts", title: "Prompts", icon: "file-text" },
  { id: "remote", title: "Remote", icon: "globe" },
  { id: "updates", title: "Updates", icon: "zap" },
  { id: "look", title: "Look", icon: "monitor" },
];

/** The Sounds row's words (SHP-286). */
export const SOUNDS_ABOUT = "Plays Herdr's sounds when a task needs you or is ready to Accept, and when one finishes.";
/** The note under the Sounds row when Herdr's own sounds are off. */
export const SOUNDS_HERDR_OFF = "Herdr's own sounds are off (Settings › Alerts), so shprd stays quiet too.";

/**
 * The Sounds row: `sounds.enabled` as the service resolved it (on when it says
 * nothing), and whether Herdr's own switch (`settings().sounds.enabled`) leaves
 * sounds on. Returns `{ on, herdrOn }`.
 */
export function soundsRow(document, herdrSettings) {
  const row = (document?.values ?? []).find((entry) => entry?.key === "sounds.enabled");
  return { on: row?.value !== false, herdrOn: herdrSettings?.sounds?.enabled !== false };
}

/** The line under the Look options: where else the same three are. */
export const LOOK_NOTE = "Pane gaps, sidebar button and space marks are also in Herdr's Settings › Look.";

/**
 * The layout's Look options as rows, in the order the layout declares them.
 * `declared` is `layout().options`, `values` is `layoutOptions()`: a row shows
 * the value the app answers, or the declared default when it answers none.
 * Each row is `{ key, title, about, control: "choice" | "switch", choices, value }`.
 */
export function lookRows(declared, values) {
  const rows = [];
  for (const [key, option] of Object.entries(declared ?? {})) {
    if (!option || (option.kind !== "choice" && option.kind !== "switch")) continue;
    const have = values?.[key];
    const base = { key, title: option.label, about: option.description ?? null, value: have ?? option.default };
    if (option.kind === "switch") rows.push({ ...base, control: "switch", choices: [], value: base.value === true });
    else {
      const choices = (option.choices ?? []).map((choice) => [choice.value, choice.label]);
      rows.push({ ...base, control: "choice", choices, value: String(base.value) });
    }
  }
  return rows;
}

/**
 * settings.json with one layout option set: `layouts.<layout>.<key>` is where
 * Herdr's own Settings › Look keeps it. Every other key is kept as it was.
 * Returns the new text, or throws when the file is not a JSON object.
 */
export function withLayoutOption(text, layout, key, value) {
  const doc = text === null || text.trim() === "" ? {} : JSON.parse(text);
  if (doc === null || typeof doc !== "object" || Array.isArray(doc)) throw new Error("settings.json is not an object");
  const layouts = doc.layouts && typeof doc.layouts === "object" && !Array.isArray(doc.layouts) ? doc.layouts : {};
  const mine = layouts[layout] && typeof layouts[layout] === "object" && !Array.isArray(layouts[layout]) ? layouts[layout] : {};
  doc.layouts = { ...layouts, [layout]: { ...mine, [key]: value } };
  return `${JSON.stringify(doc, null, 2)}\n`;
}

/**
 * Writes one layout option through Herdr's `writeTextFile` (compare-and-swap on
 * the text just read, so a change made meanwhile is refused, never overwritten).
 * `io` is `{ read, write, path }`; a stale snapshot is read again once.
 */
export async function setLayoutOption(io, layout, key, value) {
  for (let attempt = 0; attempt < 2; attempt += 1) {
    const before = await io.read(io.path);
    const next = withLayoutOption(before, layout, key, value);
    try {
      await io.write(io.path, next, before);
      return;
    } catch (err) {
      if (attempt === 1) throw err;
    }
  }
}

/** The window's title, over the pages (Shepherdr's `TITLE`). */
export const TITLE = "Settings";

/**
 * Where a write goes: your own settings, or this repository's entry.
 *
 * It is Shepherdr's level switch with shprd's two layers: `Everywhere` is the
 * person's own file (every repository, unless one sets its own), and `This repo`
 * is the entry for the repository this service serves. `word` is what the
 * window's dropdown draws and what every sentence about a scope names, and
 * `for_repo` is what the write sends, so the words, the control and the write
 * can never disagree.
 */
export const SCOPES = [
  { id: "you", word: "Everywhere", for_repo: false },
  { id: "repo", word: "This repo", for_repo: true },
];

/** The level switch's words, under it (Shepherdr's `LEVEL`). */
export const LEVEL = {
  label: "Applies to",
  you: "Your own settings: every repository, unless it sets its own.",
  repo: (name) =>
    name
      ? `Only this repository (${name}): what it does not set is inherited from you.`
      : "Only this repository: what it does not set is inherited from you.",
  one: "The same for every repository.",
};

/** The words a row shows when this scope set its own value, and the way back. */
export const CHANGED_HERE = "Set for this repository";
/** The one write that puts a row back to what it inherits. */
export const RESET = "Reset";

/** The page an id names, or the first page the window has. */
export function pageOf(id) {
  return PAGES.find((page) => page.id === id && !page.soon) ?? PAGES[0];
}

/** The scope an id names, or the person's own. */
export function scopeOf(id) {
  return SCOPES.find((scope) => scope.id === id) ?? SCOPES[0];
}

/** The words under the level switch for one scope. */
export function levelNote(scope, repository = null) {
  const found = scopeOf(scope);
  return found.for_repo ? LEVEL.repo(repository) : LEVEL.you;
}

/**
 * One number's bounds, as the service checks them (`TaskKey::range`).
 *
 * The dialog's stepper refuses to step outside these and the service refuses the
 * write anyway; both read the same numbers, so a click can never propose a value
 * the service would answer with a sentence instead of a write.
 */
export const RANGE = {
  "tasks.review_rounds": [0, 10],
  "tasks.max_running": [1, 10],
  "tasks.archive_after": [0, 3650],
  "tasks.min_free_gb": [0, 100000],
};

/** The days a finished task may stay before it is archived (Shepherdr's `ARCHIVE`). */
export const ARCHIVE_PRESETS = [
  [0, "Off"],
  [1, "1 day"],
  [3, "3 days"],
  [7, "1 week"],
  [30, "1 month"],
];

/**
 * Settings keys the service keeps for `shprd settings set` but no row draws:
 * they tune the engine, not a person's own work.
 */
export const HIDDEN = ["tasks.tick_secs", "tasks.news_settle_secs"];

/**
 * What is wrong with a branch-name pattern, in a sentence, or null when it is
 * one git accepts and one every task gets its own name from.
 *
 * The pattern may use `{run}` (the run's id), `{task}` (the task's id), `{n}`
 * (its number) and `{slug}` (its id, lowercased); it must use `{task}` or
 * `{slug}`, or two tasks would share a branch (`{n}` alone is the same for `T1` and `SHPR-1`). The rest is git's
 * own rule for a ref name (`git check-ref-format`).
 */
export function branchProblem(text) {
  const pattern = String(text ?? "").trim();
  if (pattern === "") return null;
  const left = pattern.replace(/\{(run|task|n|slug)\}/g, "");
  if (/[{}]/.test(left)) return "only {run}, {task}, {n} and {slug} may be used between braces";
  if (!/\{(task|slug)\}/.test(pattern)) return "use {task} or {slug}, or two tasks would share a branch";
  return refProblem(pattern.replace(/\{(run|task|n|slug)\}/g, "x"));
}

/** What is wrong with a git ref name (a base branch, or a pattern with its words filled), or null. */
export function refProblem(text) {
  const name = String(text ?? "").trim();
  if (name === "") return null;
  if (/[\s~^:?*[\\\x00-\x1f\x7f]/.test(name)) return "a branch name has no spaces or any of ~ ^ : ? * [ \\";
  if (name.startsWith("/") || name.endsWith("/") || name.includes("//")) {
    return "a branch name does not start or end with /, or hold //";
  }
  if (name.includes("..") || name.includes("@{")) return "a branch name has no .. or @{";
  if (name === "@" || name.startsWith("-")) return "a branch name does not start with - or be just @";
  for (const part of name.split("/")) {
    if (part.startsWith(".") || part.endsWith(".lock")) return "no part of a branch name starts with . or ends with .lock";
  }
  if (name.endsWith(".")) return "a branch name does not end with .";
  return null;
}

/** The check a key's box makes before it writes, or null: a sentence when the words are refused. */
export function boxProblem(key, text) {
  if (key === "tasks.branch") return branchProblem(text);
  if (key === "tasks.base") return refProblem(text);
  return null;
}

/**
 * The Tasks page's rows: the workflow keys `GET /api/settings` exposes, in the
 * core's order (`TASK_KEYS`, then the review's own switch).
 *
 * Each row says what it is, what it does in one line, and what kind of control
 * it takes: `choice` (a fixed set of words), `switch` (a yes or a no), `number`
 * (a stepper inside `RANGE`) or `text` (a box under the row, written when the
 * person leaves it).
 */
export const WORKFLOW = [
  {
    key: "tasks.merge",
    title: "When a task lands",
    about: "When a finished task is merged: when you accept it, once its checks pass, or at once.",
    kind: "choice",
    choices: [
      ["ask", "On Accept"],
      ["checks", "After checks pass"],
      ["auto", "Right away"],
    ],
  },
  {
    key: "tasks.review_rounds",
    title: "Rounds before the coordinator looks",
    about: "How many failed reviews a task may have before the coordinator looks at it; Off skips the review.",
    kind: "number",
    zero: "Off",
  },
  {
    key: "tasks.must_fix",
    title: "Must-fix findings",
    about: "Findings this severe or worse fail a review.",
    kind: "choice",
    needsReview: true,
    choices: [
      ["critical", "Critical"],
      ["major", "Major"],
      ["minor", "Minor"],
      ["trivial", "Trivial"],
    ],
  },
  {
    key: "tasks.proof",
    title: "Ask for proof",
    about: "Each task hands in one artifact of real proof with its work.",
    kind: "switch",
  },
  {
    key: "tasks.max_running",
    title: "Tasks at once",
    about: "How many tasks this run may work on at the same time.",
    kind: "number",
  },
  {
    key: "tasks.archive_after",
    title: "Archive done tasks",
    about: "How long the janitor keeps an archived task's branch before letting it expire; Off keeps it for ever.",
    kind: "presets",
    choices: ARCHIVE_PRESETS,
  },
  {
    key: "tasks.archive_namespace",
    title: "Archive branches as",
    about: "Where a branch the janitor removes is kept.",
    kind: "text",
  },
  {
    key: "tasks.worktrees",
    title: "A worktree per task",
    about: "Each task works in a worktree of its own, off a branch of its own.",
    kind: "switch",
  },
  {
    key: "tasks.base",
    title: "Base branch",
    about: "The branch a task is cut from; empty cuts it from the run's integration branch.",
    kind: "text",
  },
  {
    key: "tasks.branch",
    title: "Branch names",
    about: "The pattern a task's branch is named after, under the archive branch prefix: {run}, {task}, {n} (its number) and {slug} (its id, lowercased).",
    kind: "text",
  },
  {
    key: "tasks.start_notes",
    title: "Start notes",
    about: "Words every worker reads before its task.",
    kind: "notes",
  },
  {
    key: "tasks.finish_notes",
    title: "Finish notes",
    about: "Words every worker reads before it reports.",
    kind: "notes",
  },
  {
    key: "tasks.worktree_files",
    title: "Files for worktrees",
    about: "Files copied into every worker's worktree from the main checkout, one per line (for example .env); write link: before a path to link it instead of copying.",
    kind: "notes",
  },
  {
    key: "tasks.protected_paths",
    title: "Protected paths",
    about: "Paths you always accept a change to yourself, one pattern per line (for example db/** or *.lock); agent instruction files, workflows and shprd's own config are always protected.",
    kind: "notes",
  },
  {
    key: "tasks.auto_clean",
    title: "Clean up finished tasks",
    about: "Once a task has landed or been dropped and its windows are closed, shprd removes its worktree and branch by itself (the branch is archived first, so it can be restored).",
    kind: "switch",
  },
  {
    key: "tasks.free_build",
    title: "Free build folders after review",
    about: "Once a task's review passes, shprd deletes its build output (a Rust target/ folder) from its worktree; code, branch and proof stay, and landing checks rebuild what they need.",
    kind: "switch",
  },
  {
    key: "tasks.min_free_gb",
    title: "Keep free on disk",
    about: "No new worker starts while the disk has less free space than this; Off never holds.",
    kind: "number",
    unit: "GB",
    zero: "Off",
  },
  {
    key: "tasks.gh_user",
    title: "GitHub account",
    about: "The gh account landing and every forge call use for this repository; empty uses whichever account gh has active.",
    kind: "text",
  },
  {
    key: "tasks.id_prefix",
    title: "Task id prefix",
    about: "The three letters new task ids start with (WEB gives WEB-1, WEB-2, ...); empty derives them from the repository's name.",
    kind: "text",
  },
  {
    key: "tasks.build_cache",
    title: "Shared build cache",
    about: "The tasks of a run build into one shared folder, so each starts from what earlier ones compiled: auto finds the build tool from the project's files, off shares nothing, or name the variables your tools read their cache folder from (for example GOCACHE). The run's cache is deleted when it closes.",
    kind: "text",
  },
  {
    key: "review.cross_vendor",
    title: "Cross-vendor review",
    about: "A reviewer never shares the worker's vendor, so the review is independent.",
    kind: "switch",
  },
];

/** The value one row holds: a string, a number, a boolean or a list. */
function valueOf(row) {
  if (!row) return null;
  const value = row.value;
  if (typeof value === "string" || typeof value === "boolean" || typeof value === "number") {
    return value;
  }
  return Array.isArray(value) ? value : null;
}

/** How a row's value reads at the right of its line. */
function displayOf(spec, value) {
  if (spec.kind === "switch") return value === true ? "On" : "Off";
  if (spec.kind === "choice") {
    const found = (spec.choices ?? []).find(([choice]) => choice === value);
    return found ? found[1] : String(value ?? "not set");
  }
  if (spec.kind === "presets") {
    if (value === null) return "not set";
    const found = (spec.choices ?? []).find(([choice]) => choice === value);
    return found ? found[1] : `${value} days`;
  }
  if (spec.kind === "number") {
    if (value === null) return "not set";
    if (spec.zero !== undefined && value === 0) return spec.zero;
    return spec.unit ? `${value} ${spec.unit}` : String(value);
  }
  const text = typeof value === "string" ? value : "";
  return text.trim() === "" ? "not set" : text;
}

/**
 * The Tasks page's rows, as the page draws them: what each key is set to, the
 * layer that answered it, and the choices or bounds its control offers.
 *
 * A key the service does not answer is still a row, with `value: null` and no
 * layer: a page that silently dropped it would let a person believe the setting
 * was gone. `control` says which widget: `segmented` (a `choice`), `switch`,
 * `stepper` (a `number`) or `box` (a `text` or `notes` field).
 */
export function workflowRows(document) {
  const rows = rowsOf(document);
  // With no review rounds nothing is reviewed, so what a review must fix has
  // nothing to decide and its row is not drawn.
  const reviewed = valueOf(rows.get("tasks.review_rounds")) !== 0;
  return WORKFLOW.filter((spec) => reviewed || !spec.needsReview).map((spec) => {
    const row = rows.get(spec.key);
    const value = valueOf(row);
    const control =
      spec.kind === "choice" || spec.kind === "presets"
        ? "segmented"
        : spec.kind === "switch"
          ? "switch"
          : spec.kind === "number"
            ? "stepper"
            : "box";
    const bounds = RANGE[spec.key] ?? null;
    // A value no preset names (set by hand) is still a segment, so the row shows it.
    const choices =
      spec.kind === "presets" && typeof value === "number" && !spec.choices.some(([choice]) => choice === value)
        ? [...spec.choices, [value, `${value} days`]]
        : spec.choices;
    return {
      ...spec,
      choices,
      control,
      value,
      display: displayOf(spec, value),
      layer: layerOf(row?.source),
      source: row?.source ?? null,
      min: bounds?.[0] ?? null,
      max: bounds?.[1] ?? null,
    };
  });
}

/**
 * The number a step of a stepper would write, clamped to the row's own bounds.
 *
 * The stepper's two buttons are the only way the dialog writes a number, so a
 * value the service would refuse cannot be proposed: the bounds are the Rust
 * `TaskKey::range`'s, and stepping past an end stays at it.
 */
export function stepped(value, by, key) {
  const [min, max] = RANGE[key] ?? [0, Number.MAX_SAFE_INTEGER];
  const from = Number.isFinite(Number(value)) ? Math.trunc(Number(value)) : min;
  return Math.max(min, Math.min(max, from + by));
}

/**
 * What the level switch writes with: whether a write goes to this repository's
 * entry, as `PUT /api/settings` takes it.
 */
export function forRepo(scope) {
  return scopeOf(scope).for_repo;
}

// -- the Remote page ---------------------------------------------------------
//
// Remote is the web app's Remote page (`web/src/settings/RemotePage.tsx`) in the
// window: the tunnel (`GET /api/tunnels`, `POST /api/tunnels/start|stop`), the
// devices signed in (`GET /api/sessions`, `DELETE /api/sessions/<id>`) and Log
// out of all of them. The service decides every rule; the page only shows its
// answers, and a tunnel's public link is masked until the person asks for it and
// is never written to a log.

/** The link with its secret part hidden: the scheme and the last label remain. */
export function maskLink(link) {
  const match = /^(https?:\/\/)([^/]+)(.*)$/.exec(String(link ?? ""));
  if (!match) return "••••••••";
  const host = match[2];
  const dot = host.indexOf(".");
  const rest = dot > 0 ? host.slice(dot) : "";
  return `${match[1]}••••••${rest}/••••`;
}

/** "5 min ago" for a time in epoch seconds. */
export function ago(seconds, now = Date.now() / 1000) {
  const gap = Math.max(0, Math.round(now - Number(seconds)));
  if (gap < 60) return "just now";
  if (gap < 3600) return `${Math.floor(gap / 60)} min ago`;
  if (gap < 86_400) return `${Math.floor(gap / 3600)} h ago`;
  return `${Math.floor(gap / 86_400)} d ago`;
}

/**
 * What the Updates page shows for one `GET /api/updates` answer.
 *
 * `{ headline, checked, tone, whatsNew, note, error, auto, installed }`. A check
 * that failed says "Could not check" with when, and is never "Up to date"; a
 * release newer than the installed one reads "shprd <new> is available" and
 * carries the page of its notes (`whatsNew`, a URL, or null).
 */
export function updatesView(dto, now = Date.now() / 1000) {
  if (!dto) return null;
  const when = typeof dto.checked_at_ms === "number" ? ago(dto.checked_at_ms / 1000, now) : null;
  const failed = dto.check_ok === false;
  const available = dto.available === true && Boolean(dto.latest);
  const headline = failed
    ? "Could not check"
    : available
      ? `shprd ${dto.latest} is available`
      : dto.check_ok === true
        ? "Up to date"
        : "Not checked yet";
  const checked = when === null ? "Not checked yet" : failed ? `Could not check ${when}` : `Last checked ${when}`;
  return {
    installed: dto.installed,
    headline,
    checked,
    tone: failed ? "failed" : available ? "available" : dto.check_ok === true ? "ok" : "idle",
    whatsNew: available && dto.notes_url ? dto.notes_url : null,
    note: failed ? null : (dto.note ?? null),
    error: failed ? (dto.error ?? null) : null,
    auto: dto.auto === true,
  };
}

/** The line under the toggle: what turning it on does. */
export const AUTO_UPDATE_ABOUT = "Upgrade shprd by itself when a newer release is out and no task is working.";

/** How long the QR stays open, and how long Copy says "Copied" (ms). */
export const QR_MS = 60_000;
export const COPIED_MS = 2_000;

/**
 * The tunnel program's version as one dim line: its name, its number, and when
 * it started. The program prints "cloudflared version 2026.12.0 (built ...)":
 * the name is stripped from the front (so the line never says it twice), and the
 * build stamp is dropped.
 */
export function versionLine(provider, version, at = null, now = Date.now() / 1000) {
  const name = String(provider ?? "").trim();
  let number = String(version ?? "").split(/\r?\n/)[0].replace(/\s*\((?:built|build)[^)]*\)/gi, "").trim();
  if (name) {
    const front = new RegExp(`^${name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}\\b[\\s:,-]*`, "i");
    for (;;) {
      const next = number.replace(front, "").replace(/^version\b[\s:]*/i, "").trim();
      if (next === number) break;
      number = next;
    }
  } else {
    number = number.replace(/^version\b[\s:]*/i, "").trim();
  }
  const what = [name, number].filter(Boolean).join(" ");
  if (!what) return null;
  const when = Number.isFinite(Number(at)) && at !== null ? ` · started ${ago(at, now)}` : "";
  return `${what}${when}`;
}

/**
 * The QR as boxes: the dark modules of the service's `qr_svg`, as `{ x, y, w, h }`
 * in the SVG's own units inside a square of `size`, with each row's neighbours
 * joined. The mods draw an image only from a file, and the link must never reach
 * a disk, so the modules are drawn as boxes. `null` when the SVG is not one the
 * service draws.
 */
export function qrBoxes(svg) {
  const text = String(svg ?? "");
  const box = /viewBox="0 0 ([\d.]+) ([\d.]+)"/.exec(text);
  const path = /<path[^>]*\sd="([^"]*)"/.exec(text);
  if (!box || !path) return null;
  const size = Number(box[1]);
  const rects = [];
  for (const m of path[1].matchAll(/M(\d+) (\d+)h(\d+)v(\d+)H\d+V\d+/g)) {
    rects.push({ x: Number(m[1]), y: Number(m[2]), w: Number(m[3]), h: Number(m[4]) });
  }
  if (!(size > 0) || rects.length === 0) return null;
  rects.sort((a, b) => a.y - b.y || a.x - b.x);
  const joined = [];
  for (const r of rects) {
    const last = joined[joined.length - 1];
    if (last && last.y === r.y && last.h === r.h && last.x + last.w === r.x) last.w += r.w;
    else joined.push({ ...r });
  }
  return { size, rects: joined };
}

/** The words the Provider list shows for each provider's id. */
const PROVIDER_LABELS = {
  local: "Default (local)",
  cloudflared: "Cloudflared",
  ngrok: "Ngrok",
  tailscale: "Tailscale",
  tunnl: "Tunnl",
};

/** A provider's name as the list shows it. */
export function providerLabel(id) {
  return PROVIDER_LABELS[id] ?? id;
}

/** What the page says about the provider picked, in plain words; null when nothing needs saying. */
export function providerNote(id, passwordSet, needsPassword) {
  if (needsPassword && !passwordSet) {
    return id === "local"
      ? "Default (local) opens the web app on this computer's local network address, so a phone on the same network can use it. It needs a login password first: set one in the Login password row below."
      : `${providerLabel(id)} needs a login password first: set one in the Login password row below.`;
  }
  if (id === "local") {
    return "Anyone on the same network can reach the login page at this computer's local address; they still need the login password.";
  }
  return null;
}

/**
 * The tunnel section as the page draws it: the state, the pill and the one
 * action in the heading row, whether a start is possible with the provider
 * picked, and the words that say why not.
 *
 * `busy` is the call that is out (`start` or `stop`); `stale` is `{ at }` when a
 * read failed after a good one (the last good read's time, in epoch seconds).
 */
export function tunnelView(status, picked = null, { busy = null, stale = null, now = Date.now() / 1000 } = {}) {
  if (!status) return null;
  const provider = picked ?? status.default_provider ?? status.providers?.[0]?.id ?? null;
  const chosen = (status.providers ?? []).find((entry) => entry.id === provider) ?? null;
  const requiresPassword = (chosen?.needs_password ?? chosen?.public_internet) === true;
  const needsPassword = requiresPassword && status.password_set !== true;
  const on = status.on === true;
  const starting = !on && (status.starting === true || busy === "start");
  const why = on ? null : (status.why ?? null);
  const live = on ? (status.provider ?? null) : null;
  const state = stale ? "stale" : on ? "on" : starting ? "starting" : why ? "failed" : "off";
  const pills = {
    off: { word: "Off", tone: "off" },
    starting: { word: "Starting…", tone: "busy" },
    on: { word: `On · ${live ?? "tunnel"}`, tone: "on" },
    failed: { word: "Failed", tone: "failed" },
    stale: { word: `Not checked · last seen ${ago(stale?.at ?? now, now)}`, tone: "stale" },
  };
  let action = null;
  if (state === "on") {
    action = { kind: "stop", label: busy === "stop" ? "Stopping…" : "Stop tunnel", disabled: busy !== null };
  } else if (state !== "stale") {
    const label = state === "starting" ? "Starting…" : state === "failed" ? "Try again" : "Start tunnel";
    action = { kind: "start", label, disabled: state === "starting" || busy !== null };
  }
  return {
    on,
    starting,
    state,
    pill: pills[state],
    action,
    wait: state === "starting" ? `Waiting for ${provider ?? "the provider"} to hand out a link.` : null,
    word: on ? "On" : starting ? "Starting…" : "Off",
    provider,
    providers: (status.providers ?? []).map((entry) => ({
      id: entry.id,
      word: providerLabel(entry.id),
    })),
    live,
    version: status.version ?? null,
    versionLine: on ? versionLine(live, status.version, status.at, now) : null,
    link: on ? (status.link ?? null) : null,
    qr: on ? (status.qr_svg ?? null) : null,
    // The link card is shown while on, and also dimmed while a read has failed.
    card: on,
    dimmed: state === "stale",
    noPassword: on && status.password_set !== true,
    why,
    tailnetUser: status.tailnet_user ?? null,
    needsPassword,
    note: provider ? providerNote(provider, status.password_set === true, requiresPassword) : null,
  };
}

/**
 * What the Login password rows may send, or the one line that says why not.
 *
 * `set` is whether a password exists. Setting the first one needs the new one twice;
 * changing needs the current one too; clearing needs only the current one; entering
 * it once (`unlock`, when it is set but this machine has no user key) needs it once
 * (`current`). The password goes in the request body to the
 * service and nowhere else. `path` is the route it goes to.
 */
export function passwordRequest({ set, mode, current = "", next = "", again = "", unreadable = false }) {
  // An unreadable password file is neither set nor unset: the service refuses every
  // change until it is fixed or removed, so say so and send nothing (ND16).
  if (unreadable) {
    return { error: "The password file could not be read: fix or remove it, then try again." };
  }
  if (mode === "unlock") {
    if (!set) return { error: "Set a password first." };
    if (current === "") return { error: "Type the login password." };
    return { path: "/api/password/unlock", body: { password: current } };
  }
  if (mode === "clear") {
    if (!set) return { error: "No password is set." };
    if (current === "") return { error: "Type the current password to clear it." };
    return { path: "/api/password", body: { clear: true, current } };
  }
  if (next.trim() === "") return { error: "Type the new password." };
  if (next !== again) return { error: "The two new passwords are not the same." };
  if ([...next].length < 12) return { error: "The new password needs at least 12 characters." };
  if (set && current === "") return { error: "Type the current password to change it." };
  return { path: "/api/password", body: set ? { password: next, current } : { password: next } };
}

/**
 * The Login password row's status word. `read.data` is the service's `{ set, key }`:
 * whether a password exists and whether the user key that lets Accept and Override
 * through from the desktop is written.
 */
export function passwordWord(read) {
  if (!read?.data) return null;
  if (read.data.unreadable === true) return `The password file could not be read: ${read.data.path ?? "unknown path"}`;
  if (read.data.set !== true) return "Not set";
  return read.data.key === true ? "Set" : "Set · enter it once here";
}

/** The signed-in devices, one row each, with this one marked. */
export function sessionRows(list, now = Date.now() / 1000) {
  return (list?.sessions ?? []).map((session) => ({
    id: session.id,
    label: session.label,
    here: session.id === list.current,
    remembered: session.remember === true,
    seen: `last seen ${ago(session.last_seen, now)}`,
  }));
}

/** The longest name a role may have: the service's own cap (`TITLE_MAX` in `shprd-core`). */
export const TITLE_MAX = 24;

/**
 * A typed role name as it is written: trimmed, runs of space as one, cut to
 * [`TITLE_MAX`]. Empty means "no name", which the service takes as "back to the
 * built-in one".
 */
export function cleanTitle(text) {
  const words = String(text ?? "")
    .split(/\s+/)
    .filter(Boolean)
    .join(" ")
    .trimEnd();
  // Cut by code point: a cut in the middle of an emoji's pair of units is a name
  // the service refuses, and it would be refused again on every read.
  return Array.from(words).slice(0, TITLE_MAX).join("").trimEnd();
}

/**
 * Whether a change to this key reaches a coordinator that is already running only
 * when it starts again: its program and everything that shapes how it starts.
 */
export function needsCoordinatorRestart(key) {
  return /^roles\.coordinator\.(agent|model|effort|fast|perm)$/.test(String(key ?? ""));
}

// -- the model menu ----------------------------------------------------------
//
// The Agents page is one compact row per role with a single "<Model> · <Effort>"
// button, and the button opens a popover: program tabs, a search over every
// program's models, the models with a check on the current one, Reasoning, Fast
// and Permissions. This is Shepherdr's model menu (`mods/chat-models/main.js`,
// `core/settings.js` `modelLabel`), with one difference the person asked for:
// Shepherdr's tabs are a fixed Claude/Codex pair, and these are the programs the
// service's roster says are installed on this machine (`ProgramDto.installed`,
// from `GET /api/roster`). A program that is not installed has no tab, so a
// choice that cannot start is never offered. The pure rules are here so the
// popover, the page and the tests are one thing; none of it touches `herdr`.
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `mods/chat-models/main.js` (the menu), `core/settings.js`
//   (`modelLabel`, `chooseModel`)
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik

/** The words for an effort level, as Shepherdr's menu spells them. */
export const LEVEL_WORDS = {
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
export function levelWord(level) {
  return LEVEL_WORDS[level] ?? String(level ?? "");
}

/**
 * The programs the menu has tabs for: the roster's programs that are installed,
 * in the roster's order. Undetected programs are hidden, never shown disabled.
 */
export function detectedPrograms(roster) {
  return (roster?.programs ?? []).filter((program) => program.installed === true);
}

/**
 * The menu's data from the roster: `{ order, programs }`, one entry per
 * detected program with its models, levels, access modes and whether it has a
 * fast mode. `order` is the tab order.
 */
export function menusOf(roster) {
  const programs = {};
  const order = [];
  for (const program of detectedPrograms(roster)) {
    order.push(program.id);
    programs[program.id] = {
      id: program.id,
      name: program.name,
      vendor: program.vendor,
      needsProvider: program.needs_provider === true,
      note: program.models_note ?? null,
      efforts: program.efforts ?? [],
      fast: program.fast === true,
      perms: (program.permissions ?? []).map((entry) => ({ id: entry.id, label: entry.label ?? entry.id })),
      defaultPerm: program.default_permission ?? null,
      models: (program.models ?? []).map((model) => ({
        id: model.id,
        name: model.name || model.id,
        efforts: model.efforts ?? [],
        defaultEffort: model.default_effort ?? null,
        fast: model.fast === true,
      })),
    };
  }
  return { order, programs };
}

/**
 * A role's current choice, as the service resolved it:
 * `{ agent, model, effort, fast, perm }` (a missing value is `null`).
 */
export function roleSelection(document, roleId) {
  const rows = rowsOf(document);
  const text = (field) => textOf(rows.get(`roles.${roleId}.${field}`));
  return {
    agent: text("agent"),
    model: text("model"),
    effort: text("effort"),
    fast: rows.get(`roles.${roleId}.fast`)?.value === true,
    perm: text("perm"),
  };
}

/** The model of a selection in a menu, or null (an id the catalog does not list). */
export function modelIn(menus, sel) {
  return menus?.programs?.[sel?.agent]?.models?.find((model) => model.id === sel.model) ?? null;
}

/**
 * The levels the Reasoning row offers for a selection: the model's own, else the
 * program's. `[]` hides the row.
 */
export function levelsFor(menus, sel) {
  const program = menus?.programs?.[sel?.agent];
  if (!program) return [];
  const model = modelIn(menus, sel);
  return model?.efforts?.length ? model.efforts : program.efforts;
}

/** The level that applies: the chosen one, else the model's default. */
export function levelOf(menus, sel) {
  return sel?.effort ?? modelIn(menus, sel)?.defaultEffort ?? null;
}

/** Whether the Fast switch is offered: where the model, or an unlisted model's program, has it. */
export function fastOffered(menus, sel) {
  const program = menus?.programs?.[sel?.agent];
  if (!program) return false;
  const model = modelIn(menus, sel);
  return model ? model.fast : program.fast;
}

/**
 * What the role's button says: "Opus 5.5 · Medium", the model alone where there
 * is no level, "Select Harness" while nothing is chosen. The program's name
 * stands for a model the role leaves at the program's default.
 */
export function selectionLabel(menus, sel, roster = null) {
  if (!sel?.agent) return SELECT_HARNESS;
  const program = menus?.programs?.[sel.agent];
  const known = programOf(roster, sel.agent);
  const base = program?.name ?? known?.name ?? sel.agent;
  const model = modelIn(menus, sel);
  const name = sel.model ? (model?.name ?? sel.model) : base;
  const level = program ? levelOf(menus, sel) : sel.effort;
  return level ? `${name} · ${levelWord(level)}` : name;
}

/**
 * The rows of the model list: the models of the tab's program, or — when the
 * person has typed — every detected program's models that match, then, for a
 * word no model has as its id, one "Use <id>" row for the tab's program (the way
 * to pick a model of a program that lists none, like `pi`).
 */
export function modelRows(menus, tab, query) {
  const word = String(query ?? "").trim();
  const lower = word.toLowerCase();
  const rows = [];
  const from = lower === "" ? [tab] : menus.order;
  for (const agent of from) {
    for (const model of menus.programs[agent]?.models ?? []) {
      if (lower === "" || model.name.toLowerCase().includes(lower) || model.id.toLowerCase().includes(lower)) {
        rows.push({ agent, id: model.id, name: model.name, typed: false });
      }
    }
  }
  // "Use <word>" unless the word is already a listed model's id or name.
  const exact = rows.some((row) => row.id.toLowerCase() === lower || row.name.toLowerCase() === lower);
  if (word !== "" && !exact) {
    // A typed id is offered for the tab's program first, then for every other program that lists no
    // models (its models are typed, so a search would never find one there): the person who types
    // Codex's model while the tab says Pi must still be able to choose Codex for it.
    const targets = [tab, ...menus.order.filter((agent) => agent !== tab && (menus.programs[agent]?.models ?? []).length === 0)];
    for (const agent of targets) {
      if (menus.programs[agent]) rows.push({ agent, id: word, name: `Use ${word}`, typed: true });
    }
  }
  return rows;
}

/** The selection after a model is picked: effort and speed stay where the model has them. */
export function chooseModel(menus, sel, agent, id) {
  const next = { ...sel, agent, model: id };
  const model = modelIn(menus, next);
  const levels = levelsFor(menus, next);
  if (next.effort && !levels.includes(next.effort)) next.effort = null;
  if (!fastOffered(menus, next)) next.fast = false;
  // Another program has its own access modes: the old one is kept only if it has it.
  if (agent !== sel.agent && !(menus.programs[agent]?.perms ?? []).some((entry) => entry.id === next.perm)) next.perm = null;
  if (agent !== sel.agent && model === null) next.fast = false;
  return next;
}

/**
 * The writes that take a role from one selection to another, in the order the
 * service should hear them: program, model, effort, speed, access. A value that
 * did not change is not written; `null` takes the key out of the scope's layer
 * (it inherits again).
 */
export function selectionWrites(roleId, before, after) {
  const writes = [];
  const put = (field, value, prior) => writes.push({ key: `roles.${roleId}.${field}`, value, prior });
  const same = (field) =>
    field === "fast" ? Boolean(after.fast) === Boolean(before.fast) : (after[field] ?? null) === (before[field] ?? null);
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
  if (!same("model")) put("model", after.model ?? null, before.model ?? null);
  if (!same("effort")) put("effort", after.effort ?? null, before.effort ?? null);
  if (!same("fast")) put("fast", Boolean(after.fast), Boolean(before.fast));
  if (!same("perm")) put("perm", after.perm ?? null, before.perm ?? null);
  return writes;
}

const EFFORT_ORDER = ["minimal", "low", "medium", "high", "xhigh", "max", "ultra"];

/**
 * The repository-layer writes that make what a role INHERITS from Everywhere fit
 * the program it was just switched to. A model, level, speed or access mode the
 * new program does not offer would be refused by the service, so the repository
 * gets its own fitting value: the program's first listed model (its default one
 * where it names one), the nearest level, no speed, and its default access mode.
 * Nothing is written for a value the repository sets itself in `after`, nor when
 * the roster does not list the program (nothing to fit against).
 */
export function fittingWrites(document, roleId, after, roster) {
  const program = programOf(roster, after.agent);
  if (!program) return [];
  const rows = document?.values ?? [];
  const inherited = (field) => {
    const row = rows.find((entry) => entry.key === `roles.${roleId}.${field}`);
    if (!row) return null;
    const value = row.source === "repo_entry" ? (row.yours ?? null) : (row.value ?? null);
    return value === undefined ? null : value;
  };
  const writes = [];
  const listed = program.models ?? [];
  let model = after.model ?? null;
  const baseModel = inherited("model");
  if (!model && baseModel && listed.length > 0 && !listed.some((entry) => entry.id === baseModel)) {
    model = defaultModel(roster, after.agent) ?? listed[0].id;
    writes.push({ key: `roles.${roleId}.model`, value: model, prior: null });
  } else if (!model && baseModel) {
    model = baseModel;
  }
  const levels = effortLevels(program, model);
  const baseEffort = inherited("effort");
  if (!after.effort && baseEffort && levels.length > 0 && !levels.includes(baseEffort)) {
    const at = EFFORT_ORDER.indexOf(baseEffort);
    let pick = levels[0];
    if (at >= 0) {
      const rank = (level) => {
        const i = EFFORT_ORDER.indexOf(level);
        return i < 0 ? Infinity : Math.abs(i - at);
      };
      pick = levels.reduce((best, level) => (rank(level) < rank(best) ? level : best), levels[0]);
    }
    writes.push({ key: `roles.${roleId}.effort`, value: pick, prior: null });
  }
  const found = listed.find((entry) => entry.id === model);
  const fastOk = found ? found.fast === true : program.fast === true;
  if (!after.fast && inherited("fast") === true && !fastOk) {
    writes.push({ key: `roles.${roleId}.fast`, value: false, prior: null });
  }
  const perms = program.permissions ?? [];
  const basePerm = inherited("perm");
  if (!after.perm && basePerm && perms.length > 0 && !perms.some((entry) => entry.id === basePerm)) {
    const pick = perms.find((entry) => entry.id === program.default_permission) ?? perms[0];
    writes.push({ key: `roles.${roleId}.perm`, value: pick.id, prior: null });
  }
  return writes;
}

/**
 * What a write put back would be to leave a scope's layer as it was: the value the
 * layer itself held, or `null` (take the key out) when the value came from another
 * layer or nothing set it. Used to undo the writes of a choice whose later write
 * the service refused, so a role is never left half switched.
 */
export function priorInScope(document, key, forRepo) {
  const row = (document?.values ?? []).find((entry) => entry.key === key);
  const mine = forRepo ? "repo_entry" : "you";
  if (row && row.source === mine) return row.value ?? null;
  // The person's own value under the repo's one (the service's `yours`).
  if (!forRepo && row?.source === "repo_entry") return row.yours ?? null;
  return null;
}

/**
 * The one planner of a role's writes for the tab menu, the chat's model button
 * and any caller that has no "Applies to" control. Every write carries the layer
 * it goes to (`repo`: true for this repository's entry, false for the person's
 * own). The program and the new values go to `layer` ("repo" or "you").
 * A switch for ONE repository (`layer` "repo") writes that repository's entry only
 * and never clears the person's Everywhere values; an Everywhere switch ("you")
 * also clears the model, level, speed and access mode this repository's entry holds,
 * so the new program is not left under a value the old one chose there. Nothing is
 * ever answered with an instruction for a control the caller does not draw.
 *
 * @returns {{ writes: object[], blocked: null }}
 */
export function planRoleWrites(document, roleId, before, after, layer, roster = null) {
  const repo = layer === "repo";
  const own = selectionWrites(roleId, before, after).map((write) => ({ ...write, repo }));
  if ((after.agent ?? null) === (before.agent ?? null)) return { writes: own, blocked: null };
  if (repo) {
    // Everywhere stays as decided, so what this repository inherits must fit the
    // new program: the repository's own fitting values go in the same batch.
    const fit = fittingWrites(document, roleId, after, roster).map((write) => ({ ...write, repo: true }));
    return { writes: [...own, ...fit], blocked: null };
  }
  const rows = document?.values ?? [];
  const other = [];
  for (const field of ["model", "effort", "fast", "perm"]) {
    const key = `roles.${roleId}.${field}`;
    const row = rows.find((entry) => entry.key === key);
    const held = row?.source === "repo_entry" ? row.value : null;
    const set = held !== null && held !== undefined && held !== false;
    if (set) other.push({ key, value: field === "fast" ? false : null, prior: held, repo: true });
  }
  return { writes: [...other, ...own], blocked: null };
}

/**
 * Folds the leading repository-layer writes of a program switch into ONE write:
 * the service judges the program and the values it takes together, since each
 * alone does not fit the other (codex under the Everywhere access mode, then that
 * mode under claude). The first write carries the rest as `also` (`key`, `value`,
 * `prior`). Anything else, and a list without a repository program write, is
 * returned as it came.
 */
export function foldRepoSwitch(writes) {
  let end = 0;
  while (end < writes.length && writes[end].repo === true) end += 1;
  const head = writes.slice(0, end);
  if (head.length < 2 || !head.some((write) => write.key.endsWith(".agent"))) return writes;
  const [first, ...rest] = head;
  const also = rest.map(({ key, value, prior }) => ({ key, value, prior: prior ?? null }));
  return [{ ...first, also }, ...writes.slice(end)];
}

/**
 * Puts back what a switch wrote, as the service wants it: `done` lists the keys
 * written (`key`, `prior`, `repo`) oldest first. Newest first, each is returned
 * as a write of its prior value; the repository-layer ones are folded into ONE
 * write (the program first, the rest as `also`), because the service judges a
 * program and its values together and refuses each alone (codex under opus).
 */
export function foldUndo(done) {
  const back = [...done].reverse().map((entry) => ({ key: entry.key, value: entry.prior ?? null, prior: null, repo: entry.repo }));
  let end = 0;
  while (end < back.length && back[end].repo === true) end += 1;
  const head = back.slice(0, end);
  if (head.length < 2) return back;
  head.sort((a, b) => Number(b.key.endsWith(".agent")) - Number(a.key.endsWith(".agent")));
  const [first, ...rest] = head;
  return [{ ...first, also: rest.map(({ key, value }) => ({ key, value })) }, ...back.slice(end)];
}

/**
 * Sends one choice's writes in order through `put(key, value, forRepo)`, and puts
 * back what was already written when a later write is refused, newest first, so
 * a role is never left half switched (a program changed under its old model).
 *
 * The prior values come from `document`, the settings as read before the batch
 * (`priorInScope`). A write that got no answer (`code: "no-answer"`) is not a
 * refusal: its outcome is unknown and the service is probably restarting, so
 * nothing is sent back against it.
 *
 * @returns {Promise<{ error: Error|null, noAnswer: boolean, stuck: string[] }>}
 *   `stuck` names the keys whose putting back failed: they hold the new value.
 */
export async function sendWrites(put, document, writes, forRepo) {
  const sent = [];
  for (const write of foldRepoSwitch(writes)) {
    const where = write.repo ?? forRepo;
    try {
      await put(write.key, write.value, where, write.also ?? null);
      sent.push({ key: write.key, repo: where }, ...(write.also ?? []).map((more) => ({ key: more.key, repo: where })));
    } catch (error) {
      if (error?.code === "no-answer") return { error, noAnswer: true, stuck: [] };
      const stuck = [];
      let dead = false;
      const back = sent.map((done) => ({ key: done.key, prior: priorInScope(document, done.key, done.repo ?? forRepo), repo: done.repo ?? forRepo }));
      for (const undo of foldUndo(back)) {
        const keys = [undo.key, ...(undo.also ?? []).map((more) => more.key)];
        if (dead) {
          stuck.push(...keys);
          continue;
        }
        try {
          await put(undo.key, undo.value, undo.repo, undo.also ?? null);
        } catch (failed) {
          stuck.push(...keys);
          dead = failed?.code === "no-answer";
        }
      }
      return { error, noAnswer: false, stuck };
    }
  }
  return { error: null, noAnswer: false, stuck: [] };
}

/**
 * The line a failed `sendWrites` draws under the rows: the service's own words,
 * then what that leaves. No answer may have written part of the switch; a
 * putting back that failed names the keys still holding the new value.
 */
export function switchFailure(sent, why) {
  if (sent.noAnswer) {
    return `${why} Part of the switch may have been saved: check the program in Settings once the service is back.`;
  }
  if (sent.stuck.length > 0) {
    return `${why} (and putting ${sent.stuck.join(", ")} back was refused too; it still holds the new value)`;
  }
  return why;
}

/**
 * The program a Reviewer's "Use other CLI" switches to: an installed program of
 * another vendor than the worker's, the first the roster lists; null when the
 * reviewer already is one or there is none (the button is then not drawn).
 */
export function otherCli(document, roster) {
  const worker = textOf(rowsOf(document).get("roles.worker.agent"));
  const reviewer = textOf(rowsOf(document).get("roles.reviewer.agent"));
  const vendor = programOf(roster, worker)?.vendor ?? null;
  if (vendor === null) return null;
  if (reviewer !== null && programOf(roster, reviewer)?.vendor !== vendor) return null;
  return detectedPrograms(roster).find((program) => program.vendor !== vendor)?.id ?? null;
}

/**
 * Whether a coordinator is running now, from `GET /api/state`'s `live_agents`.
 * A state that does not say (an older service) counts as running, so the notice
 * errs towards offering the restart.
 */
export function coordinatorRunning(state) {
  if (!Array.isArray(state?.live_agents)) return true;
  return state.live_agents.some(
    (agent) => agent.role === "coordinator" && !agent.ended_ms && agent.state !== "done",
  );
}

/**
 * Whether the inline "restart the coordinator" notice shows: the coordinator's
 * program, model, effort, speed or access was changed here since it started, and
 * one is running. Nothing else shows it.
 */
export function restartNotice({ changed, running }) {
  return Boolean(changed) && Boolean(running);
}

/** The keys of a role a repository sets for itself (what "Reset" would put back). */
export function repoKeysOf(document, roleId) {
  return (document?.values ?? [])
    .filter((row) => row.source === "repo_entry" && String(row.key).startsWith(`roles.${roleId}.`))
    .map((row) => row.key);
}

/** The shared key a popup answers on, read by the Settings window: `{ key, field, value, at }`. */
export const PICK_KEY = "shprd.settings.pick";

/** The model menu's width, and its height at its tallest: border and padding, the program dropdown, search, heading, 8 rows, rule, Reasoning, Fast, Permissions, a note. */
export const MENU_W = 460;
export const MENU_H = 2 + 10 + 34 + 36 + 26 + 8 * 31 + 20 + 9 + 26 + 34 + 31 + 31;

/**
 * The popup's height for these menus: as tall as the menu gets for the longest
 * model list a tab has (at most 8 rows, then it scrolls), so the transparent
 * popup is not much taller than what it shows and a click beside the menu
 * reaches the page.
 */
export function menuHeight(menus, { light = false, none = false } = {}) {
  // The program list takes the models' place while it is open, so it counts too.
  const longest = Math.max(1, menus.order.length, ...menus.order.map((id) => menus.programs[id].models.length));
  const full = MENU_H - (8 - Math.min(8, longest)) * 31;
  // A light menu has no rule, Reasoning, Fast or Permissions.
  const lighter = light ? full - (9 + 26 + 34 + 31 + 31) : full;
  return lighter + (none ? 31 : 0);
}

/**
 * The words a model button shows for a selection: "Opus 5.5 · Medium", the model's
 * name and the reasoning level that applies (Shepherdr's chat button), "Fast"
 * after them when it is on. A model the catalog does not list shows its id; no
 * model at all shows the program's name.
 */
export function pickLabel(menus, sel) {
  if (!sel?.agent) return "";
  const program = menus?.programs?.[sel.agent];
  const model = modelIn(menus, sel);
  // A model the catalog does not list shows its own name, not its provider path (`pi`'s ids are paths).
  const name = model?.name ?? (sel.model ? String(sel.model).split("/").pop() : null) ?? program?.name ?? sel.agent;
  const level = levelOf(menus, sel);
  return [name, level ? levelWord(level) : null, sel.fast ? "Fast" : null].filter(Boolean).join(" · ");
}
