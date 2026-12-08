// The program's icon beside a tab or an agent row, as on the desktop's tab
// pills: one small picture per program, a neutral dot for one this app has none
// for. The files are in `assets/` (kilo's is the desktop's own, MIT; the others
// are shprd's plain marks); they draw in the current colour.

import type { ReactNode } from "react";
import antigravity from "./assets/antigravity.svg?raw";
import claude from "./assets/claude.svg?raw";
import codex from "./assets/codex.svg?raw";
import kilo from "./assets/kilo.svg?raw";
import opencode from "./assets/opencode.svg?raw";
import pi from "./assets/pi.svg?raw";

const FILES: Record<string, string> = { antigravity, claude, codex, kilo, opencode, pi };

/** The harness id of a program: `claude/opus` and `claude` are both `claude`. */
export function programId(program: string | null | undefined): string {
  return (program ?? "").split("/")[0]?.trim().toLowerCase() ?? "";
}

/** The icon of a program at `size` px (14 in a tab, as the desktop); an unknown program is a dot. */
export function ProgramIcon({ program, size = 14 }: { program: string | null | undefined; size?: number }): ReactNode {
  const id = programId(program);
  const file = Object.hasOwn(FILES, id) ? FILES[id] : undefined;
  if (file === undefined) {
    return <span className="program-icon program-dot" data-program={id || "unknown"} style={{ width: size, height: size }} aria-hidden="true" />;
  }
  return (
    <span
      className="program-icon"
      data-program={id}
      style={{ width: size, height: size }}
      aria-hidden="true"
      dangerouslySetInnerHTML={{ __html: file }}
    />
  );
}
