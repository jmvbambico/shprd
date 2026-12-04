// The Agents pane: the sidebar's second section, one two-line row per live agent.
//
// PROTOTYPE (SHPR-18). Agents have no tab or space of their own: workers and
// reviewers run headless, and a person reaches one through its task. So this pane
// is a list of what is alive right now — a dot, the task (or the space, for a
// coordinator), its role and program, and under it its state and age — and a click
// opens that task's thread in the Tasks panel.
//
// The rows are `lib/tree.js`'s `agentRows` over `GET /api/live-agents`: the live
// agents of every space the service knows, in one read (the contract is written in
// `tree.js`). The pane asks conditionally on a short beat (a `304` with no body
// while nothing moved). "Grouped" folds the rows under their space; ungrouped, a
// row names its space.
//
// Layout: the Spaces mod's own column in `layouts/shprd.json`, below it.

import { View, div, image, svg } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { agents, knownAgents, layoutOptions, nextCommand, run, setShared, spaces, theme } from "herdr";

import { everyVisible } from "./lib/visible.js";
import { agentsMoved } from "./lib/agentwatch.js";
import { UNCHANGED, attach, downNotice, forgetAll, heldLine, onNoService, onReadError, singleFlight } from "./lib/client.js";
import { activeTaskId, harnessIcons, note, openTaskChat, statusGlyph } from "./lib/panel.js";
import { H, RADIUS, TEXT, tone } from "./lib/tokens.js";
import { agentRows, foldHelpers, herdrSpaceOf, mergeViews } from "./lib/tree.js";
import { writePick } from "./lib/picks.js";


/**
 * The floor under the pane's reads, ms: the service's own board has no Herdr signal, so
 * one slow read stays (a `304` while nothing moved). Herdr's agent state moving reads at once.
 */
export const BEAT_MS = 30_000;

export default class Agents extends View {
  init(_props, cx) {
    this.cx = cx;
    this.state = null;
    this.failure = null;
    this.client = null;
    this.grouped = this.load("grouped", false) === true;
    this.picked = null;
    // Harness icons by id, from Herdr's known agents plus shprd's own (Kilo).
    this.icons = harnessIcons(null);
    cx.spawn(async () => {
      try {
        this.icons = harnessIcons(await knownAgents());
        cx.notify();
      } catch {
        // Keep shprd's own icons; the row is words only for the rest.
      }
    });
    this.refresh();
    // Every space's agents come in one conditional read, so a space that is not shown
    // is as live as the shown one; nothing here follows the shown repository.
    everyVisible(cx, BEAT_MS, (cx) => this.refresh(cx));
    // Commands, for a key, the palette or a script: `grouped` flips the toggle and
    // `open:<agent id>` does what a click on that row does.
    cx.spawn(async () => {
      for (;;) {
        const command = String(await nextCommand());
        if (command === "grouped") this.toggle();
        else if (command.startsWith("open:")) {
          const row = agentRows(this.state, { icons: this.icons }).find((entry) => entry.id === command.slice(5));
          if (row) this.open(row);
        }
      }
    });
  }

  /** Reads the board once; a service that went away is looked for again. */
  refresh(cx = this.cx) {
    // One read at a time: a refresh asked for while another runs is folded into
    // one more run after it, never started beside it.
    return singleFlight(this, () => this.readOnce(cx));
  }

  /** One read of the service and one repaint; [`refresh`] is what callers use. */
  async readOnce(cx) {
    try {
      const next = await attach(this.client, { wait: (ms) => cx.sleep(ms) });
      if (!next.client) {
        if (!onNoService(this)) {
          forgetAll(this);
          this.failure = downNotice();
        }
        cx.notify();
        return;
      }
      this.client = next.client;
      const quiet = this.failure === null && !this.holding;
      const answer = await this.client.liveAgents(this.state?.version ?? null);
      this.failure = null;
      this.readAt = Date.now();
      this.holding = null;
      // A 304 is the answer this pane already draws: no repaint (D19).
      if (answer === UNCHANGED) {
        if (quiet) return;
      } else {
        this.state = mergeViews(answer);
      }
    } catch (err) {
      // A slow read keeps the client and the board; a restart is noticed by `attach` (D2, D23).
      onReadError(this, err);
    }
    cx.notify();
  }

  /** One remembered value, or `fallback` when storage is missing. */
  load(key, fallback) {
    try {
      const raw = localStorage.getItem(`agents.${key}`);
      return raw === null ? fallback : JSON.parse(raw);
    } catch {
      return fallback;
    }
  }

  /** Remembers one value; a storage that refuses is not an error. */
  save(key, value) {
    try {
      localStorage.setItem(`agents.${key}`, JSON.stringify(value));
    } catch {
      // The pane works the same, it only forgets on reload.
    }
  }

  /** Flips "Grouped". */
  toggle() {
    this.grouped = !this.grouped;
    this.save("grouped", this.grouped);
    this.cx.notify();
  }

  /**
   * Opens what the row stands for: a worker's or reviewer's task thread in the
   * Tasks panel, a coordinator's space (it has no task). The thread's view is the
   * agent's chat; the Terminal is one click away on the thread's own switch.
   */
  open(row) {
    this.picked = row.id;
    if (row.task) {
      // The task of the row's own space: two repositories can each have a `T-1`.
      const task = (this.state?.tasks ?? []).find((entry) => entry.id === row.task && (!row.space || entry.space === row.space));
      openTaskChat({ task: row.task, herdr: herdrSpaceOf(this.state, row.space ?? task?.space, spaces()) }, { card: row.state === "needs_you" });
    } else if (row.space) {
      // A coordinator's row: show the space and select the coordinator's tab, or
      // the click does nothing visible — the space may already be shown, and a
      // picked space with no tab selected shows whatever was selected before
      // (D13).
      writePick(row.space);
      const herdr = herdrSpaceOf(this.state, row.space, spaces());
      const found = (spaces() ?? []).find((entry) => entry?.id === herdr);
      // A coordinator of another space: show that space first, as a task's row does.
      if (found && !found.active) run("space.select", { id: found.id });
      // The tab shprd made for a space's coordinator names it (`shprd-coordinator-<space>`).
      const tab = (found?.tabs ?? []).find((entry) => /(^|\/)shprd-coordinator(-|$)/.test(String(entry?.id ?? "")));
      if (tab) run("tab.select", { id: tab.id });
    }
    this.cx.notify();
  }

  render() {
    // Herdr's agents are live: reading them here repaints this pane when one changes, and a
    // change reads the board once, so a state change shows without waiting for the floor.
    if (agentsMoved(this, agents())) this.cx.spawn(() => this.refresh());
    const t = theme();
    const colors = tone(t);
    // The layout's Helpers option, read live; the person's own folds sit over it.
    const helpers = layoutOptions()?.helpers === "folded" ? "folded" : "show";
    const all = this.state ? agentRows(this.state, { grouped: this.grouped, icons: this.icons }) : null;
    const rows = all === null ? null : foldHelpers(all, { mode: helpers, overrides: this.load("helpers", {}) });
    const line = heldLine(this);
    const held = line ? [note(t, line)] : [];
    // A space the service was slow to read keeps its last rows, and says so.
    if (this.state?.stale > 0) held.push(note(t, "Some spaces were slow to answer: their agents are as of the last read."));
    const body = [
      ...held,
      ...(rows === null
        ? [note(t, this.failure ?? (this.state === null ? "Loading…" : "No run yet."))]
        : rows.length === 0
          ? [note(t, "No agents running.")]
          : rows.map((row) =>
              row.kind === "head" ? this.head(t, row) : row.kind === "fold" ? this.foldRow(t, row) : this.row(t, colors, row),
            )),
    ];
    return v_flex()
      .size_full()
      .min_h(0)
      .bg(t.chrome)
      .text_size(TEXT.body)
      .child(this.title(t, rows === null ? 0 : (all ?? []).filter((row) => row.kind === "agent").length))
      .child(v_flex().flex_1().min_h(0).px(8).pb(10).gap(1).overflow_y_scrollbar().mode("always").children(body));
  }

  /** "Agents", how many, and the "Grouped" toggle at the right. */
  title(t, count) {
    return h_flex()
      .h(31)
      .flex_none()
      .pl(16)
      .pr(10)
      .gap(6)
      .items_center()
      .text_size(TEXT.label)
      .font_medium()
      .text_color(t.dim)
      .child("Agents")
      .child(div().text_size(TEXT.id).child(String(count)))
      .child(div().flex_1())
      .child(
        h_flex()
          .id("agents-grouped")
          .h(H.sm)
          .px(6)
          .gap(6)
          .items_center()
          .rounded(RADIUS.control)
          .cursor_pointer()
          .text_color(this.grouped ? t.foreground : t.dim)
          .hover((style) => style.bg(t.hover).text_color(t.foreground))
          .on_click(() => this.toggle())
          .child("Grouped")
          .child(this.switch(t)),
      );
  }

  /** The toggle's track and knob: 22 × 12, the accent when on. */
  switch(t) {
    return h_flex()
      .w(22)
      .h(12)
      .flex_none()
      .px(2)
      .items_center()
      .rounded(6)
      .bg(this.grouped ? t.accent : t.raised)
      .when(this.grouped, (el) => el.justify_end())
      .child(div().w(8).h(8).rounded(4).bg(this.grouped ? t.background : t.dim));
  }

  /** A space's "N helpers" row: ▸ folded, ▾ shown; the person's click is kept per space. */
  foldRow(t, row) {
    return h_flex()
      .id(`agents-${row.id}`)
      .h(22)
      .flex_none()
      .px(8)
      .gap(6)
      .items_center()
      .rounded(RADIUS.control)
      .text_size(TEXT.label)
      .text_color(t.dim)
      .cursor_pointer()
      .hover((style) => style.bg(t.hover).text_color(t.foreground))
      .on_click(() => {
        this.save("helpers", { ...this.load("helpers", {}), [row.space]: !row.folded });
        this.cx.notify();
      })
      .child(row.folded ? "▸" : "▾")
      .child(row.name);
  }

  /** A group's heading: the space's name and how many agents are in it. */
  head(t, row) {
    return h_flex()
      .h(24)
      .flex_none()
      .mt(4)
      .px(8)
      .gap(6)
      .items_center()
      .text_size(TEXT.id)
      .text_color(t.dim)
      .child(row.name)
      .child(String(row.count));
  }

  /**
   * One agent, two lines: the dot, the task (or space), then its role and
   * program at the right; under it the state and how long it has been so.
   */
  row(t, colors, row) {
    const picked = this.picked === row.id || (row.task && activeTaskId(this.state?.tasks) === row.task);
    return h_flex()
      .id(`agent-${row.id}`)
      .h(44)
      .flex_none()
      .px(8)
      .gap(8)
      .items_center()
      .rounded(RADIUS.card)
      .when(picked, (el) => el.bg(t.selected))
      .when(!picked, (el) => el.hover((style) => style.bg(t.hover)))
      .cursor_pointer()
      .on_click(() => this.open(row))
      .child(statusGlyph(t, row, colors))
      .child(
        v_flex()
          .flex_1()
          .min_w(0)
          .child(
            h_flex()
              .h(22)
              .gap(8)
              .items_center()
              .child(div().flex_1().min_w(0).truncate().text_color(t.foreground).child(row.name))
              .child(
                div()
                  .flex_none()
                  .text_size(TEXT.label)
                  .text_color(t.dim)
                  .flex()
                  .gap(4)
                  .items_center()
                  .when(Boolean(row.icon), (el) =>
                    el.child(
                      row.tint
                        ? svg(row.icon).size(12).flex_none().text_color(t.muted)
                        : image(row.icon).size(12).flex_none(),
                    ),
                  )
                  .child(`${row.role} · ${row.program}`),
              ),
          )
          .child(
            div()
              .h(16)
              .flex()
              .items_center()
              .text_size(TEXT.label)
              .text_color(row.state === "needs_you" ? colors.waiting : t.dim)
              .truncate()
              .child(this.grouped || !row.spaceName ? row.line : `${row.spaceName} · ${row.line}`),
          ),
      );
  }
}
