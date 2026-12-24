// The Tasks panel: the run's board, one row a task, grouped by the word shprd's
// rules give it — with the person's own verbs on each row and a form that adds a
// task.
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `mods/tasks/main.js` (the header, the filter row, the grouped list of
//   two-line rows, the one act at the end of a row, and the drill-in that opens
//   the task in this panel rather than beside it), `lib/dot.js` (the 14 px status
//   glyph)
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik
//
// The data path is shprd's: the service folds the ledger and derives each task's
// word (`GET /api/state`), so this panel never decides what a task is doing. Its
// live arms are the change file the service touches after every write
// (`lib/watch.js`: `watchFolder`) and a timer as the floor; both re-read the one
// aggregate document, never one row at a time — a Herdr `fetch` costs ~115 ms
// (M7ef §2.11).
//
// The verbs are the engine's own: Start is `task.start`, Retry `task.retry`, Stop
// `task.stop` — each on `POST /api/action`, where the same transition rules the
// CLI enforces decide whether it may happen. A refusal is drawn where the person
// pressed, in the service's words, because that is what says why nothing moved.

import { View, div } from "gpui-kit";
import { Input, InputState, h_flex, v_flex } from "gpui-base";
import { exec, nextCommand, openOverlay, run, setShared, shared, spaces, theme } from "herdr";

import { RepoCache, activeFolder, attach, ensureClient, heldLine, normalizeFolder, downNotice, onNoService, onReadError, markSwitched, press, readBoard, reason, shownSpace, singleFlight } from "./lib/client.js";
import { errorLine, startReview } from "./lib/optimistic.js";
import {
  counts,
  etaMinutes,
  GROUP_MODES,
  filterChips,
  groupMode,
  listView,
  look,
  newTask,
  paneState,
  rowActions,
  extraActions as more,
  actionBody,
  secondLine,
  taskIds,
  forYou,
  integrationUrl,
  APPROVE_NOTE,
  RUN_WORDS,
  runStrip,
} from "./lib/board.js";
import { MENU, menuHeight, tasksMenu } from "./lib/menu.js";
import { needsUserKey } from "./lib/userkey.js";
import { FIRST_RUN_WORDS, ghSignedIn, hasNoCommit, makeFirstCommit, openGhLogin } from "./lib/firstrun.js";
import { badge, card, cardHeader, countBadge, keycap, note, activeTaskId, openAccept, openCoordinatorChat, openTaskChat, openThread, segmented, statusGlyph } from "./lib/panel.js";
import { followPick, graphRows, herdrSpaceOf, scopeToSpace, spacesOf } from "./lib/tree.js";
import { H, RADIUS, TEXT, ref, SPACE, tone } from "./lib/tokens.js";
import { followFeed } from "./lib/feed.js";
import { updatePick } from "./lib/picks.js";

/** The reason "Clear old tasks" records when the person types none. */
const CLEAR_REASON = "Old tasks from an earlier session";

/**
 * What the view keeps per space (repository), with a fresh value for a space not
 * seen yet: open confirms and forms and verbs in flight. The view is one object
 * shared by every space, so these are parked on a switch (`keepSpace`) and put
 * back on return (`restoreSpace`), never drawn in a space that did not open them.
 */
const SPACE_FIELDS = [
  ["busy", () => new Map()],
  ["adding", () => false],
  ["addError", () => null],
  ["sending", () => false],
  ["titleField", () => null],
  ["scopeField", () => null],
  ["acceptanceField", () => null],
  ["depsField", () => null],
  ["clearing", () => null],
  ["clearBusy", () => false],
  ["clearError", () => null],
  ["clearReason", () => null],
  ["endingRun", () => null],
  ["endBusy", () => false],
  ["barMenu", () => false],
  ["approveBusy", () => false],
  ["startProposal", () => null],
  ["startBusy", () => false],
  ["pausing", () => false],
];

/** How often the per-repository task counts are read again, ms. */
const COUNTS_MS = 20_000;
/** How often `gh` and git are asked about the first-run lines. */
const FIRST_RUN_MS = 20_000;

/** The font shprd's ids and the graph's guide lines are set in. */
const MONO = "JetBrains Mono";

export default class Tasks extends View {
  init(_props, cx) {
    this.cx = cx;
    // The board each repository was last read as, kept for the window's life: a
    // switch of space shows that repository's last board at once and the read
    // refreshes it in place. `state` is the shown repository's entry; null means
    // nothing was read for it yet, which draws "Loading tasks…", never an empty state.
    this.cache = new RepoCache();
    this.cache.label = "Tasks";
    this.shownKey = this.cache.key();
    this.state = this.cache.get();
    this.failure = null;
    this.client = null;
    // How many tasks each repository holds (`GET /api/repos`), by folder key: it is
    // what tells "known empty" from "has tasks, still reading" before a board has
    // been read. Absent until the first answer.
    this.counts = new Map();
    this.countsAt = 0;
    // The verb each row is waiting on (`{id, label}` by task id): its pill is busy
    // from the press until the board has been read again.
    this.busy = new Map();
    // The add-task form: closed until the header's `+` is pressed, then its three
    // fields are state that lives as long as the form is open.
    this.adding = false;
    this.addError = null;
    this.sending = false;
    // The last verb's refusal, kept until the next press or the next read.
    this.actionError = null;
    this.handle = cx.focus_handle();
    // The list's own state, remembered across reloads like Shepherdr's (`shut`,
    // `filter`, `alldone`): folded headings, the filter chip, Done opened and
    // Done shown whole. `localStorage` may be missing or throw, so every use is
    // guarded and the panel draws the same without it.
    this.shut = new Set(this.load("shut", []));
    this.filter = this.load("filter", "all");
    this.doneOpen = this.load("doneopen", false) === true;
    // "Older": the folded group of stale leftovers, and its one-confirm clear.
    this.olderOpen = this.load("olderopen", false) === true;
    this.clearing = null;
    // "close" or "end" while the person's confirm to end the run is open.
    this.endingRun = null;
    this.barMenu = false;
    this.endBusy = false;
    this.approveBusy = false;
    this.startProposal = null;
    this.startBusy = false;
    this.clearBusy = false;
    this.clearError = null;
    this.clearReason = null;
    this.allDone = this.load("alldone", false) === true;
    this.searching = false;
    // Group by (For you / Space / Status), remembered.
    this.groupBy = groupMode(this.load("groupby", "you"));
    this.chips = [];
    // PROTOTYPE (SHPR-18): one panel, two views of the same board.
    this.view = this.load("view", "tasks") === "graph" ? "graph" : "tasks";
    // The search field: "Filter tasks", filters as you type. Esc clears it; F gets
    // to it while the list holds the keyboard (Shepherdr `mods/tasks/main.js`).
    this.query = InputState.new({ placeholder: "Filter tasks" });
    this.query.on("change", (_e, cx) => cx.notify());
    this.query.on("focus", (_e, cx) => {
      this.searching = true;
      cx.notify();
    });
    this.query.on("blur", (_e, cx) => {
      this.searching = false;
      cx.notify();
    });
    // First-run facts (SHP-21): `gh` signed in or not, and whether the repository has a
    // commit. `null` is "not told yet", which draws nothing.
    this.ghIn = null;
    this.noCommit = null;
    this.firstAt = 0;
    this.makingCommit = false;
    this.readFirstRun(cx);
    this.refresh();
    // The board comes from the window's one reader (`lib/feed.js`, D17): this pane reads
    // only when the reader's token names a board it does not hold, and on its own slow floor.
    followFeed(this, cx);
    // New task from anywhere (`openAddTask` in `lib/panel.js`) is a shared request,
    // because this mod's commands do not exist while it is not the shown child.
    this.takeAdd(cx);
    this.takeFocus(cx);
    cx.timer.every(300, (cx) => {
      this.takeAdd(cx);
      this.takeFocus(cx);
      this.takeChoice();
      // The pick is kept true here, never from `render`: a shared write repaints every mod (D19).
      this.tidyPick();
      if (Date.now() - this.countsAt > COUNTS_MS) this.readCounts(cx);
      if (Date.now() - this.firstAt > FIRST_RUN_MS) this.readFirstRun(cx);
      // A switch of space is noticed on this beat: the cached board is drawn at
      // once and read again now, not at the next 4 s floor.
      if (shownSpace() !== this.shownKey) {
        this.sync();
        markSwitched(this);
        cx.notify();
        this.refresh(cx);
      }
    });
    // The app's own way into a focusable mod: every command is delivered here by
    // name (`run("shprd-tasks.add")`, the palette, a key), and the loop is one
    // `nextCommand()` at a time so a slow read never queues a second press.
    cx.spawn(async (cx) => {
      for (;;) {
        const command = await nextCommand();
        if (command === "add") this.beginAdd(cx);
        else if (command === "open") this.openShared();
        else if (command.startsWith("thread:")) {
          // `run("shprd-tasks.thread:T1")` or `…thread:T1:terminal`: the palette's and
          // a script's way into one task's thread, by id.
          const [, id, view] = command.split(":");
          const task = (this.state?.tasks ?? []).find((entry) => entry.id === id);
          if (task) this.open(task, view === "terminal" ? "terminal" : "chat");
        } else if (command.startsWith("press:")) {
          // `run("shprd-tasks.press:task.accept:T1")`: a script's way to press a task
          // action exactly as a row's pill or the card does (the same `verb`, so the
          // same optimistic layer), which a live check has no pointer for.
          const [, kind, id] = command.split(":");
          const task = (this.state?.tasks ?? []).find((entry) => entry.id === id);
          if (task) this.verb(task, kind);
        } else if (command === "graph") this.show("graph");
        else if (command === "tasks") this.show("tasks");
        else if (command === "group") this.popup("group");
        else if (command === "group-you" || command === "group-space" || command === "group-status") {
          this.setGroup(command.slice("group-".length));
        } else if (command === "filter-all") this.pick("all");
        else if (command.startsWith("filter:")) {
          // `run("shprd-tasks.filter:working")`: a script's way to choose a filter chip
          // when a live check has no pointer for it (same `pick` as a click).
          this.pick(command.slice("filter:".length));
        }
        else if (command === "focus") {
          this.handle.focus();
          cx.notify();
        } else if (command === "search") this.query.focus();
      }
    });
  }

  /**
   * Reads the board once; a service that restarted or went away is noticed and
   * looked for again, so the panel never keeps painting an old board.
   *
   * Two things make that true and both are in `lib/client.js`: `attach` compares
   * the `service.json` on disk with the id this panel's client was made from (a
   * restarted service writes a new one, even on the same port), and `state()`
   * throws rather than answering `null` when nothing answers at all. A restart
   * clears what this panel cached, and the board is read whole again — which is
   * why a task added while the service was down appears without reloading the
   * layout (bug 5 of the M10 gate).
   */
  refresh(cx = this.cx) {
    // One read at a time: a refresh asked for while another runs is folded into
    // one more run after it, never started beside it.
    return singleFlight(this, () => this.readOnce(cx));
  }

  /** Asks `gh` and git once, on a slow floor: a sign-in made in a pane shows up on the next ask. */
  readFirstRun(cx) {
    this.firstAt = Date.now();
    const folder = this.client?.folder ?? activeFolder() ?? null;
    cx.spawn(async (cx) => {
      const [ghIn, noCommit] = await Promise.all([ghSignedIn(exec), hasNoCommit(exec, folder)]);
      if (ghIn !== this.ghIn || noCommit !== this.noCommit) {
        this.ghIn = ghIn;
        this.noCommit = noCommit;
        cx.notify();
      }
    });
  }

  /** "Make the first commit": made for the person; a refusal is said in plain words. */
  makeCommit() {
    const folder = this.client?.folder ?? activeFolder() ?? null;
    if (this.makingCommit || !folder) return;
    this.makingCommit = true;
    this.actionError = null;
    this.cx.notify();
    this.cx.spawn(async (cx) => {
      try {
        await makeFirstCommit(exec, folder);
        this.noCommit = false;
      } catch (err) {
        this.actionError = String(err?.message ?? err);
      }
      this.makingCommit = false;
      cx.notify();
    });
  }

  /** The first-run lines above the list: GitHub signed out, and a repository with no commit, each with its button. */
  firstRunBlock(t) {
    const blocks = [];
    if (this.ghIn === false) {
      blocks.push(
        note(t, FIRST_RUN_WORDS.ghOut),
        div().mx(12).child(this.button(t, "gh-sign-in", FIRST_RUN_WORDS.signIn, false, () => openGhLogin(run))),
      );
    }
    if (this.noCommit === true) {
      blocks.push(
        note(t, FIRST_RUN_WORDS.noCommit),
        div().mx(12).child(
          this.button(t, "first-commit", this.makingCommit ? FIRST_RUN_WORDS.makingCommit : FIRST_RUN_WORDS.makeCommit, true, () =>
            this.makeCommit(),
          ),
        ),
      );
    }
    return blocks;
  }

  /** One read of the service and one repaint; [`refresh`] is what callers use. */
  async readOnce(cx) {
    try {
      const next = await attach(this.client, { wait: (ms) => cx.sleep(ms) });
      if (!next.client) {
        // A service being replaced keeps its board on screen for a minute under one quiet
        // line (D23); one that is gone for good has its boards thrown away.
        if (onNoService(this)) {
          cx.notify();
          return;
        }
        this.cache = new RepoCache();
        this.cache.label = "Tasks";
        this.state = null;
        this.failure = downNotice();
        cx.notify();
        return;
      }
      if (next.restarted) this.forget();
      this.client = next.client;
      const quiet = this.failure === null && !this.holding;
      // Kept under the repository it was read for; what is shown is whichever one
      // the window shows now, so a read that finished after a switch is not drawn.
      // A 304 keeps the board held, the same object, and repaints nothing (D17, D19).
      const changed = await readBoard(this);
      this.failure = null;
      const asked = JSON.stringify(this.question ?? null);
      await this.readQuestion();
      // A question that came or went repaints even when the board itself held (a 304).
      const questionChanged = JSON.stringify(this.question ?? null) !== asked;
      if (this.countsAt === 0) this.readCounts(cx);
      if (!changed && quiet && !questionChanged) return;
      this.sync();
    } catch (err) {
      onReadError(this, err);
    }
    cx.notify();
  }

  /**
   * Reads the question the coordinator's terminal waits on, while a coordinator runs:
   * it is a card in "For you" even when the coordinator's tab is closed. A read that
   * fails keeps what was known; no running coordinator is no question.
   */
  async readQuestion() {
    const running = (this.state?.live_agents ?? this.cache.get()?.live_agents ?? []).some(
      (agent) => agent.role === "coordinator" && !agent.ended_ms,
    );
    if (!running) {
      this.question = null;
      return;
    }
    try {
      this.question = (await this.client.coordinatorQuestion()) ?? null;
    } catch {
      // Keep the question as it was.
    }
  }

  /**
   * Answers the coordinator's question by choice: `POST /api/chat/answer`, which presses
   * the keys in the coordinator's terminal, tab open or not.
   */
  async answerQuestion(question, option) {
    if (this.busy.has(`QUESTION:${question.id}`)) return;
    const busy = this.busy;
    const key = this.shownKey;
    busy.set(`QUESTION:${question.id}`, { id: String(option), label: "Sending…" });
    this.cx.notify();
    try {
      await this.client.answerQuestion("coordinator", question.id, { option });
      this.question = null;
    } catch (err) {
      if (key === this.shownKey) this.actionError = `Answer: ${reason(err)}`;
    }
    busy.delete(`QUESTION:${question.id}`);
    await this.refresh();
  }

  /**
   * Answers a coordinator's proposal from its task's row: Confirm runs the verb
   * (the service writes it as the person), Decline leaves it. `POST /api/asks/answer`.
   */
  async answerProposal(task, act) {
    if (this.busy.has(task.id)) return;
    const busy = this.busy;
    const key = this.shownKey;
    busy.set(task.id, { id: act.id, label: "Sending…" });
    this.actionError = null;
    this.cx.notify();
    try {
      if (!(this.client || (await ensureClient(this)))) {
        this.actionError = downNotice();
      } else {
        await this.client.answerAsk(task.id, act.ask, act.answer);
      }
    } catch (err) {
      if (key === this.shownKey) this.actionError = `${act.label}: ${reason(err)}`;
    }
    busy.delete(task.id);
    await this.refresh();
    this.cx.notify();
  }

  /**
   * Drops what was read from the service that just went away.
   *
   * The board itself is replaced by the next read; what is kept is what was said
   * *about* a board — a refusal from a verb, a half-typed task — and neither is
   * true of the new service's run.
   */
  forget() {
    // The cached boards stay: an old board drawn until the next read is better than
    // an empty pane, and the read replaces it in place.
    this.actionError = null;
    this.addError = null;
  }

  /** What the shown repository's body is: `list`, `loading`, `empty` or `neutral` (see [`paneState`]). */
  pane() {
    return paneState({ cached: this.state !== null, count: this.counts.get(this.cache.key()) });
  }

  /**
   * Reads how many tasks each served repository holds, one light call, and
   * repaints. Asked at start and every [`COUNTS_MS`]; a failure leaves
   * the counts as they were (the pane is then neutral, not wrong).
   */
  async readCounts(cx = this.cx) {
    if (!this.client || this.countsBusy) return;
    this.countsBusy = true;
    try {
      const answer = await this.client.repos();
      const next = new Map();
      for (const repo of answer?.repos ?? []) {
        if (Number.isFinite(repo.tasks)) next.set(normalizeFolder(repo.root), repo.tasks);
      }
      this.counts = next;
      this.countsAt = Date.now();
    } catch {
      // Keep what was known.
    }
    this.countsBusy = false;
    cx.notify();
  }

  /**
   * Points `state` at the shown repository's cached board, once per switch. A
   * repository nothing was read for gives null: the pane says it is loading.
   */
  sync() {
    const key = this.cache.key();
    if (key !== this.shownKey) {
      this.keepSpace(this.shownKey);
      this.shownKey = key;
      this.failure = null;
      this.actionError = null;
      this.restoreSpace(key);
    }
    this.state = this.cache.get();
  }

  /**
   * Parks the shown space's transient state (open confirms and forms, busy
   * verbs) under `key`, so what one space opened is never drawn in another.
   */
  keepSpace(key) {
    if (!this.perSpace) this.perSpace = new Map();
    const kept = {};
    for (const [field] of SPACE_FIELDS) kept[field] = this[field];
    this.perSpace.set(key, kept);
  }

  /** Puts back what `key`'s space had open, or the closed defaults for a space not seen yet. */
  restoreSpace(key) {
    const kept = this.perSpace?.get(key);
    for (const [field, fresh] of SPACE_FIELDS) this[field] = kept ? kept[field] : fresh();
  }

  /**
   * Sets transient fields of the space `key`: on the view when it is shown, in
   * its parked copy when the person has since moved to another space, so an
   * answer that comes late never lands in the wrong space.
   */
  setSpace(key, patch) {
    if (key === this.shownKey) return void Object.assign(this, patch);
    const kept = this.perSpace?.get(key);
    if (kept) Object.assign(kept, patch);
  }

  /**
   * The picked space, kept true: a pick whose space was closed (or the window's
   * space moving on) is replaced by the window's own space, so the panes follow
   * the space the person is in and never name a space that is gone. A folder
   * closed and added again is a new space with a new id.
   */
  tidyPick() {
    const list = spaces() ?? [];
    const now = list.find((space) => space?.active)?.id ?? null;
    const picked = this.picked();
    // Resolve against the board of the folder now shown as well as the one drawn:
    // a click on another repository's row writes that repository's id before the
    // board is swapped in.
    const shown = this.cache.get();
    const both = { ...(this.state ?? {}), spaces: [...(this.state?.spaces ?? []), ...(shown?.spaces ?? [])] };
    const next = followPick(both, picked, list, this.lastActive ?? null);
    // A compare on the value: a pick another pane made since `picked` was read wins.
    if (next !== picked) updatePick((now) => (now === picked ? next : followPick(both, now, list, this.lastActive ?? null)));
    this.lastActive = now ?? this.lastActive ?? null;
  }

  /** The picked space's id after [`tidyPick`], or null for "All spaces". */
  picked() {
    return shared("spaces.picked") ?? null;
  }

  /**
   * Opens a task in the panel's drill-in: its head over its chat.
   *
   * Which task is shown is shared (`tasks.thread`, Shepherdr's own contract), so
   * the card, the head and the PR view all read the same one rather than each
   * keeping a copy that a reload can lose.
   */
  open(task, view = "chat") {
    // The integration pull request is no task: it opens the pull request on the
    // forge, and with no URL known opens nothing (never an empty thread).
    if (task?.synthetic === "run_wide" || task?.synthetic === "coordinator_question") {
      // A coordinator whose tab was closed has none to select: the service gives it back.
      if (openCoordinatorChat(String(task.id ?? "").replace(/^(NEED|QUESTION):/, "") || null) === null) {
        Promise.resolve(this.client?.openCoordinator()).catch(() => {});
      }
      return;
    }
    if (task?.synthetic) {
      const url = integrationUrl(task);
      if (url !== null) this.cx.open_url(url);
      return;
    }
    openThread({ task: task?.id ?? null, title: task?.title ?? "" }, view);
    this.cx.notify();
  }

  /**
   * A click on a task's row or node: its chat opens as a tab in the main pane (or
   * the open tab is shown), and this panel stays as it is. A task that waits on
   * the person's own question also scrolls the chat to that card. The full
   * in-panel thread is the row's `›`, or `open`.
   */
  openChat(task) {
    if (!task || task.synthetic) {
      this.open(task);
      return;
    }
    const ask = task.derived?.status === "needs_you" && forYou(task);
    openTaskChat({ task: task.id, herdr: herdrSpaceOf(this.state, task.space, spaces()) }, { card: ask });
    this.cx.notify();
  }

  /**
   * Opens the task the window already shares as `tasks.thread`.
   *
   * It is how another mod asks for this panel's drill-in — the sidebar's row menu
   * "Open task" — without naming a stack child here, which the thread's own views
   * may move: the shared id is the contract (Shepherdr's, `tasks.thread`), and this
   * panel owns what opening one shows.
   */
  openShared() {
    const thread = shared("tasks.thread");
    if (!thread?.task) return;
    this.open({ id: thread.task, title: thread.title ?? "" }, thread.view ?? "chat");
  }

  /** Switches the panel between its Tasks list and its Graph, remembered. */
  show(view) {
    this.view = view === "graph" ? "graph" : "tasks";
    this.save("view", this.view);
    run("layout.select", { stack: "tasks", child: "tasks-list" });
    this.cx.notify();
  }

  /** Reads one remembered value, or `fallback` when storage is missing or empty. */
  load(key, fallback) {
    try {
      const raw = localStorage.getItem(`tasks.${key}`);
      return raw === null ? fallback : JSON.parse(raw);
    } catch {
      return fallback;
    }
  }

  /** Remembers one value; a storage that refuses is not an error. */
  save(key, value) {
    try {
      localStorage.setItem(`tasks.${key}`, JSON.stringify(value));
    } catch {
      // Nothing to do: the panel works the same, it just forgets on reload.
    }
  }

  /**
   * Takes what a popup picked (`tasks.choice`, written by the menu mod), once.
   *
   * The popups are the menu mod's own window, so the pick comes back as a shared
   * request and not as a call.
   */
  takeChoice() {
    const req = shared("tasks.choice");
    if (!req || req.at === this.lastChoice) return;
    this.lastChoice = req.at;
    if (Date.now() - req.at > 10_000) return;
    if (req.menu === "group") this.setGroup(req.key);
    else if (req.menu === "view") this.show(req.key);
    else if (req.menu === "run" && req.key === "end" && runStrip(this.state)?.canEnd) this.beginEndRun("end");
  }

  /** Picks how the list is grouped, remembered. */
  setGroup(key) {
    this.groupBy = groupMode(key);
    this.save("groupby", this.groupBy);
    this.cx.notify();
  }

  /**
   * Opens the header's ⋯ popup: Group by (the Tasks list only) and a Run section
   * with "End run…" when the run offers it.
   */
  popup(menu) {
    const items = GROUP_MODES;
    const current = this.groupBy;
    const group = this.view === "tasks";
    const end = runStrip(this.state)?.canEnd === true;
    const rows = tasksMenu({ menu, items, current, group, end });
    if (rows.length === 0) return;
    openOverlay({
      mod: "shprd-menu",
      kind: "popup",
      width: MENU.tasks,
      height: menuHeight(rows),
      props: { tab: "tasks", tasks: { menu, items, current, group, end } },
    });
  }

  /** Folds or unfolds one heading, remembered. */
  fold(key) {
    if (this.shut.has(key)) this.shut.delete(key);
    else this.shut.add(key);
    this.save("shut", [...this.shut]);
    this.cx.notify();
  }

  /** Picks a filter chip (a status word, or `all`), remembered. */
  pick(key) {
    this.filter = key;
    this.save("filter", key);
    this.cx.notify();
  }

  /** Clears the search and, when it was already empty, gives the keyboard back to the list. */
  clearSearch() {
    if ((this.query.value() ?? "") === "") {
      this.handle.focus();
    } else {
      this.query.set_value("");
    }
    this.cx.notify();
  }

  /**
   * Posts one of the person's verbs and says what happened.
   *
   * A refusal is kept and drawn: a press that moved nothing must not look like
   * one that did. The board is read again after success, so the row shows the
   * status the engine's own pass would give it.
   */
  async verb(task, action, act = null) {
    // Accept and Override are the person's decision and go through the Accept popup,
    // which shows what is being accepted (a protected path too): an Accept is pressed
    // there at once and goes straight through with the user key, or the popup shows
    // the one line that says to set the login password in Settings.
    if (needsUserKey(action)) {
      openAccept({ task: task.id, title: task.title, snapshot: task, ...(action === "task.accept" ? { press: "task.accept" } : {}) });
      return;
    }
    // A press while the pane has no client looks for the service first (D2).
    if (!(this.client || (await ensureClient(this)))) {
      this.actionError = downNotice();
      this.cx.notify();
      return;
    }
    this.actionError = null;
    // The row, the Graph, the status bar and the chat change at once (the
    // optimistic layer, `press`); the service's answer confirms it or rolls it back.
    const sent = await press(this, {
      kind: action,
      tasks: [task.id],
      send: () =>
        this.client.action(actionBody(act ?? { action }, task)),
    });
    if (sent.ignored) return;
    if (!sent.ok) this.actionError = sent.error;
    else await this.refresh();
    this.cx.notify();
  }

  /**
   * Start run: proposes a run id and, on the person's confirm, asks the service
   * to cut `integration/<run>` from the release target, push it and start the
   * run (`run.start`, sent with the user key: the click is the person's).
   */
  async startRun() {
    if (this.startBusy || this.startProposal === null) return;
    if (!(this.client || (await ensureClient(this)))) {
      this.actionError = downNotice();
      this.cx.notify();
      return;
    }
    const runId = this.startProposal;
    const key = this.shownKey;
    this.startBusy = true;
    this.actionError = null;
    this.cx.notify();
    try {
      await this.client.action({ kind: "run.start", run_id: runId });
      this.setSpace(key, { startProposal: null });
      await this.refresh();
    } catch (error) {
      if (key === this.shownKey) this.actionError = `Start run: ${reason(error)}`;
    } finally {
      this.setSpace(key, { startBusy: false });
      this.cx.notify();
    }
  }

  /** The confirm that starts a run: the branch it cuts, Start run and Cancel. */
  startConfirm(t) {
    const id = this.startProposal;
    return v_flex()
      .px(12)
      .py(10)
      .gap(6)
      .child(div().text_size(TEXT.body).text_color(t.foreground).child(RUN_WORDS.startLead))
      .child(div().text_size(TEXT.label).text_color(t.muted).child(RUN_WORDS.start(id)))
      .child(
        h_flex()
          .gap(8)
          .child(this.button(t, "start-run-go", this.startBusy ? "Starting…" : "Start run", true, () => this.startRun()))
          .child(
            this.button(t, "start-run-cancel", "Cancel", false, () => {
              if (this.startBusy) return;
              this.startProposal = null;
              this.cx.notify();
            }),
          ),
      );
  }

  /**
   * The no-run words: a fresh space has no bar and no run yet. There is no Start
   * run here: the first message to the coordinator, or the first task, opens one.
   */
  startBlock(t) {
    return [note(t, RUN_WORDS.noTasks)];
  }

  /**
   * The run status bar, pinned to the bottom of the pane: a 2 px progress line
   * (tasks landed of total, in the state's colour), then a 40 px row with the
   * state dot, one plain sentence and one button, and a small ⋯ menu for End run
   * and Close run. The confirms (Close run, End run, Start fresh) sit inline
   * above it. Nothing with no run: a fresh space has no bar.
   */
  runStrip(t, colors) {
    const strip = runStrip(this.state);
    if (strip === null) return [];
    const tone = { sky: colors.sky, amber: colors.amber, green: colors.green, dim: t.dim }[strip.tone];
    const glyph = (mark) => `${mark}  `;
    const button =
      strip.action === "pause"
        ? this.button(t, "pause", this.pausing ? "Pausing…" : `${glyph("❚❚")}Pause`, false, () => void this.togglePause())
        : strip.action === "resume"
          ? this.button(t, "pause", this.pausing ? "Resuming…" : `${glyph("▶")}Resume`, true, () => void this.togglePause())
          : strip.action === "review"
            ? this.button(t, "review-pr", "Review PR", true, () => strip.url !== null && this.cx.open_url(strip.url))
            : strip.action === "close"
              ? this.button(t, "close-run", "Close run", true, () => this.beginEndRun("close"))
              : strip.action === "start"
                ? this.button(t, "start-new-run", "Start fresh", false, () => {
                    this.startProposal = `r${Math.floor(Date.now() / 1000)}`;
                    this.cx.notify();
                  })
                : null;
    const more = strip.canEnd || strip.canClose;
    // The progress line is `total` equal segments, `landed` of them coloured: the
    // pane has no fractional width, and this is exact.
    const cells = Math.min(strip.total, 200);
    const done = Math.round(strip.fill * cells);
    const line = h_flex().h(2).flex_none().w_full().bg(t.border).children(
      cells === 0
        ? []
        : Array.from({ length: cells }, (_unused, i) => div().flex_1().h(2).bg(i < done ? tone : t.border)),
    );
    const row = h_flex()
      .id("tasks-run-strip")
      .h(40)
      .flex_none()
      .pl(14)
      .pr(10)
      .gap(8)
      .items_center()
      .child(div().w(8).h(8).flex_none().rounded(4).bg(tone))
      .child(div().text_size(TEXT.label).font_medium().text_color(t.foreground).child(strip.word))
      .child(div().flex_1())
      .when(button !== null, (el) => el.child(button))
      .when(more, (el) => el.child(this.icon("run-more", "⋯", t, () => ((this.barMenu = !this.barMenu), this.cx.notify()))));
    const closing = this.endingRun === "close" && (strip.action === "close" || strip.canClose);
    const ending = this.endingRun === "end" && strip.canEnd;
    const menu =
      this.barMenu === true && more
        ? [
            v_flex()
              .id("tasks-run-menu")
              .flex_none()
              .self_end()
              .mr(10)
              .mb(6)
              .p(4)
              .rounded(RADIUS.control)
              .border_1()
              .border_color(t.border)
              .bg(t.background)
              .children([
                ...(strip.canClose ? [this.menuRow(t, "run-menu-close", "Close run…", () => this.beginEndRun("close"))] : []),
                ...(strip.canEnd ? [this.menuRow(t, "run-menu-end", "End run…", () => this.beginEndRun("end"))] : []),
              ]),
          ]
        : [];
    return [
      ...(closing || ending ? [this.endRunForm(t, colors, strip)] : []),
      ...(strip.action === "start" && this.startProposal !== null ? [this.startConfirm(t)] : []),
      ...menu,
      v_flex().id("tasks-run-bar").flex_none().bg(t.background).border_t(1).border_color(t.border).child(line).child(row),
    ];
  }

  /** One row of the bar's ⋯ menu. */
  menuRow(t, id, label, onClick) {
    return h_flex()
      .id(`tasks-${id}`)
      .h(28)
      .px(10)
      .items_center()
      .rounded(RADIUS.control)
      .cursor_pointer()
      .text_size(TEXT.label)
      .text_color(t.foreground)
      .hover((style) => style.bg(t.hover))
      .child(label)
      .on_click(onClick);
  }

  /**
   * Pauses the run, or resumes a paused one: the engine starts no new task and
   * lands nothing while paused; running workers carry on. The service records it
   * as the person's, and the pane draws the answer it reads back.
   */
  async togglePause() {
    if (this.pausing) return;
    const resuming = this.state?.paused === true;
    if (!(this.client || (await ensureClient(this)))) {
      this.actionError = downNotice();
      this.cx.notify();
      return;
    }
    this.actionError = null;
    const key = this.shownKey;
    this.pausing = true;
    try {
      await this.client.action({ kind: resuming ? "run.resume" : "run.pause" });
      await this.refresh();
    } catch (error) {
      if (key === this.shownKey) this.actionError = `${resuming ? "Resume" : "Pause"}: ${reason(error)}`;
    } finally {
      this.setSpace(key, { pausing: false });
      this.cx.notify();
    }
  }

  /**
   * Approve & merge on the integration pull request's row (`run.approve_pr`, sent
   * with the user key: the press is the person's). It names the head the row was
   * checked at, so the service refuses a pull request that moved since.
   */
  async approvePr(task) {
    const head = task?.approve_head ?? "";
    if (this.approveBusy || head === "") return;
    if (!(this.client || (await ensureClient(this)))) {
      this.actionError = downNotice();
      this.cx.notify();
      return;
    }
    const key = this.shownKey;
    this.approveBusy = true;
    this.actionError = null;
    this.cx.notify();
    try {
      await this.client.action({ kind: "run.approve_pr", head });
      await this.refresh();
    } catch (error) {
      if (key === this.shownKey) this.actionError = `Approve & merge: ${reason(error)}`;
    } finally {
      this.setSpace(key, { approveBusy: false });
      this.cx.notify();
    }
  }

  /** The pull request row's pills: Approve & merge (once checked) and Open on GitHub. */
  prActs(t, task) {
    const pill = (id, label, enabled, go) =>
      h_flex()
        .id(`task-${task.id}-${id}`)
        .h(H.xs)
        .flex_none()
        .px(8)
        .items_center()
        .rounded(RADIUS.control)
        .border_1()
        .border_color(t.input)
        .text_size(TEXT.label)
        .text_color(t.foreground)
        .when(enabled, (e) => e.cursor_pointer().hover((style) => style.bg(t.hover)))
        .when(!enabled, (e) => e.opacity(0.4))
        .child(label)
        .on_click((_event, cx) => {
          cx?.stop_propagation?.();
          if (enabled) go();
        });
    const url = integrationUrl(task);
    return [
      ...((task.approve_head ?? "") !== ""
        ? [pill("approve", this.approveBusy ? "Merging…" : "Approve & merge", !this.approveBusy, () => this.approvePr(task))]
        : []),
      ...(url !== null ? [pill("github", "Open on GitHub", true, () => this.cx.open_url(url))] : []),
    ];
  }

  /**
   * The person's confirm to end the run: Close run (`run.close`, its work is
   * done) or End run keeping branches (`run.end`, naming the tasks it leaves, so
   * the service refuses if they changed since). The press is the confirm a
   * terminal would have asked.
   */
  async submitEndRun() {
    const mode = this.endingRun;
    if (this.endBusy || mode === null) return;
    if (!(this.client || (await ensureClient(this)))) {
      this.actionError = downNotice();
      this.cx.notify();
      return;
    }
    const leaves = (this.state?.run_end?.leaves ?? []).map((left) => left.task);
    // The space this confirm belongs to: the answer settles it there, not in whichever space is shown by then.
    const key = this.shownKey;
    this.endBusy = true;
    this.actionError = null;
    this.cx.notify();
    try {
      await this.client.action(
        mode === "close" ? { kind: "run.close" } : { kind: "run.end", tasks: leaves },
      );
      this.setSpace(key, { endingRun: null });
      await this.refresh();
    } catch (error) {
      if (key === this.shownKey) this.actionError = `${mode === "close" ? "Close run" : "End run"}: ${reason(error)}`;
    } finally {
      this.setSpace(key, { endBusy: false });
      this.cx.notify();
    }
  }

  /** The confirm for Close run / End run, inline under the strip: what it does, what it leaves, the verb and Cancel. */
  endRunForm(t, colors, strip) {
    const end = this.state?.run_end;
    const closing = this.endingRun === "close";
    const leaves = end?.leaves ?? [];
    const lines = closing
      ? [RUN_WORDS.close(strip.id, end?.close_note)]
      : [RUN_WORDS.endLead(strip.id, leaves.length), ...leaves.map(RUN_WORDS.endLine), RUN_WORDS.endTail];
    return v_flex()
      .px(12)
      .py(10)
      .gap(6)
      .children(lines.map((line) => div().text_size(TEXT.label).text_color(t.muted).child(line)))
      .child(
        h_flex()
          .gap(8)
          .child(
            closing
              ? this.button(t, "end-go", this.endBusy ? "Closing…" : "Close run", false, () => void this.submitEndRun())
              : this.button(t, "end-go", this.endBusy ? "Ending…" : "End run", false, () => void this.submitEndRun(), colors.red),
          )
          .child(this.button(t, "end-cancel", "Cancel", false, () => !this.endBusy && this.cancelEndRun())),
      );
  }

  /** Opens the confirm to close the run (`close`) or end it keeping branches (`end`). */
  beginEndRun(mode) {
    this.barMenu = false;
    this.endingRun = mode;
    this.cx.notify();
  }

  /** Closes the end-of-run confirm without ending anything. */
  cancelEndRun() {
    this.endingRun = null;
    this.cx.notify();
  }

  /** Opens the "Clear old tasks" confirm for these ids: one reason, one press. */
  beginClear(ids) {
    this.clearing = [...ids];
    this.clearError = null;
    this.clearBusy = false;
    this.clearReason = InputState.new({ placeholder: CLEAR_REASON });
    this.clearReason.on("change", (_e, cx) => cx.notify());
    this.cx.notify();
  }

  /** Closes the confirm without dropping anything. */
  endClear() {
    this.clearing = null;
    this.clearError = null;
    this.clearBusy = false;
    this.cx.notify();
  }

  /**
   * Drops the old tasks together (`task.drop_many`): the typed reason, or the
   * default one when the box is empty, so the confirm is a single press.
   */
  async submitClear() {
    if (this.clearBusy || this.clearing === null) return;
    if (!(this.client || (await ensureClient(this)))) {
      this.actionError = downNotice();
      this.cx.notify();
      return;
    }
    const text = String(this.clearReason?.value() ?? "").trim();
    const ids = this.clearing;
    // The confirm closes and the rows go at once; a refusal puts them back and says why.
    this.endClear();
    this.actionError = null;
    const sent = await press(this, {
      kind: "task.drop_many",
      tasks: ids,
      send: () => this.client.action({ kind: "task.drop_many", tasks: ids, reason: text || CLEAR_REASON }),
    });
    if (sent.ignored) return;
    if (!sent.ok) this.actionError = sent.error;
    else await this.refresh();
    this.cx.notify();
  }

  /** The confirm: what is about to be dropped, the reason box, Cancel and Drop N. */
  clearForm(t, colors) {
    const count = this.clearing.length;
    return v_flex()
      .mx(12)
      .my(4)
      .p(10)
      .gap(6)
      .rounded(RADIUS.card)
      .border_1()
      .border_color(t.border)
      .bg(t.raised)
      .child(
        div()
          .text_size(TEXT.label)
          .font_medium()
          .text_color(t.foreground)
          .child(`Clear ${count} old task${count === 1 ? "" : "s"}?`),
      )
      .child(
        div()
          .text_size(TEXT.id)
          .text_color(t.dim)
          .child("They are dropped together; branches stay. Say why, or leave it blank."),
      )
      .child(
        Input.new(this.clearReason)
          .h(28)
          .px(8)
          .rounded(RADIUS.control)
          .border_1()
          .border_color(t.accent)
          .bg(t.background)
          .text_size(TEXT.label)
          .text_color(t.foreground),
      )
      .child(
        h_flex()
          .h(H.xs)
          .items_center()
          .gap(8)
          .child(
            div()
              .flex_1()
              .min_w(0)
              .text_size(TEXT.id)
              .text_color(this.clearError !== null ? colors.red : t.dim)
              .child(this.clearError ?? ""),
          )
          .child(this.button(t, "clear-cancel", "Cancel", false, () => this.endClear()))
          .child(
            this.button(
              t,
              "clear-go",
              this.clearBusy ? "Dropping…" : `Drop ${count}`,
              true,
              () => this.submitClear(),
            ),
          ),
      );
  }

  /**
   * A fresh `tasks.focus` request (the Needs you badge or pill, `openNeeds` in
   * `lib/panel.js`): shows the list with every status, unfolds the groups and
   * outlines the task's entry for a few seconds.
   */
  takeFocus(cx = this.cx) {
    const req = shared("tasks.focus");
    if (!req || req.at === this.lastFocus) return;
    this.lastFocus = req.at;
    if (Date.now() - req.at >= 10_000) return;
    this.show("tasks");
    this.focusId = req.task;
    this.focusUntil = Date.now() + 2500;
    this.filter = "all";
    this.shut.clear();
    cx?.notify?.();
  }

  /** Opens the add-task form for a fresh `tasks.add` request, once. */
  takeAdd(cx = this.cx) {
    const req = shared("tasks.add");
    if (!req || req.at === this.lastAdd) return;
    this.lastAdd = req.at;
    if (Date.now() - req.at < 10_000 && !this.adding) {
      this.show("tasks");
      this.beginAdd(cx);
    }
  }

  /** Opens the add-task form with three empty fields. */
  beginAdd(cx = this.cx) {
    this.adding = true;
    this.addError = null;
    this.sending = false;
    this.titleField = InputState.new({ placeholder: "What needs doing" });
    this.scopeField = InputState.new({ placeholder: "Where to start (optional): src/parser, docs/usage.md" });
    this.acceptanceField = InputState.new({ placeholder: "The board adds a task; a test says so" });
    this.depsField = InputState.new({ placeholder: "After (optional): task ids it waits for, e.g. T1, T2" });
    for (const field of [this.titleField, this.scopeField, this.acceptanceField, this.depsField]) {
      field.on("change", (_e, cx) => cx.notify());
      // Enter in a field adds the task and leaves it queued; Ctrl+S adds and starts it.
      field.on("submit", () => this.submitAdd(false));
    }
    // A mod has no `setTimeout`: the form's first field takes the keyboard on the
    // app's own timer, exactly as the app's own prompt mod does it.
    cx.timer.after(50, () => this.titleField.focus());
    cx.notify();
  }

  /** Closes the form and forgets its fields. */
  endAdd() {
    this.adding = false;
    this.addError = null;
    this.sending = false;
    this.titleField = null;
    this.scopeField = null;
    this.acceptanceField = null;
    this.depsField = null;
    this.cx.notify();
  }

  /** Sends the form to `POST /api/tasks`; `start` also starts the task, otherwise it is only queued. */
  async submitAdd(start = false) {
    if (this.sending) return;
    if (!(this.client || (await ensureClient(this)))) {
      this.addError = downNotice();
      this.cx.notify();
      return;
    }
    const body = newTask(
      {
        title: this.titleField?.value(),
        scope: this.scopeField?.value(),
        acceptance: this.acceptanceField?.value(),
        deps: this.depsField?.value(),
      },
      taskIds(this.state),
    );
    if (!body.ready) {
      this.addError = body.why;
      this.cx.notify();
      return;
    }
    this.sending = true;
    this.addError = null;
    try {
      await this.client.addTask({
        title: body.title,
        scope: body.scope,
        acceptance: body.acceptance,
        ...(body.deps.length > 0 ? { deps: body.deps } : {}),
        start,
      });
      await this.refresh();
      this.endAdd();
      return;
    } catch (err) {
      this.addError = reason(err);
    }
    this.sending = false;
    this.cx.notify();
  }

  render() {
    this.sync();
    // Worked out once per paint, not once per row (D19): the active tab's task and the
    // tasks by id, for the list's and the Graph's rows.
    this.activeId = activeTaskId(this.state?.tasks);
    this.byId = new Map((this.state?.tasks ?? []).map((task) => [task.id, task]));
    const t = theme();
    const colors = tone(t);
    // The picked space (`spaces.picked`) narrows the list and the Graph; the
    // "All spaces" chip puts every space back.
    const list = spaces() ?? [];
    const own = list.find((space) => space?.active);
    const board = scopeToSpace(this.state, this.picked() ?? (own?.id ? `herdr:${own.id}` : null), list);
    const tally = counts(board);
    const query = this.query.value() ?? "";
    const chips = filterChips(board);
    this.chips = chips;
    // A chip kept for a word nobody is in any more would show an empty list: fall back.
    const known = chips.some((c) => c.key === this.filter);
    const filter = known ? this.filter : "all";
    const view = listView(board, {
      query,
      filter,
      shut: this.shut,
      doneOpen: this.doneOpen,
      olderOpen: this.olderOpen,
      allDone: this.allDone,
      groupBy: this.groupBy,
      spaces: spacesOf(this.state).map((space) => ({ id: space.id, name: space.name })),
      coordinatorQuestion: this.question ?? null,
    });
    const pane = this.pane();
    const empty = view.groups.length === 0 && view.doneLine === null;
    const head = h_flex()
      .gap(6)
      .items_center()
      .child(
        segmented(
          t,
          "tasks-view",
          [
            ["tasks", "Tasks"],
            ["graph", "Graph"],
          ],
          this.view,
          (choice) => this.show(choice),
        ),
      )
      .when(tally.needs > 0, (el) =>
        el.child(badge(t, countBadge(tally.needs), colors.amber, colors.on)),
      )
      .when(tally.ready > 0, (el) =>
        el.child(badge(t, countBadge(tally.ready), colors.green, colors.on)),
      )
      .child(div().flex_1())
      .child(this.icon("group", "⋯", t, () => this.popup("group")))
      .when(!this.adding, (el) => el.child(this.icon("add", "+", t, () => this.beginAdd())));

    const body = v_flex()
      .flex_1()
      .min_h(0)
      .py(6)
      .gap(2)
      .overflow_y_scrollbar()
      .mode("always")
      .children([
        ...this.firstRunBlock(t),
        ...(heldLine(this) ? [note(t, heldLine(this))] : []),
        ...(this.actionError ?? errorLine(this.state) ? [this.wrong(t, this.actionError ?? errorLine(this.state))] : []),
        ...(this.adding ? [this.form(t, colors)] : []),
        ...(this.clearing !== null ? [this.clearForm(t, colors)] : []),
        ...(this.failure !== null && !this.state
          ? [note(t, this.failure), note(t, "This fills in when the service answers.")]
          : this.state && this.state.run === null
            ? this.startBlock(t)
          : pane !== "list"
            ? pane === "loading"
              ? [note(t, "Loading tasks…")]
              : pane === "empty"
                ? [note(t, "No tasks yet."), note(t, "Add one with + above; the engine starts it when it may.")]
                : []
            : (this.state.tasks ?? []).length === 0 && !this.question
            ? [note(t, "No tasks yet."), note(t, "Add one with + above; the engine starts it when it may.")]
            : empty
              ? [note(t, query.trim() !== "" ? `No tasks match “${query.trim()}”.` : "Nothing here.")]
              : [
                  ...view.groups.map((group) => this.group(t, colors, group, query.trim() !== "")),
                  ...(view.doneLine !== null ? [this.doneLine(t, view.doneLine)] : []),
                ]),
      ]);

    const strip = this.runStrip(t, colors);
    if (this.view === "graph") return this.graph(t, colors, head, strip);
    // No run: no search box or chips, only the block that starts one.
    const noRun = this.state !== null && this.state !== undefined && this.state.run === null;
    return card(t, [
      cardHeader(t, head, null, { height: SPACE.paneHeader }),
      ...(noRun ? [] : [this.search(t, query), this.filterRow(t, chips, filter)]),
      body,
      ...strip,
    ])
      .id("tasks-card")
      .track_focus(this.handle)
      .on_key_down((e, cx) => {
        if (e.key === "escape" && (this.searching || query !== "")) this.clearSearch();
        else if ((e.key === "f" || e.key === "/") && !this.searching) this.query.focus();
        else if (e.key === "g" && !this.searching) this.show("graph");
        else return;
        cx.notify();
      });
  }

  /**
   * The Graph view: the same board as a layered tree, grouped by phase, each task
   * with a right-aligned word (`done`, `working`, `waits SHPR-23`). Drawn here from
   * `graphRows`; nothing is asked of a graph program.
   */
  graph(t, colors, head, strip = []) {
    const pane = this.pane();
    const rows = this.state ? graphRows(this.state, this.picked(), spaces()) : [];
    const body =
      this.failure !== null && !this.state
        ? [note(t, this.failure)]
        : pane === "loading"
          ? [note(t, "Loading tasks…")]
          : pane !== "list" && pane !== "empty"
            ? []
            : rows.length === 0
          ? [note(t, "No tasks yet.")]
          : rows.map((row) => (row.kind === "phase" ? this.phase(t, row) : this.node(t, colors, row)));
    return card(t, [
      cardHeader(t, head, null, { height: SPACE.paneHeader }),
      v_flex().flex_1().min_h(0).px(8).py(6).gap(1).overflow_y_scrollbar().mode("always").children(body),
      ...strip,
    ])
      .id("tasks-card")
      .track_focus(this.handle)
      .on_key_down((e, cx) => {
        // G toggles back to the list, as it toggles to the Graph from the list.
        if (e.key !== "g") return;
        this.show("tasks");
        cx.notify();
      });
  }

  /** A phase's heading: its name in capitals and how many of its tasks are done. */
  phase(t, row) {
    return h_flex()
      .h(30)
      .flex_none()
      .mt(6)
      .px(8)
      .gap(8)
      .items_center()
      .text_size(TEXT.label)
      .font_semibold()
      .text_color(t.foreground)
      .child(div().font_family(MONO).text_color(t.dim).child("▾"))
      .child(row.name)
      .child(div().flex_1())
      .child(div().text_size(TEXT.id).font_normal().text_color(t.dim).child(`${row.done}/${row.total} done`));
  }

  /** One task in the graph: guide lines, glyph, id, title, and its status word at the right. */
  node(t, colors, row) {
    // The state word takes the shared status colour; queued and waiting-on-a-dep stay grey.
    const word = colors[row.color] ?? (row.waits || row.status === "done" ? t.dim : t.muted);
    // The same act pill as the list's row.
    const task = this.byId?.get(row.id) ?? null;
    const acts = task ? rowActions(task, this.state) : [];
    return h_flex()
      .id(`graph-${row.id}`)
      .h(26)
      .flex_none()
      .px(8)
      .gap(6)
      .items_center()
      .rounded(RADIUS.control)
      .cursor_pointer()
      .hover((style) => style.bg(t.hover))
      .when(this.activeId === row.id, (el) => el.bg(t.selected ?? t.raised))
      .on_click(() => this.openChat(task ?? { id: row.id, title: row.title }))
      .text_size(TEXT.label)
      .child(div().flex_none().font_family(MONO).text_color(t.border).whitespace_nowrap().child(`  ${row.guide}`))
      .child(statusGlyph(t, row, colors, 12))
      .child(div().flex_none().font_family(MONO).text_color(t.foreground).child(ref(row.id)))
      .child(div().flex_1().min_w(0).truncate().text_color(row.waits ? t.dim : t.muted).child(row.title))
      // The act's pill sits before the state word, so every row's word ends at the
      // pane's right edge, the same edge as the header's "4/4 done".
      .when(acts.length > 0, (el) => el.child(this.act(t, task, acts[0])))
      .child(div().flex_none().max_w(150).truncate().text_color(word).font_medium().child(row.word));
  }

  /**
   * The search field: a magnifier, the input, an F key cap while it is empty and
   * unfocused, and × Clear once there is something to clear.
   */
  search(t, query) {
    const field = Input.new(this.query)
      .flex_1()
      .min_w(0)
      .h(H.sm)
      .text_size(TEXT.label)
      .text_color(t.foreground);
    return h_flex()
      .id("tasks-search")
      .h(32)
      .flex_none()
      .mx(12)
      .mt(8)
      .px(8)
      .gap(6)
      .items_center()
      .rounded(RADIUS.control)
      .border_1()
      .border_color(this.searching ? t.accent : t.input)
      .child(div().flex_none().text_size(TEXT.body).text_color(t.dim).child("⌕"))
      .child(field)
      .when(query === "" && !this.searching, (el) => el.child(keycap(t, "F")))
      .when(query !== "", (el) =>
        el.child(
          h_flex()
            .id("tasks-search-clear")
            .h(H.xs)
            .flex_none()
            .px(6)
            .items_center()
            .rounded(RADIUS.control)
            .text_size(TEXT.label)
            .text_color(t.muted)
            .cursor_pointer()
            .hover((s) => s.bg(t.hover).text_color(t.foreground))
            .on_click(() => this.clearSearch())
            .child("× Clear"),
        ),
      );
  }

  /**
   * The filter row: All, Needs decision, Working, Merging, Queued, Done, each
   * with its count. The Tasks pane shows only the space being viewed, so there
   * is no space chip. A chip stays while searching, so a search can be narrowed.
   */
  filterRow(t, chips, filter) {
    return v_flex()
      .flex_none()
      .child(
        h_flex()
          .id("tasks-filter")
          .flex_none()
          .px(6)
          .pt(6)
          .gap(2)
          .overflow_hidden()
          .children(
            chips.map((c) => this.chip(t, c.key, c.word, c.count, filter === c.key, () => this.pick(c.key))),
          ),
      );
  }

  /** One filter chip: its words and how many hold it; the chosen one sits on a soft background. */
  chip(t, key, label, n, on, onClick) {
    return h_flex()
      .id(`tasks-chip-${key}`)
      .h(H.sm)
      .px(8)
      .gap(5)
      .flex_none()
      .items_center()
      .rounded(RADIUS.control)
      .cursor_pointer()
      .text_size(TEXT.label)
      .bg(on ? (t.selected ?? t.raised) : t.background)
      .text_color(on ? t.foreground : t.muted)
      .hover((s) => s.bg(on ? (t.selected ?? t.raised) : t.hover).text_color(t.foreground))
      .on_click(onClick)
      .child(label)
      .when(n > 0, (el) => el.child(div().text_color(t.dim).child(String(n))));
  }

  /** A small square button in the header: the `+` that opens the form. */
  icon(id, glyph, t, onClick) {
    return h_flex()
      .id(`tasks-${id}`)
      .h(H.sm)
      .w(H.sm)
      .flex_none()
      .items_center()
      .justify_center()
      .rounded(RADIUS.control)
      .text_size(TEXT.body)
      .text_color(t.muted)
      .cursor_pointer()
      .hover((style) => style.bg(t.hover).text_color(t.foreground))
      .on_click(onClick)
      .child(glyph);
  }

  /** A refusal, in the service's words, where the person pressed. */
  wrong(t, text) {
    return h_flex()
      .mx(12)
      .my(4)
      .px(8)
      .py(6)
      .rounded(RADIUS.card)
      .border_1()
      .border_color(t.border)
      .text_size(TEXT.label)
      .text_color(tone(t).red)
      .child(div().min_w(0).child(text));
  }

  /**
   * The add-task form: a title, the paths it may change, and what must be true
   * when it is done.
   *
   * Three required fields (and an optional "After" with the ids the task waits
   * for) rather than Shepherdr's `herdr-task new` dialog, because three are what
   * the rules require and what the service can name a task from. The
   * form says why it cannot be sent yet instead of failing after the press.
   */
  form(t, colors) {
    const body = newTask(
      {
        title: this.titleField?.value(),
        scope: this.scopeField?.value(),
        acceptance: this.acceptanceField?.value(),
        deps: this.depsField?.value(),
      },
      taskIds(this.state),
    );
    const field = (state, first) => {
      const el = Input.new(state)
        .h(28)
        .px(8)
        .rounded(RADIUS.control)
        .border_1()
        .border_color(first ? t.accent : t.input)
        .bg(t.background)
        .text_size(TEXT.label)
        .text_color(t.foreground);
      return el;
    };
    return v_flex()
      .id("tasks-add-form")
      .on_key_down((e, cx) => {
        if (e.key === "s" && (e.modifiers?.control || e.modifiers?.platform)) {
          this.submitAdd(true);
          cx.notify();
        }
      })
      .mx(12)
      .my(4)
      .p(10)
      .gap(6)
      .rounded(RADIUS.card)
      .border_1()
      .border_color(t.border)
      .bg(t.raised)
      .child(div().text_size(TEXT.label).font_medium().text_color(t.foreground).child("New task"))
      .child(field(this.titleField, true))
      .child(field(this.scopeField, false))
      .child(field(this.acceptanceField, false))
      .child(field(this.depsField, false))
      .child(
        h_flex()
          .h(H.xs)
          .items_center()
          .gap(8)
          .child(
            div()
              .flex_1()
              .min_w(0)
              .text_size(TEXT.id)
              .text_color(this.addError !== null ? colors.red : t.dim)
              .child(this.addError ?? body.why ?? "A title, the paths, and what must be true"),
          )
          .child(this.button(t, "cancel", "Cancel", false, () => this.endAdd()))
          .child(
            this.button(t, this.sending ? "adding" : "add", this.sending ? "Adding…" : "Add task  Enter", false, () =>
              this.submitAdd(false),
            ),
          )
          .child(this.button(t, "add-start", "Add and start  Ctrl+S", true, () => this.submitAdd(true))),
      );
  }

  /** One button: the form's and the footer's, primary or plain (Shepherdr's three heights). */
  button(t, id, label, primary, onClick, color = null) {
    const el = h_flex()
      .id(`tasks-${id}`)
      .h(H.sm)
      .flex_none()
      .px(10)
      .items_center()
      .rounded(RADIUS.control)
      .cursor_pointer()
      .text_size(TEXT.label)
      .when(primary, (e) => e.bg(t.solid).text_color(t.solid_foreground).hover((s) => s.opacity(0.9)))
      .when(!primary, (e) =>
        e
          .border_1()
          .border_color(t.input)
          .bg(t.background)
          .text_color(color ?? t.foreground)
          .hover((s) => s.bg(t.hover)),
      )
      .child(label);
    return el.on_click(onClick);
  }

  /**
   * One group: a heading that folds it (a chevron, the label, the count), then its
   * rows. Done past the newest few waits behind "Show N more". `open` (searching)
   * shows every row and makes the heading a plain heading.
   */
  group(t, colors, group, open) {
    const rows = group.tasks.map((task) => this.taskRow(t, colors, task));
    const isDone = group.key === "done";
    const isOlder = group.key === "older";
    const onClick = () => {
      if (isOlder) {
        this.olderOpen = !this.olderOpen;
        this.save("olderopen", this.olderOpen);
        this.cx.notify();
        return;
      }
      // An opened Done goes back to its count line; every other heading folds.
      if (isDone) {
        this.doneOpen = false;
        this.save("doneopen", false);
        this.cx.notify();
      } else this.fold(group.key);
    };
    const folded = group.shut;
    return v_flex()
      .flex_none()
      .gap(1)
      .pt(6)
      .child(
        h_flex()
          .id(`tasks-head-${group.key}`)
          .h(28)
          .flex_none()
          .px(8)
          .gap(8)
          .items_center()
          .rounded(RADIUS.card)
          .text_size(TEXT.label)
          .when(!group.flat && !open, (el) =>
            el.cursor_pointer().hover((s) => s.bg(t.hover)).on_click(onClick),
          )
          .child(
            div()
              .w(14)
              .flex_none()
              .text_color(t.dim)
              .child(group.flat || open ? "" : folded ? "›" : "⌄"),
          )
          .child(
            div()
              .min_w(0)
              .truncate()
              .when(group.top, (el) =>
                el.text_size(TEXT.body).font_semibold().text_color(t.foreground),
              )
              .when(!group.top, (el) => el.font_medium().text_color(t.muted))
              .child(group.label),
          )
          .child(div().flex_none().text_color(t.dim).child(String(group.count)))
          .when(isOlder && !open, (el) =>
            el.child(div().flex_1()).child(
              h_flex()
                .id("tasks-clear-old")
                .h(H.xs)
                .flex_none()
                .px(8)
                .items_center()
                .rounded(RADIUS.control)
                .border_1()
                .border_color(t.input)
                .text_size(TEXT.label)
                .text_color(t.foreground)
                .cursor_pointer()
                .hover((s) => s.bg(t.hover))
                .on_click((_event, cx) => {
                  cx.stop_propagation();
                  this.beginClear(group.ids ?? group.tasks.map((task) => task.id));
                })
                .child("Clear old tasks"),
            ),
          ),
      )
      .when(!folded, (el) => el.children(rows))
      .when(!folded && isDone && group.more && !open, (el) =>
        el.child(
          h_flex()
            .id("tasks-done-more")
            .h(28)
            .pl(30)
            .pr(8)
            .items_center()
            .rounded(RADIUS.card)
            .cursor_pointer()
            .text_size(TEXT.label)
            .text_color(t.muted)
            .hover((s) => s.bg(t.hover).text_color(t.foreground))
            .on_click(() => {
              this.allDone = !this.allDone;
              this.save("alldone", this.allDone);
              this.cx.notify();
            })
            .child(this.allDone ? "Show less" : `Show ${group.cut} more`),
        ),
      );
  }

  /** Done, folded: one quiet line, "N done"; a click shows them. */
  doneLine(t, line) {
    return h_flex()
      .id("tasks-done-line")
      .flex_none()
      .mt(6)
      .h(28)
      .px(8)
      .gap(8)
      .items_center()
      .rounded(RADIUS.card)
      .cursor_pointer()
      .text_size(TEXT.label)
      .text_color(t.dim)
      .hover((s) => s.bg(t.hover).text_color(t.muted))
      .on_click(() => {
        this.doneOpen = true;
        this.save("doneopen", true);
        this.cx.notify();
      })
      .child(div().w(14).flex_none().child("›"))
      .child(line.label);
  }

  /** One task: a two-line row, its glyph at the left, the act at the end. */
  taskRow(t, colors, task) {
    const shape = look(task);
    const acts = rowActions(task, this.state);
    const left = v_flex()
      .gap(2)
      .child(
        div()
          .text_size(TEXT.body)
          .text_color(t.foreground)
          .truncate()
          .child(task.title ?? task.id),
      )
      .child(
        h_flex()
          .h(16)
          .gap(6)
          .items_center()
          .text_size(TEXT.label)
          .text_color(t.muted)
          .child(div().font_family("JetBrains Mono").text_color(t.dim).child(ref(task.id)))
          .child(div().min_w(0).truncate().child(secondLine(task))),
      )
      .children(
        task.synthetic === "integration_pr" && (task.approve_head ?? "") !== ""
          ? [div().text_size(TEXT.label).text_color(t.dim).truncate().child(APPROVE_NOTE)]
          : [],
      )
      // A review that spent its rounds lists the findings still standing (SHP-50).
      .children(
        task.accept_anyway === true
          ? (task.spent_findings ?? []).map((line) =>
              div().text_size(TEXT.label).text_color(t.muted).truncate().child(line),
            )
          : [],
      );
    // Shepherdr's row: the glyph at the left in a fixed box, then the two lines,
    // then the one act at the end (M7b §2.3).
    return h_flex()
      .min_h(SPACE.rowTwo)
      .py(task.accept_anyway === true ? 6 : 0)
      .flex_none()
      .px(12)
      .gap(8)
      .items_center()
      .rounded(8)
      .cursor_pointer()
      .when(this.focusId === task.id && Date.now() < this.focusUntil, (el) =>
        el.id(`tasks-row-${task.id}-lit`).border_1().border_color(t.selected ?? t.ring ?? t.foreground),
      )
      .hover((style) => style.bg(t.hover))
      .when(this.activeId === task.id, (el) => el.bg(t.selected ?? t.raised))
      .on_click(() => this.openChat(task))
      .child(
        v_flex()
          .w(28)
          .flex_none()
          .items_center()
          .gap(1)
          .child(statusGlyph(t, shape, colors))
          .when(etaMinutes(task) !== null, (el) =>
            el.child(
              div()
                .text_size(TEXT.id)
                .text_color(colors.working)
                .child(`${etaMinutes(task)}m`),
            ),
          ),
      )
      .child(v_flex().flex_1().min_w(0).child(left))
      .when(acts.length > 0, (el) =>
        el.child(this.act(t, task, acts[0])),
      )
      // The integration pull request: Approve & merge, and Open on GitHub as the other way.
      .children(task.synthetic === "integration_pr" ? this.prActs(t, task) : [])
      // The coordinator's question: one pill per choice, answered where it is read.
      .children(
        task.synthetic === "coordinator_question" && task.question.answerable
          ? task.question.options.slice(0, 3).map((option) => this.choice(t, task, option))
          : [],
      )
      // The other acts (Drop beside Retry; Reopen and Drop beside Accept anyway) are pills of their own.
      .children(acts.slice(1).map((act) => this.act(t, task, act)))
      // Reopen, Override and Sync ride in the free slot where they apply.
      .children(more(task, this.state).filter((extra) => !acts.some((a) => a.id === extra.id)).map((extra) => this.act(t, task, extra)))
      // The full thread (Review head, Terminal, PR, Artifacts) stays one click away.
      .child(
        div()
          .id(`task-${task.id}-thread`)
          .flex_none()
          .px(4)
          .text_size(TEXT.body)
          .text_color(t.muted)
          .cursor_pointer()
          .hover((style) => style.text_color(t.foreground))
          .on_click((_event, cx) => {
            cx?.stop_propagation?.();
            this.open(task);
          })
          .child("›"),
      );
  }

  /** One choice of the coordinator's question, a 24 px pill that answers it. */
  choice(t, task, option) {
    const busy = this.busy.get(task.id) ?? null;
    return h_flex()
      .id(`question-${task.question.id}-${option.answer}`)
      .h(H.xs)
      .flex_none()
      .px(8)
      .items_center()
      .rounded(RADIUS.control)
      .border_1()
      .border_color(t.input)
      .text_size(TEXT.label)
      .text_color(t.foreground)
      .when(busy === null, (e) => e.cursor_pointer().hover((style) => style.bg(t.hover)))
      .when(busy !== null, (e) => e.opacity(0.4))
      .child(option.label)
      .on_click((_event, cx) => {
        cx.stop_propagation();
        this.answerQuestion(task.question, option.answer);
      });
  }

  /**
   * The one act a row ends with: a 24 px pill.
   *
   * A press stops at the pill — the row's own click opens the card — and posts
   * the engine's verb. `Review` is not a verb: it opens the Accept dialog, which is
   * where the decision is made.
   */
  act(t, task, act) {
    // A row whose action the service has not answered yet is busy too, whichever pane pressed it.
    const busy = this.busy.get(task.id) ?? (task.pending && task.pending.kind !== "review" ? { id: "", label: "" } : null);
    // The pressed pill says what it is doing; the row's other pill is dimmed. A press
    // on a busy row is ignored, so a double press cannot send a verb twice.
    const mine = busy !== null && busy.id === act.id;
    const el = h_flex()
      .id(`task-${task.id}-${act.id}`)
      .h(H.xs)
      .flex_none()
      .px(8)
      .items_center()
      .rounded(RADIUS.control)
      .border_1()
      .border_color(t.input)
      .text_size(TEXT.label)
      .text_color(t.foreground)
      .when(busy === null, (e) => e.cursor_pointer().hover((style) => style.bg(t.hover)))
      .when(busy !== null, (e) => e.opacity(mine ? 0.7 : 0.4))
      .child(mine ? busy.label : act.label);
    return el.on_click((_event, cx) => {
      cx.stop_propagation();
      if (this.busy.has(task.id) || (task.pending && task.pending.kind !== "review")) return;
      // Review is the card, as a dialog: the panel underneath stays as it was.
      if (act.kind === "answer") this.answerProposal(task, act);
      else if (act.id === "answer") this.openChat(task);
      else if (act.action === null) {
        // This space's own map: a switch inside the release window must not leave the pill stuck.
        const busy = this.busy;
        busy.set(task.id, { id: act.id, label: "Opening…" });
        // The row says "Reviewing…" in every pane until the card is closed.
        if (act.id === "review") startReview(task, this.client?.folder ?? activeFolder() ?? null);
        cx.notify();
        openAccept({ task: task.id, title: task.title, drop: act.id === "drop", snapshot: task });
        // The dialog is its own window; the pill is released once it has had time to appear.
        cx.timer.after(900, (cx) => {
          busy.delete(task.id);
          cx.notify();
        });
      } else this.verb(task, act.action, act);
    });
  }
}
