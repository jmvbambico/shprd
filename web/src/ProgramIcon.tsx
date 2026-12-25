// The program's icon beside a tab or an agent row, as on the desktop's tab
// pills: one small picture per program, a neutral dot for one this app has none
// for. The files are the repo's shared `data/program-icons/`, the same logos the
// desktop draws (see its README); `pi` and `opencode` draw in the current colour.

import type { ReactNode } from "react";
import antigravity from "../../data/program-icons/antigravity.svg?raw";
import claude from "../../data/program-icons/claude.svg?raw";
import codex from "../../data/program-icons/codex.svg?raw";
import kilo from "../../data/program-icons/kilo.svg?raw";
import opencode from "../../data/program-icons/opencode.svg?raw";
import pi from "../../data/program-icons/pi.svg?raw";

// The icon is decoration beside the program's name, so a `<title>` in a file is dropped:
// it would read as a second copy of the name in the row's text.
const FILES: Record<string, string> = Object.fromEntries(
  Object.entries({ antigravity, claude, codex, kilo, opencode, pi }).map(([id, svg]) => [id, svg.replace(/<title>.*?<\/title>/s, "")]),
);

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
