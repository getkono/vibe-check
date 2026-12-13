# Releasing

One binary is the product. Every release is one tag, `vX.Y.Z`, and one GitHub
release carrying five archives, `SHA256SUMS`, and a build-provenance
attestation for each archive. Nothing is published to crates.io.

## Channels

| Channel | How it stays current |
|---|---|
| GitHub Releases | the source of every other channel |
| `uses: getkono/vibe-check@<sha> # vX.Y.Z` | Dependabot `github-actions` bumps the pin |
| `uses: getkono/vibe-check@v0` | moves on every stable release |
| `mise use github:getkono/vibe-check` | `mise up` |
| `brew install getkono/tap/vibe-check` | `brew upgrade` (stable releases only) |

## Stable releases

1. release-plz keeps a version-bump pull request open. **A human merges it**;
   never bump the version or tag by hand.
2. On that merge, `release-plz.yml` tags `vX.Y.Z` and creates a **draft**
   release (`git_release_draft` in `release-plz.toml`), then calls
   `release-binaries.yml` in the same run.
3. `release-binaries.yml`:
   - `prepare` checks the tag is at the commit release-plz ran on and the
     release is still a draft;
   - `build` builds the five targets from that commit, after checking its
     `[workspace.package] version` equals the release version;
   - `attach` computes `SHA256SUMS`, attests every archive, and uploads both to
     the draft;
   - `publish` re-downloads the draft's assets, checks the digests and the
     attestations exactly as the action will, publishes the release as latest,
     and moves `v0`;
   - `tap` renders `dist/formula.sh` into getkono/homebrew-tap. It is a no-op
     until the `HOMEBREW_TAP_TOKEN` secret exists.

The release is published last because an immutable release accepts no assets
once it is published.

## Prereleases

Run **Release binaries** from the Actions tab on `master` with a version such
as `0.2.0-rc.1`. It commits that version into `Cargo.toml` and `Cargo.lock` on a
commit that belongs to no branch, tags it `v0.2.0-rc.1`, and runs the same
build, attest and verify jobs. The result is published as a prerelease that is
not latest; `v0` and the tap do not move. Trial workflows pin it by SHA.

## How the action finds its binary

`action.yml` reads `[workspace.package] version` from the `Cargo.toml` in its
own tree and installs `vX.Y.Z` from that release. Every release tag is cut at a
commit carrying its own version, so a tag, `v0`, and the commit SHA of either all
resolve to the same release. `dist/install.sh` then requires both:

- the archive's SHA-256 to match the release's `SHA256SUMS`, and
- `gh attestation verify --repo getkono/vibe-check --signer-workflow
  getkono/vibe-check/.github/workflows/release-binaries.yml` to pass.

The digest proves the bytes are the ones the release lists. The attestation
proves this repository's release workflow built them. Neither is skipped when
the other passes. A ref that is not a release (a branch, an unreleased commit)
fails to download; set `VIBE_CHECK_BINARY` to run a binary you built instead,
and the job summary records that nothing was verified.

## `v0`

`v0` moves only from the `publish` job, only for a stable release, and only to a
version strictly newer (`sort -V`) than the one its own tree names. Before 1.0
it carries no compatibility promise; pin a SHA for stability.

A change to the action's inputs (`config`, `args`) or to the exit codes in
`crates/vibe-check-cli/src/exit.rs` is a breaking change: its commit is marked
`!`, which before 1.0 is a minor bump and still moves `v0`, as the switch from
`config-file`/`config-inline` to `config`/`args` does. From 1.0 such a change
requires a major bump.

## If master becomes protected

Nothing in the release chain pushes to `master`. It writes only tags (`vX.Y.Z`
from release-plz, prerelease tags, and `v0` through the API) and releases, so a
ruleset or merge queue on `master` does not break it. A ruleset that restricts
**tags** would.

The merge-queue decision (#93) stands: a queue rather than "require branches up
to date", because a queue re-validates against current `master` without making a
human wait. `ci.yml` already listens for `merge_group`, which has to exist before
the queue is turned on or no queued entry ever gets its required check.

## Human-only steps

- A release-plz GitHub App (`RELEASE_PLZ_APP_ID`,
  `RELEASE_PLZ_APP_PRIVATE_KEY`), so the release-plz pull request triggers CI.
  Releases work without it.
- The `HOMEBREW_TAP_TOKEN` secret, with push access to getkono/homebrew-tap.
- Immutable releases, enabled in the repository settings.
