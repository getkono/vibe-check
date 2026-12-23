# vibe-check

- Gate: `mise run check` (fmt, typos, clippy `-D warnings`, rustdoc `-D warnings`, actionlint/shellcheck, cargo-deny bans, tests). Tests stay hermetic and offline.
- Crates: `vibe-check-core` (config, catalogue, plan, results, waivers, report; no I/O), `vibe-check-runner` (git, processes, tools, cache, parsers), `vibe-check-cli` (binaries; thin over `run`), `vibe-check-testkit` (test-only fixtures).
- Fail closed: a check that could not run, or output that could not be read, blocks. Never map an error to a pass.
- No wall clock in decisions: time-dependent logic reads the head commit's committer date. `clippy.toml` bans the clock, `HashMap`/`HashSet` and `Path`.
- Config types are `deny_unknown_fields`; a new key also needs a row in `docs/configuration.md` (a test enforces it).
- After changing the tool map or catalogue, regenerate `docs/integrations.md` with `vibe-check tools --format md`.
- Conventional Commits; release-plz cuts releases, never bump or tag by hand. Nothing goes to crates.io.
- User docs live in `README.md` and `docs/`; reasons live in module docs, not here.
