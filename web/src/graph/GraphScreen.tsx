// The Graph view: the same tree the Herdr desktop's Graph draws. The rows come
// from `graphRows` in `host/herdr-desktop/mods/lib/tree.js`, imported as it is,
// so tasks grouped by phase, each hung under its last dependency with tree
// lines, and the right-aligned status word (`done`, `working`, `needs you`,
// `ready`, `waits SHP-3`) cannot drift between the two apps. It reads the board
// the rest of the shell reads (`GET /api/state`), so it moves when the run does.

import { useMemo } from "react";

import type { ApiClient } from "../api/client";
import { RunStrip } from "../tasks/RunStrip";
import { Glyph } from "../tasks/Glyph";
import type { Glyph as Shape, Tone } from "../tasks/board";
import type { Board } from "../tasks/useBoard";
import { graphRows, type GraphTaskRow } from "../../../host/herdr-desktop/mods/lib/tree.js";

/** The Graph view, with the run strip under it as the Tasks view has. */
export function GraphScreen({
  client,
  board,
  onOpen,
}: {
  client: ApiClient;
  board: Board;
  /** Opens a task's thread, as a click on a Tasks row does. */
  onOpen: (id: string) => void;
}) {
  const state = board.state;
  const rows = useMemo(() => (state === null ? [] : graphRows(state, null, [])), [state]);

  let body;
  if (state === null) {
    body =
      board.phase === "error" ? (
        <p className="graph-note">{board.error ?? "The board could not be read."}</p>
      ) : (
        <p className="graph-note">Loading tasks…</p>
      );
  } else if (rows.length === 0) {
    body = <p className="graph-note">No tasks yet.</p>;
  } else {
    body = rows.map((row) =>
      row.kind === "phase" ? (
        <div className="graph-phase" key={`phase-${row.name}`}>
          <span className="graph-phase-caret" aria-hidden="true">
            ▾
          </span>
          <span className="graph-phase-name">{row.name}</span>
          <span className="graph-phase-count">
            {row.done}/{row.total} done
          </span>
        </div>
      ) : (
        <Node key={row.id} row={row} onOpen={onOpen} />
      ),
    );
  }

  return (
    <section className="graph-screen" aria-label="Graph">
      <div className="graph-tree" role="list">
        {body}
      </div>
      <RunStrip client={client} board={board} />
    </section>
  );
}

/** One task: tree lines, glyph, id, title, and its status word at the right. */
function Node({ row, onOpen }: { row: GraphTaskRow; onOpen: (id: string) => void }) {
  // The state word takes the status colour; queued and waiting-on-a-dependency stay grey.
  const tone = row.waits || row.status === "done" ? "dim" : row.color ? row.tone : "muted";
  return (
    <button type="button" role="listitem" className="graph-node" data-status={row.status} onClick={() => onOpen(row.id)}>
      <span className="graph-guide" aria-hidden="true">
        {row.guide}
      </span>
      <span className="graph-glyph">
        <Glyph shape={row.glyph as Shape} tone={row.tone as Tone} progress={row.pct ?? undefined} />
      </span>
      <span className="graph-id">{row.id}</span>
      <span className="graph-title">{row.title}</span>
      <span className="graph-word" data-tone={tone}>{row.word}</span>
    </button>
  );
}
