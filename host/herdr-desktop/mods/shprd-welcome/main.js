// The centre's empty screen (SHP-13): shown over the work area when a shprd
// space has no coordinator tab (the person closed it) and nothing of shprd's is
// on show instead. It is the visible, command-free way back to the coordinator,
// and what the chat shows instead of falling back to another product's agent.
//
// It is mounted as a floating block over the work area and renders nothing
// until the tab bar says the shown space needs it (`WELCOME_KEY`): a float
// sizes to its content, so an empty render is how it hides. It reads no
// service of its own beyond the one call a button makes.
//
// The logo is shprd's mark (`icons/shprd-mark.svg`, the footer's own).

import { View, div, svg } from "gpui-kit";
import { v_flex, h_flex } from "gpui-base";
import { exec, keys, run, shared, theme, window } from "herdr";

import { attach } from "./lib/client.js";
import { button, openAddTask, openNewSpace } from "./lib/panel.js";
import { RADIUS, TEXT } from "./lib/tokens.js";
import { WELCOME_KEY, WELCOME_WORDS, checklistRows, welcomeRows } from "./lib/welcome.js";
import { FIRST_RUN_WORDS, ghSignedIn, hasNoCommit, makeFirstCommit, openAgentLogin, openGhLogin } from "./lib/firstrun.js";

/** The card's width and the logo's side, px. */
const WIDTH = 440;
const LOGO = 44;
const LOGO_FILE = "mods/shprd-welcome/icons/shprd-mark.svg";

/**
 * End every running coordinator of the space and start one fresh (the service's
 * restart path), then open its chat in the tab.
 */
export async function freshCoordinator(client) {
  await client.restartCoordinator();
  await client.openCoordinator();
}

export default class Welcome extends View {
  init(_props, cx) {
    this.cx = cx;
    this.client = null;
    this.busy = false;
    this.failure = null;
    this.confirming = false;
    // The checklist's facts: unknown until read, never guessed. `readFor` is the
    // space they were read for, so a card that comes back reads them afresh.
    this.facts = { ghIn: null, roster: null, noCommit: null };
    this.readFor = null;
    this.working = null;
  }

  /**
   * Reads the checklist's facts: `gh`'s sign-in, the roster's detected programs and
   * whether the space's repository has a commit. Each fact is read on its own, so
   * one that cannot be told leaves its row out and the rest still show.
   */
  readFacts(want) {
    this.readFor = want.space;
    this.cx.spawn(async () => {
      const [ghIn, noCommit] = await Promise.all([ghSignedIn(exec), hasNoCommit(exec, want.folder)]);
      this.facts = { ...this.facts, ghIn, noCommit };
      this.cx.notify();
      try {
        const next = await attach(this.client, { wait: (ms) => this.cx.sleep(ms) });
        this.client = next.client;
        const roster = next.client ? await next.client.roster() : null;
        if (roster) this.facts = { ...this.facts, roster };
      } catch {
        // No service yet: the agent rows wait for it.
      }
      this.cx.notify();
    });
  }

  /** A checklist button: the GitHub or an agent's sign-in pane, or the first commit. */
  act(action) {
    if (action === "gh-login") {
      openGhLogin(run);
      this.recheckSoon();
    } else if (action.startsWith("agent-login:")) {
      const id = action.slice("agent-login:".length);
      openAgentLogin(run, (this.facts.roster?.programs ?? []).find((program) => program.id === id));
    } else if (action === "first-commit") this.firstCommit();
  }

  /** The first commit, made for the person; a refusal is said in plain words under the card. */
  firstCommit() {
    const want = this.wanted();
    if (this.working || !want?.folder) return;
    this.working = "first-commit";
    this.failure = null;
    this.cx.notify();
    this.cx.spawn(async () => {
      try {
        await makeFirstCommit(exec, want.folder);
        this.facts = { ...this.facts, noCommit: false };
      } catch (err) {
        this.failure = String(err?.message ?? err);
      }
      this.working = null;
      this.cx.notify();
    });
  }

  /** After a sign-in pane opens, asks again a few times: the person finishes it in their own time. */
  recheckSoon() {
    this.cx.spawn(async () => {
      for (let i = 0; i < 20 && this.facts.ghIn !== true; i += 1) {
        await this.cx.sleep(3000);
        this.facts = { ...this.facts, ghIn: await ghSignedIn(exec) };
        this.cx.notify();
      }
    });
  }

  /** What the tab bar published for the shown space, or null. */
  wanted() {
    const value = shared(WELCOME_KEY);
    return value && typeof value === "object" && value.space ? value : null;
  }

  /**
   * "Open coordinator chat": the service gives a running coordinator its tab back,
   * or starts one when none runs, and shows it. A refusal is said under the buttons.
   */
  open() {
    if (this.busy) return;
    this.busy = true;
    this.failure = null;
    this.cx.notify();
    this.cx.spawn(async () => {
      try {
        const next = await attach(this.client, { wait: (ms) => this.cx.sleep(ms) });
        this.client = next.client;
        if (!next.client) throw new Error("shprd's service isn't running yet");
        await next.client.openCoordinator();
      } catch (err) {
        this.failure = String(err?.message ?? err);
      }
      this.busy = false;
      this.cx.notify();
    });
  }

  /**
   * "Start a new coordinator", after its one confirm: the service ends every
   * running coordinator of the space and starts one fresh (the restart path, so
   * the current binary's launch rules and prompt), then its chat is opened here.
   */
  startNew() {
    if (this.busy) return;
    this.busy = true;
    this.failure = null;
    this.confirming = false;
    this.cx.notify();
    this.cx.spawn(async () => {
      try {
        const next = await attach(this.client, { wait: (ms) => this.cx.sleep(ms) });
        this.client = next.client;
        if (!next.client) throw new Error("shprd's service isn't running yet");
        await freshCoordinator(next.client);
      } catch (err) {
        this.failure = String(err?.message ?? err);
      }
      this.busy = false;
      this.cx.notify();
    });
  }

  press(id) {
    if (id === "fresh") {
      this.confirming = true;
      this.failure = null;
      this.cx.notify();
    } else if (id === "coordinator") this.open();
    else if (id === "task") openAddTask();
    else if (id === "folder") openNewSpace();
  }

  render(cx) {
    const want = this.wanted();
    if (!want) {
      this.readFor = null;
      return div();
    }
    if (this.readFor !== want.space) this.readFacts(want);
    const t = theme();
    const checks = checklistRows(this.facts);
    const rows = welcomeRows(keys() ?? [], { layout: "shprd", mac: window()?.platform === "macos" });
    return v_flex()
      .id("welcome")
      .w(WIDTH)
      .px(28)
      .py(26)
      .gap(18)
      .items_center()
      .child(svg(LOGO_FILE).size(LOGO).flex_none().text_color(t.muted))
      .child(
        v_flex()
          .gap(4)
          .items_center()
          .child(div().text_size(TEXT.title).font_medium().text_color(t.foreground).child(WELCOME_WORDS.title))
          .child(div().text_size(TEXT.label).text_color(t.muted).child(WELCOME_WORDS.hint)),
      )
      .when(checks.length > 0, (el) => el.child(this.checklist(t, checks)))
      .child(
        v_flex()
          .w_full()
          .gap(8)
          .children(rows.map((row, at) => this.row(t, row, at === 0))),
      )
      .when(this.confirming, (el) => el.child(this.confirmBlock(t)))
      .when(this.failure !== null, (el) =>
        el.child(div().text_size(TEXT.label).text_color(t.danger ?? t.foreground).child(this.failure)),
      );
  }

  /** The first-run checklist: a tick or a dot, the line, and the button that fixes it. */
  checklist(t, checks) {
    return v_flex()
      .id("welcome-checklist")
      .w_full()
      .gap(6)
      .children(
        checks.map((row) =>
          h_flex()
            .id(`welcome-check-${row.id}`)
            .w_full()
            .gap(8)
            .items_center()
            .justify_between()
            .child(
              div()
                .min_w(0)
                .flex_1()
                .text_size(TEXT.label)
                .text_color(row.done ? t.muted : t.foreground)
                .child(`${row.done ? "✓" : "○"} ${row.text}`),
            )
            .when(row.action !== null, (el) =>
              el.child(
                button(t, `welcome-${row.action.id}`, this.working === row.action.id ? FIRST_RUN_WORDS.makingCommit : row.action.label, {
                  kind: "secondary",
                  size: "sm",
                  onClick: () => this.act(row.action.id),
                }),
              ),
            ),
        ),
      );
  }

  /** The warning and the one confirm click before a new coordinator replaces the running one. */
  confirmBlock(t) {
    return v_flex()
      .id("welcome-fresh-confirm")
      .w_full()
      .gap(8)
      .child(div().text_size(TEXT.label).text_color(t.foreground).child(WELCOME_WORDS.freshWarn))
      .child(
        h_flex()
          .gap(8)
          .child(
            button(t, "welcome-fresh-yes", WELCOME_WORDS.freshConfirm, {
              kind: "primary",
              size: "lg",
              onClick: () => this.startNew(),
            }),
          )
          .child(
            button(t, "welcome-fresh-no", WELCOME_WORDS.freshCancel, {
              kind: "secondary",
              size: "lg",
              onClick: () => {
                this.confirming = false;
                this.cx.notify();
              },
            }),
          ),
      );
  }

  /** One button with its key, the first one (the way back) solid. */
  row(t, row, primary) {
    const label = this.busy && (row.id === "coordinator" || row.id === "fresh") ? "Working…" : row.label;
    return h_flex()
      .w_full()
      .gap(12)
      .items_center()
      .justify_between()
      .child(
        button(t, `welcome-${row.id}`, label, {
          kind: primary ? "primary" : "secondary",
          size: "lg",
          onClick: () => this.press(row.id),
        }),
      )
      .child(
        div()
          .id(`welcome-${row.id}-keys`)
          .rounded(RADIUS.control)
          .text_size(TEXT.label)
          .text_color(t.muted)
          .child(row.keys),
      );
  }
}
