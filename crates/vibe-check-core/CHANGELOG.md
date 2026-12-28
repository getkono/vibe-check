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

- *(cache)* stop serving passes stored under the wrong tool version ([#290](https://github.com/getkono/vibe-check/pull/290))
- *(rust)* leave earlier runs' profiles out of `rust.coverage` ([#289](https://github.com/getkono/vibe-check/pull/289))
- *(runner)* run the pinned tools ahead of any earlier on PATH ([#288](https://github.com/getkono/vibe-check/pull/288))
- *(init)* run the generated workflow on the default branch ([#276](https://github.com/getkono/vibe-check/pull/276))
- run the pinned shellcheck in repo.actionlint ([#275](https://github.com/getkono/vibe-check/pull/275))
- run the checks that read a changed submodule under --changed
- key checks that find their own files on submodules
- *(runner)* key the result cache on executable bits
- leave out rust.test's doctest step where there is no library
- *(runner)* fail a freshness command that leaves an untracked file
- *(runner)* restore the tree after each freshness command and serialize js.install

## [0.2.0](https://github.com/getkono/vibe-check/compare/v0.1.0...v0.2.0) - 2026-12-13

### Features

- *(config)* add a read-only repo.command check that runs in the parallel waves ([#234](https://github.com/getkono/vibe-check/pull/234))
- *(rust)* check a fresh MSRV-aware resolution with rust.msrv = "fresh" or "both" ([#236](https://github.com/getkono/vibe-check/pull/236))
- *(config)* pass named host environment variables through to checks ([#220](https://github.com/getkono/vibe-check/pull/220))
- *(config)* per-scope JS package manager and check choices ([#214](https://github.com/getkono/vibe-check/pull/214))
- builtin JS/TS, Python and Go checks with fingerprinted parsers ([#145](https://github.com/getkono/vibe-check/pull/145))
- builtin Rust and repo-wide checks with fingerprinted parsers ([#138](https://github.com/getkono/vibe-check/pull/138))

### Fixes

- *(catalogue)* exempt git-generated revert commits from repo.commits ([#232](https://github.com/getkono/vibe-check/pull/232))
- *(catalogue)* let rust.coverage tolerate an unmergeable profile and keep its lcov report ([#235](https://github.com/getkono/vibe-check/pull/235))
- *(js)* run tsc from the scope's installed node_modules/.bin, not the package manager's exec ([#233](https://github.com/getkono/vibe-check/pull/233))
- *(tools)* read every mise configuration file at the root for check-tool pins ([#222](https://github.com/getkono/vibe-check/pull/222))
- *(cache)* key each check on every file its tool can read ([#229](https://github.com/getkono/vibe-check/pull/229))
- *(catalogue)* run every cargo check with --locked so none rewrites Cargo.lock ([#221](https://github.com/getkono/vibe-check/pull/221))
- *(js)* run biome at the version the project's lockfile pins ([#218](https://github.com/getkono/vibe-check/pull/218))
- *(catalogue)* run rust.coverage under the configured test runner ([#212](https://github.com/getkono/vibe-check/pull/212))
- *(baseline)* resolve symlinked roots and report a baseline that cannot run as an error ([#211](https://github.com/getkono/vibe-check/pull/211))
- *(init)* propose js test = "none" when a package.json has no test script ([#209](https://github.com/getkono/vibe-check/pull/209))
- *(js)* check a solution-style tsconfig in build mode instead of passing on zero files ([#207](https://github.com/getkono/vibe-check/pull/207))
- *(runner)* report a missing tsconfig.json or unstartable toolchain as ERROR ([#199](https://github.com/getkono/vibe-check/pull/199))
- *(rust)* fail rust.fmt when rustfmt ignores configured options; add fmt = "nightly" ([#198](https://github.com/getkono/vibe-check/pull/198))
- *(action)* never save the dependency cache from an errored run, and let a warm cache replace a cold one ([#197](https://github.com/getkono/vibe-check/pull/197))
- *(rust)* skip workspace members without a rust-version in rust.msrv ([#190](https://github.com/getkono/vibe-check/pull/190))
- *(parse)* carry the failure cause in rust.test findings ([#188](https://github.com/getkono/vibe-check/pull/188))
- *(init)* choose the JS package manager from the lockfile present ([#189](https://github.com/getkono/vibe-check/pull/189))
- *(rust)* build only libraries and binaries with the configured features in rust.msrv ([#169](https://github.com/getkono/vibe-check/pull/169))
- *(baseline)* match findings under a build script OUT_DIR across head and merge base ([#167](https://github.com/getkono/vibe-check/pull/167))
- *(init)* list test fixtures and Cargo-excluded trees in ignore-paths instead of scoping them ([#159](https://github.com/getkono/vibe-check/pull/159))
- *(config)* reject `ignore = ["repo"]` instead of accepting it as a no-op ([#153](https://github.com/getkono/vibe-check/pull/153))
- *(catalogue)* stop ty warnings from failing a baselined type check ([#149](https://github.com/getkono/vibe-check/pull/149))
- *(report)* stop workflow commands around tool output under --format github ([#147](https://github.com/getkono/vibe-check/pull/147))
- *(detect)* apply Go skip names only below the scope holding a module ([#144](https://github.com/getkono/vibe-check/pull/144))
- *(plan)* require every Go module to be its own scope ([#140](https://github.com/getkono/vibe-check/pull/140))
- *(cache)* key scoped checks on inputs they read outside their scope ([#139](https://github.com/getkono/vibe-check/pull/139))
- *(plan)* flag detected modules outside every configured scope ([#137](https://github.com/getkono/vibe-check/pull/137))
- *(weaken)* report dropped baseline opt-outs as weakening ([#134](https://github.com/getkono/vibe-check/pull/134))

### Other

- gate this repository with vibe-check built from source behind one required check ([#154](https://github.com/getkono/vibe-check/pull/154))
- short README, single-page configuration reference, slim AGENTS.md ([#151](https://github.com/getkono/vibe-check/pull/151))
- *(core)* share one path-components helper between plan and config ([#143](https://github.com/getkono/vibe-check/pull/143))
