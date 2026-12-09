// Herdr refuses `cx.focus_handle()` while a view renders ("This view could not be
// re-rendered"), so every mod makes its handles in init() or an event handler.
// This reads every mod's own files and fails on a call from anywhere else.

import test from "node:test";
import assert from "node:assert/strict";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const mods = fileURLToPath(new URL("../mods", import.meta.url));
/** Methods that run in init or an event handler, never in render. */
const ALLOWED = new Set(["init", "constructor", "ensureHandles"]);

function files(dir, out = []) {
  for (const name of readdirSync(dir)) {
    const path = join(dir, name);
    if (name === "node_modules") continue;
    if (statSync(path).isDirectory()) files(path, out);
    else if (name.endsWith(".js")) out.push(path);
  }
  return out;
}

test("no mod creates a focus handle outside init or an event handler", () => {
  const bad = [];
  let calls = 0;
  for (const path of files(mods)) {
    let method = "";
    readFileSync(path, "utf8").split("\n").forEach((line, i) => {
      const m = line.match(/^ {2}(?:async )?([A-Za-z_]\w*)\(.*\) \{$/);
      if (m) method = m[1];
      if (/^\s*(\*|\/\/|\/\*)/.test(line) || !/\bfocus_handle\(/.test(line)) return;
      calls++;
      if (!ALLOWED.has(method)) bad.push(`${path.slice(mods.length + 1)}:${i + 1} (in ${method || "top level"})`);
    });
  }
  assert.ok(calls > 0, "the guard saw the mods' focus handles");
  assert.deepEqual(bad, [], `focus_handle() during render crashes the view: ${bad.join(", ")}`);
});
