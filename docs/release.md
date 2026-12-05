# Cutting a release

A version tag is the release. Pushing it runs `.github/workflows/release.yml`.

1. Land everything on `main` and check CI is green.
2. Tag the commit: `git tag v0.1.0` (a `-` suffix such as `v0.1.0-rc.1` makes a pre-release).
3. Push the tag: `git push origin v0.1.0`.
4. Watch the **Release** workflow. To rebuild an existing tag, run it from the Actions tab with `tag` set (`workflow_dispatch`).

## What the workflow produces

It builds `web/dist`, then `cargo build --release -p shprd -p shprd-tui` for `aarch64-apple-darwin` and `x86_64-apple-darwin` with `SHPRD_VERSION` set to the tag without the `v`. Each target is packed as `shprd-<version>-<target>.tar.gz` holding `shprd`, `shprd-tui`, `LICENSE` and `THIRD_PARTY_NOTICES.md`. A `SHA256SUMS` file covers the tarballs.

A step checks that `shprd --version` prints `shprd <version>` and that the web app is inside the binary; a mismatch fails the run before anything is uploaded. The tarballs and `SHA256SUMS` are attached to the release for the tag, created as a pre-release when the tag has a `-` suffix. Re-running replaces the assets. The workflow uses only `GITHUB_TOKEN` and never pushes to a branch.

Verify a download with `shasum -a 256 -c SHA256SUMS`.

## Before announcing a release

Do not announce a release on the workflow's green tick alone.

1. Download the tarball for your Mac from the release page (and `SHA256SUMS`), then run `shasum -a 256 -c SHA256SUMS`.
2. Run the scripted check on the downloaded tarball: `scripts/clean-machine-check.sh ~/Downloads/shprd-<version>-<target>.tar.gz`. It unpacks into a temp folder, runs with a private `HOME`, XDG folders and `HERDR_APP_HOME` (it refuses to start if any equals the real one) with every `HERDR_*` and `HC_*` variable stripped, and prints one line per step: `shprd --version`, `shprd doctor`, `shprd install herdr-desktop` into the private app home (files present, keys merged), then `shprd serve` on a temp repo answering `/api/health` with the same version and serving the web app at `/`. It stops what it started and removes its temp folders. Exit 0 means every step passed.
3. Then the maintainer's own check: on a fresh macOS user account with Herdr installed, unpack the same tarball, run `shprd install herdr-desktop` and open the shprd layout in Herdr. The script cannot stand in for this: it never runs a real Herdr window.

## Homebrew tap

After the binaries are attached, the `homebrew` job renders `packaging/homebrew/shprd.rb` with `packaging/homebrew/render.sh <tag>` (version, URLs and sha256s come from the release's `SHA256SUMS`) and pushes it to `Formula/shprd.rb` in the tap repository `jmvbambico/homebrew-shprd`. People then install with `brew install jmvbambico/shprd/shprd`.

Two one-time steps only the maintainer can do:

1. Create the public repository `jmvbambico/homebrew-shprd` (with at least one commit, such as a README, so the default branch exists).
2. Add a repository secret named `HOMEBREW_TAP_TOKEN` to `jmvbambico/shprd`: a fine-grained personal access token with **Contents: Read and write** on the `homebrew-shprd` repository only.

Until the secret exists the job is skipped with a notice in the run summary; it never fails the release.
