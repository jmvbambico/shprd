// The run status bar and the no-run words: one place for pausing, resuming,
// reviewing the run's pull request, ending, closing and starting afresh, in the
// Tasks and the Graph views.
//
// A bar pinned to the bottom of the pane: a 2 px progress line (tasks landed of
// total, in the state's colour), then a row with the state dot, one plain
// sentence and one button, and a small more-menu for End run and Close run. The
// desktop board draws the same words (`host/herdr-desktop/mods/lib/board.js`);
// keep the two in step.

import { useRef, useState } from "react";

import type { ApiClient } from "../api/client";
import type { SnapshotDto } from "../gen";
import { isLive } from "./board";
import { reason, type Board } from "./useBoard";

/** What state the bar is in. */
export type RunKind = "running" | "paused" | "landed" | "finished";

/** The words and the one action a run's state gives the bar. */
export interface RunStripModel {
  kind: RunKind;
  id: string;
  /** The one plain sentence: "Running · 1 of 3 landed". */
  word: string;
  /** The dot's and the progress line's colour name: sky, amber, green or dim. */
  tone: "sky" | "amber" | "green" | "dim";
  /** The one button, if the state has one. */
  action: "pause" | "resume" | "review" | "close" | "start" | null;
  /** Whether "End run…" is in the more-menu (the service named tasks it would leave). */
  canEnd: boolean;
  /** Whether "Close run…" is in the more-menu (the run is ready and Review PR is the button). */
  canClose: boolean;
  /** The run's pull request address, when the forge has one. */
  url: string | null;
  /** The share of tasks landed, 0 to 1. */
  fill: number;
  /** How many tasks the run has (the progress line's segments on the desktop). */
  total: number;
}

/** What the person reads when there is no run: the first message or task opens one. */
export const NO_TASKS = "No tasks yet. Tell the coordinator what you want built.";

/**
 * What the bar shows for a board, or null with no run (a fresh space has no bar)
 * or no board. Every control hangs off `run !== null && !finished`.
 */
export function runStripModel(state: SnapshotDto | null): RunStripModel | null {
  if (state === null || state.run === null || state.run === undefined) {
    return null;
  }
  const id = state.run.id;
  const live = (state.tasks ?? []).filter(isLive);
  const total = live.length;
  const done = live.filter((task) => task.derived?.status === "done").length;
  const progress = (head: string) => (total === 0 ? head : `${head} · ${done} of ${total} landed`);
  const fill = total === 0 ? 0 : Math.min(1, done / total);
  const base = { id, canEnd: false, canClose: false, url: null, total };
  if (state.finished) {
    return { ...base, kind: "finished", word: `Earlier run · ${done} landed`, tone: "dim", action: "start", fill: 1 };
  }
  const end = state.run_end;
  const canEnd = (end?.leaves ?? []).length > 0;
  const canClose = end?.can_close === true;
  const pr = state.integration_pr;
  if (canClose || pr !== undefined) {
    const landed = pr?.landed ?? done;
    const url = typeof pr?.url === "string" && pr.url.startsWith("http") ? pr.url : null;
    const action = pr !== undefined ? "review" : "close";
    return { ...base, kind: "landed", word: landed === 0 ? "Nothing left to land" : `All ${landed} landed`, tone: "green", action, canEnd, canClose: canClose && action !== "close", url, fill: 1 };
  }
  if (state.paused) {
    return { ...base, kind: "paused", word: progress("Paused"), tone: "amber", action: "resume", canEnd, fill };
  }
  return { ...base, kind: "running", word: progress("Running"), tone: "sky", action: "pause", canEnd, fill };
}

/** The proposed id of a new run. */
function proposal(): string {
  return `r${Math.floor(Date.now() / 1000)}`;
}

/** One verb at a time: its busy word, its refusal as "Label: why", and a guard against a double press. */
function useVerb(client: ApiClient, board: Board) {
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const flying = useRef(false);
  /** Sends one action; true when the service took it. */
  async function send(label: string, body: Parameters<ApiClient["action"]>[0]): Promise<boolean> {
    if (flying.current) {
      return false;
    }
    flying.current = true;
    setBusy(label);
    setError(null);
    try {
      await client.action(body);
      await board.reload();
      return true;
    } catch (failure) {
      setError(`${label}: ${reason(failure)}`);
      return false;
    } finally {
      flying.current = false;
      setBusy(null);
    }
  }
  return { busy, error, send };
}

/** The confirm that starts a run: the branch it cuts and what it leaves alone. */
function StartConfirm({ id, busy, onStart, onCancel }: { id: string; busy: boolean; onStart: () => void; onCancel: () => void }) {
  return (
    <div className="run-confirm" data-testid="start-confirm">
      <p className="run-confirm-lead">Start a new run?</p>
      <p className="run-confirm-text">
        shprd makes a fresh working branch (integration/{id}) from your release branch and starts on your tasks. Your release branch
        changes only when you approve the final pull request.
      </p>
      <div className="run-confirm-buttons">
        <button type="button" className="primary-button" disabled={busy} onClick={onStart}>
          {busy ? "Starting…" : "Start run"}
        </button>
        <button type="button" className="plain-button" disabled={busy} onClick={onCancel}>
          Cancel
        </button>
      </div>
    </div>
  );
}

/** The run status bar, its more-menu and its confirms. Draws nothing with no run. */
export function RunStrip({ client, board }: { client: ApiClient; board: Board }) {
  const model = runStripModel(board.state);
  const { busy, error, send } = useVerb(client, board);
  const [confirm, setConfirm] = useState<"close" | "end" | "start" | null>(null);
  const [menu, setMenu] = useState(false);
  const [proposed, setProposed] = useState(proposal);
  if (model === null) {
    return null;
  }
  const end = board.state?.run_end;
  const leaves = end?.leaves ?? [];
  const working = busy !== null;
  const closable = model.action === "close" || model.canClose;
  // A confirm whose button the state no longer offers (the run moved on) is not shown.
  const valid = confirm === "close" ? closable : confirm === "end" ? model.canEnd : confirm === "start" ? model.kind === "finished" : false;
  const open = valid ? confirm : null;
  const more = model.canEnd || model.canClose;

  const button =
    model.action === null ? null : model.action === "pause" ? (
      <button type="button" className="run-button" disabled={working} onClick={() => void send("Pause", { kind: "run.pause" })}>
        <span aria-hidden="true" className="run-glyph">
          ❚❚
        </span>
        {busy === "Pause" ? "Pausing…" : "Pause"}
      </button>
    ) : model.action === "resume" ? (
      <button type="button" className="run-button solid" disabled={working} onClick={() => void send("Resume", { kind: "run.resume" })}>
        <span aria-hidden="true" className="run-glyph">
          ▶
        </span>
        {busy === "Resume" ? "Resuming…" : "Resume"}
      </button>
    ) : model.action === "review" ? (
      model.url !== null ? (
        <a className="run-button solid" href={model.url} target="_blank" rel="noreferrer">
          Review PR
        </a>
      ) : (
        <button type="button" className="run-button solid" disabled>
          Review PR
        </button>
      )
    ) : model.action === "close" ? (
      <button type="button" className="run-button solid" disabled={working} onClick={() => setConfirm("close")}>
        Close run
      </button>
    ) : (
      <button
        type="button"
        className="run-button"
        disabled={working}
        onClick={() => {
          setProposed(proposal());
          setConfirm("start");
        }}
      >
        Start fresh
      </button>
    );

  return (
    <div className="run-bar-wrap">
      {open === "close" ? (
        <div className="run-confirm" data-testid="end-run">
          <p className="run-confirm-text">
            Close run {model.id}? Every task landed or was dropped. Nothing is thrown away.
            {end?.close_note ? ` ${end.close_note}.` : ""}
          </p>
          <div className="run-confirm-buttons">
            <button
              type="button"
              className="plain-button"
              disabled={working}
              onClick={() => void send("Close run", { kind: "run.close" }).then((ok) => ok && setConfirm(null))}
            >
              {busy === "Close run" ? "Closing…" : "Close run"}
            </button>
            <button type="button" className="plain-button" disabled={working} onClick={() => setConfirm(null)}>
              Cancel
            </button>
          </div>
        </div>
      ) : null}
      {open === "end" ? (
        <div className="run-confirm" data-testid="end-run">
          <p className="run-confirm-text">
            End run {model.id}? {leaves.length} {leaves.length === 1 ? "task isn't" : "tasks aren't"} finished:
          </p>
          <ul className="run-confirm-list">
            {leaves.map((left) => (
              <li key={left.task}>
                {left.task}, {left.status}
              </li>
            ))}
          </ul>
          <p className="run-confirm-text">Their work stays on their branches. Nothing is deleted.</p>
          <div className="run-confirm-buttons">
            <button
              type="button"
              className="danger-button"
              disabled={working}
              onClick={() =>
                void send("End run", { kind: "run.end", tasks: leaves.map((left) => left.task) }).then((ok) => ok && setConfirm(null))
              }
            >
              {busy === "End run" ? "Ending…" : "End run"}
            </button>
            <button type="button" className="plain-button" disabled={working} onClick={() => setConfirm(null)}>
              Cancel
            </button>
          </div>
        </div>
      ) : null}
      {open === "start" ? (
        <StartConfirm
          id={proposed}
          busy={busy === "Start run"}
          onStart={() => void send("Start run", { kind: "run.start", run_id: proposed }).then((ok) => ok && setConfirm(null))}
          onCancel={() => setConfirm(null)}
        />
      ) : null}
      {error !== null ? (
        <p className="tasks-wrong" role="alert">
          {error}
        </p>
      ) : null}
      {menu && more ? (
        <ul className="run-menu" role="menu" aria-label="Run">
          {model.canClose ? (
            <li role="none">
              <button
                type="button"
                role="menuitem"
                disabled={working}
                onClick={() => {
                  setMenu(false);
                  setConfirm("close");
                }}
              >
                Close run…
              </button>
            </li>
          ) : null}
          {model.canEnd ? (
            <li role="none">
              <button
                type="button"
                role="menuitem"
                disabled={working}
                onClick={() => {
                  setMenu(false);
                  setConfirm("end");
                }}
              >
                End run…
              </button>
            </li>
          ) : null}
        </ul>
      ) : null}
      <div className="run-bar" data-testid="run-strip" data-state={model.kind} data-tone={model.tone}>
        <div className="run-progress" role="progressbar" aria-label="Tasks landed" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(model.fill * 100)}>
          <span className="run-progress-fill" data-tone={model.tone} style={{ width: `${Math.round(model.fill * 100)}%` }} />
        </div>
        <div className="run-bar-row">
          <span className="run-dot" data-tone={model.tone} aria-hidden="true" />
          <span className="run-state">{model.word}</span>
          <span className="grow" />
          {button}
          {more ? (
            <button type="button" className="run-more" aria-label="More run actions" aria-expanded={menu} onClick={() => setMenu(!menu)}>
              ⋯
            </button>
          ) : null}
        </div>
      </div>
    </div>
  );
}
