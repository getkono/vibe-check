//! The enumerated check catalogue.
//!
//! Every check vibe-check can run is built here, from the configuration, as
//! data: which tool, which arguments, which files it reads, how its output is
//! read, whether findings on the merge base are tolerated. Nothing here runs
//! anything; `vibe-check-runner` turns a [`CheckDef`] into processes.
//!
//! Because a check is data, its definition can be hashed into the result
//! cache key, so changing a flag (say `features = "default"`) misses the cache
//! the way it should.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use camino::{Utf8Path, Utf8PathBuf};
use serde::Serialize;

use crate::config::{
    ActionsTool, CommandGroup, CommandOrder, Commits, Config, DepsTool, Features, GoLint, JsCheck,
    JsTest, JsTypecheck, LegCheck, MsrvTest, PackageManager, Platform, Powerset, PythonCheck,
    PythonTest, PythonTypecheck, RepoConfig, RustCoverage, RustFmt, RustLeg, RustTarget, RustTest,
    Scope, ShellTool, TargetTool, TomlTool,
};
use crate::ecosystem::Ecosystem;

/// One argument of a step, possibly filled in at run time.
#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Arg {
    /// A literal argument.
    Lit(String),
    /// The merge base commit.
    Base,
    /// The head commit.
    Head,
    /// `BASE..HEAD` as one argument.
    Range,
    /// A file holding the diff of the Rust files between the merge base and
    /// the tree the check runs in, in the paths of the scope's Cargo
    /// workspace. Where that diff is empty, the check passes and runs no step.
    Diff,
    /// Every tracked file the check's inputs select, as separate arguments.
    Files,
    /// `--exclude NAME` for each member of the scope's Cargo workspace that
    /// declares no `rust-version`, read from the manifests at run time. The
    /// runner fails the step when a manifest cannot be read, or when no
    /// member declares one, since there would be nothing left to check.
    ExcludeWithoutRustVersion,
    /// `-p NAME` and the features to turn on, for the members of the scope's
    /// Cargo workspace that declare a `rust-version`. Members that need
    /// different features take a run of the step each, so the runner runs it
    /// once per set of features, from what `cargo metadata` lists.
    Members(MemberFeatures),
    /// The file of [`CheckDef::project_files`] the runner found for the
    /// scope, as a path relative to the scope (`tsconfig.json`, or
    /// `../tsconfig.json` for one in a directory above it). For a tool that
    /// reads only the file in the directory it runs in (`tsc -b`).
    ProjectFile,
}

impl fmt::Display for Arg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Lit(s) => f.write_str(s),
            Self::Base => f.write_str("{base}"),
            Self::Head => f.write_str("{head}"),
            Self::Range => f.write_str("{base}..{head}"),
            Self::Diff => f.write_str("{diff}"),
            Self::Files => f.write_str("{files}"),
            Self::ExcludeWithoutRustVersion => f.write_str("{exclude-without-rust-version}"),
            Self::Members(select) => select.fmt(f),
            Self::ProjectFile => f.write_str("{project-file}"),
        }
    }
}

/// The features [`Arg::Members`] turns on in each member.
///
/// Feature names say nothing about their package, so one name means that
/// feature in every member that declares it.
#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct MemberFeatures {
    /// The features on besides the default ones; `None` for every feature.
    pub on: Option<Vec<String>>,
    /// The features that stay off, and with each of them every feature of the
    /// same member that turns it on. Where `default` is one, the features it
    /// turns on that are not are named instead.
    pub off: Vec<String>,
    /// Whether to leave out the members that declare none of `on`.
    pub declaring: bool,
}

impl fmt::Display for MemberFeatures {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.declaring {
            "{members with these: "
        } else {
            "{members: "
        })?;
        match &self.on {
            None => f.write_str("all features")?,
            Some(on) if on.is_empty() => f.write_str("default features")?,
            Some(on) => write!(f, "default features and {}", on.join(","))?,
        }
        if !self.off.is_empty() {
            write!(f, ", without {}", self.off.join(","))?;
        }
        f.write_str("}")
    }
}

/// Packages of the scope's Cargo workspace.
#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Packages {
    /// Every member: `--workspace`.
    Workspace,
    /// The members of these names: `-p NAME` for each.
    Named(Vec<String>),
}

/// One process a check runs. A check passes only if every step does.
#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
pub struct Step {
    /// The tool-map entry that provides `program`, or `None` for a program the
    /// repository supplies itself (a freshness command).
    pub tool: Option<String>,
    /// The program to execute.
    pub program: String,
    /// Its arguments, never joined into a shell string.
    pub args: Vec<Arg>,
    /// Extra environment for this step.
    pub env: BTreeMap<String, String>,
    /// Further tool-map entries `program` runs in turn, provided beside
    /// `tool`: `cargo llvm-cov nextest` runs `cargo nextest`, so the
    /// cargo-nextest that `rust.test` would use has to be on its `PATH` too.
    /// Left out of the serialized form when empty, so adding it moved no
    /// other check's cache key.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub with: Vec<String>,
    /// The packages whose doctests this step runs. `cargo test --doc` fails
    /// where none of them has a library that can have any, so the runner
    /// leaves the step out where cargo says that is so, and runs it wherever
    /// cargo does not say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doctests_of: Option<Packages>,
}

impl Step {
    fn new(tool: &str, program: &str, args: &[&str]) -> Self {
        Self {
            tool: Some(tool.to_owned()),
            program: program.to_owned(),
            args: args.iter().map(|a| Arg::Lit((*a).to_owned())).collect(),
            env: BTreeMap::new(),
            with: Vec::new(),
            doctests_of: None,
        }
    }

    /// `cargo ARGS --locked`, run on `tool`: a cargo step that may not
    /// rewrite `Cargo.lock`.
    ///
    /// Without `--locked`, cargo updates a lockfile that does not match the
    /// manifests and carries on, so whichever check ran first would rewrite
    /// the committed `Cargo.lock` and every check would then pass on a
    /// resolution nobody committed. With it, a stale or missing lockfile
    /// fails the step, and cargo's error names `Cargo.lock`. Every Rust
    /// step that resolves the dependency graph is built here so that none
    /// can leave the flag out; `--locked` follows `args`, so `args` must end
    /// before any `--` and, for cargo-deny, before its subcommand.
    ///
    /// `cargo fmt` is not built here: it reads the workspace with
    /// `cargo metadata --no-deps`, which resolves nothing and never writes
    /// the lockfile, and it accepts no `--locked`.
    fn cargo(tool: &str, args: &[&str]) -> Self {
        Self::new(tool, "cargo", args).lits(&["--locked"])
    }

    fn with(mut self, tool: &str) -> Self {
        self.with.push(tool.to_owned());
        self
    }

    fn arg(mut self, arg: Arg) -> Self {
        self.args.push(arg);
        self
    }

    fn lits(mut self, args: &[&str]) -> Self {
        self.args
            .extend(args.iter().map(|a| Arg::Lit((*a).to_owned())));
        self
    }

    fn env(mut self, key: &str, value: &str) -> Self {
        self.env.insert(key.to_owned(), value.to_owned());
        self
    }

    /// The tool-map ids this step needs: `tool`, then `with`.
    pub fn tools(&self) -> impl Iterator<Item = &str> {
        self.tool
            .as_deref()
            .into_iter()
            .chain(self.with.iter().map(String::as_str))
    }

    /// What [`Arg::Members`] selects, for a step that has it.
    #[must_use]
    pub fn members(&self) -> Option<&MemberFeatures> {
        self.args.iter().find_map(|arg| match arg {
            Arg::Members(select) => Some(select),
            _ => None,
        })
    }

    /// This step with `args` in the place of [`Arg::Members`].
    #[must_use]
    pub fn with_members(&self, args: &[String]) -> Self {
        let mut step = self.clone();
        step.args = self
            .args
            .iter()
            .flat_map(|arg| match arg {
                Arg::Members(_) => args.iter().cloned().map(Arg::Lit).collect(),
                other => vec![other.clone()],
            })
            .collect();
        step
    }

    /// The Rust version the step asks rustup's `cargo` for, as `+VERSION`.
    #[must_use]
    pub fn rust_version(&self) -> Option<&str> {
        match self.args.first() {
            Some(Arg::Lit(arg)) => arg
                .strip_prefix('+')
                .filter(|v| v.starts_with(|c: char| c.is_ascii_digit())),
            _ => None,
        }
    }

    /// The target whose standard library the step's cargo needs from rustup:
    /// its `--target`. None for [`CROSS_TOOL`], which installs what its
    /// container needs itself.
    #[must_use]
    pub fn rustup_target(&self) -> Option<&str> {
        if self.tool.as_deref() != Some("cargo") {
            return None;
        }
        let flag = |arg: &Arg| matches!(arg, Arg::Lit(a) if a == "--target");
        match self.args.get(self.args.iter().position(flag)? + 1) {
            Some(Arg::Lit(triple)) => Some(triple),
            _ => None,
        }
    }

    /// The step as a command line, for display.
    #[must_use]
    pub fn display(&self) -> String {
        let mut out = self.program.clone();
        for arg in &self.args {
            out.push(' ');
            out.push_str(&arg.to_string());
        }
        out
    }
}

/// How a check's output becomes findings.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutputFormat {
    /// No findings are extracted; the exit code alone decides.
    ExitCode,
    /// `path:line[:col]: message [rule]` lines on stdout or stderr; the
    /// trailing `[rule]` is optional.
    Located,
    /// [`Self::Located`] lines whose message opens `error:` or `error[`:
    /// mypy's and ty's, which print non-failing `warning` and `note` lines in
    /// the same shape.
    LocatedErrors,
    /// Every non-empty stdout line is a path that needs attention.
    PathList,
    /// `cargo fmt -- --files-with-diff`: [`Self::PathList`] on stdout. A
    /// stderr warning that rustfmt ignored a configured option (a
    /// nightly-only one on another toolchain, or one it does not know) makes
    /// the check an error: it checked less than the repository configured.
    Rustfmt,
    /// SARIF 2.1.0 on stdout.
    Sarif,
    /// cargo's `--message-format=json` stream: compiler diagnostics from
    /// rustc, clippy and rustdoc.
    CargoJson,
    /// Failed tests in cargo-nextest's or libtest's human output.
    RustTests,
    /// cargo-mutants' `MISSED` and `TIMEOUT` lines.
    CargoMutants,
    /// cargo-deny's `--format json` diagnostics, one object per stderr line.
    CargoDeny,
    /// taplo's `the file is not properly formatted path="…"` log lines.
    Taplo,
    /// convco's `FAIL  <sha>  <reason>  <subject>` lines.
    Convco,
    /// dependable's `check --format json` document.
    Dependable,
    /// biome's `--reporter=github` workflow-command lines.
    Biome,
    /// tsc's `path(line,col): error TSnnnn: message` lines.
    Tsc,
    /// ruff's `--output-format json` array, from `check` and `format --check`.
    Ruff,
    /// pyright's `--outputjson` document.
    Pyright,
    /// pytest's short test summary: `FAILED` and `ERROR` lines.
    Pytest,
    /// golangci-lint's `--output.json.path=stdout` document.
    GolangciLint,
    /// `go test`'s `--- FAIL:` and `FAIL <package>` lines.
    GoTest,
    /// govulncheck's `-format json` message stream.
    Govulncheck,
}

impl OutputFormat {
    /// The kebab-case name used in every output format.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExitCode => "exit-code",
            Self::Located => "located",
            Self::LocatedErrors => "located-errors",
            Self::PathList => "path-list",
            Self::Rustfmt => "rustfmt",
            Self::Sarif => "sarif",
            Self::CargoJson => "cargo-json",
            Self::RustTests => "rust-tests",
            Self::CargoMutants => "cargo-mutants",
            Self::CargoDeny => "cargo-deny",
            Self::Taplo => "taplo",
            Self::Convco => "convco",
            Self::Dependable => "dependable",
            Self::Biome => "biome",
            Self::Tsc => "tsc",
            Self::Ruff => "ruff",
            Self::Pyright => "pyright",
            Self::Pytest => "pytest",
            Self::GolangciLint => "golangci-lint",
            Self::GoTest => "go-test",
            Self::Govulncheck => "govulncheck",
        }
    }
}

/// When a check's last step counts as a pass.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PassWhen {
    /// Exit status zero.
    ExitZero,
    /// Exit status zero and no findings (for tools like `gofmt -l` that exit
    /// zero while listing problems).
    ExitZeroAndNoFindings,
}

/// What a check reads, for the result cache key and for "touched by the
/// pull request". It must cover every file the tool can read, or a cached
/// pass outlives a change that fails it (see [`crate::cache`]).
#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Inputs {
    /// Tracked files under the check's scope that match, plus the named
    /// files in each directory above the scope (a workspace-root
    /// `Cargo.lock`, a `.shellcheckrc` the tool finds by walking up).
    ///
    /// Only for a tool whose file set is fixed: one given its files as
    /// arguments ([`Arg::Files`]), or one that reads a fixed set of
    /// extensions whatever the project configures. The files matched by
    /// `dirs` and `extensions` are the ones [`Arg::Files`] passes; `names`
    /// are configuration the tool finds itself, hashed and never passed.
    Files {
        /// Only files under one of these directories (relative to the scope);
        /// empty means anywhere in the scope.
        dirs: Vec<String>,
        /// File extensions, without the dot.
        extensions: Vec<String>,
        /// Exact file names, or scope-relative paths.
        names: Vec<String>,
        /// Whether the tool finds its own files, and so also reads those in
        /// a submodule, of which git lists the path alone
        /// ([`Inputs::matches_directory`]).
        submodules: bool,
    },
    /// Every tracked file in the repository, whatever the check's scope.
    /// Compiling and testing can read anything: a path dependency or a JS
    /// `file:` dependency outside the scope, a workspace-root lockfile,
    /// `.cargo/config.toml`, `include_str!`, fixtures, build scripts. So can
    /// a tool whose file set and configuration the project chooses: biome's
    /// `extends` and ruff's `extend` name any path, and biome's project
    /// rules read sibling packages' modules.
    Repository,
    /// The commits between the merge base and head.
    CommitRange,
    /// Results depend on something outside the repository (an advisory
    /// database), so they are never cached.
    Uncacheable,
}

impl Inputs {
    fn files(extensions: &[&str], names: &[&str]) -> Self {
        Self::Files {
            dirs: Vec::new(),
            extensions: extensions.iter().map(|s| (*s).to_owned()).collect(),
            names: names.iter().map(|s| (*s).to_owned()).collect(),
            submodules: false,
        }
    }

    /// [`Inputs::files`] for a tool that is given a directory, or nothing,
    /// and finds the files itself.
    fn found_files(extensions: &[&str], names: &[&str]) -> Self {
        let mut inputs = Self::files(extensions, names);
        if let Self::Files { submodules, .. } = &mut inputs {
            *submodules = true;
        }
        inputs
    }

    /// Whether a repository-relative path is an input of a check in `scope`.
    ///
    /// Outside the scope, a file matches only when it is one of the named
    /// files in a directory the scope sits under: `Cargo.lock` at the root
    /// is an input of a check scoped to `crates/a`, `src/lib.rs` at the root
    /// is not. Commit-range and uncacheable inputs match no file.
    #[must_use]
    pub fn matches(&self, scope: &Utf8Path, path: &Utf8Path) -> bool {
        let (dirs, extensions, names) = match self {
            Self::Files {
                dirs,
                extensions,
                names,
                ..
            } => (dirs, extensions, names),
            Self::Repository => return true,
            Self::CommitRange | Self::Uncacheable => return false,
        };
        let relative = if scope == "." {
            path
        } else {
            match path.strip_prefix(scope) {
                Ok(rest) => rest,
                Err(_) => return named_above(scope, names, path),
            }
        };
        if !dirs.is_empty() && !dirs.iter().any(|d| relative.starts_with(d)) {
            return false;
        }
        if extensions.is_empty() && names.is_empty() {
            return true;
        }
        relative
            .extension()
            .is_some_and(|ext| extensions.iter().any(|e| e == ext))
            || relative
                .file_name()
                .is_some_and(|name| names.iter().any(|n| n == name))
            || names.iter().any(|n| relative == n)
    }

    /// Whether `path`, which git lists and which is a directory on disk, is
    /// an input of a check in `scope`: a submodule, or a link to a directory.
    /// Git lists nothing inside it, so what it holds is known only by its own
    /// state, whatever [`Inputs::matches`] says of its name.
    ///
    /// A submodule the scope lies in counts, since the files of the scope are
    /// then in it. So does a link there, whose state does not cover them: the
    /// runner gives a check whose scope is behind a link no key at all.
    #[must_use]
    pub fn matches_directory(&self, scope: &Utf8Path, path: &Utf8Path) -> bool {
        match self {
            Self::Files { submodules, .. } => {
                *submodules && (scope == "." || path.starts_with(scope) || scope.starts_with(path))
            }
            Self::Repository => true,
            Self::CommitRange | Self::Uncacheable => false,
        }
    }

    /// Whether a repository-relative path is one [`Arg::Files`] passes to a
    /// check in `scope`: an input the tool works on, as opposed to the
    /// configuration it finds itself. For [`Inputs::Files`] that is a file
    /// in the scope matched by `dirs` and `extensions`, never one matched
    /// only by `names` (shellcheck given `.shellcheckrc` would lint it as a
    /// script); for any other kind it is every input. Every operand is an
    /// input.
    #[must_use]
    pub fn operand(&self, scope: &Utf8Path, path: &Utf8Path) -> bool {
        if !self.matches(scope, path) {
            return false;
        }
        let Self::Files { extensions, .. } = self else {
            return true;
        };
        let in_scope = scope == "." || path.starts_with(scope);
        in_scope
            && (extensions.is_empty()
                || path
                    .extension()
                    .is_some_and(|ext| extensions.iter().any(|e| e == ext)))
    }
}

/// Whether `path` is one of `names` placed directly in a directory above
/// `scope`, the repository root included. Tools find these by walking up from
/// where they run (a workspace's `Cargo.lock`, `rustfmt.toml`, a JS
/// workspace's lockfile), so they shape the result of a check that never sees
/// the rest of that directory.
fn named_above(scope: &Utf8Path, names: &[String], path: &Utf8Path) -> bool {
    scope.ancestors().skip(1).any(|dir| {
        path.strip_prefix(dir)
            .is_ok_and(|rest| names.iter().any(|n| rest == n))
    })
}

/// The exclusive group of checks that rewrite tracked files (a freshness
/// command). Sharing a lock among themselves is not enough, since every other
/// check reads those files: the engine runs each of them alone, after
/// everything else has finished, fails it when it changed a tracked file or
/// wrote an untracked one that is not ignored, and puts back the tracked files
/// it changed that had no uncommitted changes.
pub const WORKTREE_WRITER: &str = "worktree";

/// The variable `rust.rustflags` sets on each step it applies to.
pub const RUSTFLAGS: &str = "RUSTFLAGS";

/// The variable that names cargo's target directory.
pub const CARGO_TARGET_DIR: &str = "CARGO_TARGET_DIR";

/// Give every step of `def` the configured compiler flags, where there are
/// any. The steps that compile nothing get them too: one without would see
/// the caller's `RUSTFLAGS`, and the check's cache key would depend on it.
fn set_rustflags(config: &Config, def: &mut CheckDef) {
    let Some(flags) = config.rustflags() else {
        return;
    };
    let flags = flags.join(" ");
    for step in def.steps.iter_mut().chain(&mut def.fix) {
        step.env.insert(RUSTFLAGS.to_owned(), flags.clone());
    }
}

/// The exclusive group every `js.install` runs in, whatever its scope.
///
/// Scopes in one package-manager workspace (a root and its `workspaces`
/// members) install into the same `node_modules`, and two installs there at
/// once fail on each other's copies and links. Which scopes share a workspace
/// is in files the catalogue does not read, and scopes that share none still
/// share the package manager's global cache, so installs run one at a time.
pub const JS_INSTALL: &str = "js-install";

/// The tool-map id of cross, which runs cargo in a container.
pub const CROSS_TOOL: &str = "cross";

/// The tool-map id of cargo-mutants, whose exit status says whether it tested
/// any mutant.
pub const MUTANTS_TOOL: &str = "cargo-mutants";

/// The time limit of `rust.mutants`, in seconds: it builds and runs the tests
/// once for each mutant, so the limit of the other checks is too short. It is
/// below the six hours after which GitHub ends a job, so that a run that takes
/// too long is reported by vibe-check, beside every other result.
const MUTANTS_TIME_LIMIT: u64 = 5 * 3600;

/// Where `rust.coverage` writes its lcov report, relative to the scope it
/// runs in. dist/run.sh reads the same path for the action's output.
const COVERAGE_LCOV: &str = "target/lcov.info";

/// A fully described check, ready to run.
#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
pub struct CheckDef {
    /// Catalogue id, such as `rust.clippy`, or `rust.clippy#NAME` for a
    /// `[[rust.leg]]`. Waivers, `--check` and `--skip` accept it, and then it
    /// covers every scope.
    pub check: String,
    /// Repository-relative directory the check runs in; `.` for the root.
    pub scope: Utf8PathBuf,
    /// Which ecosystem it belongs to.
    pub ecosystem: Ecosystem,
    /// One line for humans.
    pub summary: String,
    /// What runs, in order.
    pub steps: Vec<Step>,
    /// What `--fix` runs before `steps`, when the tool can fix.
    pub fix: Vec<Step>,
    /// How output becomes findings.
    pub output: OutputFormat,
    /// When the check passes.
    pub pass_when: PassWhen,
    /// What it reads.
    pub inputs: Inputs,
    /// Whether findings already on the merge base are non-blocking unless the
    /// configuration says otherwise.
    pub baseline_default: bool,
    /// Checks that share a resource (cargo's `target/`) run one at a time.
    /// [`WORKTREE_WRITER`] is stronger: such a check runs alone, after every
    /// other check.
    pub exclusive: Option<String>,
    /// Whether the check cannot run without a merge base.
    pub needs_base: bool,
    /// The time limit of each step, in seconds, for a check that needs more
    /// than the run's own. Left out of the serialized form when `None`, so
    /// adding it moved no other check's cache key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_limit: Option<u64>,
    /// Instance ids that must pass first (an install step).
    pub requires: Vec<String>,
    /// File names the tool reads its project from, looking in the directory
    /// it runs in and then each one above it: tsc's `tsconfig.json`. Where
    /// none is in the scope or a directory above it within the repository,
    /// the check cannot run and errors naming the file, rather than running
    /// a tool with no project (tsc prints its help and exits 1). Empty for a
    /// tool that needs no such file. Left out of the serialized form when
    /// empty, so adding it moved no other check's cache key.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub project_files: Vec<String>,
    /// What runs instead of `steps` when the project file found for the scope
    /// is a solution-style `tsconfig.json`: one with `references` and no
    /// inputs of its own (`"files": []`), over which `tsc --noEmit` checks
    /// no file and exits 0. Build mode checks each referenced project.
    /// Empty for a check that reads no such file. Left out of the serialized
    /// form when empty, so adding it moved no other check's cache key.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub solution_steps: Vec<Step>,
    /// The project's own install of the check's tool, run instead of the tool
    /// map's where the scope's package declares it. `None` for a check whose
    /// tool always comes from the tool map. Left out of the serialized form
    /// when `None`, so adding it moved no other check's cache key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_tool: Option<ProjectTool>,
    /// Whether the steps run in a throwaway copy of the tree rather than in
    /// the tree itself, for a check whose steps write tracked files on
    /// purpose (`cargo generate-lockfile`) and must leave the committed ones
    /// as they are. The copy holds every file the run reads as the tree:
    /// tracked files, uncommitted edits included, and untracked files that
    /// are not ignored. Left out of the serialized form when `false`, so
    /// adding it moved no other check's cache key.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub isolated: bool,
    /// Whether the steps run with a temporary directory of the check's own,
    /// made for it and removed after it: for the checks that run a test
    /// suite, whose leftovers would otherwise pile up in the caller's. Left
    /// out of the serialized form when `false`, so adding it moved no other
    /// check's cache key.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub private_temp: bool,
    /// The patterns of `rust.test-leaks`: with [`Self::private_temp`], what
    /// fails the check when its steps passed and left an entry one of them
    /// matches ([`crate::config::leak_matches`]) in that directory. Left out
    /// of the serialized form when empty, so adding it moved no other
    /// check's cache key.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub test_leaks: Vec<String>,
    /// For a repository command marked `order = "first"`, its position among
    /// the configuration's commands: it starts before every check of its wave
    /// and group without one, lowest first. It says when the check runs, not
    /// what it does, so [`crate::cache::key`] leaves it out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_first: Option<usize>,
    /// For a repository command with `platforms`, the only operating systems
    /// it runs on; empty for a check that runs on every one. It says where
    /// the check runs, not what it does, so [`crate::cache::key`] leaves it
    /// out.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub platforms: BTreeSet<Platform>,
    /// The repository's own line for a repository command, carried to its
    /// result. Text for the reader alone, so [`crate::cache::key`] leaves it
    /// out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// A check tool the project can pin itself, by declaring the package that
/// provides it as a dependency of the scope's package: the repository's pin
/// wins, and for a JS tool its lockfile is that pin. Where the scope's
/// `package.json` declares [`ProjectTool::package`] in `dependencies`,
/// `devDependencies` or `optionalDependencies`, the runner runs
/// [`ProjectTool::steps`] (and [`ProjectTool::fix`]) instead of the check's
/// own. A [`ProjectTool::required`] one has no other source: its steps
/// always run the project's install.
///
/// They run the installed `node_modules/.bin/<bin>` the runner resolved,
/// by its path, never through the package manager's exec: `bun x
/// --no-install` and `pnpm exec` fall back to whatever of the same name is
/// on `PATH`, `pnpm exec` installs first where `node_modules` does not match
/// the manifest, and `npm exec` asks the registry. A declared package the
/// install did not provide is an error, never a fall back to the tool map:
/// that would run a version the project did not pin.
#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
pub struct ProjectTool {
    /// The tool-map id the project's install stands in for (`biome`), or
    /// the tool's name where it has none ([`Self::required`]: `tsc`).
    pub tool: String,
    /// The npm package that provides it (`@biomejs/biome`).
    pub package: String,
    /// The name of its entry in `node_modules/.bin`.
    pub bin: String,
    /// The tool-map id each step runs under: the scope's package manager,
    /// whose toolchain the entry's interpreter comes from.
    pub manager: String,
    /// The program and arguments the entry runs under, ahead of its path:
    /// `bun --no-install` for bun, whose entries are scripts for `node` and
    /// which a repository may pin without node. Empty where the entry runs
    /// itself (npm's link to a `#!/usr/bin/env node` script, or pnpm's shell
    /// wrapper), with `node` from the toolchain on `PATH`.
    pub runtime: Vec<String>,
    /// The arguments that print its version.
    pub version: Vec<String>,
    /// The arguments that run instead of the check's steps.
    pub args: Vec<String>,
    /// The arguments that `--fix` runs instead of the check's fix steps.
    /// Empty for a check with no fix.
    pub fix: Vec<String>,
    /// The arguments that run instead of the check's solution steps
    /// ([`CheckDef::solution_steps`]). Empty for a check with none. Left out
    /// of the serialized form when empty, so adding it moved no other
    /// check's cache key.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub solution: Vec<Arg>,
    /// Whether the check runs the project's install alone, declared or not:
    /// no tool-map entry stands in for it (tsc), so a scope whose install
    /// did not provide it is an error naming the install. Its steps are
    /// then the check's own, shown with [`Self::shown_bin`]. Left out of the
    /// serialized form when `false`, so adding it moved no other check's
    /// cache key.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
}

impl ProjectTool {
    /// The entry's path as shown where none is resolved yet.
    #[must_use]
    pub fn shown_bin(&self) -> String {
        format!("node_modules/.bin/{}", self.bin)
    }

    /// The step that runs the entry at `bin` with `args`.
    #[must_use]
    pub fn step(&self, bin: &str, args: &[String]) -> Step {
        self.step_with(bin, args.iter().cloned().map(Arg::Lit).collect())
    }

    /// [`Self::step`] with arguments that may be filled in at run time.
    fn step_with(&self, bin: &str, args: Vec<Arg>) -> Step {
        let (program, lead) = match self.runtime.split_first() {
            Some((program, rest)) => (program.clone(), [rest, &[bin.to_owned()]].concat()),
            None => (bin.to_owned(), Vec::new()),
        };
        Step {
            tool: Some(self.manager.clone()),
            program,
            args: lead.into_iter().map(Arg::Lit).chain(args).collect(),
            env: BTreeMap::new(),
            with: Vec::new(),
            doctests_of: None,
        }
    }

    /// The step that prints the version of the entry at `bin`.
    #[must_use]
    pub fn version_step(&self, bin: &str) -> Step {
        self.step(bin, &self.version)
    }

    /// What runs instead of the check's steps, with the entry at `bin`.
    #[must_use]
    pub fn steps(&self, bin: &str) -> Vec<Step> {
        vec![self.step(bin, &self.args)]
    }

    /// What `--fix` runs instead of the check's fix steps, with the entry at
    /// `bin`.
    #[must_use]
    pub fn fix_steps(&self, bin: &str) -> Vec<Step> {
        if self.fix.is_empty() {
            return Vec::new();
        }
        vec![self.step(bin, &self.fix)]
    }

    /// What runs instead of the check's solution steps, with the entry at
    /// `bin`: none where it has none.
    #[must_use]
    pub fn solution_steps(&self, bin: &str) -> Vec<Step> {
        if self.solution.is_empty() {
            return Vec::new();
        }
        vec![self.step_with(bin, self.solution.clone())]
    }
}

impl CheckDef {
    /// The instance id: the check id, plus `@scope` outside the root.
    #[must_use]
    pub fn instance_id(&self) -> String {
        instance_id(&self.check, &self.scope)
    }

    /// Whether `selector` names this check: its id, its instance id, or its
    /// ecosystem.
    #[must_use]
    pub fn selected_by(&self, selector: &str) -> bool {
        selector == self.check
            || selector == self.instance_id()
            || selector == self.ecosystem.as_str()
    }

    /// This check with cargo's `--locked` taken out of every step, for a
    /// merge-base run whose tree commits no `Cargo.lock`.
    ///
    /// The pull request that first commits the lockfile would otherwise
    /// find its merge base failing every Rust check with no finding, so a
    /// baseline (on by default for `rust.advisories`) could never be
    /// established and a finding already on the merge base would block.
    /// The merge-base tree is a throwaway checkout, so the lockfile cargo
    /// writes there touches nothing tracked; the head still runs locked.
    #[must_use]
    pub fn unlocked(&self) -> Self {
        let locked = Arg::Lit("--locked".to_owned());
        let mut def = self.clone();
        for step in def
            .steps
            .iter_mut()
            .chain(&mut def.fix)
            .chain(&mut def.solution_steps)
        {
            step.args.retain(|a| *a != locked);
        }
        def
    }

    /// Whether a step is given the merge base ([`Arg::Base`]), or the diff
    /// from it ([`Arg::Diff`]), so that the result depends on which commit
    /// that is.
    #[must_use]
    pub fn is_given_base(&self) -> bool {
        self.steps
            .iter()
            .chain(&self.fix)
            .chain(&self.solution_steps)
            .any(|step| step.args.contains(&Arg::Base) || step.args.contains(&Arg::Diff))
    }

    /// Whether the check runs on `os`, named as [`std::env::consts::OS`]
    /// does.
    #[must_use]
    pub fn runs_on(&self, os: &str) -> bool {
        self.platforms.is_empty() || self.platforms.iter().any(|p| p.as_str() == os)
    }

    /// The platforms the check is limited to, for a reader; `None` for one
    /// that runs on every platform.
    #[must_use]
    pub fn only_on(&self) -> Option<String> {
        let names: Vec<&str> = self.platforms.iter().map(|p| p.as_str()).collect();
        (!names.is_empty()).then(|| names.join(", "))
    }

    /// The tool-map ids this check needs.
    #[must_use]
    pub fn tools(&self) -> Vec<&str> {
        let mut tools: Vec<&str> = self
            .steps
            .iter()
            .chain(&self.fix)
            .chain(&self.solution_steps)
            .flat_map(Step::tools)
            .chain(self.project_tool.iter().map(|p| p.manager.as_str()))
            .collect();
        tools.sort_unstable();
        tools.dedup();
        tools
    }
}

/// `check` for the root scope, `check@scope` elsewhere.
#[must_use]
pub fn instance_id(check: &str, scope: &Utf8Path) -> String {
    if scope == "." {
        check.to_owned()
    } else {
        format!("{check}@{scope}")
    }
}

struct Builder {
    ecosystem: Ecosystem,
    scope: Utf8PathBuf,
    defs: Vec<CheckDef>,
}

impl Builder {
    fn add(
        &mut self,
        check: &str,
        summary: &str,
        steps: Vec<Step>,
        inputs: Inputs,
    ) -> &mut CheckDef {
        self.defs.push(CheckDef {
            check: check.to_owned(),
            scope: self.scope.clone(),
            ecosystem: self.ecosystem,
            summary: summary.to_owned(),
            steps,
            fix: Vec::new(),
            output: OutputFormat::ExitCode,
            pass_when: PassWhen::ExitZero,
            inputs,
            baseline_default: false,
            exclusive: None,
            needs_base: false,
            time_limit: None,
            requires: Vec::new(),
            project_files: Vec::new(),
            solution_steps: Vec::new(),
            project_tool: None,
            isolated: false,
            private_temp: false,
            test_leaks: Vec::new(),
            start_first: None,
            platforms: BTreeSet::new(),
            description: None,
        });
        let last = self.defs.len() - 1;
        &mut self.defs[last]
    }
}

fn scopes(list: &[Scope]) -> Vec<Utf8PathBuf> {
    if list.is_empty() {
        vec![Utf8PathBuf::from(".")]
    } else {
        let mut out: Vec<Utf8PathBuf> = list.iter().map(|s| s.path.clone()).collect();
        out.sort();
        out.dedup();
        out
    }
}

/// Everything in the repository. Compiling and testing can read any file,
/// in the scope or outside it (path dependencies, a workspace-root lockfile,
/// `.cargo/config.toml`, `include_str!`, fixtures, build scripts), so a
/// narrower set would let a cached pass survive a change that breaks the
/// build.
fn all_files() -> Inputs {
    Inputs::Repository
}

/// A check's id and summary, for the whole scope or for one `[[rust.leg]]`.
/// The leg is part of the id, so a waiver, baseline or selector that names
/// `rust.test` never covers `rust.test#NAME`.
fn named_for_leg(check: &str, summary: &str, leg: Option<&str>) -> (String, String) {
    match leg {
        None => (check.to_owned(), summary.to_owned()),
        Some(leg) => (
            format!("{check}#{leg}"),
            format!("{summary} (feature leg `{leg}`)"),
        ),
    }
}

/// `rust.clippy`, or a leg's, over `packages` with `features`: the arguments
/// that select each.
fn add_clippy(b: &mut Builder, leg: Option<&str>, packages: &[&str], features: &[&str]) {
    let (id, summary) = named_for_leg("rust.clippy", "clippy with warnings denied", leg);
    let check = [
        &["clippy"],
        packages,
        &["--all-targets", "--message-format=json"],
    ];
    let fix = [
        &["clippy", "--fix", "--allow-dirty", "--allow-staged"],
        packages,
        &["--all-targets"],
    ];
    let steps = vec![
        Step::cargo("cargo", &check.concat())
            .lits(features)
            .lits(&["--", "-D", "warnings"]),
    ];
    let def = b.add(&id, &summary, steps, all_files());
    def.output = OutputFormat::CargoJson;
    def.fix = vec![Step::cargo("cargo", &fix.concat()).lits(features)];
    def.exclusive = Some("cargo".to_owned());
}

/// A leg's `rust.bench-build`, over `packages` with `features`. It links, which
/// `rust.clippy`'s `--all-targets` does not, and runs nothing. Cargo leaves out
/// a bench whose `required-features` are off, as it does for tests.
fn add_bench_build(b: &mut Builder, leg: &str, packages: &[&str], features: &[&str]) {
    let summary = "benches build and link, without running";
    let (id, summary) = named_for_leg("rust.bench-build", summary, Some(leg));
    let build = [&["bench", "--no-run"], packages, &["--message-format=json"]];
    let steps = vec![Step::cargo("cargo", &build.concat()).lits(features)];
    let def = b.add(&id, &summary, steps, all_files());
    def.output = OutputFormat::CargoJson;
    def.exclusive = Some("cargo".to_owned());
}

/// `rust.test`, or `leg`'s, with `runner` over `packages` with `features`.
fn add_tests(
    b: &mut Builder,
    runner: RustTest,
    leg: Option<&RustLeg>,
    packages: &[&str],
    features: &[&str],
) {
    let cargo_test =
        |rest: &[&str]| Step::cargo("cargo", &[&["test"], packages, rest].concat()).lits(features);
    let (summary, steps) = match runner {
        RustTest::Nextest => {
            let mut doctests = cargo_test(&["--doc"]);
            doctests.doctests_of = Some(match leg {
                None => Packages::Workspace,
                Some(leg) => Packages::Named(leg.packages.clone()),
            });
            let run = [&["nextest", "run"], packages, &["--no-tests=pass"]];
            (
                "tests with cargo-nextest, then doctests",
                vec![
                    Step::cargo("cargo-nextest", &run.concat()).lits(features),
                    doctests,
                ],
            )
        }
        RustTest::Cargo => ("tests with cargo test", vec![cargo_test(&[])]),
        RustTest::None => return,
    };
    let (id, summary) = named_for_leg("rust.test", summary, leg.map(|l| l.name.as_str()));
    let def = b.add(&id, &summary, steps, all_files());
    def.output = OutputFormat::RustTests;
    def.exclusive = Some("cargo".to_owned());
}

/// `rust.msrv-test`, and one check for each toolchain newer than the
/// `rust-version` that features need.
///
/// They run cargo's own test runner whatever `rust.test` names: cargo-nextest
/// takes its cargo from the environment, where cargo-hack leaves the one it was
/// started with, so only rustc would be the old one. cargo-hack selects
/// packages one at a time, which is also what makes cargo apply `--features`
/// to a member other than the root package under feature resolver 1.
fn add_msrv_tests(b: &mut Builder, test: &MsrvTest, features: Features) {
    let mut add = |id: &str, summary: &str, args: &[&str], select: MemberFeatures| {
        let steps = vec![Step::cargo("cargo-hack", args).arg(Arg::Members(select))];
        let def = b.add(id, summary, steps, all_files());
        def.output = OutputFormat::RustTests;
        def.exclusive = Some("cargo".to_owned());
    };
    add(
        "rust.msrv-test",
        "tests at the declared rust-version",
        &["hack", "test", "--rust-version"],
        MemberFeatures {
            on: test.features.clone().or(match features {
                Features::All => None,
                Features::Default => Some(Vec::new()),
            }),
            off: test.assigned(),
            declaring: false,
        },
    );
    for toolchain in &test.toolchain {
        let version = &toolchain.version;
        // The version is in the id, so a waiver or baseline for one says
        // nothing about another, and a raised one is a check that is gone.
        add(
            &format!("rust.msrv-test#{version}"),
            &format!("tests of the features that need Rust {version}"),
            &[&format!("+{version}"), "hack", "test"],
            MemberFeatures {
                on: Some(toolchain.features.clone()),
                off: test.assigned_after(toolchain),
                declaring: true,
            },
        );
    }
}

/// `rust.mutants`: cargo-mutants over the Rust lines changed since the merge
/// base.
///
/// - cargo-mutants reads the workspace with plain `cargo metadata`, which
///   rewrites a stale `Cargo.lock`, so `cargo fetch --locked` runs first.
/// - Replacing a function's body leaves its arguments unused. Where warnings
///   are denied, that mutant does not compile, and cargo-mutants counts it as
///   neither missed nor caught: the check would pass without testing it. So
///   `rust.rustflags` is not applied, and `--cap-lints` covers the caller's
///   `RUSTFLAGS` and a `deny` in the source.
/// - It mutates copies of the tree, each with a `target` of its own, so it
///   does not hold up the checks that share the scope's: for its whole run,
///   often hours, they would wait. A `CARGO_TARGET_DIR` the caller sets would
///   undo that, and waiting for another build there could pass for a test that
///   hangs, so the step sets its own, which cargo reads relative to the copy.
///   The engine refuses a mise `[env]` that would replace it.
/// - `.cargo/mutants.toml` chooses the test runner. cargo-nextest is there for
///   it to name where `rust.test` uses it.
/// - The logs and the diff of each mutant stay in `target/mutants.out`.
fn add_mutants(b: &mut Builder, test: RustTest, features: &[&str]) {
    let mut mutate = Step::new(
        MUTANTS_TOOL,
        "cargo",
        &["mutants", "--workspace", "--in-diff"],
    )
    .arg(Arg::Diff)
    .lits(&["--cap-lints=true", "--annotations=none", "--no-times"])
    .lits(&["--output", "target"])
    .lits(features)
    .env(CARGO_TARGET_DIR, "target");
    if test == RustTest::Nextest {
        mutate = mutate.with("cargo-nextest");
    }
    let def = b.add(
        "rust.mutants",
        "a test fails for each mutation of the changed lines",
        vec![Step::cargo("cargo", &["fetch"]), mutate],
        all_files(),
    );
    def.output = OutputFormat::CargoMutants;
    def.needs_base = true;
    def.time_limit = Some(MUTANTS_TIME_LIMIT);
    def.private_temp = true;
}

/// `rust.targets#TRIPLE`: `cargo check` of each member's library and binaries
/// for one other target.
///
/// In the release profile, unlike every other build here: what is built for
/// another target is a release, and code behind `not(debug_assertions)` is
/// compiled by no other check. Tests, benches and examples are left out, as
/// no user of that target builds them.
fn add_target(b: &mut Builder, target: &RustTarget, features: &[&str]) {
    let triple = target.triple.as_str();
    let check = ["check", "--workspace", "--release", "--target", triple];
    let json = "--message-format=json";
    let (summary, steps) = match target.tool {
        TargetTool::Cargo => (
            format!("the library and binaries compile for {triple}"),
            vec![Step::cargo("cargo", &[&check[..], &[json]].concat()).lits(features)],
        ),
        // cross runs `cargo metadata` itself first, without `--locked`, which
        // rewrites a stale `Cargo.lock` that its own `--locked` build then
        // accepts. `cargo fetch --locked` fails on one before that.
        //
        // Its target directory is the triple's alone. Cargo keeps build
        // scripts outside the triple's part of a target directory, and one
        // linked against the libc of this machine, or of another triple's
        // image, need not run in this one's.
        TargetTool::Cross => (
            format!("the library and binaries compile for {triple}, in cross's container"),
            vec![
                Step::cargo("cargo", &["fetch"]),
                Step::new(CROSS_TOOL, "cross", &check)
                    .lits(&["--target-dir", &format!("target/cross/{triple}")])
                    .lits(&[json, "--locked"])
                    .lits(features)
                    .with("cargo"),
            ],
        ),
    };
    let def = b.add(
        &format!("rust.targets#{triple}"),
        &summary,
        steps,
        all_files(),
    );
    def.output = OutputFormat::CargoJson;
    def.exclusive = Some("cargo".to_owned());
}

fn build_rust(config: &Config, defs: &mut Vec<CheckDef>) {
    let Some(rust) = &config.rust else { return };
    let features: &[&str] = match rust.features {
        Features::All => &["--all-features"],
        Features::Default => &[],
    };
    for scope in scopes(&rust.scope) {
        let mut b = Builder {
            ecosystem: Ecosystem::Rust,
            scope,
            defs: Vec::new(),
        };
        if rust.fmt.enabled() {
            // `cargo-nightly` is rustup's nightly, which the runner installs
            // once before checks start; `+nightly` overrides the scope's
            // toolchain file for this one command. The step's tool and
            // arguments are part of the definition, so the choice is part of
            // the cache key, and the nightly rustfmt's version is too.
            let (tool, cargo): (&str, &[&str]) = match rust.fmt {
                RustFmt::Nightly => ("cargo-nightly", &["+nightly", "fmt", "--all"]),
                RustFmt::Toolchain | RustFmt::Off => ("cargo", &["fmt", "--all"]),
            };
            let def = b.add(
                "rust.fmt",
                "rustfmt formatting",
                vec![Step::new(tool, "cargo", cargo).lits(&["--check", "--", "--files-with-diff"])],
                // `--all` also formats the local path dependencies, wherever
                // they sit, and rustfmt reads each package's edition from its
                // `Cargo.toml` and a `rustfmt.toml` above any of them.
                all_files(),
            );
            def.output = OutputFormat::Rustfmt;
            def.fix = vec![Step::new(tool, "cargo", cargo)];
        }
        if rust.clippy {
            add_clippy(&mut b, None, &["--workspace"], features);
        }
        add_tests(&mut b, rust.test, None, &["--workspace"], features);
        let scope = b.scope.clone();
        for leg in rust.legs_in(&scope) {
            let packages: Vec<&str> = leg
                .packages
                .iter()
                .flat_map(|p| ["-p", p.as_str()])
                .collect();
            let enabled = leg.features.join(",");
            let mut features = Vec::new();
            if !leg.default_features {
                features.push("--no-default-features");
            }
            if !leg.features.is_empty() {
                features.extend(["--features", enabled.as_str()]);
            }
            for check in &leg.checks {
                let name = Some(leg.name.as_str());
                match check {
                    LegCheck::Test => add_tests(&mut b, rust.test, Some(leg), &packages, &features),
                    LegCheck::Clippy => add_clippy(&mut b, name, &packages, &features),
                    LegCheck::BenchBuild => {
                        add_bench_build(&mut b, &leg.name, &packages, &features);
                    }
                }
            }
        }
        if rust.docs {
            let def = b.add(
                "rust.docs",
                "rustdoc with warnings denied",
                vec![
                    Step::cargo(
                        "cargo",
                        &["doc", "--workspace", "--no-deps", "--message-format=json"],
                    )
                    .lits(features)
                    .env("RUSTDOCFLAGS", "-D warnings"),
                ],
                all_files(),
            );
            def.output = OutputFormat::CargoJson;
            def.exclusive = Some("cargo".to_owned());
        }
        if rust.deny {
            let def = b.add(
                "rust.deny",
                "cargo-deny bans, licenses and sources",
                // `--locked` is a cargo-deny option, not one of `check`'s,
                // so it goes before the subcommand.
                vec![
                    Step::cargo("cargo-deny", &["deny", "--workspace", "--format", "json"])
                        .lits(&["check", "bans", "licenses", "sources"]),
                ],
                // Path dependencies outside the scope carry licenses, sources
                // and bans of their own.
                all_files(),
            );
            def.output = OutputFormat::CargoDeny;
        }
        if rust.advisories {
            let def = b.add(
                "rust.advisories",
                "cargo-deny security advisories",
                vec![
                    Step::cargo("cargo-deny", &["deny", "--workspace", "--format", "json"])
                        .lits(&["check", "advisories"]),
                ],
                Inputs::Uncacheable,
            );
            def.output = OutputFormat::CargoDeny;
            def.baseline_default = true;
        }
        // A feature `rust.msrv-test` gives a newer toolchain does not build at
        // the rust-version, so these builds leave it out too.
        let newer = rust.msrv_test.as_ref().map(MsrvTest::assigned);
        let newer = newer.unwrap_or_default();
        let msrv_build = || {
            if !newer.is_empty() {
                return Step::cargo("cargo-hack", &["hack", "check", "--rust-version"])
                    .arg(Arg::Members(MemberFeatures {
                        on: match rust.features {
                            Features::All => None,
                            Features::Default => Some(Vec::new()),
                        },
                        off: newer.clone(),
                        declaring: false,
                    }))
                    .lits(&["--message-format=json"]);
            }
            Step::cargo(
                "cargo-hack",
                &["hack", "check", "--rust-version", "--workspace"],
            )
            .arg(Arg::ExcludeWithoutRustVersion)
            .lits(&["--message-format=json"])
            .lits(features)
        };
        if rust.msrv.locked() {
            // The rust-version is a promise to the crate's users, who build
            // its library and binaries and never its tests, benches or
            // examples: those may use a newer toolchain, as their dev-only
            // dependencies may. So no target flag, which checks exactly the
            // library and binaries, and does not fail a binary-only package
            // the way `--lib` would. `--no-dev-deps` would also keep the
            // dev-dependencies out of resolution, but cargo-hack does it by
            // rewriting `Cargo.toml` for the length of the run, while
            // checks outside the cargo lock read that file. `features`
            // applies, so feature-gated code is built at the floor too.
            //
            // A member that declares no rust-version promises no floor, and
            // cargo-hack refuses `--rust-version` on one, so the runner
            // excludes those by name. Excluding rather than naming the
            // members to build leaves membership to cargo: a member the
            // runner's manifest reading missed is still checked, and fails
            // loudly if it has no rust-version, instead of going unchecked.
            let def = b.add(
                "rust.msrv",
                "build the library and binaries at the declared rust-version",
                vec![msrv_build()],
                all_files(),
            );
            def.output = OutputFormat::CargoJson;
            def.exclusive = Some("cargo".to_owned());
        }
        if rust.msrv.fresh() {
            // What a downstream user of a published library builds is not the
            // committed lockfile but a fresh resolution, and one building
            // says nothing about the other. `generate-lockfile` resolves
            // afresh, preferring the versions whose own rust-version the
            // workspace's meets (`fallback`, resolver 3's default, set here
            // so an older resolver setting resolves the same way; a cargo
            // older than 1.84 ignores it and resolves as it always did). It
            // writes `Cargo.lock`, so the steps run in a throwaway copy of
            // the tree (`isolated`) and the committed one is never touched;
            // the build after it is `--locked` to the lockfile just made.
            // The registry moves under an unchanged tree, so a pass is never
            // cached.
            let def = b.add(
                "rust.msrv-fresh",
                "build the library and binaries at the declared rust-version against a \
                 fresh MSRV-aware resolution",
                vec![
                    Step::new("cargo", "cargo", &["generate-lockfile"])
                        .env("CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS", "fallback"),
                    msrv_build(),
                ],
                Inputs::Uncacheable,
            );
            def.output = OutputFormat::CargoJson;
            // Not for `target/`, which the copy has its own of, but for the
            // MSRV toolchain `rust.msrv` would otherwise install alongside.
            def.exclusive = Some("cargo".to_owned());
            def.isolated = true;
        }
        if let Some(test) = &rust.msrv_test {
            add_msrv_tests(&mut b, test, rust.features);
        }
        for target in rust.targets.iter().flatten() {
            add_target(&mut b, target, features);
        }
        if rust.semver {
            // cargo-semver-checks has no `--locked`, and resolves the
            // workspace with plain `cargo metadata`, which rewrites a stale
            // `Cargo.lock`. `cargo fetch --locked` first fails on one
            // instead, and against a lockfile that matches, the resolution
            // after it leaves the file as it is. The baseline it builds from
            // the merge base is its own checkout, not this tree.
            let def = b.add(
                "rust.semver",
                "cargo-semver-checks against the merge base",
                vec![
                    Step::cargo("cargo", &["fetch"]),
                    Step::new(
                        "cargo-semver-checks",
                        "cargo",
                        &["semver-checks", "--workspace", "--baseline-rev"],
                    )
                    .arg(Arg::Base),
                ],
                all_files(),
            );
            def.needs_base = true;
            def.exclusive = Some("cargo".to_owned());
        }
        let combinations = match rust.powerset {
            Powerset::Off => None,
            Powerset::Full => Some(("--feature-powerset", "every feature combination builds")),
            Powerset::EachFeature => Some((
                "--each-feature",
                "no features, each feature alone, and all of them build",
            )),
        };
        if let Some((select, summary)) = combinations {
            // No `--no-dev-deps`, for the reason `rust.msrv` has none:
            // cargo-hack implements it by rewriting `Cargo.toml` for the
            // length of the run, while checks outside the cargo lock read
            // that file. It buys little here: with no target flag only
            // libraries and binaries are built, and under feature resolver 2 (the
            // default from edition 2021) a dev-dependency activates no
            // feature in a build that does not need it, so a feature a
            // combination forgot to enable is not supplied by one.
            let def = b.add(
                "rust.powerset",
                summary,
                vec![Step::cargo(
                    "cargo-hack",
                    &[
                        "hack",
                        "check",
                        select,
                        "--workspace",
                        "--message-format=json",
                    ],
                )],
                all_files(),
            );
            def.output = OutputFormat::CargoJson;
            def.exclusive = Some("cargo".to_owned());
        }
        if let Some(coverage) = &rust.coverage {
            // `-p` on the tests runs those members' alone, and on a report it
            // leaves out the files of every other member, wherever in the
            // tree they are.
            let packages: Vec<&str> = match &coverage.packages {
                None => vec!["--workspace"],
                Some(names) => names.iter().flat_map(|p| ["-p", p.as_str()]).collect(),
            };
            let ignored: Vec<&str> = match &coverage.ignore_filename_regex {
                None => Vec::new(),
                Some(pattern) => vec!["--ignore-filename-regex", pattern],
            };
            // Coverage runs the tests the way `rust.test` does: a suite that
            // relies on nextest's process per test or its setup scripts
            // fails under libtest's single process, so measuring it with
            // `cargo test` reports failures `rust.test` never sees.
            // `--no-tests=pass` matches `rust.test` too. Doctests are not
            // measured under either runner, as `cargo llvm-cov` leaves them
            // out unless asked.
            let test = match rust.test {
                RustTest::Nextest => Step::cargo(
                    "cargo-llvm-cov",
                    &[
                        &["llvm-cov", "nextest", "--no-report"],
                        packages.as_slice(),
                        &["--no-tests=pass"],
                    ]
                    .concat(),
                )
                .with("cargo-nextest"),
                RustTest::Cargo | RustTest::None => Step::cargo(
                    "cargo-llvm-cov",
                    &[&["llvm-cov", "--no-report"], packages.as_slice()].concat(),
                ),
            };
            // The reports merge every profile in `target/llvm-cov-target`,
            // and with `--no-report` the tests do not remove those an
            // earlier run left, whose lines would still count as covered.
            // `clean --workspace` removes them and what was built of the
            // members, and keeps the dependencies' builds. That is what
            // cargo-llvm-cov does itself without `--no-report`.
            // `--profraw-only` would keep the members' builds too, but a
            // procedural macro is covered while the compiler runs it: with
            // nothing to compile, a second run would count it as uncovered.
            let clean = Step::cargo("cargo-llvm-cov", &["llvm-cov", "clean", "--workspace"]);
            // The tests run with `--no-report`, and two `report` steps
            // read the profiles they left. A failing test fails its step,
            // so neither report runs.
            //
            // The first report is the lcov file, kept for CI to upload at a
            // path relative to the scope: `target/` exists once
            // cargo-llvm-cov has built into `target/llvm-cov-target`, and
            // cargo-llvm-cov does not create the report's parent directory
            // itself. The action publishes it as its `coverage-lcov` output
            // (dist/run.sh). It comes first so a threshold failure keeps it.
            //
            // The second prints the summary table and applies the
            // threshold. Asked of the lcov step, `--fail-under-lines` would
            // exit 1 with nothing in the log but "report saved to", so a
            // failure would show neither the measured percentage nor the
            // threshold; here the table's TOTAL row is the log's last line
            // and the step's command line names the threshold.
            //
            // `--failure-mode all` goes on both, since each merges the
            // profiles: a test that kills a child process while it writes
            // its profile leaves a `.profraw` that cannot be merged, and by
            // default that one profile fails the check after every test
            // passed. It still fails when no profile merges.
            let report = |args: &[&str]| {
                let report = [&["llvm-cov", "report"], packages.as_slice()].concat();
                Step::cargo("cargo-llvm-cov", &report)
                    .lits(&["--failure-mode", "all"])
                    .lits(&ignored)
                    .lits(args)
            };
            let def = b.add(
                "rust.coverage",
                "line coverage threshold",
                vec![
                    clean,
                    test.lits(features),
                    report(&["--lcov", "--output-path", COVERAGE_LCOV]),
                    report(&["--fail-under-lines", &coverage.lines.to_string()]),
                ],
                all_files(),
            );
            def.exclusive = Some("cargo".to_owned());
        }
        if rust.mutants {
            add_mutants(&mut b, rust.test, features);
        }
        if rust.unused_deps {
            b.add(
                "rust.unused-deps",
                "unused dependencies",
                vec![Step::cargo("cargo-shear", &["shear"])],
                all_files(),
            );
        }
        for def in &mut b.defs {
            if def.check != "rust.mutants" {
                set_rustflags(config, def);
            }
            if def.output == OutputFormat::RustTests || def.check == "rust.coverage" {
                def.private_temp = true;
                def.test_leaks.clone_from(&rust.test_leaks);
            }
        }
        defs.append(&mut b.defs);
    }
}

fn build_js(config: &Config, defs: &mut Vec<CheckDef>) {
    let Some(js) = &config.js else { return };
    // Each unit runs under the choices in effect for it, a `[[js.scope]]`'s
    // overrides over `[js]`. They shape the steps, and so the definition the
    // result cache key hashes: a scope switched to another package manager
    // never reuses a result cached under the old one.
    for (scope, settings) in js.units() {
        // A project's own tool runs its installed `node_modules/.bin` entry
        // under `runtime` ([`ProjectTool::runtime`]).
        let (pm, install, runtime): (&str, &[&str], &[&str]) = match settings.package_manager {
            PackageManager::Bun => (
                "bun",
                &["install", "--frozen-lockfile"],
                &["bun", "--no-install"],
            ),
            PackageManager::Pnpm => ("pnpm", &["install", "--frozen-lockfile"], &[]),
            PackageManager::Npm => ("npm", &["ci"], &[]),
        };
        let owned = |args: &[&str]| args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
        let install_id = instance_id("js.install", &scope);
        let mut b = Builder {
            ecosystem: Ecosystem::Js,
            scope,
            defs: Vec::new(),
        };
        let def = b.add(
            "js.install",
            "frozen-lockfile install",
            vec![Step::new(pm, pm, install)],
            // `file:` and workspace dependencies, and the lifecycle scripts
            // an install runs, reach outside the scope.
            all_files(),
        );
        def.exclusive = Some(JS_INSTALL.to_owned());
        if settings.check == JsCheck::Biome {
            const CI: &[&str] = &["ci", "--reporter=github", "--colors=off", "."];
            const FIX: &[&str] = &["check", "--write", "."];
            let def = b.add(
                "js.biome",
                "biome format and lint",
                vec![Step::new("biome", "biome", CI)],
                // Biome checks whatever its `files.includes` reaches (JSON,
                // YAML, CSS, GraphQL, Markdown as well as JS and TS), so no
                // extension list covers it, and in a scope it still reads
                // outside it: the configuration and ignore files above, an
                // `extends` naming any path or a workspace package, and the
                // sibling packages' modules its project rules resolve. It is
                // still run in, and given, the scope alone.
                all_files(),
            );
            def.output = OutputFormat::Biome;
            def.fix = vec![Step::new("biome", "biome", FIX)];
            // A project that declares biome runs the version its lockfile
            // pins, from its own install, so the install comes first. It is
            // required either way: whether the package is declared is read
            // at run time, after the plan is made.
            def.project_tool = Some(ProjectTool {
                tool: "biome".to_owned(),
                package: "@biomejs/biome".to_owned(),
                bin: "biome".to_owned(),
                manager: pm.to_owned(),
                runtime: owned(runtime),
                version: owned(&["--version"]),
                args: owned(CI),
                fix: owned(FIX),
                solution: Vec::new(),
                required: false,
            });
            def.requires = vec![install_id.clone()];
        }
        if settings.typecheck == JsTypecheck::Tsc {
            const ARGS: &[&str] = &["--noEmit", "--pretty", "false"];
            // tsc has no tool-map entry: it is always the scope's installed
            // `node_modules/.bin/tsc`, from the `typescript` its lockfile
            // pins, so the install comes first and one that did not provide
            // it is an error naming the install. Never the package manager's
            // exec, which can run a `tsc` from `PATH` or install first.
            let project = ProjectTool {
                tool: "tsc".to_owned(),
                package: "typescript".to_owned(),
                bin: "tsc".to_owned(),
                manager: pm.to_owned(),
                runtime: owned(runtime),
                version: owned(&["--version"]),
                args: owned(ARGS),
                fix: Vec::new(),
                // A solution-style tsconfig.json checks nothing itself, so
                // `tsc --noEmit` passes over it having checked no file;
                // build mode checks the projects it references. `-b` reads
                // only the file it is given (no walking up), hence the
                // explicit path; `--noEmit` with `-b` needs TypeScript 5.6,
                // and an older one fails with TS5094 rather than passing.
                solution: [Arg::Lit("-b".to_owned()), Arg::ProjectFile]
                    .into_iter()
                    .chain(owned(ARGS).into_iter().map(Arg::Lit))
                    .collect(),
                required: true,
            };
            let shown = project.shown_bin();
            let def = b.add(
                "js.typecheck",
                "tsc --noEmit",
                project.steps(&shown),
                all_files(),
            );
            def.output = OutputFormat::Tsc;
            def.requires = vec![install_id.clone()];
            // `tsc --noEmit` with no tsconfig.json in reach prints its help
            // and exits 1: no project was checked, so that is no failure.
            def.project_files = vec!["tsconfig.json".to_owned()];
            def.solution_steps = project.solution_steps(&shown);
            def.project_tool = Some(project);
        }
        if settings.test == JsTest::Script {
            let def = b.add(
                "js.test",
                "the package's test script",
                vec![Step::new(pm, pm, &["run", "test"])],
                all_files(),
            );
            def.requires = vec![install_id.clone()];
        }
        defs.append(&mut b.defs);
    }
}

fn build_python(config: &Config, defs: &mut Vec<CheckDef>) {
    let Some(py) = &config.python else { return };
    // ruff checks what its `include` and `extend-include` reach (notebooks
    // and `pyproject.toml` by default, anything a project adds), and in a
    // scope it still reads outside it: the configuration above, the ignore
    // files it honours, and an `extend` naming any path. So it keys on the
    // repository, while it runs in the scope alone.
    let inputs = all_files;
    for scope in scopes(&py.scope) {
        let sync_id = instance_id("python.sync", &scope);
        let mut b = Builder {
            ecosystem: Ecosystem::Python,
            scope,
            defs: Vec::new(),
        };
        b.add(
            "python.sync",
            "uv sync --locked",
            vec![Step::new("uv", "uv", &["sync", "--locked"])],
            // Path dependencies and the project's own build backend reach
            // outside the scope.
            all_files(),
        );
        if py.check == PythonCheck::Ruff {
            let def = b.add(
                "python.format",
                "ruff format",
                vec![Step::new(
                    "ruff",
                    "ruff",
                    &["format", "--check", "--output-format", "json"],
                )],
                inputs(),
            );
            def.output = OutputFormat::Ruff;
            def.fix = vec![Step::new("ruff", "ruff", &["format"])];
            let def = b.add(
                "python.lint",
                "ruff check",
                vec![Step::new(
                    "ruff",
                    "ruff",
                    &["check", "--output-format", "json"],
                )],
                inputs(),
            );
            def.output = OutputFormat::Ruff;
            def.fix = vec![Step::new("ruff", "ruff", &["check", "--fix"])];
        }
        // mypy's `path:line: error: message  [code]` and ty's concise
        // `path:line:col: error[rule] message` are both located lines, read
        // for their errors only: the `warning` and `note` lines printed in
        // the same shape do not fail the run, and a new one must not block
        // a run whose every error is pre-existing. pyright has no line
        // format, only its JSON document.
        //
        // ty's `terminal.error-on-warning` makes a warning fail the run, and
        // a warning is not a finding here: a new one beside pre-existing
        // errors would fail the run while the baseline saw nothing new and
        // reported it PreExisting. `--config` outranks every configuration
        // file, so the exit code means "an error" whatever the repo sets.
        // mypy has no counterpart: its warnings are printed as errors.
        let typecheck: Option<(&[&str], OutputFormat)> = match py.typecheck {
            PythonTypecheck::None => None,
            PythonTypecheck::Mypy => Some((
                &["run", "mypy", "--no-color-output", "."],
                OutputFormat::LocatedErrors,
            )),
            PythonTypecheck::Pyright => {
                Some((&["run", "pyright", "--outputjson"], OutputFormat::Pyright))
            }
            PythonTypecheck::Ty => Some((
                &[
                    "run",
                    "ty",
                    "check",
                    "--output-format",
                    "concise",
                    "--config",
                    "terminal.error-on-warning=false",
                ],
                OutputFormat::LocatedErrors,
            )),
        };
        if let Some((args, output)) = typecheck {
            let def = b.add(
                "python.typecheck",
                "type check",
                vec![Step::new("uv", "uv", args)],
                all_files(),
            );
            def.output = output;
            def.requires = vec![sync_id.clone()];
        }
        if py.test == PythonTest::Pytest {
            let def = b.add(
                "python.test",
                "pytest",
                // `-rfE` keeps the short summary's FAILED and ERROR lines,
                // which the parser reads, whatever `addopts` says.
                vec![Step::new("uv", "uv", &["run", "pytest", "-rfE"])],
                all_files(),
            );
            def.output = OutputFormat::Pytest;
            def.requires = vec![sync_id.clone()];
        }
        defs.append(&mut b.defs);
    }
}

fn build_go(config: &Config, defs: &mut Vec<CheckDef>) {
    let Some(go) = &config.go else { return };
    // gofmt has no configuration and reads `.go` files alone, so its
    // extension list is complete; given `.`, it walks into submodules.
    // golangci-lint compiles, so it reads the repository.
    let inputs = || {
        Inputs::found_files(
            &["go"],
            &["go.mod", "go.sum", ".golangci.yml", ".golangci.yaml"],
        )
    };
    for scope in scopes(&go.scope) {
        let mut b = Builder {
            ecosystem: Ecosystem::Go,
            scope,
            defs: Vec::new(),
        };
        if go.fmt {
            let def = b.add(
                "go.fmt",
                "gofmt",
                vec![Step::new("go", "gofmt", &["-l", "."])],
                inputs(),
            );
            def.output = OutputFormat::PathList;
            def.pass_when = PassWhen::ExitZeroAndNoFindings;
            def.fix = vec![Step::new("go", "gofmt", &["-w", "."])];
        }
        if go.lint == GoLint::GolangciLint {
            let def = b.add(
                "go.lint",
                "golangci-lint",
                vec![Step::new(
                    "golangci-lint",
                    "golangci-lint",
                    // JSON on stdout for the parser, the text report on
                    // stderr for the log; absolute paths, because by default
                    // they are relative to the config file, which may sit
                    // above the scope. No per-linter or per-text issue caps:
                    // an issue the tool does not print cannot be told apart
                    // from one on the merge base, so a baseline would pass
                    // a run whose new issue was the one cut.
                    &[
                        "run",
                        "--output.json.path=stdout",
                        "--output.text.path=stderr",
                        "--path-mode=abs",
                        "--show-stats=false",
                        "--max-issues-per-linter=0",
                        "--max-same-issues=0",
                    ],
                )],
                all_files(),
            );
            def.output = OutputFormat::GolangciLint;
            def.fix = vec![Step::new(
                "golangci-lint",
                "golangci-lint",
                &["run", "--fix"],
            )];
        }
        if go.test {
            let def = b.add(
                "go.test",
                "go test",
                vec![Step::new("go", "go", &["test", "./..."])],
                all_files(),
            );
            def.output = OutputFormat::GoTest;
        }
        if go.vuln {
            let def = b.add(
                "go.vuln",
                "govulncheck, called vulnerabilities only",
                vec![Step::new(
                    "govulncheck",
                    "govulncheck",
                    &["-format", "json", "./..."],
                )],
                Inputs::Uncacheable,
            );
            def.output = OutputFormat::Govulncheck;
            // govulncheck exits 0 under `-format json` whatever it found:
            // the findings decide.
            def.pass_when = PassWhen::ExitZeroAndNoFindings;
            def.baseline_default = true;
        }
        defs.append(&mut b.defs);
    }
}

/// The commit message `repo.commits` exempts, as the regex convco's
/// `--ignore-message-pattern` matches against the whole raw message: git's
/// own revert template, `Revert "<subject>"`, a blank line, and
/// `This reverts commit <full hash>.`, with nothing else.
///
/// `git revert` writes a subject no repository can make conventional, so it
/// is exempt. convco's `--ignore-reverts` is not used: it skips any message
/// that merely starts with `Revert "`, whatever else it says. A revert whose
/// message was edited, signed off, or reverts a merge does not match and is
/// checked. A hand-written message can still copy the template, so the run
/// lists every commit it exempts (see [`is_git_revert`]).
pub const GIT_REVERT_PATTERN: &str =
    r#"\A(?:Revert "[^\n]+"\n\nThis reverts commit (?:[0-9a-f]{40}|[0-9a-f]{64})\.\n?)\z"#;

/// Whether convco may exempt `message` under [`GIT_REVERT_PATTERN`], for
/// listing the exempted commits. It accepts any number of trailing newlines,
/// so it lists a superset of what convco skips, never less.
#[must_use]
pub fn is_git_revert(message: &str) -> bool {
    let Some((subject, body)) = message.trim_end_matches('\n').split_once("\n\n") else {
        return false;
    };
    let quoted = subject
        .strip_prefix("Revert \"")
        .and_then(|s| s.strip_suffix('"'));
    let hash = body
        .strip_prefix("This reverts commit ")
        .and_then(|s| s.strip_suffix('.'));
    quoted.is_some_and(|q| !q.is_empty() && !q.contains('\n'))
        && hash.is_some_and(|h| {
            matches!(h.len(), 40 | 64) && h.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        })
}

/// The argument of a `[[repo.command]]` that stands for the merge base.
///
/// Only as a whole argument: inside a longer one it could be the script's own
/// text, as in `sh -c 'git diff "${base}"'`.
const BASE_PLACEHOLDER: &str = "{base}";

fn build_repo(config: &Config, defs: &mut Vec<CheckDef>) {
    let default = RepoConfig::default();
    let repo = config.repo.as_ref().unwrap_or(&default);
    let mut b = Builder {
        ecosystem: Ecosystem::Repo,
        scope: Utf8PathBuf::from("."),
        defs: Vec::new(),
    };
    if repo.commits == Commits::Conventional {
        let def = b.add(
            "repo.commits",
            "conventional commits on the pull request",
            vec![
                Step::new(
                    "convco",
                    "convco",
                    &["check", "--ignore-message-pattern", GIT_REVERT_PATTERN],
                )
                .arg(Arg::Range),
            ],
            Inputs::CommitRange,
        );
        def.output = OutputFormat::Convco;
        def.needs_base = true;
    }
    let mut actions = repo.actions.clone();
    actions.sort();
    actions.dedup();
    for tool in actions {
        match tool {
            ActionsTool::Actionlint => {
                // actionlint looks both linters it runs on `run:` scripts up
                // on `PATH`, and skips the rules of one it does not find. So
                // the pinned shellcheck is provided beside it, and pyflakes,
                // which the tool map does not have, is off.
                let def = b.add(
                    "repo.actionlint",
                    "actionlint on workflows",
                    vec![
                        Step::new(
                            "actionlint",
                            "actionlint",
                            &[
                                "-oneline",
                                "-no-color",
                                "-shellcheck=shellcheck",
                                "-pyflakes=",
                            ],
                        )
                        .with("shellcheck"),
                    ],
                    // Besides the workflows: its `.github/actionlint.yaml`,
                    // the `action.yml` of each local action a workflow uses
                    // (anywhere in the repository, a submodule or a linked
                    // directory included), and the `.shellcheckrc` the
                    // shellcheck it runs on `run:` scripts reads.
                    Inputs::found_files(&["yml", "yaml"], &[".shellcheckrc"]),
                );
                def.output = OutputFormat::Located;
            }
            ActionsTool::Zizmor => {
                let def = b.add(
                    "repo.zizmor",
                    "zizmor workflow security audit",
                    vec![Step::new(
                        "zizmor",
                        "zizmor",
                        &["--format", "sarif", "--offline", "."],
                    )],
                    // Workflows, `dependabot.yml`, its `zizmor.yml`, and every
                    // composite action's `action.yml`, wherever it sits, in
                    // a submodule too; it skips what `.gitignore` lists.
                    Inputs::found_files(&["yml", "yaml"], &[".gitignore"]),
                );
                def.output = OutputFormat::Sarif;
                // zizmor exits 0 under `--format sarif` whatever it found, so
                // that a SARIF upload step still runs: the findings decide.
                def.pass_when = PassWhen::ExitZeroAndNoFindings;
            }
        }
    }
    let mut shell = repo.shell.clone();
    shell.sort();
    shell.dedup();
    for tool in shell {
        match tool {
            ShellTool::Shellcheck => {
                let def = b.add(
                    "repo.shellcheck",
                    "shellcheck on shell scripts",
                    vec![Step::new("shellcheck", "shellcheck", &["--format=gcc"]).arg(Arg::Files)],
                    // It is given the scripts, and finds `.shellcheckrc`
                    // by walking up from each one.
                    Inputs::files(&["sh", "bash"], &[".shellcheckrc"]),
                );
                def.output = OutputFormat::Located;
            }
            ShellTool::Shfmt => {
                let def = b.add(
                    "repo.shfmt",
                    "shfmt formatting",
                    vec![Step::new("shfmt", "shfmt", &["-l"]).arg(Arg::Files)],
                    // It is given the scripts, and takes its indentation and
                    // dialect from `.editorconfig`.
                    Inputs::files(&["sh", "bash"], &[".editorconfig"]),
                );
                def.output = OutputFormat::PathList;
                def.pass_when = PassWhen::ExitZeroAndNoFindings;
                def.fix = vec![Step::new("shfmt", "shfmt", &["-w"]).arg(Arg::Files)];
            }
        }
    }
    if repo.toml == TomlTool::Taplo {
        let def = b.add(
            "repo.taplo",
            "taplo TOML formatting",
            vec![Step::new("taplo", "taplo", &["fmt", "--check"]).arg(Arg::Files)],
            // It is given the TOML files, and its own configuration
            // (`taplo.toml`, `.taplo.toml`) is TOML too.
            Inputs::files(&["toml"], &[]),
        );
        def.output = OutputFormat::Taplo;
        def.fix = vec![Step::new("taplo", "taplo", &["fmt"]).arg(Arg::Files)];
    }
    if repo.typos {
        let def = b.add(
            "repo.typos",
            "typos spell check",
            vec![Step::new("typos", "typos", &["--format", "brief"])],
            all_files(),
        );
        def.output = OutputFormat::Located;
        def.fix = vec![Step::new("typos", "typos", &["--write-changes"])];
    }
    if repo.deps == DepsTool::Dependable {
        let def = b.add(
            "repo.dependable",
            "dependable vulnerability scan",
            vec![Step::new(
                "dependable",
                "dependable",
                // dependable's own default is `--fail-on none`: without the
                // flag it exits 0 over a vulnerable lockfile.
                &["check", "--format", "json", "--fail-on", "vulnerable"],
            )],
            Inputs::Uncacheable,
        );
        def.output = OutputFormat::Dependable;
        def.baseline_default = true;
    }
    for fresh in &repo.freshness {
        let mut command = fresh.command.iter();
        let Some(program) = command.next() else {
            continue;
        };
        let def = b.add(
            &format!("repo.freshness.{}", fresh.name),
            "generated files are up to date and committed",
            vec![Step {
                tool: None,
                program: program.clone(),
                args: command.map(|a| Arg::Lit(a.clone())).collect(),
                env: BTreeMap::new(),
                with: Vec::new(),
                doctests_of: None,
            }],
            all_files(),
        );
        // The engine compares the tree before and after a worktree writer: a
        // `git diff` step here would also blame it for changes that were
        // there before it ran.
        def.exclusive = Some(WORKTREE_WRITER.to_owned());
    }
    // A repository's own read-only gate. Unlike a freshness command it is not
    // a worktree writer, so it runs in the ordinary waves, where the engine's
    // tree guard still errors if it rewrites a tracked file.
    for (position, cmd) in repo.command.iter().enumerate() {
        let mut command = cmd.command.iter();
        let Some(program) = command.next() else {
            continue;
        };
        let def = b.add(
            &format!("repo.command.{}", cmd.name),
            &format!("repository command `{}`", cmd.name),
            vec![Step {
                tool: None,
                program: program.clone(),
                args: command
                    .map(|a| match a.as_str() {
                        BASE_PLACEHOLDER => Arg::Base,
                        _ => Arg::Lit(a.clone()),
                    })
                    .collect(),
                env: BTreeMap::new(),
                with: Vec::new(),
                doctests_of: None,
            }],
            all_files(),
        );
        def.needs_base = def.is_given_base();
        def.exclusive = match cmd.group {
            CommandGroup::None => None,
            CommandGroup::Cargo => {
                // The same flags as the Rust checks, so that cargo reuses
                // one build of the dependencies in the `target/` they share.
                set_rustflags(config, def);
                Some("cargo".to_owned())
            }
        };
        def.description.clone_from(&cmd.description);
        def.start_first = cmd.order.map(|CommandOrder::First| position);
        def.platforms = cmd.platforms.iter().flatten().copied().collect();
    }
    defs.append(&mut b.defs);
}

/// Every check the configuration enables, sorted by instance id.
#[must_use]
pub fn build(config: &Config) -> Vec<CheckDef> {
    let mut defs = Vec::new();
    build_rust(config, &mut defs);
    build_js(config, &mut defs);
    build_python(config, &mut defs);
    build_go(config, &mut defs);
    build_repo(config, &mut defs);
    defs.sort_by_key(CheckDef::instance_id);
    defs
}

/// Every variant of every check this build can run: each option of each
/// enumerated choice, at the root scope. For inventories such as
/// `vibe-check tools`.
#[must_use]
pub fn every_variant() -> Vec<CheckDef> {
    use crate::config::{
        GoConfig, JsConfig, Msrv, MsrvToolchain, PythonConfig, PythonManager, RustConfig,
    };
    // A check only a leg can run, so its id always holds a leg's name.
    let bench_build = RustLeg {
        name: "<leg>".to_owned(),
        packages: Vec::new(),
        default_features: true,
        features: Vec::new(),
        checks: vec![LegCheck::BenchBuild],
        scope: None,
    };
    let rust = |fmt, test, powerset, tool| RustConfig {
        fmt,
        clippy: true,
        test,
        features: Features::All,
        docs: true,
        deny: true,
        advisories: true,
        msrv: Msrv::Both,
        msrv_test: Some(MsrvTest {
            features: None,
            toolchain: vec![MsrvToolchain {
                version: "<version>".to_owned(),
                features: Vec::new(),
            }],
        }),
        semver: true,
        powerset,
        coverage: Some(RustCoverage {
            lines: 80,
            ..RustCoverage::default()
        }),
        targets: Some(vec![RustTarget {
            triple: "<triple>".to_owned(),
            tool,
        }]),
        mutants: true,
        unused_deps: true,
        rustflags: None,
        test_leaks: Vec::new(),
        leg: vec![bench_build.clone()],
        scope: Vec::new(),
    };
    let js = |package_manager| JsConfig {
        package_manager,
        check: JsCheck::Biome,
        typecheck: JsTypecheck::Tsc,
        test: JsTest::Script,
        scope: Vec::new(),
    };
    let python = |typecheck| PythonConfig {
        manager: PythonManager::Uv,
        check: PythonCheck::Ruff,
        typecheck,
        test: PythonTest::Pytest,
        scope: Vec::new(),
    };
    let repo = RepoConfig {
        shell: vec![ShellTool::Shellcheck, ShellTool::Shfmt],
        ..RepoConfig::default()
    };
    let mut configs = vec![Config {
        version: crate::config::VERSION,
        rust: Some(rust(
            RustFmt::Toolchain,
            RustTest::Nextest,
            Powerset::Full,
            TargetTool::Cargo,
        )),
        js: Some(js(PackageManager::Bun)),
        python: Some(python(PythonTypecheck::Mypy)),
        go: Some(GoConfig {
            fmt: true,
            lint: GoLint::GolangciLint,
            test: true,
            vuln: true,
            scope: Vec::new(),
        }),
        repo: Some(repo),
        ..Config::default()
    }];
    configs.push(Config {
        version: crate::config::VERSION,
        rust: Some(rust(
            RustFmt::Nightly,
            RustTest::Cargo,
            Powerset::EachFeature,
            TargetTool::Cross,
        )),
        js: Some(js(PackageManager::Pnpm)),
        python: Some(python(PythonTypecheck::Pyright)),
        ..Config::default()
    });
    configs.push(Config {
        version: crate::config::VERSION,
        js: Some(js(PackageManager::Npm)),
        python: Some(python(PythonTypecheck::Ty)),
        ..Config::default()
    });
    let mut out: Vec<CheckDef> = Vec::new();
    for config in &configs {
        for def in build(config) {
            if !out.contains(&def) {
                out.push(def);
            }
        }
    }
    out.sort_by(|a, b| a.check.cmp(&b.check));
    out
}

/// Every check id this build knows, whatever the configuration. Used to
/// reject a waiver, baseline override or selector that names nothing.
/// `rust.bench-build` and `rust.targets` are not among them: a check's id
/// always goes on to name the `[[rust.leg]]` or the triple, so without that
/// they name nothing.
#[must_use]
pub fn known_check_ids() -> Vec<&'static str> {
    vec![
        "go.fmt",
        "go.lint",
        "go.test",
        "go.vuln",
        "js.biome",
        "js.install",
        "js.test",
        "js.typecheck",
        "python.format",
        "python.lint",
        "python.sync",
        "python.test",
        "python.typecheck",
        "repo.actionlint",
        "repo.commits",
        "repo.dependable",
        "repo.shellcheck",
        "repo.shfmt",
        "repo.taplo",
        "repo.typos",
        "repo.zizmor",
        "rust.advisories",
        "rust.clippy",
        "rust.coverage",
        "rust.deny",
        "rust.docs",
        "rust.fmt",
        "rust.msrv",
        "rust.msrv-fresh",
        "rust.msrv-test",
        "rust.mutants",
        "rust.powerset",
        "rust.semver",
        "rust.test",
        "rust.unused-deps",
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{GoConfig, JsConfig, JsScope, PythonConfig, RustConfig};

    fn everything() -> Config {
        Config::parse(
            r#"
version = 1
[rust]
msrv = "both"
semver = true
powerset = true
coverage = 80
mutants = true
unused-deps = true
[rust.msrv-test]
[js]
[python]
typecheck = "mypy"
[go]
[repo]
shell = ["shellcheck", "shfmt"]
[[repo.freshness]]
name = "schema"
command = ["cargo", "run", "--", "schema"]
[[repo.command]]
name = "lines"
command = ["cargo", "xtask", "lines"]
group = "cargo"
"#,
        )
        .unwrap()
    }

    #[test]
    fn every_catalogue_id_is_known_and_every_known_id_is_reachable() {
        let mut built: Vec<String> = build(&everything())
            .into_iter()
            .map(|d| d.check)
            .filter(|c| !c.starts_with("repo.freshness.") && !c.starts_with("repo.command."))
            .collect();
        built.sort();
        built.dedup();
        let mut known: Vec<String> = known_check_ids().into_iter().map(str::to_owned).collect();
        known.sort();
        assert_eq!(built, known);
    }

    #[test]
    fn every_js_install_shares_one_exclusive_group() {
        let defs = build(
            &Config::parse(
                "version = 1\n[js]\n[[js.scope]]\npath = \".\"\n\
                 [[js.scope]]\npath = \"web\"\n",
            )
            .unwrap(),
        );
        let groups: Vec<(String, Option<&str>)> = defs
            .iter()
            .filter(|d| d.check == "js.install")
            .map(|d| (d.instance_id(), d.exclusive.as_deref()))
            .collect();
        assert_eq!(
            groups,
            [
                ("js.install".to_owned(), Some(JS_INSTALL)),
                ("js.install@web".to_owned(), Some(JS_INSTALL)),
            ]
        );
    }

    #[test]
    fn a_repo_command_runs_in_its_group_over_the_whole_repository() {
        let defs = build(
            &Config::parse(
                "version = 1\n[repo]\n\
                 [[repo.command]]\nname = \"lines\"\ncommand = [\"cargo\", \"xtask\", \"lines\"]\n\
                 [[repo.command]]\nname = \"lean\"\ncommand = [\"cargo\", \"build\"]\ngroup = \"cargo\"\n",
            )
            .unwrap(),
        );
        let def = |id: &str| defs.iter().find(|d| d.check == id).unwrap();
        let lines = def("repo.command.lines");
        assert_eq!(lines.summary, "repository command `lines`");
        assert_eq!(lines.exclusive, None);
        assert_eq!(lines.inputs, Inputs::Repository);
        assert_eq!(lines.pass_when, PassWhen::ExitZero);
        let [step] = lines.steps.as_slice() else {
            panic!("one step: {:?}", lines.steps)
        };
        assert_eq!(step.tool, None);
        assert_eq!(step.program, "cargo");
        assert_eq!(
            step.args,
            [Arg::Lit("xtask".to_owned()), Arg::Lit("lines".to_owned())]
        );
        assert_eq!(def("repo.command.lean").exclusive.as_deref(), Some("cargo"));
    }

    #[test]
    fn a_repo_command_is_given_the_merge_base_for_a_whole_base_argument_alone() {
        let command = |args: &str| {
            let config = format!(
                "version = 1\n[repo]\n[[repo.command]]\nname = \"a\"\ncommand = [{args}]\n"
            );
            build(&Config::parse(&config).unwrap())
                .into_iter()
                .find(|d| d.check == "repo.command.a")
                .unwrap()
        };
        let asks = command("\"gate\", \"--since\", \"{base}\"");
        assert_eq!(
            asks.steps[0].args,
            [Arg::Lit("--since".to_owned()), Arg::Base]
        );
        assert!(asks.needs_base);
        for literal in ["--since={base}", "git diff ${base}", "{head}", "base"] {
            let def = command(&format!("\"gate\", \"{literal}\""));
            assert_eq!(def.steps[0].args, [Arg::Lit(literal.to_owned())]);
            assert!(!def.needs_base, "{literal}");
        }
    }

    #[test]
    fn a_repo_command_runs_on_its_platforms_alone_and_without_any_on_every_one() {
        let command = |extra: &str| {
            let config = format!(
                "version = 1\n[repo]\n[[repo.command]]\nname = \"a\"\ncommand = [\"a\"]\n{extra}"
            );
            build(&Config::parse(&config).unwrap())
                .into_iter()
                .find(|d| d.check == "repo.command.a")
                .unwrap()
        };
        let anywhere = command("");
        assert_eq!(anywhere.only_on(), None);
        let limited = command("platforms = [\"macos\", \"linux\", \"macos\"]\n");
        assert_eq!(limited.only_on().as_deref(), Some("linux, macos"));
        for (os, runs) in [
            ("linux", true),
            ("macos", true),
            ("windows", false),
            ("freebsd", false),
        ] {
            assert!(anywhere.runs_on(os), "{os}");
            assert_eq!(limited.runs_on(os), runs, "{os}");
        }
    }

    #[test]
    fn every_variant_covers_every_known_check() {
        let mut ids: Vec<String> = every_variant().into_iter().map(|d| d.check).collect();
        ids.dedup();
        let mut known: Vec<String> = known_check_ids().into_iter().map(str::to_owned).collect();
        known.push("rust.bench-build#<leg>".to_owned());
        known.push("rust.msrv-test#<version>".to_owned());
        known.push("rust.targets#<triple>".to_owned());
        known.sort();
        assert_eq!(ids, known);
        // Each package manager and type checker contributes its own variant.
        let typechecks = every_variant()
            .into_iter()
            .filter(|d| d.check == "python.typecheck")
            .count();
        assert_eq!(typechecks, 3);
    }

    #[test]
    fn only_tsc_needs_a_project_file() {
        for def in every_variant() {
            let expected: &[&str] = if def.check == "js.typecheck" {
                &["tsconfig.json"]
            } else {
                &[]
            };
            assert_eq!(def.project_files, expected, "{}", def.check);
            assert_eq!(
                def.solution_steps.is_empty(),
                def.check != "js.typecheck",
                "{}",
                def.check
            );
        }
    }

    #[test]
    fn tsc_checks_a_solution_style_project_in_build_mode_from_its_path() {
        let config = Config::parse("version = 1\n[js]\npackage-manager = \"pnpm\"\n").unwrap();
        let defs = build(&config);
        let def = defs.iter().find(|d| d.check == "js.typecheck").unwrap();
        assert_eq!(
            def.steps[0].display(),
            "node_modules/.bin/tsc --noEmit --pretty false"
        );
        let solution: Vec<String> = def.solution_steps.iter().map(Step::display).collect();
        assert_eq!(
            solution,
            ["node_modules/.bin/tsc -b {project-file} --noEmit --pretty false"]
        );
        assert_eq!(def.tools(), ["pnpm"]);
    }

    #[test]
    fn tsc_always_runs_the_scopes_installed_entry_never_a_package_managers_exec() {
        let config = Config::parse(
            "version = 1\n[js]\npackage-manager = \"bun\"\n\
             [[js.scope]]\npath = \"app\"\n\
             [[js.scope]]\npath = \"web\"\npackage-manager = \"npm\"\n",
        )
        .unwrap();
        let defs = build(&config);
        let tsc = |scope: &str| {
            defs.iter()
                .find(|d| d.check == "js.typecheck" && d.scope == scope)
                .unwrap()
        };
        let app = tsc("app");
        assert_eq!(app.requires, ["js.install@app"]);
        let project = app.project_tool.as_ref().unwrap();
        assert!(project.required);
        assert_eq!(project.package, "typescript");
        assert!(project.fix_steps("x").is_empty());
        let bin = "/repo/app/node_modules/.bin/tsc";
        let shown = |steps: &[Step]| steps.iter().map(Step::display).collect::<Vec<_>>();
        assert_eq!(
            shown(&project.steps(bin)),
            [format!("bun --no-install {bin} --noEmit --pretty false")]
        );
        assert_eq!(
            shown(&project.solution_steps(bin)),
            [format!(
                "bun --no-install {bin} -b {{project-file}} --noEmit --pretty false"
            )]
        );
        assert_eq!(
            project.version_step(bin).display(),
            format!("bun --no-install {bin} --version")
        );
        assert_eq!(app.tools(), ["bun"]);
        let web = tsc("web");
        assert_eq!(
            shown(&web.steps),
            ["node_modules/.bin/tsc --noEmit --pretty false"]
        );
        assert_eq!(web.tools(), ["npm"]);
        for def in [app, web] {
            for step in def.steps.iter().chain(&def.solution_steps) {
                let args = step.display();
                assert!(!args.contains("exec") && !args.contains(" x "), "{args}");
            }
        }
    }

    #[test]
    fn a_declared_biome_runs_through_the_scopes_own_package_manager() {
        let config = Config::parse(
            "version = 1\n[js]\npackage-manager = \"bun\"\n\
             [[js.scope]]\npath = \"app\"\n\
             [[js.scope]]\npath = \"web\"\npackage-manager = \"npm\"\n",
        )
        .unwrap();
        let defs = build(&config);
        let biome = |scope: &str| {
            defs.iter()
                .find(|d| d.check == "js.biome" && d.scope == scope)
                .unwrap()
        };
        let root = biome("app");
        assert_eq!(
            root.steps[0].display(),
            "biome ci --reporter=github --colors=off ."
        );
        assert_eq!(root.requires, ["js.install@app"]);
        let project = root.project_tool.as_ref().unwrap();
        assert_eq!(
            (project.tool.as_str(), project.package.as_str()),
            ("biome", "@biomejs/biome")
        );
        // The resolved entry runs by its path, under bun's runtime with
        // auto-install off, never through a package manager's exec.
        let bin = "/repo/app/node_modules/.bin/biome";
        assert_eq!(project.shown_bin(), "node_modules/.bin/biome");
        assert_eq!(
            project.version_step(bin).display(),
            format!("bun --no-install {bin} --version")
        );
        assert_eq!(project.version_step(bin).tool.as_deref(), Some("bun"));
        let shown = |steps: &[Step]| steps.iter().map(Step::display).collect::<Vec<_>>();
        assert_eq!(
            shown(&project.steps(bin)),
            [format!(
                "bun --no-install {bin} ci --reporter=github --colors=off ."
            )]
        );
        assert_eq!(
            shown(&project.fix_steps(bin)),
            [format!("bun --no-install {bin} check --write .")]
        );
        assert_eq!(root.tools(), ["biome", "bun"]);
        let web = biome("web");
        assert_eq!(web.requires, ["js.install@web"]);
        let npm = web.project_tool.as_ref().unwrap().version_step(bin);
        assert_eq!(npm.display(), format!("{bin} --version"));
        assert_eq!(npm.tool.as_deref(), Some("npm"));
        assert_eq!(web.tools(), ["biome", "npm"]);
        let config = Config::parse("version = 1\n[js]\npackage-manager = \"pnpm\"\n").unwrap();
        let defs = build(&config);
        let pnpm = defs.iter().find(|d| d.check == "js.biome").unwrap();
        let step = pnpm.project_tool.as_ref().unwrap().steps(bin);
        assert_eq!(
            step[0].display(),
            format!("{bin} ci --reporter=github --colors=off .")
        );
        assert_eq!(step[0].tool.as_deref(), Some("pnpm"));
        // Every other check's tool comes from the tool map alone, but tsc,
        // which only ever runs the project's install.
        for def in every_variant() {
            assert_eq!(
                def.project_tool.is_some(),
                def.check == "js.biome" || def.check == "js.typecheck",
                "{}",
                def.check
            );
        }
    }

    #[test]
    fn instance_ids_are_unique_and_sorted() {
        let mut config = everything();
        if let Some(rust) = config.rust.as_mut() {
            rust.scope = vec![Scope { path: "b".into() }, Scope { path: "a".into() }];
        }
        let ids: Vec<String> = build(&config).iter().map(CheckDef::instance_id).collect();
        let mut sorted = ids.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(ids, sorted);
        assert!(ids.contains(&"rust.clippy@a".to_owned()));
    }

    #[test]
    fn features_reach_the_command_line() {
        let mut config = Config::parse("version = 1\n[rust]\n").unwrap();
        let all = build(&config);
        config.rust = Some(RustConfig {
            features: Features::Default,
            ..config.rust.clone().unwrap()
        });
        let default = build(&config);
        let clippy = |defs: &[CheckDef]| {
            defs.iter()
                .find(|d| d.check == "rust.clippy")
                .unwrap()
                .steps[0]
                .display()
        };
        assert!(clippy(&all).contains("--all-features"));
        assert!(!clippy(&default).contains("--all-features"));
    }

    #[test]
    fn rustflags_reach_every_rust_check_and_cargo_command_and_nothing_else() {
        let build = |flags: &str| {
            build(
                &Config::parse(&format!(
                    "version = 1\n[rust]\nmsrv = \"both\"\nsemver = true\npowerset = true\n\
                     coverage = 80\nmutants = true\nunused-deps = true\n{flags}\
                     [[rust.scope]]\npath = \"a\"\n[[rust.scope]]\npath = \"b\"\n[go]\n[repo]\n\
                     [[repo.freshness]]\nname = \"gen\"\ncommand = [\"gen\"]\n\
                     [[repo.command]]\nname = \"plain\"\ncommand = [\"gate\"]\n\
                     [[repo.command]]\nname = \"lean\"\ncommand = [\"cargo\", \"build\"]\n\
                     group = \"cargo\"\n"
                ))
                .unwrap(),
            )
        };
        for def in build("rustflags = [\"-D\", \"warnings\"]\n") {
            let given = def.ecosystem == Ecosystem::Rust && def.check != "rust.mutants"
                || def.check == "repo.command.lean";
            for step in def.steps.iter().chain(&def.fix) {
                assert_eq!(
                    step.env.get(RUSTFLAGS).map(String::as_str),
                    given.then_some("-D warnings"),
                    "{}",
                    def.instance_id()
                );
            }
        }
        let unset = build("");
        assert!(
            unset
                .iter()
                .flat_map(|d| &d.steps)
                .all(|s| !s.env.contains_key(RUSTFLAGS))
        );
        assert_ne!(unset, build("rustflags = []\n"), "an empty list means none");
        let key = |flags: &str| {
            let defs = build(flags);
            let def = defs.iter().find(|d| d.check == "rust.test").unwrap();
            crate::cache::key(def, &crate::cache::KeyInputs::default()).unwrap()
        };
        assert_ne!(key(""), key("rustflags = [\"-D\", \"warnings\"]\n"));
    }

    #[test]
    fn test_leaks_reach_the_checks_that_run_tests_and_key_their_results() {
        for runner in ["cargo", "nextest"] {
            let build = |leaks: &str| {
                build(
                    &Config::parse(&format!(
                        "version = 1\n[rust]\ntest = \"{runner}\"\ncoverage = 80\n\
                         msrv = true\n{leaks}[go]\n[repo]\n"
                    ))
                    .unwrap(),
                )
            };
            let keys = |leaks: &str| -> Vec<Option<String>> {
                build(leaks)
                    .iter()
                    .filter(|def| {
                        let runs_tests = ["rust.test", "rust.coverage"].contains(&&*def.check);
                        assert_eq!(def.private_temp, runs_tests, "{}", def.check);
                        assert_eq!(
                            !def.test_leaks.is_empty(),
                            runs_tests && !leaks.is_empty(),
                            "{}",
                            def.check
                        );
                        runs_tests
                    })
                    .map(|def| crate::cache::key(def, &crate::cache::KeyInputs::default()))
                    .collect()
            };
            let (none, one, other) = (
                keys(""),
                keys("test-leaks = [\"a-*\"]\n"),
                keys("test-leaks = [\"b-*\"]\n"),
            );
            assert_eq!(none.len(), 2);
            for (index, key) in none.iter().enumerate() {
                assert!(key.is_some());
                assert_ne!(key, &one[index]);
                assert_ne!(one[index], other[index]);
            }
        }
    }

    /// A leg `fault` of both checks over two packages and two features.
    const LEG: &str = "[[rust.leg]]\nname = \"fault\"\npackages = [\"store\", \"wal\"]\n\
                       features = [\"a\", \"b\"]\nchecks = [\"test\", \"clippy\"]\n";

    /// The checks of `[rust]` with `keys`, by instance id.
    fn rust(keys: &str) -> BTreeMap<String, CheckDef> {
        rust_with("default", keys)
    }

    /// [`rust`], with `rust.features` set to `features`.
    fn rust_with(features: &str, keys: &str) -> BTreeMap<String, CheckDef> {
        let text = format!("version = 1\n[rust]\nfeatures = \"{features}\"\n{keys}");
        build(&Config::parse(&text).unwrap())
            .into_iter()
            .map(|d| (d.instance_id(), d))
            .collect()
    }

    #[test]
    fn a_leg_adds_each_check_it_lists_over_its_packages_and_features() {
        let nextest = "cargo nextest run -p store -p wal --no-tests=pass --locked --features a,b \
                       && cargo test -p store -p wal --doc --locked --features a,b";
        let cargo = "cargo test -p store -p wal --locked --features a,b";
        let clippy = "cargo clippy -p store -p wal --all-targets --message-format=json --locked \
                      --features a,b -- -D warnings";
        for (runner, tests) in [("nextest", nextest), ("cargo", cargo)] {
            let runner = format!("test = \"{runner}\"\n");
            let without = rust(&runner);
            let mut with = rust(&format!("{runner}{LEG}"));
            for (whole, id, expected) in [
                ("rust.test", "rust.test#fault", tests),
                ("rust.clippy", "rust.clippy#fault", clippy),
            ] {
                let leg = with.remove(id).unwrap();
                let shown: Vec<String> = leg.steps.iter().map(Step::display).collect();
                assert_eq!(shown.join(" && "), expected);
                assert_eq!(leg.exclusive.as_deref(), Some("cargo"));
                // The same check in every other respect.
                let whole = &without[whole];
                assert_eq!(leg.output, whole.output);
                assert_eq!(leg.inputs, Inputs::Repository);
                assert_eq!(leg.private_temp, whole.private_temp);
                assert_eq!(leg.fix.len(), whole.fix.len());
            }
            assert_eq!(with, without, "a leg changes no other check");
        }
        // The listed checks alone, whether or not the scope-wide one runs.
        let clippy_only = LEG.replace("\"test\", ", "");
        let defs = rust(&format!("test = \"none\"\nclippy = false\n{clippy_only}"));
        let ids: Vec<&String> = defs.keys().filter(|id| !id.starts_with("repo")).collect();
        assert!(ids.contains(&&"rust.clippy#fault".to_owned()), "{ids:?}");
        assert!(!ids.iter().any(|id| id.starts_with("rust.test")), "{ids:?}");
    }

    /// `[rust.msrv-test]` with two newer toolchains.
    const MSRV_TEST: &str = "[rust.msrv-test]\nfeatures = [\"wkt\", \"gpx\"]\n\
        [[rust.msrv-test.toolchain]]\nversion = \"1.88\"\nfeatures = [\"geojson\"]\n\
        [[rust.msrv-test.toolchain]]\nversion = \"1.94\"\nfeatures = [\"h3\"]\n";

    #[test]
    fn msrv_test_adds_a_check_for_each_toolchain() {
        for runner in ["nextest", "cargo", "none"] {
            let keys = format!("test = \"{runner}\"\ntest-leaks = [\"a-*\"]\n");
            let without = rust(&keys);
            let mut with = rust(&format!("{keys}{MSRV_TEST}"));
            for (id, line, version) in [
                (
                    "rust.msrv-test",
                    "cargo hack test --rust-version --locked \
                     {members: default features and wkt,gpx, without geojson,h3}",
                    None,
                ),
                (
                    "rust.msrv-test#1.88",
                    "cargo +1.88 hack test --locked \
                     {members with these: default features and geojson, without h3}",
                    Some("1.88"),
                ),
                (
                    "rust.msrv-test#1.94",
                    "cargo +1.94 hack test --locked \
                     {members with these: default features and h3}",
                    Some("1.94"),
                ),
            ] {
                let def = with.remove(id).unwrap();
                assert_eq!(def.steps.len(), 1);
                assert_eq!(def.steps[0].display(), line);
                assert_eq!(def.steps[0].rust_version(), version);
                assert_eq!(def.output, OutputFormat::RustTests);
                assert_eq!(def.exclusive.as_deref(), Some("cargo"));
                assert_eq!(def.inputs, Inputs::Repository);
                assert!(def.private_temp);
                assert_eq!(def.test_leaks, ["a-*"]);
            }
            assert_eq!(with, without, "it changes no other check");
        }
    }

    #[test]
    fn msrv_test_without_features_takes_those_of_the_section() {
        for (features, shown) in [("all", "all features"), ("default", "default features")] {
            let defs = rust_with(features, "[rust.msrv-test]\n");
            assert_eq!(
                defs["rust.msrv-test"].steps[0].display(),
                format!("cargo hack test --rust-version --locked {{members: {shown}}}")
            );
        }
    }

    #[test]
    fn the_msrv_builds_leave_out_only_what_a_newer_toolchain_has() {
        let msrv = |features: &str, keys: &str| {
            let mut defs = rust_with(features, &format!("msrv = \"both\"\n{keys}"));
            let fresh = defs.remove("rust.msrv-fresh").unwrap();
            let locked = defs.remove("rust.msrv").unwrap();
            assert_eq!(fresh.steps.last(), locked.steps.last());
            locked
        };
        let plain = msrv("all", "");
        assert_eq!(
            msrv("all", "[rust.msrv-test]\nfeatures = [\"wkt\"]\n"),
            plain
        );
        for (features, shown) in [("all", "all features"), ("default", "default features")] {
            let def = msrv(features, MSRV_TEST);
            assert_eq!(
                def.steps[0].display(),
                format!(
                    "cargo hack check --rust-version --locked \
                     {{members: {shown}, without geojson,h3}} --message-format=json"
                )
            );
        }
    }

    #[test]
    fn mutants_tests_the_changed_lines_of_the_whole_workspace() {
        for (features, flag) in [("all", " --all-features"), ("default", "")] {
            for (runner, tools) in [
                ("nextest", vec!["cargo", "cargo-mutants", "cargo-nextest"]),
                ("cargo", vec!["cargo", "cargo-mutants"]),
            ] {
                let keys = format!("test = \"{runner}\"\nrustflags = [\"-Dwarnings\"]\n");
                let without = rust_with(features, &keys);
                let mut with = rust_with(features, &format!("{keys}mutants = true\n"));
                let def = with.remove("rust.mutants").unwrap();
                let shown: Vec<String> = def.steps.iter().map(Step::display).collect();
                assert_eq!(
                    shown,
                    [
                        "cargo fetch --locked".to_owned(),
                        format!(
                            "cargo mutants --workspace --in-diff {{diff}} --cap-lints=true \
                             --annotations=none --no-times --output target{flag}"
                        ),
                    ]
                );
                assert_eq!(def.tools(), tools);
                assert!(def.needs_base && def.is_given_base());
                assert_eq!(def.inputs, Inputs::Repository);
                assert_eq!(def.exclusive, None, "no other check waits for it");
                assert!(def.steps.iter().all(|s| !s.env.contains_key(RUSTFLAGS)));
                assert_eq!(with, without, "it changes no other check");
            }
        }
    }

    #[test]
    fn each_target_is_a_check_of_its_own() {
        let keys = "targets = [\"x86_64-apple-darwin\", \
                    { triple = \"aarch64-unknown-linux-musl\", tool = \"cross\" }]\n";
        for (features, flag) in [("all", " --all-features"), ("default", "")] {
            let without = rust_with(features, "");
            let mut with = rust_with(features, keys);
            for (id, lines, target) in [
                (
                    "rust.targets#x86_64-apple-darwin",
                    vec![format!(
                        "cargo check --workspace --release --target x86_64-apple-darwin \
                         --message-format=json --locked{flag}"
                    )],
                    Some("x86_64-apple-darwin"),
                ),
                (
                    "rust.targets#aarch64-unknown-linux-musl",
                    vec![
                        "cargo fetch --locked".to_owned(),
                        format!(
                            "cross check --workspace --release --target \
                             aarch64-unknown-linux-musl \
                             --target-dir target/cross/aarch64-unknown-linux-musl \
                             --message-format=json --locked{flag}"
                        ),
                    ],
                    None,
                ),
            ] {
                let def = with.remove(id).unwrap();
                let shown: Vec<String> = def.steps.iter().map(Step::display).collect();
                assert_eq!(shown, lines);
                assert_eq!(def.steps.iter().find_map(Step::rustup_target), target);
                assert_eq!(def.output, OutputFormat::CargoJson);
                assert_eq!(def.exclusive.as_deref(), Some("cargo"));
                assert_eq!(def.inputs, Inputs::Repository);
            }
            assert_eq!(with, without, "it changes no other check");
        }
    }

    #[test]
    fn a_leg_can_build_the_benches_without_running_them() {
        let leg = LEG.replace("\"clippy\"", "\"bench-build\"");
        let def = rust(&leg).remove("rust.bench-build#fault").unwrap();
        let shown: Vec<String> = def.steps.iter().map(Step::display).collect();
        assert_eq!(
            shown,
            ["cargo bench --no-run -p store -p wal --message-format=json --locked --features a,b"]
        );
        assert_eq!(def.output, OutputFormat::CargoJson);
        assert_eq!(def.exclusive.as_deref(), Some("cargo"));
        assert_eq!(def.inputs, Inputs::Repository);
        // Whatever `rust.test` is: it runs no tests.
        let alone = leg.replace("\"test\", ", "");
        let defs = rust(&format!("test = \"none\"\n{alone}"));
        assert!(defs.contains_key("rust.bench-build#fault"));
    }

    #[test]
    fn a_leg_can_turn_the_default_features_off() {
        let leg = LEG
            .replace("\"clippy\"", "\"clippy\", \"bench-build\"")
            .replace(", \"wal\"", "")
            + "default-features = false\n";
        let bare = leg.replace("\"a\", \"b\"", "");
        for (leg, features) in [
            (&leg, "--locked --no-default-features --features a,b"),
            (&bare, "--locked --no-default-features"),
        ] {
            for runner in ["nextest", "cargo"] {
                let mut defs = rust(&format!("test = \"{runner}\"\n{leg}"));
                for (id, steps) in [
                    ("rust.test#fault", if runner == "cargo" { 1 } else { 2 }),
                    ("rust.clippy#fault", 1),
                    ("rust.bench-build#fault", 1),
                ] {
                    let def = defs.remove(id).unwrap();
                    assert_eq!(def.steps.len(), steps, "{id}");
                    for step in &def.steps {
                        let line = step.display();
                        let line = line.strip_suffix(" -- -D warnings").unwrap_or(&line);
                        assert!(line.ends_with(features), "{id}: {line}");
                    }
                    for fix in &def.fix {
                        assert!(fix.display().ends_with(features), "{id}: {}", fix.display());
                    }
                }
                // The scope-wide checks keep `rust.features`.
                for def in defs.values() {
                    for step in &def.steps {
                        assert!(!step.display().contains("--no-default-features"));
                    }
                }
            }
        }
    }

    #[test]
    fn only_the_doctest_step_names_the_packages_it_needs_a_library_in() {
        let defs = rust(&format!("test = \"nextest\"\ncoverage = 80\n{LEG}"));
        let named = Packages::Named(vec!["store".to_owned(), "wal".to_owned()]);
        for (id, def) in &defs {
            for step in &def.steps {
                let expected = match id.as_str() {
                    "rust.test" => Some(&Packages::Workspace),
                    "rust.test#fault" => Some(&named),
                    _ => None,
                }
                .filter(|_| step.args.contains(&Arg::Lit("--doc".to_owned())));
                assert_eq!(step.doctests_of.as_ref(), expected, "{id}: {step:?}");
            }
        }
        for id in ["rust.test", "rust.test#fault"] {
            assert!(defs[id].steps[1].doctests_of.is_some(), "{id}");
        }
    }

    #[test]
    fn a_leg_takes_the_sections_flags_and_leak_patterns() {
        let defs = rust(&format!(
            "rustflags = [\"-D\", \"warnings\"]\ntest-leaks = [\"a-*\"]\n{LEG}"
        ));
        assert_eq!(defs["rust.test#fault"].test_leaks, ["a-*"]);
        for id in ["rust.test#fault", "rust.clippy#fault"] {
            for step in defs[id].steps.iter().chain(&defs[id].fix) {
                assert_eq!(step.env[RUSTFLAGS], "-D warnings", "{id}");
            }
        }
    }

    #[test]
    fn a_leg_runs_in_its_own_scope_alone() {
        let defs = rust(&format!(
            "{LEG}scope = \"b\"\n[[rust.scope]]\npath = \"a\"\n[[rust.scope]]\npath = \"b\"\n"
        ));
        let legs: Vec<&String> = defs.keys().filter(|id| id.contains('#')).collect();
        assert_eq!(legs, ["rust.clippy#fault@b", "rust.test#fault@b"]);
    }

    #[test]
    fn a_legs_packages_and_features_key_its_results() {
        let key = |leg: &str| {
            let inputs = crate::cache::KeyInputs::default();
            ["rust.test#fault", "rust.clippy#fault"]
                .map(|id| crate::cache::key(&rust(leg)[id], &inputs).unwrap())
        };
        let base = key(LEG);
        for other in [LEG.replace("wal", "log"), LEG.replace("\"b\"", "\"c\"")] {
            let changed = key(&other);
            assert_ne!(base[0], changed[0]);
            assert_ne!(base[1], changed[1]);
        }
    }

    fn msrv(features: Features) -> String {
        let config = Config::parse("version = 1\n[rust]\nmsrv = true\n").unwrap();
        let config = Config {
            rust: Some(RustConfig {
                features,
                ..config.rust.unwrap()
            }),
            ..config
        };
        let defs = build(&config);
        let def = defs.iter().find(|d| d.check == "rust.msrv").unwrap();
        assert_eq!(def.steps.len(), 1);
        def.steps[0].display()
    }

    #[test]
    fn msrv_builds_libraries_and_binaries_with_the_configured_features() {
        assert_eq!(
            msrv(Features::All),
            "cargo hack check --rust-version --workspace --locked \
             {exclude-without-rust-version} --message-format=json --all-features"
        );
        assert_eq!(
            msrv(Features::Default),
            "cargo hack check --rust-version --workspace --locked \
             {exclude-without-rust-version} --message-format=json"
        );
    }

    #[test]
    fn msrv_never_builds_dev_only_targets() {
        for features in [Features::All, Features::Default] {
            let line = msrv(features);
            for flag in [
                "--all-targets",
                "--tests",
                "--benches",
                "--examples",
                "--lib",
            ] {
                assert!(!line.split(' ').any(|a| a == flag), "{flag} in {line}");
            }
        }
    }

    #[test]
    fn msrv_modes_plan_the_locked_and_fresh_checks() {
        let planned = |value: &str| -> Vec<String> {
            build(&Config::parse(&format!("version = 1\n[rust]\nmsrv = {value}\n")).unwrap())
                .into_iter()
                .map(|d| d.check)
                .filter(|c| c.starts_with("rust.msrv"))
                .collect()
        };
        let none: [&str; 0] = [];
        assert_eq!(planned("false"), none);
        assert_eq!(planned("true"), ["rust.msrv"]);
        assert_eq!(planned("\"locked\""), ["rust.msrv"]);
        assert_eq!(planned("\"fresh\""), ["rust.msrv-fresh"]);
        assert_eq!(planned("\"both\""), ["rust.msrv", "rust.msrv-fresh"]);
    }

    #[test]
    fn msrv_fresh_resolves_afresh_in_a_copy_and_is_never_cached() {
        let defs = build(&Config::parse("version = 1\n[rust]\nmsrv = \"both\"\n").unwrap());
        let locked = defs.iter().find(|d| d.check == "rust.msrv").unwrap();
        let fresh = defs.iter().find(|d| d.check == "rust.msrv-fresh").unwrap();
        assert!(!locked.isolated);
        assert!(fresh.isolated);
        assert_eq!(fresh.inputs, Inputs::Uncacheable);
        let lines: Vec<String> = fresh.steps.iter().map(Step::display).collect();
        assert_eq!(
            lines,
            [
                "cargo generate-lockfile".to_owned(),
                locked.steps[0].display()
            ]
        );
        assert_eq!(
            fresh.steps[0]
                .env
                .get("CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS")
                .map(String::as_str),
            Some("fallback")
        );
        assert_eq!(fresh.output, locked.output);
        assert_eq!(fresh.exclusive, locked.exclusive);
        // A check that runs in the tree is keyed exactly as before.
        let json = serde_json::to_value(locked).unwrap();
        assert!(json.get("isolated").is_none(), "{json}");
    }

    #[test]
    fn every_rust_check_covers_every_workspace_member() {
        let config = Config::parse(
            "version = 1\n[rust]\nmsrv = true\nsemver = true\npowerset = true\n\
             coverage = 80\nmutants = true\nunused-deps = true\n\
             targets = [\"wasm32-unknown-unknown\"]\n",
        )
        .unwrap();
        let defs = build(&config);
        let rust: Vec<&CheckDef> = defs
            .iter()
            .filter(|d| d.check.starts_with("rust."))
            .collect();
        assert!(rust.iter().any(|d| d.check == "rust.deny"));
        assert!(rust.iter().any(|d| d.check == "rust.advisories"));
        for def in rust {
            // cargo-shear has no member selection: it always reads every
            // workspace member.
            if def.check == "rust.unused-deps" {
                continue;
            }
            for step in &def.steps {
                let line = step.display();
                // `cargo fetch` has no member selection either: it fetches
                // for the whole workspace.
                if line == "cargo fetch --locked" {
                    continue;
                }
                assert!(
                    line.split(' ').any(|a| a == "--workspace" || a == "--all"),
                    "{} does not cover the workspace: {line}",
                    def.check
                );
            }
        }
    }

    /// Every check, with every Rust option that adds one switched on.
    fn every_rust_check(test: &str) -> Vec<CheckDef> {
        build(
            &Config::parse(&format!(
                "version = 1\n[rust]\ntest = \"{test}\"\nmsrv = \"both\"\nsemver = true\n\
                 powerset = true\ncoverage = 80\nmutants = true\nunused-deps = true\n\
                 targets = [\"wasm32-unknown-unknown\", \
                 {{ triple = \"aarch64-unknown-linux-musl\", tool = \"cross\" }}]\n"
            ))
            .unwrap(),
        )
        .into_iter()
        .filter(|d| d.ecosystem == Ecosystem::Rust)
        .collect()
    }

    /// The tools that can rewrite the lockfile whatever they are given: their
    /// check runs `cargo fetch --locked` before them.
    const NO_LOCKED_FLAG: [&str; 3] = ["cargo-semver-checks", CROSS_TOOL, MUTANTS_TOOL];

    #[test]
    fn no_cargo_step_can_rewrite_the_lockfile() {
        for test in ["nextest", "cargo"] {
            let defs = every_rust_check(test);
            let ids: Vec<&str> = defs.iter().map(|d| d.check.as_str()).collect();
            for check in [
                "rust.clippy",
                "rust.test",
                "rust.docs",
                "rust.deny",
                "rust.advisories",
                "rust.msrv",
                "rust.msrv-fresh",
                "rust.semver",
                "rust.powerset",
                "rust.coverage",
                "rust.mutants",
                "rust.targets#wasm32-unknown-unknown",
                "rust.targets#aarch64-unknown-linux-musl",
                "rust.unused-deps",
            ] {
                assert!(ids.contains(&check), "{check} is planned under {test}");
            }
            for def in &defs {
                // `cargo fmt` resolves nothing and takes no `--locked`.
                if def.check == "rust.fmt" {
                    continue;
                }
                // Rewriting the lockfile is the point of `rust.msrv-fresh`,
                // in a copy of the tree (its own test).
                if def.isolated {
                    assert_eq!(def.check, "rust.msrv-fresh");
                    continue;
                }
                // `--fix` steps run before `steps`, so only a check step can
                // be guarded by an earlier one.
                let steps = def.steps.iter().enumerate().map(|(i, s)| (Some(i), s));
                for (index, step) in steps.chain(def.fix.iter().map(|s| (None, s))) {
                    let line = step.display();
                    let args: Vec<String> = step.args.iter().map(ToString::to_string).collect();
                    let before_separator = args.iter().take_while(|a| *a != "--");
                    if step
                        .tool
                        .as_deref()
                        .is_some_and(|t| NO_LOCKED_FLAG.contains(&t))
                    {
                        let guard = index.is_some_and(|i| {
                            def.steps[..i]
                                .iter()
                                .any(|s| s.display() == "cargo fetch --locked")
                        });
                        assert!(
                            guard,
                            "{}: nothing checks the lockfile before {line}",
                            def.check
                        );
                        continue;
                    }
                    assert_eq!(step.program, "cargo", "{}: {line}", def.check);
                    assert!(
                        before_separator.clone().any(|a| a == "--locked"),
                        "{}: {line} can rewrite Cargo.lock",
                        def.check
                    );
                }
            }
        }
    }

    #[test]
    fn an_unlocked_check_differs_only_by_its_locked_flags() {
        for def in every_rust_check("nextest") {
            let unlocked = def.unlocked();
            for step in unlocked
                .steps
                .iter()
                .chain(&unlocked.fix)
                .chain(&unlocked.solution_steps)
            {
                assert!(
                    !step.display().contains("--locked"),
                    "{}: {}",
                    def.check,
                    step.display()
                );
            }
            let mut relocked = unlocked.clone();
            relocked.steps.clone_from(&def.steps);
            relocked.fix.clone_from(&def.fix);
            relocked.solution_steps.clone_from(&def.solution_steps);
            assert_eq!(relocked, def, "{}: only the steps change", def.check);
            for (a, b) in def.steps.iter().zip(&unlocked.steps) {
                let kept: Vec<&Arg> = a
                    .args
                    .iter()
                    .filter(|x| **x != Arg::Lit("--locked".to_owned()))
                    .collect();
                assert_eq!(kept, b.args.iter().collect::<Vec<_>>(), "{}", def.check);
            }
        }
    }

    #[test]
    fn cargo_deny_takes_locked_before_its_subcommand() {
        for check in ["rust.deny", "rust.advisories"] {
            let def = rust_def(check, "");
            let args: Vec<String> = def.steps[0].args.iter().map(ToString::to_string).collect();
            let locked = args.iter().position(|a| a == "--locked");
            let subcommand = args.iter().position(|a| a == "check");
            assert!(
                locked.is_some() && locked < subcommand,
                "{check}: {}",
                def.steps[0].display()
            );
        }
    }

    #[test]
    fn semver_checks_the_lockfile_before_cargo_semver_checks_resolves() {
        let def = rust_def("rust.semver", "semver = true\n");
        let lines: Vec<String> = def.steps.iter().map(Step::display).collect();
        assert_eq!(
            lines,
            [
                "cargo fetch --locked",
                "cargo semver-checks --workspace --baseline-rev {base}",
            ]
        );
        assert_eq!(def.tools(), ["cargo", "cargo-semver-checks"]);
    }

    #[test]
    fn repo_defaults_apply_without_a_section() {
        let defs = build(&Config::parse("version = 1\n").unwrap());
        let ids: Vec<&str> = defs.iter().map(|d| d.check.as_str()).collect();
        assert_eq!(
            ids,
            [
                "repo.actionlint",
                "repo.commits",
                "repo.dependable",
                "repo.shellcheck",
                "repo.taplo",
                "repo.typos",
                "repo.zizmor"
            ]
        );
    }

    #[test]
    fn commits_check_the_range_from_base_to_head() {
        let defs = build(&Config::parse("version = 1\n").unwrap());
        let commits = defs.iter().find(|d| d.check == "repo.commits").unwrap();
        assert!(commits.needs_base);
        assert_eq!(
            commits.steps[0].display(),
            format!(
                "convco check --ignore-message-pattern {GIT_REVERT_PATTERN} {{base}}..{{head}}"
            )
        );
    }

    #[test]
    fn only_git_revert_template_is_a_git_revert() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        let revert = format!("Revert \"feat: add f\"\n\nThis reverts commit {hash}.\n");
        assert!(is_git_revert(&revert));
        assert!(is_git_revert(revert.trim_end()));
        assert!(is_git_revert(&format!(
            "Revert \"Revert \"x\"\"\n\nThis reverts commit {hash}{}.",
            &hash[..24]
        )));
        for checked in [
            "Revert \"fake\"".to_owned(),
            "Revert \"fake\"\n\nanything".to_owned(),
            format!("Revert \"\"\n\nThis reverts commit {hash}."),
            format!("Revert x\n\nThis reverts commit {hash}."),
            format!("Revert \"a\nb\"\n\nThis reverts commit {hash}."),
            format!("Revert \"a\"\n\nThis reverts commit {}.", &hash[..39]),
            format!(
                "Revert \"a\"\n\nThis reverts commit {}.",
                hash.to_uppercase()
            ),
            format!("Revert \"a\"\n\nThis reverts commit {hash}.\n\nextra"),
            format!("Revert \"a\"\n\nThis reverts commit {hash}.\n\nSigned-off-by: a <a@b>"),
        ] {
            assert!(!is_git_revert(&checked), "{checked:?}");
        }
    }

    #[test]
    fn tools_that_exit_zero_over_findings_cannot_pass_with_findings() {
        let defs = build(&Config::parse("version = 1\n").unwrap());
        let find = |id: &str| defs.iter().find(|d| d.check == id).unwrap();
        // zizmor exits 0 under `--format sarif` whatever it found.
        assert_eq!(
            find("repo.zizmor").pass_when,
            PassWhen::ExitZeroAndNoFindings
        );
        // dependable defaults to `--fail-on none`.
        assert!(
            find("repo.dependable").steps[0]
                .display()
                .ends_with("--fail-on vulnerable")
        );
        // govulncheck exits 0 under `-format json` whatever it found.
        let defs = build(&Config::parse("version = 1\n[go]\n").unwrap());
        let vuln = defs.iter().find(|d| d.check == "go.vuln").unwrap();
        assert_eq!(vuln.pass_when, PassWhen::ExitZeroAndNoFindings);
        assert_eq!(vuln.output, OutputFormat::Govulncheck);
        assert!(vuln.baseline_default);
    }

    #[test]
    fn golangci_lint_prints_every_issue() {
        // Its default caps (50 per linter, 3 per text) hide issues, and a
        // hidden new issue would pass under a baseline.
        let defs = build(&Config::parse("version = 1\n[go]\n").unwrap());
        let lint = defs.iter().find(|d| d.check == "go.lint").unwrap();
        let argv = lint.steps[0].display();
        assert!(argv.contains("--max-issues-per-linter=0"), "{argv}");
        assert!(argv.contains("--max-same-issues=0"), "{argv}");
    }

    #[test]
    fn each_python_type_checker_is_read_in_its_own_format() {
        let output = |typecheck: &str| {
            let config = format!("version = 1\n[python]\ntypecheck = \"{typecheck}\"\n");
            let defs = build(&Config::parse(&config).unwrap());
            let def = defs
                .into_iter()
                .find(|d| d.check == "python.typecheck")
                .unwrap();
            (def.output, def.steps[0].display())
        };
        assert_eq!(
            output("mypy"),
            (
                OutputFormat::LocatedErrors,
                "uv run mypy --no-color-output .".to_owned()
            )
        );
        assert_eq!(
            output("pyright"),
            (
                OutputFormat::Pyright,
                "uv run pyright --outputjson".to_owned()
            )
        );
        assert_eq!(
            output("ty"),
            (
                OutputFormat::LocatedErrors,
                "uv run ty check --output-format concise --config terminal.error-on-warning=false"
                    .to_owned()
            )
        );
    }

    #[test]
    fn dependents_require_their_install_in_the_same_scope() {
        let config = Config {
            version: 1,
            js: Some(JsConfig {
                package_manager: PackageManager::Pnpm,
                check: JsCheck::None,
                typecheck: JsTypecheck::None,
                test: JsTest::Script,
                scope: vec![JsScope::at("web")],
            }),
            python: Some(PythonConfig {
                manager: crate::config::PythonManager::Uv,
                check: PythonCheck::None,
                typecheck: PythonTypecheck::None,
                test: PythonTest::None,
                scope: Vec::new(),
            }),
            go: Some(GoConfig {
                fmt: false,
                lint: GoLint::None,
                test: false,
                vuln: false,
                scope: Vec::new(),
            }),
            ..Config::default()
        };
        let defs = build(&config);
        let test = defs.iter().find(|d| d.check == "js.test").unwrap();
        assert_eq!(test.requires, ["js.install@web"]);
        assert_eq!(test.instance_id(), "js.test@web");
    }

    #[test]
    fn each_js_scope_runs_under_its_own_choices() {
        let config = Config::parse(
            "version = 1\n[js]\npackage-manager = \"bun\"\n\
             [[js.scope]]\npath = \"docs\"\n\
             [[js.scope]]\npath = \"ui\"\npackage-manager = \"npm\"\n\
             [[js.scope]]\npath = \"e2e\"\ncheck = \"none\"\ntypecheck = \"none\"\n\
             test = \"none\"\n",
        )
        .unwrap();
        let defs = build(&config);
        let program = |id: &str| {
            let def = defs.iter().find(|d| d.instance_id() == id).unwrap();
            def.steps[0].display()
        };
        assert_eq!(program("js.install@docs"), "bun install --frozen-lockfile");
        assert_eq!(program("js.install@ui"), "npm ci");
        assert_eq!(program("js.test@docs"), "bun run test");
        assert_eq!(program("js.test@ui"), "npm run test");
        let e2e: Vec<String> = defs
            .iter()
            .filter(|d| d.scope == "e2e")
            .map(CheckDef::instance_id)
            .collect();
        assert_eq!(
            e2e,
            ["js.install@e2e"],
            "every check turned off but the install"
        );

        // The override reaches the definition, which the result cache key
        // hashes: the same scope under another manager is another check.
        let bun_ui =
            build(&Config::parse("version = 1\n[js]\n[[js.scope]]\npath = \"ui\"\n").unwrap());
        let test_of = |defs: &[CheckDef]| {
            defs.iter()
                .find(|d| d.instance_id() == "js.test@ui")
                .cloned()
                .unwrap()
        };
        assert_ne!(test_of(&defs), test_of(&bun_ui));
    }

    #[test]
    fn inputs_match_within_their_scope_only() {
        let inputs = Inputs::files(&["rs"], &["Cargo.lock", ".cargo/config.toml"]);
        assert!(inputs.matches(Utf8Path::new("."), Utf8Path::new("src/lib.rs")));
        assert!(inputs.matches(Utf8Path::new("."), Utf8Path::new(".cargo/config.toml")));
        assert!(inputs.matches(Utf8Path::new("a"), Utf8Path::new("a/Cargo.lock")));
        assert!(!inputs.matches(Utf8Path::new("a"), Utf8Path::new("b/src/lib.rs")));
        assert!(!inputs.matches(Utf8Path::new("."), Utf8Path::new("README.md")));
        let workflows = Inputs::Files {
            dirs: vec![".github/workflows".to_owned()],
            extensions: vec!["yml".to_owned()],
            names: Vec::new(),
            submodules: false,
        };
        assert!(workflows.matches(
            Utf8Path::new("."),
            Utf8Path::new(".github/workflows/ci.yml")
        ));
        assert!(!workflows.matches(Utf8Path::new("."), Utf8Path::new("ci.yml")));
        assert!(!Inputs::Uncacheable.matches(Utf8Path::new("."), Utf8Path::new("x")));
    }

    /// A check that lists its inputs by name and is not given them as
    /// arguments finds them itself, so it must key on submodules.
    #[test]
    fn a_check_reads_submodules_unless_it_is_given_its_files() {
        let config = "version = 1\n[rust]\n[js]\n[python]\n[go]\n[repo]\n\
                      actions = [\"actionlint\", \"zizmor\"]\n\
                      shell = [\"shellcheck\", \"shfmt\"]\n";
        let mut found = Vec::new();
        for def in build(&Config::parse(config).unwrap()) {
            let Inputs::Files { submodules, .. } = def.inputs else {
                continue;
            };
            let given = def.steps.iter().all(|s| s.args.contains(&Arg::Files));
            assert_eq!(submodules, !given, "{}", def.check);
            if submodules {
                found.push(def.check);
            }
        }
        assert_eq!(found, ["go.fmt", "repo.actionlint", "repo.zizmor"]);
    }

    #[test]
    fn a_directory_is_an_input_in_the_scope_or_around_it() {
        let found = Inputs::found_files(&["go"], &[]);
        let reads = |inputs: &Inputs, scope: &str, path: &str| {
            inputs.matches_directory(Utf8Path::new(scope), Utf8Path::new(path))
        };
        for (scope, path, expected) in [
            (".", "sub", true),
            ("a", "a/sub", true),
            ("a", "a", true),
            ("sub/a", "sub", true),
            ("a", "sub", false),
            ("a", "ab", false),
        ] {
            assert_eq!(reads(&found, scope, path), expected, "{path} from {scope}");
        }
        assert!(!reads(&Inputs::files(&["sh"], &[]), ".", "sub"));
        assert!(reads(&Inputs::Repository, "a", "sub"));
        assert!(!reads(&Inputs::Uncacheable, ".", "sub"));
        let sub = Utf8Path::new("sub");
        assert!(!found.operand(Utf8Path::new("."), sub), "never passed");
    }

    #[test]
    fn named_inputs_above_a_scope_match() {
        let inputs = Inputs::files(&["rs"], &["Cargo.lock", ".cargo/config.toml"]);
        let scope = Utf8Path::new("crates/a");
        for above in [
            "Cargo.lock",
            ".cargo/config.toml",
            "crates/Cargo.lock",
            "crates/.cargo/config.toml",
        ] {
            assert!(inputs.matches(scope, Utf8Path::new(above)), "{above}");
        }
        for unrelated in [
            "src/lib.rs",
            "crates/b/Cargo.lock",
            "crates/b/.cargo/config.toml",
            "other/Cargo.lock",
            "crates/a-sibling/Cargo.lock",
        ] {
            assert!(
                !inputs.matches(scope, Utf8Path::new(unrelated)),
                "{unrelated}"
            );
        }
    }

    #[test]
    fn compile_and_test_checks_read_the_whole_repository() {
        let mut config = Config::parse(
            "version = 1\n\
             [rust]\ntest = \"cargo\"\n[[rust.scope]]\npath = \"crates/a\"\n\
             [js]\n[[js.scope]]\npath = \"crates/a\"\n\
             [python]\n[[python.scope]]\npath = \"crates/a\"\n",
        )
        .unwrap();
        config.rust.as_mut().unwrap().deny = true;
        let defs = build(&config);
        let scope = Utf8Path::new("crates/a");
        for check in [
            "rust.clippy",
            "rust.test",
            "rust.docs",
            "rust.deny",
            "js.install",
            "python.sync",
        ] {
            let def = defs
                .iter()
                .find(|d| d.check == check)
                .unwrap_or_else(|| panic!("{check} is planned"));
            assert_eq!(def.inputs, Inputs::Repository, "{check}");
            for outside in ["shared/src/lib.rs", "Cargo.lock", ".cargo/config.toml"] {
                assert!(
                    def.inputs.matches(scope, Utf8Path::new(outside)),
                    "{check} reads {outside}"
                );
            }
        }
        // `cargo fmt --all` formats local path dependencies wherever they
        // sit, and reads each package's edition from its manifest.
        let fmt = defs.iter().find(|d| d.check == "rust.fmt").unwrap();
        for outside in ["shared/src/lib.rs", "shared/Cargo.toml"] {
            assert!(
                fmt.inputs.matches(scope, Utf8Path::new(outside)),
                "{outside}"
            );
        }
    }

    /// Every check, in a scope where one exists, and the instance built for
    /// it.
    fn scoped(check: &str) -> CheckDef {
        let config = Config::parse(
            "version = 1\n\
             [js]\n[[js.scope]]\npath = \"web\"\n\
             [python]\n[[python.scope]]\npath = \"tools\"\n\
             [repo]\nactions = [\"actionlint\", \"zizmor\"]\n\
             shell = [\"shellcheck\", \"shfmt\"]\n",
        )
        .unwrap();
        build(&config)
            .into_iter()
            .find(|d| d.check == check)
            .unwrap_or_else(|| panic!("{check} is planned"))
    }

    #[test]
    fn configurable_tools_read_the_whole_repository_from_a_scope() {
        // Biome formats YAML and Markdown, ruff checks what `include`
        // names: no extension list is complete for either. In a scope, each
        // still reads outside it: an `extends` or `extend` naming any path,
        // and the sibling packages biome's project rules resolve.
        for (check, paths) in [
            (
                "js.biome",
                &[
                    "web/.github/ci.yml",
                    "web/README.md",
                    "web/a.graphql",
                    "biome.json",
                    ".gitignore",
                    "bun.lock",
                    "config/biome-base.json",
                    "packages/ui/src/index.ts",
                ][..],
            ),
            (
                "python.format",
                &[
                    "tools/nb.ipynb",
                    "pyproject.toml",
                    ".ruff.toml",
                    "config/ruff-base.toml",
                ][..],
            ),
            (
                "python.lint",
                &[
                    "tools/nb.ipynb",
                    "ruff.toml",
                    "config/ruff-base.toml",
                    "shared/x.py",
                ][..],
            ),
        ] {
            let def = scoped(check);
            assert_ne!(def.scope, ".", "{check} is scoped");
            assert_eq!(def.inputs, Inputs::Repository, "{check}");
            for path in paths {
                assert!(
                    def.inputs.matches(&def.scope, Utf8Path::new(path)),
                    "{check} reads {path}"
                );
            }
        }
    }

    #[test]
    fn actionlint_runs_the_pinned_shellcheck_and_no_pyflakes() {
        let def = scoped("repo.actionlint");
        assert_eq!(def.tools(), ["actionlint", "shellcheck"]);
        assert_eq!(
            def.steps[0].display(),
            "actionlint -oneline -no-color -shellcheck=shellcheck -pyflakes="
        );
    }

    #[test]
    fn workflow_checks_read_every_yaml_file_and_shell_checks_their_rc_files() {
        let root = Utf8Path::new(".");
        for check in ["repo.actionlint", "repo.zizmor"] {
            let def = scoped(check);
            for path in [
                ".github/workflows/ci.yml",
                "action.yml",
                "actions/setup/action.yaml",
                ".github/actionlint.yaml",
                ".github/zizmor.yml",
            ] {
                assert!(
                    def.inputs.matches(root, Utf8Path::new(path)),
                    "{check} reads {path}"
                );
            }
        }
        for (check, rc) in [
            ("repo.shellcheck", ".shellcheckrc"),
            ("repo.shfmt", ".editorconfig"),
        ] {
            let def = scoped(check);
            assert!(
                def.inputs.matches(root, Utf8Path::new(rc)),
                "{check} reads {rc}"
            );
            assert!(
                !def.inputs.operand(root, Utf8Path::new(rc)),
                "{check} is not given {rc} as a script"
            );
            assert!(def.inputs.operand(root, Utf8Path::new("bin/x.sh")));
        }
    }

    #[test]
    fn operands_are_the_inputs_the_tool_works_on() {
        let inputs = Inputs::files(&["sh"], &[".shellcheckrc"]);
        let scope = Utf8Path::new("a");
        assert!(inputs.operand(scope, Utf8Path::new("a/x.sh")));
        assert!(!inputs.operand(scope, Utf8Path::new("a/.shellcheckrc")));
        assert!(inputs.matches(scope, Utf8Path::new(".shellcheckrc")));
        assert!(!inputs.operand(scope, Utf8Path::new(".shellcheckrc")));
        assert!(!inputs.operand(scope, Utf8Path::new("b/x.sh")));
    }

    fn fmt_def(fmt: &str) -> Option<CheckDef> {
        build(&Config::parse(&format!("version = 1\n[rust]\nfmt = {fmt}\n")).unwrap())
            .into_iter()
            .find(|d| d.check == "rust.fmt")
    }

    #[test]
    fn nightly_fmt_runs_cargo_plus_nightly_on_the_nightly_tool() {
        let def = fmt_def("\"nightly\"").unwrap();
        assert_eq!(
            def.steps[0].display(),
            "cargo +nightly fmt --all --check -- --files-with-diff"
        );
        assert_eq!(def.fix[0].display(), "cargo +nightly fmt --all");
        assert_eq!(def.tools(), ["cargo-nightly"]);
        assert_eq!(def.output, OutputFormat::Rustfmt);

        let def = fmt_def("true").unwrap();
        assert_eq!(
            def.steps[0].display(),
            "cargo fmt --all --check -- --files-with-diff"
        );
        assert_eq!(def.tools(), ["cargo"]);
        assert_eq!(def.output, OutputFormat::Rustfmt);
        assert_ne!(
            Some(def),
            fmt_def("\"nightly\""),
            "the choice is in the def"
        );

        assert_eq!(fmt_def("false"), None);
    }

    fn rust_def(check: &str, rust: &str) -> CheckDef {
        build(&Config::parse(&format!("version = 1\n[rust]\n{rust}")).unwrap())
            .into_iter()
            .find(|d| d.check == check)
            .unwrap_or_else(|| panic!("{check} is planned"))
    }

    #[test]
    fn coverage_runs_the_tests_with_the_configured_test_runner() {
        // Every form first removes what an earlier run left, and after the
        // tests writes the lcov report, then prints the summary and applies
        // the threshold last.
        let clean = "cargo llvm-cov clean --workspace --locked";
        let reports = [
            "cargo llvm-cov report --workspace --locked --failure-mode all --lcov \
             --output-path target/lcov.info",
            "cargo llvm-cov report --workspace --locked --failure-mode all \
             --fail-under-lines 80",
        ];
        let lines =
            |def: &CheckDef| -> Vec<String> { def.steps.iter().map(Step::display).collect() };

        let def = rust_def("rust.coverage", "coverage = 80\n");
        assert_eq!(
            lines(&def),
            [
                clean,
                "cargo llvm-cov nextest --no-report --workspace --no-tests=pass --locked \
                 --all-features",
                reports[0],
                reports[1],
            ]
        );
        assert_eq!(def.steps[1].with, ["cargo-nextest"]);
        assert_eq!(def.tools(), ["cargo-llvm-cov", "cargo-nextest"]);

        for test in ["cargo", "none"] {
            let def = rust_def(
                "rust.coverage",
                &format!("test = \"{test}\"\ncoverage = 80\nfeatures = \"default\"\n"),
            );
            assert_eq!(
                lines(&def),
                [
                    clean,
                    "cargo llvm-cov --no-report --workspace --locked",
                    reports[0],
                    reports[1],
                ],
                "{test}"
            );
            assert_eq!(def.tools(), ["cargo-llvm-cov"], "{test}");
        }
    }

    #[test]
    fn coverage_measures_the_configured_packages_and_files() {
        for (runner, test) in [
            ("nextest", "nextest --no-report PACKAGES --no-tests=pass"),
            ("cargo", "--no-report PACKAGES"),
        ] {
            let steps = |keys: &str| -> Vec<String> {
                let rust = format!("test = \"{runner}\"\n[rust.coverage]\nlines = 80\n{keys}");
                let def = rust_def("rust.coverage", &rust);
                def.steps.iter().map(Step::display).collect()
            };
            let expected = |packages: &str, ignored: &str| {
                let test = test.replace("PACKAGES", packages);
                let report = format!(
                    "cargo llvm-cov report {packages} --locked --failure-mode all{ignored}"
                );
                [
                    "cargo llvm-cov clean --workspace --locked".to_owned(),
                    format!("cargo llvm-cov {test} --locked --all-features"),
                    format!("{report} --lcov --output-path target/lcov.info"),
                    format!("{report} --fail-under-lines 80"),
                ]
            };
            let packages = "packages = [\"a\", \"b\"]\n";
            let ignored = "ignore-filename-regex = \"/vendor/\"\n";
            let flag = " --ignore-filename-regex /vendor/";
            assert_eq!(steps(""), expected("--workspace", ""));
            assert_eq!(steps(packages), expected("-p a -p b", ""));
            assert_eq!(steps(ignored), expected("--workspace", flag));
            assert_eq!(
                steps(&format!("{packages}{ignored}")),
                expected("-p a -p b", flag)
            );
        }
        // The table with a threshold alone is the number.
        assert_eq!(
            rust_def("rust.coverage", "coverage = { lines = 80 }\n"),
            rust_def("rust.coverage", "coverage = 80\n")
        );
    }

    #[test]
    fn coverage_uses_the_feature_set_the_tests_use() {
        for (features, flag) in [("all", Some("--all-features")), ("default", None)] {
            for test in ["nextest", "cargo"] {
                let rust = format!("test = \"{test}\"\nfeatures = \"{features}\"\ncoverage = 80\n");
                let flags = |check: &str, step: usize| -> bool {
                    rust_def(check, &rust).steps[step]
                        .display()
                        .split(' ')
                        .any(|a| Some(a) == flag)
                };
                assert_eq!(flags("rust.test", 0), flag.is_some(), "{test} {features}");
                assert_eq!(
                    flags("rust.coverage", 1),
                    flag.is_some(),
                    "{test} {features}"
                );
            }
        }
    }

    #[test]
    fn powerset_resolves_dev_dependencies_and_builds_no_test_targets() {
        let line = rust_def("rust.powerset", "powerset = true\n").steps[0].display();
        assert_eq!(
            line,
            "cargo hack check --feature-powerset --workspace --message-format=json --locked"
        );
    }

    #[test]
    fn each_feature_replaces_the_powerset_in_the_same_check() {
        let line = |value: &str| {
            let def = rust_def("rust.powerset", &format!("powerset = {value}\n"));
            assert_eq!(def.steps.len(), 1);
            def.steps[0].display()
        };
        assert_eq!(
            line("\"each-feature\""),
            line("true").replace("--feature-powerset", "--each-feature")
        );
        let defs = build(&Config::parse("version = 1\n[rust]\npowerset = false\n").unwrap());
        assert!(defs.iter().all(|d| d.check != "rust.powerset"));
    }
}
