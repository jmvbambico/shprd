// First-run checklist (SHP-21): what a new person needs before shprd can work, as
// plain data and small probes, so every surface says the same thing and a test
// runs it as it is: GitHub sign-in, the repository's first commit, a GitHub repo
// for a new space, and how many agent vendors there are to review each other.
//
// No Herdr import: the probes take the window's `exec`, the openers its `run`.
//
// Shared: the source is `mods/lib/firstrun.js`; `bin/sync-shared` copies it into
// every mod folder that imports it. Edit the source, never a copy.

/** The words, one place. */
export const FIRST_RUN_WORDS = {
  ghOut: "No GitHub sign-in: tasks merge locally",
  ghIn: "Signed in to GitHub: tasks merge through pull requests",
  signIn: "Sign in",
  ghTab: "Sign in to GitHub",
  noCommit: "This repository has no commit yet, so a task has nothing to start from.",
  makeCommit: "Make the first commit",
  makingCommit: "Making it…",
  cantCommit: (why) => `Couldn't make the first commit: ${why || "git failed"}`,
  createRepo: "Create GitHub repo",
  createRepoWhy: "private, and push this folder to it",
  creatingRepo: "Creating the GitHub repo…",
  cantCreateRepo: (why) => `Couldn't create the GitHub repo: ${why || "gh failed"}`,
  noAgent: "No agent CLI found: install Claude Code, Codex or pi, then reopen this.",
};

/** The one commit a new repo, or an existing one with none, starts from: no hooks or signing in the way. */
export const FIRST_COMMIT = [
  "-c", "user.useConfigOnly=false",
  "-c", "core.hooksPath=/dev/null",
  "-c", "commit.gpgsign=false",
  "commit", "-q", "--allow-empty", "-m", "First commit",
];

/**
 * Runs `gh` the way the person's terminal would: through their login shell, since
 * the app is launched from the Dock and its own PATH rarely holds Homebrew's.
 * Exit 127 says `gh` is not installed.
 */
export function ghExec(exec, args, options = {}) {
  const script = 'command -v gh >/dev/null 2>&1 || exit 127; GH_PROMPT_DISABLED=1 exec gh "$@"';
  return exec("/bin/zsh", ["-lc", script, "gh", ...args], options);
}

/**
 * Whether `gh` is signed in: `true`, `false`, or `null` when it cannot be told
 * (`gh` is not installed, or nothing answered), which no surface calls signed out.
 */
export async function ghSignedIn(exec) {
  try {
    const out = await ghExec(exec, ["auth", "status"]);
    if (out.code === 0) return true;
    if (out.code === 127) return null;
    return false;
  } catch {
    return null;
  }
}

/** The `tab.new` arguments for a pane that runs `command` in the person's login shell, for them to finish. */
export function paneArgs(name, command) {
  return { name, argv: ["/bin/zsh", "-lic", command], focus: true };
}

/** Opens the pane that runs GitHub's own login (`gh auth login`). */
export function openGhLogin(run) {
  return run("tab.new", paneArgs(FIRST_RUN_WORDS.ghTab, "gh auth login"));
}

/** Opens the pane that runs a program's own sign-in (its harness `signin_hint`). */
export function openAgentLogin(run, program) {
  const hint = String(program?.signin_hint ?? "").trim();
  return hint ? run("tab.new", paneArgs(`Sign in to ${program.name ?? program.id}`, hint)) : null;
}

/**
 * Whether the folder is a git repository with no commit: `true`, `false`, or
 * `null` when it is not a repository or git cannot be asked.
 */
export async function hasNoCommit(exec, folder) {
  if (!folder) return null;
  try {
    const inside = await exec("git", ["rev-parse", "--is-inside-work-tree"], { cwd: folder });
    if (inside.code !== 0 || inside.stdout.trim() !== "true") return null;
    const head = await exec("git", ["rev-parse", "--verify", "-q", "HEAD"], { cwd: folder });
    return head.code !== 0;
  } catch {
    return null;
  }
}

/** Makes the folder's first commit; throws the plain reason when git refuses. */
export async function makeFirstCommit(exec, folder) {
  const done = await exec("git", FIRST_COMMIT, { cwd: folder });
  if (done.code !== 0) {
    throw new Error(FIRST_RUN_WORDS.cantCommit(String(done.stderr ?? "").trim().split("\n").pop()));
  }
}

/** The GitHub repo's name: the folder's own name. */
const repoName = (folder) => String(folder ?? "").split("/").filter(Boolean).pop() ?? "repo";

/** Creates a private GitHub repo for the folder and pushes it; throws the plain reason on a refusal. */
export async function createGithubRepo(exec, folder) {
  const done = await ghExec(
    exec,
    ["repo", "create", repoName(folder), "--private", "--source", ".", "--remote", "origin", "--push"],
    { cwd: folder },
  );
  if (done.code !== 0) {
    throw new Error(FIRST_RUN_WORDS.cantCreateRepo(String(done.stderr ?? "").trim().split("\n").pop()));
  }
}

/**
 * Whether New space offers "Create GitHub repo": the folder is, or is being made, a
 * git repo, and `gh` is signed in. Off by default: it makes a repository on the
 * person's account.
 */
export function offersGithub(willBeRepo, signedIn) {
  return willBeRepo === true && signedIn === true;
}

/** The vendors of the installed programs, as readable names, in the roster's order. */
export function detectedVendors(roster) {
  const names = [];
  for (const program of roster?.programs ?? []) {
    if (program?.installed !== true) continue;
    const vendor = String(program.vendor ?? "");
    if (vendor && !names.includes(vendor)) names.push(vendor);
  }
  return names;
}

/**
 * The one line for a single detected vendor, or null: review is cross-vendor only
 * when two vendors are there, so with one it falls back to the same vendor.
 */
export function sameVendorLine(roster) {
  const vendors = detectedVendors(roster);
  if (vendors.length !== 1) return null;
  const name = vendors[0].charAt(0).toUpperCase() + vendors[0].slice(1);
  return `Only ${name} agents were found, so review will be same-vendor.`;
}
