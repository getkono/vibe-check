# Releasing

Every release is one tag, `vX.Y.Z`, and one immutable GitHub release with five
archives, `SHA256SUMS`, and a build-provenance attestation per archive. Nothing
is published to crates.io.

## Channels

| Channel | How it stays current |
|---|---|
| GitHub Releases | the source of every other channel |
| `uses: getkono/vibe-check@<sha> # vX.Y.Z` | Dependabot `github-actions` bumps the pin |
| `uses: getkono/vibe-check@v0` | moves on every stable release |
| `mise use github:getkono/vibe-check` | `mise up` |
| `brew install getkono/tap/vibe-check` | `brew upgrade` (stable releases only) |

The action reads `[workspace.package] version` from its own tree and installs
that release, so a tag, `v0`, and either one's commit SHA all resolve to the
same binary. [CI](ci.md#github-actions) describes how it verifies it.

## Stable release

1. release-plz keeps a version-bump pull request open. A human merges it.
   Never bump the version or push a tag by hand.
2. `release-plz.yml` tags `vX.Y.Z`, creates a **draft** release, and calls
   `release-binaries.yml`, which:
   - checks the tag is at the commit release-plz ran on;
   - builds the five targets, after checking the workspace version equals
     the release version;
   - uploads the archives, `SHA256SUMS` and attestations to the draft;
   - re-downloads them, verifies them the way the action does, publishes the
     release as latest, and moves `v0`;
   - pushes the Homebrew formula to getkono/homebrew-tap.

The release is published last because an immutable release accepts no new
assets once it is published.

Before 1.0, a `feat` bumps the minor version and a `fix` the patch. release-plz
reads the last release from the highest `vX.Y.Z` tag. `master`'s history was
rewritten after `v0.2.0`, so the pull request job points that tag at the
matching rewritten commit in its own clone; the remote tag never moves.

## Prerelease

Run **Release binaries** from the Actions tab on `master` with a version such
as `0.2.0-rc.1`. It commits that version on a commit no branch points to, tags
it, and runs the same build, attest and verify jobs. The result is a
prerelease, not latest; `v0` and the tap do not move.

## Breaking changes

Changing the action's inputs (`config`, `args`), the exit codes, or the
configuration format is breaking: mark the commit `!`. Before 1.0 that is a
minor bump and still moves `v0`; from 1.0 it needs a major bump.

## One-time setup (humans only)

These need repository or organisation admin rights and are not automated.

1. **Immutable releases.** In the repository's Settings → General, under
   *Releases*, enable release immutability. Without it a published release's
   assets can still be replaced after the fact.
2. **`HOMEBREW_TAP_TOKEN`.** Create a fine-grained personal access token
   scoped to getkono/homebrew-tap with *Contents: read and write*, then add it
   under Settings → Secrets and variables → Actions as `HOMEBREW_TAP_TOKEN`.
   Until it exists the tap job does nothing.
3. **release-plz GitHub App** (optional). Set the `RELEASE_PLZ_APP_ID`
   variable and the `RELEASE_PLZ_APP_PRIVATE_KEY` secret so the release pull
   request triggers CI.
   Releases work without it.

4. **Protect `master`.** A ruleset on the default branch that requires one
   status check, **`Required checks`** from GitHub Actions, and merges through
   a merge queue. That job in `ci.yml` passes only when every other job did,
   including `vibe-check`, which builds the tool from the commit under test and
   runs it on this repository. Require that one check, not each job, so a
   renamed or added job cannot drop out of the requirement.

## Master's protection

Nothing in the release chain pushes to `master`; it writes tags and releases
only. The ruleset and merge queue on `master` do not affect it, but a ruleset
that restricts tags would.

The merge queue, rather than "require branches to be up to date", is what keeps
two green pull requests from merging into a red `master`: the queue re-runs
`ci.yml` on each pull request merged onto the current `master` and the entries
ahead of it, without making anyone wait. `ci.yml` runs on `merge_group` for
that reason; without the trigger, queued pull requests never get their
required check.
