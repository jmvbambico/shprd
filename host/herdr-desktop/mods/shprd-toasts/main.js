// Toasts: the news from the service — a task landed, something needs you, a
// review failed, a pass failed — floated over the work area, three at a time.
//
// It is mounted as a floating block over the work area, and it renders nothing
// until there is something to say: a float sizes to its content, so an empty
// render is how it hides.
//
// The transport is the one the README describes and the rest of the window uses:
// find the service, read `/api/state` once, then follow `/api/changes` with the
// long poll (`lib/client.js`), waking also on the change file the service writes
// after every ledger write (`lib/watch.js`). Nothing here polls a fixed fast
// clock; a toast appears when the service says something happened, and the one
// timer is a once-a-second check for a toast whose time is up.
//
// Ported from Shepherdr's toasts (MIT):
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `mods/toasts/main.js` (a dot in the level's colour, a one-line title,
//   a body at three lines, an × on hover, a click that goes to the agent),
//   `core/toasts.js` (`SHOWN`, `WIDTH`, `BODY_MAX`, `timeoutOf`, `clip`)
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik
//
// What is shprd's own is the dedupe: every toast carries the seq of the event
// that made it (`lib/toasts.js`), so a batch replayed after a restart, or a long
// poll that answers twice, adds nothing.

import { View, div } from "gpui-kit";
import { v_flex, h_flex } from "gpui-base";
import { playSound, run, settings, spaces, theme, window } from "herdr";

import { UNCHANGED, activeFolder, attach, alive, singleFlight } from "./lib/client.js";
import { canReview } from "./lib/accept.js";
import { icon, openAccept, openTaskChat } from "./lib/panel.js";
import { herdrSpaceOf } from "./lib/tree.js";
import { spaceIndex } from "./lib/spaces.js";
import {
  BODY_MAX,
  LINES,
  WIDTH,
  clip,
  dismiss,
  layoutItem,
  levelTone,
  mergeNews,
  newsItems,
  passItem,
  visible,
} from "./lib/toasts.js";
import { RADIUS, TEXT, tone } from "./lib/tokens.js";
import { BEAT_MS, keyOf, readFeed } from "./lib/feed.js";
import { arm, createGate, focusedTask, herdrSoundsOn, shprdSoundsOn, take, wanted } from "./lib/sounds.js";

/** The body's line height, so three lines are a known height. */
const LINE = 18;
/** How often a toast whose time is up is noticed, ms. */
const EXPIRE_MS = 1000;
/** How long to wait before looking for a service that is not there, ms. */
const RETRY_MS = 5000;
/**
 * The long poll's wait in seconds. It is only a slow backstop now: the reader's token
 * (`look`) wakes the toasts the moment a board moves, so an idle window asks once per
 * this wait instead of every five seconds (MD6).
 */
const TOAST_POLL_WAIT = 20;

/** How many dismissed toast ids the copy remembers. */
const DISMISSED_KEPT = 200;

export default class Toasts extends View {
  init(_props, cx) {
    this.cx = cx;
    this.state = null;
    this.client = null;
    this.items = [];
    this.dismissed = new Set();
    this.hovered = null;
    this.frozen = null;
    this.since = null;
    // The cursor of each repository (by its directory): kept across a failed
    // read, a restart and a switch of space, so the news written meanwhile is
    // still told (the ledger's sequence is continuous across a restart).
    this.cursors = new Map();
    // The id of the standing pass failure already told (see `absorb`).
    // One per repository (by its directory), so two repositories with standing failures do not
    // re-toast on every switch (ND24).
    this.passTold = new Map();
    this.dir = null;
    this.checked = null;
    // The sound gate of each repository (by its directory): its floor is that board's sequence.
    this.gates = new Map();
    this.shown = "";
    this.run();
    cx.timer.every(EXPIRE_MS, (cx) => this.expire(cx));
    // A pass's failure is on the board, not in an event: the board is read again when
    // the window's one reader says it moved (`lib/feed.js`, D17), not on every bump of
    // the change file by a watcher of this copy's own.
    cx.timer.every(BEAT_MS, (cx) => this.look(cx));
  }

  /**
   * Follows the service for as long as this copy lives: one read of the board,
   * then the long poll, with the change file as the arm that wakes a poll the
   * service restarted under.
   *
   * A restart is noticed before anything is read (`attach` compares the id in
   * `service.json`), and the `since` cursor starts again from the new service's
   * board: a sequence from another run's log names nothing this one wrote (M10
   * gate bug 5).
   */
  run() {
    const cx = this.cx;
    cx.spawn(async () => {
      for (;;) {
        try {
          const next = await attach(this.client, { wait: (ms) => cx.sleep(ms) });
          if (!next.client) {
            this.client = null;
            await cx.sleep(RETRY_MS);
            continue;
          }
          if (next.restarted) this.forget();
          this.client = next.client;
          this.switchRepo(this.client.dir);
          if (this.since !== null && this.checked !== this.client) {
            // A cursor kept from before: a service that answers with a lower
            // sequence than it names does not know it, and it starts again from
            // that service's own board. Otherwise the events since it are told.
            const first = await this.client.state();
            this.state = first;
            if (Number.isInteger(first?.seq) && first.seq < this.since) this.since = first.seq;
            this.checked = this.client;
            // News told while the window was away or restarting is the toasts', never a sound.
            arm(this.gate(), first?.seq);
            this.absorb([], this.state);
            cx.notify();
          }
          if (this.since === null) {
            // What happened before the window opened is the board's to tell, not
            // a toast's: the list starts at the sequence this reading is at.
            const first = await this.client.state();
            this.state = first;
            this.since = Number.isInteger(first?.seq) ? first.seq : 0;
            this.checked = this.client;
            arm(this.gate(), this.since);
            this.absorb([], this.state);
            cx.notify();
          }
          // A shorter wait than the board panes': a switch of repository is noticed between polls.
          const change = await this.client.changes(this.since, TOAST_POLL_WAIT);
          if (change) {
            const ahead = Number.isInteger(change.seq) ? change.seq : this.since;
            this.since = Math.max(this.since, ahead);
            const events = change.events ?? [];
            if (events.length > 0) {
              // The events say what happened; the snapshot says in whose words. The
              // board held is sent as `since`: one the reader already brought is a 304.
              const answer = await this.client.state(this.state?.version ?? null);
              if (answer !== UNCHANGED) this.state = answer;
              this.absorb(events, this.state);
              cx.notify();
            }
          } else if (!(await alive(this.client))) {
            // A long poll that answers nothing is either "nothing happened yet"
            // or a port that has gone away, and only one of those is worth
            // waiting on: ask the handshake, and start again when it fails.
            this.client = null;
            await cx.sleep(RETRY_MS);
          }
        } catch {
          // A service that restarted answers with another id, so the next look
          // finds the new port instead of dialling a dead one.
          this.client = null;
          await cx.sleep(RETRY_MS);
        }
      }
    });
  }

  /**
   * Forgets the old service's board and cursor.
   *
   * The toasts already shown stay: they are what the person has been told, and a
   * restart is not a reason to say it again. The ones still waiting to be drawn
   * are kept by `mergeNews`' seq, so no line arrives twice.
   */
  forget() {
    this.state = null;
    this.checked = null;
  }

  /** Keeps the cursor of the repository left and takes up the one arrived at. */
  switchRepo(dir) {
    if (this.dir === dir) return;
    if (this.dir !== null && this.since !== null) this.cursors.set(this.dir, this.since);
    this.dir = dir;
    this.since = this.cursors.get(dir) ?? null;
    this.state = null;
    this.checked = null;
  }

  /** Reads the board again when the reader's token names one this copy does not hold. */
  look(cx) {
    if (!this.client || this.since === null) return;
    const feed = readFeed();
    const key = keyOf(this.client.folder ?? activeFolder());
    const entry = feed?.boards?.[key] ?? null;
    if (!entry || feed.sid !== this.client.id() || entry.v === (this.state?.version ?? null)) return;
    const stamp = `${feed.sid}|${key}|${entry.v}`;
    if (stamp === this.feedSeen) return;
    this.feedSeen = stamp;
    this.reload(cx);
  }

  /** Re-reads the board once, without waiting for the long poll to answer. */
  reload(cx) {
    // A read already in flight is asked for one more run, without a new task
    // waiting on it: spawned waiters would pile up when changes outrun a read.
    if (this.__flight) {
      this.__again = true;
      return;
    }
    cx.spawn(() =>
      singleFlight(this, async () => {
        try {
          if (!this.client) return;
          const answer = await this.client.state(this.state?.version ?? null);
          if (answer === UNCHANGED) return;
          this.state = answer;
          // The events since the cursor, read at once (the token says the board moved),
          // so the long poll is not what tells the news.
          let events = [];
          if (this.since !== null) {
            const change = await this.client.changes(this.since, 0);
            if (change) {
              const ahead = Number.isInteger(change.seq) ? change.seq : this.since;
              this.since = Math.max(this.since, ahead);
              events = change.events ?? [];
            }
          }
          this.absorb(events, this.state);
          cx.notify();
        } catch {
          this.client = null;
        }
      }),
    );
  }

  /** The sound gate of the repository the window is on. */
  gate() {
    const dir = this.dir ?? "";
    if (!this.gates.has(dir)) this.gates.set(dir, createGate());
    return this.gates.get(dir);
  }

  /** Whether shprd's own `sounds.enabled` is on: read from the service, on when it cannot be read. */
  async shprdOn() {
    try {
      return shprdSoundsOn(await this.client?.settings());
    } catch {
      return true;
    }
  }

  /**
   * Plays Herdr's "blocked" or "done" sound for the news in `events` (see `lib/sounds.js`
   * for the rules). Herdr's switch is read first and shprd's only when a sound is asked for.
   */
  async sound(events, state) {
    const asks = wanted(events, state);
    if (asks.length === 0) return;
    const gate = this.gate();
    const on = herdrSoundsOn(settings()) && (await this.shprdOn());
    const focus = focusedTask(window(), spaceIndex(spaces()).tasks);
    for (const kind of take(gate, asks, { now: Date.now(), on, focusedTask: focus })) {
      try {
        playSound(kind);
      } catch {
        // A sound that cannot play is not worth a broken toast.
      }
    }
  }

  /** Adds what the events and the snapshot say, deduped by their seq. */
  absorb(events, state) {
    this.sound(events, state).catch(() => {});
    const items = newsItems(events, state);
    const pass = passItem(state);
    // A standing failure is told once (D7). Its item leaves the list after
    // KEEP_MS or behind newer news, and the next board read would otherwise add
    // it again as new; only a different failure, or the same one after a pass
    // that failed nothing, is told again.
    // Every failed step is part of the key, not only the first one.
    const dir = this.dir ?? "";
    this.passTold ??= new Map();
    if (!pass) {
      if (state?.last_tick) this.passTold.delete(dir);
    } else {
      const key = `${pass.id}|${(state?.last_tick?.failed ?? []).map((f) => `${f?.step}:${f?.task ?? ""}`).join(",")}`;
      if (key !== this.passTold.get(dir)) {
        this.passTold.set(dir, key);
        items.push(pass);
      }
    }
    // The layout update is told once per version for the life of this copy.
    const layout = layoutItem(state);
    this.layoutTold ??= new Set();
    if (layout && !this.layoutTold.has(layout.id)) {
      this.layoutTold.add(layout.id);
      items.push(layout);
    }
    if (items.length === 0) return;
    this.items = mergeNews(this.items, items);
  }

  /** The time toasts expire by: frozen at the moment the pointer came onto one. */
  clock() {
    return this.frozen ?? Date.now();
  }

  /**
   * The pointer on a toast holds every toast's expiry (Shepherdr's rule,
   * `mods/toasts/main.js:21-32`): time stops while it is there, and when it goes
   * each toast gets back the time it was held, so none has lost any.
   */
  hover(id, on, cx) {
    if (on) {
      if (this.frozen === null || this.frozen === undefined) this.frozen = Date.now();
      this.hovered = id;
    } else if (this.hovered === id) {
      this.hovered = null;
      const from = this.frozen ?? Date.now();
      const held = Date.now() - from;
      this.frozen = null;
      // Only the toasts that were there when the pointer arrived were held.
      this.items = this.items.map((item) => (item.at <= from ? { ...item, at: item.at + held } : item));
    }
    cx?.notify?.();
  }

  /** Notices a toast whose time is up, and redraws only when one went. */
  expire(cx) {
    const list = visible(this.items, this.clock(), this.dismissed);
    const key = list.map((item) => item.id).join("|");
    if (key === this.shown) return;
    this.shown = key;
    cx.notify();
  }

  /**
   * A click on a toast goes to the thing it is about.
   *
   * A toast about a task that is ready for review opens the Accept dialog, so the
   * decision it announces is one click away. That entry point is shprd's own:
   * Shepherdr's toast click goes to the agent.
   */
  open(item) {
    const task = (this.state?.tasks ?? []).find((entry) => entry.id === item.task);
    if (task && canReview(task)) {
      openAccept({ task: task.id, title: task.title });
      return;
    }
    // A toast that says a task needs the person opens that task's thread, where
    // the card that asks is in the timeline (the Asks panel is gone).
    if (item.level === "warning" && item.task && task) {
      openTaskChat({ task: task.id, herdr: herdrSpaceOf(this.state, task.space, spaces() ?? []) }, { card: true });
      return;
    }
    const space = spaceIndex(spaces()).tasks.get(item.task);
    if (space?.id) {
      run("space.select", { id: space.id });
      return;
    }
    run("layout.select", { stack: "panel-body", child: "tasks" });
    run("layout.show", { id: "panel" });
  }

  /** The × on a toast: this one is read, and the person said so. */
  dismiss(id, cx) {
    // The toast under the pointer is gone, so the pointer has left it.
    this.hover(id, false, null);
    this.dismissed.add(id);
    // The list is bounded, and an id names a toast that is gone for good: only
    // the newest matter, so a window left open for days does not remember every
    // × ever pressed (D22).
    if (this.dismissed.size > DISMISSED_KEPT) {
      const keep = [...this.dismissed].slice(-DISMISSED_KEPT);
      this.dismissed = new Set(keep);
    }
    this.items = dismiss(this.items, id);
    this.shown = "";
    cx?.notify?.();
  }

  render(cx) {
    const t = theme();
    const colors = tone(t);
    const list = visible(this.items, this.clock(), this.dismissed);
    // A float sizes to its content: nothing to say is nothing drawn.
    if (list.length === 0) return div();
    return v_flex()
      .id("toasts")
      .w(WIDTH)
      .children(list.map((item, at) => this.item(t, colors, item, at === 0, cx)));
  }

  /**
   * One toast: a dot in its level's colour, a one-line title, a body at three
   * lines, and the × that dismisses it.
   *
   * The dot is filled, so a toast reads at a glance, and the × keeps its place
   * and shows only while the pointer is on the toast.
   */
  item(t, colors, item, first, cx) {
    const shape = levelTone(item.level);
    const fill = shape === "accent" ? t.accent : (colors[shape] ?? t.accent);
    return h_flex()
      .id(`toast-${item.id}`)
      .w_full()
      .px(12)
      .py(10)
      .gap(10)
      .items_start()
      .rounded(RADIUS.card)
      // The float around the mod is the one card: a toast draws no frame or
      // background of its own, and each one after the first has a divider on top.
      .when(!first, (el) => el.border_t(1).border_color(t.border).rounded(0))
      .cursor_pointer()
      .hover((style) => style.bg(t.hover))
      .on_hover((over, own) => this.hover(item.id, over, own ?? cx))
      .on_click(() => this.open(item))
      .child(div().w(8).h(8).mt(5).flex_none().rounded(4).bg(fill))
      .child(
        v_flex()
          .flex_1()
          .min_w(0)
          .gap(2)
          .child(
            div()
              .min_w(0)
              .truncate()
              .text_size(TEXT.body)
              .font_semibold()
              .text_color(t.foreground)
              .child(item.title ?? ""),
          )
          .when(Boolean(item.body), (el) =>
            el.child(
              div()
                .max_h(LINE * LINES)
                .overflow_hidden()
                .line_height(`${LINE}px`)
                .text_size(TEXT.label)
                .text_color(t.muted)
                .child(clip(item.body, BODY_MAX)),
            ),
          ),
      )
      // The × keeps its place and shows on hover, so nothing moves when it does.
      .child(
        div()
          .id(`toast-x-${item.id}`)
          .size(20)
          .flex_none()
          .flex()
          .items_center()
          .justify_center()
          .rounded(RADIUS.control)
          .when(this.hovered === item.id, (el) =>
            el
              .cursor_pointer()
              .text_color(t.dim)
              .hover((style) => style.bg(t.hover).text_color(t.foreground))
              .on_mouse_down("left", (_event, own) => own?.stop_propagation?.())
              .on_click((_event, own) => {
                own?.stop_propagation?.();
                this.dismiss(item.id, own ?? cx);
              })
              .child(icon("x", 14, t.dim)),
          ),
      );
  }
}
