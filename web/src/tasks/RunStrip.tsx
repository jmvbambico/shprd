// The run strip and the no-run block: one place for starting, pausing, resuming,
// closing and ending a run, in the Tasks and the Graph views.
//
// A 28 px row under the header: a status dot, the run id, one state word and one
// action. The desktop board draws the same words
// (`host/herdr-desktop/mods/lib/runstrip.js`); keep the two in step.

import { useRef, useState } from "react";

import type { ApiClient } from "../api/client";
import type { SnapshotDto } from "../gen";
import { reason, type Board } from "./useBoard";

/** What state the strip is in. */
export type RunKind = "running" | "paused" | "landed" | "finished";

/** The words and the one action a run's state gives the strip. */
export interface RunStripModel {
  kind: RunKind;
  id: string;
  /** The state word beside the id. */
  word: string;
  /** The dot's colour name: sky, amber, green or dim. */
  tone: "sky" | "amber" | "green" | "dim";
  /** The one button, if the state has one. */
  action: "pause" | "resume" | "close" | "start" | null;
  /** Whether "End run…" is offered (the service named tasks it would leave). */
  canEnd: boolean;
  /** The note under the strip, if any. */
  note: string | null;
}

/** The note under a paused run's strip. */
export const PAUSED_NOTE = "Paused. No new tasks start and nothing merges. Agents already working keep going.";

/**
 * What the strip shows for a board, or null with no run (the no-run block shows
 * instead) or no board. Every control hangs off `run !== null && !finished`.
 */
export function runStripModel(state: SnapshotDto | null): RunStripModel | null {
  if (state === null || state.run === null || state.run === undefined) {
    return null;
  }
  const id = state.run.id;
  if (state.finished) {
    return { kind: "finished", id, word: "Finished", tone: "dim", action: "start", canEnd: false, note: null };
  }
  const end = state.run_end;
  const canEnd = (end?.leaves ?? []).length > 0;
  const canClose = end?.can_close === true;
  if (canClose || state.integration_pr !== undefined) {
    return { kind: "landed", id, word: "Ready for you", tone: "green", action: canClose ? "close" : null, canEnd, note: null };
  }
  if (state.paused) {
    return { kind: "paused", id, word: "Paused", tone: "amber", action: "resume", canEnd, note: PAUSED_NOTE };
  }
  return { kind: "running", id, word: "Running", tone: "sky", action: "pause", canEnd, note: null };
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

/** With no run: what a run is, and a Start run that swaps in place to its confirm. */
export function StartRunBlock({ client, board }: { client: ApiClient; board: Board }) {
  const [proposed, setProposed] = useState<string | null>(null);
  const { busy, error, send } = useVerb(client, board);
  async function start(id: string) {
    if (await send("Start run", { kind: "run.start", run_id: id })) {
      setProposed(null);
    }
  }
  return (
    <div className="run-none" data-testid="start-run">
      {proposed === null ? (
        <>
          <p className="run-none-lead">No run yet</p>
          <p className="run-none-text">A run is one batch of work. Start one and shprd begins on your tasks.</p>
          <button type="button" className="primary-button run-none-start" onClick={() => setProposed(proposal())}>
            Start run
          </button>
        </>
      ) : (
        <StartConfirm id={proposed} busy={busy !== null} onStart={() => void start(proposed)} onCancel={() => setProposed(null)} />
      )}
      {error !== null ? (
        <p className="tasks-wrong" role="alert">
          {error}
        </p>
      ) : null}
    </div>
  );
}

/** The run strip, its note and its confirms. Draws nothing with no run. */
export function RunStrip({ client, board }: { client: ApiClient; board: Board }) {
  const model = runStripModel(board.state);
  const { busy, error, send } = useVerb(client, board);
  const [confirm, setConfirm] = useState<"close" | "end" | "start" | null>(null);
  const [proposed, setProposed] = useState(proposal);
  if (model === null) {
    return null;
  }
  const end = board.state?.run_end;
  const leaves = end?.leaves ?? [];
  const working = busy !== null;
  // A confirm whose button the state no longer offers (the run moved on) is not shown.
  const valid = confirm === "close" ? model.action === "close" : confirm === "end" ? model.canEnd : confirm === "start" ? model.kind === "finished" : false;
  const open = valid ? confirm : null;

  const button =
    model.action === null ? null : model.action === "pause" ? (
      <button type="button" className="run-button" disabled={working} onClick={() => void send("Pause", { kind: "run.pause" })}>
        {busy === "Pause" ? "Pausing…" : "Pause"}
      </button>
    ) : model.action === "resume" ? (
      <button type="button" className="run-button solid" disabled={working} onClick={() => void send("Resume", { kind: "run.resume" })}>
        {busy === "Resume" ? "Resuming…" : "Resume"}
      </button>
    ) : model.action === "close" ? (
      <button type="button" className="run-button" disabled={working} onClick={() => setConfirm("close")}>
        Close run
      </button>
    ) : (
      <button
        type="button"
        className="run-button solid"
        disabled={working}
        onClick={() => {
          setProposed(proposal());
          setConfirm("start");
        }}
      >
        Start new run
      </button>
    );

  return (
    <>
      <div className="run-strip" data-testid="run-strip" data-state={model.kind}>
        <span className="run-dot" data-tone={model.tone} aria-hidden="true" />
        <span className="run-id">{model.id}</span>
        <span className="run-state">{model.word}</span>
        <span className="grow" />
        {button}
        {model.canEnd ? (
          <button type="button" className="quiet-text" disabled={working} onClick={() => setConfirm("end")}>
            End run…
          </button>
        ) : null}
      </div>
      {model.note !== null ? (
        <p className="run-note" data-testid="run-note">
          {model.note}
        </p>
      ) : null}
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
    </>
  );
}
