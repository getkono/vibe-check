# Security

vibe-check runs inside CI, over code from pull requests, so a flaw in it can
be a flaw in every repository that uses it. Please report one privately.

## Reporting a vulnerability

Use GitHub's private vulnerability reporting: **Report a vulnerability** on
the repository's [Security tab](https://github.com/getkono/vibe-check/security).
If that button is missing, open an issue asking for a private contact, and
leave the details out of it.

Include the version (`vibe-check --version`), what an attacker controls (a
pull request, a configuration file, a tool's output), and what they gain.

## Supported versions

vibe-check is pre-1.0. Only the latest release gets fixes; upgrade rather
than expecting a backport.

## Verifying a release

Every release archive is listed in the release's `SHA256SUMS` and has a
build-provenance attestation. Check both:

```sh
sha256sum --check --ignore-missing SHA256SUMS
gh attestation verify vibe-check-<version>-<target>.tar.gz \
  --repo getkono/vibe-check \
  --signer-workflow getkono/vibe-check/.github/workflows/release-binaries.yml
```

The GitHub Action does both before it runs anything, and refuses a binary
that fails either.

## What vibe-check assumes

- **The configuration is hostile.** `vibe-check.toml` is read from the pull
  request's head. Unknown keys are errors, checks are chosen from fixed
  options rather than written as commands, and every way the pull request
  weakens its own checks relative to the merge base is listed in the report.
- **Tool output is hostile.** It is read through size-bounded readers, and
  `--format github` stops workflow commands around it so a tool's output cannot
  inject annotations or step outputs.
- **Child processes get little.** Tools run without a shell, with an
  allowlisted environment rather than the runner's full one, so CI secrets are
  not passed to them by default.
- **A check that could not run blocks.** Nothing that went wrong is reported
  as a pass.

The action and this repository's workflows pin every action to a commit SHA,
pass inputs through the environment only, and do not use
`pull_request_target`.
