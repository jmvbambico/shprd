# Hooks and restarting the service

## `after_land`

A repository can run one command after a task lands on the run's integration
branch. Commit it in the repository's own `.shprd/config.toml`:

```toml
[hooks]
after_land = 'scripts/after-land.sh'
```

The engine runs the command with `sh -c`, detached and in the repository root,
once a landing is recorded. It sets:

| Variable | Value |
|---|---|
| `SHPRD_LANDED_TASK` | the task that landed |
| `SHPRD_LANDED_COMMIT` | the integration branch's head after the landing |
| `SHPRD_INTEGRATION_BRANCH` | the branch it landed on |
| `SHPRD_REPO` | the repository root |

Rules:

- **Debounced.** Landings arrive in bursts. Each one restarts a 30 second timer;
  the command runs once, after the last, with that landing's values. A landing
  recorded by the `shprd land` command (what Accept runs) is the exception: that
  process is short-lived and a timer would die with it, so the hook runs at once,
  with no debounce. Its output goes to the same `after-land.log`. A repeated
  `shprd land` of a landing already in the log records nothing and runs nothing.
- **Detached and logged.** It runs in its own process group, so a hook that
  restarts the service outlives it. Its output is appended to `after-land.log`
  in the service's state directory; the start and the exit status are logged by
  the service.
- **Only the repository's committed file.** The command is read from
  `<repo>/.shprd/config.toml` and nowhere else. A `[hooks]` table in a person's
  own config or settings is ignored, because cloning a repository is the consent
  to its hook. It is not a setting and never shows in Settings.

## `shprd service restart`

Restarts the running service on the binary at its path. It waits until no step
is mid-write (the service keeps a marker file in its state directory while a
pass or an API-started piece of work runs), stops the recorded service, starts
one on the binary, waits for `/api/health` to answer from a different service,
and prints the old and the new version:

```
$ shprd service restart
restarted shprd: 0.1.1 -> 0.1.2
```

It exits non-zero when no healthy service answers within `--health-timeout-secs`
(90 by default). With no service running it says so and does nothing. `--binary
<PATH>` names a binary other than the one being run. While it works it leaves a
`restarting` file in the state directory, which brings a web tunnel back on the
new service and keeps the desktop's footer from starting a second service.

It is useful after any upgrade, not only after a build from source.

## This repository: `scripts/dev/self-update.sh`

shprd's own repository keeps the behaviour "update shprd after a change to it"
as project files, not as part of the app. `.shprd/config.toml` sets

```toml
[hooks]
after_land = 'scripts/dev/self-update.sh'
```

and the script, for whoever develops shprd:

1. fetches the landed commit if only the remote has it, and checks it out in a
   temporary worktree under `~/.shprd/self-update`;
2. builds `web/dist`, then `cargo build --release -p shprd` with the pinned
   toolchain (`rustup which cargo` run in the worktree) and `SHPRD_VERSION` from
   `git describe`;
3. keeps the previous binary as `~/.cargo/bin/shprd.prev` and swaps the new one
   in with one rename;
4. runs `shprd install herdr-desktop --allow-agent`, then `shprd service restart`;
5. when the health check fails, puts `shprd.prev` back and restarts again.

Only one run builds at a time; a lock that is not a folder, or has no live pid,
is stale and is cleared at once instead of waited on.
Every rustc and cargo call, build scripts and proc-macros included, runs with
`RUSTUP_TOOLCHAIN` set to the channel in the worktree's `rust-toolchain.toml`.
`SHPRD_UPDATE_LOCK_WAIT` shortens the wait for a live lock. `SHPRD_INSTALL_PATH` and `SHPRD_UPDATE_WORK`
override the install path and the work folder. A settings file that still sets
the retired `tasks.self_update` is read without error and the key is ignored.
