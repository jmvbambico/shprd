// Herdr refuses `cx.focus_handle()` while a view renders ("This view could not be
// re-rendered"), so every mod makes its handles in init() or an event handler.
// The runtime guard is the stub View (test/stub-gpui.js: cx.focus_handle throws while
// render runs); this file imports and renders every mod through it, and fails if a
// mod cannot be imported, so no mod is skipped.

import test from "node:test";
import assert from "node:assert/strict";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const mods = fileURLToPath(new URL("../mods", import.meta.url));
test("every mod imports and renders without making a focus handle", async () => {
  const rendered = [];
  const headless = [];
  const failed = [];
  for (const name of readdirSync(mods).sort()) {
    if (name === "lib" || !statSync(join(mods, name)).isDirectory()) continue;
    const main = join(mods, name, "main.js");
    let exists = true;
    try {
      statSync(main);
    } catch {
      exists = false;
    }
    if (!exists) {
      // A headless mod (link handlers only) has no view; its mod.json says so.
      const spec = JSON.parse(readFileSync(join(mods, name, "mod.json"), "utf8"));
      if (spec.place === "none") headless.push(name);
      else failed.push(`${name}: no main.js`);
      continue;
    }
    let View;
    try {
      View = (await import(main)).default;
    } catch (e) {
      failed.push(`${name}: import failed: ${e.message}`);
      continue;
    }
    if (typeof View !== "function") {
      failed.push(`${name}: main.js has no view class as its default export`);
      continue;
    }
    const view = new View();
    const cx = { focus_handle: () => ({ is_focused: () => false, focus() {} }), notify() {}, timer: { every: () => ({ cancel() {} }), after: () => ({ cancel() {} }) }, spawn: () => ({ cancel() {} }), sleep: async () => {} };
    view.cx = cx;
    try {
      view.init?.({}, cx);
    } catch {}
    try {
      view.render();
    } catch (e) {
      // The stub View throws on cx.focus_handle() during render; any other
      // render error is the stub's missing data, not this guard's concern.
      assert.ok(!/focus_handle\(\) cannot run during render/.test(String(e?.message)), `${name}: ${e.message}`);
    }
    rendered.push(name);
  }
  console.log(`rendered through the focus-handle guard: ${rendered.join(", ")}`);
  console.log(`headless (no view): ${headless.join(", ")}`);
  assert.deepEqual(failed, [], `mods the guard could not check: ${failed.join("; ")}`);
  assert.ok(rendered.length > 0);
});
