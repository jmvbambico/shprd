# AGENTS.md

The rules for every agent working in this repo, human or AI. This file wins
over any other instruction file, skill or prompt that disagrees with it.

shprd is a Rust workspace that orchestrates coding agents inside the herdr and
tuios terminal multiplexers. Read [docs/README.md](docs/README.md) for the
design. Read [docs/plan.md](docs/plan.md) for what's being built now.

## Gates

| Gate | Command | Run by workers | Run on the integration branch | Run by CI |
|---|---|---|---|---|
| format | `cargo fmt --all --check` | yes | yes | yes |
| lint | `cargo clippy --workspace --all-targets -- -D warnings` | yes | yes | yes |
| unit tests | workers: `cargo test -p <crate>` for each crate changed, plus crates that depend on it when a public API changed; full: `cargo test --workspace` | yes (changed crates only) | yes (full) | yes (full, on each task PR) |
| integration tests | `cargo test --workspace --features it -- --test-threads=1` | **no** | yes | no |
| desktop mods | `host/herdr-desktop/bin/check` (`--no-app` where `herdr-app` is not installed) | yes, when the task touches `host/herdr-desktop` | yes | **no** (CI does not run it yet) |
| web app | `cd web && npm ci && npx tsc --noEmit && npm run build && npm test` | yes, when the task touches `web/` or a DTO | yes | yes (the `web` job) |
| generated types | `cargo run -p shprd-server --example export-ts`, then `git diff --exit-code web/src/gen` | yes, when a DTO in `shprd-server` or `shprd-remote` changed | yes | yes (the `web` job) |

- `cargo test --workspace` stops at the first failing crate: use `--no-fail-fast`; `shprd-mux-hc` host tests can flake under load, rerun them alone.
- Workers run the format and lint gates, and `cargo test -p <crate>` for each
  crate they changed (plus crates that depend on it when a public API changed),
  in their own worktree before reporting done, and say which ones they ran.
  Workers do not run `cargo test --workspace`: CI runs it on each task PR
  (`tasks.merge = checks`) and it runs once per batch on the integration branch.
- The integration tests run only on the integration branch, once per batch,
  and never in two places at once.
- A DTO change is not done until `web/src/gen` is regenerated and committed:
  CI fails on a stale binding.
- `npm run build` writes `web/dist`, which release builds embed; a debug build
  works without it.
- For QA, a release build needs web/dist (cd web && npm ci && npm run build); keep
  SHPRD_HOME free of symlinks such as /tmp (use /private/tmp).
- Until a crate defines the `it` feature, the integration-tests row is run as
  `cargo test --workspace -- --test-threads=1`.
- Tests that need a real CLI, a real multiplexer or a model call are
  `#[ignore]` and are run by hand at milestone gates. CI never makes model
  calls.

## What ships and what stays in the repo

1. Nothing about developing shprd ships to users: no setting, Settings row,
   default, prompt line, command or message about the shprd repo or its
   development. Such things live in this file, `.shprd/config.toml` (start
   notes are per-person settings; hooks such as `after_land` are committed),
   `scripts/dev/` (`self-update.sh`, `isolate`) or `docs/`.
2. Proof files (screenshots, captures, scenario scripts written only for one
   task) are never committed. They stay in `.shprd/proof/` and go to the
   reviewer with `--proof`.
3. Worktrees live outside the repo, and the engine cleans a landed task's
   worktree and branches. Never commit or push scratch files.
4. The `repo_hygiene` and shipped-text tests guard these rules.

## Branches and merging

| Branch | Purpose | Who writes it |
|---|---|---|
| `main` | released history; protected, changes only by pull request | merged by the maintainer (a human) |
| `integration/m<N>` | one milestone's integration branch, cut from `main` | the orchestrator lands task branches here |
| `feature/<task-slug>` | one task, one worktree | one worker |

- **Integration base:** `integration/m<N>` for the current milestone.
- **Never** push to `main`, open or merge a PR, force-push a shared branch, or
  delete a branch you didn't create. Workers commit on their own
  `feature/` branch only. The orchestrator opens the milestone PR, and the
  maintainer merges it. The one exception is the coordinator's tag push and
  formula-PR merge in the release steps under "Releases"; the rule is
  unchanged for workers.
- Worktrees live outside the repo at `~/projects/.worktrees/shprd/<task-slug>`.
  Never edit the main checkout from a worker.

## Releases

Once the maintainer approves a pull request into `main`, the coordinator does
every release step without asking:

1. Wait for CI on `main`'s head to pass.
2. Tag the next patch version (`vX.Y.Z+1`) on that commit and push the tag.
3. Watch `.github/workflows/release.yml` to the end.
4. Check the release has both macOS tarballs and `SHA256SUMS`.
5. Merge the formula PR the workflow opens (it changes only `Formula/shprd.rb`).
6. Confirm `Formula/shprd.rb` on `main` points at the new version.
7. Report back to the maintainer.

The coordinator stops and asks the maintainer instead when:

- CI fails for a code reason (not a runner that never started);
- the release workflow fails;
- the formula PR changes anything besides `Formula/shprd.rb`;
- a minor or major bump looks warranted (patch is the default).

## Review

- Every change is reviewed by an agent from a **different vendor** than the
  one that wrote it. The reviewer gets the diff and the task's acceptance
  contract as text, plus a disposable copy of the task's code that it may
  build, test and run; whatever it changes there is thrown away and never
  reaches the task branch.
- A `critical` finding needs a reproduction or test output, or it counts as
  `major`. A fault that was already there before the task is a note and never
  sends the work back. Round 2 onward checks only the earlier findings plus
  new `critical` findings that carry proof; it is not a full re-review.
- If cross-vendor review is impossible, say so and label the PR
  `degraded-review`.
- shprd's PR bodies say `Review: passed by <program>, a different vendor` (or
  `Review: same vendor (cross-vendor review off)`). The coordinator adds this
  repo's own `cross-vendor-review: passed` / `degraded-review` marker to
  milestone PRs itself; the app never writes it.

## Don't touch (unless the task explicitly says so)

- `LICENSE`, `AGENTS.md`, `README.md`, `assets/`
- `docs/` (the orchestrator maintains the design wiki)
- `.github/` (except in CI tasks)
- `data/skills/compat.toml` (maintainer-curated)

## Code conventions

- Rust edition 2024. The toolchain is pinned in `rust-toolchain.toml`.
- Workspace layout and crate boundaries are fixed in
  [docs/plan.md](docs/plan.md#workspace-layout-decided-in-m0-changed-from-m7-see-workspace-changes). Don't
  add a crate without the orchestrator's say-so.
- `unsafe` is forbidden. Libraries return typed errors (`thiserror`); the
  binary uses `anyhow`. No `unwrap()` / `expect()` outside tests.
- Add dependencies only when the task needs them, declare them in the
  workspace `[workspace.dependencies]`, and prefer widely used crates.
- Every public item has a doc comment. Tests sit next to the code
  (`#[cfg(test)]`) or in the crate's `tests/`.
- Pure logic (event fold, rules, projectors) stays free of I/O so it can be
  tested with fixtures.
- Commit messages: Conventional Commits (`feat(core): …`, `fix(git): …`,
  `test(views): …`, `chore: …`), imperative, one logical change per commit.

## Herdr desktop mods

`host/herdr-desktop` is the Herdr desktop's layout and mods (JS).

- A stack shows one child at a time, so an unselected child's mod is not loaded
  and its commands are unknown (`unknown command`). Select the stack with
  `layout.select` first; `openThread` in `host/herdr-desktop/mods/lib/panel.js`
  is the pattern. Never call into a mod that may not be the shown child.
- Everything under `mods/lib/` is copied into each mod by `bin/sync-shared`.
  Edit `lib/`, then run `bin/sync-shared`; never edit a copy.
  `bin/sync-shared --check` (part of `bin/check`) fails on a stale copy.

## Borrowed code

Borrowing is welcome, from MIT projects only, or from Apache-2.0 OR MIT projects
under their MIT option. When you adapt code:

1. Put a header in the file naming the source repo, path, commit and license.
2. Add the original copyright and license to `THIRD_PARTY_NOTICES.md` in the
   same commit.
3. Never copy from herdr-mobile-relay (AGPL) or herdr (Apache-2.0 only).

See [docs/licensing.md](docs/licensing.md).

## Working unattended

Nobody is watching a worker. Never stop on a question. When a choice is open,
take the option most consistent with your task contract and this file, carry
on, and state the assumption in your report.

## Orienting

The repo is indexed with CodeGraph. Use `codegraph explore "<symbol or
question>"` (or the CodeGraph MCP tool) before grepping. Read each file once.
Run long commands in the background with a log and poll them; never block on
one long foreground command.
