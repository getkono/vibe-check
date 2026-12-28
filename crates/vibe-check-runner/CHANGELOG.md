# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.0](https://github.com/getkono/vibe-check/compare/v0.2.0...v0.3.0) - 2026-12-28

### Features

- *(cache)* let only the default branch save the dependency cache ([#294](https://github.com/getkono/vibe-check/pull/294))
- *(rust)* mutation-test the changed lines ([#285](https://github.com/getkono/vibe-check/pull/285))
- *(rust)* check the workspace for other target triples ([#284](https://github.com/getkono/vibe-check/pull/284))
- *(rust)* test at the MSRV, with newer toolchains for named features ([#283](https://github.com/getkono/vibe-check/pull/283))
- *(rust)* limit what `rust.coverage` measures ([#282](https://github.com/getkono/vibe-check/pull/282))
- *(config)* limit a `[[repo.command]]` to named platforms ([#280](https://github.com/getkono/vibe-check/pull/280))
- *(config)* give `[[repo.command]]` the merge base ([#279](https://github.com/getkono/vibe-check/pull/279))
- *(rust)* add no-default-features legs, each-feature and bench builds ([#277](https://github.com/getkono/vibe-check/pull/277))
- show each check's outcome on stderr as it finishes
- support local git hooks with commit-msg, run --changed and run --range
- add rust.leg for feature legs of rust.test and rust.clippy
- add rust.test-leaks to fail tests that leave scratch paths behind
- add rust.rustflags to set compiler flags for every Rust check
- let a repo.command start first in its group and carry a description

### Fixes

- *(runner)* keep `CARGO_HOME` where only a value has an `unset` line ([#293](https://github.com/getkono/vibe-check/pull/293))
- *(runner)* run the pinned cargo subcommand ahead of cargo's home ([#291](https://github.com/getkono/vibe-check/pull/291))
- *(runner)* run the pinned tools ahead of any earlier on PATH ([#288](https://github.com/getkono/vibe-check/pull/288))
- *(runner)* record shellcheck's and govulncheck's own versions ([#278](https://github.com/getkono/vibe-check/pull/278))
- *(init)* run the generated workflow on the default branch ([#276](https://github.com/getkono/vibe-check/pull/276))
- run the checks that read a changed submodule under --changed
- *(runner)* see a change in a submodule set to ignore = all
- key checks that find their own files on submodules
- *(runner)* key the result cache on executable bits
- pass the workflow linters where there is no workflow
- *(runner)* refuse resolver-1 legs over members of a [project] root
- leave out rust.test's doctest step where there is no library
- *(runner)* key the result cache on a submodule's state
- *(runner)* honour a repository's own git signing in checks
- *(ci)* make the mise isolation test hermetic and check spelling before a push
- *(runner)* fail a freshness command that leaves an untracked file
- *(runner)* apply the repository's mise [env] to commands mise does not run
- *(runner)* restore the tree after each freshness command and serialize js.install

### Other

- *(runner)* cover a forced TMPDIR and cut-off output from mise env
- *(runner)* cover a relative XDG_CONFIG_HOME on a signing host
- *(runner)* compare the temporary directory with the inherited one

## [0.2.0](https://github.com/getkono/vibe-check/compare/v0.1.0...v0.2.0) - 2026-12-13

### Features

- *(config)* add a read-only repo.command check that runs in the parallel waves ([#234](https://github.com/getkono/vibe-check/pull/234))
- *(rust)* check a fresh MSRV-aware resolution with rust.msrv = "fresh" or "both" ([#236](https://github.com/getkono/vibe-check/pull/236))
- *(config)* pass named host environment variables through to checks ([#220](https://github.com/getkono/vibe-check/pull/220))
- *(config)* per-scope JS package manager and check choices ([#214](https://github.com/getkono/vibe-check/pull/214))
- builtin JS/TS, Python and Go checks with fingerprinted parsers ([#145](https://github.com/getkono/vibe-check/pull/145))
- builtin Rust and repo-wide checks with fingerprinted parsers ([#138](https://github.com/getkono/vibe-check/pull/138))

### Fixes

- *(runner)* name builtin checks in the same wave as possible writers of an untracked file ([#240](https://github.com/getkono/vibe-check/pull/240))
- *(catalogue)* exempt git-generated revert commits from repo.commits ([#232](https://github.com/getkono/vibe-check/pull/232))
- *(runner)* run an install whenever a check that requires it misses the cache ([#238](https://github.com/getkono/vibe-check/pull/238))
- *(js)* run tsc from the scope's installed node_modules/.bin, not the package manager's exec ([#233](https://github.com/getkono/vibe-check/pull/233))
- *(tools)* read every mise configuration file at the root for check-tool pins ([#222](https://github.com/getkono/vibe-check/pull/222))
- *(cache)* key each check on every file its tool can read ([#229](https://github.com/getkono/vibe-check/pull/229))
- *(catalogue)* run every cargo check with --locked so none rewrites Cargo.lock ([#221](https://github.com/getkono/vibe-check/pull/221))
- *(js)* run biome at the version the project's lockfile pins ([#218](https://github.com/getkono/vibe-check/pull/218))
- *(git)* list a submodule path that changes type as changed instead of failing the change listing ([#216](https://github.com/getkono/vibe-check/pull/216))
- *(baseline)* check out the head's submodules in the merge-base worktree ([#213](https://github.com/getkono/vibe-check/pull/213))
- *(catalogue)* run rust.coverage under the configured test runner ([#212](https://github.com/getkono/vibe-check/pull/212))
- *(baseline)* resolve symlinked roots and report a baseline that cannot run as an error ([#211](https://github.com/getkono/vibe-check/pull/211))
- *(tools)* set MISE_CEILING_PATHS from the tree each plan runs in ([#208](https://github.com/getkono/vibe-check/pull/208))
- *(js)* check a solution-style tsconfig in build mode instead of passing on zero files ([#207](https://github.com/getkono/vibe-check/pull/207))
- *(tools)* leave tracked files alone when provisioning through mise ([#206](https://github.com/getkono/vibe-check/pull/206))
- *(tools)* read every mise configuration file when resolving a bun or pnpm pin ([#204](https://github.com/getkono/vibe-check/pull/204))
- *(tools)* provision bun and pnpm through mise when the repository pins neither ([#201](https://github.com/getkono/vibe-check/pull/201))
- *(runner)* report a missing tsconfig.json or unstartable toolchain as ERROR ([#199](https://github.com/getkono/vibe-check/pull/199))
- *(rust)* fail rust.fmt when rustfmt ignores configured options; add fmt = "nightly" ([#198](https://github.com/getkono/vibe-check/pull/198))
- *(action)* never save the dependency cache from an errored run, and let a warm cache replace a cold one ([#197](https://github.com/getkono/vibe-check/pull/197))
- *(rust)* skip workspace members without a rust-version in rust.msrv ([#190](https://github.com/getkono/vibe-check/pull/190))
- *(parse)* carry the failure cause in rust.test findings ([#188](https://github.com/getkono/vibe-check/pull/188))
- *(runner)* accept a root whose parent holds the path-list separator under --tools path ([#187](https://github.com/getkono/vibe-check/pull/187))
- *(exec)* leave TZ unset in checks so they see the host's own timezone ([#183](https://github.com/getkono/vibe-check/pull/183))
- *(runner)* probe and run tools without installing the repository's whole mise toolset ([#170](https://github.com/getkono/vibe-check/pull/170))
- *(exec)* turn git signing off in checks instead of forwarding the agent ([#173](https://github.com/getkono/vibe-check/pull/173))
- *(vcs)* open SHA-256 object-format repositories ([#166](https://github.com/getkono/vibe-check/pull/166))
- *(runner)* provision the Rust toolchain once before checks fan out ([#161](https://github.com/getkono/vibe-check/pull/161))
- *(detect)* apply Go skip names only below the scope holding a module ([#144](https://github.com/getkono/vibe-check/pull/144))
- *(cache)* key scoped checks on inputs they read outside their scope ([#139](https://github.com/getkono/vibe-check/pull/139))
- *(runner)* filter baseline input files to those at the merge base ([#135](https://github.com/getkono/vibe-check/pull/135))

### Other

- gate this repository with vibe-check built from source behind one required check ([#154](https://github.com/getkono/vibe-check/pull/154))
