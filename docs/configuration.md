# Configuration

vibe-check reads one file, `vibe-check.toml`, at the repository root. This page
documents every key. `vibe-check schema` prints the same thing as JSON Schema,
and a test fails when a key or option exists in the schema but not here.

`vibe-check init` writes a complete file for the ecosystems it detects, with
every default spelled out. A manifest under a directory named `fixtures`,
`testdata` or `__fixtures__`, or under a path the root `Cargo.toml` lists in
`[workspace] exclude`, is treated as a test fixture: `init` writes that tree to
`ignore-paths` instead of scoping it, and names it in its output. At run time
only `ignore-paths` decides, so edit the list if `init` guessed wrong.

`init` picks `js.package-manager` from the lockfile tracked in each JS scope,
or the nearest directory above it: `bun.lock` or `bun.lockb` for bun,
`pnpm-lock.yaml` for pnpm, `package-lock.json` for npm. A scope with none
falls back to the `packageManager` field of its `package.json`, and only then
to `"bun"`. When scopes disagree, `init` writes the most common choice to
`js.package-manager`, gives each scope that uses another its own
`package-manager`, and says so in its output and in a comment above the key.

`init` writes `js.test = "script"` when any JS scope's `package.json` has a
`test` script; the placeholder `npm init` writes
(`echo "Error: no test specified" && exit 1`) counts as none. Each scope
without one gets its own `test = "none"`, and when no scope has one `js.test`
is `"none"`. Either way `init` names the scopes without one in its output and
in a comment above the key, and leaves it to you to add the script and switch
it back.

```toml
version = 1

[rust]
test = "nextest"
features = "all"

[js]
package-manager = "pnpm"
[[js.scope]]
path = "web"

[repo]
actions = ["actionlint", "zizmor"]
shell = ["shellcheck", "shfmt"]

[[waive]]
check = "rust.advisories"
reason = "RUSTSEC-2026-0001 has no fixed release yet, #12"
until = 2027-01-15
```

## Rules

- **Unknown keys are errors.** So is an option that is not listed below. A
  misspelt key that was silently ignored would turn a check off without anyone
  noticing.
- **Choices, not commands.** Each check is picked from a fixed set of options.
  You never write a command line or a tool version. Tool versions come from the
  tool map built into vibe-check ([integrations](integrations.md)); a version
  pinned in your own mise configuration at the repository root wins, and so
  does a check tool your package declares as a dependency, at the version its
  lockfile pins
  ([Tools your package declares](#tools-your-package-declares)), which wins
  over a mise pin of the same tool. The root's mise configuration is every
  file mise itself reads there, listed in
  [Package manager versions](#package-manager-versions): `.tool-versions`,
  `mise.toml`, `.mise.toml`, the `.config/mise` and `conf.d` files, the
  `.local` files and the `MISE_ENV` files, the one mise takes the version
  from winning. The version each tool reported is in the result's `tools` in
  the JSON report, and a new version misses the result cache. Every key in a
  `[tools]` table, and every tool in `.tool-versions`, must be a mise tool
  spec (`NAME` or `BACKEND:NAME`, never starting with `-`), or vibe-check
  exits 2 naming the file. So does a pin file that cannot be read or parsed,
  is larger than 1 MiB or is linked outside the repository, a `conf.d`
  directory holding more than 1,000 entries, and a `MISE_ENV` holding `/`,
  `\`, `..` or a glob character, with or without mise on PATH. mise
  configuration outside the repository, in your home directory or any
  directory above the repository root, is not applied to checks.
- **The tools mise provides come first on `PATH`.** Under mise, a program that a
  check's program runs in turn, such as the `cargo-nextest` that `cargo nextest`
  runs, is the one mise provides, even if another is in a directory before
  mise's shims on your `PATH`. vibe-check sets `MISE_ACTIVATE_AGGRESSIVE=1` on
  the mise commands it runs, `mise env` included. cargo looks for a subcommand
  in `$CARGO_HOME/bin` before all of `PATH`, unless that directory is on `PATH`,
  so vibe-check adds it at the end for the commands it runs through mise. A
  `CARGO_HOME` that your mise `[env]` sets or unsets counts.
- **mise's `[env]` reaches every check.** With mise on PATH, every command a
  check runs sees the environment your mise configuration declares for the
  directory it runs in, the files `MISE_ENV` selects included. A toolchain you
  do not pin in mise, such as `cargo`, and your own `repo.command` and
  `repo.freshness` commands get what `mise env` prints, `PATH` with the tools
  mise has installed included; nothing is installed for it. For those
  commands, a variable the check sets itself wins, such as `LC_ALL` or
  `rust.docs`' `RUSTDOCFLAGS`, and a variable your configuration unsets
  (`NAME = false`) stays as inherited. The values are part of the result-cache
  key, as hashes. If mise cannot read the configuration, for example because
  you have not run `mise trust` on it, the check is an error.
- **An input file's executable bits are part of the result-cache key**, as its
  content is: `chmod +x` or `chmod -x` on a file a check reads runs the check
  again.
- **A submodule's state is part of the result-cache key** of a check that
  reads the whole repository, and of `go.fmt`, `repo.actionlint` and
  `repo.zizmor`, which look for their files in submodules too. It is the
  commit the submodule has checked out and the content and executable bits of
  every file in it that is not ignored, so moving it to another commit or
  editing a file in it runs the check again.
  While that state cannot be read, for example because the submodule's
  repository is missing or a symbolic link to another checkout stands in its
  place, the check runs every time and its pass is not cached.
- **A scope reached through a symbolic link is not cached.** Git lists its
  files under another path, or not at all, so its file-reading checks run
  every time.
- **A detected ecosystem needs a section.** If the repository tracks a
  `Cargo.toml`, `package.json`, `pyproject.toml` or `go.mod` and the matching
  section is missing, vibe-check exits 2 and points at `vibe-check init`. Use
  `ignore` to opt out on purpose.
- **Weakening is reported.** The file is read from the pull request's head, so
  a pull request can change its own checks. Every check disabled, waiver added,
  baseline widened, ecosystem ignored, compiler flag or leftover pattern
  dropped, coverage measured over fewer packages or other files, feature or
  toolchain changed in the tests at the MSRV, target triple dropped, repository
  command limited to fewer platforms, or host variable passed through relative
  to the merge base is listed in the report.
- **Checks see a fixed environment.** A check runs with an allowlist of the
  caller's variables, not all of them. The signing agent (`SSH_AUTH_SOCK`,
  `GNUPGHOME`, `GPG_TTY`) is passed only when named in `env.pass-secrets`,
  since a check runs pull-request code. Commit and tag signing that your global
  or system git config turns on is therefore off in a check, so tests that run
  `git commit` pass locally under a global `commit.gpgsign = true`. Signing that
  a repository's own config turns on stays on. A build that needs more of the
  job's environment names it in [`[env]`](#env).
- **`git config --global` differs while your config signs.** To turn that
  signing off, a check sees `GIT_CONFIG_GLOBAL` set to a temporary file that
  includes your global config. Git commands read your settings through it, but
  three things change for a test that uses `git config --global`:
  - Reading a key you set finds nothing and exits 1, because `--global` does
    not follow includes. `git config <key>` and
    `git config --global --includes <key>` do find it.
  - What it writes is discarded when the check ends.
  - Moving `HOME` no longer isolates it: every test in the check writes to that
    one file, not to its own `$HOME/.gitconfig`, so a value one test sets is
    seen by the others. A test that sets its own `GIT_CONFIG_GLOBAL` is
    isolated.

  None of this applies where git does not sign by default, as in most CI jobs.

## Check ids

Each check has an id such as `rust.clippy` or `repo.typos`; the full list is
in [integrations](integrations.md#checks). A check in a scope other than the
root also has an instance id, `<id>@<path>`, such as `js.test@web`. Waivers,
`baseline`, `--check` and `--skip` accept either. `--check` also accepts an
ecosystem name (`rust`).

A [feature leg](#feature-legs) has an id of its own, `<id>#<name>`, such as
`rust.test#fault` (`rust.test#fault@svc` in the scope `svc`). `rust.test` does
not include it.

## Top level

| Key | Type | Default | Meaning |
|---|---|---|---|
| `version` | integer | required | Format version. Must be `1`. |
| `rust` | table | absent | Rust checks. Required when a `Cargo.toml` is tracked. |
| `js` | table | absent | JavaScript and TypeScript checks. Required when a `package.json` is tracked. |
| `python` | table | absent | Python checks. Required when a `pyproject.toml` is tracked. |
| `go` | table | absent | Go checks. Required when a `go.mod` is tracked. |
| `repo` | table | all defaults | Repository-wide checks. Applies whether or not the section is written. |
| `ignore` | list of `"rust"`, `"js"`, `"python"`, `"go"`, `"repo"` | `[]` | Ecosystems that are detected but deliberately not checked: no section is required for them. A section that is present still runs. `"repo"` is rejected: the repository-wide checks are not detected, so turn them off one by one in [`[repo]`](#repo). |
| `ignore-paths` | list of strings | `[]` | Directory prefixes, relative to the root, whose manifests do not count when detecting ecosystems: fixtures, examples, generated trees. `node_modules`, `vendor`, `target`, `.venv` and `.mise` are always skipped. |
| `baseline` | table of check id to bool | `{}` | Per-check baseline override; see [Baselines](#baselines). |
| `waive` | array of tables | `[]` | Time-limited waivers; see [Waivers](#waivers). |
| `env` | table | absent | Host environment variables passed through to checks; see [`[env]`](#env). |
| `cache` | table | absent | What the GitHub Action saves for later runs; see [`[cache]`](#cache). |
| `trigger` | table of check id to list of strings | `{}` | The files `run --changed` runs a check for, replacing its built-in ones; see [Triggers](#triggers). |

## `[rust]`

Every key is optional once the section exists.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `rust.fmt` | bool or `"nightly"` | `true` | `rust.fmt`: `cargo fmt --check` on the scope's toolchain; `false` turns it off. `"nightly"` runs `cargo +nightly fmt --check` instead, for a `rustfmt.toml` that sets nightly-only options: rustup's current nightly is installed with rustfmt once before checks start (a failed install is an error), and its rustfmt version is part of the cache key. On any toolchain, a rustfmt warning that it ignored a configured option (nightly-only on another toolchain, or unknown) makes the check an error, never a pass. |
| `rust.clippy` | bool | `true` | `rust.clippy`: clippy with warnings denied. |
| `rust.test` | `"nextest"`, `"cargo"`, `"none"` | `"nextest"` | `rust.test`: `cargo nextest run` plus doctests, or `cargo test`, or no tests. With nextest, doctests are a second step, `cargo test --doc`. It is left out when `cargo metadata` shows that none of the packages has a library that can have doctests, such as a workspace of binaries, because cargo refuses to run it there, and the result says so. |
| `rust.features` | `"all"`, `"default"` | `"all"` | Feature set for clippy, tests, docs, MSRV, coverage and mutation testing: `--all-features`, or the default set. |
| `rust.docs` | bool | `true` | `rust.docs`: rustdoc with warnings denied. |
| `rust.deny` | bool | `true` | `rust.deny`: `cargo deny --workspace check bans licenses sources`. |
| `rust.advisories` | bool | `true` | `rust.advisories`: `cargo deny --workspace check advisories`. Baselined by default. |
| `rust.msrv` | `false`, `"locked"`, `"fresh"`, `"both"` (`true` = `"locked"`) | `false` | Builds each member's library and binaries, with `rust.features`, at the `rust-version` it declares (`cargo hack check --rust-version`). Tests, benches and examples are not built; [`rust.msrv-test`](#tests-at-the-msrv) runs the tests, and features it gives a newer toolchain are left out here. A member that declares no `rust-version` (directly or as `rust-version.workspace = true`) is skipped; a scope where no member declares one, or whose member manifests cannot be read, is an error. `"locked"` runs `rust.msrv`, against the committed `Cargo.lock`. `"fresh"` runs `rust.msrv-fresh`, against what a downstream user of a published crate resolves: in a throwaway copy of the tree (tracked files with uncommitted edits, and untracked files that are not ignored), `cargo generate-lockfile` resolves afresh with `CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS=fallback` (MSRV-aware, cargo 1.84 or later), then builds against that lockfile. The committed `Cargo.lock` is never touched, a failed resolution blocks, and since the registry moves under an unchanged tree a pass is never cached. `"both"` runs both checks. |
| `rust.msrv-test` | table | absent | `rust.msrv-test`: runs the tests at the `rust-version` each package declares, and features that need a newer toolchain on that toolchain; see [Tests at the MSRV](#tests-at-the-msrv). |
| `rust.semver` | bool | `false` | `rust.semver`: `cargo semver-checks` against the merge base. |
| `rust.powerset` | bool or `"each-feature"` | `false` | `rust.powerset`: every feature combination builds (`cargo hack check --feature-powerset`), libraries and binaries only. `"each-feature"` instead builds with no features, with each feature alone, and with all of them (`cargo hack check --each-feature`). The full powerset doubles with every feature, and this grows by one build for each. Dev-dependencies stay in resolution (no `--no-dev-deps`, which rewrites `Cargo.toml` while the check runs); under feature resolver 2, the default from edition 2021, they enable no feature in these builds. |
| `rust.coverage` | integer 0–100, or a table | unset | `rust.coverage`: fail below this line coverage percentage, measured over the tests `rust.test` runs, with `rust.features`: `cargo llvm-cov nextest` when `rust.test = "nextest"` (doctests are not measured), otherwise `cargo llvm-cov`, with `--no-report`. `cargo llvm-cov clean --workspace` runs first, so coverage an earlier run left in `target/` does not count: the workspace members are compiled again every time, and their dependencies are not. Two `cargo llvm-cov report` steps follow the tests: the first writes an lcov report to `target/lcov.info` in the scope, which the GitHub Action publishes as its `coverage-lcov` output ([CI](ci.md)); the second prints the coverage summary and applies the threshold, so a failure's log shows the measured percentage. Both pass `--failure-mode all`, so a profile a killed process left half-written does not fail the check while another merges. Unset means no coverage check. The table form measures chosen packages or leaves files out; see [Coverage](#coverage). |
| `rust.targets` | list of strings or tables | unset | `rust.targets#TRIPLE`, for each: the workspace compiles for another target triple (`cargo check --release --target TRIPLE`); see [Other targets](#other-targets). |
| `rust.mutants` | bool | `false` | `rust.mutants`: a test fails for each mutation of the Rust lines changed since the merge base (`cargo mutants --in-diff`); see [Mutation testing](#mutation-testing). |
| `rust.unused-deps` | bool | `false` | `rust.unused-deps`: unused dependencies (`cargo shear`). |
| `rust.rustflags` | list of strings | unset | Compiler flags for every Rust check but `rust.mutants` and every `cargo`-group command, such as `["-D", "warnings"]`; see [Compiler flags](#compiler-flags). |
| `rust.test-leaks` | list of strings | `[]` | Name patterns, such as `["myapp-*"]`, for what tests must not leave in their temporary directory; see [Temporary files](#temporary-files). |
| `rust.leg` | array of tables | `[]` | Extra feature sets for chosen packages, tested, linted or built as benches on top of `rust.features`; see [Feature legs](#feature-legs). |
| `rust.scope` | array of tables | the root | Directories checked as separate workspaces; see [Scopes](#scopes). |

Every Rust check except a [feature leg](#feature-legs), and `rust.coverage` when
it [lists packages](#coverage), covers every member of the workspace
(`--workspace`, which cargo-deny also takes, so a root package does not narrow
its graph), so `[workspace] default-members` does not narrow it.
`default-members` chooses what a bare `cargo build` builds on a developer's
machine. It does not say which members are allowed to break, and a gate that
followed it would stop checking the other members without saying so. To leave a
directory out, list it in the workspace's `exclude`, or give each workspace its
own `rust.scope`.

Every Rust check except `rust.fmt` runs cargo with `--locked` (`rust.semver`
and `rust.mutants` run `cargo fetch --locked` first, as their tools read the
workspace without it),
so a check never rewrites `Cargo.lock`. A lockfile that does not match the
manifests fails the check, and so does a missing one: run
`cargo update --workspace` (`cargo generate-lockfile` where there is none) and
commit `Cargo.lock`, for a library too. The failing check's summary says so.

### Tests at the MSRV

`rust.msrv` builds what a crate's users build, and no tests, because tests and
dev-dependencies may need a newer toolchain. A repository that promises its
tests pass at the `rust-version` too can run them there:

```toml
[rust]
msrv = true

[rust.msrv-test]
features = ["serde", "wkt"]

[[rust.msrv-test.toolchain]]
version = "1.88"
features = ["geojson"]
```

This adds `rust.msrv-test`, which runs `cargo test` for each package at its own
`rust-version` with its default features, `serde` and `wkt`, and
`rust.msrv-test#1.88`, which runs it on Rust 1.88 with the default features and
`geojson`, for the packages that declare `geojson`. The section alone, with no
keys, is enough to turn the check on, whatever `rust.msrv` is.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `rust.msrv-test.features` | list of strings | what `rust.features` turns on, without those a `toolchain` has | The features on at the `rust-version`, besides the default ones. A package that does not declare one is tested without it. |
| `rust.msrv-test.toolchain` | array of tables | `[]` | Features that need a newer toolchain. |
| `rust.msrv-test.toolchain.version` | string | required | The toolchain, by number: `"1.88"` or `"1.88.0"`. Ends the check's id. |
| `rust.msrv-test.toolchain.features` | list of strings | required | The features turned on there, besides the default ones. |

- A feature with a newer toolchain is off at the `rust-version`, in
  `rust.msrv-test` and in the `rust.msrv` and `rust.msrv-fresh` builds. So is
  each feature of the same package that turns it on. Where `default` is one of
  those, the package runs with `--no-default-features` and the other features
  `default` turns on; what `default` turns on in a dependency directly
  (`dep:name`, `name/feature`) is then off. A toolchain leaves out the features
  of the toolchains newer than itself in the same way.
- What a feature turns on in another package of the workspace is not followed:
  if `app` has `maps = ["geo/geojson"]`, list `maps` for the toolchain too. The
  same goes for a package that depends on another with such a feature on.
- The tests run with cargo's own runner, unit tests, integration tests and
  doctests alike, even with `rust.test = "nextest"` or `"none"`: cargo-nextest
  would build with the current cargo and only the older rustc.
- vibe-check installs each `toolchain` with rustup before checks start
  (`rustup toolchain install VERSION --profile minimal`). One that cannot be
  installed, or a missing rustup, is an error for its check. cargo-hack installs
  the `rust-version` ones when the check runs.
- A `toolchain`'s `version` has to be at least the `rust-version` of every
  package that declares one of its features. Cargo refuses to build a package on
  a Rust older than its `rust-version`, so `rust.msrv-test#VERSION` fails
  otherwise. It does not skip the package, whose feature would then be tested
  nowhere. Where packages with different `rust-version`s share a feature name,
  give the feature a version that is enough for all of them.
- vibe-check exits 2 when a named feature is declared by no package that
  declares a `rust-version`, when one is named twice, when one turns on a
  feature that has a newer toolchain than the one it is named for, or when
  features are named beside more than one `rust.scope`. As for a
  [leg](#feature-legs), a member cargo adds by itself has to be listed in
  `workspace.members` before its features can be named.
- Packages that declare no `rust-version` are skipped, and a scope where none
  declares one is an error. Packages that need different features run one after
  another, and the first failure ends the check.
- `rust.rustflags` and `rust.test-leaks` apply. A waiver or baseline for
  `rust.msrv-test` does not cover `rust.msrv-test#1.88`; name each.
- Versions and features are part of the result-cache keys.

Removing the section, a toolchain or a feature, or raising a toolchain's
version, relative to the merge base is reported as [weakening](#rules). So is
any other change to a check's features or version, whether or not it tests more.
Raising a package's `rust-version` in `Cargo.toml` is not.

### Other targets

Every other Rust check builds for the machine it runs on, so code that does not
compile for another target you release for passes. `rust.targets` checks those
triples too:

```toml
[rust]
targets = [
  "aarch64-apple-darwin",
  { triple = "aarch64-unknown-linux-musl", tool = "cross" },
]
```

Each triple is a check of its own, `rust.targets#aarch64-apple-darwin` here,
with its own result and findings. It runs `cargo check --release` for every
member's library and binaries with `rust.features`. The result is not linked or
run, so a symbol missing at link time is not found.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `rust.targets.triple` | string | required | The target triple. An entry that is only a string is this key. |
| `rust.targets.tool` | `"cargo"`, `"cross"` | `"cargo"` | What checks it: the scope's own cargo, or [cross](https://github.com/cross-rs/cross) in a container. |

- **`"cargo"`** needs only the target's standard library, which vibe-check
  installs with `rustup target add` before checks start, into the toolchain the
  scope uses. One that cannot be installed, or a missing rustup, is an error for
  that triple's check. Build scripts run, so a crate that compiles C also needs
  a C compiler for the target on the machine.
- **`"cross"`** is for a crate whose build script compiles C. The container has
  the C compiler. vibe-check provides cross, but the machine needs Docker or
  Podman, running and reachable. It is an error, never a pass, when cargo did
  not get to build in the container, or when cross has no image for the triple
  (every Apple one) and would use the machine's cargo. Name an image in
  `Cross.toml` for those, or use `"cargo"`. A run that exits 0 after printing
  more than the 8 MiB vibe-check reads of a stream is an error too.
  - cross releases builds of itself for x86_64 machines only, so `"cross"` is
    an error on Linux on ARM and on Macs with Apple silicon.
  - An engine found through `DOCKER_HOST`, or chosen with
    `CROSS_CONTAINER_ENGINE`, needs that variable in [`env.pass`](#env).
  - `rust.rustflags` reaches the container. Most other variables do only when
    `Cross.toml` passes them through.
  - cross builds in `target/cross/TRIPLE`, and `cargo fetch --locked` runs first,
    because cross would otherwise update a stale `Cargo.lock` and pass.
- The profile is `release`, which is what is shipped for these targets. Code
  behind `cfg(not(debug_assertions))` is compiled by no other check.
- vibe-check exits 2 for an empty list, a triple listed twice, and a triple
  rustup has no standard library for (`rustup target list` prints those it has).
- Every triple is checked on every machine that runs vibe-check.
- A waiver or baseline names one triple: `rust.targets#aarch64-apple-darwin`.
- The triple and tool are part of the result-cache key.

Removing a triple relative to the merge base, or changing its tool, is reported
as [weakening](#rules).

### Coverage

`rust.coverage = 80` measures every file of every workspace member. As a table,
it can measure less, so that code the threshold is not about, such as a bindings
crate or vendored sources, does not move the percentage:

```toml
[rust.coverage]
lines = 98
packages = ["geo"]
ignore-filename-regex = "/vendor/"
```

| Key | Type | Default | Meaning |
|---|---|---|---|
| `rust.coverage.lines` | integer 0–100 | required | The line coverage percentage to fail below. |
| `rust.coverage.packages` | list of strings | every member | The workspace members to measure, by package name. `-p NAME` for each replaces `--workspace`, on the tests and on both reports: only their tests run, and only their files count. An empty list is an error. |
| `rust.coverage.ignore-filename-regex` | string | unset | Leaves out each file whose path matches, from the lcov report and from the percentage (`cargo llvm-cov report --ignore-filename-regex`). |

- vibe-check exits 2 when `packages` names something that is neither the root
  package nor in `workspace.members`, by the rules a [leg](#feature-legs)'s
  packages follow, and when it is set beside more than one `rust.scope`, since
  it could not say which one a package is in.
- The tests of the other members do not run in this check, so what only they
  cover counts as uncovered. `rust.test` still runs them.
- The regex is a POSIX extended regular expression, searched for anywhere in a
  file's absolute path: `/vendor/` matches, and `^src/vendor/` never does.
  Where one does not compile, llvm-cov says nothing and leaves out no file, not
  even those it leaves out by itself, such as `tests/`, which would raise the
  percentage. So vibe-check exits 2 on a pattern that is not in the subset it
  knows to be safe: printable ASCII, with `\` only before punctuation (no `\d`
  or `\b`), no `{2}` repetition, no `(?...)`, no lazy `*?`, no empty group or
  alternative, and no range in a `[...]` that starts with `-` (put the `-` last).
- Leaving out every file fails the check, unless `lines` is 0.
- Both are part of the result-cache key.

A `packages` that leaves out a package the merge base measures is reported as
[weakening](#rules). So is adding or changing `ignore-filename-regex`, whether or
not the new pattern matches more.

### Mutation testing

Coverage says that a test ran a line, not that it would notice the line being
wrong. `rust.mutants` changes the code a pull request touches, one small
mutation at a time (`>` to `<`, a function's body to a default value), and runs
the tests on each:

```toml
[rust]
mutants = true
```

It runs [cargo-mutants](https://mutants.rs) over every workspace member with
`rust.features`. It tests only a mutation of code that holds, or is next to, a
line that differs from the merge base. Edits you have not committed and new
files that are not ignored count too.

- A mutation that no test run on it fails for is a finding with the rule `missed`, on its file
  and line. One the tests time out on, usually an endless loop, has the rule
  `timeout`. Both fail the check. A mutation that does not compile counts as
  neither.
- Only the tests of the package a mutation is in run on it, so one that only
  another member's tests would catch is `missed`. Set `test_workspace = true` in
  `.cargo/mutants.toml` to run every member's tests on each mutation, which
  takes longer.
- With no change to a Rust file in the workspace, the check passes and builds
  nothing. A change inside a submodule is not seen.
- Without a merge base the check is an error in CI and is skipped locally. The
  merge base is part of the result-cache key.
- It is an error, not a finding, when the tests do not pass without a mutation.
- `.cargo/mutants.toml` at the workspace root applies, such as `exclude_re` for
  a mutation no test can catch. A change to that file runs the check again but
  is not reported as weakening.
- cargo-mutants runs `cargo test`, doctests included, whatever `rust.test` is.
  Set `test_tool = "nextest"` in `.cargo/mutants.toml` for tests that need
  cargo-nextest, which vibe-check provides when `rust.test = "nextest"`.
- [`rust.rustflags`](#compiler-flags) does not apply. A mutation often leaves a
  variable unused, and where warnings are denied it would then not compile, and
  go untested. For the same reason lints are capped to warnings
  (`--cap-lints=true`), which covers an inherited `RUSTFLAGS` and a
  `#![deny(warnings)]`. cargo-mutants adds that to the inherited `RUSTFLAGS`,
  so cargo ignores the flags in `.cargo/config.toml`: a `--cfg` your code needs
  has to be in the `RUSTFLAGS` of the job's environment.
- Each step may take five hours, where other checks have one. That is below the
  six hours after which GitHub ends a job. A job with a lower `timeout-minutes`
  ends sooner. A run that reaches the limit is an error.
- It runs beside the other Rust checks rather than in turn with them. It builds
  in copies of the tree, in the check's own
  [temporary directory](#temporary-files), so that needs room for a build of the
  workspace. The logs and the diff of each mutation are left in
  `target/mutants.out` in the scope. No tracked file is written.
- Each copy has its own target directory, whatever `CARGO_TARGET_DIR` the caller
  exports: in a shared one, waiting for another build could pass for a test that
  hangs. mise's `[env]` would replace it, so the check is an error if that sets
  `CARGO_TARGET_DIR` to anything but `target`. To move the other checks' builds,
  set `build.target-dir` in `.cargo/config.toml` instead.
- cargo-mutants releases builds of itself for x86_64 machines only, so the check
  is an error on Linux on ARM unless the repository's mise configuration
  provides it another way.

Turning it off relative to the merge base is reported as [weakening](#rules).

### Feature legs

Some features must be tested but never be on by default, such as one that
injects faults. `rust.features = "all"` would turn it on for every crate that
depends on it. A leg turns it on for chosen packages, in checks of its own:

```toml
[rust]
features = "default"

[[rust.leg]]
name = "fault"
packages = ["store"]
features = ["fault-injection"]
checks = ["test", "clippy"]
```

This adds `rust.test#fault`, which runs the tests of `store` with
`--features fault-injection`, and `rust.clippy#fault`, which lints it the same
way. `rust.test` and `rust.clippy` run as before.

A leg can also turn the default features off, to test a crate bare or with one
feature alone, and can build its benches:

```toml
[[rust.leg]]
name = "bare"
packages = ["geo"]
default-features = false
features = []
checks = ["test"]

[[rust.leg]]
name = "index"
packages = ["geo"]
default-features = false
features = ["index"]
checks = ["test", "bench-build"]
```

`rust.test#bare` runs with `--no-default-features`, and `rust.test#index` with
`--no-default-features --features index`. `rust.bench-build#index` builds and
links the benches with those features (`cargo bench --no-run`) and runs none.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `rust.leg.name` | string | required | Ends the ids of the leg's checks. Letters, digits, `-` and `_`, unique in its scope. |
| `rust.leg.packages` | list of strings | required | The workspace members it covers, by package name (`-p`). Only one with `default-features = false`. |
| `rust.leg.default-features` | bool | `true` | `false` turns the packages' default features off (`--no-default-features`). |
| `rust.leg.features` | list of strings | required | Features turned on (`--features`), besides the default ones unless `default-features = false`. May be empty only with `default-features = false`. A package that does not declare one is built without it. |
| `rust.leg.checks` | list of `"test"`, `"clippy"`, `"bench-build"` | required | What it runs. `"test"` uses the runner `rust.test` names, so it is an error with `rust.test = "none"`. `"clippy"` runs even with `rust.clippy = false`. `"bench-build"` builds and links what `cargo bench` would run, and runs nothing; cargo leaves out a bench whose `required-features` the leg does not turn on. It runs only in a leg, so its id always has the leg's name. |
| `rust.leg.scope` | string | the only scope | The `rust.scope` path the packages are in. Required when there is more than one. |

- vibe-check exits 2 when a leg names a package that is neither the root package
  nor one `workspace.members` lists, or a feature none of its packages declares.
  Names are exact: `store/fault-injection`, a version or a glob is refused. If a
  member's manifest cannot be read, the run fails instead (exit 1). A path
  dependency cargo adds to the workspace by itself has to be listed in
  `workspace.members` first.
- It also exits 2 when a leg names a member other than the root package in a
  workspace that has a root package and uses cargo's feature resolver 1 (an
  edition before 2021 and no `resolver`, or `resolver = "1"`). Cargo then turns
  `--features` on for the root package alone, so the leg would pass with its
  features off. Set `resolver = "2"`. A workspace without a root package is not
  affected.
- A leg with `default-features = false` exits 2 in every workspace that uses
  resolver 1, whichever packages it names. Besides ignoring the setting for a
  member other than the root package, that resolver turns on features that only
  a build script or another platform's dependencies ask for, so the leg could
  pass with features on that it is there to do without. A workspace without a
  root package uses resolver 1 unless it sets `resolver`, whatever its members'
  edition.
- A leg with `default-features = false` names one package; naming more exits 2.
  Cargo builds a leg's packages together, so one that depends on another would
  turn the other's default features back on. Give each package its own leg.
  The same happens to a single package when one of its dev-dependencies depends
  on it with default features. vibe-check does not detect that: in the
  dev-dependency's manifest, depend on the package with
  `default-features = false`.
- `rust.rustflags` and `rust.test-leaks` apply to a leg too, and it takes its
  turn with the other cargo checks.
- A waiver, baseline or `--check` that names `rust.test` does not cover
  `rust.test#fault`; name the leg.
- A leg's packages and features are part of its result-cache key. Its inputs are
  the whole repository, as for every check that compiles: a test can read any
  file, so a narrower set could reuse a pass that no longer holds.
- With nextest, a leg runs the doctests of its own packages, and has no doctest
  step when none of them has a library that can have doctests.

Removing a leg, a package, feature or check from one, or its
`default-features = false`, relative to the merge base is reported as
[weakening](#rules).

### Temporary files

`rust.test`, `rust.msrv-test`, `rust.coverage` and `rust.mutants` each run with a
temporary directory of their own: vibe-check creates it inside the caller's, points `TMPDIR`, `TMP` and
`TEMP` at it, and removes it when the check ends, whether it passed or not. So
what a test forgets to delete does not pile up on the machine.

- A directory that cannot be removed, such as one holding another user's files,
  is an error.
- Its path is a little longer than the caller's `TMPDIR`. A test that binds a
  Unix socket in it has about 10 bytes less for the name.
- A background process that outlives the check, such as an sccache server a
  test build started, keeps pointing at the removed directory. Start it before
  vibe-check.
- If mise's `[env]` sets `TMPDIR`, `TMP` or `TEMP`, the checks use what it sets
  and get no directory of their own. Tests also miss the directory where mise's
  `[env]` unsets the variable, or cargo's forces it.

`rust.test-leaks` makes a leftover a failure:

```toml
[rust]
test-leaks = ["myapp-*"]
```

After the tests pass, any file or directory directly inside that directory
whose name matches a pattern fails the check, with a finding naming it as
`$TMPDIR/<name>`. Only this run's tests write there, so another build on the
machine cannot fail it.

- A pattern matches a whole name, case included: `*` is any text and `?` is one
  character. An empty pattern, or one holding `/`, `\`, `[`, `]`, `{` or `}`, is
  an error. `*` also matches what cargo and other tools leave there.
- The patterns apply to `rust.test` with either runner, to `rust.msrv-test` and
  to `rust.coverage`, in every scope, and are part of their result-cache key.
  They do not apply to `rust.mutants`, where a mutation can break a test's
  cleanup.
- Tests that failed are reported as they are, without looking for leftovers.
- Beside the key, it is an error to set or unset (`TMPDIR = false`) `TMPDIR`,
  `TMP` or `TEMP` in mise's `[env]`, or to set one with `force = true` in the
  `[env]` of a cargo configuration file that applies, your own
  `~/.cargo/config.toml` included: the leftovers would go elsewhere. What a
  test, or a nextest setup script, puts anywhere else itself is not seen.
- Under a [baseline](#baselines), leftovers are counted for each pattern rather
  than compared by name, since a scratch name usually ends in something random:
  as many as the merge base leaves are pre-existing, and any more are new.

Removing a pattern relative to the merge base, or replacing it with one that
matches fewer names, is reported as [weakening](#rules).

### Compiler flags

`rust.rustflags` sets `RUSTFLAGS`, so a local run and CI build with the same
flags:

```toml
[rust]
rustflags = ["-D", "warnings"]
```

- Each entry is one argument. An empty entry, or one holding a space, is an
  error.
- The flags apply to every Rust check in every scope but
  [`rust.mutants`](#mutation-testing), to the merge-base run of
  a [baseline](#baselines), and to each [`[[repo.command]]`](#repocommand) with
  `group = "cargo"`, so cargo builds the dependencies once for all of them.
  Other commands, and `[[repo.freshness]]` commands, do not get them.
- The list replaces the `RUSTFLAGS` of the environment vibe-check runs in; the
  two are never combined. When they differ, the report says so under Notices.
  The inherited value cannot change these checks' results, so it is not in
  their result-cache key; the list is.
- `rustflags = []` means no flags. Without the key, an inherited `RUSTFLAGS`
  reaches the checks and is in the result-cache key.
- mise's `[env]` could replace the list. If it sets `RUSTFLAGS` or
  `CARGO_ENCODED_RUSTFLAGS` to other flags, these checks are an error, so
  remove one of the two. Do not unset it there either (`RUSTFLAGS = false`):
  mise does not report that, and the checks it runs would lose the flags.
- Cargo ignores `build.rustflags` and `target.*.rustflags` in
  `.cargo/config.toml` whenever `RUSTFLAGS` is set. Repeat any you need in the
  list.
- Cargo gives these flags to rustc, not to rustdoc. `rust.docs` always sets
  `RUSTDOCFLAGS` to `-D warnings`, whatever the caller exports.
- A command that sets its own `RUSTFLAGS` keeps its own. Listing
  `CARGO_ENCODED_RUSTFLAGS`, which cargo prefers to `RUSTFLAGS`, in
  [`[env]`](#env) beside the key is an error.

Removing the key or a flag relative to the merge base is reported as
[weakening](#rules). So is adding a flag, unless it denies or forbids a lint.
The same holds for one command that gains or loses the flags because its
`group` changed.

## `[js]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `js.package-manager` | `"bun"`, `"pnpm"`, `"npm"` | `"bun"` | Package manager. `js.install` runs its frozen-lockfile install before the other checks, one scope at a time, since scopes in one workspace install into the same `node_modules`. bun and pnpm run through mise at the version the repository pins for each scope, by the precedence in [Package manager versions](#package-manager-versions); npm comes with node, which the repository provides. |
| `js.check` | `"biome"`, `"none"` | `"biome"` | `js.biome`: format and lint with biome, after `js.install`. Where the package declares `@biomejs/biome`, its own install runs; see [Tools your package declares](#tools-your-package-declares). |
| `js.typecheck` | `"tsc"`, `"none"` | `"tsc"` | `js.typecheck`: `tsc --noEmit`, run from the scope's installed `node_modules/.bin/tsc` ([tools your package declares](#tools-your-package-declares)); with none installed the check errors naming `js.install`. Needs a `tsconfig.json` in the scope or a directory above it in the repository; without one the check errors and tsc does not run. When that `tsconfig.json` is solution-style (`references`, with `"files": []` or `"include": []` and no other inputs), `tsc --noEmit` would check no file, so the check runs `tsc -b <tsconfig> --noEmit` instead, which checks every referenced project and needs TypeScript 5.6 or later (an older one fails with TS5094). A `tsconfig.json` that cannot be parsed is an error. Input lists inherited through `extends` count when the base is named by a relative path within the repository; a `tsconfig.json` with `references` whose inputs come from any other base (a package, a path outside the repository or in `node_modules`, an unreadable file, or a chain more than 16 bases deep or 64 `extends` entries in all) is an error, because whether tsc checks any file from it cannot be told. |
| `js.test` | `"script"`, `"none"` | `"script"` | `js.test`: the package's `test` script. |
| `js.scope` | array of tables | the root | Packages checked as separate units, each of which may override the keys above; see [Scopes](#scopes). |

### Package manager versions

With mise on PATH, bun and pnpm always run through mise. For each scope, the
first of these that pins the package manager wins:

1. Any mise configuration file in the scope or a directory above it, up to the
   root. mise reads the version from them. These are the files mise itself
   reads there, under its default settings:
   - `.tool-versions`;
   - `mise.toml`, `.mise.toml`, `.config/mise.toml`,
     `.config/mise/config.toml`, `.config/mise/mise.toml`, `mise/config.toml`
     and `.mise/config.toml`;
   - every `*.toml` file and every `*/mise.toml` in a `conf.d` directory
     under `.config/mise`, `mise` or `.mise`, skipping hidden ones;
   - the `.local` variant of each of those but `.tool-versions`, such as
     `mise.local.toml`. These files are usually ignored by git, so they
     apply to local runs only;
   - for each environment in `MISE_ENV` (or `MISE_PROFILE`, or
     `MISE_ENVIRONMENT`), its files, such as `mise.staging.toml` and
     `mise.staging.local.toml`.

   Where several of them pin the package manager, the one mise uses wins: the
   innermost directory first and, within it, mise's own order, with `.local`
   and environment files above the rest. A `.miserc.toml`, or a
   `MISE_OVERRIDE_CONFIG_FILENAMES`, `MISE_OVERRIDE_TOOL_VERSIONS_FILENAMES`,
   `MISE_DEFAULT_CONFIG_FILENAME`, `MISE_DEFAULT_TOOL_VERSIONS_FILENAME`,
   `MISE_IGNORED_CONFIG_PATHS`, `MISE_AUTO_ENV` or `MISE_ENV_CONF_D`
   variable, can make mise read other files or skip some of these.
   vibe-check does not follow these settings.

   An environment name holding `/`, `\`, `..` or a glob character (`*`, `?`,
   `[`, `]`, `{`, `}`) is an error, as is a pin file or `conf.d` entry that a
   symbolic link resolves outside the repository, and a `conf.d` directory
   holding more than 1,000 entries.
2. The `packageManager` field of the nearest `package.json` that has one, such
   as `"bun@1.3.0"` or `"pnpm@9.1.0+sha512.…"`. The `+…` hash is ignored. A
   field that names another package manager pins nothing.
3. For bun only, the nearest `.bun-version`, such as `1.3.0` or `v1.3.0`.
4. Otherwise, the version listed in [integrations](integrations.md).

A bun or pnpm already on PATH is never used under mise, because its version
differs from machine to machine. A `packageManager` or `.bun-version` must name
one exact version. A range such as `^1.2`, a tag such as `latest`, or a partial
version such as `1.2` is an error that names the file. So is a pin file that
cannot be read or parsed, or that is larger than 1 MiB. The checks in that
scope error and do not run. With `--tools path`, or without mise on PATH, no
pin is read and the package manager runs from PATH.

### Tools your package declares

A check tool your package declares as a dependency is pinned by your lockfile,
and that pin wins over the tool map. Where the scope's own `package.json`
lists `@biomejs/biome` under `dependencies`, `devDependencies` or
`optionalDependencies`, `js.biome` runs the `node_modules/.bin/biome` that
`js.install` installed: the scope's own, else the nearest in a directory
above it up to the repository root, where a workspace install hoists it. It
runs that file by its path, never through the package manager's exec, which
can run another `biome` from `PATH` or install first. Under bun it runs as
`bun --no-install node_modules/.bin/biome`; under npm and pnpm the entry runs
itself and needs `node` on `PATH`. Otherwise it runs the tool map's biome.
`peerDependencies` does not count, and neither does a `package.json` in a
directory above the scope.

- A `package.json` that cannot be read or parsed, or whose dependency table
  is not an object, is an error: whether the package pins biome is unknown.
- A declared biome with no installed `node_modules/.bin/biome`, one that
  resolves through a symbolic link to anywhere but a `node_modules` directory
  in the repository, or one that cannot report its version, is an error; a
  missing one names `js.install`. The tool map's biome never runs in its
  place.
- The result's `tools` names the version that ran, read from that same file:
  `@biomejs/biome` for your install, `biome` for the tool map's.
- A [baseline](#baselines) run uses the same file, with the merge-base
  checkout's `node_modules` linked to the head's. Nothing is installed there.
- The result cache is asked first, so on a fresh checkout where `js.install`
  itself was served from the cache (and so installed nothing), an unchanged
  repository serves this check's pass from the cache too, naming the version
  that ran then. The lockfile that pinned that version is among the inputs,
  so a changed one runs the install and the check again.

tsc has no tool-map version: `js.typecheck` always runs the
`node_modules/.bin/tsc` that `js.install` installed, found and run the same
way, so declare `typescript` in the scope's `package.json` (or a workspace
root's, where the install hoists it). One the install did not provide is an
error naming `js.install`; no `tsc` from `PATH` runs in its place. The
result's `tools` names it as `typescript`. `js.test` runs your own test
script, so the version of vitest, eslint or prettier it calls is yours.

Python follows the same rule
([#217](https://github.com/getkono/vibe-check/issues/217), not yet
implemented): where the scope's
`pyproject.toml` declares `ruff` as a dependency `uv sync --locked` installs,
`python.format` and `python.lint` will run `uv run --frozen --no-sync ruff`
after `python.sync`, at the version `uv.lock` locks, and a declared ruff the
sync did not provide will be an error. Until then they run the tool map's
ruff. `python.typecheck` and `python.test` already run through `uv run`.

## `[python]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `python.manager` | `"uv"` | `"uv"` | Project manager. `python.sync` runs `uv sync --locked` before the other checks. |
| `python.check` | `"ruff"`, `"none"` | `"ruff"` | `python.format` and `python.lint`: `ruff format --check` and `ruff check`. |
| `python.typecheck` | `"none"`, `"mypy"`, `"pyright"`, `"ty"` | `"none"` | `python.typecheck` with the chosen checker, run through uv. |
| `python.test` | `"pytest"`, `"none"` | `"pytest"` | `python.test`: pytest, run through uv. |
| `python.scope` | array of tables | the root | Projects checked as separate units; see [Scopes](#scopes). |

## `[go]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `go.fmt` | bool | `true` | `go.fmt`: `gofmt -l`. |
| `go.lint` | `"golangci-lint"`, `"none"` | `"golangci-lint"` | `go.lint`: golangci-lint. |
| `go.test` | bool | `true` | `go.test`: `go test ./...`. |
| `go.vuln` | bool | `true` | `go.vuln`: govulncheck, called vulnerabilities only. Baselined by default. |
| `go.scope` | array of tables | the root | Modules checked as separate units; see [Scopes](#scopes). |

## `[repo]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `repo.commits` | `"conventional"`, `"none"` | `"conventional"` | `repo.commits`: each non-merge commit in the pull request follows Conventional Commits (convco). Merge commits are not checked: convco skips them, so the `Merge branch ...` commit GitHub's update-branch writes does not fail the check. A commit whose whole message is git's revert template is exempt: the subject `Revert "<subject>"`, a blank line, and `This reverts commit <full hash>.`, with nothing else (convco `--ignore-message-pattern`). The message alone decides, so a hand-written commit in that exact form is exempt too; each exempt commit is listed under Notices. If a commit in the range declares an `encoding` header, has a message that contains a NUL byte or is not UTF-8, or the commits cannot be read, the exempt commits cannot be listed and `repo.commits` errors. A revert with an edited message or a sign-off, or one that reverts a merge (git adds `reversing changes made to ...`), is checked. |
| `repo.actions` | list of `"actionlint"`, `"zizmor"` | `["actionlint", "zizmor"]` | `repo.actionlint` and `repo.zizmor` on GitHub Actions workflows. In a repository with no `.github/workflows`, `repo.actionlint` passes without running actionlint, and the result says there is no workflow to check. So does `repo.zizmor`, unless the repository has something else zizmor reads: an `action.yml` or `action.yaml`, either of them in a checked-out submodule, a `.github/dependabot.yml` or `.github/dependabot.yaml`, or a `.pre-commit-config.yaml` or `.pre-commit-hooks.yaml` at its root. A `.github/workflows` directory with no workflow in it still fails. On `run:` scripts, `repo.actionlint` runs the same shellcheck as `repo.shellcheck`, whether or not `repo.shell` lists it, and is an error where that shellcheck cannot be provided. It does not run pyflakes on Python scripts. |
| `repo.shell` | list of `"shellcheck"`, `"shfmt"` | `["shellcheck"]` | `repo.shellcheck` and `repo.shfmt` on shell scripts. |
| `repo.toml` | `"taplo"`, `"none"` | `"taplo"` | `repo.taplo`: TOML formatting. |
| `repo.typos` | bool | `true` | `repo.typos`: spell check with typos. |
| `repo.deps` | `"dependable"`, `"none"` | `"dependable"` | `repo.dependable`: dependency vulnerability scan. Baselined by default. |
| `repo.freshness` | array of tables | `[]` | Generated files that must be up to date; see below. |
| `repo.command` | array of tables | `[]` | The repository's own read-only gates; see below. |

### `[[repo.freshness]]`

Runs a command, then fails if the command changed a tracked file, or created or
wrote an untracked file that is not ignored, naming the files. Use it for
generated files that are committed. A command that exits non-zero also fails.
A command whose program is not installed, or whose toolchain a mise shim could
not start, is an error naming the cause, never a stale-file failure.

Each command is judged by its own changes: `git status` is read before and after
it, so an edit you had not committed is not blamed on it. Afterwards, whether it
passed or failed, vibe-check puts back the files it changed:

- A tracked file with no uncommitted changes is restored to `HEAD`, under
  `--fix` too. To fix a stale file, run the command yourself and commit the
  result.
- The working tree is judged, not the commit. If a fix step regenerated a stale
  file earlier in a `--fix` run, the check passes and the file is left for you
  to commit.
- A tracked file that already had uncommitted changes is never restored, because
  nothing else holds a copy of them. What the command wrote stays, and the
  check fails naming the file.
- A file that cannot be restored without losing something (a submodule, a new
  file the command staged, a file it replaced with a directory) is left as it
  is, and the check errors naming it. It also errors if the command moved
  `HEAD`.
- An untracked file that is not ignored fails the check if the command created
  or wrote it, in a submodule too. It stays where it is. Commit it, or ignore it
  if it is not meant to be committed, as build output (`target/`,
  `__pycache__/`) is not. Writing it again with the same content fails again:
  the file is still not committed. Staging it with `git add` is enough for the
  next run to accept it.
- Untracked files the command did not write, such as your own notes, and ones it
  removed do not fail the check. So a generator that writes a file only when its
  content differs fails the run that creates the file, but passes the next local
  run although the file is still not committed. A fresh checkout, as in CI, does
  not have the file, and fails there until you commit it.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `repo.freshness.name` | string | required | Letters, digits, `-` and `_`. The check id is `repo.freshness.<name>`. Unique. |
| `repo.freshness.command` | list of strings | required | Program and arguments, already split. Never run through a shell. |
| `repo.freshness.trigger` | list of strings | any file | Globs of the files `run --changed` runs it for; see [Triggers](#triggers). |

```toml
[[repo.freshness]]
name = "openapi"
command = ["cargo", "run", "-q", "--bin", "gen-openapi"]
```

### `[[repo.command]]`

Runs a command the repository already gates on, and passes when it exits 0.
It runs alongside the other checks rather than alone at the end, so it must not
modify the working tree. After each wave of checks vibe-check reports a
`vibe-check.tree` error naming any tracked file whose state changed (for one in
a submodule, the submodule, even if `.gitmodules` sets `ignore` for it) and, after
a wave that ran a `repo.command`, any untracked file that is not ignored and
appeared or changed during it, and caches no result from that run. Such a file
is blamed on that wave's commands even when a builtin check running beside them
wrote it (the error names those builtin checks as possible writers), so a repository with a `[[repo.command]]` should ignore its build
output (`target/`, `node_modules/`, `__pycache__/`). Untracked files already
there before the wave are not blamed, and in a run without a `repo.command`
untracked files are not watched at all. It
cannot see an edit that is undone before the wave ends, though concurrent
checks may already have read it. A command that writes files, even ones it
restores, belongs in `[[repo.freshness]]`, which runs alone. The
result cache keys it on every file in the repository.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `repo.command.name` | string | required | Letters, digits, `-` and `_`. The check id is `repo.command.<name>`. Unique. |
| `repo.command.description` | string | none | One line for the reader of the report, shown before the outcome's own explanation in every format, and by `vibe-check plan`. Use it for what the name cannot hold, such as a requirement id. |
| `repo.command.command` | list of strings | required | Program and arguments, already split. Never run through a shell. An argument that is exactly `{base}` becomes the merge base commit; see below. |
| `repo.command.group` | `"none"`, `"cargo"` | `"none"` | `"cargo"` runs it one at a time with the cargo checks, which share `target/`; use it for a command that runs cargo. It also gets [`rust.rustflags`](#compiler-flags). |
| `repo.command.order` | `"first"` | none | `"first"` starts it before every check of its group that is not marked first; see below. |
| `repo.command.platforms` | list of `"linux"`, `"macos"`, `"windows"` | every platform | The operating systems it runs on. On any other it is skipped; see below. |
| `repo.command.trigger` | list of strings | any file | Globs of the files `run --changed` runs it for; see [Triggers](#triggers). |

```toml
[[repo.command]]
name = "build-lean"
command = ["cargo", "build", "-p", "core", "--no-default-features"]
group = "cargo"
```

Mark a cheap gate `order = "first"` so that it does not wait behind a long
`cargo test` that shares its group:

```toml
[[repo.command]]
name = "arch"
description = "D-59: crate edges point one way"
command = ["cargo", "xtask", "arch"]
group = "cargo"
order = "first"
```

- Commands marked first in one group start in the order the file lists them,
  and all of them before any other check of that group.
- With `group = "none"` there is no group to be first in. The command is offered
  a job before the checks that are not marked, which matters only when there are
  more checks than `--jobs`.
- It changes when a check starts, not what must finish before it: prerequisites
  still come first, and `[[repo.freshness]]` commands still run alone at the end.
- A failure does not stop the checks after it, and the report is printed once
  they have all finished.
- Neither `order` nor `description` is part of the check's own cache key.
  `vibe-check.toml` is, as is every other file in the repository, so editing it
  runs the command once more.

A gate that compares with the code before the change, such as a number that may
only improve, takes the merge base as the argument `{base}`:

```toml
[[repo.command]]
name = "coverage-ratchet"
command = ["scripts/coverage-ratchet.sh", "{base}"]
```

- The command gets the full hash of the merge base vibe-check computed: that of
  `HEAD` and `--base`, or the base it finds without one.
- Only a whole argument is replaced. `--since={base}`, or `${base}` inside a
  `bash -c` script, reaches the command as written; pass `"--since", "{base}"`,
  or `"bash", "-c", "…", "bash", "{base}"` and read `$1`.
- The commit is part of the command's result-cache key, so the command runs
  again when the merge base moves, even if no file changed.
- With no merge base, the check is an error in CI and is skipped locally.
- In a run on the base branch itself, the merge base can be `HEAD`. To compare a
  push with what was there before it, pass that commit with `--base`.

A gate that belongs to one operating system names it in `platforms`, so that one
file serves every job of a [matrix](ci.md#several-operating-systems):

```toml
[[repo.command]]
name = "swift"
command = ["mise", "run", "swift-test"]
platforms = ["macos"]
```

- On another platform the check is reported as skipped, with the reason, and
  starts nothing, in CI too. A skipped check does not block, even when `--check`
  names it.
- The platform is the operating system vibe-check was built for: a Linux
  container on a Mac is `linux`.
- An empty list or an unknown name is an error, and vibe-check exits 2.
- vibe-check sees one run at a time, so it cannot tell that no job runs on a
  platform listed here. Instead, the report of every run that includes a
  limited command lists it under Notices, whatever the platform, and
  `vibe-check plan` shows its platforms.
- Adding `platforms` to a command, or dropping a platform from it, relative to
  the merge base is reported as [weakening](#rules). Swapping one platform for
  another drops one.
- Like `order`, it is not part of the check's own cache key.

## Scopes

Each language section takes `[[<section>.scope]]` entries for monorepos. With
none, the section covers the whole repository from the root. With some, each
listed directory is checked as its own unit, and a manifest found outside
every scope is an error rather than an unchecked directory.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `rust.scope.path` | string | required | A Rust workspace directory, relative to the root. |
| `js.scope.path` | string | required | A package directory, relative to the root. |
| `js.scope.package-manager` | `"bun"`, `"pnpm"`, `"npm"` | `js.package-manager` | This package's package manager, for a monorepo whose packages are locked with different ones. |
| `js.scope.check` | `"biome"`, `"none"` | `js.check` | This package's format and lint. |
| `js.scope.typecheck` | `"tsc"`, `"none"` | `js.typecheck` | This package's type check. |
| `js.scope.test` | `"script"`, `"none"` | `js.test` | This package's tests, for a package whose `test` script cannot run where the others' can (an end-to-end suite against a composed stack). |
| `python.scope.path` | string | required | A project directory, relative to the root. |
| `go.scope.path` | string | required | A module directory, relative to the root. |

A `[[js.scope]]` may override any of the `[js]` choices for that package
alone; a key it leaves out falls back to `[js]`. The overrides change which
commands the scope's checks run, so a result cached under the old choice is
not reused, and `vibe-check ci cache-spec` caches the store of every package
manager some scope uses. One directory listed twice with different overrides
is an error.

```toml
[js]
package-manager = "bun"
[[js.scope]]
path = "docs"
[[js.scope]]
path = "server/ui"
package-manager = "npm"
[[js.scope]]
path = "e2e"
test = "none"
```

Paths may not be absolute or contain `..`. Go is stricter: `./...` stops at a
nested `go.mod`, so once there is more than one module, every module,
including one at the root, must be listed.

```toml
[go]
[[go.scope]]
path = "."
[[go.scope]]
path = "tools"
```

## `[env]`

A check sees a fixed allowlist of the caller's environment (`PATH`, `HOME`,
`CI`, build flags such as `RUSTFLAGS`, cache locations), not all of it. A
build that needs another variable the job sets, such as `PKG_CONFIG_PATH` for
a system library, names it here:

```toml
[env]
pass = ["PKG_CONFIG_PATH", "FFMPEG_DIR"]
```

| Key | Type | Default | Meaning |
|---|---|---|---|
| `env.pass` | list of strings | `[]` | Variable names passed from the environment vibe-check runs in to every check's commands, when set. A name that looks like a credential (it contains `TOKEN`, `SECRET`, `KEY`, `PASSWORD`, `PASSWD`, `CREDENTIAL`, `AUTH`, `PRIVATE`, `SESSION`, `COOKIE`, `WEBHOOK` or `DATABASE_URL` in any case; has `PAT`, `PASS`, `PWD`, `CREDS` or `DSN` as a whole `_`-separated part after the first, as in `GH_PAT` but not `PATH` or `PWD`; or starts with `SSH_`, `GPG` or `GNUPG`) is refused, and vibe-check exits 2. |
| `env.pass-secrets` | list of strings | `[]` | Names that look like credentials, passed through anyway. Listing one here says on purpose that pull-request code may read it. |

Only names are configured; each value comes from the environment of the run.
Every passed variable that is set is part of the result-cache key, as a hash
of its value, so a different value misses the cache; the value itself is
never written to the key, the report or the cache-spec output. A name must be
letters, digits and `_`, not starting with a digit, and appear in one list
only.

A variable your mise configuration's `[env]` also declares gets the value mise
gives it, not the passed one. mise itself sees the passed value when it reads
that configuration, so an `[env]` entry can require it or build on it.

Names vibe-check sets or relies on itself are refused in both lists, and
vibe-check exits 2: the allowlist above (a check already sees it), `LC_ALL`,
`NO_COLOR` and `CARGO_TERM_COLOR` (every check is given fixed values), and
any name starting with `MISE_`, `GIT_CONFIG`, `GITHUB_`, `ACTIONS_`,
`RUNNER_` or `VIBE_CHECK_` (mise's isolation, git's injected configuration,
and the CI job's own outputs and credentials). Names are compared without
regard to case.

A check runs the pull request's code, and the file is read from the pull
request's head, so a name added to either list relative to the merge base is
reported as [weakening](#rules).

The allowlist is not a security boundary against pull-request code. A check
runs that code as the same user, so it can read its parent's environment
anyway (through `/proc` on Linux, for example). Keep secrets out of the
environment of the job that runs vibe-check altogether; `env.pass-secrets` is
for a credential the checks are meant to use, not a way to hide one.

## `[cache]`

What the GitHub Action saves for later runs. It never changes which checks run
or what they report.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `cache.save-dependencies` | `"always"`, `"default-branch"` | `"always"` | Which runs may save the dependency cache (build and tool directories, often gigabytes). `"default-branch"` lets only a run on the repository's default branch save it. |

GitHub gives a repository 10 GB of cache and evicts the least recently used
entries beyond that. A pull request that changes a lockfile saves an entry only
it can restore, which can push out the default branch's entries that every pull
request restores. With `"default-branch"` such a pull request restores the
closest default-branch entry on every run and rebuilds what differs. The
workflow must also run on pushes to the default branch, or nothing is ever
saved.

The result cache is not affected: it is small, and every run saves it.
[How the action caches](ci.md#how-the-action-caches) has the other rules.

## Triggers

`vibe-check run --changed` runs only the checks a local change touches, for a
[git hook](ci.md#git-hooks). A check it leaves out is reported as skipped, with
the reason. What touches a check is its trigger:

- a check of a language: that language's sources, manifests, lockfiles and tool
  configuration. For Rust: `*.rs`, `Cargo.toml`, `Cargo.lock`, anything in a
  `.cargo` directory, `.config/nextest.toml`, the toolchain file, and the
  `rustfmt`, `clippy` and `deny` configuration;
- `repo.actionlint`, `repo.zizmor`, `repo.shellcheck`, `repo.shfmt` and
  `repo.taplo`: the files they check and their configuration;
- `repo.dependable`: dependency manifests and lockfiles;
- `repo.typos`, `[[repo.command]]` and `[[repo.freshness]]`: any file;
- `repo.commits`: any commit, so it runs only when `--range` names some.

A changed submodule, or one the change adds or removes, touches every check that
may read files in it, since what changed inside is not known: all of these but
`repo.shellcheck`, `repo.shfmt`, `repo.taplo` and `repo.commits`. `go.fmt`,
`repo.actionlint` and `repo.zizmor` leave out a submodule outside their scope.
So does a changed link to a directory, or another repository inside this one.

A change to `vibe-check.toml` touches every check but `repo.commits`. A check
that a touched one needs, such as `js.install`, runs too.

This is a shortcut, not a proof. A Rust test can read `README.md`, and an edit
to that file does not run it. CI refuses `--changed` and runs everything. Where
a check depends on more, or on less, say so:

```toml
[trigger]
"rust.test" = ["*.rs", "Cargo.toml", "Cargo.lock", "tests/data/**"]

[[repo.command]]
name = "requirements"
command = ["cargo", "xtask", "requirements"]
trigger = ["*.rs", "docs/requirements.md"]
```

- A list replaces the built-in trigger; it does not add to it.
- A key of `[trigger]` is a check id or an instance id, and the instance id
  wins. A `[[repo.command]]` or `[[repo.freshness]]` takes the key on its own
  entry, not in the table.
- A glob without `/` matches a file name in any directory. One with `/` matches
  the path from the repository root. `*` is any text and `?` one character
  within a name, and `**` between slashes is any number of directories.
- An empty list, a leading or trailing `/`, `..`, and `[`, `]`, `{`, `}`, `\` or
  a leading `!` are errors, and vibe-check exits 2.
- A change inside a submodule, committed or not, shows as a change to the
  submodule's path, whatever `ignore` setting `.gitmodules` has for it. A glob
  must match that path, as `sub` or `sub/**` does and `sub/*.yml` does not.
- Triggers are not part of a cache key.

## Baselines

A baselined check runs on the merge base too, and a finding that already
exists there is reported as `pre-existing` and does not block. Only new
findings block. A failure that still blocks says the baseline ran and how
many of its findings it matched. A baseline that could not be established
(the merge-base checkout failed, or the check there errored, or failed
without a finding read from its output) is an `error`, with every finding
counted as new.

The merge-base checkout has the submodules your checkout has initialised,
at the commits the merge base records, taken offline from the objects your
checkout already holds. A recorded commit it does not hold is never fetched:
the baseline is unavailable instead. So is a submodule path your checkout
reaches through a symbolic link, or whose `.git` does not lead into your
checkout's own git directory: git is never run there.

A Rust check runs on a merge base that commits no `Cargo.lock` without
`--locked`, so the pull request that first commits the lockfile still has a
baseline: cargo resolves one in the throwaway merge-base checkout. Your
checkout always runs with `--locked`.

`rust.advisories`, `go.vuln` and `repo.dependable` are baselined by default,
because a new advisory against an old dependency is not the pull request's
fault. Everything else is not. Override per check id or instance id:

```toml
[baseline]
"repo.typos" = true          # adopt typos on an old codebase
"repo.dependable" = false    # every advisory blocks
```

## Waivers

A waiver lets a failing check pass, loudly: the report lists every waiver
that applied.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `waive.check` | string | required | A check id or instance id. |
| `waive.reason` | string | required | Why. Must not be empty. |
| `waive.until` | date | required | The last day the waiver applies, as a TOML date (`2027-01-15`). |

`until` is compared with the head commit's committer date in UTC, never the
clock of the machine running the check, so a re-run gives the same result.
The waiver holds through the whole of that day. After it, the check blocks
again and the report says the waiver expired.

Two other ways to let a check through:

- **Commit trailer.** A line `Vibe-Check-Waive: <check> (<reason>)` in the
  head commit's message waives that check for that commit only. The next
  commit does not carry it.
- **`--skip <check>`** on the command line, for local runs. It is rejected
  when `CI` is set.
