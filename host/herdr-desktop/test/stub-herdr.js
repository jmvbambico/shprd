// The `herdr` module, stubbed for a unit test: the few functions `lib/` imports
// (`home`, `readTextFile`, `watchFolder`, `exec`), answering from a table a test
// fills.
//
// A Herdr mod imports `herdr` and nothing else of the app's; the unit test runs
// under node (or bun), so `test/hooks.mjs` points that one specifier here and
// every other import stays the real file.

/** The home `home()` answers; a test sets it. */
export let HOME = "/tmp/shprd-test-home";

/** The files `readTextFile` answers with: path to text, or a function of it. */
export const FILES = new Map();

/** Which paths were read, in order, so a test can prove a look happened. */
export const READS = [];

/** What `readTextFile` does for a path with nothing in [`FILES`]. */
export let MISSING = null;

export function home() {
  return HOME;
}

/** The app's own folder, as `appHome()` answers it. */
export function appHome() {
  return HOME;
}

export async function readTextFile(path) {
  READS.push(path);
  const entry = FILES.get(path);
  if (typeof entry === "function") return entry(path);
  return entry ?? MISSING;
}

/** What `writeTextFile` was given, in order: `{ path, text, expected }`. */
export const WRITTEN = [];

/** Stands in for `writeTextFile`: compare-and-swap against [`FILES`], as Herdr does. */
export async function writeTextFile(path, text, expected) {
  const now = FILES.get(path) ?? null;
  if (now !== expected) throw new Error("settings.json changed since it was read");
  WRITTEN.push({ path, text, expected });
  FILES.set(path, text);
  return null;
}

/** Sets the home the next `home()` call answers. */
export function setHome(dir) {
  HOME = dir;
}

/** Sets one file's content (or a function of the path). */
export function putFile(path, text) {
  FILES.set(path, text);
}

/** Forgets every file and every read. */
export function reset() {
  HOME = "/tmp/shprd-test-home";
  FILES.clear();
  WRITTEN.length = 0;
  READS.length = 0;
  MISSING = null;
  WATCH = async () => [];
  RUN = async () => ({ code: 0, stdout: "", stderr: "" });
  HC = async () => ({ code: 0, stdout: "", stderr: "" });
  HC_CALLS.length = 0;
  SPACES = [];
  RUNS.length = 0;
  KNOWN = [];
  AGENTS = [];
  SETTINGS = {};
  PLAYED.length = 0;
  WINDOW_ACTIVE = true;
  OVERLAYS.length = 0;
  CLOSED.length = 0;
  SHARED.clear();
  PROPS = {};
  LAYOUT = null;
  LAYOUT_OPTIONS = {};
  OVERLAYS.length = 0;
  CLOSED.length = 0;
}

/** What `exec` answers; a test replaces it. */
export let RUN = async () => ({ code: 0, stdout: "", stderr: "" });

/** Sets what `exec` answers next. */
export function setExec(next) {
  RUN = next;
}

export async function exec(command, args, options) {
  return RUN(command, args, options);
}

/** The folder watcher, stubbed: a test supplies what it answers. */
export let WATCH = async () => [];

/** Sets what `watchFolder` answers next; its argument is ignored. */
export function setWatch(next) {
  WATCH = next;
}

export async function watchFolder(dir) {
  return WATCH(dir);
}

/** What `hc` answers; a test replaces it and can read the calls it got. */
export let HC = async () => ({ code: 0, stdout: "", stderr: "" });

/** Every `hc` call, in order. */
export const HC_CALLS = [];

/** Sets what `hc` answers next. */
export function setHc(next) {
  HC = next;
}

export async function hc(args) {
  HC_CALLS.push(args);
  return HC(args);
}

/** What `props()` answers; a test sets it. */
export let PROPS = {};

/** Sets what `props()` answers next: the layout's own props for a copy. */
export function setProps(next) {
  PROPS = next ?? {};
}

export function props() {
  return PROPS;
}

/** Herdr's live space list; a test sets it. */
export let SPACES = [];

/** Sets what `spaces()` answers. */
export function setSpaces(next) {
  SPACES = next;
}

export function spaces() {
  return SPACES;
}

/** Herdr's live pane and terminal lists; a test sets them. */
export let PANES = [];
export let TERMINALS = [];

/** Sets what `panes()` answers. */
export function setPanes(next) {
  PANES = next;
}

/** Sets what `terminals()` answers. */
export function setTerminals(next) {
  TERMINALS = next;
}

export function panes() {
  return PANES;
}

export function terminals() {
  return TERMINALS;
}

/** Herdr's layout tree, as `layout()` answers it; a test sets it. */
export let LAYOUT = null;

/** Sets the tree `layout()` answers: sizes, stacks and ids, as the layout file has them. */
export function setLayout(next) {
  LAYOUT = next;
}

export function layout() {
  return LAYOUT;
}

/** The layout's Look options, as `layoutOptions()` answers; a test sets it. */
export let LAYOUT_OPTIONS = {};

/** Sets what `layoutOptions()` answers. */
export function setLayoutOptions(next) {
  LAYOUT_OPTIONS = next;
}

export function layoutOptions() {
  return LAYOUT_OPTIONS;
}

/** Every overlay a mod opened, in order: what `openOverlay` was given. */
export const OVERLAYS = [];

/** The overlays closed, in order: their ids. */
export const CLOSED = [];

/** Ids the next `openOverlay` calls answer with, so a test can name one. */
let overlaySeq = 0;

/**
 * `openOverlay`: records the spec and answers an id, as the app does.
 *
 * The props a mod opens itself with are what the app hands the new copy, so the
 * overlay id is added to them here too — a popup reads `props().overlay` to close
 * itself.
 */
export function openOverlay(spec) {
  overlaySeq += 1;
  const id = `overlay-${overlaySeq}`;
  OVERLAYS.push({ id, ...spec, props: { ...(spec?.props ?? {}), overlay: id } });
  return id;
}

/** `closeOverlay`: records the id and answers null, as the app does. */
export function closeOverlay(id) {
  CLOSED.push(id);
  return null;
}

/** Runs an app command; a test can read what was asked for. */
export const RUNS = [];

export function run(name, args) {
  RUNS.push({ name, args });
  return null;
}

/** The shared key/value space, as `shared(k)` and `setShared(k, v)` see it. */
export const SHARED = new Map();

/** What `shared(key)` answers: the value last set, or null. */
export function shared(key) {
  return SHARED.has(key) ? SHARED.get(key) : null;
}

/** Sets one shared key, as a click in another mod would. */
export function setShared(key, value) {
  SHARED.set(key, value);
  return value;
}

/**
 * `nextCommand()`: the app's command queue for a focusable mod.
 *
 * A mod awaits it in a loop, so a test that never presses a command must leave
 * it waiting rather than resolving: a resolved `null` would spin the loop.
 */
export function nextCommand() {
  return new Promise(() => {});
}

/** The theme colours the footer draws with: one per name it uses. */
export function theme() {
  return {
    foreground: "#eeeeee",
    muted: "#999999",
    dim: "#777777",
    border: "#333333",
    raised: "#222222",
    hover: "#2a2a2a",
    done: "#3dd68c",
    working: "#f5b544",
    blocked: "#ff6369",
    accent: "#5b8def",
    chrome: "#1e1e1e",
    popover: "#252525",
    selected: "#333333",
    solid: "#eeeeee",
    solid_foreground: "#111111",
  };
}

/** The agents Herdr knows, as `knownAgents()` answers: a test sets them. */
export let KNOWN = [];
export function setKnown(next) {
  KNOWN = next;
}
export async function knownAgents() {
  return KNOWN;
}

/** What `focused()` answers (`{ agent }` is the agent the Terminal block shows); a test sets it. */
export let FOCUSED = null;

/** Sets what `focused()` answers. */
export function setFocused(next) {
  FOCUSED = next;
}

export function focused() {
  return FOCUSED;
}

/** `keys()`: the keymap's bindings; none unless a test sets them. */
export function keys() {
  return [];
}

/** `commands()`: Herdr's command list; none in a test. */
export function commands() {
  return [];
}

/** Herdr's own settings, as `settings()` answers: a test has none. */
export let SETTINGS = {};
export function setSettings(next) {
  SETTINGS = next;
}
export function settings() {
  return SETTINGS;
}

/** The sounds `playSound` was asked for, in order. */
export const PLAYED = [];
export function playSound(sound) {
  PLAYED.push(sound);
  return null;
}

/** `window()`: the window's facts; the platform is not macOS here. */
export let WINDOW_VISIBLE = true;
export function setWindowVisible(next) {
  WINDOW_VISIBLE = next;
}
export let WINDOW_ACTIVE = true;
export function setWindowActive(next) {
  WINDOW_ACTIVE = next;
}
export function window() {
  return { platform: "linux", fullscreen: false, visible: WINDOW_VISIBLE, active: WINDOW_ACTIVE };
}

/** What `agents()` answers (Herdr's live agent state); a test sets it. */
export let AGENTS = [];
export function setAgents(next) {
  AGENTS = next;
}
export function agents() {
  return AGENTS;
}
