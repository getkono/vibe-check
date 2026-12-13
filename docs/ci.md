# Running vibe-check in CI

vibe-check is one binary. The GitHub Action is a thin wrapper around it; any
other CI runs the binary directly.

Whatever runs it needs:

- **Full history.** vibe-check computes the merge base itself, so a shallow
  clone fails. Fetch with depth 0, or at least deep enough to reach the base.
- **`CI` set.** Most CI systems set it. In CI, `--skip` is rejected and a check
  that needs a merge base and has none errors instead of being skipped.
- **A required check.** An exit code cannot block a merge by itself. Make the
  vibe-check job a required status check in your branch protection, or a red
  result merges anyway.

## GitHub Actions

`vibe-check init --workflow` writes `.github/workflows/vibe-check.yml`:

```yaml
name: vibe-check

on:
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
          fetch-depth: 0
          persist-credentials: false
      - uses: getkono/vibe-check@v0
```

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
5. saves the caches, including after a failing run.

| Input | Default | Meaning |
|---|---|---|
| `config` | `vibe-check.toml` | Path to the configuration file. Its directory must be the root of a git checkout. |
| `args` | empty | Extra arguments for `vibe-check run`, split on whitespace, for example `--check rust`. |

| Output | Meaning |
|---|---|
| `version` | The vibe-check version that ran. |
| `exit-code` | `0`, `1` or `2`; empty when the binary never ran. |

Everything else belongs in `vibe-check.toml`, where it is reviewed and compared
against the merge base. Two environment variables change how the action runs:

- `VIBE_CHECK_BINARY`: an absolute path to a binary to run instead of
  downloading one, such as a build of the checked-out source. Nothing is
  verified, and the job summary says so.
- `RUST_LOG`: diagnostics on stderr.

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
  "entries": [
    { "name": "...", "paths": ["..."], "key": "...", "restore-keys": ["..."] }
  ]
}
```

Restore each entry before the run (exact `key` first, then each of
`restore-keys` as a prefix) and save it afterwards, even when the run failed.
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

## Before you push

vibe-check does not manage git hooks. If you want local feedback before a push,
call it from the hook manager you already use. Keep the hook light, because it
runs on every push:

```sh
#!/bin/sh
# .git/hooks/pre-push, or the equivalent hk, lefthook or pre-commit entry
exec vibe-check run --check rust.fmt --check rust.clippy
```

`--skip <check>` drops a slow check from a local run. It is refused in CI.
