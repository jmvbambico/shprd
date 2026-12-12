// Agents, in Shepherdr's shape: one compact row a role — its name (click it to
// rename in place) and one line about it, and a single "<Model> · <Effort>" button
// that opens the model menu. Workers and reviewers hold a chain of program lines
// (Add / remove, a gutter that joins them in order); one note at the bottom says
// how a chain is walked.
//
// Mirrors the Herdr desktop's `shprd-settings` Agents page. The roles and their
// words are the service's answer to `GET /api/settings`; the programs and their
// models are `GET /api/roster`'s, and the model menu's tabs are only the programs
// installed on this machine. A refused write (a cross-vendor review, say) is shown
// as the service's own sentence.

import { useRef, useState } from "react";

import type { SettingsState } from "./useSettings";
import {
  forRepo,
  roles,
  withRole,
  withoutRole,
  type Role,
  type ScopeId,
} from "./model";
import { cleanTitle } from "../roles";
import { ModelMenu } from "./Dropdown";
import {
  CHAIN_NOTE,
  hasLines,
  everywhereView,
  fitSelection,
  repoNote,
  lineLabel,
  lineWrites,
  switchWrites,
  menusOf,
  newLine,
  nextLineProgram,
  otherCli,
  reviewBlocks,
  reviewModelBlocks,
  repoKeysOf,
  roleSelection,
  selectionLabel,
  withLine,
  workerLines,
  type Selection,
} from "./menu";

/** The Agents page. */
export function AgentsPage({
  state,
  scope,
}: {
  state: SettingsState;
  scope: ScopeId;
}) {
  const list = roles(state.settings, state.roster);
  const [adding, setAdding] = useState<string | null>(null);
  const busy = state.writing !== null;
  const menus = menusOf(state.roster);

  async function addRole() {
    const order = withRole(state.settings, adding ?? "");
    if (!order) {
      state.refuse("roles.order", new Error("a role id is letters, digits, `-` or `_`, and one no role has yet"));
      return;
    }
    if (await state.write("roles.order", order, forRepo(scope))) {
      setAdding(null);
    }
  }

  return (
    <div className="spage" data-page="agents">
      <h2 className="spage-title">Agents</h2>
      {list.map((role) => (
        <RoleRow key={role.id} role={role} state={state} scope={scope} busy={busy} menus={menus} />
      ))}
      {adding === null ? (
        <button type="button" className="link add-role" onClick={() => setAdding("")}>
          Add a role
        </button>
      ) : (
        <form
          className="add-form"
          onSubmit={(event) => {
            event.preventDefault();
            void addRole();
          }}
        >
          <input
            className="input"
            aria-label="Role id"
            placeholder="role id, e.g. docs"
            autoFocus
            value={adding}
            onChange={(event) => setAdding(event.target.value)}
          />
          <button type="submit" className="link" disabled={busy}>
            Add
          </button>
          <button type="button" className="link" onClick={() => setAdding(null)}>
            Cancel
          </button>
        </form>
      )}
      <p className="snote chain-note">{CHAIN_NOTE}</p>
    </div>
  );
}

/** The role's name: click it (or the pencil) to edit in place; Enter saves, Esc cancels, empty is the built-in name. */
function RoleName({
  role,
  onCommit,
}: {
  role: Role;
  onCommit: (text: string) => Promise<boolean>;
}) {
  const [editing, setEditing] = useState(false);
  const [text, setText] = useState("");
  const cancelled = useRef(false);

  function start() {
    cancelled.current = false;
    setText(role.title);
    setEditing(true);
  }
  function finish() {
    if (!cancelled.current && text !== role.title) {
      // The field stays open until the write answered: a refused name is still
      // there to send again (or to cancel with Esc), not lost.
      void onCommit(text).then((stored) => {
        if (stored) {
          setEditing(false);
        }
      });
      return;
    }
    setEditing(false);
  }
  if (editing) {
    return (
      <input
        className="input role-name-input"
        aria-label={`${role.title} name`}
        placeholder={role.name.fallback}
        autoFocus
        value={text}
        onChange={(event) => setText(event.target.value)}
        onBlur={finish}
        onKeyDown={(event) => {
          if (event.key === "Enter") {
            event.preventDefault();
            event.currentTarget.blur();
          } else if (event.key === "Escape") {
            // Esc leaves the field and writes nothing; it does not close the window.
            event.stopPropagation();
            cancelled.current = true;
            event.currentTarget.blur();
          }
        }}
      />
    );
  }
  return (
    <button type="button" className="role-name" aria-label={`Rename ${role.title}`} onClick={start}>
      <span className="role-title">{role.title}</span>
      <span className="role-pencil" aria-hidden="true">
        ✎
      </span>
    </button>
  );
}

function RoleRow({
  role,
  state,
  scope,
  busy,
  menus,
}: {
  role: Role;
  state: SettingsState;
  scope: ScopeId;
  busy: boolean;
  menus: ReturnType<typeof menusOf>;
}) {
  const repo = forRepo(scope);
  // Everywhere is the person's own layer alone: a repository's values are shown as a note, never judged against.
  const doc = repo ? state.settings : everywhereView(state.settings);
  const sel = roleSelection(doc, role.id);
  const mine = repoKeysOf(state.settings, role.id).length > 0;
  const other = role.id === "reviewer" ? otherCli(doc, state.roster) : null;
  const [restarting, setRestarting] = useState<"working" | "done" | string | null>(null);

  const word = role.title.replace(/\s*\(s\)\s*$/, "").toLowerCase();
  async function choose(picked: Selection) {
    const next = fitSelection(doc, state.roster, role.id, sel, picked);
    await state.writeAll(switchWrites(doc, state.roster, role.id, sel, next, repo), repo, {
      label: lineLabel(menus, next, state.roster),
      role: word,
    });
  }
  async function restartNow() {
    setRestarting("working");
    const failed = await state.restartCoordinator();
    setRestarting(failed === null ? "done" : `failed:${failed}`);
    if (failed === null) {
      setTimeout(() => setRestarting((now) => (now === "done" ? null : now)), 2000);
    }
  }
  const loading = state.roster === null;
  const none = !loading && menus.order.length === 0;
  const chained = hasLines(role.id);
  const lines = chained ? workerLines(doc, role.id) : [];
  const canAdd = chained && lines.length > 0 && nextLineProgram(doc, state.roster, role.id) !== null;
  async function setLines(next: Selection[], changed: Selection | null = null) {
    await state.writeAll(
      lineWrites(doc, role.id, next, state.roster, repo),
      repo,
      changed === null ? undefined : { label: lineLabel(menus, changed, state.roster), role: word },
    );
  }
  async function addLine() {
    const line = newLine(doc, state.roster, role.id);
    if (line !== null) {
      await setLines([...lines, line]);
    }
  }
  const showNotice = role.kind === "coordinator" && (state.coordinatorRunning || restarting !== null);

  return (
    <section className="role-row" data-role={role.id} aria-label={role.title}>
      <div className="role-main">
        <div className="srow-words">
          <div className="role-line">
            <RoleName
              role={role}
              onCommit={(text) => state.write(role.name.key, cleanTitle(text) === "" ? null : cleanTitle(text), repo)}
            />
            {role.readonly ? <span className="role-kind">reads only</span> : null}
            {role.custom ? <span className="badge">custom</span> : null}
            {mine ? <span className="badge">repo</span> : null}
          </div>
          {role.about !== "" ? <div className="srow-about">{role.about}</div> : null}
          {!repo && repoNote(state.settings, state.roster, role.id, role.title) !== null ? (
            <div className="srow-about" data-testid={`repo-note-${role.id}`}>
              {repoNote(state.settings, state.roster, role.id, role.title)}
            </div>
          ) : null}
        </div>
        <div className="role-controls">
          {mine && scope === "repo" ? (
            <button
              type="button"
              className="link"
              aria-label={`Reset ${role.id}`}
              disabled={busy}
              onClick={() => {
                void state.writeAll(
                  repoKeysOf(state.settings, role.id).map((key) => ({ key, value: null })),
                  true,
                );
              }}
            >
              Reset
            </button>
          ) : null}
          {/* buttons beside the lines sit to their left, so the ⌄ column never moves */}
          {other !== null ? (
            <button
              type="button"
              className="btn plain"
              disabled={busy}
              onClick={() =>
                void choose({ agent: other, model: null, effort: null, fast: false, perm: null })
              }
            >
              Use other CLI
            </button>
          ) : null}
          {role.custom ? (
            <button
              type="button"
              className="btn plain"
              disabled={busy}
              onClick={() => void state.write("roles.order", withoutRole(state.settings, role.id), repo)}
            >
              Remove
            </button>
          ) : null}
          {chained ? (
            <div className="role-lines" data-chain={lines.length > 1 ? "true" : "false"}>
              {(lines.length > 0 ? lines : [sel]).map((line, at) => (
                <div className="role-line-row" key={at}>
                  {lines.length > 1 ? (
                    <span className="chain-gutter" aria-hidden="true" data-step={at + 1}>
                      <span className="chain-dot">{at + 1}</span>
                    </span>
                  ) : null}
                  <ModelMenu
                    label={`${role.title} program ${at + 1}`}
                    shown={loading ? "Loading…" : none ? "No program found" : lineLabel(menus, line, state.roster)}
                    menus={menus}
                    sel={line}
                    disabled={loading || none}
                    onOpen={() => void state.reloadRoster()}
                    taken={lines.filter((_, i) => i !== at).map((other) => other.agent ?? "")}
                    blocked={reviewBlocks(doc, state.roster, role.id, at)}
                    blockedModels={reviewModelBlocks(doc, state.roster, role.id, at)}
                    onChange={(picked) => {
                      const old = (lines.length > 0 ? lines : [sel])[at] ?? null;
                      const next = fitSelection(doc, state.roster, role.id, old, picked, at > 0);
                      void setLines(withLine(lines.length > 0 ? lines : [sel], at, next), next);
                    }}
                  />
                  <span className="x-slot">
                    {lines.length > 1 ? (
                      <button
                        type="button"
                        className="link"
                        aria-label={`Remove program ${at + 1}`}
                        disabled={busy}
                        onClick={() => void setLines(withLine(lines, at, null))}
                      >
                        ×
                      </button>
                    ) : null}
                  </span>
                </div>
              ))}
              {canAdd ? (
                <div className="role-add" data-single={lines.length < 2 ? "true" : "false"}>
                  <button type="button" className="link" aria-label="Add New +" disabled={busy} onClick={() => void addLine()}>
                    <span>Add New</span>
                    <span className="x-slot add-slot" aria-hidden="true">
                      +
                    </span>
                  </button>
                </div>
              ) : null}
            </div>
          ) : (
            <div className="role-lines">
              <div className="role-line-row">
                <ModelMenu
                  label={`${role.title} model`}
                  shown={loading ? "Loading…" : none ? "No program found" : selectionLabel(menus, sel, state.roster)}
                  menus={menus}
                  sel={sel}
                  disabled={loading || none}
                  onOpen={() => void state.reloadRoster()}
                  onChange={(next) => void choose(next)}
                />
                <span className="x-slot" />
              </div>
            </div>
          )}
        </div>
      </div>
      {showNotice ? (
        <div className="restart-notice" role="status">
          <span className={restarting?.startsWith("failed:") ? "tone-red" : ""}>
            {restarting === "working"
              ? "Restarting…"
              : restarting === "done"
                ? "Restarted"
                : restarting?.startsWith("failed:")
                  ? restarting.slice(7)
                  : state.restartNotice
                    ? "Applies when the coordinator next starts."
                    : ""}
          </span>
          {restarting !== "working" && restarting !== "done" ? (
            <button type="button" className="link" onClick={() => void restartNow()}>
              Restart the coordinator now
            </button>
          ) : null}
        </div>
      ) : null}
    </section>
  );
}
