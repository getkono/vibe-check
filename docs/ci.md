# Running vibe-check in CI

vibe-check is one binary. The GitHub Action is a thin wrapper around it; any
other CI runs the binary directly.

Whatever runs it needs:

- **Full history.** vibe-check computes the merge base itself, so a shallow
  clone fails. Fetch with depth 0, or at least deep enough to reach the base.
- **`CI` set.** Most CI systems set it. In CI, `--skip` and `--changed` are
  rejected, and a check that needs a merge base and has none errors instead of
  being skipped.
- **A required check.** An exit code cannot block a merge by itself. Make the
  vibe-check job a required status check in your branch protection, or a red
  result merges anyway.

A run leaves the tracked files as it found them. Tools provisioned through mise
run with `MISE_LOCKFILE=false` and `MISE_NO_HOOKS=1`, so mise neither rewrites
`mise.lock` nor runs the `[hooks]` of your mise configuration. A tracked file
that changes anyway while checks run is an ERROR, `vibe-check.tree`, naming the
file and the checks that ran meanwhile; vibe-check does not revert it. Around a
wave that runs a `[[repo.command]]`, an untracked file that is not ignored and
appears or changes is an ERROR too; builtin checks' untracked output
(`target/`, `__pycache__/`) is not.
`[[repo.freshness]]` commands, which rewrite files on purpose, are exempt:
their own check fails, and the tracked files they changed that had no
uncommitted changes are [restored](configuration.md#repofreshness). Every other
file they wrote stays as they left it. `--fix` is exempt too. mise cannot
run locked mode with lockfiles off, so a repository whose mise configuration
sets `locked = true` gets an ERROR on every check that needs a tool from mise;
vibe-check does not switch locked mode off for you. Remove it, or run with
`--tools path` and provision the tools yourself.

## GitHub Actions

`vibe-check init --workflow` writes `.github/workflows/vibe-check.yml`:

```yaml
name: vibe-check

on:
  # A run on the default branch saves the caches that pull requests restore.
  push:
    branches:
      - "main"
  pull_request:
  merge_group:

permissions:
  contents: read

jobs:
  vibe-check:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
        with:
          # vibe-check computes the merge base itself, so it needs history.
          fetch-depth: 0
          persist-credentials: false
      # Pin this to a release commit SHA; `v0` is the moving major tag.
      - uses: getkono/vibe-check@v0
        with:
          # A pull request names its own base branch; the other events do not.
          args: ${{ github.event_name != 'pull_request' && '--base origin/main' || '' }}
```

`init` writes your default branch where this shows `main`: the one
`origin/HEAD` records, or a guess it tells you about. A push and a merge group
name no base branch, so the workflow passes one; on the default branch the
merge base is then the pushed commit itself, and nothing counts as changed.

Pin `getkono/vibe-check` to a release commit SHA (`@<sha> # v0.2.0`) and let
Dependabot's `github-actions` updater move it. `@v0` follows every stable
release and carries no compatibility promise before 1.0.

The action:

1. installs mise, which provisions the check tools;
2. downloads the vibe-check release that matches the action's ref, and refuses
   it unless its SHA-256 matches the release's `SHA256SUMS` and
   `gh attestation verify` confirms this repository's release workflow built
   it;
3. restores the dependency and result caches that `vibe-check ci cache-spec`
   names;
4. runs `vibe-check run --format github`, which annotates findings on the diff
   and writes a job summary;
5. saves the caches, including after a run where a check failed, as the
   next section describes.

### How the action caches

GitHub scopes a cache to the ref that saved it: a pull request can restore its
own entries, and those of the branch it targets and of the default branch, but
never another pull request's.
The `push` trigger on the default branch is therefore what warms a pull
request's first run. Without it, the first run of every pull request starts
cold.

The **result cache** is keyed on the head commit and saved after every run
that reached the binary. It holds results, not what an install leaves on
disk, so an install (`js.install`, `python.sync`) is served from it only when
every check that requires it is too; when any of them runs, the install runs
first in the same invocation.

The **dependency cache** (the build and tool directories `ci cache-spec`
names) is saved under a key of the form
`vibe-check-deps-<os>-<arch>-mise<version>-<inputs>-<selection>-run<run id>-<attempt>`,
where `<inputs>` hashes the lockfiles and pins the spec's keys hash, and
`<selection>` is `all`, or a hash of the `--check` values in `args` when a job
runs only some checks. It is restored by prefix, newest first: an entry for
the same inputs and selection (`…-<inputs>-<selection>-run`), else the newest
entry for the same inputs under any selection, else the newest entry for any
inputs. Because the key is scoped to the run, a later save always takes
precedence over an earlier one, so a cold entry is replaced rather than
restored forever. Because it is scoped to the selection, a light job such as
`--check rust.fmt`, which builds nothing, never saves the entry a full run
treats as its own.

A run saves the dependency cache only when all of these hold:

- [`cache.save-dependencies`](configuration.md#cache) allows it: `"always"`,
  the default, or `"default-branch"` on a run of the default branch.
- vibe-check exited 0 or 1. Exit 2 means the configuration was rejected and
  nothing ran.
- No check ended in ERROR, waived or not. A check that could not run built
  nothing, and its near-empty directories would be restored by every later
  run; a waiver changes whether the error blocks, not that. The binary writes
  this count (`errored`) to the step's outputs itself, from the report.
- At least one check ran a tool (`executed`), rather than every result being
  served from the result cache.
- The restore did not already match an entry for the same inputs and
  selection. That entry was saved by a run of the same checks that met every
  rule above, so saving again would only duplicate it.

So each set of inputs normally gets one entry per selection, written by the
first run of it that meets them; a matrix split into N jobs keeps N entries.
Concurrent first runs can each save one, and a pull request whose inputs
differ from its base branch saves its own entry, which only that pull request
and its later runs can restore, unless `cache.save-dependencies` is
`"default-branch"`. GitHub caps each repository's caches at 10 GB
and evicts the least recently used entries beyond that, and any entry not
read for 7 days. Entries for superseded lockfiles stop being restored once a
newer one exists, so eviction takes them first. An entry saved before this
scheme existed is never matched by the same-inputs prefix; it can still be
restored as the cross-inputs fallback until the first run that saves replaces it.

| Input | Default | Meaning |
|---|---|---|
| `config` | `vibe-check.toml` | Path to the configuration file. Its directory must be the root of a git checkout. |
| `args` | empty | Extra arguments for `vibe-check run`, split on whitespace, for example `--check rust`. |

| Output | Meaning |
|---|---|
| `version` | The vibe-check version that ran. |
| `exit-code` | `0`, `1` or `2`; empty when the binary never ran. |
| `coverage-lcov` | The lcov reports `rust.coverage` wrote in this run, one path per line relative to the workspace (`target/lcov.info` in each Rust scope). Empty when it did not run, including when its result came from the result cache. |

To keep the coverage report, upload it whenever there is one:

```yaml
- uses: getkono/vibe-check@v0
  id: vibe-check
- if: always() && steps.vibe-check.outputs.coverage-lcov != ''
  uses: actions/upload-artifact@v6 # pin a commit SHA in practice
  with:
    name: lcov
    path: ${{ steps.vibe-check.outputs.coverage-lcov }}
```

Everything else belongs in `vibe-check.toml`, where it is reviewed and compared
against the merge base. Two environment variables change how the action runs:

- `VIBE_CHECK_BINARY`: an absolute path to a binary to run instead of
  downloading one, such as a build of the checked-out source. Nothing is
  verified, and the job summary says so.
- `RUST_LOG`: diagnostics on stderr.

### Several operating systems

One `vibe-check.toml` serves a matrix. Every check runs in every job, except a
`[[repo.command]]` limited with
[`platforms`](configuration.md#repocommand), which the other jobs report as
skipped:

```yaml
jobs:
  vibe-check:
    strategy:
      fail-fast: false
      matrix:
        os: [ubuntu-latest, macos-latest]
    runs-on: ${{ matrix.os }}
```

A command limited to a platform that no job runs on is checked nowhere, and no
single run can tell. Each report lists every limited command under Notices, so
compare those with your matrix, and make each job a required check.

## Other CI systems

Install the binary from a release, verify it, then cache and run:

```sh
version=0.2.0                     # the release to install
target=x86_64-unknown-linux-musl
asset="vibe-check-${version}-${target}.tar.gz"
gh release download "v${version}" --repo getkono/vibe-check \
  --pattern "$asset" --pattern SHA256SUMS
sha256sum --check --ignore-missing SHA256SUMS
gh attestation verify "$asset" --repo getkono/vibe-check \
  --signer-workflow getkono/vibe-check/.github/workflows/release-binaries.yml
mkdir -p "$HOME/.local/bin"
tar -xzf "$asset" --strip-components=1 -C "$HOME/.local/bin" \
  "vibe-check-${version}-${target}/vibe-check"
```

Run both checks: the digest proves the bytes are the ones the release lists,
and the attestation proves this repository's release workflow built them.

Release targets are `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`,
`x86_64-apple-darwin`, `aarch64-apple-darwin` and `x86_64-pc-windows-msvc`.
Where mise is available, `mise use github:getkono/vibe-check@0.2.0` does the
download for you.

**Caching.** `vibe-check ci cache-spec` prints the directories worth caching
and their keys as JSON:

```json
{
  "version": 1,
  "save-dependencies": "always",
  "entries": [
    { "name": "...", "paths": ["..."], "key": "...", "restore-keys": ["..."] }
  ]
}
```

Restore each entry before the run (exact `key` first, then each of
`restore-keys` as a prefix) and save it afterwards, even when a check failed,
but not when one ended in ERROR (`--format json` reports each outcome): such a
run built nothing worth restoring. A key that never changes keeps the first
entry saved under it, so prefer the run-scoped scheme the action uses.
`save-dependencies` repeats the configuration's `cache.save-dependencies`, for
you to apply to every entry but `results`.
Keys hash lockfiles, toolchain pins and the tool map, never the time. Set
`VIBE_CHECK_CACHE_DIR` to the same directory for `ci cache-spec` and for `run`
so the result cache lands where you cache it.

**Running.**

```sh
vibe-check run --base origin/main
```

`--base` defaults to `origin/$GITHUB_BASE_REF` and then to the repository's
main branch; outside GitHub, pass it. `--format json` prints the report as
JSON for further processing.

With `--format human` (the default) and `--format github`, one line on stderr
gives each check's outcome as soon as that check ends, in the order they end.
The report on stdout still comes once, after the last check, sorted by check
id. `--format json` writes no such lines.

## Git hooks

vibe-check does not install or manage git hooks. Call it from the hook manager
you already use, and the hooks read the same `vibe-check.toml` as CI:

| Hook | Command | What it checks |
|---|---|---|
| `commit-msg` | `vibe-check commit-msg <file>` | One message, as `repo.commits` will check the commit. |
| `pre-commit` | `vibe-check run --changed` | The checks that the uncommitted changes touch. |
| `pre-push` | `vibe-check run --changed --range <from>..<to>` | The commits being pushed, and the checks they touch. |

**`commit-msg`** reads the message as git will record it, without comment lines
and what is below the scissors line, and applies your `.convco`. It exits 0
without checking when `repo.commits` is off, while a merge is in progress, and
for git's own revert template. It applies no waiver.

**`--changed`** skips each check whose [trigger](configuration.md#triggers) the
change does not match, and the report says why. A run that touches nothing
starts no tool. The rule is approximate, so CI refuses `--changed`, as it
refuses `--skip`, and runs everything. Without `--range`, the change is
everything that differs from `HEAD`: staged, unstaged, and untracked files that
are not ignored.

**`--range`** makes `repo.commits` check exactly the commits that `<to>` has and
`<from>` does not, instead of all those since the merge base with your main
branch. `<to>` must be `HEAD`, because every other check reads the working tree;
to push another branch, check it out first.

**The working tree is what gets checked**, not the index and not the pushed
commits. If you stage part of your changes, a hook also checks the rest unless
the hook manager sets it aside: hk does with `stash = "git"`, and pre-commit
does for changes to tracked files. lefthook sets aside only the unstaged part
of partly staged files, and a plain git hook nothing.

**`--fix`** rewrites files but stages nothing. hk and lefthook stage what it
fixed, as below. It fixes every file a check covers, not only the staged ones,
so any unstaged change left in place is rewritten too.

Name the checks that are quick enough for each hook with `--check`, or drop a
slow one with `--skip`.

### hk

This needs hk 1.43 or later, which can hand a step what git tells the hook.
`pre-push` runs the script [below](#a-pre-push-script), saved as
`scripts/pre-push.sh`.

```pkl
hooks {
    ["commit-msg"] {
        steps {
            ["vibe-check"] { check = "vibe-check commit-msg {{commit_msg_file}}" }
        }
    }
    ["pre-commit"] {
        fix = true
        stash = "git"
        steps {
            ["vibe-check"] {
                check = "vibe-check run --changed --check rust.fmt --check rust.clippy"
                fix = "vibe-check run --changed --fix --check rust.fmt --check rust.clippy"
                stage = List("**/*.rs")
            }
        }
    }
    ["pre-push"] {
        steps {
            ["vibe-check"] {
                check = "sh scripts/pre-push.sh"
                stdin = "{{hook_stdin}}"
            }
        }
    }
}
```

### A pre-push script

git tells a `pre-push` hook what it is pushing on standard input. Save this as
`.git/hooks/pre-push`, or in the repository for hk and lefthook to run:

```sh
#!/bin/sh
status=0
while read -r _ to ref from; do
  case $ref in refs/heads/*) ;; *) continue ;; esac # a tag
  case $to in *[!0]*) ;; *) continue ;; esac        # deletes the branch
  case $from in *[!0]*) ;; *) from=origin/main ;; esac # a new branch
  vibe-check run --changed --range "$from..$to" || status=1
done
exit "$status"
```

### lefthook

lefthook skips a `pre-push` job when the push changes no file, so an empty
commit's message is left to `commit-msg` and CI.

```yaml
commit-msg:
  jobs:
    - run: vibe-check commit-msg {1}
pre-commit:
  jobs:
    - run: vibe-check run --changed --fix --check rust.fmt --check rust.clippy
      stage_fixed: true
pre-push:
  jobs:
    - run: sh scripts/pre-push.sh
      use_stdin: true
```

### pre-commit

pre-commit does not stage fixes, so this only checks. It passes the message
file to a `commit-msg` hook itself.

It gives a `pre-push` hook only one of the refs being pushed, and does not
leave out tags. Pushing a tag on a commit other than `HEAD` can therefore be
refused as a range that does not end at `HEAD`; push such a tag on its own with
`SKIP=vibe-check-push`.

```yaml
default_install_hook_types: [commit-msg, pre-commit, pre-push]
repos:
  - repo: local
    hooks:
      - id: vibe-check-message
        name: vibe-check commit message
        language: system
        stages: [commit-msg]
        entry: vibe-check commit-msg
      - id: vibe-check-changed
        name: vibe-check changed files
        language: system
        stages: [pre-commit]
        always_run: true
        pass_filenames: false
        entry: vibe-check run --changed --check rust.fmt --check rust.clippy
      - id: vibe-check-push
        name: vibe-check pushed commits
        language: system
        stages: [pre-push]
        always_run: true
        pass_filenames: false
        entry: sh -c 'vibe-check run --changed --range "$PRE_COMMIT_FROM_REF..$PRE_COMMIT_TO_REF"'
```
