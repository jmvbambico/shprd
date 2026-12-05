// The stylesheet is one hand-merged file: a lost brace nests every rule after it
// under the wrong selector (it once swallowed the whole tasks and chat CSS).

import { readFileSync } from "node:fs";

import { describe, expect, it } from "vitest";

import { DESKTOP_MIN, PHONE_MAX } from "./layout/layout";

// Read from disk: vitest answers an empty string for a `.css?raw` import, which
// would make every check below pass on nothing.
const raw = readFileSync(new URL("./styles.css", import.meta.url), "utf8");

const css = raw.replace(/\/\*[\s\S]*?\*\//g, "");

describe("styles.css", () => {
  it("is not empty", () => {
    expect(css.length).toBeGreaterThan(1000);
  });

  it("has balanced braces, and every top-level rule starts at depth zero", () => {
    let depth = 0;
    const nested: string[] = [];
    for (const line of css.split("\n")) {
      if (depth !== 0 && /^[.#:\w[*]/.test(line)) {
        nested.push(line);
      }
      depth += (line.match(/\{/g) ?? []).length - (line.match(/\}/g) ?? []).length;
    }
    expect(nested).toEqual([]);
    expect(depth).toBe(0);
  });

  it("keeps the accept card inside a phone's width", () => {
    // An auto grid column grows to the widest nowrap line and pushes the card's
    // buttons off screen; the column must be allowed to shrink.
    const backdrop = /\.accept-backdrop\s*\{[^}]*\}/.exec(css)?.[0] ?? "";
    expect(backdrop).toContain("grid-template-columns: minmax(0, 1fr)");
    const card = /\.accept\s*\{[^}]*\}/.exec(css)?.[0] ?? "";
    expect(card).toContain("min-width: 0");
    expect(card).toContain("max-width: 100%");
    const command = /\.accept-path,\s*\.accept-check-command\s*\{[^}]*\}/.exec(css)?.[0] ?? "";
    expect(command).toContain("overflow-wrap: anywhere");
    expect(command).not.toContain("nowrap");
  });

  it("pins the layout breakpoints in the stylesheet as well as in layout.ts", () => {
    expect(css).toContain(`@media (max-width: ${PHONE_MAX - 1}px)`);
    expect(css).toContain(`@media (min-width: ${DESKTOP_MIN}px)`);
  });

  it("stacks toasts above the bottom tabs on a phone, never over the top bar", () => {
    const phone = css.slice(css.indexOf(".toasts {"));
    const start = phone.indexOf("@media (max-width: 799px)");
    const block = phone.slice(start, phone.indexOf("@media (prefers-reduced-motion", start));
    const rule = /\.toasts\s*\{[^}]*\}/.exec(block)?.[0] ?? "";
    expect(rule).toContain("top: auto");
    expect(rule).toMatch(/bottom:\s*calc\(48px \+ 1px/);
    expect(rule).toContain("safe-area-inset-bottom");
    expect(rule).toContain("left: 12px");
    expect(rule).toContain("right: 12px");
    expect(rule).not.toContain("env(safe-area-inset-top");
  });

  it("gives the wide window a 300 px sidebar at the desktop width and a 52 px rail on a tablet", () => {
    expect(/\.shell\.shell-wide\[data-layout="desktop"\]\s*\{[^}]*300px/.test(css)).toBe(true);
    expect(/\.shell\.shell-wide\[data-layout="tablet"\]\s*\{[^}]*52px/.test(css)).toBe(true);
  });
});
