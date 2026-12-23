// The Tasks screen: the run's board, one row a task, grouped by the word shprd's
// rules give it, with the person's own verbs on each row and a form that adds a
// task.
//
// It mirrors the Herdr desktop's Tasks panel (`host/herdr-desktop/mods/shprd-tasks`):
// a search field, a filter row (All statuses, then the chips that have rows, then
// More), folding groups with "For you" on top and Done as one quiet line, a
// two-line row with its glyph and its one act. The service derives every word;
// nothing here decides what a task is doing.
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `mods/tasks/main.js` (the header, the filter row, the grouped list)
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik

import { useCallback, useEffect, useId, useMemo, useRef, useState, type FormEvent } from "react";

import { ApiError, type ApiClient } from "../api/client";
import type { NewTaskDto, TaskDto, TaskModeDto } from "../gen";
import { APPROVE_NOTE, counts, filterChips, isLive, listView, look, modeLabel, newTask, prSummary, progressOf, ref, rowActions, secondLine, STATUS } from "./board";
import { InlinePassword } from "../screens/InlinePassword";
import { Glyph } from "./Glyph";
import { reason, type Board } from "./useBoard";

/** What the screen needs. */
export interface TasksScreenProps {
  /** The one client every screen calls. */
  client: ApiClient;
  /** The live board. */
  board: Board;
  /** Opens a task's thread. */
  onOpen: (id: string) => void;
  /** Opens the coordinator's chat: a run-wide need has its card there. */
  onCoordinator?: () => void;
  /** Opens a task's Accept card. */
  onReview: (id: string) => void;
  /** Opens the card on its Drop step. */
  onDrop?: (id: string) => void;
  /** Counts the passwords entered again: a row verb the service refused for a stale one is sent once more on each. */
  reauthed?: number;
  /** Counts the times the password prompt was dismissed; a verb waiting on it is dropped. */
  reauthCancelled?: number;
}

/** Reads one remembered value; storage may be missing or throw. */
function load<T>(key: string, fallback: T): T {
  try {
    const raw = globalThis.localStorage?.getItem(`tasks.${key}`);
    return raw === null || raw === undefined ? fallback : (JSON.parse(raw) as T);
  } catch {
    return fallback;
  }
}

/** Remembers one value; a storage that refuses is not an error. */
function save(key: string, value: unknown): void {
  try {
    globalThis.localStorage?.setItem(`tasks.${key}`, JSON.stringify(value));
  } catch {
    // The screen works the same, it just forgets on reload.
  }
}

/** The Tasks screen. */
export function TasksScreen({ client, board, onOpen, onCoordinator, onReview, onDrop, reauthed = 0, reauthCancelled = 0 }: TasksScreenProps) {
  const { state } = board;
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<string>(() => load("filter", "all"));
  const [shut, setShut] = useState<ReadonlySet<string>>(() => new Set(load<string[]>("shut", [])));
  const [doneOpen, setDoneOpen] = useState<boolean>(() => load<boolean>("doneopen", false));
  const [allDone, setAllDone] = useState<boolean>(() => load<boolean>("alldone", false));
  const [moreOpen, setMoreOpen] = useState(false);
  const [adding, setAdding] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const [olderOpen, setOlderOpen] = useState(false);
  // Start run: the id proposed to the person, set while their confirm is awaited.
  const [proposed, setProposed] = useState<string | null>(null);
  const [starting, setStarting] = useState(false);
  // A row verb in flight: a second click on the same task posts nothing.
  const sending = useRef(new Set<string>());

  // The passes over the tasks run when the board or a choice changed, not on
  // every paint (audit D44): a 304 keeps the very board, so nothing reruns.
  const tally = useMemo(() => counts(state), [state]);
  const chips = useMemo(() => filterChips(state), [state]);
  // A chip kept for a word nobody is in any more would show an empty list: fall back.
  const known = [...chips.primary, ...chips.more].some((c) => c.key === filter);
  const active = known ? filter : "all";
  const view = useMemo(
    () => listView(state, { query, filter: active, shut, doneOpen, allDone, olderOpen }),
    [state, query, active, shut, doneOpen, allDone, olderOpen],
  );
  const searching = query.trim() !== "";
  const nothing = view.groups.length === 0 && view.doneLine === null;

  const fold = useCallback((key: string) => {
    setShut((held) => {
      const next = new Set(held);
      if (!next.delete(key)) {
        next.add(key);
      }
      save("shut", [...next]);
      return next;
    });
  }, []);

  function pick(key: string) {
    setFilter(key);
    setMoreOpen(false);
    save("filter", key);
  }

  // The verb the service refused for a stale password: sent again once the person
  // has entered it, so the tap they made is not lost.
  const refused = useRef<{ task: TaskDto; action: "task.start" | "task.retry" | "task.reopen" | "task.stop" | "task.accept" } | null>(null);
  const seen = useRef(reauthed);
  useEffect(() => {
    if (reauthed === seen.current) {
      return;
    }
    seen.current = reauthed;
    const again = refused.current;
    refused.current = null;
    if (again) {
      void verb(again.task, again.action);
    }
    // `verb` closes over the board only through `reload`; the count is the trigger.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [reauthed]);

  // A dismissed prompt cancels the verb it was asked for: a later login sends nothing.
  const cancelledSeen = useRef(reauthCancelled);
  useEffect(() => {
    if (reauthCancelled !== cancelledSeen.current) {
      cancelledSeen.current = reauthCancelled;
      refused.current = null;
    }
  }, [reauthCancelled]);

  async function verb(task: TaskDto, action: "task.start" | "task.retry" | "task.reopen" | "task.stop" | "task.accept") {
    if (sending.current.has(task.id)) {
      return;
    }
    sending.current.add(task.id);
    setActionError(null);
    try {
      await client.action({ kind: action, task: task.id });
      await board.reload();
    } catch (failure) {
      if (failure instanceof ApiError && failure.code === "reauth") {
        refused.current = { task, action };
      }
      setActionError(`${action} ${task.id}: ${reason(failure)}`);
    } finally {
      sending.current.delete(task.id);
    }
  }

  /** The person's click on Start run's confirm: the service cuts the branch and starts the run. */
  async function startRun(runId: string) {
    setStarting(true);
    setActionError(null);
    try {
      await client.action({ kind: "run.start", run_id: runId });
      setProposed(null);
      await board.reload();
    } catch (failure) {
      setActionError(`run.start ${runId}: ${reason(failure)}`);
    } finally {
      setStarting(false);
    }
  }

  const [pausing, setPausing] = useState(false);
  async function togglePause(paused: boolean) {
    setPausing(true);
    setActionError(null);
    try {
      await client.action({ kind: paused ? "run.resume" : "run.pause" });
      await board.reload();
    } catch (failure) {
      setActionError(`${paused ? "Resume" : "Pause"}: ${reason(failure)}`);
    } finally {
      setPausing(false);
    }
  }

  // Approve & merge on the integration pull request's row.
  const [approving, setApproving] = useState(false);
  async function approvePr(head: string) {
    setApproving(true);
    setActionError(null);
    try {
      await client.action({ kind: "run.approve_pr", head });
      await board.reload();
    } catch (failure) {
      setActionError(`Approve & merge: ${reason(failure)}`);
    } finally {
      setApproving(false);
    }
  }

  // Close run / End run: which confirm is open, and whether its verb is running.
  const [ending, setEnding] = useState<"close" | "end" | null>(null);
  const [ended, setEnded] = useState(false);
  const runEnd = board.state?.run_end;
  async function endRun() {
    if (ending === null) {
      return;
    }
    setEnded(true);
    setActionError(null);
    try {
      await client.action(
        ending === "close" ? { kind: "run.close" } : { kind: "run.end", tasks: (runEnd?.leaves ?? []).map((left) => left.task) },
      );
      setEnding(null);
      await board.reload();
    } catch (failure) {
      setActionError(`${ending === "close" ? "Close run" : "End run"}: ${reason(failure)}`);
    } finally {
      setEnded(false);
    }
  }

  return (
    <section className="card tasks" aria-labelledby="screen-heading">
      <header className="tasks-head">
        <h1 id="screen-heading" className="tasks-title">
          Tasks
        </h1>
        {tally.needs > 0 ? (
          <span className="count-badge" data-tone="amber" aria-label={`${tally.needs} need you`}>
            {tally.needs}
          </span>
        ) : null}
        {tally.ready > 0 ? (
          <span className="count-badge" data-tone="green" aria-label={`${tally.ready} ready`}>
            {tally.ready}
          </span>
        ) : null}
        {board.state?.paused ? (
          <span className="count-badge" data-tone="amber" role="status">
            Paused
          </span>
        ) : null}
        <span className="grow" />
        {board.state !== null && !board.state.finished ? (
          <button
            type="button"
            className="quiet-text"
            disabled={pausing}
            title={
              board.state.paused
                ? "Start and land tasks again"
                : "Stop starting new tasks and landing; running workers keep going"
            }
            onClick={() => void togglePause(board.state?.paused === true)}
          >
            {board.state.paused ? "Resume" : "Pause"}
          </button>
        ) : null}
        {runEnd?.can_close ? (
          <button type="button" className="quiet-text" onClick={() => setEnding("close")}>
            Close run
          </button>
        ) : null}
        {runEnd && runEnd.leaves.length > 0 ? (
          <button
            type="button"
            className="quiet-text"
            title="End the run now and keep the branches of what it leaves"
            onClick={() => setEnding("end")}
          >
            End run (keep branches)
          </button>
        ) : null}
        {!adding ? (
          <button type="button" className="icon-button" aria-label="Add a task" onClick={() => setAdding(true)}>
            +
          </button>
        ) : null}
      </header>

      {ending !== null && runEnd ? (
        <div className="note" data-testid="end-run">
          {ending === "close" ? (
            <p>
              Close run {board.state?.run?.id}? Every task landed or was dropped, so nothing is left behind.
              {runEnd.close_note ? ` ${runEnd.close_note}.` : ""}
            </p>
          ) : (
            <>
              <p>End run {board.state?.run?.id} and leave these tasks? Their branches are kept.</p>
              <ul>
                {runEnd.leaves.map((left) => (
                  <li key={left.task}>
                    {left.task} ({left.status}, {left.branch ? `branch ${left.branch}` : "no branch: it never started"})
                  </li>
                ))}
              </ul>
            </>
          )}
          <button type="button" className="quiet-text" disabled={ended} onClick={() => void endRun()}>
            {ending === "close" ? "Confirm close run" : "Confirm end run"}
          </button>
          <button type="button" className="quiet-text" disabled={ended} onClick={() => setEnding(null)}>
            Cancel
          </button>
        </div>
      ) : null}

      <div className="tasks-search">
        <span aria-hidden="true" className="tasks-search-glyph">
          ⌕
        </span>
        <input
          type="search"
          className="tasks-search-input"
          placeholder="Filter tasks"
          aria-label="Filter tasks"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Escape") {
              setQuery("");
            }
          }}
        />
        {query !== "" ? (
          <button type="button" className="quiet-text" onClick={() => setQuery("")}>
            × Clear
          </button>
        ) : null}
      </div>

      <div className="tasks-filter" role="group" aria-label="Filter by status">
        <Chip on={active === "all"} onClick={() => pick("all")}>
          All statuses
        </Chip>
        {chips.primary.map((chip) => (
          <Chip key={chip.key} on={active === chip.key} count={chip.count} onClick={() => pick(chip.key)}>
            {chip.word}
          </Chip>
        ))}
        {chips.more.length > 0 ? (
          <Chip
            on={moreOpen || chips.more.some((c) => c.key === active)}
            onClick={() => setMoreOpen((open) => !open)}
            expanded={moreOpen}
          >
            {chips.more.find((c) => c.key === active)?.word ?? "More ⌄"}
          </Chip>
        ) : null}
      </div>
      {moreOpen ? (
        <ul className="tasks-more" aria-label="More statuses">
          {chips.more.map((chip) => (
            <li key={chip.key}>
              <button type="button" aria-pressed={active === chip.key} onClick={() => pick(chip.key)}>
                <span>{chip.word}</span>
                <span className="dim">{chip.count}</span>
              </button>
            </li>
          ))}
        </ul>
      ) : null}

      <div className="tasks-body">
        {board.stale && board.state !== null ? (
          <p className="tasks-stale" role="status">
            Can't reach shprd, retrying…
            {board.updatedAt !== null
              ? ` Showing the board as of ${new Date(board.updatedAt).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" })}.`
              : ""}
          </p>
        ) : null}
        {actionError !== null ? (
          <p className="tasks-wrong" role="alert">
            {actionError}
          </p>
        ) : null}
        {adding ? (
          <AddTask
            client={client}
            known={(board.state?.tasks ?? []).filter(isLive).map((task) => task.id)}
            onDone={async () => {
              setAdding(false);
              await board.reload();
            }}
            onCancel={() => setAdding(false)}
          />
        ) : null}

        {board.phase === "loading" ? (
          <p className="note" aria-busy="true">
            Reading the board…
          </p>
        ) : board.phase === "error" ? (
          <div className="note" role="alert">
            <p>{board.error}</p>
            <p className="dim">Start it with `shprd serve`, then this fills in.</p>
            <button type="button" className="quiet-text" onClick={() => void board.reload()}>
              Try again
            </button>
          </div>
        ) : state !== null && state.run === null ? (
          <div className="note" data-testid="start-run">
            <p>No run is open.</p>
            {proposed === null ? (
              <button type="button" className="quiet-text" onClick={() => setProposed(`r${Math.floor(Date.now() / 1000)}`)}>
                Start run
              </button>
            ) : (
              <>
                <p className="dim">
                  Start run {proposed}? It cuts integration/{proposed} from the release target, pushes it and starts the run on it.
                </p>
                <button type="button" className="quiet-text" disabled={starting} onClick={() => void startRun(proposed)}>
                  Confirm start run
                </button>
                <button type="button" className="quiet-text" disabled={starting} onClick={() => setProposed(null)}>
                  Cancel
                </button>
              </>
            )}
          </div>
        ) : (state?.tasks ?? []).length === 0 && view.groups.length === 0 && !searching ? (
          <div className="note">
            <p>No tasks yet.</p>
            <p className="dim">Add one with + above; the engine starts it when it may.</p>
          </div>
        ) : nothing ? (
          <p className="note">{searching ? `No tasks match “${query.trim()}”.` : "Nothing here."}</p>
        ) : (
          <>
            {view.groups.map((group) => {
              const isDone = group.key === "done";
              const headable = !group.flat && !searching;
              return (
                <section key={group.key} className="tasks-group" data-group={group.key}>
                  <h2 className="tasks-group-head" data-top={group.top}>
                    {headable ? (
                      <button
                        type="button"
                        aria-expanded={!group.shut}
                        onClick={() => {
                          if (isDone) {
                            setDoneOpen(false);
                            save("doneopen", false);
                          } else if (group.key === "older") {
                            setOlderOpen((open) => !open);
                          } else {
                            fold(group.key);
                          }
                        }}
                      >
                        <span className="chev" aria-hidden="true">
                          {group.shut ? "›" : "⌄"}
                        </span>
                        <span className="tasks-group-label">{group.label}</span>
                        <span className="dim">{group.count}</span>
                      </button>
                    ) : (
                      <span className="tasks-group-plain">
                        <span className="tasks-group-label">{group.label}</span>
                        <span className="dim">{group.count}</span>
                      </span>
                    )}
                  </h2>
                  {group.shut ? null : (
                    <ul className="tasks-rows">
                      {group.tasks.map((task) => (
                        <TaskRow key={task.id} task={task} onOpen={onOpen} onReview={onReview} onDrop={onDrop} onVerb={verb} />
                      ))}
                      {(group.runWide ?? []).map((need) => (
                        <li key={`run-wide:${need.key}`} className="task-row" data-status="needs_you" data-row="run-wide">
                          <button type="button" className="task-row-main" onClick={onCoordinator}>
                            <span className="task-row-glyph">
                              <Glyph shape={STATUS.needs_you.glyph} tone={STATUS.needs_you.tone} label="Needs you" />
                            </span>
                            <span className="task-row-text">
                              <span className="task-row-title">{need.text}</span>
                              {need.sub ? (
                                <span className="task-row-line">
                                  <span className="task-row-says">{need.sub}</span>
                                </span>
                              ) : null}
                            </span>
                          </button>
                          <button type="button" className="pill" aria-label={`Open the chat for ${need.text}`} onClick={onCoordinator}>
                            Open chat
                          </button>
                        </li>
                      ))}
                      {group.integration ? (
                        <li className="task-row" data-status="needs_you" data-row="integration-pr">
                          <span className="task-row-main">
                            <span className="task-row-text">
                              <span className="task-row-title">
                                {group.integration.url ? (
                                  <a href={group.integration.url} target="_blank" rel="noreferrer">
                                    Review the pull request into {group.integration.base}
                                  </a>
                                ) : (
                                  <>Review the pull request into {group.integration.base}</>
                                )}
                              </span>
                              <span className="task-row-line">
                                <span className="task-row-says">{prSummary(group.integration)}</span>
                              </span>
                              <span className="task-row-line">
                                <span className="task-row-says">{APPROVE_NOTE}</span>
                              </span>
                            </span>
                          </span>
                          {group.integration.head ? (
                            <button
                              type="button"
                              className="pill"
                              disabled={approving}
                              onClick={() => void approvePr(group.integration?.head ?? "")}
                            >
                              {approving ? "Merging…" : "Approve & merge"}
                            </button>
                          ) : null}
                          {group.integration.url ? (
                            <a className="pill" href={group.integration.url} target="_blank" rel="noreferrer">
                              Open on GitHub
                            </a>
                          ) : null}
                        </li>
                      ) : null}
                    </ul>
                  )}
                  {!group.shut && isDone && group.more ? (
                    <button
                      type="button"
                      className="tasks-done-more"
                      onClick={() => {
                        setAllDone(!allDone);
                        save("alldone", !allDone);
                      }}
                    >
                      {allDone ? "Show less" : `Show ${group.cut} more`}
                    </button>
                  ) : null}
                </section>
              );
            })}
            {view.doneLine !== null ? (
              <button
                type="button"
                className="tasks-done-line"
                onClick={() => {
                  setDoneOpen(true);
                  save("doneopen", true);
                }}
              >
                <span className="chev" aria-hidden="true">
                  ›
                </span>
                {view.doneLine.label}
              </button>
            ) : null}
          </>
        )}
      </div>
    </section>
  );
}

/** One filter chip. */
function Chip({
  on,
  count = 0,
  expanded,
  onClick,
  children,
}: {
  on: boolean;
  count?: number;
  expanded?: boolean;
  onClick: () => void;
  children: string;
}) {
  return (
    <button
      type="button"
      className="chip"
      aria-pressed={expanded === undefined ? on : undefined}
      aria-expanded={expanded}
      data-on={on}
      onClick={onClick}
    >
      {children}
      {count > 0 ? <span className="dim">{count}</span> : null}
    </button>
  );
}

/** One task: a two-line row, its glyph at the left, the act at the end. */
function TaskRow({
  task,
  onOpen,
  onReview,
  onDrop,
  onVerb,
}: {
  task: TaskDto;
  onOpen: (id: string) => void;
  onReview: (id: string) => void;
  onDrop?: (id: string) => void;
  onVerb: (task: TaskDto, action: "task.start" | "task.retry" | "task.reopen" | "task.stop" | "task.accept") => void;
}) {
  const shape = look(task);
  const acts = rowActions(task);
  const mains = acts.filter((a) => a.id !== "drop");
  const drop = acts.find((a) => a.id === "drop");
  return (
    <li className="task-row" data-status={task.derived.status} data-spent={task.accept_anyway === true ? "true" : undefined}>
      <button type="button" className="task-row-main" onClick={() => onOpen(task.id)}>
        <span className="task-row-glyph">
          <Glyph shape={shape.glyph} tone={shape.tone} progress={progressOf(task)} label={shape.word} />
        </span>
        <span className="task-row-text">
          <span className="task-row-title">{task.title || task.id}</span>
          <span className="task-row-line">
            <span className="mono dim">{ref(task.id)}</span>
            {modeLabel(task) ? (
              <span className="task-mode" data-mode={task.mode}>
                {modeLabel(task)}
              </span>
            ) : null}
            <span className="task-row-says">{secondLine(task)}</span>
          </span>
          {task.accept_anyway === true && (task.spent_findings ?? []).length > 0 ? (
            <span className="task-row-findings" aria-label={`Remaining findings for ${task.id}`}>
              {(task.spent_findings ?? []).map((line) => (
                <span key={line} className="task-row-finding">
                  {line}
                </span>
              ))}
            </span>
          ) : null}
        </span>
      </button>
      {mains.map((act) => (
        <button
          key={act.id}
          type="button"
          className="pill"
          data-act={act.id}
          aria-label={`${act.label} ${task.id}`}
          onClick={() => {
            if (act.action === null) {
              onReview(task.id);
            } else {
              onVerb(task, act.action);
            }
          }}
        >
          {act.label}
        </button>
      ))}
      {drop && onDrop ? (
        <button
          type="button"
          className="pill"
          aria-label={`${drop.label} ${task.id}`}
          onClick={() => onDrop(task.id)}
        >
          {drop.label}
        </button>
      ) : null}
    </li>
  );
}

/**
 * The add-task form: a title, the paths it may change, and what must be true when
 * it is done. It says why it cannot be sent yet instead of failing after the press.
 */
function AddTask({
  client,
  known,
  onDone,
  onCancel,
}: {
  client: ApiClient;
  /** The ids of the tasks on the board, which "After" may name. */
  known: readonly string[];
  onDone: () => Promise<void>;
  onCancel: () => void;
}) {
  const [title, setTitle] = useState("");
  const [scope, setScope] = useState("");
  const [acceptance, setAcceptance] = useState("");
  const [after, setAfter] = useState("");
  const [mode, setMode] = useState<TaskModeDto>("code");
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // The one request a stale password refused: sent once after the login the field takes.
  const [held, setHeld] = useState<NewTaskDto | null>(null);
  const id = useId();
  const check = newTask({ title, scope, acceptance, deps: after, mode }, known);

  /** Enter (or the form's submit) adds and starts; Ctrl+S, or the second button, only adds. */
  async function submit(event: FormEvent, start = true) {
    event.preventDefault();
    if (sending) {
      return;
    }
    if (!check.ready) {
      setError(check.why);
      return;
    }
    await post({
      title: check.title,
      scope: check.scope,
      acceptance: check.acceptance,
      tags: [],
      skills: [],
      deps: check.deps,
      start,
      mode,
    });
  }

  async function post(body: NewTaskDto) {
    setSending(true);
    setError(null);
    setHeld(null);
    try {
      await client.addTask(body, { inlineReauth: true });
      await onDone();
    } catch (failure) {
      if (failure instanceof ApiError && failure.code === "reauth") {
        setHeld(body);
      } else {
        setError(reason(failure));
      }
      setSending(false);
    }
  }

  return (
    <form
      className="add-task"
      onSubmit={(event) => void submit(event)}
      onKeyDown={(event) => {
        if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "s") {
          void submit(event, false);
        }
      }}
      aria-label="New task"
    >
      <p className="add-task-title">New task</p>
      <select
        className="input"
        aria-label="Kind of task"
        value={mode}
        onChange={(event) => setMode(event.target.value as TaskModeDto)}
      >
        <option value="code">Change the code</option>
        <option value="research">Research: look into it and report findings, change nothing</option>
        <option value="chat">Chat: think it through with an agent, change nothing</option>
      </select>
      <input
        id={`${id}-title`}
        className="input"
        placeholder="What needs doing"
        aria-label="Title"
        autoFocus
        value={title}
        onChange={(event) => setTitle(event.target.value)}
      />
      <input
        className="input"
        placeholder={mode === "code" ? "src/parser, docs/usage.md" : "Where to look (optional)"}
        aria-label="Paths it may change"
        value={scope}
        onChange={(event) => setScope(event.target.value)}
      />
      <input
        className="input"
        placeholder="The board adds a task; a test says so"
        aria-label="What must be true when it is done"
        value={acceptance}
        onChange={(event) => setAcceptance(event.target.value)}
      />
      <input
        className="input"
        placeholder="After (optional): ids of tasks it waits for, e.g. fix-parser"
        aria-label="After: tasks it waits for"
        value={after}
        onChange={(event) => setAfter(event.target.value)}
      />
      {held !== null ? (
        <InlinePassword
          client={client}
          onAccepted={() => void post(held)}
          onCancel={() => setHeld(null)}
        />
      ) : null}
      <div className="add-task-foot">
        <span className="add-task-why" data-bad={error !== null} role={error === null ? undefined : "alert"}>
          {error ?? (check.why || "A title, the paths, and what must be true")}
        </span>
        <button type="button" className="plain-button" onClick={onCancel}>
          Cancel
        </button>
        <button
          type="button"
          className="plain-button"
          disabled={sending}
          title="Add it and leave it waiting; Start it later from its row"
          onClick={(event) => void submit(event, false)}
        >
          Add only (Ctrl+S)
        </button>
        <button type="submit" className="primary-button" disabled={sending} title="Add it and start it now">
          {sending ? "Adding…" : "Add and start (Enter)"}
        </button>
      </div>
    </form>
  );
}
