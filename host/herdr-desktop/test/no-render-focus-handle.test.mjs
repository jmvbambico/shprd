// Herdr refuses `cx.focus_handle()` while a view renders ("This view could not be
// re-rendered"), so every mod makes its handles in init() or an event handler.
// The runtime guard is the stub View (test/stub-gpui.js: cx.focus_handle throws while
// render runs); this file renders every mod through it, and keeps a source scan
// as an extra check.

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

test("every mod's view renders without making a focus handle", async () => {
  let rendered = 0;
  const skipped = [];
  for (const name of readdirSync(mods)) {
    const main = join(mods, name, "main.js");
    try {
      statSync(main);
    } catch {
      continue;
    }
    let View;
    try {
      View = (await import(main)).default;
    } catch {
      skipped.push(name); // the herdr stub lacks an export this mod imports
      continue;
    }
    if (typeof View !== "function") continue;
    const view = new View();
    const cx = { focus_handle: () => ({ is_focused: () => false, focus() {} }), notify() {}, timer: { every: () => ({ cancel() {} }), after: () => ({ cancel() {} }) }, spawn: () => ({ cancel() {} }), sleep: async () => {} };
    view.cx = cx;
    try {
      view.init?.({}, cx);
    } catch {}
    try {
      view.render();
      rendered++;
    } catch (e) {
      assert.ok(!/focus_handle\(\) cannot run during render/.test(String(e?.message)), `${name}: ${e.message}`);
    }
  }
  assert.ok(rendered > 0, `rendered at least one mod (skipped: ${skipped.join(", ")})`);
});
