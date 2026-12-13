# vibe-check

One command that runs the checks your CI workflows keep re-implementing: format,
lint, test, docs, supply chain, and repository hygiene, for Rust, JS/TS, Python
and Go. It finds the ecosystems in a repository, runs a well-chosen tool for
each check with caching, and prints one report.

It is the same binary on your laptop and in CI, so both run the same checks
with the same tool versions.

## Quickstart

```console
mise use -g github:getkono/vibe-check   # or: brew install getkono/tap/vibe-check
vibe-check init --workflow              # writes vibe-check.toml and a GitHub workflow
vibe-check                              # runs every configured check
```

In GitHub Actions (`init --workflow` writes this for you):

```yaml
- uses: actions/checkout@v7
  with:
    fetch-depth: 0          # vibe-check computes the merge base itself
    persist-credentials: false
- uses: getkono/vibe-check@v0   # pin a release commit SHA in practice
```

## What it does

- **Explicit configuration.** `vibe-check.toml` picks each check from a fixed
  list of options. A detected ecosystem with no section is an error, not a
  silent skip.
- **Fail closed.** A check that could not run blocks, just like one that
  failed.
- **Bail-outs that show.** Waivers with an expiry date, a one-commit trailer,
  and baselines for findings that predate the pull request. Each one is
  printed in the report.
- **Fast reruns.** Results are cached on their inputs, and `vibe-check ci
  cache-spec` tells any CI what to cache.

## Exit codes

| Code | Meaning |
|---|---|
| `0` | Nothing blocks. |
| `1` | A check failed or could not run, or vibe-check itself failed. |
| `2` | The configuration or command line was rejected. |

## Documentation

- [Configuration](docs/configuration.md): every key of `vibe-check.toml`.
- [Integrations](docs/integrations.md): every check and tool, with versions.
- [CI](docs/ci.md): the GitHub Action, other CI systems, and a pre-push hook.
- [Releasing](docs/releasing.md): release channels and how they stay current.
- [Security](SECURITY.md): reporting a vulnerability, and how releases are
  verified.

vibe-check is pre-1.0: the configuration format may change between minor
versions.

## License

MIT. See [LICENSE](LICENSE).
