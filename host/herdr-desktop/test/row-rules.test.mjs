// The desktop's `forYou` and `rowVerb` against the fixture the web's `isMine`
// and `rowVerb` are tested with too (web/src/tasks/board.test.ts): one table,
// two readers, so the rules cannot drift apart.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { forYou, rowVerb } from "../mods/lib/board.js";

const rows = JSON.parse(readFileSync(new URL("./fixtures/row-rules.json", import.meta.url), "utf8"));

for (const row of rows) {
  test(`row rules: ${row.why}`, () => {
    assert.equal(forYou(row.task), row.mine);
    assert.equal(rowVerb(row.task), row.verb);
  });
}
