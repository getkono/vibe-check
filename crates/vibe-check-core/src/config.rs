//! `vibe-check.toml`: the one configuration file.
//!
//! # Strictness
//!
//! Every type here is `deny_unknown_fields`. Configuration is read from the
//! pull request's own head, which makes it adversarial input: a misspelt key
//! that was silently ignored would weaken a gate while the diff still looked
//! right. An unknown key is a hard error that names the key.
//!
//! # Choices, not commands
//!
//! A repository picks each check from an enumerated set of options (`test =
//! "nextest"`), never by writing a command line, and never by naming a tool
//! version: versions come from the tool map compiled into vibe-check, and a
//! pin in the repository's own mise configuration wins over it.

use std::collections::BTreeSet;

use camino::{Utf8Component, Utf8Path, Utf8PathBuf};
use jiff::civil::Date;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};

use crate::ecosystem::Ecosystem;
use crate::trigger::valid_glob;

/// The file name vibe-check reads, at the repository root.
pub const FILE_NAME: &str = "vibe-check.toml";

/// The only configuration format version this build reads.
pub const VERSION: u32 = 1;

/// The variable cargo reads compiler flags from ahead of `RUSTFLAGS`,
/// separated by `0x1f`.
pub const ENCODED_RUSTFLAGS: &str = "CARGO_ENCODED_RUSTFLAGS";

/// The whole configuration file.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
#[schemars(title = "vibe-check.toml")]
pub struct Config {
    /// Configuration format version. Must be `1`.
    pub version: u32,
    /// Rust checks. Required when a `Cargo.toml` is tracked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rust: Option<RustConfig>,
    /// JavaScript/TypeScript checks. Required when a `package.json` is tracked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub js: Option<JsConfig>,
    /// Python checks. Required when a `pyproject.toml` is tracked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub python: Option<PythonConfig>,
    /// Go checks. Required when a `go.mod` is tracked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go: Option<GoConfig>,
    /// Repository-wide checks. Defaults apply when the section is absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<RepoConfig>,
    /// Ecosystems that are detected but deliberately not checked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignore: Vec<Ecosystem>,
    /// Paths (repository-relative directory prefixes) whose manifests do not
    /// mark an ecosystem: fixtures, examples, generated trees.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<String>")]
    pub ignore_paths: Vec<Utf8PathBuf>,
    /// Per-check baseline overrides: `true` makes findings already present on
    /// the merge base non-blocking, `false` turns a default-on baseline off.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub baseline: std::collections::BTreeMap<String, bool>,
    /// Time-limited waivers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waive: Vec<Waiver>,
    /// Host environment variables passed through to checks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<EnvConfig>,
    /// What the GitHub Action saves for later runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheConfig>,
    /// Per-check globs that replace the files `run --changed` runs the check
    /// for. A local convenience: CI refuses `--changed`.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub trigger: std::collections::BTreeMap<String, Vec<String>>,
}

/// `[cache]`: what the GitHub Action saves for later runs. It never changes
/// which checks run or what they report.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct CacheConfig {
    /// Which runs may save the dependency cache.
    #[serde(default)]
    pub save_dependencies: SaveDependencies,
}

/// Which runs may save the dependency cache.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum SaveDependencies {
    /// A run on any ref.
    #[default]
    Always,
    /// Only a run on the repository's default branch, whose entries every
    /// pull request can restore.
    DefaultBranch,
}

/// `[env]`: host variables a check may see, beyond the fixed allowlist.
///
/// A check runs with an allowlist of the caller's environment, so a build
/// that needs `PKG_CONFIG_PATH` or `FFMPEG_DIR` from the job names it here.
/// Only names are configured, never values: the value comes from the host
/// running vibe-check, and is part of the result-cache key (hashed). The file
/// is read from the pull request's own head, and a check runs that pull
/// request's code, so the list is narrowed twice:
///
/// - A name vibe-check sets or relies on itself ([`env_reserved`]) is refused
///   outright: passing it could not add anything and could override the
///   isolation every check depends on (`MISE_*`, `GIT_CONFIG_*`, `PATH`), or
///   hand the check a channel into the CI job (`GITHUB_OUTPUT`).
/// - A name that looks like it holds a credential ([`env_looks_secret`]) is
///   refused in `pass`, and accepted only in `pass-secrets`, which says so on
///   purpose. Adding either is reported as weakening against the merge base.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct EnvConfig {
    /// Variable names passed through from the host when set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pass: Vec<String>,
    /// Variable names that look like credentials, passed through anyway.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pass_secrets: Vec<String>,
}

impl EnvConfig {
    /// Every name passed through, from both lists, sorted and deduplicated.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        let set: std::collections::BTreeSet<&String> =
            self.pass.iter().chain(&self.pass_secrets).collect();
        set.into_iter().cloned().collect()
    }
}

/// Variables vibe-check sets for a check or reads itself, which `[env]` may
/// not name: the inherited allowlist (`PATH`, `HOME`, `CI`, build flags and
/// cache locations), and the values every check is given (locale, colour).
/// The runner's tests hold this in step with what it actually inherits and
/// sets.
pub const ENV_RESERVED: &[&str] = &[
    "APPDATA",
    "BUN_INSTALL",
    "CARGO_HOME",
    "CARGO_TARGET_DIR",
    "CARGO_TERM_COLOR",
    "CI",
    "COMSPEC",
    "GOCACHE",
    "GOFLAGS",
    "GOMODCACHE",
    "GOPATH",
    "GOPRIVATE",
    "GOPROXY",
    "GOTOOLCHAIN",
    "HOME",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "LC_ALL",
    "LOCALAPPDATA",
    "LOGNAME",
    "NO_COLOR",
    "NO_PROXY",
    "NPM_CONFIG_CACHE",
    "PATH",
    "PATHEXT",
    "PNPM_HOME",
    "RUSTFLAGS",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "SSL_CERT_DIR",
    "SSL_CERT_FILE",
    "SYSTEMROOT",
    "TEMP",
    "TMP",
    "TMPDIR",
    "USER",
    "USERPROFILE",
    "UV_CACHE_DIR",
    "UV_PYTHON",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
    "XDG_STATE_HOME",
];

/// Prefixes `[env]` may not name: mise's configuration and the isolation
/// vibe-check gives it, git's injected configuration, the CI job's own
/// channels and credentials (`GITHUB_OUTPUT`, `ACTIONS_RUNTIME_TOKEN`), and
/// vibe-check's own.
pub const ENV_RESERVED_PREFIXES: &[&str] = &[
    "ACTIONS_",
    "GITHUB_",
    "GIT_CONFIG",
    "MISE_",
    "RUNNER_",
    "VIBE_CHECK_",
];

/// Name fragments that mark a variable as a likely credential, matched
/// anywhere in the name without regard to case.
pub const ENV_SECRET_MARKERS: &[&str] = &[
    "AUTH",
    "COOKIE",
    "CREDENTIAL",
    "DATABASE_URL",
    "KEY",
    "PASSWD",
    "PASSWORD",
    "PRIVATE",
    "SECRET",
    "SESSION",
    "TOKEN",
    "WEBHOOK",
];

/// Short words that mark a variable as a likely credential only as a whole
/// `_`-separated segment after the first (`GH_PAT`, `DB_PASS`, `SENTRY_DSN`),
/// so `PATH`, `COMPASS` and the shell's own `PWD` are not caught. Matched
/// without regard to case.
pub const ENV_SECRET_SEGMENTS: &[&str] = &["CREDS", "DSN", "PASS", "PAT", "PWD"];

/// Whether `[env]` may not name `name`, because vibe-check sets or relies on
/// it. Compared without regard to case: Windows variable names are.
#[must_use]
pub fn env_reserved(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    ENV_RESERVED.contains(&upper.as_str())
        || ENV_RESERVED_PREFIXES.iter().any(|p| upper.starts_with(p))
}

/// Whether `name` looks like it holds a credential or reaches a signing
/// agent (`SSH_AUTH_SOCK`, `GNUPGHOME`, `GPG_TTY`).
#[must_use]
pub fn env_looks_secret(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    ENV_SECRET_MARKERS.iter().any(|m| upper.contains(m))
        || upper
            .split('_')
            .skip(1)
            .any(|segment| ENV_SECRET_SEGMENTS.contains(&segment))
        || upper.starts_with("GPG")
        || upper.starts_with("GNUPG")
        || upper.starts_with("SSH_")
}

/// A directory that is checked as its own unit, for monorepos.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Scope {
    /// Repository-relative directory.
    #[schemars(with = "String")]
    pub path: Utf8PathBuf,
}

/// Which Rust test runner to use.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RustTest {
    /// `cargo nextest run`, plus `cargo test --doc` for doctests.
    #[default]
    Nextest,
    /// `cargo test`.
    Cargo,
    /// No tests.
    None,
}

/// A check a `[[rust.leg]]` can run.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum LegCheck {
    /// The tests, with the runner `rust.test` names: `rust.test#NAME`.
    Test,
    /// Clippy with warnings denied: `rust.clippy#NAME`.
    Clippy,
    /// The benches, built and linked but never run (`cargo bench --no-run`):
    /// `rust.bench-build#NAME`.
    BenchBuild,
}

/// A feature set for chosen packages, checked on top of what `rust.features`
/// covers: a feature that must be tested but never be on by default, or the
/// packages without their default features.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct RustLeg {
    /// The leg's name. Its checks' ids are `rust.test#NAME`,
    /// `rust.clippy#NAME` and `rust.bench-build#NAME`.
    pub name: String,
    /// The workspace members it covers, by package name. One alone where
    /// `default-features` is `false`.
    pub packages: Vec<String>,
    /// Whether the packages' default features stay on. `false` passes
    /// `--no-default-features`, and then `features` may be empty.
    #[serde(default = "yes")]
    pub default_features: bool,
    /// The features it turns on, besides the default ones unless
    /// `default-features` is `false`; each must be declared by one of
    /// `packages`.
    pub features: Vec<String>,
    /// What it runs.
    pub checks: Vec<LegCheck>,
    /// The `[[rust.scope]]` path its packages are in. Required when there is
    /// more than one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub scope: Option<Utf8PathBuf>,
}

/// Which feature set Rust checks build with.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Features {
    /// `--all-features`.
    #[default]
    All,
    /// The default feature set.
    Default,
}

/// Whether, and on which toolchain, `rust.fmt` runs: `true`, `false` or
/// `"nightly"`.
///
/// The two booleans keep the key's original meaning, so a file written
/// before `"nightly"` existed still parses. `"nightly"` is for a
/// `rustfmt.toml` that sets nightly-only options: on any other toolchain
/// rustfmt ignores them with a warning, and the check is an error rather than
/// a pass over less than the repository configured.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum RustFmt {
    /// `true`: `cargo fmt` on the toolchain the scope's toolchain file names.
    #[default]
    Toolchain,
    /// `"nightly"`: `cargo +nightly fmt`, on rustup's nightly toolchain.
    Nightly,
    /// `false`: no format check.
    Off,
}

impl RustFmt {
    /// Whether the check runs at all.
    #[must_use]
    pub const fn enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

impl Serialize for RustFmt {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Toolchain => serializer.serialize_bool(true),
            Self::Off => serializer.serialize_bool(false),
            Self::Nightly => serializer.serialize_str("nightly"),
        }
    }
}

impl<'de> Deserialize<'de> for RustFmt {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = RustFmt;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("true, false or \"nightly\"")
            }

            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<RustFmt, E> {
                Ok(if v { RustFmt::Toolchain } else { RustFmt::Off })
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<RustFmt, E> {
                match v {
                    "nightly" => Ok(RustFmt::Nightly),
                    other => Err(E::invalid_value(serde::de::Unexpected::Str(other), &self)),
                }
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

impl JsonSchema for RustFmt {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "RustFmt".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "description": "Whether, and on which toolchain, `rust.fmt` runs.",
            "anyOf": [
                {
                    "type": "boolean",
                    "description": "`true`: `cargo fmt --check` on the scope's toolchain; `false`: no format check."
                },
                {
                    "type": "string",
                    "enum": ["nightly"],
                    "description": "`cargo +nightly fmt --check`, for nightly-only rustfmt options."
                }
            ]
        })
    }
}

/// Which resolutions `rust.msrv` builds at the declared `rust-version`:
/// `false`, `"locked"`, `"fresh"` or `"both"`.
///
/// The committed `Cargo.lock` is what this repository builds; a downstream
/// user of a published library builds a fresh resolution instead, and one
/// building says nothing about the other. `true` is kept as `"locked"`, the
/// key's meaning before the other modes existed.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Msrv {
    /// `false`: no MSRV check.
    #[default]
    Off,
    /// `"locked"` (or `true`): `rust.msrv`, against the committed lockfile.
    Locked,
    /// `"fresh"`: `rust.msrv-fresh`, against a lockfile generated in a
    /// throwaway copy of the tree.
    Fresh,
    /// `"both"`: `rust.msrv` and `rust.msrv-fresh`.
    Both,
}

impl Msrv {
    /// Whether `rust.msrv` (the committed lockfile) runs.
    #[must_use]
    pub const fn locked(self) -> bool {
        matches!(self, Self::Locked | Self::Both)
    }

    /// Whether `rust.msrv-fresh` (a fresh resolution) runs.
    #[must_use]
    pub const fn fresh(self) -> bool {
        matches!(self, Self::Fresh | Self::Both)
    }
}

impl Serialize for Msrv {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Off => serializer.serialize_bool(false),
            Self::Locked => serializer.serialize_str("locked"),
            Self::Fresh => serializer.serialize_str("fresh"),
            Self::Both => serializer.serialize_str("both"),
        }
    }
}

impl<'de> Deserialize<'de> for Msrv {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = Msrv;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("false, \"locked\", \"fresh\" or \"both\"")
            }

            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Msrv, E> {
                Ok(if v { Msrv::Locked } else { Msrv::Off })
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Msrv, E> {
                match v {
                    "locked" => Ok(Msrv::Locked),
                    "fresh" => Ok(Msrv::Fresh),
                    "both" => Ok(Msrv::Both),
                    other => Err(E::invalid_value(serde::de::Unexpected::Str(other), &self)),
                }
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

impl JsonSchema for Msrv {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Msrv".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "description": "Which resolutions `rust.msrv` builds at the declared rust-version.",
            "anyOf": [
                {
                    "type": "boolean",
                    "description": "`false`: no MSRV check; `true`: the same as `\"locked\"`."
                },
                {
                    "type": "string",
                    "enum": ["locked", "fresh", "both"],
                    "description": "`\"locked\"`: against the committed `Cargo.lock` (`rust.msrv`); `\"fresh\"`: against a freshly generated, MSRV-aware lockfile in a throwaway copy (`rust.msrv-fresh`); `\"both\"`: both checks."
                }
            ]
        })
    }
}

/// Which feature combinations `rust.powerset` builds: `true`, `false` or
/// `"each-feature"`.
///
/// The number of combinations doubles with every feature, so a crate with
/// many can ask for each one alone instead. The two booleans keep the key's
/// original meaning.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Powerset {
    /// `false`: no check.
    #[default]
    Off,
    /// `true`: every combination (`cargo hack --feature-powerset`).
    Full,
    /// `"each-feature"`: no features, each feature alone, and all of them
    /// (`cargo hack --each-feature`).
    EachFeature,
}

impl Serialize for Powerset {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Off => serializer.serialize_bool(false),
            Self::Full => serializer.serialize_bool(true),
            Self::EachFeature => serializer.serialize_str("each-feature"),
        }
    }
}

impl<'de> Deserialize<'de> for Powerset {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = Powerset;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("true, false or \"each-feature\"")
            }

            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Powerset, E> {
                Ok(if v { Powerset::Full } else { Powerset::Off })
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Powerset, E> {
                match v {
                    "each-feature" => Ok(Powerset::EachFeature),
                    other => Err(E::invalid_value(serde::de::Unexpected::Str(other), &self)),
                }
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

impl JsonSchema for Powerset {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Powerset".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "description": "Which feature combinations `rust.powerset` builds.",
            "anyOf": [
                {
                    "type": "boolean",
                    "description": "`true`: every combination; `false`: no check."
                },
                {
                    "type": "string",
                    "enum": ["each-feature"],
                    "description": "`\"each-feature\"`: no features, each feature alone, and all of them."
                }
            ]
        })
    }
}

/// `rust.coverage`: the threshold, and what it is measured over. A bare
/// number is `lines` over the whole workspace.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct RustCoverage {
    /// Minimum line coverage percentage.
    #[schemars(range(max = 100))]
    pub lines: u8,
    /// The workspace members whose tests run and whose files are measured, by
    /// package name. Default: every member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packages: Option<Vec<String>>,
    /// Files left out: each whose path this POSIX extended regular expression
    /// matches anywhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_filename_regex: Option<String>,
}

/// `rust.coverage` as a number or a table.
fn coverage<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<RustCoverage>, D::Error> {
    struct Visitor;
    impl<'de> serde::de::Visitor<'de> for Visitor {
        type Value = RustCoverage;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a percentage, or a table with `lines`")
        }

        fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<RustCoverage, E> {
            let lines = u8::try_from(v)
                .map_err(|_| E::invalid_value(serde::de::Unexpected::Signed(v), &self))?;
            Ok(RustCoverage {
                lines,
                ..RustCoverage::default()
            })
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<RustCoverage, A::Error> {
            RustCoverage::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }
    deserializer.deserialize_any(Visitor).map(Some)
}

fn coverage_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    let table = generator.subschema_for::<RustCoverage>();
    schemars::json_schema!({
        "description": "Opt-in: minimum line coverage percentage (`cargo llvm-cov`), alone or with what it is measured over.",
        "anyOf": [
            {
                "type": "integer",
                "minimum": 0,
                "maximum": 100,
                "description": "The minimum percentage, over every file of every workspace member."
            },
            table
        ]
    })
}

/// What runs `cargo check` for a target of `rust.targets`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum TargetTool {
    /// The scope's own cargo. A build script that compiles C needs a C
    /// toolchain for the target on this machine.
    #[default]
    Cargo,
    /// [cross](https://github.com/cross-rs/cross), in a container that has
    /// that C toolchain.
    Cross,
}

/// A target of `rust.targets`. A bare triple is one checked with cargo.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct RustTarget {
    /// The target triple. The check's id is `rust.targets#TRIPLE`.
    pub triple: String,
    /// What checks it.
    #[serde(default)]
    pub tool: TargetTool,
}

/// `rust.targets`, each entry a triple or a table.
fn targets<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<RustTarget>>, D::Error> {
    struct Entry(RustTarget);
    impl<'de> Deserialize<'de> for Entry {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            deserializer.deserialize_any(Visitor).map(Entry)
        }
    }
    struct Visitor;
    impl<'de> serde::de::Visitor<'de> for Visitor {
        type Value = RustTarget;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a target triple, or a table with `triple`")
        }

        fn visit_str<E: serde::de::Error>(self, triple: &str) -> Result<RustTarget, E> {
            Ok(RustTarget {
                triple: triple.to_owned(),
                tool: TargetTool::default(),
            })
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<RustTarget, A::Error> {
            RustTarget::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }
    let entries = Vec::<Entry>::deserialize(deserializer)?;
    Ok(Some(entries.into_iter().map(|Entry(t)| t).collect()))
}

fn targets_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    let table = generator.subschema_for::<RustTarget>();
    schemars::json_schema!({
        "description": "Opt-in: other target triples to check the workspace for, each a triple or a table.",
        "type": "array",
        "minItems": 1,
        "items": {
            "anyOf": [
                { "type": "string", "description": "A target triple, checked with cargo." },
                table
            ]
        }
    })
}

/// The triples `rust.targets` accepts: those rustup has a standard library
/// for, as `rustup target list` prints them for Rust 1.85, 1.88, 1.94, 1.101 and
/// the nightly after it. A name that is not one is a mistake in the file, and
/// is refused before anything runs. A toolchain that lacks one of these cannot
/// install it, which is an error.
const TRIPLES: &str = "\
    aarch64-apple-darwin aarch64-apple-ios aarch64-apple-ios-macabi aarch64-apple-ios-sim \
    aarch64-apple-tvos aarch64-apple-tvos-sim aarch64-apple-visionos \
    aarch64-apple-visionos-sim aarch64-apple-watchos aarch64-apple-watchos-sim \
    aarch64-linux-android aarch64-pc-windows-gnullvm aarch64-pc-windows-msvc \
    aarch64-unknown-freebsd aarch64-unknown-fuchsia aarch64-unknown-linux-gnu \
    aarch64-unknown-linux-musl aarch64-unknown-linux-ohos aarch64-unknown-none \
    aarch64-unknown-none-softfloat aarch64-unknown-uefi arm64ec-pc-windows-msvc \
    armebv7r-none-eabi armebv7r-none-eabihf arm-linux-androideabi arm-unknown-linux-gnueabi \
    arm-unknown-linux-gnueabihf arm-unknown-linux-musleabi arm-unknown-linux-musleabihf \
    armv5te-unknown-linux-gnueabi armv5te-unknown-linux-musleabi armv7a-none-eabi \
    armv7a-none-eabihf armv7-linux-androideabi armv7r-none-eabi armv7r-none-eabihf \
    armv7-unknown-linux-gnueabi armv7-unknown-linux-gnueabihf armv7-unknown-linux-musleabi \
    armv7-unknown-linux-musleabihf armv7-unknown-linux-ohos armv8r-none-eabihf \
    i586-pc-windows-msvc i586-unknown-linux-gnu i586-unknown-linux-musl i686-linux-android \
    i686-pc-windows-gnu i686-pc-windows-gnullvm i686-pc-windows-msvc i686-unknown-freebsd \
    i686-unknown-linux-gnu i686-unknown-linux-musl i686-unknown-uefi \
    loongarch32-unknown-none loongarch32-unknown-none-softfloat \
    loongarch64-unknown-linux-gnu loongarch64-unknown-linux-musl loongarch64-unknown-none \
    loongarch64-unknown-none-softfloat nvptx64-nvidia-cuda powerpc64le-unknown-linux-gnu \
    powerpc64le-unknown-linux-musl powerpc64-unknown-linux-gnu powerpc64-unknown-linux-musl \
    powerpc-unknown-linux-gnu riscv32imac-unknown-none-elf riscv32imafc-unknown-none-elf \
    riscv32imc-unknown-none-elf riscv32im-unknown-none-elf riscv32i-unknown-none-elf \
    riscv64a23-unknown-linux-gnu riscv64gc-unknown-linux-gnu riscv64gc-unknown-linux-musl \
    riscv64gc-unknown-none-elf riscv64imac-unknown-none-elf s390x-unknown-linux-gnu \
    sparc64-unknown-linux-gnu sparcv9-sun-solaris thumbv6m-none-eabi thumbv7a-none-eabi \
    thumbv7a-none-eabihf thumbv7em-none-eabi thumbv7em-none-eabihf thumbv7m-none-eabi \
    thumbv7neon-linux-androideabi thumbv7neon-unknown-linux-gnueabihf thumbv7r-none-eabi \
    thumbv7r-none-eabihf thumbv8m.base-none-eabi thumbv8m.main-none-eabi \
    thumbv8m.main-none-eabihf thumbv8r-none-eabihf wasm32-unknown-emscripten \
    wasm32-unknown-unknown wasm32v1-none wasm32-wasip1 wasm32-wasip1-threads wasm32-wasip2 \
    wasm32-wasip3 x86_64-apple-darwin x86_64-apple-ios x86_64-apple-ios-macabi \
    x86_64-fortanix-unknown-sgx x86_64-linux-android x86_64-pc-solaris x86_64-pc-windows-gnu \
    x86_64-pc-windows-gnullvm x86_64-pc-windows-msvc x86_64-unknown-freebsd \
    x86_64-unknown-fuchsia x86_64-unknown-illumos x86_64-unknown-linux-gnu \
    x86_64-unknown-linux-gnuasan x86_64-unknown-linux-gnumsan x86_64-unknown-linux-gnutsan \
    x86_64-unknown-linux-gnux32 x86_64-unknown-linux-musl x86_64-unknown-linux-ohos \
    x86_64-unknown-netbsd x86_64-unknown-none x86_64-unknown-redox x86_64-unknown-uefi";

/// Why llvm-cov could not be trusted to apply `pattern`, if so.
///
/// It takes a POSIX extended regular expression, and cargo-llvm-cov joins the
/// pattern to its own exclusions (dependencies, `tests/`) in one expression.
/// Where that does not compile, llvm-cov says nothing and leaves out no file
/// at all, so files that are covered by being test code count, and the check
/// can pass where it would have failed. What this accepts is a subset, without
/// what the implementations differ over: `{}`, an escaped letter or digit,
/// and anything other than printable ASCII.
fn regex_problem(pattern: &str) -> Option<&'static str> {
    #[derive(PartialEq)]
    enum Last {
        /// The start of the pattern, a group or an alternative.
        Nothing,
        /// Something a repetition can follow.
        Atom,
        /// `^`, `$` or a repetition, which none can.
        Other,
    }
    if !pattern.chars().all(|c| c.is_ascii_graphic() || c == ' ') {
        return Some("holds a character other than printable ASCII; `.*` can stand for it");
    }
    let mut last = Last::Nothing;
    let mut groups = 0_usize;
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        last = match c {
            '\\' if chars.next().is_some_and(|e| e.is_ascii_punctuation()) => Last::Atom,
            '\\' => return Some("has a `\\` before something other than punctuation"),
            '[' => {
                let mut set = String::new();
                loop {
                    match chars.next() {
                        Some(']') => break,
                        Some(c) => set.push(c),
                        None => return Some("has a `[` that is not closed"),
                    }
                }
                if !bracket_is_plain(set.strip_prefix('^').unwrap_or(&set)) {
                    return Some(
                        "has a `[...]` that is empty, holds `[` or `\\`, or has a range that is \
                         out of order or starts with `-`",
                    );
                }
                Last::Atom
            }
            '(' => {
                groups += 1;
                Last::Nothing
            }
            ')' | '|' if last == Last::Nothing => {
                return Some("has an empty group or alternative");
            }
            ')' if groups == 0 => return Some("has a `)` that closes nothing"),
            ')' => {
                groups -= 1;
                Last::Atom
            }
            '|' => Last::Nothing,
            '*' | '+' | '?' if last != Last::Atom => {
                return Some("has a `*`, `+` or `?` with nothing before it to repeat");
            }
            '{' => return Some("has a `{`; write a repetition out, or the character as `\\{`"),
            '*' | '+' | '?' | '^' | '$' => Last::Other,
            _ => Last::Atom,
        };
    }
    if groups > 0 {
        Some("has a `(` that is not closed")
    } else if last == Last::Nothing {
        Some("is empty, or ends in an empty alternative")
    } else {
        None
    }
}

/// Whether `set`, the inside of a `[...]`, holds only characters and ranges.
///
/// A `-` is itself only first or last, and never starts a range: llvm-cov takes
/// a leading one as a character, then refuses the second `-` of `[--a]`.
fn bracket_is_plain(set: &str) -> bool {
    let set: Vec<char> = set.chars().collect();
    let mut at = 0;
    while let Some(&c) = set.get(at) {
        let between = at > 0 && at + 1 < set.len();
        if matches!(c, '[' | '\\') || (c == '-' && between) {
            return false;
        }
        at += match set.get(at + 1..at + 3) {
            Some(&['-', end]) if c == '-' || end < c || matches!(end, '[' | '\\') => {
                return false;
            }
            Some(&['-', _]) => 3,
            _ => 1,
        };
    }
    !set.is_empty()
}

/// `[rust.msrv-test]`: tests at the declared `rust-version`, a stronger promise
/// than `rust.msrv`, which builds what a crate's users build and no test.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct MsrvTest {
    /// The features on at each package's `rust-version`, besides the default
    /// ones. Default: what `rust.features` turns on, without those a
    /// `toolchain` has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub features: Option<Vec<String>>,
    /// Features that need a newer toolchain, and that toolchain.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub toolchain: Vec<MsrvToolchain>,
}

/// `[[rust.msrv-test.toolchain]]`: features with a floor of their own.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct MsrvToolchain {
    /// The Rust version they need, such as `"1.88"` or `"1.88.0"`. The check's
    /// id is `rust.msrv-test#VERSION`.
    pub version: String,
    /// The features turned on there, besides the default ones, and nowhere at
    /// the `rust-version`.
    pub features: Vec<String>,
}

impl MsrvToolchain {
    /// The numbers of the version, to order it by; `None` where it is not two
    /// or three plain numbers. A name such as `stable` moves, so a cached pass
    /// or a waiver could not say what it was for.
    fn numbers(&self) -> Option<Vec<u64>> {
        let number = |part: &str| part.parse().ok().filter(|n: &u64| n.to_string() == part);
        let numbers: Option<Vec<u64>> = self.version.split('.').map(number).collect();
        numbers.filter(|n| matches!(n.len(), 2 | 3))
    }
}

impl MsrvTest {
    /// Every feature a `toolchain` has.
    #[must_use]
    pub fn assigned(&self) -> Vec<String> {
        let lists = self.toolchain.iter().map(|t| t.features.as_slice());
        lists.collect::<Vec<_>>().concat()
    }

    /// The features of the toolchains newer than `than`.
    #[must_use]
    pub fn assigned_after(&self, than: &MsrvToolchain) -> Vec<String> {
        let newer = self
            .toolchain
            .iter()
            .filter(|t| t.numbers() > than.numbers());
        let lists = newer.map(|t| t.features.as_slice());
        lists.collect::<Vec<_>>().concat()
    }
}

/// `[rust]`.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct RustConfig {
    /// `cargo fmt --check`: `true`, `false`, or `"nightly"` for
    /// `cargo +nightly fmt --check`.
    #[serde(default)]
    pub fmt: RustFmt,
    /// `cargo clippy -D warnings`.
    #[serde(default = "yes")]
    pub clippy: bool,
    /// Test runner.
    #[serde(default)]
    pub test: RustTest,
    /// Feature set for clippy, tests and docs.
    #[serde(default)]
    pub features: Features,
    /// `cargo doc` with warnings denied.
    #[serde(default = "yes")]
    pub docs: bool,
    /// `cargo deny check bans licenses sources`.
    #[serde(default = "yes")]
    pub deny: bool,
    /// `cargo deny check advisories` (baseline-aware by default).
    #[serde(default = "yes")]
    pub advisories: bool,
    /// Opt-in: build at the declared `rust-version`, against the committed
    /// lockfile, a fresh MSRV-aware resolution, or both.
    #[serde(default)]
    pub msrv: Msrv,
    /// Opt-in: tests at the declared `rust-version`, and at newer toolchains
    /// for the features that need one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msrv_test: Option<MsrvTest>,
    /// Opt-in: `cargo semver-checks` against the merge base.
    #[serde(default)]
    pub semver: bool,
    /// Opt-in: `cargo hack` builds of every feature combination, or of each
    /// feature alone.
    #[serde(default)]
    pub powerset: Powerset,
    /// Opt-in: minimum line coverage percentage (`cargo llvm-cov`), alone or
    /// with what it is measured over.
    #[serde(
        default,
        deserialize_with = "coverage",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "coverage_schema")]
    pub coverage: Option<RustCoverage>,
    /// Opt-in: `cargo mutants` over the lines changed since the merge base.
    #[serde(default)]
    pub mutants: bool,
    /// Opt-in: other target triples to check the workspace for, each a triple
    /// or a table.
    #[serde(
        default,
        deserialize_with = "targets",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "targets_schema")]
    pub targets: Option<Vec<RustTarget>>,
    /// Opt-in: unused dependency detection.
    #[serde(default)]
    pub unused_deps: bool,
    /// Compiler flags, one argument per entry: the `RUSTFLAGS` of every Rust
    /// check, in every scope, and of each `[[repo.command]]` in the `cargo`
    /// group. Replaces the caller's `RUSTFLAGS`; an empty list means none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rustflags: Option<Vec<String>>,
    /// Names a test must not leave in its temporary directory, as patterns
    /// (`*` any text, `?` one character): the checks that run tests fail
    /// on a top-level entry one matches, after their tests passed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub test_leaks: Vec<String>,
    /// Extra feature legs, each running its own checks over chosen packages.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leg: Vec<RustLeg>,
    /// Directories checked as separate workspaces. Default: the root.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scope: Vec<Scope>,
}

/// Whether `name` matches `pattern`, an entry of `rust.test-leaks`: `*` is any
/// text, the empty one included, `?` is one character, and anything else is
/// itself.
#[must_use]
pub fn leak_matches(pattern: &str, name: &str) -> bool {
    wildcard(pattern, name, |p, n| p == '?' || p == n)
}

/// Whether `pattern` matches every name `other`, a pattern too, matches.
/// `true` is certain; `false` also covers the odd pair this cannot tell, such
/// as `*?` against `?*`.
#[must_use]
pub fn leak_covers(pattern: &str, other: &str) -> bool {
    // A `*` of `other` stands for any text, so only a `*` can take it.
    wildcard(pattern, other, |p, o| o != '*' && (p == '?' || p == o))
}

/// [`leak_matches`] with `one` deciding whether a pattern character other
/// than `*` stands for a character of `text`.
fn wildcard(pattern: &str, text: &str, one: impl Fn(char, char) -> bool) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    // The last `*` passed and where its text ends so far. Only that one ever
    // needs to take more, so this never backtracks further.
    let mut star = None;
    while t < text.len() {
        if pattern.get(p) == Some(&'*') {
            star = Some((p, t));
            p += 1;
        } else if pattern.get(p).is_some_and(|&c| one(c, text[t])) {
            p += 1;
            t += 1;
        } else if let Some((at, end)) = star {
            star = Some((at, end + 1));
            p = at + 1;
            t = end + 1;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

impl RustConfig {
    /// The legs that run in `scope`, one of this section's scope paths. One
    /// that names no scope is in the only one there is, which validation
    /// makes sure of.
    pub fn legs_in(&self, scope: &Utf8Path) -> impl Iterator<Item = &RustLeg> {
        self.leg.iter().filter(move |leg| {
            leg.scope
                .as_deref()
                .is_none_or(|s| path_components(s) == path_components(scope))
        })
    }

    /// The scopes listed, each spelling of a path once.
    fn listed_scopes(&self) -> BTreeSet<Vec<Utf8Component<'_>>> {
        let paths = self.scope.iter().map(|s| path_components(&s.path));
        paths.collect()
    }

    fn validate_coverage(&self) -> Result<(), ConfigError> {
        let Some(coverage) = &self.coverage else {
            return Ok(());
        };
        let why = if coverage.lines > 100 {
            format!("is {}, which is not a percentage", coverage.lines)
        } else if coverage.packages.as_ref().is_some_and(Vec::is_empty) {
            "has an empty `packages`; leave it out to measure every member".to_owned()
        } else if coverage.packages.is_some() && self.listed_scopes().len() > 1 {
            "has `packages`, which cannot say which rust.scope they are in, and there is more \
             than one"
                .to_owned()
        } else if let Some(pattern) = &coverage.ignore_filename_regex
            && let Some(problem) = regex_problem(pattern)
        {
            format!("has an `ignore-filename-regex` {pattern:?} that {problem}")
        } else {
            return Ok(());
        };
        Err(ConfigError::Invalid(format!("rust.coverage {why}")))
    }

    fn validate_msrv_test(&self) -> Result<(), ConfigError> {
        let Some(test) = &self.msrv_test else {
            return Ok(());
        };
        let named = test.features.iter().flatten();
        let named: Vec<&String> = named
            .chain(test.toolchain.iter().flat_map(|t| &t.features))
            .collect();
        let mut versions = BTreeSet::new();
        for toolchain in &test.toolchain {
            let version = &toolchain.version;
            let why = if toolchain.numbers().is_none() {
                "is not a version such as `\"1.88\"` or `\"1.88.0\"`"
            } else if !versions.insert(version) {
                "is there twice"
            } else if toolchain.features.is_empty() {
                "has an empty `features`"
            } else {
                continue;
            };
            return Err(ConfigError::Invalid(format!(
                "rust.msrv-test.toolchain {version:?} {why}"
            )));
        }
        let twice = (1..named.len()).find(|&i| named[..i].contains(&named[i]));
        if let Some(i) = twice {
            return Err(ConfigError::Invalid(format!(
                "rust.msrv-test names the feature {:?} twice: it is tested at the rust-version \
                 or on one toolchain",
                named[i]
            )));
        }
        if !named.is_empty() && self.listed_scopes().len() > 1 {
            return Err(ConfigError::Invalid(
                "rust.msrv-test names features, which cannot say which rust.scope they are in, \
                 and there is more than one"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    fn validate_targets(&self) -> Result<(), ConfigError> {
        let Some(targets) = &self.targets else {
            return Ok(());
        };
        if targets.is_empty() {
            return Err(ConfigError::Invalid(
                "rust.targets is empty; leave it out to check no other target".to_owned(),
            ));
        }
        let mut seen = BTreeSet::new();
        for RustTarget { triple, .. } in targets {
            let why = if !TRIPLES.split(' ').any(|known| known == triple) {
                "is not a target rustup has a standard library for; `rustup target list` prints \
                 those"
            } else if !seen.insert(triple) {
                "is there twice"
            } else {
                continue;
            };
            return Err(ConfigError::Invalid(format!(
                "rust.targets entry {triple:?} {why}"
            )));
        }
        Ok(())
    }

    fn validate_legs(&self) -> Result<(), ConfigError> {
        let mut scopes = self.listed_scopes();
        if scopes.is_empty() {
            scopes.insert(Vec::new());
        }
        let mut names = BTreeSet::new();
        for leg in &self.leg {
            validate_name("rust.leg", &leg.name)?;
            let named = leg.scope.as_deref().map(path_components);
            let twice = (1..leg.checks.len()).any(|i| leg.checks[..i].contains(&leg.checks[i]));
            let why = if named.is_none() && scopes.len() > 1 {
                "needs a `scope`, the rust.scope path its packages are in, because there is \
                 more than one"
            } else if named.as_ref().is_some_and(|s| !scopes.contains(s)) {
                "has a `scope` that is not a rust.scope path"
            } else if leg.packages.is_empty() {
                "has an empty `packages`"
            } else if leg.features.is_empty() && leg.default_features {
                "has an empty `features`, which only `default-features = false` allows"
            } else if !leg.default_features && leg.packages.len() > 1 {
                // Cargo builds the selected packages together, so one that
                // depends on another turns the other's default features on.
                "names more than one package, which `default-features = false` does not allow: \
                 one that depends on another would turn its default features back on; give \
                 each package its own leg"
            } else if leg.checks.is_empty() {
                "has an empty `checks`"
            } else if twice {
                "lists a check twice"
            } else if leg.checks.contains(&LegCheck::Test) && self.test == RustTest::None {
                "runs tests, but `rust.test = \"none\"` names no runner for them"
            } else if !names.insert((named.or_else(|| scopes.first().cloned()), &leg.name)) {
                "is there twice in one scope"
            } else {
                continue;
            };
            return Err(ConfigError::Invalid(format!(
                "rust.leg `{}` {why}",
                leg.name
            )));
        }
        Ok(())
    }

    fn validate(&self) -> Result<(), ConfigError> {
        self.validate_coverage()?;
        self.validate_msrv_test()?;
        self.validate_targets()?;
        // Cargo splits `RUSTFLAGS` at spaces, so an entry holding one would
        // reach rustc as something other than what the file says.
        for flag in self.rustflags.iter().flatten() {
            if flag.is_empty() || flag.contains(|c: char| c.is_whitespace() || c.is_control()) {
                return Err(ConfigError::Invalid(format!(
                    "rust.rustflags entry {flag:?} is not one argument: write each argument \
                     as its own entry, without spaces, such as `[\"-D\", \"warnings\"]`"
                )));
            }
        }
        for pattern in &self.test_leaks {
            let unsupported =
                |c: char| matches!(c, '/' | '\\' | '[' | ']' | '{' | '}') || c.is_control();
            if pattern.is_empty() || pattern.contains(unsupported) {
                return Err(ConfigError::Invalid(format!(
                    "rust.test-leaks entry {pattern:?} is not a name pattern: it matches the \
                     name of a file or directory, with `*` for any text and `?` for one \
                     character, such as `\"myapp-*\"`"
                )));
            }
        }
        self.validate_legs()
    }
}

/// JavaScript package manager.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PackageManager {
    /// bun.
    #[default]
    Bun,
    /// pnpm.
    Pnpm,
    /// npm.
    Npm,
}

/// JavaScript format and lint tool.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum JsCheck {
    /// Biome format and lint.
    #[default]
    Biome,
    /// No format or lint check.
    None,
}

/// JavaScript type checker.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum JsTypecheck {
    /// `tsc --noEmit`.
    #[default]
    Tsc,
    /// No type check.
    None,
}

/// JavaScript test entry point.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum JsTest {
    /// The package's `test` script.
    #[default]
    Script,
    /// No tests.
    None,
}

/// `[js]`.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct JsConfig {
    /// Package manager; its frozen-lockfile install runs first.
    #[serde(default)]
    pub package_manager: PackageManager,
    /// Format and lint.
    #[serde(default)]
    pub check: JsCheck,
    /// Type check.
    #[serde(default)]
    pub typecheck: JsTypecheck,
    /// Tests.
    #[serde(default)]
    pub test: JsTest,
    /// Packages checked as separate units. Default: the root.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scope: Vec<JsScope>,
}

/// A `[[js.scope]]`: a package checked as its own unit, which may override
/// any of the `[js]` choices for itself.
///
/// The overrides exist because one monorepo's packages need not agree: one
/// package locked with bun beside another locked with npm, or a package whose
/// `test` script drives an end-to-end stack that cannot run where another's
/// unit tests can. Each key left out falls back to `[js]`.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct JsScope {
    /// Repository-relative directory.
    #[schemars(with = "String")]
    pub path: Utf8PathBuf,
    /// Package manager for this scope. Default: `js.package-manager`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_manager: Option<PackageManager>,
    /// Format and lint for this scope. Default: `js.check`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<JsCheck>,
    /// Type check for this scope. Default: `js.typecheck`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typecheck: Option<JsTypecheck>,
    /// Tests for this scope. Default: `js.test`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test: Option<JsTest>,
}

impl JsScope {
    /// A scope at `path` that overrides nothing.
    #[must_use]
    pub fn at(path: impl Into<Utf8PathBuf>) -> Self {
        Self {
            path: path.into(),
            package_manager: None,
            check: None,
            typecheck: None,
            test: None,
        }
    }

    /// The overrides alone, for comparing two entries for the same path.
    const fn overrides(
        &self,
    ) -> (
        Option<PackageManager>,
        Option<JsCheck>,
        Option<JsTypecheck>,
        Option<JsTest>,
    ) {
        (self.package_manager, self.check, self.typecheck, self.test)
    }
}

/// The JS choices in effect for one unit: a scope's overrides over `[js]`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct JsSettings {
    /// Package manager.
    pub package_manager: PackageManager,
    /// Format and lint.
    pub check: JsCheck,
    /// Type check.
    pub typecheck: JsTypecheck,
    /// Tests.
    pub test: JsTest,
}

impl JsConfig {
    /// The choices in effect for `scope`, or for the root with `None`.
    #[must_use]
    pub fn settings(&self, scope: Option<&JsScope>) -> JsSettings {
        JsSettings {
            package_manager: scope
                .and_then(|s| s.package_manager)
                .unwrap_or(self.package_manager),
            check: scope.and_then(|s| s.check).unwrap_or(self.check),
            typecheck: scope.and_then(|s| s.typecheck).unwrap_or(self.typecheck),
            test: scope.and_then(|s| s.test).unwrap_or(self.test),
        }
    }

    /// Every unit this section checks with the choices in effect for it,
    /// sorted by path with duplicates dropped: the root alone when no scope
    /// is listed.
    #[must_use]
    pub fn units(&self) -> Vec<(Utf8PathBuf, JsSettings)> {
        if self.scope.is_empty() {
            return vec![(Utf8PathBuf::from("."), self.settings(None))];
        }
        let mut out: Vec<(Utf8PathBuf, JsSettings)> = self
            .scope
            .iter()
            .map(|s| (s.path.clone(), self.settings(Some(s))))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out.dedup_by(|a, b| a.0 == b.0);
        out
    }
}

/// Python project manager.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PythonManager {
    /// uv; `uv sync --locked` runs first.
    #[default]
    Uv,
}

/// Python format and lint tool.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PythonCheck {
    /// `ruff format --check` and `ruff check`.
    #[default]
    Ruff,
    /// No format or lint check.
    None,
}

/// Python type checker.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PythonTypecheck {
    /// No type check.
    #[default]
    None,
    /// mypy.
    Mypy,
    /// pyright.
    Pyright,
    /// ty.
    Ty,
}

/// Python test runner.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PythonTest {
    /// pytest.
    #[default]
    Pytest,
    /// No tests.
    None,
}

/// `[python]`.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct PythonConfig {
    /// Project manager.
    #[serde(default)]
    pub manager: PythonManager,
    /// Format and lint.
    #[serde(default)]
    pub check: PythonCheck,
    /// Type check.
    #[serde(default)]
    pub typecheck: PythonTypecheck,
    /// Tests.
    #[serde(default)]
    pub test: PythonTest,
    /// Projects checked as separate units. Default: the root.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scope: Vec<Scope>,
}

/// Go linter.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum GoLint {
    /// golangci-lint.
    #[default]
    GolangciLint,
    /// No lint.
    None,
}

/// `[go]`.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct GoConfig {
    /// `gofmt -l`.
    #[serde(default = "yes")]
    pub fmt: bool,
    /// Linter.
    #[serde(default)]
    pub lint: GoLint,
    /// `go test ./...`.
    #[serde(default = "yes")]
    pub test: bool,
    /// `govulncheck` (baseline-aware by default).
    #[serde(default = "yes")]
    pub vuln: bool,
    /// Modules checked as separate units. Default: the root.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scope: Vec<Scope>,
}

/// Commit message convention enforced on the pull request's commits.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Commits {
    /// Conventional Commits, via convco.
    #[default]
    Conventional,
    /// No commit message check.
    None,
}

/// A GitHub Actions workflow linter.
#[derive(
    Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum ActionsTool {
    /// actionlint.
    Actionlint,
    /// zizmor, the workflow security auditor.
    Zizmor,
}

/// A shell script checker.
#[derive(
    Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum ShellTool {
    /// shellcheck.
    Shellcheck,
    /// shfmt (opt-in).
    Shfmt,
}

/// TOML formatter.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum TomlTool {
    /// taplo.
    #[default]
    Taplo,
    /// No TOML check.
    None,
}

/// Dependency vulnerability scanner.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum DepsTool {
    /// dependable (baseline-aware by default).
    #[default]
    Dependable,
    /// No dependency scan.
    None,
}

/// A generated file that must be up to date: run `command`, then require that
/// it changed no tracked file and wrote no untracked one that is not ignored.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Freshness {
    /// Short name; the check id is `repo.freshness.<name>`.
    pub name: String,
    /// Program and arguments, already split. Never run through a shell.
    pub command: Vec<String>,
    /// Globs of the files `run --changed` runs it for. Default: any file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<Vec<String>>,
}

/// The exclusive group a repository command joins.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CommandGroup {
    /// Runs alongside every other check.
    #[default]
    None,
    /// Runs one at a time with the cargo checks, which share `target/`.
    Cargo,
}

/// When a repository command starts among the checks it could run beside.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CommandOrder {
    /// Before every check of its group that is not marked first.
    First,
}

// Those vibe-check is released for.
/// An operating system a repository command can be limited to.
#[derive(
    Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum Platform {
    /// Linux.
    Linux,
    /// macOS.
    Macos,
    /// Windows.
    Windows,
}

impl Platform {
    /// The name, as the configuration and [`std::env::consts::OS`] spell it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Macos => "macos",
            Self::Windows => "windows",
        }
    }
}

/// A repository's own read-only gate: run `command`, pass on exit 0.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct RepoCommand {
    /// Short name; the check id is `repo.command.<name>`.
    pub name: String,
    /// One line for the reader of the report, shown beside the outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Program and arguments, already split. Never run through a shell.
    /// An argument that is exactly `{base}` becomes the merge base commit.
    pub command: Vec<String>,
    /// The exclusive group it joins.
    #[serde(default)]
    pub group: CommandGroup,
    /// When it starts; without it, in no promised order. Commands marked
    /// first keep the order they are listed in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<CommandOrder>,
    /// The operating systems it runs on; on any other it is skipped, and the
    /// report says why. Default: every one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platforms: Option<Vec<Platform>>,
    /// Globs of the files `run --changed` runs it for. Default: any file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<Vec<String>>,
}

/// `[repo]`.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct RepoConfig {
    /// Commit message convention.
    #[serde(default)]
    pub commits: Commits,
    /// Workflow linters.
    #[serde(default = "default_actions")]
    pub actions: Vec<ActionsTool>,
    /// Shell checkers.
    #[serde(default = "default_shell")]
    pub shell: Vec<ShellTool>,
    /// TOML formatter.
    #[serde(default)]
    pub toml: TomlTool,
    /// Spell checking with typos.
    #[serde(default = "yes")]
    pub typos: bool,
    /// Dependency vulnerability scanner.
    #[serde(default)]
    pub deps: DepsTool,
    /// Opt-in generated-file freshness checks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub freshness: Vec<Freshness>,
    /// Opt-in read-only repository commands.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<RepoCommand>,
}

impl Default for RepoConfig {
    fn default() -> Self {
        Self {
            commits: Commits::default(),
            actions: default_actions(),
            shell: default_shell(),
            toml: TomlTool::default(),
            typos: true,
            deps: DepsTool::default(),
            freshness: Vec::new(),
            command: Vec::new(),
        }
    }
}

/// A waiver: a failing check does not block until `until` has passed.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Waiver {
    /// A check id (`rust.deny`) or check instance id (`js.test@web`).
    pub check: String,
    /// Why, for the reader of the report. Must not be empty.
    pub reason: String,
    /// Last day (inclusive, UTC) the waiver applies, compared against the head
    /// commit's committer date. A TOML date: `until = 2027-01-15`.
    #[serde(deserialize_with = "date_from_toml")]
    #[schemars(with = "String", extend("format" = "date"))]
    pub until: Date,
}

const fn yes() -> bool {
    true
}

fn default_actions() -> Vec<ActionsTool> {
    vec![ActionsTool::Actionlint, ActionsTool::Zizmor]
}

fn default_shell() -> Vec<ShellTool> {
    vec![ShellTool::Shellcheck]
}

/// Accept a TOML local date (`2027-01-15`) or a string holding one.
fn date_from_toml<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Date, D::Error> {
    use serde::de::Error;
    let value = toml::value::Datetime::deserialize(deserializer)?;
    match (value.date, value.time, value.offset) {
        (Some(d), None, None) => Date::new(
            d.year.cast_signed(),
            d.month.cast_signed(),
            d.day.cast_signed(),
        )
        .map_err(|e| D::Error::custom(format!("invalid date {value}: {e}"))),
        _ => Err(D::Error::custom(format!(
            "`until` must be a plain date such as 2027-01-15, got {value}"
        ))),
    }
}

/// Why a configuration could not be used.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// The TOML did not parse or did not match the schema.
    #[error("{FILE_NAME} is invalid: {0}")]
    Parse(String),
    /// The `version` field is not one this build reads.
    #[error(
        "{FILE_NAME} declares version {found}, but this build reads version {VERSION}; \
         upgrade vibe-check or set `version = {VERSION}`"
    )]
    Version {
        /// What the file said.
        found: u32,
    },
    /// A value parsed but is not acceptable.
    #[error("{FILE_NAME} is invalid: {0}")]
    Invalid(String),
}

impl EnvConfig {
    fn validate(&self) -> Result<(), ConfigError> {
        for (key, list) in [("pass", &self.pass), ("pass-secrets", &self.pass_secrets)] {
            for name in list {
                let well_formed = name
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
                if !well_formed {
                    return Err(ConfigError::Invalid(format!(
                        "env.{key} entry `{name}` is not a variable name: use letters, \
                         digits and `_`, not starting with a digit"
                    )));
                }
                if env_reserved(name) {
                    return Err(ConfigError::Invalid(format!(
                        "env.{key} cannot name `{name}`: vibe-check sets or relies on it \
                         itself, so a check either already sees it or must not"
                    )));
                }
            }
        }
        for name in &self.pass {
            if env_looks_secret(name) {
                return Err(ConfigError::Invalid(format!(
                    "env.pass entry `{name}` looks like a credential, and a check runs \
                     pull-request code; list it in `env.pass-secrets` instead if the \
                     checks really need it"
                )));
            }
            if self.pass_secrets.contains(name) {
                return Err(ConfigError::Invalid(format!(
                    "`{name}` is in both env.pass and env.pass-secrets; list it once"
                )));
            }
        }
        Ok(())
    }
}

impl Config {
    /// Parse and validate a configuration file's contents.
    ///
    /// # Errors
    /// [`ConfigError`] on a syntax error, an unknown key, an unsupported
    /// version, or an unacceptable value.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let config: Self = toml::from_str(text).map_err(|e| ConfigError::Parse(e.to_string()))?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        if self.version != VERSION {
            return Err(ConfigError::Version {
                found: self.version,
            });
        }
        // Only language ecosystems are ever skipped by `ignore`, so `"repo"`
        // would parse and change nothing: refuse it rather than let the file
        // claim the repository-wide checks are off while they still run.
        if self.ignore.contains(&Ecosystem::Repo) {
            return Err(ConfigError::Invalid(
                "`ignore` cannot list \"repo\": the repository-wide checks are not \
                 detected, so there is nothing to ignore; turn individual checks off \
                 in [repo] instead (for example `typos = false` or `deps = \"none\"`)"
                    .to_owned(),
            ));
        }
        for waiver in &self.waive {
            if waiver.reason.trim().is_empty() {
                return Err(ConfigError::Invalid(format!(
                    "the waiver for `{}` has an empty `reason`; every waiver must say why",
                    waiver.check
                )));
            }
            if waiver.check.trim().is_empty() {
                return Err(ConfigError::Invalid(
                    "a waiver has an empty `check`".to_owned(),
                ));
            }
        }
        if let Some(rust) = &self.rust {
            rust.validate()?;
        }
        if let Some(repo) = &self.repo {
            let freshness = repo
                .freshness
                .iter()
                .map(|f| (f.name.as_str(), f.command.as_slice()));
            let commands = repo
                .command
                .iter()
                .map(|c| (c.name.as_str(), c.command.as_slice()));
            validate_named_commands("repo.freshness", freshness)?;
            validate_named_commands("repo.command", commands)?;
            for command in &repo.command {
                // The report gives each check one line.
                if let Some(description) = &command.description
                    && (description.trim().is_empty() || description.contains(char::is_control))
                {
                    return Err(ConfigError::Invalid(format!(
                        "the `description` of repo.command `{}` must be one line of text",
                        command.name
                    )));
                }
                if command.platforms.as_ref().is_some_and(Vec::is_empty) {
                    return Err(ConfigError::Invalid(format!(
                        "the `platforms` of repo.command `{}` is empty, so it would run \
                         nowhere; list the platforms it runs on, or leave it out",
                        command.name
                    )));
                }
            }
        }
        self.validate_triggers()?;
        for ecosystem in Ecosystem::LANGUAGES {
            for path in self.scope_paths(ecosystem).unwrap_or_default() {
                if path.is_absolute() || path.components().any(|c| c.as_str() == "..") {
                    return Err(ConfigError::Invalid(format!(
                        "{ecosystem}.scope path `{path}` must be repository-relative and \
                         stay inside the repository"
                    )));
                }
            }
        }
        if let Some(js) = &self.js {
            // Two entries for one directory are one unit, so they must not
            // disagree about how it is checked: either would silently lose.
            for (i, a) in js.scope.iter().enumerate() {
                let conflict = js.scope[..i].iter().find(|b| {
                    path_components(&a.path) == path_components(&b.path)
                        && a.overrides() != b.overrides()
                });
                if let Some(b) = conflict {
                    return Err(ConfigError::Invalid(format!(
                        "js.scope `{}` is listed twice with different choices (also as \
                         `{}`); list it once",
                        a.path, b.path
                    )));
                }
            }
        }
        if let Some(env) = &self.env {
            env.validate()?;
            // Cargo reads it ahead of `RUSTFLAGS`, so the caller's value
            // would silently replace the configured flags.
            let mut names = env.pass.iter().chain(&env.pass_secrets);
            if self.rustflags().is_some()
                && names.any(|n| n.eq_ignore_ascii_case(ENCODED_RUSTFLAGS))
            {
                return Err(ConfigError::Invalid(format!(
                    "[env] cannot pass `{ENCODED_RUSTFLAGS}` when `rust.rustflags` is set: \
                     cargo would use it instead of the configured flags"
                )));
            }
        }
        Ok(())
    }

    fn validate_triggers(&self) -> Result<(), ConfigError> {
        let mut lists: Vec<(String, &[String])> = Vec::new();
        for (id, globs) in &self.trigger {
            // One place each: the entry holds its own, and commits are not
            // files.
            let instead = if id.starts_with("repo.command.") || id.starts_with("repo.freshness.") {
                "set `trigger` on its own entry"
            } else if id == "repo.commits" {
                "it checks commits, not files"
            } else {
                lists.push((format!("trigger.\"{id}\""), globs));
                continue;
            };
            return Err(ConfigError::Invalid(format!(
                "[trigger] cannot name `{id}`: {instead}"
            )));
        }
        if let Some(repo) = &self.repo {
            for (key, name, globs) in repo
                .command
                .iter()
                .map(|c| ("repo.command", &c.name, &c.trigger))
                .chain(
                    repo.freshness
                        .iter()
                        .map(|f| ("repo.freshness", &f.name, &f.trigger)),
                )
            {
                if let Some(globs) = globs {
                    lists.push((format!("the `trigger` of {key} `{name}`"), globs));
                }
            }
        }
        for (what, globs) in lists {
            if globs.is_empty() {
                return Err(ConfigError::Invalid(format!(
                    "{what} is empty, so `run --changed` would never run the check; list what \
                     it depends on, or leave it out"
                )));
            }
            if let Some(glob) = globs.iter().find(|g| !valid_glob(g)) {
                return Err(ConfigError::Invalid(format!(
                    "{what} holds {glob:?}, which is not a glob vibe-check reads: write a file \
                     name (`*.rs`) or a path from the root (`docs/**/*.md`), with `*`, `?` and \
                     `**` as the only wildcards"
                )));
            }
        }
        Ok(())
    }

    /// Which runs may save the dependency cache.
    #[must_use]
    pub fn save_dependencies(&self) -> SaveDependencies {
        self.cache
            .as_ref()
            .map_or_else(SaveDependencies::default, |c| c.save_dependencies)
    }

    /// `rust.rustflags`, where it is set.
    #[must_use]
    pub fn rustflags(&self) -> Option<&[String]> {
        self.rust.as_ref()?.rustflags.as_deref()
    }

    /// Whether a language ecosystem has a section in this file.
    #[must_use]
    pub fn configures(&self, ecosystem: Ecosystem) -> bool {
        match ecosystem {
            Ecosystem::Rust => self.rust.is_some(),
            Ecosystem::Js => self.js.is_some(),
            Ecosystem::Python => self.python.is_some(),
            Ecosystem::Go => self.go.is_some(),
            Ecosystem::Repo => true,
        }
    }

    /// The paths of a language section's `[[<ecosystem>.scope]]` entries, in
    /// file order; `None` when the section is absent or the ecosystem has no
    /// scopes (`repo`). An empty list means the root.
    #[must_use]
    pub fn scope_paths(&self, ecosystem: Ecosystem) -> Option<Vec<&Utf8Path>> {
        fn paths(list: &[Scope]) -> Vec<&Utf8Path> {
            list.iter().map(|s| s.path.as_path()).collect()
        }
        match ecosystem {
            Ecosystem::Rust => self.rust.as_ref().map(|c| paths(&c.scope)),
            Ecosystem::Js => self
                .js
                .as_ref()
                .map(|c| c.scope.iter().map(|s| s.path.as_path()).collect()),
            Ecosystem::Python => self.python.as_ref().map(|c| paths(&c.scope)),
            Ecosystem::Go => self.go.as_ref().map(|c| paths(&c.scope)),
            Ecosystem::Repo => None,
        }
    }

    /// The `[[go.scope]]` entries, in file order; empty when there are none
    /// or no `[go]` section.
    #[must_use]
    pub fn go_scopes(&self) -> &[Scope] {
        self.go.as_ref().map_or(&[], |c| c.scope.as_slice())
    }

    /// Whether a repository-relative directory lies inside one of the
    /// ecosystem's scopes: the scope directory itself or anything below it,
    /// compared by whole components (`svc` does not cover `svc-b`). With no
    /// scope listed the section covers the root, and so the whole tree; with
    /// no section it covers nothing.
    #[must_use]
    pub fn covers(&self, ecosystem: Ecosystem, dir: &Utf8Path) -> bool {
        let Some(scopes) = self.scope_paths(ecosystem) else {
            return false;
        };
        if scopes.is_empty() {
            return true;
        }
        let dir = path_components(dir);
        scopes.iter().any(|s| dir.starts_with(&path_components(s)))
    }

    /// The JSON Schema of this file, pretty-printed.
    #[must_use]
    pub fn json_schema() -> String {
        let schema = schemars::schema_for!(Config);
        serde_json::to_string_pretty(&schema).unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
    }
}

/// Validate the name of a `[[KEY]]` entry, which becomes part of a check id.
fn validate_name(key: &str, name: &str) -> Result<(), ConfigError> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(ConfigError::Invalid(format!(
            "{key} name `{name}` must be non-empty and use only \
             letters, digits, `-` and `_`"
        )));
    }
    Ok(())
}

/// Validate the `[[KEY]]` entries that name a repository's own command: a
/// non-empty command, and a name that is unique among them and fits in a
/// check id.
fn validate_named_commands<'a>(
    key: &str,
    entries: impl Iterator<Item = (&'a str, &'a [String])>,
) -> Result<(), ConfigError> {
    let mut names = BTreeSet::new();
    for (name, command) in entries {
        if command.is_empty() {
            return Err(ConfigError::Invalid(format!(
                "{key} `{name}` has an empty command"
            )));
        }
        validate_name(key, name)?;
        if !names.insert(name) {
            return Err(ConfigError::Invalid(format!(
                "{key} name `{name}` is used twice"
            )));
        }
    }
    Ok(())
}

/// A path's components without `.`, so `./svc`, `svc` and `.` (empty) compare
/// as directories rather than as strings.
///
/// The one definition scope containment ([`Config::covers`]), scope matching
/// in planning, and Go skip-name detection below a scope all use, so they
/// cannot disagree about what a scope path names.
pub(crate) fn path_components(path: &Utf8Path) -> Vec<Utf8Component<'_>> {
    path.components()
        .filter(|c| !matches!(c, Utf8Component::CurDir))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trigger_that_could_never_match_or_is_in_the_wrong_place_is_refused() {
        let error = |rest: &str| {
            Config::parse(&format!("version = 1\n{rest}"))
                .unwrap_err()
                .to_string()
        };
        let command = "[repo]\n[[repo.command]]\nname = \"a\"\ncommand = [\"a\"]\n";
        let freshness = "[repo]\n[[repo.freshness]]\nname = \"a\"\ncommand = [\"a\"]\n";
        for entry in [
            command,
            freshness,
            "[trigger]\n\"rust.test\" = [\"*.rs\"]\n",
        ] {
            assert!(Config::parse(&format!("version = 1\n{entry}")).is_ok());
        }
        for entry in [command, freshness] {
            assert!(error(&format!("{entry}trigger = []\n")).contains("is empty"));
            assert!(error(&format!("{entry}trigger = [\"/a\"]\n")).contains("not a glob"));
        }
        assert!(error("[trigger]\n\"rust.test\" = []\n").contains("is empty"));
        assert!(error("[trigger]\n\"rust.test\" = [\"*.{rs,md}\"]\n").contains("rust.test"));
        assert!(error("[trigger]\n\"repo.command.a\" = [\"a\"]\n").contains("its own entry"));
        assert!(error("[trigger]\n\"repo.commits\" = [\"a\"]\n").contains("not files"));
    }

    #[test]
    fn the_sketch_from_the_design_parses() {
        let config = Config::parse(
            r#"
version = 1
[rust]
test = "nextest"
features = "all"
docs = true
msrv = false
[js]
package-manager = "bun"
check = "biome"
typecheck = "tsc"
test = "script"
[python]
manager = "uv"
check = "ruff"
typecheck = "none"
test = "pytest"
[go]
lint = "golangci-lint"
vuln = true
[repo]
commits = "conventional"
actions = ["actionlint", "zizmor"]
shell = ["shellcheck"]
toml = "taplo"
typos = true
deps = "dependable"
[[waive]]
check = "rust.deny"
reason = "RUSTSEC-0000-0000 upstream, #12"
until = 2027-01-15
"#,
        )
        .unwrap();
        assert_eq!(config.waive[0].until, jiff::civil::date(2027, 1, 15));
        assert_eq!(config.rust.unwrap().test, RustTest::Nextest);
    }

    #[test]
    fn an_unknown_key_is_an_error_at_every_level() {
        for text in [
            "version = 1\nunknown = 1\n",
            "version = 1\n[rust]\nclipy = false\n",
            "version = 1\n[[waive]]\ncheck = \"x\"\nreason = \"y\"\nuntil = 2027-01-01\nextra = 1\n",
            "version = 1\n[repo]\n[[repo.freshness]]\nname = \"a\"\ncommand = [\"x\"]\nshell = true\n",
            "version = 1\n[rust]\n[[rust.scope]]\npath = \"a\"\nglob = \"*\"\n",
        ] {
            let err = Config::parse(text).unwrap_err();
            assert!(
                err.to_string().contains("unknown field"),
                "{text:?} gave {err}"
            );
        }
    }

    #[test]
    fn an_option_outside_the_enumeration_is_an_error() {
        let err = Config::parse("version = 1\n[rust]\ntest = \"jest\"\n").unwrap_err();
        assert!(err.to_string().contains("jest"), "{err}");
    }

    #[test]
    fn the_version_is_required_and_checked() {
        assert!(Config::parse("").is_err());
        assert!(matches!(
            Config::parse("version = 2\n"),
            Err(ConfigError::Version { found: 2 })
        ));
    }

    #[test]
    fn a_rustflags_entry_is_one_argument() {
        let parse = |flags: &str| Config::parse(&format!("version = 1\n[rust]\n{flags}\n"));
        let config = parse("rustflags = [\"-D\", \"warnings\"]").unwrap();
        assert_eq!(config.rustflags().unwrap(), ["-D", "warnings"]);
        assert_eq!(
            parse("rustflags = []").unwrap().rustflags().map(<[_]>::len),
            Some(0)
        );
        assert_eq!(parse("").unwrap().rustflags(), None);
        for bad in ["-D warnings", "", "-D\\twarnings", "a\\u001fb"] {
            let err = parse(&format!("rustflags = [\"{bad}\"]")).unwrap_err();
            assert!(err.to_string().contains("is not one argument"), "{err}");
        }
    }

    #[test]
    fn a_leg_is_complete_and_named_once_in_a_scope_that_exists() {
        let leg = |name: &str, rest: &str| {
            format!(
                "[[rust.leg]]\nname = \"{name}\"\npackages = [\"p\"]\nfeatures = [\"f\"]\n\
                 checks = [\"test\", \"clippy\"]\n{rest}"
            )
        };
        let parse = |keys: &str| Config::parse(&format!("version = 1\n[rust]\n{keys}"));
        let one = "[[rust.scope]]\npath = \"a\"\n";
        let two = "[[rust.scope]]\npath = \"a\"\n[[rust.scope]]\npath = \"b\"\n";
        let (root, a, b) = (
            "scope = \".\"\n",
            leg("x", "scope = \"./a\"\n"),
            leg("x", "scope = \"b\"\n"),
        );
        for good in [
            leg("x", "") + &leg("y", ""),
            leg("x", root),
            leg("x", "default-features = false\n"),
            leg("x", "default-features = false\n").replace("\"f\"", ""),
            leg("x", "").replace("\"p\"", "\"p\", \"q\""),
            leg("x", "").replace("clippy", "bench-build"),
            format!("{one}{}", leg("x", "")),
            format!("{two}{a}{b}"),
        ] {
            parse(&good).unwrap_or_else(|e| panic!("{e}\n{good}"));
        }
        for (bad, why) in [
            (leg("x#y", ""), "letters, digits"),
            (leg("", ""), "non-empty"),
            (leg("x", "") + &leg("x", ""), "twice in one scope"),
            (leg("x", "") + &leg("x", root), "twice in one scope"),
            (format!("{two}{a}{a}"), "twice in one scope"),
            (format!("{two}{}", leg("x", "")), "needs a `scope`"),
            (format!("{one}{b}"), "not a rust.scope path"),
            (leg("x", "").replace("\"p\"", ""), "empty `packages`"),
            (leg("x", "").replace("\"f\"", ""), "empty `features`"),
            (
                leg("x", "default-features = true\n").replace("\"f\"", ""),
                "`default-features = false`",
            ),
            (
                leg("x", "default-features = false\n").replace("\"p\"", "\"p\", \"q\""),
                "its own leg",
            ),
            (
                leg("x", "").replace("\"test\", \"clippy\"", ""),
                "empty `checks`",
            ),
            (leg("x", "").replace("clippy", "test"), "a check twice"),
            (leg("x", "").replace("clippy", "docs"), "docs"),
            (leg("x", "args = []\n"), "args"),
            (
                format!("test = \"none\"\n{}", leg("x", "")),
                "names no runner",
            ),
        ] {
            let err = parse(&bad).unwrap_err().to_string();
            assert!(err.contains(why), "{err}\n{bad}");
        }
    }

    #[test]
    fn a_test_leaks_entry_is_a_pattern_for_one_name() {
        let parse = |entry: &str| {
            Config::parse(&format!("version = 1\n[rust]\ntest-leaks = ['{entry}']\n"))
        };
        for good in ["sift-*", "*", "?", ".tmp*", "a b"] {
            assert_eq!(parse(good).unwrap().rust.unwrap().test_leaks, [good]);
        }
        for bad in ["", "a/b", "/tmp/*", r"a\b", "[ab]", "{a,b}", "a\tb"] {
            let err = parse(bad).unwrap_err();
            assert!(err.to_string().contains("rust.test-leaks"), "{bad}: {err}");
        }
    }

    #[test]
    fn a_leak_pattern_matches_a_whole_name() {
        for (pattern, name) in [
            ("sift-*", "sift-"),
            ("sift-*", "sift-leak-1"),
            ("*", ".hidden"),
            ("*-?", "a-b-c"),
            ("a*b*c", "a-b-b-c"),
            ("a**", "a"),
            ("?", "é"),
            ("a?", "a*"),
        ] {
            assert!(leak_matches(pattern, name), "{pattern} {name}");
        }
        for (pattern, name) in [
            ("sift-*", "a-sift-1"),
            ("sift-*", "Sift-1"),
            ("sift", "sift-1"),
            ("*-?", "a-"),
            ("a*b", "a-b-c"),
            ("a.c", "abc"),
        ] {
            assert!(!leak_matches(pattern, name), "{pattern} {name}");
        }
    }

    #[test]
    fn a_leak_pattern_covers_only_what_it_matches_every_name_of() {
        for (pattern, other) in [
            ("a-*", "a-*"),
            ("*", "a-?"),
            ("a*", "a-*"),
            ("a-?", "a-?"),
            ("a-?", "a-b"),
            ("*-*", "a-*-b"),
        ] {
            assert!(leak_covers(pattern, other), "{pattern} {other}");
        }
        for (pattern, other) in [("a-*", "a*"), ("a-?", "a-*"), ("a-b", "a-?"), ("?", "*")] {
            assert!(!leak_covers(pattern, other), "{pattern} {other}");
        }
    }

    #[test]
    fn a_passed_variable_cannot_outrank_the_configured_rustflags() {
        // Its name looks like no credential, so either list accepts it.
        for list in ["pass", "pass-secrets"] {
            let env = format!("[env]\n{list} = [\"{ENCODED_RUSTFLAGS}\"]\n");
            assert!(Config::parse(&format!("version = 1\n[rust]\n{env}")).is_ok());
            let err =
                Config::parse(&format!("version = 1\n[rust]\nrustflags = []\n{env}")).unwrap_err();
            assert!(err.to_string().contains(ENCODED_RUSTFLAGS), "{err}");
        }
    }

    #[test]
    fn a_waiver_needs_a_reason_and_a_plain_date() {
        assert!(
            Config::parse(
                "version = 1\n[[waive]]\ncheck = \"x\"\nreason = \" \"\nuntil = 2027-01-01\n"
            )
            .is_err()
        );
        assert!(
            Config::parse(
                "version = 1\n[[waive]]\ncheck = \"x\"\nreason = \"r\"\nuntil = 2027-01-01T00:00:00Z\n"
            )
            .is_err()
        );
        assert!(
            Config::parse("version = 1\n[[waive]]\ncheck = \"x\"\nreason = \"r\"\n").is_err(),
            "`until` is required: a waiver with no end date is a permanent hole"
        );
    }

    #[test]
    fn ignoring_repo_is_an_error_that_points_at_the_repo_section() {
        let err = Config::parse("version = 1\nignore = [\"go\", \"repo\"]\n").unwrap_err();
        assert!(matches!(err, ConfigError::Invalid(_)), "{err}");
        assert!(err.to_string().contains("[repo]"), "{err}");
        for language in ["rust", "js", "python", "go"] {
            assert!(
                Config::parse(&format!("version = 1\nignore = [\"{language}\"]\n")).is_ok(),
                "{language} must stay ignorable"
            );
        }
    }

    #[test]
    fn scopes_cover_their_directory_and_below_only() {
        let config =
            Config::parse("version = 1\n[go]\n[[go.scope]]\npath = \"svc-a\"\n[rust]\n").unwrap();
        let covers = |e: Ecosystem, dir: &str| config.covers(e, Utf8Path::new(dir));
        assert!(covers(Ecosystem::Go, "svc-a"));
        assert!(covers(Ecosystem::Go, "./svc-a"));
        assert!(covers(Ecosystem::Go, "svc-a/tools"));
        assert!(!covers(Ecosystem::Go, "svc-b"));
        assert!(!covers(Ecosystem::Go, "svc-ab"), "whole components only");
        assert!(!covers(Ecosystem::Go, "."));
        assert!(covers(Ecosystem::Rust, "."), "no scope means the root");
        assert!(
            covers(Ecosystem::Rust, "crates/a"),
            "the root covers the tree"
        );
        assert!(!covers(Ecosystem::Js, "."), "no section covers nothing");
    }

    #[test]
    fn scopes_stay_inside_the_repository() {
        assert!(Config::parse("version = 1\n[go]\n[[go.scope]]\npath = \"../x\"\n").is_err());
        assert!(Config::parse("version = 1\n[go]\n[[go.scope]]\npath = \"/x\"\n").is_err());
        assert!(Config::parse("version = 1\n[go]\n[[go.scope]]\npath = \"svc\"\n").is_ok());
    }

    #[test]
    fn a_js_scope_overrides_the_section_and_falls_back_to_it() {
        let config = Config::parse(
            "version = 1\n[js]\npackage-manager = \"bun\"\ntest = \"script\"\n\
             [[js.scope]]\npath = \"web\"\n\
             [[js.scope]]\npath = \"e2e\"\npackage-manager = \"npm\"\ncheck = \"none\"\n\
             typecheck = \"none\"\ntest = \"none\"\n",
        )
        .unwrap();
        let js = config.js.unwrap();
        let units = js.units();
        let paths: Vec<&str> = units.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(paths, ["e2e", "web"]);
        assert_eq!(
            units[0].1,
            JsSettings {
                package_manager: PackageManager::Npm,
                check: JsCheck::None,
                typecheck: JsTypecheck::None,
                test: JsTest::None,
            }
        );
        assert_eq!(units[1].1, js.settings(None), "no override is the section");
        assert_eq!(
            JsConfig {
                scope: Vec::new(),
                ..js
            }
            .units(),
            [(Utf8PathBuf::from("."), js_defaults())],
            "no scope is the root, under the section"
        );
    }

    fn js_defaults() -> JsSettings {
        JsSettings {
            package_manager: PackageManager::Bun,
            check: JsCheck::Biome,
            typecheck: JsTypecheck::Tsc,
            test: JsTest::Script,
        }
    }

    #[test]
    fn a_js_scope_rejects_unknown_keys_and_other_scopes_take_no_overrides() {
        for text in [
            "version = 1\n[js]\n[[js.scope]]\npath = \"a\"\nmanager = \"npm\"\n",
            "version = 1\n[rust]\n[[rust.scope]]\npath = \"a\"\ntest = \"cargo\"\n",
            "version = 1\n[python]\n[[python.scope]]\npath = \"a\"\ntest = \"none\"\n",
        ] {
            let err = Config::parse(text).unwrap_err();
            assert!(
                err.to_string().contains("unknown field"),
                "{text:?} gave {err}"
            );
        }
        assert!(
            Config::parse("version = 1\n[js]\n[[js.scope]]\npath = \"a\"\ntest = \"jest\"\n")
                .is_err()
        );
    }

    #[test]
    fn one_js_directory_listed_twice_must_not_disagree() {
        let err = Config::parse(
            "version = 1\n[js]\n[[js.scope]]\npath = \"web\"\n\
             [[js.scope]]\npath = \"./web\"\ntest = \"none\"\n",
        )
        .unwrap_err();
        assert!(matches!(err, ConfigError::Invalid(_)), "{err}");
        assert!(err.to_string().contains("listed twice"), "{err}");
        assert!(
            Config::parse(
                "version = 1\n[js]\n[[js.scope]]\npath = \"web\"\ntest = \"none\"\n\
                 [[js.scope]]\npath = \"web\"\ntest = \"none\"\n",
            )
            .is_ok(),
            "an exact repeat is harmless"
        );
        assert!(
            Config::parse("version = 1\n[js]\n[[js.scope]]\npath = \"../web\"\n").is_err(),
            "js scope paths stay inside the repository"
        );
    }

    #[test]
    fn freshness_names_are_validated() {
        assert!(
            Config::parse(
                "version = 1\n[repo]\n[[repo.freshness]]\nname = \"a b\"\ncommand = [\"x\"]\n"
            )
            .is_err()
        );
        assert!(
            Config::parse("version = 1\n[repo]\n[[repo.freshness]]\nname = \"a\"\ncommand = []\n")
                .is_err()
        );
    }

    #[test]
    fn repo_commands_are_validated() {
        let parse = |body: &str| Config::parse(&format!("version = 1\n[repo]\n{body}"));
        let config = parse(
            "[[repo.command]]\nname = \"lines\"\ncommand = [\"x\"]\ndescription = \"D-59 — one-way edges\"\n\
             [[repo.command]]\nname = \"build-lean\"\ncommand = [\"cargo\", \"build\"]\ngroup = \"cargo\"\norder = \"first\"\n\
             [[repo.freshness]]\nname = \"lines\"\ncommand = [\"x\"]\n",
        )
        .unwrap();
        let commands = config.repo.unwrap().command;
        assert_eq!(commands[0].group, CommandGroup::None);
        assert_eq!(commands[1].group, CommandGroup::Cargo);
        assert_eq!(
            commands[0].description.as_deref(),
            Some("D-59 — one-way edges")
        );
        assert_eq!(commands[1].description, None);
        assert_eq!(commands[0].order, None);
        assert_eq!(commands[1].order, Some(CommandOrder::First));
        for bad in [
            "[[repo.command]]\nname = \"a b\"\ncommand = [\"x\"]\n",
            "[[repo.command]]\nname = \"\"\ncommand = [\"x\"]\n",
            "[[repo.command]]\nname = \"a\"\ncommand = []\n",
            "[[repo.command]]\nname = \"a\"\ncommand = [\"x\"]\n\
             [[repo.command]]\nname = \"a\"\ncommand = [\"y\"]\n",
            "[[repo.command]]\nname = \"a\"\ncommand = [\"x\"]\ngroup = \"js\"\n",
            "[[repo.command]]\nname = \"a\"\ncommand = [\"x\"]\nshell = true\n",
            "[[repo.command]]\nname = \"a\"\ncommand = [\"x\"]\norder = \"last\"\n",
            "[[repo.command]]\nname = \"a\"\ncommand = [\"x\"]\nplatforms = []\n",
            "[[repo.command]]\nname = \"a\"\ncommand = [\"x\"]\nplatforms = [\"darwin\"]\n",
            "[[repo.command]]\nname = \"a\"\ncommand = [\"x\"]\nplatforms = [\"linux\", \"macOS\"]\n",
            "[[repo.freshness]]\nname = \"a\"\ncommand = [\"x\"]\nplatforms = [\"linux\"]\n",
            "[[repo.freshness]]\nname = \"a\"\ncommand = [\"x\"]\norder = \"first\"\n",
            "[[repo.command]]\nname = \"a\"\ncommand = [\"x\"]\ndescription = \" \"\n",
            "[[repo.command]]\nname = \"a\"\ncommand = [\"x\"]\ndescription = \"a\\nb\"\n",
        ] {
            assert!(parse(bad).is_err(), "{bad:?} parsed");
        }
    }

    #[test]
    fn rust_fmt_takes_a_bool_or_nightly() {
        let fmt = |value: &str| {
            Config::parse(&format!("version = 1\n[rust]\n{value}"))
                .map(|c| c.rust.unwrap().fmt)
                .map_err(|e| e.to_string())
        };
        assert_eq!(fmt(""), Ok(RustFmt::Toolchain));
        assert_eq!(fmt("fmt = true\n"), Ok(RustFmt::Toolchain));
        assert_eq!(fmt("fmt = false\n"), Ok(RustFmt::Off));
        assert_eq!(fmt("fmt = \"nightly\"\n"), Ok(RustFmt::Nightly));
        for bad in ["fmt = \"stable\"\n", "fmt = 1\n"] {
            let err = fmt(bad).unwrap_err();
            assert!(err.contains("true, false or \"nightly\""), "{bad}: {err}");
        }
        for value in [RustFmt::Toolchain, RustFmt::Off, RustFmt::Nightly] {
            let json = serde_json::to_value(value).unwrap();
            assert_eq!(serde_json::from_value::<RustFmt>(json).unwrap(), value);
        }
    }

    #[test]
    fn rust_msrv_takes_a_bool_or_a_resolution_mode() {
        let msrv = |value: &str| {
            Config::parse(&format!("version = 1\n[rust]\n{value}"))
                .map(|c| c.rust.unwrap().msrv)
                .map_err(|e| e.to_string())
        };
        assert_eq!(msrv(""), Ok(Msrv::Off));
        assert_eq!(msrv("msrv = false\n"), Ok(Msrv::Off));
        assert_eq!(msrv("msrv = true\n"), Ok(Msrv::Locked));
        assert_eq!(msrv("msrv = \"locked\"\n"), Ok(Msrv::Locked));
        assert_eq!(msrv("msrv = \"fresh\"\n"), Ok(Msrv::Fresh));
        assert_eq!(msrv("msrv = \"both\"\n"), Ok(Msrv::Both));
        for bad in ["msrv = \"stable\"\n", "msrv = 1\n"] {
            let err = msrv(bad).unwrap_err();
            assert!(
                err.contains("false, \"locked\", \"fresh\" or \"both\""),
                "{bad}: {err}"
            );
        }
        for value in [Msrv::Off, Msrv::Locked, Msrv::Fresh, Msrv::Both] {
            let json = serde_json::to_value(value).unwrap();
            assert_eq!(serde_json::from_value::<Msrv>(json).unwrap(), value);
        }
        assert!(Msrv::Locked.locked() && !Msrv::Locked.fresh());
        assert!(!Msrv::Fresh.locked() && Msrv::Fresh.fresh());
        assert!(Msrv::Both.locked() && Msrv::Both.fresh());
        assert!(!Msrv::Off.locked() && !Msrv::Off.fresh());
    }

    #[test]
    fn msrv_test_names_each_feature_once_and_each_toolchain_by_number() {
        let parse = |body: &str| {
            Config::parse(&format!("version = 1\n[rust]\n{body}"))
                .map(|c| c.rust.unwrap().msrv_test)
                .map_err(|e| e.to_string())
        };
        assert_eq!(parse("msrv = true\n"), Ok(None));
        assert_eq!(
            parse("[rust.msrv-test]\n"),
            Ok(Some(MsrvTest::default())),
            "the section alone turns it on"
        );
        let toolchain = |version: &str, features: &str| {
            format!(
                "[[rust.msrv-test.toolchain]]\nversion = \"{version}\"\nfeatures = [{features}]\n"
            )
        };
        let test = parse(&format!(
            "[rust.msrv-test]\nfeatures = [\"wkt\"]\n{}{}{}",
            toolchain("1.100", "\"h3\""),
            toolchain("1.88", "\"geojson\""),
            toolchain("1.88.1", "\"x\"")
        ))
        .unwrap()
        .unwrap();
        assert_eq!(test.assigned(), ["h3", "geojson", "x"]);
        let after = |i: usize| test.assigned_after(&test.toolchain[i]);
        assert!(after(0).is_empty(), "1.100 is newer than 1.88");
        assert_eq!(after(1), ["h3", "x"]);
        assert_eq!(after(2), ["h3"]);

        let h3 = toolchain("1.94", "\"h3\"");
        let scopes = "[[rust.scope]]\npath = \"a\"\n[[rust.scope]]\npath = \"b\"\n";
        for (bad, why) in [
            (toolchain("stable", "\"h3\""), "is not a version"),
            (toolchain("1", "\"h3\""), "is not a version"),
            (toolchain("1.+8", "\"h3\""), "is not a version"),
            (toolchain("1.8.0.1", "\"h3\""), "is not a version"),
            (toolchain("1.94", ""), "has an empty `features`"),
            (
                format!("{h3}{}", toolchain("1.94", "\"x\"")),
                "is there twice",
            ),
            (
                format!("{h3}{}", toolchain("1.95", "\"h3\"")),
                "\"h3\" twice",
            ),
            (
                format!("[rust.msrv-test]\nfeatures = [\"h3\"]\n{h3}"),
                "\"h3\" twice",
            ),
            (format!("{h3}{scopes}"), "more than one"),
            ("msrv-test = true\n".to_owned(), "invalid type"),
        ] {
            let err = parse(&bad).unwrap_err();
            assert!(err.contains(why), "{bad}: {err}");
        }
        assert!(parse(&format!("[rust.msrv-test]\n{scopes}")).is_ok());
    }

    #[test]
    fn rust_targets_takes_known_triples_each_once() {
        let parse = |value: &str| {
            Config::parse(&format!("version = 1\n[rust]\n{value}"))
                .map(|c| c.rust.unwrap().targets)
                .map_err(|e| e.to_string())
        };
        assert_eq!(parse(""), Ok(None));
        let entry = |triple: &str, tool| RustTarget {
            triple: triple.to_owned(),
            tool,
        };
        assert_eq!(
            parse(
                "targets = [\"aarch64-apple-darwin\", { triple = \"wasm32-wasip1\" }, \
                 { triple = \"x86_64-unknown-linux-musl\", tool = \"cross\" }]\n"
            ),
            Ok(Some(vec![
                entry("aarch64-apple-darwin", TargetTool::Cargo),
                entry("wasm32-wasip1", TargetTool::Cargo),
                entry("x86_64-unknown-linux-musl", TargetTool::Cross),
            ]))
        );
        for (bad, why) in [
            ("[]", "is empty"),
            ("[\"\"]", "is not a target rustup has"),
            ("[\"x86_64-linux-musl\"]", "is not a target rustup has"),
            (
                "[\"wasm32-wasip1\", { triple = \"wasm32-wasip1\", tool = \"cross\" }]",
                "is there twice",
            ),
            ("[{ tool = \"cross\" }]", "missing field `triple`"),
            (
                "[{ triple = \"wasm32-wasip1\", tool = \"zig\" }]",
                "unknown variant `zig`",
            ),
            (
                "[{ triple = \"wasm32-wasip1\", release = true }]",
                "unknown field `release`",
            ),
            ("[1]", "a target triple, or a table with `triple`"),
            ("\"wasm32-wasip1\"", "expected a sequence"),
        ] {
            let err = parse(&format!("targets = {bad}\n")).unwrap_err();
            assert!(err.contains(why), "{bad}: {err}");
        }
    }

    #[test]
    fn rust_powerset_takes_a_bool_or_each_feature() {
        let powerset = |value: &str| {
            Config::parse(&format!("version = 1\n[rust]\n{value}"))
                .map(|c| c.rust.unwrap().powerset)
                .map_err(|e| e.to_string())
        };
        assert_eq!(powerset(""), Ok(Powerset::Off));
        assert_eq!(powerset("powerset = false\n"), Ok(Powerset::Off));
        assert_eq!(powerset("powerset = true\n"), Ok(Powerset::Full));
        assert_eq!(
            powerset("powerset = \"each-feature\"\n"),
            Ok(Powerset::EachFeature)
        );
        for bad in ["powerset = \"full\"\n", "powerset = 1\n"] {
            let err = powerset(bad).unwrap_err();
            assert!(
                err.contains("true, false or \"each-feature\""),
                "{bad}: {err}"
            );
        }
        for value in [Powerset::Off, Powerset::Full, Powerset::EachFeature] {
            let json = serde_json::to_value(value).unwrap();
            assert_eq!(serde_json::from_value::<Powerset>(json).unwrap(), value);
        }
    }

    fn env(body: &str) -> Result<Config, String> {
        Config::parse(&format!("version = 1\n[env]\n{body}")).map_err(|e| e.to_string())
    }

    #[test]
    fn env_pass_names_host_variables_for_checks() {
        let config =
            env("pass = [\"PKG_CONFIG_PATH\", \"FFMPEG_DIR\"]\npass-secrets = [\"NPM_TOKEN\"]\n")
                .unwrap();
        assert_eq!(
            config.env.unwrap().names(),
            ["FFMPEG_DIR", "NPM_TOKEN", "PKG_CONFIG_PATH"]
        );
        assert!(env("pass = []\n").is_ok());
        let err = env("passthrough = [\"A\"]\n").unwrap_err();
        assert!(err.contains("unknown field"), "{err}");
    }

    #[test]
    fn env_pass_refuses_secret_looking_names_unless_listed_as_secrets() {
        for name in [
            "NPM_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "api_key",
            "DB_PASSWORD",
            "SSH_AUTH_SOCK",
            "GNUPGHOME",
            "GPG_TTY",
        ] {
            let err = env(&format!("pass = [\"{name}\"]\n")).unwrap_err();
            assert!(err.contains("env.pass-secrets"), "{name}: {err}");
            assert!(
                env(&format!("pass-secrets = [\"{name}\"]\n")).is_ok(),
                "{name} is allowed on purpose"
            );
        }
    }

    #[test]
    fn env_looks_secret_catches_common_credential_names_by_segment() {
        for name in [
            "GH_PAT",
            "gh_pat",
            "DB_PASS",
            "SMTP_PASS_FILE",
            "DB_PWD",
            "AWS_CREDS",
            "SENTRY_DSN",
            "DATABASE_URL",
            "TEST_DATABASE_URL",
            "SLACK_WEBHOOK_URL",
            "DISCORD_WEBHOOK",
        ] {
            assert!(env_looks_secret(name), "{name} looks like a credential");
        }
        for name in [
            "PATH",
            "PKG_CONFIG_PATH",
            "COMPASS",
            "BYPASS_CACHE",
            "PATTERN",
            "PWD",
            "PWDX",
            "DSNX",
            "FFMPEG_DIR",
        ] {
            assert!(
                !env_looks_secret(name),
                "{name} is matched on whole segments only"
            );
        }
    }

    #[test]
    fn env_pass_refuses_what_vibe_check_sets_or_relies_on() {
        for name in [
            "PATH",
            "HOME",
            "CI",
            "path",
            "RUSTFLAGS",
            "LC_ALL",
            "MISE_GLOBAL_CONFIG_FILE",
            "MISE_ENV",
            "GIT_CONFIG_COUNT",
            "GITHUB_OUTPUT",
            "GITHUB_TOKEN",
            "ACTIONS_RUNTIME_TOKEN",
            "RUNNER_TEMP",
        ] {
            for key in ["pass", "pass-secrets"] {
                let err = env(&format!("{key} = [\"{name}\"]\n")).unwrap_err();
                assert!(err.contains("sets or relies on"), "{key} {name}: {err}");
            }
        }
    }

    #[test]
    fn env_pass_takes_only_variable_names() {
        for name in ["", "1A", "A=B", "A B", "A-B"] {
            let err = env(&format!("pass = [\"{name}\"]\n")).unwrap_err();
            assert!(err.contains("not a variable name"), "{name:?}: {err}");
        }
        let err = env("pass = [\"X\"]\npass-secrets = [\"X\"]\n").unwrap_err();
        assert!(err.contains("list it once"), "{err}");
    }

    #[test]
    fn rust_coverage_takes_a_percentage_or_a_table() {
        let parse = |rust: &str| {
            Config::parse(&format!("version = 1\n[rust]\n{rust}\n"))
                .map(|c| c.rust.unwrap().coverage)
                .map_err(|e| e.to_string())
        };
        assert_eq!(parse(""), Ok(None));
        let whole = RustCoverage {
            lines: 98,
            ..RustCoverage::default()
        };
        assert_eq!(parse("coverage = 98"), Ok(Some(whole.clone())));
        assert_eq!(parse("coverage = { lines = 98 }"), Ok(Some(whole)));
        assert_eq!(
            parse(
                "[rust.coverage]\nlines = 98\npackages = [\"geo\"]\n\
                 ignore-filename-regex = \"/vendor/\""
            ),
            Ok(Some(RustCoverage {
                lines: 98,
                packages: Some(vec!["geo".to_owned()]),
                ignore_filename_regex: Some("/vendor/".to_owned()),
            }))
        );
        let scopes = |second: &str| {
            format!(
                "coverage = {{ lines = 9, packages = [\"p\"] }}\n\
                 [[rust.scope]]\npath = \"a\"\n[[rust.scope]]\npath = \"{second}\""
            )
        };
        parse(&scopes("./a")).unwrap();
        for (bad, why) in [
            ("coverage = 101", "not a percentage"),
            ("coverage = { lines = 101 }", "not a percentage"),
            ("coverage = 300", "a percentage, or a table"),
            ("coverage = -1", "a percentage, or a table"),
            ("coverage = \"98\"", "a percentage, or a table"),
            ("coverage = { packages = [\"p\"] }", "lines"),
            ("coverage = { lines = 9, package = [\"p\"] }", "package"),
            (
                "coverage = { lines = 9, packages = [] }",
                "empty `packages`",
            ),
            (&scopes("b"), "more than one"),
            (
                "coverage = { lines = 9, ignore-filename-regex = \"[\" }",
                "not closed",
            ),
        ] {
            let err = parse(bad).unwrap_err();
            assert!(err.contains(why), "{bad}: {err}");
        }
    }

    #[test]
    fn a_filename_regex_is_one_llvm_cov_compiles() {
        for good in [
            "/vendor/",
            "zz|/vendor/",
            r"\.gen\.rs$",
            "[^/]+_pb.rs$",
            "(a|b)?c",
            "[a-z_-]+",
            "[-a]",
            "[--]",
            "[-a-c]",
            "[+--]",
            "^(/x)*",
            "]",
        ] {
            assert_eq!(regex_problem(good), None, "{good}");
        }
        for bad in [
            "", "[", "[]", "[^]", "[]a]", "[z-a]", "[a[]", r"[\d]", "[a-c-e]", "[--a]", "[^--a]",
            "[---]", "(", ")", "()", "a|", "|a", "a||b", "(a|)", "*a", "^*a", "a**", "a+?",
            "(?:a)", "a{2}", r"\d", r"\bv\b", "a\\", "\u{e9}", "a\nb",
        ] {
            assert!(regex_problem(bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn the_schema_names_every_section_and_closes_objects() {
        let schema: serde_json::Value = serde_json::from_str(&Config::json_schema()).unwrap();
        let props = schema["properties"].as_object().unwrap();
        for key in [
            "version", "rust", "js", "python", "go", "repo", "waive", "baseline", "env",
        ] {
            assert!(props.contains_key(key), "schema lacks {key}");
        }
        assert_eq!(schema["additionalProperties"], serde_json::json!(false));
    }
}
