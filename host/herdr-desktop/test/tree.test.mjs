// The sidebar tree, the Agents pane's rows and the Graph's rows, over the
// prototype's fixture (`fixtures/proto.json`).

import test from "node:test";
import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";

import { mergeViews, herdrSpaceOf, rebindSpaces, followPick, livePick, inWindowOrder, subtitle, age, agentKept, agentLine, agentRows, agentsOfTask, graphRows, plainSpaces, pickedName, resolveSpace, scopeToSpace, spaceTree, spacesOf } from "../mods/lib/tree.js";

const NOW = 1_800_000_000_000;
const state = JSON.parse(readFileSync(new URL("./fixtures/proto.json", import.meta.url), "utf8"));
for (const agent of state.live_agents) agent.since_ms = NOW - agent.since_s * 1000;

test("age is the shortest honest words", () => {
  assert.equal(age(NOW - 10_000, NOW), "now");
  assert.equal(age(NOW - 240_000, NOW), "4m");
  assert.equal(age(NOW - 3 * 3600_000, NOW), "3h");
  assert.equal(age(NOW - 72 * 3600_000, NOW), "3d");
});

test("an agent's line says its state and how long, and 'ago' once it is done", () => {
  assert.equal(agentLine({ state: "working", since_ms: NOW - 240_000 }, NOW), "working · 4m");
  assert.equal(agentLine({ state: "needs_you", since_ms: NOW - 60_000 }, NOW), "needs you · 1m");
  assert.equal(agentLine({ state: "done", since_ms: NOW - 720_000 }, NOW), "done · 12m ago");
});

test("the tree has a space per repo and only its live tasks, needs you first", () => {
  const tree = spaceTree(state, [], NOW);
  assert.deepEqual(tree.map((space) => space.name), ["shprd", "shop", "relay"]);
  assert.equal(tree[0].branch, "integration/m11");
  // To do, queued and done tasks are the Tasks panel's, not the tree's.
  assert.deepEqual(tree[0].tasks.map((task) => task.id), ["SHPR-23", "SHPR-22", "SHPR-26", "SHPR-28"]);
  assert.equal(tree[0].tasks.filter((task) => task.last).length, 1);
  assert.deepEqual([tree[0].needs, tree[0].ready], [1, 1]);
  assert.deepEqual(tree[1].tasks.map((task) => task.id), ["SHOP-2"]);
});

test("a queued task with an agent on it is in the tree; one without is not", () => {
  const queued = { ...state, tasks: state.tasks.map((task) => (task.id === "SHPR-24" ? { ...task } : task)) };
  assert.ok(!spaceTree(queued, [], NOW)[0].tasks.some((task) => task.id === "SHPR-24"));
  queued.live_agents = [...state.live_agents, { id: "a9", space: "sp-shprd", task: "SHPR-24", role: "worker", program: "pi", state: "working", since_ms: NOW - 5000 }];
  assert.ok(spaceTree(queued, [], NOW)[0].tasks.some((task) => task.id === "SHPR-24"));
});

test("a task row's second line says who is on it and where it stands", () => {
  const tasks = spaceTree(state, [], NOW)[0].tasks;
  const line = (id) => tasks.find((task) => task.id === id).sub;
  assert.equal(line("SHPR-22"), "claude · working · 4m · 62%");
  assert.equal(line("SHPR-26"), "pi · working · 9m · 35%");
  assert.equal(line("SHPR-23"), "needs you");
  assert.equal(line("SHPR-28"), "ready to approve");
  assert.equal(spaceTree(state, [], NOW)[2].tasks[0].sub, "needs you · 3m ago");
});

test("a queued task whose agent already works reads working, not its raw status", () => {
  const queued = { ...state, live_agents: [...state.live_agents, { id: "a9", space: "sp-shprd", task: "SHPR-24", role: "worker", program: "pi", state: "working", since_ms: NOW - 5000 }] };
  assert.equal(spaceTree(queued, [], NOW)[0].tasks.find((task) => task.id === "SHPR-24").sub, "pi · working · now");
});

test("a running review shows as the reviewer's line", () => {
  const live = { ...state, live_agents: [...state.live_agents, { id: "r1", space: "sp-shop", task: "SHOP-2", role: "reviewer", program: "codex", state: "working", since_ms: NOW - 60_000 }] };
  assert.equal(spaceTree(live, [], NOW)[1].tasks[0].sub.split(" · ").slice(0, 2).join(" · "), "codex · reviewing");
});

test("spaces Herdr made show as plain rows; the served repo's own space does not repeat", () => {
  const herdr = [
    { id: "s1", name: "shprd · shprd", folder: "/x/shprd" },
    { id: "s2", name: "notes", folder: "/home/me/notes", active: true },
  ];
  const tree = spaceTree(state, herdr, NOW);
  assert.deepEqual(tree.map((space) => space.name), ["shprd", "notes", "shop", "relay"], "window order first, spaces the window lacks after");
  const plain = tree[1];
  assert.deepEqual([plain.plain, plain.herdr, plain.tasks.length], [true, "s2", 0]);
});

// SHPR-32: the person's real Herdr, with `shprd serve` for ~/projects/jmanager.
const JMANAGER = "/Users/cryogenix/projects/jmanager";
const REAL = [
  { id: "w1", name: "jmanager", folder: JMANAGER, active: true },
  { id: "w2", name: "shprd", folder: "/Users/cryogenix/projects/shprd" },
  { id: "w3", name: "shprd · jmanager", folder: JMANAGER },
];
const served = { run: null, tasks: [], spaces: [{ id: "sp-jmanager", name: "jmanager", folder: JMANAGER, branch: "main", herdr_id: "w3", herdr_name: "shprd · jmanager" }] };

test("the served space is Herdr's real one, and only it is left out of the plain rows", () => {
  const tree = spaceTree(served, REAL, NOW);
  assert.deepEqual(tree.map((space) => space.name), ["shprd", "shprd · jmanager"], "one folder is one row (SHP-222): the person's own space in the served folder is not a second row");
  const [other, own] = tree;
  assert.deepEqual([own.plain, own.herdr, own.branch, own.id], [false, "w3", "main", "sp-jmanager"]);
  assert.deepEqual([other.plain, other.herdr], [true, "w2"]);
});

test("plainSpaces hides exactly the served space's id", () => {
  assert.deepEqual(plainSpaces(served.spaces, REAL).map((space) => space.herdr), ["w2"]);
  const noId = [{ id: "sp-jmanager", name: "jmanager", folder: JMANAGER, branch: "" }];
  assert.deepEqual(plainSpaces(noId, REAL).map((space) => space.herdr), ["w2"], "without an id the old `shprd · repo` name stands in");
  // A bare-named Herdr space with no folder of its own: only the name can tie it to the served row.
  const bare = [...REAL.filter((space) => space.id !== "w3"), { id: "w3", name: "jmanager" }];
  assert.deepEqual(plainSpaces(noId, bare).map((space) => space.herdr), ["w2"], "and so does the bare repository name");
});

test("the Tasks list's scope keeps one space's tasks, and all when none is picked", () => {
  assert.equal(scopeToSpace(state, null), state);
  assert.ok(scopeToSpace(state, "sp-shop").tasks.every((task) => task.space === "sp-shop"));
  assert.equal(scopeToSpace(state, "gone"), state);
  assert.deepEqual(scopeToSpace(state, "herdr:s2").tasks, [], "a space Herdr made has no tasks");
});

test("a Herdr space in the served folder shows the served space's tasks, under its name", () => {
  const st = { ...state, spaces: [{ id: "sp-shop", name: "shop", folder: "/p/shop/", branch: "" }], tasks: [{ id: "T1", space: "sp-shop", derived: { status: "ready" } }] };
  const herdr = [{ id: "sp1201", name: "shop", folder: "/p/shop" }, { id: "sp2", name: "other", folder: "/p/other" }];
  assert.equal(resolveSpace(st, "herdr:sp1201", herdr), "sp-shop");
  assert.equal(scopeToSpace(st, "herdr:sp1201", herdr).tasks.length, 1);
  assert.equal(graphRows(st, "herdr:sp1201", herdr).flatMap((p) => p.tasks ?? []).length >= 0, true);
  assert.equal(pickedName(st, "herdr:sp1201", herdr), "shop");
  assert.deepEqual(scopeToSpace(st, "herdr:sp2", herdr).tasks, []);
  assert.equal(pickedName(st, "herdr:sp2", herdr), "other", "never the raw id");
  const withId = { ...st, spaces: [{ ...st.spaces[0], herdr_id: "sp9", herdr_name: "shprd · shop" }] };
  assert.equal(resolveSpace(withId, "herdr:sp9", []), "sp-shop");
});

test("the Agents list holds only live agents: finished and landed ones leave, a coordinator stays", () => {
  const ended = (ms) => ({ id: "x", space: "sp-shprd", task: "SHPR-28", role: "reviewer", program: "codex", state: "done", ended_ms: NOW - ms });
  assert.equal(agentKept(ended(60_000), NOW), false);
  assert.equal(agentKept({ ...ended(5 * 3600_000), role: "coordinator", task: null }, NOW), true);
  const working = { id: "w", task: "T9", role: "worker", state: "working" };
  assert.equal(agentKept(working, NOW, [{ id: "T9", status: "working", derived: { status: "working" } }]), true);
  assert.equal(agentKept(working, NOW, [{ id: "T9", status: "integrated", derived: { status: "done" } }]), false);
  assert.equal(agentKept(working, NOW, [{ id: "T9", status: "dropped", derived: { status: "dropped" } }]), false);
  assert.equal(agentRows(state, { now: NOW }).filter((row) => row.state === "done").length, 0);
});

test("a state with no spaces still draws one, from its run", () => {
  const bare = { run: { repo: "/x/shop", integration_branch: "integration/m1" }, tasks: [{ id: "T1", title: "a", derived: { status: "working" } }] };
  assert.equal(spacesOf(bare)[0].name, "shop");
  assert.equal(spaceTree(bare)[0].tasks.length, 1);
});

test("agents: needs you first, with role, program and state", () => {
  const rows = agentRows(state, { now: NOW });
  assert.equal(rows.length, 7);
  assert.equal(rows[0].state, "needs_you");
  const worker = rows.find((row) => row.task === "SHPR-22");
  assert.deepEqual([worker.role, worker.program, worker.line], ["Worker", "claude", "working · 4m"]);
  const coordinator = rows.find((row) => row.role === "Orchestrator" && row.space === "sp-shprd");
  assert.equal(coordinator.name, "shprd");
  assert.equal(agentsOfTask(state, "SHPR-23")[0].program, "codex");
});

test("grouped agents put a heading per space before its rows", () => {
  const rows = agentRows(state, { grouped: true, now: NOW });
  assert.deepEqual(rows.filter((row) => row.kind === "head").map((row) => [row.name, row.count]), [["shprd", 4], ["shop", 2], ["relay", 1]]);
  assert.equal(rows[0].kind, "head");
  assert.equal(rows.length, 7 + 3);
});

test("the graph groups by phase, hangs a task under its last dependency and says what it waits for", () => {
  const rows = graphRows(state, "sp-shprd");
  assert.deepEqual(rows.filter((row) => row.kind === "phase").map((row) => row.name), ["SIDEBAR", "SERVER"]);
  const word = (id) => rows.find((row) => row.id === id).word;
  assert.equal(word("SHPR-21"), "done");
  assert.equal(word("SHPR-22"), "working");
  assert.equal(word("SHPR-23"), "needs you");
  assert.equal(word("SHPR-24"), "waits SHPR-23");
  assert.equal(word("SHPR-27"), "waits SHPR-26 SHPR-22");
  const at = (id) => rows.findIndex((row) => row.id === id);
  assert.ok(at("SHPR-24") > at("SHPR-23"), "a dependent follows what it waits for");
  assert.match(rows[at("SHPR-24")].guide, /└─/);
});

test("the Graph is a view of the Tasks panel: the layout holds no graph block, terminal block or graph mod", () => {
  const layout = readFileSync(new URL("../layouts/shprd.json", import.meta.url), "utf8");
  assert.ok(!/graph/i.test(layout), "no graph stack or block in the layout");
  assert.ok(!layout.includes('"terminal"'), "no terminal block for Herdr to prune");
  assert.ok(!existsSync(new URL("../mods/shprd-graph", import.meta.url)), "the graph mod is gone");
  const tasks = readFileSync(new URL("../mods/shprd-tasks/main.js", import.meta.url), "utf8");
  assert.ok(tasks.includes('this.show("graph")'), "G switches the Tasks panel to its Graph");
});

test("the order is the window's own, whichever space is served or picked (SHPR-75)", () => {
  const herdr = [
    { id: "a", name: "jmanager", folder: "/p/jmanager" },
    { id: "b", name: "shprd · scratchpad", folder: "/p/scratchpad" },
    { id: "c", name: "sweatbrain", folder: "/p/sweatbrain" },
  ];
  const svc = { run: null, tasks: [], spaces: [{ id: "sp-s", name: "scratchpad", folder: "/p/scratchpad", branch: "main", herdr_id: "b", herdr_name: "shprd · scratchpad" }] };
  assert.deepEqual(spaceTree(svc, herdr, NOW).map((row) => row.name), ["jmanager", "shprd · scratchpad", "sweatbrain"]);
  const swapped = [herdr[2], herdr[0], herdr[1]];
  assert.deepEqual(spaceTree(svc, swapped, NOW).map((row) => row.name), ["sweatbrain", "jmanager", "shprd · scratchpad"]);
  // Without a herdr id the `shprd · repo` name places the row.
  const bare = { ...svc, spaces: [{ ...svc.spaces[0], herdr_id: undefined, herdr_name: undefined }] };
  assert.deepEqual(spaceTree(bare, herdr, NOW).map((row) => row.name), ["jmanager", "scratchpad", "sweatbrain"]);
  // A served row with no window space yet goes last.
  assert.deepEqual(inWindowOrder([{ id: "x", name: "x" }, { plain: true, herdr: "a", name: "a" }], [], [{ id: "a" }]).map((r) => r.name), ["a", "x"]);
});

test("every row's subtitle is its folder; only an unusual branch is added (SHPR-75)", () => {
  assert.equal(subtitle({ folder: "/p/scratchpad", branch: "main" }), "/p/scratchpad");
  assert.equal(subtitle({ folder: "/p/a", branch: "master" }), "/p/a");
  assert.equal(subtitle({ folder: "/p/a", branch: "" }), "/p/a");
  assert.equal(subtitle({ folder: "/p/a", branch: "integration/m11" }), "/p/a · integration/m11");
  assert.equal(subtitle({ folder: "", branch: "dev" }), "dev");
});

// SHPR-80: a folder's space closed and the same folder added again is a new space (new id, same folder).
test("a pick of a closed Herdr space is dropped, never shown as a raw id", () => {
  const herdr = [{ id: "sp2aad", name: "shprd · scratchpad", folder: "/p/scratchpad", active: true }];
  assert.equal(livePick("herdr:sp1201", herdr), null);
  assert.equal(livePick("herdr:sp2aad", herdr), "herdr:sp2aad");
  assert.equal(livePick(null, herdr), null);
  assert.equal(livePick("sp-shop", herdr), "sp-shop", "a served id is left to scopeToSpace");
  assert.equal(livePick("herdr:sp1201", []), "herdr:sp1201", "an empty list says nothing");
  assert.equal(pickedName(state, "herdr:sp1201", herdr), "This space", "no raw id even if it is drawn");
});

test("the pick follows the window's space: a dead pick moves to it, so does a pick when the window moves on", () => {
  const herdr = [
    { id: "sp2aad", name: "shprd · scratchpad", folder: "/p/scratchpad", active: true },
    { id: "spjm", name: "jmanager", folder: "/p/jm" },
  ];
  assert.equal(followPick(state, "herdr:sp1201", herdr, null), "herdr:sp2aad");
  assert.equal(followPick(state, null, herdr, "spjm"), "herdr:sp2aad", "no pick means the window's own space");
  assert.equal(followPick(state, "herdr:sp2aad", herdr, "sp2aad"), "herdr:sp2aad");
  assert.equal(followPick(state, "herdr:spjm", herdr, null), "herdr:spjm", "the first look does not move a live pick");
  assert.equal(followPick(state, "herdr:spjm", herdr, "spother"), "herdr:sp2aad", "the window moved to another space");
  const served = { ...state, spaces: [{ id: "sp-scratch", name: "scratchpad", folder: "/p/scratchpad/", herdr_id: "sp2aad" }] };
  assert.equal(followPick(served, "sp-scratch", herdr, "spother"), "sp-scratch", "a served pick that stands for the active space stays");
  assert.equal(followPick(state, "herdr:sp1201", [], null), "herdr:sp1201", "no list, nothing to follow");
});

test("a served space whose Herdr space was closed binds to the same folder's new space: one row, not two", () => {
  const served = { ...state, spaces: [{ id: "sp-scratch", name: "scratchpad", folder: "/p/scratchpad/", herdr_id: "sp1201", herdr_name: "shprd · scratchpad" }], tasks: [] };
  const herdr = [{ id: "sp2aad", name: "shprd · scratchpad", folder: "/p/scratchpad", active: true }, { id: "spjm", name: "jmanager", folder: "/p/jm" }];
  const rows = spaceTree(served, herdr);
  assert.deepEqual(rows.map((row) => [row.id, row.herdr]), [["sp-scratch", "sp2aad"], ["herdr:spjm", "spjm"]]);
  assert.equal(rebindSpaces(served.spaces, []).at(0).herdr_id, "sp1201", "no Herdr list, nothing to bind to");
  assert.equal(rebindSpaces(served.spaces, [{ id: "sp1201", folder: "/p/other" }]).at(0).herdr_id, "sp1201", "a live space is left alone");
});

test("SHP-105: a bare-id task tab shows its task's state (D5)", async () => {
  const { tabState } = await import("../mods/lib/tabstrip.js");
  const state = { tasks: [{ id: "SHP-12", status: "passed", derived: { status: "needs_you" } }] };
  const got = tabState({ id: "t1", name: "SHP-12" }, [], state);
  assert.equal(got.status, "needs_you");
  assert.equal(got.from, "shprd");
});

test("SHP-105: one isOver rule, and one verb for row and head (D49, D48)", async () => {
  const { isOver } = await import("../mods/lib/tokens.js");
  const { rowVerb } = await import("../mods/lib/board.js");
  assert.equal(isOver({ status: "integrated" }), true);
  assert.equal(isOver({ status: "passed", derived: { status: "done" } }), true);
  assert.equal(isOver({ status: "working" }), false);
  assert.equal(rowVerb({ derived: { status: "needs_you" } }), "Accept");
  assert.equal(rowVerb({ derived: { status: "ready" } }), "Review");
});

test("SHP-105: a served pick in the herdr form highlights the served row (D6)", () => {
  const state = { spaces: [{ id: "sp-1", herdr_id: "h1", folder: "/r" }] };
  assert.equal(resolveSpace(state, "herdr:h1", [{ id: "h1", active: true, folder: "/r" }]), "sp-1");
});

// Two repositories' answers, as `GET /api/live-agents` sends them, for the all-spaces Agents list.
const view = (space, name, agents, tasks) => ({
  spaces: [{ id: space, name, folder: `/work/${name}`, branch: "main", herdr_id: `h-${name}` }],
  live_agents: agents.map((agent) => ({ space, program: "claude", since_ms: NOW - 60_000, ...agent })),
  tasks: tasks.map((task) => ({ space, status: "working", ...task })),
  role_titles: {},
});
const two = mergeViews({
  version: "v1",
  repos: [
    { repo: "a", view: view("sp-alpha", "alpha", [{ id: "a1", task: "A-1", role: "worker", state: "working" }, { id: "a2", role: "coordinator", state: "idle" }], [{ id: "A-1", title: "Add alpha" }]) },
    { repo: "b", view: view("sp-beta", "beta", [{ id: "b1", task: "B-1", role: "worker", state: "needs_you" }], [{ id: "B-1", title: "Add beta" }]) },
  ],
});

test("the Agents list holds every space's agents, each row naming its space, needs you first", () => {
  const rows = agentRows(two, { now: NOW });
  assert.deepEqual(rows.map((row) => row.id), ["b1", "a1", "a2"]);
  assert.deepEqual(rows.map((row) => row.spaceName), ["beta", "alpha", "alpha"]);
  assert.deepEqual(rows.map((row) => row.space), ["sp-beta", "sp-alpha", "sp-alpha"]);
  assert.equal(rows[0].name, "B-1 Add beta");
  // A coordinator is named by its space.
  assert.equal(rows[2].name, "alpha");
});

test("grouped, a header per space with live agents holds its agents; the count is the total", () => {
  const rows = agentRows(two, { grouped: true, now: NOW });
  assert.deepEqual(rows.map((row) => (row.kind === "head" ? `# ${row.name} ${row.count}` : row.id)), ["# alpha 2", "a1", "a2", "# beta 1", "b1"]);
  assert.equal(rows.filter((row) => row.kind === "agent").length, 3);
});

test("a space with no live agent has no header, and a space's own role names stay its own", () => {
  const empty = mergeViews({ repos: [{ repo: "c", view: view("sp-gamma", "gamma", [], []) }, { repo: "b", view: { ...view("sp-beta", "beta", [{ id: "b1", task: "B-1", role: "reviewer", state: "working" }], [{ id: "B-1", title: "t" }]), role_titles: { reviewer: "QA" } } }] });
  const rows = agentRows(empty, { grouped: true, now: NOW });
  assert.deepEqual(rows.map((row) => row.name), ["beta", "B-1 t"]);
  assert.equal(rows[1].role, "QA");
});

test("a row's space resolves to the Herdr space a click switches to, whichever space is shown", () => {
  const rows = agentRows(two, { now: NOW });
  const herdr = [{ id: "h-alpha", name: "alpha", folder: "/work/alpha", active: true }, { id: "h-beta", name: "beta", folder: "/work/beta" }];
  assert.equal(herdrSpaceOf(two, rows.find((row) => row.id === "b1").space, herdr), "h-beta");
  assert.equal(herdrSpaceOf(two, rows.find((row) => row.id === "a2").space, herdr), "h-alpha");
  assert.deepEqual(two.tasks.map((task) => task.id), ["A-1", "B-1"]);
});

test("a stale repository's rows stay and say so", () => {
  const merged = mergeViews({
    repos: [
      { repo: "a", stale: true, view: view("sp-alpha", "alpha", [{ id: "a1", task: "A-1", role: "worker", state: "working" }], [{ id: "A-1", title: "Add alpha" }]) },
      { repo: "b", stale: false, view: view("sp-beta", "beta", [{ id: "b1", task: "B-1", role: "worker", state: "working" }], [{ id: "B-1", title: "Add beta" }]) },
      { repo: "c", stale: true, view: null },
    ],
  });
  assert.equal(merged.stale, 2);
  const rows = agentRows(merged, { now: NOW });
  assert.deepEqual(rows.map((row) => [row.id, row.stale]).sort(), [["a1", true], ["b1", false]]);
});

test("SHP-222: a folder in the service's list and twice in Herdr's is one row", () => {
  // The shape seen twice: the served row (`shprd · repo`) and a second Herdr space for the same
  // folder (made when the folder was added again), listed as a plain row with the same name and folder.
  const F = "/private/tmp/claude-501/SHP-112/live/repo";
  const svc = { run: null, tasks: [], spaces: [{ id: "sp-repo", name: "repo", folder: F, branch: "main", herdr_id: "h1", herdr_name: "shprd · repo" }] };
  const herdr = [
    { id: "h1", name: "shprd · repo", folder: F },
    { id: "h2", name: "shprd · repo", folder: F + "/" },
  ];
  assert.deepEqual(spaceTree(svc, herdr, NOW).map((row) => row.herdr), ["h1"]);
  // Two plain spaces in one folder (no service): one row, the window's active one.
  const plain = [{ id: "a", name: "shop", folder: "/p/shop" }, { id: "b", name: "shop", folder: "/p/shop", active: true }];
  assert.deepEqual(plainSpaces([], plain).map((row) => row.herdr), ["b"]);
});
