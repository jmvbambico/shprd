// Settings: shprd's settings window — roles and the programs they run, the
// workflow a run follows, and the prompts each role starts with.
//
// It is a dialog over the window and not a tab of the side panel, because that is
// what Shepherdr's own settings are: a list of pages on the left, the page on the
// right, and over each page a repository can own, the level its writes go to. A
// write happens where it is made — a pick, a switch, a step, leaving a box — and
// there is no Save button anywhere, which is Shepherdr's rule for every page of
// its settings.
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `mods/shepherdr-settings/main.js` (the self-drawn `frame:"none"`
//   panel, the page list, `levelBar()`, `row()`/`scopeLine()`, the model button,
//   the write-with-no-Save-step rule and the checked-before-closing notes),
//   `mods/shepherdr-settings/core/settings.js` (`SECTIONS`, `LEVEL`, the row
//   words), `mods/shepherdr-settings/settings.js` (the model menu),
//   `lib/ui.js` (`link`, `segmented`, `toggleSwitch`, `openSettings`)
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik
//
// Where it differs from Shepherdr is only where the data does:
//
// - The pages are shprd's four (Agents, Tasks, Prompts, Remote). Remote is the web
//   app's Remote page: the tunnel, the devices signed in, and Log out.
// - The layers are shprd's (`You`, `This repo`), and every value says the layer
//   that answered it (`shprd_core::settings::Source`), because the service
//   resolves the layers and the page never guesses.
// - Nothing is written to a file here. `GET /api/settings` resolves, `PUT
//   /api/settings` writes one key, and the prompts are `GET|PUT|DELETE
//   /api/prompts` — the service is the one writer, so what the page shows is
//   always the service's answer.

import { View, div } from "gpui-kit";
import { Input, InputState, Textarea, TextareaState, h_flex, v_flex } from "gpui-base";
import {
  appHome,
  closeOverlay,
  exec,
  knownAgents,
  layout as layoutTree,
  layoutOptions,
  openOverlay,
  playSound,
  props,
  readTextFile,
  run,
  settings as herdrSettings,
  shared,
  setShared,
  theme,
  writeTextFile,
} from "herdr";

import { ServiceError, UNCHANGED, attach, downNotice, ensureClient, reason, singleFlight } from "./lib/client.js";
import {
  CHANGED_HERE,
  MENU_W,
  menuHeight,
  PICK_KEY,
    boxProblem,
  coordinatorRunning,
  menusOf,
  otherCli,
  priorInScope,
  repoKeysOf,
  restartNotice,
  roleSelection,
  selectionLabel,
  planRoleWrites,
  foldRepoSwitch,
  cleanTitle,
  needsCoordinatorRestart,
  sessionRows,
  CHAIN_NOTE,
  hasLines,
  lineLabel,
  plainRefusal,
  reviewBlocks,
  reviewModelBlocks,
  promptName,
  lineWrites,
  lineWritesIn,
  fitSelection,
  pickRefusal,
  everywhereView,
  repoNote,
  nextLineProgram,
  newLine,
  withLine,
  workerLines,
  tunnelView,
  qrBoxes,
  QR_MS,
  COPIED_MS,
  passwordRequest,
  passwordWord,
  maskLink,
  AUTO_UPDATE_ABOUT,
  updatesView,
  LEVEL,
  PAGES,
  RESET,
  SCOPES,
  TITLE,
  forRepo,
  health,
  levelNote,
  outcomeOf,
  pageOf,
  promptLine,
  promptRows,
  refused,
  roles,
  scopeOf,
  stepped,
  withRole,
  withoutRole,
  removeRoleWrites,
  workflowRows,
  LOOK_NOTE,
  SOUNDS_ABOUT,
  SOUNDS_HERDR_OFF,
  lookRows,
  soundsRow,
  setLayoutOption,
} from "./lib/settings.js";
import {
  badge,
  button,
  icon,
  iconButton,
  harnessIcons,
  iconFile,
  link,
  note,
  popupAt,
  press,
  segmented,
  selectButton,
  addNew,
  SETTINGS_ACK,
  SETTINGS_GOTO,
  SETTINGS_PING,
  settingsWindowClosed,
  settingsWindowOpened,
  toggleSwitch,
} from "./lib/panel.js";
import { H, RADIUS, SPACE, TEXT, tone } from "./lib/tokens.js";
import { FIRST_RUN_WORDS, ghSignedIn, openGhLogin, sameVendorLine } from "./lib/firstrun.js";

/**
 * One compact grid for every line of every role: a gutter, a button just wide enough
 * for "Select Harness ⌄" (a longer label is cut with an ellipsis), and the × slot (only
 * where a ×  shows; a lone line's ⌄ ends in the same column, so all roles share one right edge).
 * Every dropdown in the window is as wide as the button.
 */
const BTN_W = 124;
const GUTTER_W = 22;
const X_SLOT = 24;
/** Narrow-window layout: the page list's width and its floor, the page's floor, and the least a row's words get before the control wraps under them. */
const NAV_W = 190;
const NAV_MIN_W = 56;
const PAGE_MIN_W = 280;
const TEXT_MIN_W = 160;
const LINE_W = GUTTER_W + BTN_W + X_SLOT;

/** How often the window re-reads the service, so another window's write shows. */
const FLOOR_MS = 10_000;

/** How often an open window looks for an opener's ping, in ms. */
const PING_BEAT_MS = 200;
/** How long "Saved" stays beside a row that just wrote. */
const SAVED_MS = 2100;
/** How long a note waits after the last key before it saves itself. */
const NOTE_MS = 500;
/**
 * How long after a write a read that disagrees with it is treated as the older one.
 *
 * A `GET /api/settings` already in flight when the write landed carries the value
 * from before it. It is the person's own words coming back as if they had been
 * undone, so a box keeps what it wrote for this long, and takes the service's word
 * after — by then any read has seen the write.
 */
const WRITE_SETTLE_MS = 15_000;
/** How long an edited prompt waits before it saves itself. */
const PROMPT_MS = 700;
/**
 * How long closing waits for the last words to be stored, in ms.
 *
 * A write on loopback is milliseconds and a service that is not there refuses at
 * once, so this is only the bound that keeps `Esc` from hanging on a service that
 * stopped answering.
 */
const CLOSE_WAIT_MS = 1500;
/** The wait for a write the service has had to answer: one write's own deadline, plus the slack. */
const CLOSE_WRITE_WAIT_MS = 6500;

/** The words a box stores for a key: a role's name is written cleaned (trimmed, cut). */
function boxStored(key, typed) {
  return key.startsWith("roles.") && key.endsWith(".title") ? cleanTitle(typed) : typed;
}

export default class Settings extends View {
  init(_props, cx) {
    const p = props() ?? {};
    this.cx = cx;
    this.page = pageOf(p.page).id;
    this.scope = scopeOf(p.scope).id;
    this.settings = null;
    this.roster = null;
    // `gh` signed in: true, false, or null when not told (not installed, or not asked yet).
    this.ghIn = null;
    this.readGh();
    this.live = null;
    this.restarting = null;
    this.prompts = null;
    this.failure = null;
    this.client = null;
    /** The role whose name is being edited inline, or null. */
    this.renaming = null;
    /** Whether the coordinator's program, model, effort, speed or access changed here, and one is running. */
    this.coordChanged = false;
    this.coordRunning = false;
    /** The popup a dropdown opened (an overlay id), and the last answer it gave. */
    this.popup = null;
    this.lastReply = shared(PICK_KEY)?.at ?? null;
    /** Each dropdown button's bounds, by id, for placing its popup. */
    this.recs = new Map();
    /** Program icons by harness id: `{ icon, tint }`, from Herdr's known agents. */
    this.icons = {};
    /** Counts the batches of writes, so a refusal can drop the rest of its own. */
    this.batchId = 0;
    /** What each batch has written so far, by batch id: what an undo puts back. */
    this.batchDone = {};
    /** The key a write is in flight for. */
    this.writing = null;
    /** Why the last Look write failed, or null. */
    this.lookFailure = null;
    /**
     * Writes waiting their turn: `{ key, value, for_repo }`, oldest first.
     *
     * One write is in flight at a time — the service takes one key per call, and a
     * page that fired two at once would have the second answer overwrite the
     * first's settings — so a second change is queued rather than dropped. In the
     * order they were made: the last words typed for one key are what the queue
     * ends with, and nothing a person typed is ever thrown away on the way.
     */
    this.queue = [];
    this.lastStep = null;
    /** The one write in flight, so a flush can wait for it. */
    this.inFlight = null;
    /** The service's refusal, verbatim, and the key it was about. */
    this.refusal = null;
    /** What the last write or reset did, in words. */
    this.saved = null;
    this.writes = 0;
    this.savedAt = 0;
    /** The prompt the editor is showing, and its retained text. */
    this.prompt = null;
    this.editor = null;
    /** The words the editor last read from the service, so a save knows what moved. */
    this.editorSaved = "";
    this.editorGen = 0;
    this.promptWrite = null;
    this.promptReset = null;
    this.confirmClose = false;
    this.promptSavedAt = 0;
    /** Whether the last leave could not store the words, so `Esc` may close instead. */
    this.promptSaveFailed = false;
    /**
     * Whether the editor holds words that a *transport* failure kept from landing.
     *
     * A service that did not answer is the window's to retry: the next read that
     * answers writes them. A service that *refused* the words is the person's to act
     * on, so those are never retried behind their back.
     */
    this.promptRetry = false;
    /** The Remote page's reads: `{ data }`, `{ unavailable }` or `{ error }`, each. */
    this.tunnelRead = null;
    /** The Updates page's read (`{ data }`, `{ unavailable }` or `{ error }`) and whether Check now is out. */
    this.updatesRead = null;
    this.updatesBusy = false;
    this.passwordRead = null;
    this.passwordSaid = null;
    // The Login password row's masked boxes are made here: a state cannot be made while drawing.
    this.pwBoxes = new Map();
    // No placeholder: each box's label sits above it, so the words are not said twice.
    // A binding that cannot mask would show a typed password in clear, so the boxes
    // are not drawn at all then (ND16).
    this.canMask = true;
    for (const name of ["unlock", "current", "next", "again"]) {
      const state = InputState.new({ value: "", placeholder: "" });
      if (typeof state.set_masked === "function") state.set_masked(true);
      else this.canMask = false;
      this.pwBoxes.set(name, state);
    }
    this.sessionRead = null;
    /** The provider picked for a start, and whether the link is showing. */
    this.provider = null;
    this.revealed = false;
    /** The QR open in the link card, its 60 s timer, and the "Copied" word's. Never kept past the window. */
    this.qrOpen = false;
    this.qrTimer = null;
    this.copied = false;
    this.copiedTimer = null;
    /** Set when the link changed while it was showing: both are hidden and the card says so. */
    this.linkChanged = false;
    /** The last good tunnel read (`{ data, at }`) and whether the latest read failed after it. */
    this.tunnelGood = null;
    this.tunnelStale = null;
    this.tunnelLink = null;
    /** `start`, `stop`, `logout` or a session id while that call is out. */
    this.remoteBusy = null;
    /** The id a new role gets, typed into a box made on the first Add. */
    this.newRole = null;
    /** The boxes under rows: `key -> { state, saved, gen, savedAt, rows }`. */
    this.boxes = new Map();
    /** The row whose box has the keyboard, so a re-read never rewrites it. */
    this.focusKey = null;
    this.loading = false;
    this.loadedAt = 0;
    this.scheduled = false;
    this.armedAt = 0;
    this.handle = cx.focus_handle();
    this.handle.focus();
    // The window's own copy is the one the footer's row asks for: recording it
    // here is what keeps a second click from opening a second window. Every read
    // renews it, and `close()` (the app's, below) forgets it.
    this.window_ = props()?.overlay ?? null;
    settingsWindowOpened(this.window_, this.page);
    // Opened from a refused Accept: once the password's state is read, the cursor waits
    // in the Login password row's first box (`readRemote`).
    this.focusPassword = p.focus === "password";
    this.openedAt = Date.now();
    this.refresh();
    this.schedule();
    this.listen(cx);
    // No `nextCommand()` loop: a window has no key of its own. Shepherdr's settings
    // are opened from its sidebar's row and from nothing else — its `keys.json`
    // binds no key to them and its palette registers no entry — and this window is
    // the same, so there is no command for a script to send it. What the pages do
    // is driven by the pointer (`toggle`, `step`, `apply`, the boxes' own events),
    // which is what the tests drive them with too.
  }

  /**
   * Reads the settings, the roster and the template list.
   *
   * A service that restarted is a different run's settings: `attach` notices it
   * by the `id` in `service.json`, the window forgets what it read and reads it
   * all again, so a page never shows one service's roles over another run (M10
   * gate bug 5).
   */
  refresh(cx = this.cx) {
    // One read at a time: a refresh asked for while another runs is folded into
    // one more run after it, never started beside it.
    return singleFlight(this, () => this.readOnce(cx));
  }

  /**
   * Answers an opener's ping: `openSettings` found this window's record and asks
   * whether the window is really up. The ack names the ping's own stamp, and the
   * page asked for is taken as a goto would be (nothing asked keeps the page).
   */
  answerPing() {
    if (this.closed) return;
    let ping = null;
    try {
      ping = shared(SETTINGS_PING);
      if (typeof ping === "string") ping = JSON.parse(ping);
    } catch {
      return;
    }
    if (!ping || ping.id !== this.window_ || !Number.isFinite(ping.at) || ping.at === this.pingAt) return;
    this.pingAt = ping.at;
    setShared(SETTINGS_ACK, { id: ping.id, at: ping.at });
    this.takeGoto();
  }

  /** Listens for pings on a short beat, so an opener's wait is a few hundred ms at most. */
  listen(cx = this.cx) {
    if (this.closed || !cx?.timer?.after) return;
    cx.timer.after(PING_BEAT_MS, (next) => {
      if (this.closed) return;
      this.answerPing();
      this.listen(next);
    });
  }

  /** Moves to the page another caller asked this open window for (`openSettings` while it is up). */
  takeGoto() {
    let ask = null;
    try {
      ask = shared(SETTINGS_GOTO);
      if (typeof ask === "string") ask = JSON.parse(ask);
    } catch {
      return;
    }
    if (!ask || typeof ask.page !== "string" || !Number.isFinite(ask.at) || (this.gotoAt !== undefined ? ask.at <= this.gotoAt : ask.at < (this.openedAt ?? 0))) return;
    this.gotoAt = ask.at;
    this.page = pageOf(ask.page).id;
    if (this.page === "updates") this.readUpdates();
    if (ask.focus === "password") this.focusPassword = true;
    this.cx?.notify?.();
  }

  /**
   * The client a verb sends with: the window's own, or one found now. A press
   * with no service says so instead of returning without a word (ND15).
   */
  async needClient() {
    if (this.client || (await ensureClient(this))) return true;
    this.failure = downNotice();
    this.cx?.notify?.();
    return false;
  }

  /** Reads again when the write in flight (a setting's or a prompt's) has ended. */
  readAfterWrite(cx) {
    if (this.rereading) return;
    this.rereading = true;
    (async () => {
      try {
        for (let waited = 0; this.writing !== null && waited < 40; waited += 1) await cx.sleep(250);
      } finally {
        this.rereading = false;
      }
      this.refresh();
    })().catch(() => {});
  }

  /** One read of the service and one repaint; [`refresh`] is what callers use. */
  async readOnce(cx) {
    // The window says it is up before it asks anything: the copy's place is kept
    // by being renewed on every read, and a service that is down must not let the
    // record go stale — a window that says downNotice() is still a
    // window, and the footer's next click must keep it rather than stack another.
    settingsWindowOpened(this.window_, this.page);
    this.answerPing();
    this.takeGoto();
    try {
      const next = await attach(this.client, { wait: (ms) => cx.sleep(ms) });
      if (!next.client) {
        // The page already read stays under a Reconnecting line (ND15); only a window that
        // never read one has nothing to keep.
        this.client = null;
        this.failure = downNotice();
        cx.notify();
        return;
      }
      if (next.restarted) this.forget();
      this.client = next.client;
      const wrote = this.writes;
      const read = await this.client.call("GET", "/api/settings", { strict: true });
      // A read that was sent before a write and answered after it is older than
      // the document the write returned: it is dropped, and read again.
      if (this.settings !== null && (this.writes !== wrote || this.writing !== null)) {
        // Read again once the write is over, not at once: a write that lasts its
        // whole deadline would otherwise be answered by a tight loop of reads (ND14).
        this.readAfterWrite(cx);
        cx.notify();
        return;
      }
      this.settings = read;
      // The service answered, so the window is not down. The roles are drawn
      // before the roster is asked: its pickers fill in when the programs
      // answer, and a page that waited on four model listings to show a table it
      // already had would look stuck.
      this.failure = null;
      // A read that answers is the moment to write what the service did not answer
      // for: the notes queued while nothing did, and the prompt editor's words.
      await this.retryWrites(cx);
      this.resetBoxes();
      cx.notify();
      // The roster and the template list are each the window's to do without: a
      // listing that timed out leaves the pickers' menus empty and the page
      // drawn, never the whole window blank.
      //
      // The roster once per service (a restart forgets it) and again when a model menu
      // opens: each read may start every program's own model listing at the service,
      // and a window that asked on every beat started them every ten seconds (D45).
      if (this.roster === null || this.rosterDue) {
        this.rosterDue = false;
        const roster = await this.client.roster().catch(() => null);
        if (roster) this.roster = roster;
      }
      // One boolean from the board (is the coordinator running): a conditional read, so
      // a board that did not move costs a 304 and no body (D45, D17).
      const live = await this.client.state(this.live?.version ?? null).catch(() => null);
      if (live && live !== UNCHANGED) this.live = live;
      this.coordRunning = coordinatorRunning(this.live ?? null);
      await this.readIcons();
      const prompts = await this.client.prompts().catch(() => null);
      if (prompts) this.prompts = prompts;
      if (this.page === "remote") await this.readRemote();
      if (this.page === "updates") await this.readUpdates();
      if (this.page === "tasks" && this.ghIn !== true) await this.readGh();
      if (this.wantFirst) {
        this.wantFirst = false;
        const rows = promptRows(this.prompts);
        if (this.prompt === null && rows.length > 0) this.openPrompt(rows[0]);
      }
    } catch (err) {
      // A restarted service answers with another id: forget the client so the
      // next look finds the new port instead of dialling a dead one.
      this.client = null;
      this.failure = reason(err);
    }
    cx.notify();
  }

  /** The harnesses' icons, from Herdr's own list of agents (once; a failure leaves none). */
  async readIcons() {
    if (this.iconsRead) return;
    this.iconsRead = true;
    try {
      this.icons = harnessIcons(await knownAgents());
    } catch {
      // No icons: the tabs and rows are words only.
    }
  }

  /**
   * Drops what the window read from the service that went away: its settings, its
   * programs and its templates are that run's, and a new service has its own.
   */
  forget() {
    this.settings = null;
    this.roster = null;
    this.live = null;
    this.prompts = null;
    this.refusal = null;
    // A prompt's words are the person's until they are stored. A restarted service is
    // a new run's settings, but a prompt is a file in the config directory and the
    // words typed over it are not that run's to throw away: an editor with unsaved
    // words stays open, and the next read — from the service that is back — stores
    // them. An editor with nothing typed in it goes, as it always did.
    const typed = this.editor?.value?.() ?? this.editorSaved;
    if (this.prompt !== null && typed !== this.editorSaved) {
      this.promptRetry = true;
    } else {
      this.prompt = null;
    }
    // The boxes stay: a note typed while the service was down is the person's and
    // is not this window's to drop. Their saved values are refreshed by the next
    // read's `resetBoxes()`, which leaves a changed box alone.
    for (const box of this.boxes.values()) box.saved = null;
  }

  /**
   * Writes what a service that did not answer kept from being written.
   *
   * A read that answers is the moment for it: the notes queued while nothing did,
   * and the prompt editor's words when a transport failure (never a refusal) left
   * them in the box. The read awaits it, so the page is not redrawn before the
   * words it is showing have been stored.
   */
  async retryWrites(cx = this.cx) {
    if (this.queue.length > 0) await this.pump();
    const typed = this.editor?.value?.() ?? this.editorSaved;
    if (this.promptRetry && this.prompt !== null && typed !== this.editorSaved) {
      this.promptRetry = false;
      await this.savePrompt(cx);
    }
  }

  /** Puts the keyboard back on the panel, as Shepherdr's every page change does. */
  keepKeyboard() {
    this.handle?.focus?.();
    this.cx.notify();
  }

  // -- writing ---------------------------------------------------------------

  /**
   * Writes one settings key, and keeps whatever the service answered.
   *
   * `null` removes the key from the scope's layer, which is what Reset is: the
   * value the scope would inherit applies again (Shepherdr's own rule, and
   * `shprd_core::settings` stores nothing when a value equals the inherited one).
   */
  apply(key, value) {
    return this.applyBatch([{ key, value }]);
  }

  /**
   * Writes several keys as one choice (a program, then its model, then its level).
   *
   * No client is not the same as "nothing to write": the words are held in the
   * queue and written when a read finds the service again (see `pump()`), so a
   * transient timeout never costs a person a note. If the service refuses one
   * write of a batch the rest of that batch is dropped, so a role is never left
   * half switched and shown as saved.
   */
  applyBatch(writes, scope = this.scope) {
    // A new choice ends an "unsaved words" question: the next close asks again if need be.
    this.confirmClose = false;
    this.batchId += 1;
    const batch = this.batchId;
    for (const write of foldRepoSwitch(writes)) {
      // A write may name its own layer (removing a role clears both); the rest go
      // to the scope the person chose when they chose it, not when it is sent.
      const repo = write.for_repo ?? write.repo ?? forRepo(scope);
      // What this scope's layer held before, so a refused later write can undo the earlier ones.
      const prior = priorInScope(this.settings, write.key, repo);
      // The repository a repo-scope write was meant for: a switch of space must
      // not carry it to another.
      const dir = repo ? (this.client?.dir ?? null) : null;
      const also = (write.also ?? []).map((more) => ({ key: more.key, value: more.value, prior: priorInScope(this.settings, more.key, repo) }));
      this.queue.push({ key: write.key, value: write.value, for_repo: repo, batch, prior, dir, also, pick: this.pickNote ?? null });
    }
    this.pickNote = null;
    return this.pump();
  }

  /**
   * Writes what is queued, one key at a time, and answers when the queue is empty.
   *
   * Every write goes through here: a click, a step, a switch, a note closing, the
   * prompt editor saving. A direct write is queued like the rest, so two writes can
   * never race for the same page's settings, and a write that fails leaves its
   * words in the queue (a no-answer failure) or is reported (a refusal).
   */
  pump() {
    if (this.inFlight !== null) return this.inFlight;
    this.inFlight = this.drain().finally(() => {
      this.inFlight = null;
    });
    return this.inFlight;
  }

  /** The body of [`pump`]: one write after another until the queue is empty. */
  async drain() {
    while (this.queue.length > 0) {
      const next = this.queue.shift();
      this.writing = next.key;
      // An undo runs behind the refusal that caused it and must not wipe it.
      if (!next.undo) this.refusal = null;
      this.saved = null;
      this.cx.notify();
      if (!this.client) {
        // The service is not there to ask: the words go back to the front of the
        // queue, and the next read of the service writes them.
        this.queue.unshift(next);
        this.writing = null;
        this.cx.notify();
        return;
      }
      if (next.for_repo && next.dir && this.client.dir && next.dir !== this.client.dir) {
        // The window moved to another repository since this was typed: sending it
        // would change that one's settings.
        this.refusal = {
          key: next.key,
          text: "A change for another repository was not sent: the window moved to a different one.",
        };
        this.queue = this.queue.filter((write) => write.batch !== next.batch);
        continue;
      }
      try {
        this.writes += 1;
        const reply = await this.client.putSetting(next.key, next.value, next.for_repo, next.also ?? null);
        this.writes += 1;
        if (reply?.settings) this.settings = reply.settings;
        this.notePut(next, reply);
        this.saved = outcomeOf(reply);
        this.savedAt = Date.now();
        if (needsCoordinatorRestart(next.key) && this.coordRunning) this.coordChanged = true;
        this.cx.notify();
        this.cx.timer.after(SAVED_MS, (next_timer) => next_timer.notify());
        // A box or the editor whose words this write carried is "saved" now, so a
        // later blur or debounce sees nothing left to do.
        this.markSaved(next.key, next.value);
        if (!next.undo) (this.batchDone[next.batch] ??= []).push(next);
      } catch (err) {
        this.writes += 1;
        if (err?.code === "no-answer") {
          // No answer is not a refusal: the outcome is unknown and the service is
          // probably restarting. Nothing is undone against a dead client; this
          // write and the rest of its choice wait, and the next read that gets
          // an answer sends them again.
          this.queue.unshift(next);
          this.client = null;
          this.failure = downNotice();
          this.refusal = refused(next.key, err);
          this.writing = null;
          this.cx.notify();
          return;
        }
        // A refusal is the service's sentence, shown as it was sent: the person has
        // to read *why* ("they are both anthropic"), not a summary of it. The words
        // stay in the box, unsaved, and the person can try again.
        if (!next.undo) {
          this.refusal = refused(next.key, err);
          if (next.pick && /^roles\.[^.]+\.(agent|model|agents)$/.test(next.key)) this.refusal = { key: next.key, text: pickRefusal(this.refusal.text, next.pick.label, next.pick.role) };
          // Those words are not sent again until they change: a refusal, a read
          // and a rewrite would otherwise go round for ever.
          const box = this.boxes.get(next.key);
          if (box && typeof next.value === "string") box.refused = `${next.for_repo ? "repo" : "you"}:${next.value}`;
        } else {
          // Putting a write back was refused too: say so, so the person knows the role
          // is still half switched and which key to look at.
          const base = this.refusal ?? { key: next.key, text: "" };
          this.refusal = {
            key: base.key,
            text: `${base.text} (and putting ${next.key} back was refused too: ${reason(err)}; it still holds the new value)`.trim(),
          };
        }
        // The rest of this choice is not written, and the popup that made it goes.
        this.queue = this.queue.filter((write) => write.batch !== next.batch);
        // ...and what the choice had already written is put back, newest first, so the
        // role is not left half switched (a program changed under its old model).
        if (!next.undo) {
          const done = this.batchDone[next.batch] ?? [];
          for (const write of done) {
            // A folded write goes back as one write too (the program with its values as `also`).
            const back = (write.also ?? []).map((more) => ({ key: more.key, value: more.prior ?? null }));
            this.queue.unshift({ key: write.key, value: write.prior ?? null, for_repo: write.for_repo, batch: next.batch, undo: true, also: back });
          }
        }
        delete this.batchDone[next.batch];
        this.saved = null;
        this.closePopup();
        this.refresh();
      }
    }
    this.writing = null;
    this.cx.notify();
  }

  /**
   * What an accepted write leaves behind besides "saved": a Reset puts the
   * inherited words back in the box at once, and a write to every repository that this
   * repository overrides says so, since nothing changes on screen.
   */
  notePut(write, reply) {
    const row = (reply?.settings?.values ?? []).find((entry) => entry.key === write.key);
    const box = this.boxes.get(write.key);
    if (write.value === null && box && typeof row?.value === "string") {
      box.wrote = undefined;
      box.refused = undefined;
      box.saved = row.value;
      box.state.set_value?.(row.value);
    }
    if (!write.for_repo && write.value !== null && row?.source === "repo_entry") {
      this.refusal = {
        key: write.key,
        text: `Saved for every repository, but this repo sets its own value, so nothing changes here. Switch “${LEVEL.label}” to “${scopeOf("repo").word}” to change it.`,
      };
    }
  }

  /**
   * Records that the words of one key are stored, on the box or the editor that
   * held them.
   *
   * It is called from the write's own success — not from the caller — so a write
   * that was queued behind another and landed later still settles the box that
   * typed it, and a box never asks to write the same words twice.
   */
  markSaved(key, value) {
    const box = this.boxes.get(key);
    if (box && typeof value === "string") {
      box.refused = undefined;
      box.saved = value;
      box.savedAt = Date.now();
      box.wrote = value;
      box.wroteAt = box.savedAt;
    }
    if (this.prompt !== null && this.writing === `prompts.${this.prompt.id}`) {
      this.editorSaved = this.editor?.value?.() ?? "";
      this.promptSavedAt = Date.now();
    }
  }

  /** Steps one number's row by `by`, inside the row's own bounds. */
  step(row, by) {
    // Three quick clicks step three times: from the last value sent while a write is out, not
    // from the last render's (ND18).
    const repo = forRepo(this.scope);
    const sent = this.inFlight !== null ? this.lastStep : null;
    const from = sent && sent.key === row.key && sent.repo === repo ? sent.value : row.value;
    const value = stepped(from, by, row.key);
    this.lastStep = { key: row.key, repo, value };
    return this.apply(row.key, value);
  }

  // -- the boxes under rows --------------------------------------------------

  /**
   * The box under one row, made on first use and kept: a text field for a line
   * (`rows: 1`) or a text area for the notes.
   *
   * Shepherdr's rule is that nothing has a Save button, so a box writes when the
   * person leaves it (`Enter` or a blur) and, for a note, a moment after typing
   * stops — and a value that came from the service is never written back over a
   * box the person is in.
   */
  boxOf(key, value, { rows = 1, placeholder = "" } = {}) {
    const found = this.boxes.get(key);
    if (found) return found;
    const text = typeof value === "string" ? value : "";
    const state = rows > 1 ? TextareaState.new({ rows }) : InputState.new({ value: "", placeholder });
    state.set_value?.(text);
    const box = { state, saved: text, gen: 0, savedAt: 0, rows };
    state.on?.("change", (_event, cx) => {
      box.gen += 1;
      this.confirmClose = false;
      // The words belong to the scope that was shown when they were typed.
      box.scope ??= this.scope;
      const gen = box.gen;
      if (rows > 1) {
        cx.timer.after(NOTE_MS, (next) => {
          if (gen === box.gen) this.writeBox(key, next);
        });
      }
    });
    state.on?.("submit", (_event, _cx) => {
      this.writeBox(key);
      this.endRename(key);
    });
    state.on?.("focus", (_event, cx) => {
      this.focusKey = key;
      cx.notify();
    });
    state.on?.("blur", (_event, _cx) => {
      if (this.focusKey === key) this.focusKey = null;
      this.writeBox(key);
      this.endRename(key);
    });
    this.boxes.set(key, box);
    return box;
  }

  /**
   * Takes every box's value from the settings the service resolved — except a box
   * whose words are not stored yet.
   *
   * A re-read runs every ten seconds and after every write, so it is exactly the
   * moment a note could be eaten: a box the person has changed (its text is not
   * what was stored), a box they are typing in, and a box whose write is still
   * queued all keep their words, and the queue writes them when the service
   * answers. Only a box that is in step with the service takes the new value.
   */
  resetBoxes() {
    // Nothing has been read yet (or the page was forgotten): there is no value to
    // compare a box with, so no box is rewritten.
    if (this.settings === null) return;
    const queued = new Set(this.queue.map((write) => write.key));
    // The role names are boxes too: a name the person is typing is never rewritten
    // from under them, and one that was stored empty shows nothing (the fallback
    // is its placeholder).
    const names = roles(this.settings, this.roster).map((role) => ({
      key: role.name.key,
      kind: "text",
      value: role.name.value,
    }));
    for (const row of [...workflowRows(this.settings), ...names]) {
      if (row.kind !== "text" && row.kind !== "notes") continue;
      const box = this.boxOf(row.key, row.value, { rows: row.kind === "notes" ? 3 : 1 });
      const text = typeof row.value === "string" ? row.value : "";
      const typed = box.state.value?.() ?? "";
      // A box the person is in, has changed and not stored, or whose words are
      // still queued, is never rewritten from under them.
      if (this.focusKey === row.key) continue;
      if (queued.has(row.key)) continue;
      if (box.saved !== null && typed !== box.saved) {
        // Their words, not the service's: keep them, and make sure they are on
        // their way (a box whose last write failed has no timer left).
        this.writeBox(row.key);
        continue;
      }
      // What this box last put in the service, and when: a read that was already
      // on its way when the write landed answers with the older value, and taking
      // it would show the person their own words as if they had been undone.
      if (box.wrote !== undefined && box.wrote !== text) {
        const fresh = box.wroteAt !== undefined && Date.now() - box.wroteAt < WRITE_SETTLE_MS;
        if (fresh) continue;
      }
      box.saved = text;
      if (typed === text) continue;
      box.state.set_value?.(text);
    }
  }

  /**
   * Writes one box's words to its key, if they changed since the last write.
   *
   * The words are queued, not dropped: whether a write is in flight, or the service
   * is not answering at this instant, the box's text is what gets written — now, or
   * when the next read finds the service again. That is what keeps a note typed
   * during a time-out from being replaced by the value the page last read.
   */
  async writeBox(key, cx = this.cx) {
    const box = this.boxes.get(key);
    if (!box) return;
    const typed = box.state.value?.() ?? "";
    // A role's name is written trimmed and cut, as the service stores it; the box
    // takes the stored form back when the write lands.
    const text = boxStored(key, typed);
    if (text === box.saved) return;
    // The service refused these very words in this scope: they wait for a change
    // (or for another scope, where they may be accepted).
    if (box.refused !== undefined && box.refused === `${box.scope ?? this.scope}:${text}`) return;
    // A branch name git would refuse is refused here, in a sentence, before it is stored.
    const problem = boxProblem(key, text);
    if (problem !== null) {
      this.refusal = { key, text: problem };
      this.cx.notify();
      return;
    }
    // The debounce that called this is the one that saves: bump the counter so a
    // timer armed a moment later does not write the same words again.
    box.gen += 1;
    const scope = box.scope ?? this.scope;
    box.scope = undefined;
    await this.applyBatch([{ key, value: text }], scope);
    cx.notify();
    cx.timer.after(SAVED_MS, (next) => next.notify());
  }

  // -- the dropdowns ---------------------------------------------------------
  //
  // Every dropdown is a popup of its own (`mods/shprd-models`), opened over the
  // window the way Shepherdr's are, and it answers through the shared
  // `shprd.settings.pick`. Nothing is drawn inside this panel, so no click here can
  // put a list away that the same click opened.

  /** The record a dropdown button keeps its bounds in. */
  rec(id) {
    if (!this.recs.has(id)) this.recs.set(id, { at: null });
    return this.recs.get(id);
  }

  /** Puts the open popup away, if there is one. */
  closePopup() {
    if (this.popup === null) return;
    try {
      closeOverlay(this.popup);
    } catch {
      // Already gone: a click beside it closed it.
    }
    this.popup = null;
  }

  /** Opens a plain pick list under a button: `options` is `[{ id, label, hint?, icon? }]`. */
  openPick(at, key, field, options, current) {
    this.closePopup();
    const W = 260;
    const H = 14 + 31 * Math.min(options.length, 8);
    this.popup = openOverlay({
      mod: "shprd-models",
      kind: "popup",
      frame: "none",
      width: W,
      height: H,
      at: popupAt(at, W, H),
      props: { mode: "pick", key, field, options, current, width: W, height: H },
    });
  }

  /**
   * Opens the model menu under a button. `key` is what the answer comes back on
   * (`role:<id>`, `line:<id>:<n>` or `fb:<id>`), `current` the choice it starts
   * from, and `opts` the menu's `light`, `allowNone` and `taken` (see
   * `shprd-models`).
   */
  openModelMenu(at, key, current, opts = {}) {
    this.closePopup();
    // The menu opens on the roster held; it is read again now for the next one (D45).
    this.rosterDue = true;
    this.refresh();
    const menus = menusOf(this.roster);
    const MENU_H = menuHeight(menus, { light: opts.light === true, none: opts.allowNone === true });
    const place = popupAt(at, MENU_W, MENU_H);
    const below = place !== "pointer" && at !== null && place.y > at.y;
    this.popup = openOverlay({
      mod: "shprd-models",
      kind: "popup",
      frame: "none",
      width: MENU_W,
      height: MENU_H,
      at: place,
      props: {
        mode: "models",
        key,
        current,
        menus,
        icons: this.icons,
        width: MENU_W,
        height: MENU_H,
        below,
        light: opts.light === true,
        allowNone: opts.allowNone === true,
        taken: opts.taken ?? [],
        blocked: opts.blocked ?? {},
        blockedModels: opts.blockedModels ?? {},
      },
    });
  }

  /**
   * Takes what a popup answered, once: `{ key, field, value, at }` in the shared
   * `shprd.settings.pick`. The answer is applied after this render, as a write.
   */
  takeReply() {
    const reply = shared(PICK_KEY);
    if (!reply || reply.at === this.lastReply || typeof reply.key !== "string") return;
    this.lastReply = reply.at;
    this.cx.timer.after(0, (cx) => {
      this.handleReply(reply);
      cx.notify();
    });
  }

  /** The settings as the shown scope sees them: Everywhere is the person's own layer alone. */
  get view() {
    return this.scope === "repo" ? this.settings : everywhereView(this.settings);
  }

  /** What each kind of answer does. */
  handleReply(reply) {
    const [kind, ...rest] = reply.key.split(":");
    const id = rest.join(":");
    if (kind === "scope") {
      this.scope = scopeOf(reply.value).id;
      this.refusal = null;
      this.saved = null;
      this.resetBoxes();
      return;
    }
    if (kind === "provider") {
      this.provider = reply.value;
      return;
    }
    if (kind === "wf") {
      const row = workflowRows(this.settings).find((entry) => entry.key === id);
      const chosen = (row?.choices ?? []).find(([value]) => String(value) === String(reply.value));
      if (chosen) this.apply(id, chosen[0]);
      this.closePopup();
      return;
    }
    if (kind === "role" && reply.field === "selection") {
      const before = roleSelection(this.view, id);
      const after = fitSelection(this.view, this.roster, id, before, reply.value ?? before);
      this.noteRefusal(id, after);
      this.applySelection(id, before, after);
      return;
    }
    // One of the worker's program lines was chosen: the whole list is written.
    if (kind === "line" && reply.field === "selection" && reply.value) {
      const [roleId, at] = id.split(":");
      const lines = workerLines(this.view, roleId);
      const after = fitSelection(this.view, this.roster, roleId, lines[Number(at)] ?? null, reply.value, Number(at) > 0);
      this.noteRefusal(roleId, after);
      this.setLines(roleId, withLine(lines, Number(at), after));
      return;
    }
  }

  /** Remembers what was picked, so a refusal of it is said in words ("Codex · GPT-6 Luna can't be used as reviewer"). */
  noteRefusal(roleId, sel) {
    const role = roles(this.view, this.roster).find((entry) => entry.id === roleId);
    const word = String(role?.title ?? roleId).replace(/\s*\(s\)\s*$/, "").toLowerCase();
    this.pickNote = { label: lineLabel(menusOf(this.roster), sel, this.roster), role: word };
  }

  /** Writes the worker's lines as one choice. */
  setLines(roleId, lines) {
    const { writes, blocked } = lineWritesIn(this.view, roleId, lines, forRepo(this.scope), this.roster);
    if (blocked) {
      this.refusal = { key: `roles.${roleId}.agent`, text: blocked };
      this.cx.notify();
      return;
    }
    if (writes.length > 0) this.applyBatch(writes);
  }

  /** The "+": one more line, for the first program no line has yet. */
  addLine(roleId) {
    const line = newLine(this.view, this.roster, roleId);
    if (line === null) return;
    this.setLines(roleId, [...workerLines(this.view, roleId), line]);
  }

  /** Starts editing a role's name in place: the field takes the keyboard. */
  startRename(role) {
    const box = this.boxOf(role.name.key, role.name.value, { placeholder: role.name.fallback });
    box.state.set_value?.(role.title);
    box.saved = role.title;
    this.renaming = role.id;
    this.cx.notify();
    this.cx.timer.after(0, () => box.state.focus?.());
  }

  /** Leaves the name field once its words were written (`Enter` or the keyboard going elsewhere). */
  endRename(key) {
    if (this.renaming !== null && key === `roles.${this.renaming}.title`) {
      this.renaming = null;
      this.cx.notify();
    }
  }

  /** `Esc` in the name field: the old name comes back and nothing is written. */
  cancelRename() {
    const id = this.renaming;
    if (id === null) return;
    const box = this.boxes.get(`roles.${id}.title`);
    box?.state?.set_value?.(box.saved ?? "");
    this.renaming = null;
    this.cx.notify();
  }

  /** Puts back what a repository overrode for a role (the keys its own layer holds). */
  resetRole(role) {
    const writes = repoKeysOf(this.settings, role.id).map((key) => ({ key, value: null }));
    if (writes.length > 0) this.applyBatch(writes);
  }

  /** Adds a role by putting its id in `roles.order`. */
  addRole() {
    const order = withRole(this.settings, this.newRole?.value?.() ?? "");
    if (!order) {
      this.refusal = {
        key: "roles.order",
        text: "a role id is letters, digits, `-` or `_`, and one no role has yet",
      };
      this.cx.notify();
      return;
    }
    return this.apply("roles.order", order);
  }

  /** Takes a role the person made out of `roles.order`. */
  removeRole(role) {
    return this.applyBatch(removeRoleWrites(this.settings, role.id));
  }

  // -- updates ---------------------------------------------------------------

  /** Reads the installed version and what the last check found. */
  async readUpdates() {
    if (!(await this.needClient())) return;
    try {
      this.updatesRead = { data: await this.client.call("GET", "/api/updates", { strict: true }) };
    } catch (err) {
      this.updatesRead = err?.status === 404 ? { unavailable: true } : { error: reason(err) };
    }
    this.cx.notify();
  }

  /** Check now: asks GitHub through the service, and shows what it found. */
  async checkUpdates() {
    if (this.updatesBusy || !(await this.needClient())) return;
    this.updatesBusy = true;
    this.refusal = null;
    this.cx.notify();
    try {
      this.updatesRead = { data: await this.client.call("POST", "/api/updates/check", { body: {} }) };
    } catch (err) {
      this.refusal = refused("updates", err);
    }
    this.updatesBusy = false;
    this.cx.notify();
  }

  /**
   * The Auto-update switch. It is the person's own setting (`updates.auto`, never
   * a repository's), so it is written to the person's layer whatever level
   * another page was left on; it is read again after, so the page and the
   * service agree.
   */
  async setAutoUpdate(on) {
    await this.applyBatch([{ key: "updates.auto", value: on }], "you");
    await this.readUpdates();
  }

  /** The Updates page: the version, the headline, What's new, Check now and the Auto-update switch. */
  updatesPage(t, colors) {
    const read = this.updatesRead;
    const missing = this.remoteNote(t, colors, read, "updates");
    if (missing) return [this.title(t, "Updates"), missing];
    const view = updatesView(read.data);
    const open = view.whatsNew;
    const head = [];
    if (open) head.push(button(t, "updates-whats-new", "What's new", { onClick: (_event, cx) => cx?.open_url?.(open) }));
    head.push(
      button(t, "updates-check", this.updatesBusy ? "Checking…" : "Check now", {
        disabled: this.updatesBusy,
        onClick: () => this.checkUpdates(),
      }),
    );
    const below = [];
    if (view.error) below.push(this.failureBox(t, colors, view.error));
    if (view.note) below.push(note(t, view.note));
    return [
      this.title(t, "Updates"),
      this.row(t, {
        title: "Installed version",
        about: "The version this shprd is running.",
        control: div().id("updates-installed").text_size(TEXT.label).font_family("JetBrains Mono").text_color(t.foreground).child(view.installed),
      }),
      this.row(t, {
        title: view.headline,
        about: view.checked,
        control: h_flex().gap(8).items_center().children(head),
        below: below.length > 0 ? v_flex().w_full().gap(4).children(below) : null,
        status: null,
      }),
      this.row(t, {
        title: "Auto-update",
        about: AUTO_UPDATE_ABOUT,
        control: toggleSwitch(t, "updates.auto", view.auto, (on) => this.setAutoUpdate(on)),
      }),
    ];
  }

  // -- remote ----------------------------------------------------------------

  /**
   * Reads the tunnel and the signed-in devices.
   *
   * A service too old to have a route answers `404`, which is "not available" and
   * not "empty": the page says so rather than showing a list that cannot be real.
   */
  async readRemote() {
    if (!this.client) return;
    const one = async (path) => {
      try {
        return { data: await this.client.call("GET", path, { strict: true }) };
      } catch (err) {
        return err?.status === 404 ? { unavailable: true } : { error: reason(err) };
      }
    };
    const [tunnel, sessions, password] = await Promise.all([one("/api/tunnels"), one("/api/sessions"), one("/api/password")]);
    this.passwordRead = password;
    if (this.focusPassword && password?.data) {
      // Not set: the new password's box. Set but not entered on this machine: the
      // Enter-it-once box. Already entered: nothing to type.
      this.focusPassword = false;
      const first = password.data.set !== true ? "next" : password.data.key !== true ? "unlock" : null;
      if (first) this.pwBox(first)?.focus?.();
    }
    this.takeTunnel(tunnel);
    this.sessionRead = sessions;
    this.cx.notify();
  }

  /**
   * Takes a tunnel read. A read that fails after a good one keeps the good one
   * on the page as stale ("Not checked"); a link that changed hides the link and
   * the QR it was showing.
   */
  takeTunnel(read) {
    if (read?.error && this.tunnelGood) {
      this.tunnelStale = { at: this.tunnelGood.at };
      this.tunnelRead = { data: this.tunnelGood.data };
      return;
    }
    this.tunnelStale = null;
    if (read?.data) {
      const link = read.data.on ? (read.data.link ?? null) : null;
      if (this.tunnelGood && this.tunnelLink !== link && (this.revealed || this.qrOpen) && this.tunnelLink !== null) {
        this.hideQr();
        this.revealed = false;
        this.linkChanged = true;
      }
      this.tunnelLink = link;
      this.tunnelGood = { data: read.data, at: Date.now() / 1000 };
    }
    this.tunnelRead = read;
  }

  /** Hides the QR and cancels its timer. */
  hideQr() {
    this.qrOpen = false;
    this.qrTimer?.cancel?.();
    this.qrTimer = null;
  }

  /** Opens the QR for 60 s: its own click, never part of Reveal. */
  showQr() {
    this.linkChanged = false;
    this.qrOpen = true;
    this.qrTimer?.cancel?.();
    const token = {};
    this.qrToken = token;
    const timer = this.cx?.timer?.after?.(QR_MS, () => {
      if (this.qrToken !== token) return;
      this.hideQr();
      this.cx?.notify?.();
    });
    this.qrTimer = timer ?? null;
    this.cx?.notify?.();
  }

  /** Copies the whole link, masked or not; says "Copied" for 2 s. */
  copyLink(link, cx = this.cx) {
    if (!link) return;
    cx?.write_to_clipboard?.(link);
    this.copied = true;
    this.copiedTimer?.cancel?.();
    this.copiedTimer = this.cx?.timer?.after?.(COPIED_MS, () => {
      this.copied = false;
      this.cx?.notify?.();
    }) ?? null;
    this.cx?.notify?.();
  }

  /** Starts or stops the tunnel; the service's own sentence is shown if it refuses. */
  async tunnelCall(kind) {
    if (this.remoteBusy !== null || !(await this.needClient())) return;
    this.remoteBusy = kind;
    this.refusal = null;
    this.cx.notify();
    try {
      const view = tunnelView(this.tunnelRead?.data, this.provider);
      if (kind === "stop") {
        this.hideQr();
        this.revealed = false;
      }
      const reply =
        kind === "start"
          ? await this.client.startTunnel(view?.provider)
          : await this.client.call("POST", "/api/tunnels/stop", { body: {} });
      this.takeTunnel({ data: reply });
      this.revealed = false;
      if (kind === "stop") this.hideQr();
    } catch (err) {
      this.refusal = refused("tunnel", err);
    }
    this.remoteBusy = null;
    this.cx.notify();
  }

  /** One masked box of the Login password row (made in the constructor). The password is typed only in these. */
  pwBox(name) {
    return this.pwBoxes.get(name);
  }

  /**
   * Sets, changes, clears or enters once (`unlock`) the login password; the service's
   * own sentence is shown if it refuses. A set, a change or an entry has the service
   * write the user key (`~/.config/shprd/user.key`), which the mods send with Accept
   * and Override from then on, restarts included; a clear removes it.
   */
  async passwordCall(mode) {
    if (this.remoteBusy !== null || !(await this.needClient())) return;
    const set = this.passwordRead?.data?.set === true;
    const value = (name) => this.pwBox(name).value?.() ?? "";
    const current = mode === "unlock" ? value("unlock") : value("current");
    const unreadable = this.passwordRead?.data?.unreadable === true;
    const asked = this.canMask
      ? passwordRequest({ set, mode, current, next: value("next"), again: value("again"), unreadable })
      : { error: "This version of Herdr cannot hide what is typed, so the password boxes are off." };
    this.refusal = null;
    this.passwordSaid = null;
    if (asked.error) {
      this.refusal = { key: "password", text: asked.error };
      this.cx.notify();
      return;
    }
    this.remoteBusy = "password";
    this.cx.notify();
    try {
      await this.client.call("POST", asked.path, { body: asked.body });
      for (const name of ["unlock", "current", "next", "again"]) this.pwBox(name).set_value?.("");
      this.passwordSaid = mode === "clear" ? "Password cleared" : "Saved: Accept works in this desktop";
    } catch (err) {
      this.refusal =
        mode === "unlock" && (err?.status === 401 || err?.code === "unauthorized")
          ? { key: "password", text: "That password did not work." }
          : refused("password", err);
    }
    this.remoteBusy = null;
    await this.readRemote();
  }

  /** Ends one signed-in device's session. */
  async revokeSession(id) {
    if (this.remoteBusy !== null || !(await this.needClient())) return;
    this.remoteBusy = id;
    this.refusal = null;
    this.cx.notify();
    try {
      await this.client.call("DELETE", `/api/sessions/${encodeURIComponent(id)}`);
    } catch (err) {
      this.refusal = refused("sessions", err);
    }
    this.remoteBusy = null;
    await this.readRemote();
  }

  /** Log out all: ends every session, one after the other, and reads the list again. */
  async logoutAll() {
    if (this.remoteBusy !== null || !(await this.needClient())) return;
    this.remoteBusy = "logout";
    this.refusal = null;
    this.cx.notify();
    const ids = (this.sessionRead?.data?.sessions ?? []).map((entry) => entry.id);
    for (const id of ids) {
      try {
        await this.client.call("DELETE", `/api/sessions/${encodeURIComponent(id)}`);
      } catch (err) {
        this.refusal = refused("sessions", err);
        break;
      }
    }
    this.remoteBusy = null;
    await this.readRemote();
  }

  // -- the prompts -----------------------------------------------------------

  /** Opens one template in the editor, making the editor on first use. */
  async openPrompt(row) {
    if (!(await this.needClient())) return;
    this.saved = null;
    this.refusal = null;
    this.cx.notify();
    try {
      const prompt = await this.client.prompt(row.id);
      if (!prompt) return;
      this.prompt = prompt;
      if (!this.editor) {
        this.editor = TextareaState.new({ rows: 16 });
        // The box saves itself, as Shepherdr's notes do: a moment after typing
        // stops, and when it loses the keyboard. There is no Save button.
        this.editor.on?.("change", (_event, cx) => {
          this.editorGen += 1;
          const gen = this.editorGen;
          cx.timer.after(PROMPT_MS, (next) => {
            if (gen === this.editorGen) this.savePrompt(next);
          });
        });
        this.editor.on?.("blur", (_event, _cx) => this.savePrompt());
      }
      this.editor.set_value(prompt.text);
      this.editorSaved = prompt.text;
    } catch (err) {
      this.refusal = refused(`prompts.${row.id}`, err);
    }
    this.handle?.focus?.();
    this.cx.notify();
  }

  /**
   * Stores the editor's words over the open prompt, if they changed.
   *
   * A prompt's words are the one write that is not a settings key, so they bypass
   * the queue for settings keys — but not the rule that a save is never dropped: if
   * a settings write is in flight, this one starts when it is done, and if the
   * service is not there to ask the words stay in the box with a reason on screen
   * rather than being thrown away.
   *
   * One write at a time: a caller that asks again while one is in flight gets that
   * write's promise, so `leavePrompt()` and a debounce firing together cannot
   * store the same words twice.
   */
  savePrompt(cx = this.cx) {
    if (this.promptWrite) return this.promptWrite;
    if (this.promptReset) {
      // A reset is under way: wait for its own answer, never spin on the flag.
      this.promptWrite = this.promptReset.then(() => {
        this.promptWrite = null;
        return this.savePrompt(cx);
      });
      return this.promptWrite;
    }
    if (this.writing !== null) {
      // A settings write is in flight: the editor's words go right after it.
      this.promptWrite = (this.inFlight ?? Promise.resolve())
        .catch(() => {})
        .then(() => {
          this.promptWrite = null;
          return this.savePrompt(cx);
        });
      return this.promptWrite;
    }
    this.promptWrite = this.writePrompt(cx).finally(() => {
      this.promptWrite = null;
    });
    return this.promptWrite;
  }

  /** The write behind [`savePrompt`]: the words, over the prompt that is open. */
  async writePrompt(cx = this.cx) {
    const prompt = this.prompt;
    if (!prompt) return;
    const text = this.editor?.value?.() ?? "";
    if (text === this.editorSaved) return;
    if (!this.client) {
      // The service is not there: say so over the editor and keep the words in it,
      // so the person sees the note was not stored and Esc closes the window
      // instead of quietly losing it. The next read that answers writes them.
      this.refusal = refused(
        `prompts.${prompt.id}`,
        new ServiceError("the service did not answer, so these words are not stored yet"),
      );
      this.promptSaveFailed = true;
      this.promptRetry = true;
      this.cx.notify();
      return;
    }
    const id = prompt.id;
    this.writing = `prompts.${id}`;
    this.refusal = null;
    this.cx.notify();
    try {
      const saved = await this.client.putPrompt(id, text);
      if (saved) this.prompt = saved;
      this.editorSaved = text;
      this.promptSaveFailed = false;
      this.saved = { outcome: "stored", text: "Saved: your words are what an agent is told." };
      this.savedAt = Date.now();
      this.promptSavedAt = this.savedAt;
      this.promptRetry = false;
      const list = await this.client.prompts();
      if (list) this.prompts = list;
      this.writing = null;
      this.cx.notify();
      cx.timer.after(SAVED_MS, (next) => next.notify());
      return;
    } catch (err) {
      this.refusal = refused(`prompts.${id}`, err);
      // A call that got no answer at all is retried by the next read; a service
      // that answered with a refusal is the person's to read and act on.
      this.promptRetry = err instanceof ServiceError && err.code === "no-answer";
      this.writing = null;
      this.cx.notify();
      return;
    }
    this.writing = null;
    this.cx.notify();
  }

  /**
   * Leaves the prompt editor, storing the words typed since the last pause.
   *
   * The editor is closed only once the write has landed, so its own answer
   * cannot put the editor back (`Back` used to do that: the save resolved after
   * the list was asked for, and the editor with it). A save that a write in
   * flight swallowed is retried, a few times, because leaving is the one moment
   * a note's last keystrokes have nowhere else to go.
   */
  async leavePrompt() {
    const prompt = this.prompt;
    if (prompt === null) return;
    this.promptSaveFailed = false;
    for (let attempt = 0; attempt < 3; attempt += 1) {
      await this.savePrompt();
      if ((this.editor?.value?.() ?? "") === this.editorSaved) break;
    }
    // A prompt opened meanwhile is the person's to look at, not this leaving's to
    // close. (The save's own answer replaces the prompt it wrote, so the two are
    // compared by id and not by identity.)
    if (this.prompt?.id !== prompt.id) return;
    // A refusal whose words are no longer unsaved (the box was put back to what is
    // stored, or an undo ran behind the refused save) has nothing left to guard:
    // it must not keep "‹ Prompts" stuck on the editor.
    const unsaved = (this.editor?.value?.() ?? "") !== this.editorSaved;
    const refusedHere =
      unsaved && this.refusal !== null && String(this.refusal.key ?? "") === `prompts.${prompt.id}`;
    if (refusedHere) {
      // The words are still only in the box: the editor stays with the service's
      // reason over it, and the next `Esc` closes the window instead (see
      // `escape()`), so a broken service can never trap a person in the editor.
      this.promptSaveFailed = true;
      this.cx.notify();
      return;
    }
    this.prompt = null;
    this.refusal = null;
    this.keepKeyboard();
  }

  /** Puts the default words back over the open prompt. */
  resetPrompt() {
    if (this.promptReset) return this.promptReset;
    this.promptReset = this.doResetPrompt()
      .catch(() => {})
      .finally(() => {
        this.promptReset = null;
      });
    return this.promptReset;
  }

  /** The write behind [`resetPrompt`]. */
  async doResetPrompt() {
    const prompt = this.prompt;
    if (!this.client || !prompt || this.writing !== null) return;
    const id = prompt.id;
    this.writing = `prompts.${id}`;
    this.refusal = null;
    this.saved = null;
    this.cx.notify();
    try {
      const reset = await this.client.resetPrompt(id);
      if (reset) {
        this.prompt = reset;
        this.editor?.set_value?.(reset.text);
        this.editorSaved = reset.text;
        this.editorGen += 1;
      }
      this.saved = { outcome: "stored", text: "Reset: the default words are back." };
      this.savedAt = Date.now();
      const list = await this.client.prompts();
      if (list) this.prompts = list;
      this.writing = null;
      this.cx.notify();
      this.cx.timer.after(SAVED_MS, (next) => next.notify());
      return;
    } catch (err) {
      this.refusal = refused(`prompts.${id}`, err);
    }
    this.writing = null;
    this.cx.notify();
  }

  // -- closing ---------------------------------------------------------------

  /**
   * `Esc`: the first press closes what was open inside the window (a picker, a
   * typed box, the prompt editor), the next closes the window — which is what
   * Shepherdr's dialog does with the key.
   */
  escape() {
    if (this.renaming !== null) {
      this.cancelRename();
      return Promise.resolve();
    }
    if (this.page === "prompts" && this.prompt !== null) {
      // The words typed since the last pause are saved before the editor goes,
      // exactly as `Back` and closing the window save them. A save the service
      // refused keeps the editor — with its reason — and leaves the next `Esc` to
      // close the window.
      if (this.promptSaveFailed) {
        // The reason is already on screen: this press is the person's answer.
        this.promptSaveFailed = false;
        this.confirmClose = true;
        return this.dismiss();
      }
      return this.leavePrompt();
    }
    return this.dismiss();
  }

  /**
   * Closes the window, saving anything typed a moment ago first.
   *
   * A note or a prompt is written on a debounce, so the last keystrokes may still
   * be waiting when the window goes: leaving is one of the moments Shepherdr
   * saves at, and this is that moment.
   */
  async dismiss() {
    this.closePopup();
    await this.flush();
    // Words the service did not take (it is down, or it refused them) are not
    // closed over without a word: the first press says so, the next closes.
    if (!this.confirmClose && this.unsaved()) {
      this.confirmClose = true;
      this.refusal = {
        key: "",
        text: "Some words are not saved yet. Press Esc again to close and lose them.",
      };
      this.cx.notify();
      return;
    }
    this.closed = true;
    this.hideQr();
    settingsWindowClosed(this.window_);
    closeOverlay(props()?.overlay);
  }

  /** Whether words typed here have not reached the service. */
  unsaved() {
    if (this.queue.length > 0) return true;
    if (this.prompt !== null && (this.editor?.value?.() ?? this.editorSaved) !== this.editorSaved) return true;
    for (const [key, box] of this.boxes) {
      if (box.saved !== null && boxStored(key, box.state.value?.() ?? "") !== box.saved) return true;
    }
    return false;
  }

  /**
   * Stores everything typed since the last pause, and answers when it has been
   * stored — or when the service has had [`CLOSE_WAIT_MS`] to answer.
   *
   * Awaiting this is what makes the last keystrokes reach the service before the
   * window goes: a mod's `fetch` does not outlive the copy that made it, so
   * closing first and writing afterwards is how a note gets lost.
   */
  async flush(cx = this.cx) {
    const writing = (async () => {
      if (this.prompt !== null) await this.savePrompt();
      for (const key of this.boxes.keys()) await this.writeBox(key);
      await this.pump();
    })();
    let wait = Promise.resolve();
    try {
      // Words waiting for the service get one write deadline; nothing waiting gets the short wait (ND18).
      const budget = this.unsaved() || this.inFlight !== null ? CLOSE_WRITE_WAIT_MS : CLOSE_WAIT_MS;
      if (typeof cx?.sleep === "function") wait = cx.sleep(budget);
    } catch {
      // A context that cannot give a clock closes at once; the writes go on
      // best-effort either way.
    }
    await Promise.race([writing.catch(() => {}), wait]);
  }

  /**
   * The app's own last word about this copy: it is gone, however it went.
   *
   * Herdr calls `close(cx)` when an overlay is taken away — `Esc`, a click
   * beside it, `overlay.close` from the command line — and this is where the
   * window stops claiming its place, so the footer's next click opens it again.
   */
  async close(cx = this.cx) {
    this.closed = true;
    this.hideQr();
    await this.flush(cx);
    settingsWindowClosed(this.window_);
  }

  // -- reading again ---------------------------------------------------------

  /**
   * Reads again when the window is drawn with an old answer.
   *
   * An overlay's timers are not guaranteed to survive it being hidden, so the
   * moment it is drawn is the moment to catch up: `loading` keeps one read in
   * flight, and the floor keeps a repaint from becoming a poll.
   */
  revalidate() {
    this.schedule();
    if (this.loading) return;
    if (Date.now() - this.loadedAt < FLOOR_MS) return;
    this.loading = true;
    this.refresh().finally(() => {
      this.loading = false;
      this.loadedAt = Date.now();
    });
  }

  /** Polls the service while the window is drawn: one read, then the next. */
  schedule(cx = this.cx) {
    if (this.closed) return;
    const now = Date.now();
    if (this.scheduled && now - this.armedAt < FLOOR_MS * 2) return;
    this.scheduled = true;
    this.armedAt = now;
    cx.timer.after(FLOOR_MS, (next) => {
      this.scheduled = false;
      if (this.closed) return;
      this.loadedAt = Date.now();
      this.refresh(next).finally(() => this.schedule(next));
    });
  }

  // -- drawing: the window ---------------------------------------------------

  /**
   * The window: a self-drawn rounded panel over the dimmed window, a page list on
   * the left and the page on the right.
   *
   * `frame: "none"` means Herdr draws nothing around this but the dimming, so the
   * panel is ours: 860 wide (the overlay's own width), 92% of the window's
   * height capped at 900, centred. A click beside it closes it, and `Esc` does
   * (Herdr closes the top dialog, and this handles the key first so an open
   * picker closes before the window does).
   */
  render() {
    this.revalidate();
    this.takeReply();
    const t = theme();
    const colors = tone(t);
    const card = h_flex()
      .id("shprd-settings")
      .track_focus(this.handle)
      .w_full()
      .h_full()
      .max_h(900)
      .min_h(0)
      .items_start()
      .rounded(RADIUS.bubble)
      .border_1()
      .border_color(t.border)
      .bg(t.background)
      .overflow_hidden()
      .on_click((_event, cx) => {
        // A click inside the panel stays inside: only one beside it closes the
        // window (Shepherdr's own rule for its self-drawn frame). Each control
        // stops its own click first (`press()`), so this is only what no control took:
        // a click on the panel's own blank puts an open dropdown away.
        cx.stop_propagation();
        this.closePopup();
      })
      .on_key_down((event, cx) => {
        if (event?.key !== "escape") return;
        cx.stop_propagation();
        this.escape();
      })
      .child(this.nav(t, colors))
      .child(this.body(t, colors));
    return div()
      .id("shprd-settings-root")
      .size_full()
      .flex()
      .items_center()
      .justify_center()
      .on_click(() => this.dismiss())
      .child(card);
  }

  /** The page list on the left: the title, then one row a page. */
  nav(t, colors) {
    const row = (page) => {
      const on = page.id === this.page;
      const base = h_flex()
        .id(`sh-s-${page.id}`)
        .h(30)
        .flex_none()
        .gap(8)
        .px(10)
        .items_center()
        .rounded(RADIUS.card)
        .text_size(TEXT.body)
        .text_color(on ? t.foreground : t.muted)
        .when(on, (el) => el.bg(t.raised))
        .when(!on, (el) =>
          el
            .cursor_pointer()
            .hover((style) => style.bg(t.hover))
            .on_click(
              press(() => {
                this.closePopup();
                this.page = page.id;
                if (page.id !== "remote") this.hideQr();
                this.refusal = null;
                this.saved = null;
                this.keepKeyboard();
                if (page.id === "remote") this.readRemote();
                if (page.id === "updates") this.readUpdates();
              }),
            ),
        )
        .child(icon(page.icon, 14, on ? t.foreground : t.muted))
        .child(div().flex_1().min_w(0).overflow_hidden().whitespace_nowrap().child(page.title));
      return base;
    };
    // A narrow window (Settings as a tab in a half-width pane) squeezes the page
    // list first: it shrinks from 190 toward an icon rail, so the page keeps room.
    return v_flex()
      .flex_shrink_1()
      .w(NAV_W)
      .min_w(NAV_MIN_W)
      .overflow_hidden()
      .h_full()
      .p(10)
      .gap(2)
      .border_r(1)
      .border_color(t.border)
      .child(
        div()
          .px(10)
          .pt(6)
          .pb(12)
          .overflow_hidden()
          .whitespace_nowrap()
          .text_size(TEXT.title)
          .font_semibold()
          .text_color(t.foreground)
          .child(TITLE),
      )
      .children(PAGES.map(row));
  }

  /** The page on the right: the level switch, what went wrong, the page itself. */
  body(t, colors) {
    if (this.page === "look") return this.lookBody(t);
    const blocks = [];
    // A page already read stays: a slow read or a restart is one line over it
    // ("Reconnecting…"), never the whole window swapped for an error (ND15).
    if (this.failure !== null && this.settings !== null) {
      blocks.push(note(t, `Reconnecting… ${this.failure}`));
    }
    if (this.failure !== null && this.settings === null) {
      blocks.push(note(t, this.failure));
      blocks.push(note(t, "This window fills in when the service answers."));
      return v_flex()
        .flex_1()
        .min_h(0)
        .min_w(PAGE_MIN_W)
        .overflow_y_scrollbar()
        .px(28)
        .py(22)
        .gap(6)
        .children(blocks);
    }
    // No "Saved" line: it pushed the page down on every write. A write shows in
    // the control that made it, and a refusal is the one thing that gets a block.
    if (this.refusal !== null) blocks.push(this.refusalBlock(t, colors));
    const state = health(this.settings);
    for (const problem of state.problems) {
      blocks.push(div().pb(4).text_size(TEXT.label).text_color(colors.red).child(problem));
    }
    if (state.notChecked) {
      blocks.push(
        div()
          .pb(4)
          .text_size(TEXT.label)
          .text_color(colors.amber)
          .child(`the roles were not checked: ${state.notChecked}`),
      );
    }
    if (this.settings === null) blocks.push(note(t, "Reading the settings…"));
    return v_flex()
      .flex_1()
      .min_w(PAGE_MIN_W)
      .min_h(0)
      .overflow_y_scrollbar()
      .child(div().px(28).py(22).child(this.levelBar(t, colors)).children(blocks).children(this.pageBody(t, colors)));
  }

  /** The page that is showing. */
  pageBody(t, colors) {
    if (this.settings === null) return [];
    if (this.page === "tasks") return this.tasksPage(t);
    if (this.page === "prompts") return this.promptsPage(t, colors);
    if (this.page === "remote") return this.remotePage(t, colors);
    if (this.page === "updates") return this.updatesPage(t, colors);
    return this.agentsPage(t, colors);
  }

  /** Asks `gh` whether it is signed in; a sign-in made in a pane shows up the next time this is asked. */
  async readGh() {
    const next = await ghSignedIn(exec);
    if (next !== this.ghIn) {
      this.ghIn = next;
      this.cx?.notify?.();
    }
  }

  /** The "No GitHub sign-in" line with its Sign in button, or nothing when signed in or not told. */
  ghRow(t) {
    if (this.ghIn !== false) return [];
    return [
      this.row(t, {
        title: FIRST_RUN_WORDS.ghOut,
        about: "Sign in to GitHub and tasks merge through pull requests.",
        control: button(t, "gh-sign-in", FIRST_RUN_WORDS.signIn, {
          onClick: () => {
            openGhLogin(run);
            this.cx.timer.after(5000, () => this.readGh());
          },
        }),
      }),
    ];
  }

  /**
   * The level switch, at the top of each page a repository can own: Shepherdr's
   * `Applies to` and a dropdown (Everywhere, This repo), and under it what the
   * level means. A page that is one for every repository says so instead.
   */
  levelBar(t, colors) {
    const page = PAGES.find((entry) => entry.id === this.page);
    if (!page?.repo) {
      return div()
        .pb(14)
        .text_size(TEXT.label)
        .line_height("17px")
        .text_color(t.dim)
        .child(LEVEL.one);
    }
    const repository = this.settings?.repo ?? null;
    // The words come from SCOPES, the same list a refusal names a scope from.
    const word = scopeOf(this.scope).word;
    const options = [
      { id: "you", label: scopeOf("you").word, icon: "globe" },
      { id: "repo", label: scopeOf("repo").word, hint: repository ?? undefined, icon: "branch" },
    ];
    const rec = this.rec("scope");
    return v_flex()
      .w_full()
      .mb(18)
      .px(12)
      .py(10)
      .gap(6)
      .rounded(RADIUS.card)
      .bg(t.raised)
      .child(
        h_flex()
          .gap(10)
          .items_center()
          .child(div().flex_none().text_size(TEXT.label).text_color(t.muted).child(LEVEL.label))
          .child(
            selectButton(
              t,
              "level",
              [icon(this.scope === "repo" ? "branch" : "globe", 14, t.muted), div().flex_1().min_w(0).truncate().child(word)],
              rec,
              (at) => this.openPick(at, "scope", "pick", options, this.scope),
              { bordered: true, width: BTN_W },
            ),
          )
          .child(div().flex_1())
          .when(this.writing !== null, (el) =>
            el.child(div().flex_none().text_size(TEXT.id).text_color(colors.amber).child("saving…")),
          ),
      )
      .child(
        div()
          .text_size(TEXT.label)
          .line_height("17px")
          .text_color(t.dim)
          .child(levelNote(this.scope, repository)),
      );
  }

  /**
   * Shepherdr's row: the title and one line about it on the left, the control at
   * the right, and `below` (a box, say) under both. Where the layer matters it is
   * a small `repo` badge (this repository overrides the value), and in `This repo`
   * a plain Reset beside it; a value nothing in the repo sets shows nothing.
   * `status` is the few words that follow a write ("Saved").
   */
  row(t, { title, about, status = null, control = null, scope = null, below = null }) {
    const mine = scope?.mine === true;
    return v_flex()
      .w_full()
      .gap(8)
      .py(12)
      .border_b(1)
      .border_color(t.border)
      .child(
        h_flex()
          .w_full()
          .flex_wrap()
          .gap(12)
          .items_center()
          .child(
            v_flex()
              .flex_1()
              .min_w(TEXT_MIN_W)
              .gap(3)
              .child(
                h_flex()
                  .gap(6)
                  .items_center()
                  .child(div().text_size(TEXT.body).font_medium().text_color(t.foreground).child(title))
                  .when(mine, (el) => el.child(badge(t, "repo", t.raised, t.muted))),
              )
              .when(Boolean(about), (el) =>
                el.child(div().text_size(TEXT.label).line_height("17px").text_color(t.dim).child(about)),
              ),
          )
          .when(status !== null, (el) =>
            el.child(div().flex_none().text_size(TEXT.id).text_color(t.dim).child(String(status))),
          )
          .when(mine && this.scope === "repo" && scope?.key, (el) =>
            el.child(link(t, `reset-${scope.key}`, RESET, () => this.apply(scope.key, null), this.writing !== null)),
          )
          .when(control !== null, (el) => el.child(h_flex().flex_none().gap(8).items_center().child(control))),
      )
      .when(below !== null, (el) => el.child(below));
  }

  /** A refusal: the service's own sentence, unedited, in the tone it deserves. */
  refusalBlock(t, colors) {
    return v_flex()
      .mb(10)
      .p(8)
      .gap(2)
      .rounded(RADIUS.card)
      .border_1()
      .border_color(colors.red)
      .child(div().text_size(TEXT.label).text_color(colors.red).child(plainRefusal(this.refusal.text, this.roster)));
  }

  /** A page's title, at the top of its body (Shepherdr's `TEXT.title`). */
  title(t, text) {
    return div().pb(6).text_size(TEXT.title).font_semibold().text_color(t.foreground).child(text);
  }

  // -- drawing: Agents -------------------------------------------------------

  /**
   * Agents, in Shepherdr's shape: one compact row a role — its name and one line
   * about it, then a single "<Model> · <Effort>" button that opens the model menu.
   * Workers and reviewers hold a chain of program lines (Add / remove, a gutter
   * that joins them in order); one note at the bottom says how a chain is walked.
   *
   * The roles, their order and their words are the service's answer to
   * `GET /api/settings`; the programs and their models are `GET /api/roster`'s.
   * A refusal is the service's own sentence: a cross-vendor review is refused in
   * words that name both roles and both vendors, and a person needs exactly those.
   */
  agentsPage(t, colors) {
    const list = roles(this.settings, this.roster);
    return [
      this.title(t, "Agents"),
      ...(sameVendorLine(this.roster)
        ? [div().id("same-vendor").pb(8).text_size(TEXT.label).line_height("17px").text_color(t.dim).child(sameVendorLine(this.roster))]
        : []),
      ...list.map((role) => this.roleRow(t, colors, role)),
      this.addRoleRow(t),
      div().id("chain-note").pt(12).text_size(TEXT.label).line_height("17px").text_color(t.dim).child(CHAIN_NOTE),
    ];
  }

  /** The role's button: "Opus 5.5 · Medium ⌄", opening the model menu, in the same frame as a chain's line. */
  modelButton(t, role) {
    const menus = menusOf(this.roster);
    const sel = roleSelection(this.view, role.id);
    const word = this.roster === null ? "Loading…" : selectionLabel(menus, sel, this.roster);
    const disabled = this.roster === null || menus.order.length === 0;
    return h_flex()
      .w(LINE_W)
      .h(36)
      .flex_none()
      .items_center()
      .justify_end()
      // No × here: the ⌄ takes the × glyph's column (its centre, 1 px in), so every role ends at one edge.
      .pr(1)
      .child(
        selectButton(
          t,
          `model-${role.id}`,
          [div().flex_1().min_w(0).truncate().child(disabled && this.roster !== null ? "No program found" : word)],
          this.rec(`model-${role.id}`),
          (at) => this.openModelMenu(at, `role:${role.id}`, roleSelection(this.view, role.id)),
          { disabled, width: BTN_W },
        ),
      );
  }

  /**
   * One of a chain's lines: "Claude Code · Opus 5.5 · Medium ⌄" and, in a slot of
   * its own, a × while there is another line. Every line has the same width and
   * columns (gutter, the button with its ⌄ at its right edge, the × slot), so a
   * long label is cut with an ellipsis and never moves a column.
   */
  lineRow(t, role, lines, at) {
    const menus = menusOf(this.roster);
    const sel = lines[at];
    const disabled = this.roster === null || menus.order.length === 0;
    const id = `line-${role.id}-${at}`;
    const taken = lines.filter((_, i) => i !== at).map((line) => line.agent);
    const blocked = reviewBlocks(this.view, this.roster, role.id, at);
    const blockedModels = reviewModelBlocks(this.view, this.roster, role.id, at);
    return h_flex()
      .w(LINE_W)
      .h(36)
      .flex_none()
      .items_center()
      .justify_end()
      .when(lines.length > 1, (el) => el.child(this.chainGutter(t, role.id, at, lines.length)))
      // A lone line has no × slot: its ⌄ takes the × glyph's column instead (see modelButton).
      .when(lines.length === 1, (el) => el.pr(1))
      .child(
        selectButton(
          t,
          id,
          [div().flex_1().min_w(0).truncate().child(this.roster === null ? "Loading…" : lineLabel(menus, sel, this.roster))],
          this.rec(id),
          (point) => this.openModelMenu(point, `line:${role.id}:${at}`, sel, { taken, blocked, blockedModels }),
          { disabled, width: BTN_W },
        ),
      )
      .when(lines.length > 1, (el) =>
        el.child(
          div()
            .w(X_SLOT)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .child(
              link(t, `remove-${id}`, "×", () => this.setLines(role.id, withLine(lines, at, null)), this.writing !== null),
            ),
        ),
      );
  }

  /**
   * The gutter of a chain of two or more lines: the line's order in a dot, and a
   * rail that joins it to the line before and the line after.
   */
  chainGutter(t, roleId, at, count) {
    const rail = (id, show) =>
      div().id(id).w(2).flex_1().when(show, (el) => el.bg(t.border));
    return v_flex()
      .id(`chain-${roleId}-${at}`)
      .w(GUTTER_W)
      .h(36)
      .flex_none()
      .items_center()
      .child(rail(`chain-up-${roleId}-${at}`, at > 0))
      .child(
        div()
          .w(16)
          .h(16)
          .flex_none()
          .flex()
          .items_center()
          .justify_center()
          .rounded(8)
          .border_1()
          .border_color(at === 0 ? t.accent : t.border)
          .bg(t.raised)
          .text_size(10)
          .text_color(at === 0 ? t.foreground : t.muted)
          .child(String(at + 1)),
      )
      .child(rail(`chain-down-${roleId}-${at}`, at < count - 1));
  }

  /** The role's lines, one picker each, and the "Add New +" that adds another. */
  workerLinesControl(t, role) {
    const lines = workerLines(this.view, role.id);
    const shown = lines.length > 0 ? lines : [{ agent: null, model: null, effort: null, fast: false, perm: null }];
    const more = this.roster !== null && lines.length > 0 && nextLineProgram(this.view, this.roster, role.id) !== null;
    return v_flex()
      .flex_none()
      .w(LINE_W)
      .items_start()
      .children(shown.map((_, at) => this.lineRow(t, role, shown, at)))
      .when(more, (el) =>
        el.child(
          h_flex()
            .id(`add-line-box-${role.id}`)
            .w(LINE_W)
            .h(28)
            .flex_none()
            .items_center()
            .justify_end()
            // The "+" is always in the × glyph's column, which a lone line's ⌄ shares.
            .child(addNew(t, `add-line-${role.id}`, () => this.addLine(role.id), this.writing !== null, X_SLOT)),
        ),
      );
  }

  /** The role's name: the title (click it, or the pencil, to rename) or, while renaming, its field. */
  roleName(t, role) {
    if (this.renaming === role.id) {
      const box = this.boxOf(role.name.key, role.name.value, { placeholder: role.name.fallback });
      return div()
        .w(190)
        .h(26)
        .flex_none()
        .rounded(RADIUS.control)
        .border_1()
        .border_color(t.accent)
        .bg(t.raised)
        .overflow_hidden()
        .child(Input.new(box.state).w_full().px(8).py(2).text_size(TEXT.body));
    }
    return h_flex()
      .id(`rename-${role.id}`)
      .gap(6)
      .items_center()
      .rounded(RADIUS.control)
      .cursor_pointer()
      .hover((style) => style.bg(t.hover))
      .on_click((_e, cx) => {
        cx.stop_propagation();
        this.startRename(role);
        cx.notify();
      })
      .child(div().text_size(TEXT.body).font_medium().text_color(t.foreground).child(role.title))
      .child(icon("square-pen", 12, t.dim));
  }

  /** One role. */
  roleRow(t, colors, role) {
    const other = role.id === "reviewer" ? otherCli(this.view, this.roster) : null;
    const mine = repoKeysOf(this.settings, role.id).length > 0;
    const state = this.restarting;
    // Only the coordinator's row, and only once its choice changed (or while a restart it asked for shows its answer).
    const notice =
      role.kind === "coordinator" &&
      (this.coordRunning || typeof state === "string");
    return v_flex()
      .w_full()
      .gap(6)
      .py(12)
      .border_b(1)
      .border_color(t.border)
      .child(
        h_flex()
          .w_full()
          .flex_wrap()
          .gap(12)
          .items_center()
          .child(
            v_flex()
              .flex_1()
              .min_w(TEXT_MIN_W)
              .gap(3)
              .child(
                h_flex()
                  .gap(6)
                  .items_center()
                  .child(this.roleName(t, role))
                  .when(role.readonly, (el) =>
                    el.child(div().flex_none().text_size(TEXT.id).text_color(t.dim).child("reads only")),
                  )
                  .when(role.custom, (el) => el.child(badge(t, "custom", t.raised, t.muted)))
                  .when(mine, (el) => el.child(badge(t, "repo", t.raised, t.muted))),
              )
              .when(role.about !== "", (el) =>
                el.child(div().text_size(TEXT.label).line_height("17px").text_color(t.dim).child(role.about)),
              )
              .when(this.scope !== "repo" && repoNote(this.settings, this.roster, role.id, role.title) !== null, (el) =>
                el.child(
                  div()
                    .id(`repo-note-${role.id}`)
                    .text_size(TEXT.label)
                    .line_height("17px")
                    .text_color(t.muted)
                    .child(repoNote(this.settings, this.roster, role.id, role.title)),
                ),
              )
          )
          .child(
            h_flex()
              .flex_wrap()
              .min_w(0)
              .gap(8)
              .items_center()
              .when(mine && this.scope === "repo", (el) =>
                el.child(link(t, `reset-${role.id}`, RESET, () => this.resetRole(role), this.writing !== null)),
              )
              .when(other !== null, (el) =>
                el.child(button(t, `other-${role.id}`, "Use other CLI", { kind: "plain", onClick: () => this.useOtherCli(role, other) })),
              )
              .when(role.custom, (el) =>
                el.child(button(t, `remove-${role.id}`, "Remove", { kind: "plain", disabled: this.writing !== null, onClick: () => this.removeRole(role) })),
              )
              // The lines come last: a button beside them sits to their left, so the ⌄ column never moves.
              .child(hasLines(role.id) ? this.workerLinesControl(t, role) : this.modelButton(t, role)),
          ),
      )
      .when(notice, (el) => el.child(this.restartLine(t, colors, state)));
  }

  /**
   * The coordinator keeps running the program it started with: this one line shows
   * only after its program, model, effort, speed or access changed here, and says
   * so with the one button that restarts it in the same tab and chat.
   */
  restartLine(t, colors, state) {
    const word =
      state === "working"
        ? "Restarting…"
        : state === "done"
          ? "Restarted"
          : typeof state === "string" && state.startsWith("failed:")
            ? state.slice(7)
            : restartNotice({ changed: this.coordChanged, running: this.coordRunning })
              ? "Applies when the coordinator next starts."
              : "";
    const failed = typeof state === "string" && state.startsWith("failed:");
    return h_flex()
      .id("restart-notice")
      .w_full()
      .flex_wrap()
      .gap(8)
      .items_center()
      .when(word !== "", (el) =>
        el.child(div().min_w(0).text_size(TEXT.label).text_color(failed ? colors.red : t.dim).child(word)),
      )
      .when(state !== "working" && state !== "done", (el) =>
        el.child(link(t, "restart-coordinator", "Restart the coordinator now", () => this.restartCoordinator())),
      );
  }

  /** Restarts the coordinator through the service, and says how it went. */
  async restartCoordinator() {
    if (this.restarting === "working" || !(await this.needClient())) return;
    this.restarting = "working";
    this.cx.notify();
    try {
      await this.client.restartCoordinator();
      this.restarting = "done";
      this.coordChanged = false;
    } catch (err) {
      this.restarting = `failed:${reason(err)}`;
    }
    this.cx.notify();
    this.cx.timer.after(SAVED_MS * 2, (next) => {
      if (this.restarting === "done") this.restarting = null;
      next.notify();
    });
  }

  /** "Use other CLI": the reviewer runs the program of another vendor than the worker's. */
  useOtherCli(role, program) {
    const before = roleSelection(this.view, role.id);
    const after = { agent: program, model: null, effort: null, fast: false, perm: null };
    this.applySelection(role.id, before, after);
  }

  /** One role choice in the shown scope; a pair this scope cannot hold is said, not stored. */
  applySelection(roleId, before, after) {
    const { writes, blocked } = planRoleWrites(this.view, roleId, before, after, forRepo(this.scope) ? "repo" : "you", this.roster);
    if (blocked) {
      this.refusal = { key: `roles.${roleId}.agent`, text: blocked };
      this.cx.notify();
      return;
    }
    if (writes.length > 0) this.applyBatch(writes);
  }

  /** The one row that makes a new role. */
  addRoleRow(t) {
    if (this.newRole === null) {
      return h_flex()
        .h(SPACE.row)
        .flex_none()
        .py(8)
        .items_center()
        .child(
          link(t, "add-role", "Add a role", () => {
            this.newRole = InputState.new({ placeholder: "role id, e.g. docs", value: "" });
            this.cx.notify();
          }),
        );
    }
    return h_flex()
      .h(H.lg)
      .flex_none()
      .py(8)
      .gap(8)
      .items_center()
      .child(div().flex_1().min_w(0).child(Input.new(this.newRole)))
      .child(link(t, "add", "Add", () => this.addRole(), this.writing !== null))
      .child(
        link(
          t,
          "cancel-add",
          "Cancel",
          () => {
            this.newRole = null;
            this.cx.notify();
          },
          false,
        ),
      );
  }

  // -- drawing: Look ---------------------------------------------------------

  /**
   * Look: the layout's own options (Pane gaps, Space marks, Sidebar button,
   * Helpers), the same four Herdr's Settings › Look shows. It needs no service:
   * the values are `layoutOptions()` and a pick writes the same settings.json
   * entry Herdr's page writes, so both agree and the window changes at once.
   */
  lookBody(t) {
    const rows = lookRows(layoutTree()?.options, layoutOptions());
    return v_flex()
      .flex_1()
      .min_w(PAGE_MIN_W)
      .min_h(0)
      .overflow_y_scrollbar()
      .child(
        div()
          .px(28)
          .py(22)
          .child(this.title(t, "Look"))
          .children(rows.map((row) => this.lookRow(t, row)))
          .child(this.soundsRow(t))
          .child(
            div()
              .id("look-note")
              .pt(12)
              .text_size(TEXT.label)
              .line_height("17px")
              .text_color(t.dim)
              .child(LOOK_NOTE),
          )
          .when(this.lookFailure !== null, (el) =>
            el.child(div().pt(8).text_size(TEXT.label).text_color(t.dim).child(this.lookFailure)),
          ),
      );
  }

  /**
   * The Sounds row: shprd's own `sounds.enabled` (a setting of the person's, written to
   * their layer whatever level another page was left on), with a Play button for each
   * sound. It is read from the service, so it shows once the service answers.
   */
  soundsRow(t) {
    const view = soundsRow(this.settings, herdrSettings());
    const play = (sound) => button(t, `sounds-play-${sound}`, sound === "done" ? "Play done" : "Play needs you", {
      onClick: () => playSound(sound === "done" ? "done" : "blocked"),
    });
    return this.row(t, {
      title: "Sounds",
      about: SOUNDS_ABOUT,
      control: h_flex()
        .gap(8)
        .items_center()
        .child(play("done"))
        .child(play("blocked"))
        .child(
          this.settings === null
            ? div().id("sounds-wait").text_size(TEXT.label).text_color(t.dim).child("Waiting for the service")
            : toggleSwitch(t, "sounds.enabled", view.on, (on) => this.applyBatch([{ key: "sounds.enabled", value: on }], "you")),
        ),
      below: view.herdrOn
        ? null
        : div().id("sounds-herdr-off").pt(4).text_size(TEXT.label).text_color(t.dim).child(SOUNDS_HERDR_OFF),
      status: null,
    });
  }

  /** One Look option: a segmented control over its choices (a yes or no is On and Off). */
  lookRow(t, row) {
    const choices = row.control === "switch" ? [[true, "On"], [false, "Off"]] : row.choices;
    return this.row(t, {
      title: row.title,
      about: row.about,
      control: segmented(t, `look-${row.key}`, choices, row.value, (choice) => this.setLook(row.key, choice)),
    });
  }

  /** Writes one option; the window re-reads `layoutOptions()` as it redraws. */
  setLook(key, value) {
    const name = typeof shared("layout") === "string" ? shared("layout") : "main";
    const io = { path: `${appHome()}/settings.json`, read: readTextFile, write: writeTextFile };
    this.lookFailure = null;
    setLayoutOption(io, name, key, value)
      .catch((err) => {
        this.lookFailure = `Could not save: ${err?.message ?? err}`;
      })
      .finally(() => this.cx.notify());
  }

  // -- drawing: Tasks --------------------------------------------------------

  /**
   * Tasks: the workflow keys the settings API exposes, one row each, written
   * where they are made — a segment picked, a switch flipped, a step taken — and
   * the two notes in a box under their row, saved a moment after typing stops.
   */
  tasksPage(t) {
    const rows = workflowRows(this.settings);
    return [this.title(t, "Tasks"), ...this.ghRow(t), ...rows.map((row) => this.workflowRow(t, row))];
  }

  /** One workflow row, with the control its kind asks for. */
  workflowRow(t, row) {
    const scope = { key: row.key, layer: row.layer, mine: row.source === "repo_entry" };
    if (row.control === "segmented") {
      const options = row.choices.map(([value, word]) => ({ id: String(value), label: word }));
      const shown = row.choices.find(([value]) => value === row.value)?.[1] ?? row.display;
      return this.row(t, {
        title: row.title,
        about: row.about,
        control: selectButton(
          t,
          `wf-${row.key}`,
          [div().flex_1().min_w(0).truncate().child(shown)],
          this.rec(`wf-${row.key}`),
          (at) => this.openPick(at, `wf:${row.key}`, "choice", options, String(row.value)),
          { bordered: true, disabled: this.writing !== null, width: BTN_W },
        ),
        scope,
      });
    }
    if (row.control === "switch") {
      return this.row(t, {
        title: row.title,
        about: row.about,
        control: toggleSwitch(t, row.key, row.value === true, (on) => this.apply(row.key, on)),
        scope,
      });
    }
    if (row.control === "stepper") {
      return this.row(t, {
        title: row.title,
        about: row.about,
        control: this.stepper(t, row),
        scope,
      });
    }
    const box = this.boxOf(row.key, row.value, { rows: row.kind === "notes" ? 3 : 1 });
    const justSaved = Date.now() - box.savedAt < SAVED_MS;
    return this.row(t, {
      title: row.title,
      about: row.about,
      status: justSaved ? "Saved" : null,
      scope,
      below: v_flex()
        .w_full()
        .rounded(RADIUS.control)
        .border_1()
        .border_color(this.focusKey === row.key ? t.accent : t.border)
        .bg(t.raised)
        .overflow_hidden()
        .child(
          row.kind === "notes"
            ? Textarea.new(box.state).w_full().px(10).py(8)
            : Input.new(box.state).w_full().px(10).py(6),
        ),
    });
  }

  /**
   * A number's two buttons and its value, inside the row's own bounds: one
   * compact bordered pill (Shepherdr-sized), the number centred between the two.
   */
  stepper(t, row) {
    const button = (id, glyph, by) =>
      div()
        .id(`${row.key}-${id}`)
        .w(24)
        .h_full()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_size(TEXT.body)
        .text_color(t.muted)
        .hover((style) => style.bg(t.hover).text_color(t.foreground))
        .on_click(press(() => this.step(row, by)))
        .child(glyph);
    return h_flex()
      .h(26)
      .flex_none()
      .items_center()
      .rounded(RADIUS.control)
      .border_1()
      .border_color(t.border)
      .bg(t.background)
      .overflow_hidden()
      .child(button("minus", "−", -1))
      .child(
        div()
          .min_w(32)
          .h_full()
          .px(4)
          .flex_none()
          .flex()
          .items_center()
          .justify_center()
          .text_size(TEXT.label)
          .text_color(t.foreground)
          .whitespace_nowrap()
          .child(row.value === 0 && row.zero !== undefined ? row.zero : String(row.value ?? row.min ?? 0)),
      )
      .child(button("plus", "+", 1));
  }

  // -- drawing: Remote -------------------------------------------------------

  /** Remote: the tunnel, the devices signed in, and a note on the link. */
  remotePage(t, colors) {
    return [
      this.title(t, "Remote"),
      this.tunnelSection(t, colors),
      this.passwordSection(t, colors),
      this.sessionsSection(t, colors),
      div()
        .id("remote-note")
        .pt(12)
        .text_size(TEXT.label)
        .line_height("17px")
        .text_color(t.dim)
        .child("Anyone with the link can reach shprd, so the link stays hidden until you choose to show it."),
    ];
  }

  /** A section's heading inside Remote. */
  heading(t, text) {
    return div().pt(14).pb(2).text_size(TEXT.body).font_semibold().text_color(t.foreground).child(text);
  }

  /** What a section says while it has no data: reading, not available, or the failure (in the red box Agents uses). */
  remoteNote(t, colors, read, what) {
    if (read === null) return note(t, `Reading ${what}…`);
    if (read.unavailable) return note(t, `${what[0].toUpperCase()}${what.slice(1)} are not available on this service.`);
    if (read.error) {
      return v_flex()
        .mb(10)
        .p(8)
        .rounded(RADIUS.card)
        .border_1()
        .border_color(colors.red)
        .child(div().text_size(TEXT.label).text_color(colors.red).child(read.error));
    }
    return null;
  }

  /**
   * The tunnel: the heading row holds the state pill and the one action; while on,
   * the link sits in its own card (masked link, Reveal, Copy, Show QR) with the QR
   * opening inside it; one dim line says what carries it and since when.
   */
  tunnelSection(t, colors) {
    const read = this.tunnelRead;
    const missing = this.remoteNote(t, colors, read, "the tunnel");
    if (missing) return v_flex().w_full().children([this.heading(t, "Tunnel"), missing]);
    const view = tunnelView(read.data, this.provider, { busy: this.remoteBusy, stale: this.tunnelStale });
    const tones = { off: t.dim, busy: t.muted, on: colors.green, failed: colors.red, stale: colors.amber };
    const hue = tones[view.pill.tone];
    const mark =
      view.pill.tone === "busy"
        ? icon("spinner", 12, hue).spin(1000)
        : div().w(7).h(7).flex_none().rounded(4).bg(hue);
    const pill = h_flex()
      .id("tunnel-pill")
      .gap(6)
      .items_center()
      .px(8)
      .h(H.xs)
      .rounded(RADIUS.control)
      .bg(t.raised)
      .text_size(TEXT.label)
      .text_color(hue)
      .child(mark)
      .child(div().whitespace_nowrap().child(view.pill.word));
    const action = view.action
      ? button(t, `tunnel-${view.action.kind}`, view.action.label, {
          disabled: view.action.disabled,
          onClick: () => this.tunnelCall(view.action.kind),
        })
      : link(t, "tunnel-check", "Check again", () => this.readRemote());
    const blocks = [
      // The heading's own top padding would push only the label down; the row carries it so the
      // label, the pill and the button share one centre line.
      h_flex()
        .w_full()
        .gap(12)
        .pt(14)
        .pb(2)
        .items_center()
        .child(
          div()
            .flex_none()
            .text_size(TEXT.body)
            .font_semibold()
            .text_color(t.foreground)
            .child("Tunnel"),
        )
        .child(pill)
        .child(div().flex_1().min_w(0))
        .child(action),
    ];
    if (view.wait) blocks.push(note(t, view.wait));
    if (view.state === "failed" && view.why) blocks.push(this.failureBox(t, colors, view.why));
    if (view.card) blocks.push(this.linkCard(t, colors, view));
    if (view.card && view.versionLine) {
      blocks.push(div().px(12).py(4).text_size(TEXT.id).text_color(t.dim).child(view.versionLine));
    }
    if (view.tailnetUser) blocks.push(note(t, `Signed in through Tailscale as ${view.tailnetUser}.`));
    if (!view.on && view.state !== "starting") {
      const options = view.providers.map((entry) => ({ id: entry.id, label: entry.word }));
      const shown = view.providers.find((entry) => entry.id === view.provider)?.word ?? "Choose";
      blocks.push(
        this.row(t, {
          title: "Provider",
          about: "What carries the tunnel.",
          control: selectButton(
            t,
            "provider",
            [div().flex_1().min_w(0).truncate().child(shown)],
            this.rec("provider"),
            (at) => this.openPick(at, "provider", "provider", options, view.provider),
            { bordered: true, width: BTN_W },
          ),
        }),
      );
      if (view.note) blocks.push(note(t, view.note));
    }
    return v_flex().w_full().children(blocks);
  }

  /** The service's sentence about a failed tunnel, in the red box. */
  failureBox(t, colors, text) {
    return v_flex()
      .id("tunnel-failure")
      .mx(12)
      .my(6)
      .p(8)
      .rounded(RADIUS.card)
      .border_1()
      .border_color(colors.red)
      .child(div().text_size(TEXT.label).line_height("17px").text_color(colors.red).child(text));
  }

  /** The link's own card: the link, Reveal, Copy, Show QR, the warning, and the QR when it is open. */
  linkCard(t, colors, view) {
    const off = view.dimmed;
    const shown = view.link ?? "";
    const qr = this.qrOpen && !off ? qrBoxes(view.qr) : null;
    const card = v_flex()
      .id("tunnel-card")
      .w_full()
      .gap(8)
      .p(12)
      .mt(6)
      .rounded(RADIUS.card)
      .border_1()
      .border_color(t.border)
      .when(off, (el) => el.opacity(0.5))
      .child(
        h_flex()
          .gap(10)
          .items_center()
          .child(
            div()
              .id("tunnel-link")
              .flex_1()
              .min_w(0)
              .truncate()
              .font_family("JetBrains Mono")
              .text_size(TEXT.id)
              .text_color(t.muted)
              .child(this.revealed && !off ? shown : maskLink(shown)),
          )
          .child(
            iconButton(t, "tunnel-reveal", this.revealed ? "eye-off" : "eye", this.revealed ? "Hide" : "Reveal", {
              disabled: off,
              onClick: () => {
                this.linkChanged = false;
                this.revealed = !this.revealed;
                this.cx.notify();
              },
            }),
          )
          .child(
            iconButton(t, "tunnel-copy", this.copied ? "check" : "copy", this.copied ? "Copied" : "Copy", {
              disabled: off || !shown,
              onClick: (_event, cx) => this.copyLink(shown, cx),
            }),
          )
          .child(
            iconButton(t, "tunnel-qr", this.qrOpen ? "qr-code-off" : "qr-code", this.qrOpen ? "Hide QR" : "Show QR", {
              disabled: off || !view.qr,
              onClick: () => {
                if (this.qrOpen) this.hideQr();
                else this.showQr();
                this.cx.notify();
              },
            }),
          ),
      );
    if (qr) card.child(this.qrTile(t, qr));
    card.child(
      div()
        .text_size(TEXT.id)
        .line_height("16px")
        .text_color(t.dim)
        .child(
          this.linkChanged
            ? "The link changed. Show it again."
            : "Anyone with this link reaches the login page. Share it only with yourself.",
        ),
    );
    if (view.noPassword) {
      card.child(
        div()
          .id("tunnel-no-password")
          .text_size(TEXT.id)
          .line_height("16px")
          .text_color(colors.amber)
          .child("No login password is set, so nobody can sign in through this link yet. Set one in Login password below."),
      );
    }
    return card;
  }

  /** The QR: a white tile of boxes (the link never touches a file), and what to do with it. */
  qrTile(t, qr) {
    const side = 200;
    const scale = side / qr.size;
    const tile = div().id("tunnel-qr-tile").relative().w(side).h(side).flex_none().bg("#ffffff").rounded(4);
    for (const r of qr.rects) {
      tile.child(div().absolute().left(r.x * scale).top(r.y * scale).w(r.w * scale).h(r.h * scale).bg("#000000"));
    }
    return v_flex()
      .gap(8)
      .child(tile)
      .child(
        div()
          .text_size(TEXT.id)
          .line_height("16px")
          .text_color(t.dim)
          .child("Scan with your phone's camera. Anyone who sees this code can reach the login page."),
      );
  }

  /**
   * The Login password: the one password the web app signs in with, and the one
   * that lets Accept and Override through in this desktop. Typed only here, in
   * masked boxes: the new one twice to set, once to enter it on a machine that has
   * no user key yet, the current one to change or clear. The Accept popup never
   * asks for it.
   */
  passwordSection(t, colors) {
    const read = this.passwordRead ?? null;
    const missing = this.remoteNote(t, colors, read, "the login password");
    const blocks = [this.heading(t, "Login password")];
    if (missing) return v_flex().w_full().children([...blocks, missing]);
    if (read.data.unreadable === true) {
      // Neither set nor unset: no boxes (a set could never succeed), and the path as
      // wrapped text so it never runs off the row.
      return v_flex()
        .w_full()
        .children([
          ...blocks,
          this.row(t, {
            title: "The password file could not be read",
            about: `Fix or remove ${read.data.path ?? "the file"} to set a password again.`,
            status: null,
          }),
        ]);
    }
    if (!this.canMask) {
      return v_flex()
        .w_full()
        .children([
          ...blocks,
          note(t, "This version of Herdr cannot hide what is typed, so the password boxes are not shown. Use `shprd web password set` in a terminal."),
        ]);
    }
    const set = read.data.set === true;
    // Set, but the user key is not written here (another machine set it, or it was removed).
    const enter = set && read.data.key !== true;
    const busy = this.remoteBusy !== null;
    const box = (name, label) =>
      v_flex()
        .gap(3)
        .child(div().text_size(TEXT.label).text_color(t.dim).child(label))
        .child(
          Input.new(this.pwBox(name))
            .w_full()
            .h(28)
            .px(8)
            .rounded(RADIUS.control)
            .border_1()
            .border_color(t.input)
            .bg(t.background)
            .text_size(TEXT.body)
            .text_color(t.foreground),
        );
    const said = () =>
      div()
        .text_size(TEXT.label)
        .text_color(this.refusal?.key === "password" ? colors.red : t.dim)
        .child(this.refusal?.key === "password" ? this.refusal.text : (this.passwordSaid ?? ""));
    if (enter) {
      blocks.push(
        this.row(t, {
          title: "Enter it once",
          about: "Type it once here and Accept and Override go straight through in this desktop from then on, restarts included.",
          status: passwordWord(read),
          below: v_flex()
            .gap(8)
            .child(box("unlock", "Login password"))
            .child(
              h_flex()
                .gap(8)
                .items_center()
                .child(
                  button(t, "password-unlock", this.remoteBusy === "password" ? "Checking…" : "Enter", {
                    disabled: busy,
                    onClick: () => this.passwordCall("unlock"),
                  }),
                )
                .child(said()),
            ),
        }),
      );
    }
    blocks.push(
      this.row(t, {
        title: set ? "Change or clear" : "Set one",
        about: set
          ? "The web app signs in with it too. Type the current one to change or clear it."
          : "Accept and Override in this desktop need it, and the web app signs in with it. Set it once; it is kept.",
        status: enter ? null : passwordWord(read),
        below: v_flex()
          .gap(8)
          .when(set, (el) => el.child(box("current", "Current password")))
          .child(box("next", "New password"))
          .child(box("again", "Type it again"))
          .child(
            h_flex()
              .gap(8)
              .items_center()
              .child(
                button(t, "password-save", this.remoteBusy === "password" ? "Saving…" : set ? "Change" : "Set", {
                  disabled: busy,
                  onClick: () => this.passwordCall("set"),
                }),
              )
              .when(set, (el) =>
                el.child(button(t, "password-clear", "Clear", { disabled: busy, onClick: () => this.passwordCall("clear") })),
              )
              .when(!enter, (el) => el.child(said())),
          ),
      }),
    );
    return v_flex().w_full().children(blocks);
  }

  /** The devices signed in: a row each with Sign out, an empty state, and Log out all. */
  sessionsSection(t, colors) {
    const read = this.sessionRead;
    const missing = this.remoteNote(t, colors, read, "the signed-in devices");
    const blocks = [this.heading(t, "Signed-in devices")];
    if (missing) return v_flex().w_full().children([...blocks, missing]);
    const rows = sessionRows(read.data);
    if (rows.length === 0) {
      blocks.push(note(t, "No devices yet. A phone or computer shows up here once it has logged in."));
    }
    for (const entry of rows) {
      blocks.push(
        this.row(t, {
          title: h_flex()
            .gap(6)
            .items_center()
            .child(entry.label)
            .when(entry.here, (el) => el.child(badge(t, "this device", t.raised, t.muted)))
            .when(entry.remembered, (el) => el.child(badge(t, "remembered", t.raised, t.muted))),
          about: `${entry.seen[0].toUpperCase()}${entry.seen.slice(1)}`,
          control: button(t, `revoke-${entry.id}`, this.remoteBusy === entry.id ? "Signing out…" : entry.here ? "Sign out" : "Sign out device", {
            disabled: this.remoteBusy !== null,
            onClick: () => this.revokeSession(entry.id),
          }),
        }),
      );
    }
    if (rows.length > 0) {
      blocks.push(
        this.row(t, {
          title: "Log out all",
          about: "Sign every device out, this one included.",
          control: button(t, "logout-all", this.remoteBusy === "logout" ? "Logging out…" : "Log out all", {
            disabled: this.remoteBusy !== null,
            onClick: () => this.logoutAll(),
          }),
        }),
      );
    }
    return v_flex().w_full().children(blocks);
  }

  // -- drawing: Prompts ------------------------------------------------------

  /** Prompts: the list of templates, or the one being edited. */
  promptsPage(t, colors) {
    if (this.prompt !== null) return [this.promptEditor(t, colors)];
    const rows = promptRows(this.prompts);
    if (rows.length === 0) {
      return [this.title(t, "Prompts"), note(t, this.prompts === null ? "Loading prompts…" : "No prompts yet.")];
    }
    return [
      this.title(t, "Prompts"),
      note(t, "What each agent is told before it starts. Edit any of them: an edit is kept."),
      ...rows.map((row) => this.promptRow(t, colors, row)),
    ];
  }

  /** One prompt in the list: its name, a state tag (Default / Edited), what it is for, and Edit. */
  promptRow(t, colors, row) {
    const tag = row.problem !== null ? colors.red : row.edited ? colors.amber : t.dim;
    return h_flex()
      .id(`prompt-${row.id}`)
      .w_full()
      .flex_none()
      .flex_wrap()
      .py(12)
      .gap(16)
      .items_center()
      .border_b(1)
      .border_color(t.border)
      .child(
        v_flex()
          .flex_1()
          .min_w(TEXT_MIN_W)
          .gap(3)
          .child(
            h_flex()
              .gap(8)
              .items_center()
              .child(div().text_size(TEXT.body).font_medium().text_color(t.foreground).child(row.name))
              .child(
                div()
                  .flex_none()
                  .px(7)
                  .rounded(999)
                  .border_1()
                  .border_color(tag)
                  .text_size(TEXT.id)
                  .text_color(tag)
                  .child(row.word),
              ),
          )
          .child(div().text_size(TEXT.label).line_height("17px").text_color(t.dim).child(row.problem ?? row.about)),
      )
      .child(button(t, `edit-prompt-${row.id}`, "Edit", { onClick: () => this.openPrompt(row) }));
  }

  /**
   * The editor: what the file is, its words in a box that saves itself, and the
   * one way back to the default words.
   *
   * There is no Save button, as on every page of Shepherdr's settings: the words
   * are written a moment after typing stops, when the box loses the keyboard, and
   * when the window closes. Reset is not an edit — it asks the service to put the
   * default words back (`DELETE /api/prompts/:id`).
   */
  promptEditor(t, colors) {
    const prompt = this.prompt;
    const writing = this.writing === `prompts.${prompt.id}`;
    const justSaved = Date.now() - this.promptSavedAt < SAVED_MS;
    return v_flex()
      .w_full()
      .gap(8)
      .pb(10)
      .child(
        h_flex()
          .gap(8)
          .items_center()
          .child(link(t, "prompt-back", "‹ Prompts", () => this.leavePrompt()))
          .child(div().flex_1())
          .when(writing || justSaved, (el) =>
            el.child(
              div()
                .flex_none()
                .text_size(TEXT.id)
                .text_color(writing ? colors.amber : colors.green)
                .child(writing ? "saving…" : "Saved"),
            ),
          )
      )
      .child(
        h_flex()
          .gap(10)
          .items_center()
          .child(this.title(t, promptName(prompt.id)))
          .child(
            div()
              .flex_none()
              .px(7)
              .rounded(999)
              .border_1()
              .border_color(prompt.state === "edited" ? colors.amber : t.dim)
              .text_size(TEXT.id)
              .text_color(prompt.state === "edited" ? colors.amber : t.dim)
              .child(prompt.state === "edited" ? "Edited" : "Default"),
          ),
      )
      .child(div().text_size(TEXT.id).text_color(t.dim).child(promptLine(prompt)))
      .child(div().min_w(0).truncate().font_family("JetBrains Mono").text_size(TEXT.id).text_color(t.dim).child(prompt.path))
      .child(
        v_flex()
          .h(420)
          .flex_none()
          .w_full()
          .rounded(RADIUS.control)
          .border_1()
          .border_color(t.border)
          .bg(t.raised)
          .overflow_hidden()
          .child(Textarea.new(this.editor).w_full().h_full().px(10).py(8)),
      )
      .child(
        h_flex()
          .h(H.lg)
          .gap(6)
          .items_center()
          .child(link(t, "prompt-reset", "Reset to default", () => this.resetPrompt(), writing)),
      );
  }
}
