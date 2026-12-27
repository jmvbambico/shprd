# Cutting a release

A version tag is the release. Pushing it runs `.github/workflows/release.yml`.

1. Land everything on `main` and check CI is green.
2. Tag the commit: `git tag v0.1.0` (a `-` suffix such as `v0.1.0-rc.1` makes a pre-release).
3. Push the tag: `git push origin v0.1.0`.
4. Watch the **Release** workflow. To rebuild an existing tag, run it from the Actions tab with `tag` set (`workflow_dispatch`).

## What the workflow produces

It builds `web/dist`, then `cargo build --release -p shprd -p shprd-tui` for `aarch64-apple-darwin` and `x86_64-apple-darwin`, and on native runners for `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu` (glibc 2.35, built on Ubuntu 22.04), with `SHPRD_VERSION` set to the tag without the `v`. Each target is packed as `shprd-<version>-<target>.tar.gz` holding `shprd`, `shprd-tui`, `LICENSE` and `THIRD_PARTY_NOTICES.md`. A `SHA256SUMS` file covers all four tarballs. Windows is not built: shprd does not compile there yet (see [Windows](#windows)).

A step checks that `shprd --version` prints `shprd <version>` and that the web app is inside the binary; a mismatch fails the run before anything is uploaded. The tarballs and `SHA256SUMS` are attached to the release for the tag, created as a pre-release when the tag has a `-` suffix. Re-running replaces the assets. The workflow uses only `GITHUB_TOKEN` and never pushes to a branch.

Verify a download with `shasum -a 256 -c SHA256SUMS`.

`scripts/install.sh` is attached to the release too, so `https://github.com/jmvbambico/shprd/releases/latest/download/install.sh` is always the latest one (see [The install script](#the-install-script)). Before the upload, a step runs it on the just-built tarballs.

The release is created with GitHub's generated notes (`--generate-notes`), which list merged pull request titles. They are a starting point: the workflow does not depend on any repository's pull request titles being good, and the maintainer replaces them with written release notes (edit the release on GitHub) before announcing it. No workflow change is needed.

## Before announcing a release

Do not announce a release on the workflow's green tick alone.

1. Download the tarball for your machine from the release page (and `SHA256SUMS`), then run `shasum -a 256 -c SHA256SUMS`.
2. Run the scripted check on the downloaded tarball: `scripts/clean-machine-check.sh ~/Downloads/shprd-<version>-<target>.tar.gz`. It unpacks into a temp folder, runs with a private `HOME`, XDG folders and `HERDR_APP_HOME` (it refuses to start if any equals the real one) with every `HERDR_*` and `HC_*` variable stripped, and prints one line per step: `shprd --version`, `shprd doctor`, `shprd install herdr-desktop` into the private app home (files present, keys merged), then `shprd serve` on a temp repo answering `/api/health` with the same version and serving the web app at `/`. It stops what it started and removes its temp folders. Exit 0 means every step passed.
3. Then the maintainer's own check: on a fresh macOS user account with Herdr installed, unpack the same tarball, run `shprd install herdr-desktop` and open the shprd layout in Herdr. The script cannot stand in for this: it never runs a real Herdr window.
4. After the formula pull request is merged, check the Homebrew way on a Mac: `brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd`, `brew trust jmvbambico/shprd`, then `brew install shprd` (or `brew fetch shprd` to only verify the archives) and `shprd --version` shows the new version.

## Homebrew formula

The formula lives in this repo as `Formula/shprd.rb` (Homebrew's tap layout), so there is no separate tap repository and no token. People install with:

```
brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
brew trust jmvbambico/shprd
brew install shprd
```

The `brew trust` line is required: current Homebrew refuses to load a formula from a third-party tap until it is trusted (`Refusing to load formula ... from untrusted tap`).

After the binaries are attached, the `formula` job renders `Formula/shprd.rb` from `scripts/homebrew/shprd.rb.in` with `scripts/homebrew/render.sh <tag>` (version, URLs and sha256s come from the release's `SHA256SUMS`) and opens a pull request to `main` from branch `formula/<version>`, titled `shprd <version> formula`, using only `GITHUB_TOKEN`. Merge that pull request to publish the new formula. Pre-release tags (with a `-`) skip the job.

One-time setting only the maintainer can change: **Settings › Actions › General › Workflow permissions › Allow GitHub Actions to create and approve pull requests**. Until it is ticked, the job pushes the branch, prints the rendered formula and ends with a notice telling you to tick it (then open the pull request from the branch by hand); it never fails the release.

`brew upgrade shprd` and Settings › Updates keep working for this tap: shprd decides it was installed with Homebrew from the binary living in a `Cellar`, not from a tap name.

### Download installs and the receipt

A binary unpacked from a release tarball upgrades itself (Settings › Updates, auto-update): it downloads the tarball for its OS and CPU, checks it against the release's `SHA256SUMS`, runs the new `shprd --version`, swaps `shprd` and `shprd-tui` in place (rolling back if anything fails) and restarts. shprd only replaces a binary that has a **receipt** next to it: `shprd-install.json` in the same folder, written by the install script after it copies the binaries:

```json
{"installer": "shprd-release", "version": "0.1.20", "target": "aarch64-apple-darwin"}
```

`target` is the tarball's target triple. A binary under `~/.cargo/bin` or a system package path (`/usr`, `/bin`, `/nix`, `/snap`, except `/usr/local`) is never replaced, receipt or not, and a binary with no receipt only gets the "upgrade it the way you installed it" notice. Windows has no self-upgrade yet.

### The install script

`scripts/install.sh` is the one-line install for macOS and Linux (the README's install section has the command). It needs no root. It detects the OS and CPU, downloads `shprd-<version>-<target>.tar.gz` and `SHA256SUMS` (the latest release unless `SHPRD_VERSION` is set), refuses a tarball that does not match, installs `shprd` and `shprd-tui` into `~/.local/bin` (`SHPRD_INSTALL_DIR` overrides it) and writes the receipt above. It never replaces a `shprd` that has no receipt beside it, nor installs next to a `shprd` elsewhere on `PATH` (Homebrew, cargo); it names the `brew uninstall shprd` / `cargo uninstall shprd` to run first.

`scripts/test-install.sh` tests it against a fixture release (fake binaries, real tarball layout and checksums) and runs in CI on Linux and macOS (the `installer` jobs); with a releases folder as its argument it installs real assets instead, which is how the release workflow checks the tarballs it just built.

## Windows

No Windows asset ships: shprd does not build there. Result of
`cargo check --workspace --all-targets --target x86_64-pc-windows-gnu --keep-going`
(pinned toolchain, run on macOS, 2026-12-27):

**Stopped by C dependencies.** `ring v0.17.14` and `libsqlite3-sys v0.35.0`
failed in their build scripts (`cc-rs: failed to find tool
"x86_64-w64-mingw32-gcc"`; no MinGW compiler on the checking machine). Crates
that depend on them (shprd-server, shprd-remote, shprd and others) were
therefore not type-checked, so their Unix-only code is not in the list below
and the list is a lower bound. A real check needs a MinGW toolchain, or a
Windows runner with the msvc target.

**Rust errors the compiler did report**, by crate and target (all
`std::os::unix` / Unix-only std API; errors are E0433 "cannot find `unix` in
`os`" or E0599 for `Permissions::from_mode` and `OpenOptions::mode`):

- `shprd-mux-herdr`, lib (5 errors): `src/socket.rs` (line 13 `mode`),
  `src/probe.rs:11`, `src/shell.rs` (lines 86, 100), `src/events.rs:22`.
- `shprd-mux-herdr`, lib test (16 errors): the above plus test modules in
  `src/socket.rs` (lines 252, 333, 340, 375, 378) and `src/events.rs` (lines
  547, 553, 555, 660, 672, 674).
- `shprd-git`, lib test (1 error): `src/forge.rs:1858` (`from_mode`).
- `shprd-git`, test `janitor` (2 errors): `tests/janitor.rs:934, 942`.
- `shprd-git`, test `push` (2 errors): `tests/push.rs:6, 29`.
- `shprd-core` compiled, with one warning near `src/spawn.rs:209`.

Full log: not kept in the repo; rerun the command above.

**Runtime POSIX assumptions** (from reading the code, not the compiler): hooks
and gates run through `sh -c`; agents are started in process groups; the herdr
multiplexer is reached over a Unix socket; files are written with Unix modes
(`0600`/`0700`) for secrets and scripts; `std::os::unix` is used in about 60
files across 12 crates, so more blockers are expected once the C dependencies
get past their build scripts.
