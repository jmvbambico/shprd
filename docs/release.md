# Cutting a release

A version tag is the release. Pushing it runs `.github/workflows/release.yml`.

1. Land everything on `main` and check CI is green.
2. Tag the commit: `git tag v0.1.0` (a `-` suffix such as `v0.1.0-rc.1` makes a pre-release).
3. Push the tag: `git push origin v0.1.0`.
4. Watch the **Release** workflow. To rebuild an existing tag, run it from the Actions tab with `tag` set (`workflow_dispatch`).

## What the workflow produces

It builds `web/dist`, then `cargo build --release -p shprd -p shprd-tui` for `aarch64-apple-darwin` and `x86_64-apple-darwin`, and on native runners for `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu` (glibc 2.35, built on Ubuntu 22.04), with `SHPRD_VERSION` set to the tag without the `v`. Each target is packed as `shprd-<version>-<target>.tar.gz` holding `shprd`, `shprd-tui`, `LICENSE` and `THIRD_PARTY_NOTICES.md`. A `SHA256SUMS` file covers all four tarballs. Windows is not built: shprd does not compile there yet (see the comment in the workflow).

A step checks that `shprd --version` prints `shprd <version>` and that the web app is inside the binary; a mismatch fails the run before anything is uploaded. The tarballs and `SHA256SUMS` are attached to the release for the tag, created as a pre-release when the tag has a `-` suffix. Re-running replaces the assets. The workflow uses only `GITHUB_TOKEN` and never pushes to a branch.

Verify a download with `shasum -a 256 -c SHA256SUMS`.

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
