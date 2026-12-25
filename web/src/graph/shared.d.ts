// Types for the one Graph module the desktop and the web share: the source is
// `host/herdr-desktop/mods/lib/tree.js` (plain JS, imported as it is, never copied).

/** One heading row of the Graph: a phase and how many of its tasks are done. */
declare module "*/mods/lib/tree.js" {
  export interface GraphPhaseRow {
    kind: "phase";
    name: string;
    done: number;
    total: number;
  }

  /** One task row: tree lines (`guide`), the status glyph, and the right-aligned `word`. */
  export interface GraphTaskRow {
    kind: "task";
    id: string;
    title: string;
    guide: string;
    status: string;
    glyph: string;
    tone: string;
    color?: string;
    pct: number | null;
    word: string;
    waits: boolean;
  }

  export type GraphRow = GraphPhaseRow | GraphTaskRow;

  export function graphRows(state: unknown, pickedId?: string | null, herdrSpaces?: unknown[]): GraphRow[];
}
