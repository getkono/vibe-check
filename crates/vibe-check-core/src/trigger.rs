//! Which checks a local change is worth running, for `run --changed`.
//!
//! A check's cache key covers everything its tool could read, which for a
//! compiler is the whole repository ([`Inputs::Repository`]): right for reusing
//! a pass, and useless for a git hook, where one line in `README.md` would run
//! every test. A trigger is the narrower and *approximate* answer to "should
//! this check run at all": the files whose change usually changes its result.
//! A test that reads `README.md` is not triggered by editing it, unless the
//! configuration says so.
//!
//! Being approximate, a trigger decides only what a local run skips. CI refuses
//! `--changed`, no trigger enters a cache key, and a check a trigger leaves out
//! is reported as skipped, never as passed.
//!
//! In order, a check is triggered by:
//!
//! 1. any change to `vibe-check.toml`, which says what every check does;
//! 2. the globs the configuration gives it: `trigger` on a `[[repo.command]]`
//!    or `[[repo.freshness]]`, or its entry in `[trigger]`;
//! 3. without those, its [`Inputs::Files`] where it has them, the files of its
//!    language where it reads the whole repository, and any file at all for a
//!    check that belongs to no language.
//!
//! Git lists a submodule as one path, so what changed in it is not known
//! ([`ChangedPaths::directories`]). Without globs of its own, a check that may
//! read files there is triggered: every one but `repo.commits` and those that
//! are given their files. Globs are compared with the submodule's path, as
//! with any other.
//!
//! `repo.commits` reads commits rather than files, so a change that holds any
//! triggers it. What a triggered check requires (`js.install`) runs too.

use std::collections::{BTreeMap, BTreeSet};

use camino::{Utf8Path, Utf8PathBuf};

use crate::catalogue::{CheckDef, Inputs};
use crate::config::{Config, FILE_NAME, leak_matches};
use crate::ecosystem::Ecosystem;
use crate::plan::PlannedCheck;

const RUST: &[&str] = &[
    "*.rs",
    "Cargo.toml",
    "Cargo.lock",
    "**/.cargo/*",
    "**/.config/nextest.toml",
    "rust-toolchain",
    "rust-toolchain.toml",
    "rustfmt.toml",
    ".rustfmt.toml",
    "clippy.toml",
    ".clippy.toml",
    "deny.toml",
    ".deny.toml",
];

const JS: &[&str] = &[
    "*.js",
    "*.jsx",
    "*.mjs",
    "*.cjs",
    "*.ts",
    "*.tsx",
    "*.mts",
    "*.cts",
    "*.vue",
    "*.svelte",
    "*.astro",
    "*.css",
    "*.scss",
    "*.html",
    "*.graphql",
    "*.gql",
    "*.json",
    "*.jsonc",
    "*.snap",
    "bun.lock",
    "bun.lockb",
    "bunfig.toml",
    "pnpm-lock.yaml",
    "pnpm-workspace.yaml",
    "yarn.lock",
    ".npmrc",
    ".nvmrc",
    ".node-version",
    ".bun-version",
    ".editorconfig",
];

const PYTHON: &[&str] = &[
    "*.py",
    "*.pyi",
    "*.ipynb",
    "pyproject.toml",
    "uv.lock",
    "uv.toml",
    "ruff.toml",
    ".ruff.toml",
    "ty.toml",
    "mypy.ini",
    ".mypy.ini",
    "pyrightconfig.json",
    "pytest.ini",
    "tox.ini",
    "setup.cfg",
    ".python-version",
];

const GO: &[&str] = &[
    "*.go",
    "*.s",
    "*.c",
    "*.h",
    "go.mod",
    "go.sum",
    "go.work",
    "go.work.sum",
    ".golangci.*",
];

/// The manifests and lockfiles a dependency scan reads.
const DEPENDENCIES: &[&str] = &[
    "Cargo.toml",
    "Cargo.lock",
    "package.json",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "bun.lock",
    "bun.lockb",
    "pnpm-lock.yaml",
    "yarn.lock",
    "pyproject.toml",
    "uv.lock",
    "poetry.lock",
    "Pipfile.lock",
    "requirements*.txt",
    "go.mod",
    "go.sum",
];

/// The paths a change holds, as git lists them.
#[derive(Clone, PartialEq, Eq, Default, Debug)]
pub struct ChangedPaths {
    /// Every path that changed, both sides of a rename.
    pub paths: BTreeSet<Utf8PathBuf>,
    /// Those of `paths` that stand for a directory git lists nothing inside:
    /// a submodule, on either side of the change, so one it removed too, and
    /// a link to a directory or a repository of its own that is there now.
    pub directories: BTreeSet<Utf8PathBuf>,
}

impl ChangedPaths {
    /// Whether one of them is an input of a check in `scope` that reads
    /// `inputs`.
    #[must_use]
    pub fn touch(&self, inputs: &Inputs, scope: &Utf8Path) -> bool {
        self.paths.iter().any(|p| inputs.matches(scope, p))
            || self
                .directories
                .iter()
                .any(|p| inputs.matches_directory(scope, p))
    }
}

/// What a local run was asked to look at.
#[derive(Clone, Copy, Debug)]
pub struct Change<'a> {
    /// The files that changed.
    pub changed: &'a ChangedPaths,
    /// Whether it holds commits, as a range does and a commit still being
    /// made does not.
    pub commits: bool,
}

/// Whether `path`, relative to the repository root, matches `pattern`.
///
/// A pattern without `/` matches a file of that name in any directory. One with
/// `/` matches the whole path from the root, where a component `**` is any
/// number of directories. Within a component `*` is any text and `?` one
/// character.
#[must_use]
pub fn glob_matches(pattern: &str, path: &Utf8Path) -> bool {
    fn from_root(pattern: &[&str], path: &[&str]) -> bool {
        match pattern.split_first() {
            None => path.is_empty(),
            Some((&"**", rest)) => (0..=path.len()).any(|n| from_root(rest, &path[n..])),
            Some((first, rest)) => path
                .split_first()
                .is_some_and(|(name, below)| leak_matches(first, name) && from_root(rest, below)),
        }
    }
    let parts: Vec<&str> = path.as_str().split('/').collect();
    if pattern.contains('/') {
        from_root(&pattern.split('/').collect::<Vec<_>>(), &parts)
    } else {
        parts.last().is_some_and(|name| leak_matches(pattern, name))
    }
}

/// Whether `pattern` is one [`glob_matches`] reads as its author meant it. It
/// refuses what could never match a path (a leading or trailing `/`, `..`) and
/// the syntax of other glob dialects, which would match nothing without a word.
#[must_use]
pub fn valid_glob(pattern: &str) -> bool {
    !pattern.starts_with('!')
        && !pattern.contains(|c: char| matches!(c, '\\' | '[' | ']' | '{' | '}') || c.is_control())
        && pattern
            .split('/')
            .all(|part| !matches!(part, "" | "." | ".."))
}

/// The globs the configuration gives `def`, where it gives any.
fn configured<'c>(config: &'c Config, def: &CheckDef) -> Option<&'c [String]> {
    if let Some(repo) = &config.repo {
        if let Some(name) = def.check.strip_prefix("repo.command.") {
            let command = repo.command.iter().find(|c| c.name == name)?;
            return command.trigger.as_deref();
        }
        if let Some(name) = def.check.strip_prefix("repo.freshness.") {
            let freshness = repo.freshness.iter().find(|f| f.name == name)?;
            return freshness.trigger.as_deref();
        }
    }
    let of = |id: &str| config.trigger.get(id).map(Vec::as_slice);
    of(&def.instance_id()).or_else(|| of(&def.check))
}

/// Whether `changed` triggers `def` when nothing is configured.
fn built_in(def: &CheckDef, changed: &ChangedPaths) -> bool {
    let patterns = match (&def.inputs, def.ecosystem) {
        (Inputs::Files { .. }, _) | (Inputs::Repository, Ecosystem::Repo) => {
            return changed.touch(&def.inputs, &def.scope);
        }
        (Inputs::CommitRange, _) => return false,
        (Inputs::Uncacheable, Ecosystem::Repo) => DEPENDENCIES,
        (_, Ecosystem::Rust) => RUST,
        (_, Ecosystem::Js) => JS,
        (_, Ecosystem::Python) => PYTHON,
        (_, Ecosystem::Go) => GO,
    };
    // A submodule can hold any of these files, such as a path dependency.
    !changed.directories.is_empty()
        || changed
            .paths
            .iter()
            .any(|path| patterns.iter().any(|p| glob_matches(p, path)))
}

/// Why `change` does not trigger `def`; `None` when it does.
fn why_untouched(config: &Config, def: &CheckDef, change: Change<'_>) -> Option<&'static str> {
    if def.inputs == Inputs::CommitRange {
        return (!change.commits).then_some("it holds no commit");
    }
    let paths = &change.changed.paths;
    if paths.is_empty() {
        return Some("no file changed");
    }
    if paths.iter().any(|p| p == FILE_NAME) {
        return None;
    }
    match configured(config, def) {
        Some(globs) => (!paths
            .iter()
            .any(|p| globs.iter().any(|g| glob_matches(g, p))))
        .then_some("no changed file matches its `trigger`"),
        None => {
            (!built_in(def, change.changed)).then_some("no changed file is of a kind it checks")
        }
    }
}

/// The planned checks `change` does not touch, by instance id, each with the
/// reason. A check that one it does touch requires is not among them.
#[must_use]
pub fn untouched(
    config: &Config,
    planned: &[PlannedCheck],
    change: Change<'_>,
) -> BTreeMap<String, String> {
    let mut out: BTreeMap<String, String> = planned
        .iter()
        .filter_map(|p| {
            let why = why_untouched(config, &p.def, change)?;
            Some((
                p.def.instance_id(),
                format!("untouched by this change: {why} (--changed)"),
            ))
        })
        .collect();
    loop {
        let before = out.len();
        for p in planned {
            if !out.contains_key(&p.def.instance_id()) {
                for required in &p.def.requires {
                    out.remove(required);
                }
            }
        }
        if out.len() == before {
            return out;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalogue;

    /// The ids `paths` triggers, of every check `config` enables.
    fn touched(config: &str, paths: &[&str]) -> Vec<String> {
        touched_with(config, paths, &[])
    }

    /// [`touched`], where `directories` changed too.
    fn touched_with(config: &str, paths: &[&str], directories: &[&str]) -> Vec<String> {
        let config = Config::parse(config).unwrap();
        let planned: Vec<PlannedCheck> = catalogue::build(&config)
            .into_iter()
            .map(|def| PlannedCheck {
                def,
                baseline: false,
                touched: None,
            })
            .collect();
        let changed = ChangedPaths {
            paths: paths
                .iter()
                .chain(directories)
                .map(Utf8PathBuf::from)
                .collect(),
            directories: directories.iter().map(Utf8PathBuf::from).collect(),
        };
        let change = Change {
            changed: &changed,
            commits: false,
        };
        let untouched = untouched(&config, &planned, change);
        planned
            .iter()
            .map(|p| p.def.instance_id())
            .filter(|id| !untouched.contains_key(id))
            .collect()
    }

    #[test]
    fn globs_match_names_anywhere_and_paths_from_the_root() {
        for (pattern, path, matches) in [
            ("*.rs", "src/lib.rs", true),
            ("*.rs", "lib.rs", true),
            ("*.rs", "src/lib.rsx", false),
            ("*.rs", "a.rs/readme", false),
            ("Cargo.toml", "crates/a/Cargo.toml", true),
            ("docs/requirements.md", "docs/requirements.md", true),
            ("docs/requirements.md", "a/docs/requirements.md", false),
            ("docs/*", "docs/a/b.md", false),
            ("docs/**", "docs/a/b.md", true),
            ("docs/**/*.md", "docs/b.md", true),
            ("docs/**/*.md", "docs/a/c/b.md", true),
            ("**/.cargo/*", ".cargo/config.toml", true),
            ("**/.cargo/*", "a/.cargo/config.toml", true),
            ("**", "a/b", true),
            ("v?.txt", "v1.txt", true),
            ("v?.txt", "v12.txt", false),
        ] {
            assert_eq!(
                glob_matches(pattern, Utf8Path::new(path)),
                matches,
                "{pattern} against {path}"
            );
            assert!(valid_glob(pattern), "{pattern}");
        }
        for pattern in [
            "", "/a", "a/", "a//b", "../a", "./a", "!a", "[ab]", "*.{a,b}", "a\\b", "a\nb",
        ] {
            assert!(!valid_glob(pattern), "{pattern:?}");
        }
    }

    #[test]
    fn a_language_is_triggered_by_its_own_files_and_not_by_prose() {
        let all = "version = 1\n[rust]\nmsrv = \"both\"\n[js]\n[python]\n[go]\n";
        for (path, ecosystem) in [
            ("src/lib.rs", "rust"),
            (".cargo/config.toml", "rust"),
            ("rust-toolchain.toml", "rust"),
            ("clippy.toml", "rust"),
            ("web/src/app.tsx", "js"),
            ("tool/main.py", "python"),
            ("cmd/main.go", "go"),
        ] {
            let ids = touched(all, &[path]);
            let config = Config::parse(all).unwrap();
            for def in catalogue::build(&config) {
                if def.ecosystem != Ecosystem::Repo {
                    assert_eq!(
                        ids.contains(&def.instance_id()),
                        def.ecosystem.as_str() == ecosystem,
                        "{path}: {}",
                        def.check
                    );
                }
            }
        }
        assert_eq!(touched(all, &["README.md"]), ["repo.typos"]);
        assert!(touched(all, &[]).is_empty());
    }

    #[test]
    fn the_configuration_file_triggers_everything_that_reads_files() {
        let config = "version = 1\n[rust]\n[repo]\n[[repo.command]]\nname = \"a\"\n\
                      command = [\"a\"]\ntrigger = [\"x\"]\n";
        let all = catalogue::build(&Config::parse(config).unwrap()).len();
        let ids = touched(config, &["vibe-check.toml"]);
        assert_eq!(ids.len(), all - 1, "{ids:?}");
        assert!(!ids.contains(&"repo.commits".to_owned()));
        // Only the root one is the configuration.
        assert!(!touched(config, &["a/vibe-check.toml"]).contains(&"rust.test".to_owned()));
    }

    #[test]
    fn a_submodule_triggers_every_check_that_may_read_files_in_it() {
        let config = "version = 1\n[rust]\n[js]\n[python]\n[go]\n[repo]\n\
                      actions = [\"actionlint\", \"zizmor\"]\n\
                      shell = [\"shellcheck\", \"shfmt\"]\n";
        let ids = touched_with(config, &[], &["sub"]);
        let left_out: Vec<String> = catalogue::build(&Config::parse(config).unwrap())
            .iter()
            .map(CheckDef::instance_id)
            .filter(|id| !ids.contains(id))
            .collect();
        assert_eq!(
            left_out,
            [
                "repo.commits",
                "repo.shellcheck",
                "repo.shfmt",
                "repo.taplo"
            ]
        );
        // A file of that name triggers none of them.
        assert_eq!(touched(config, &["sub"]), ["repo.typos"]);
    }

    #[test]
    fn a_submodule_is_held_to_the_scope_and_the_configured_trigger() {
        let scoped = "version = 1\n[go]\n[[go.scope]]\npath = \"a\"\n\
                      [[go.scope]]\npath = \"b\"\n";
        let ids = touched_with(scoped, &[], &["a/sub"]);
        assert!(ids.contains(&"go.fmt@a".to_owned()), "{ids:?}");
        assert!(!ids.contains(&"go.fmt@b".to_owned()), "{ids:?}");
        // What compiles may depend on a path outside its scope.
        assert!(ids.contains(&"go.test@b".to_owned()), "{ids:?}");

        let with =
            |glob: &str| format!("version = 1\n[go]\n[trigger]\n\"go.fmt\" = [\"{glob}\"]\n");
        let fmt = "go.fmt".to_owned();
        assert!(!touched_with(&with("*.go"), &[], &["sub"]).contains(&fmt));
        assert!(touched_with(&with("sub/**"), &[], &["sub"]).contains(&fmt));
    }

    #[test]
    fn a_dependency_scan_is_triggered_by_a_lockfile() {
        let scan = "repo.dependable".to_owned();
        assert!(touched("version = 1\n", &["a/uv.lock"]).contains(&scan));
        assert!(!touched("version = 1\n", &["a/uv.py"]).contains(&scan));
    }

    #[test]
    fn a_configured_trigger_replaces_the_built_in_one() {
        let config = "version = 1\n[rust]\n[[rust.scope]]\npath = \"a\"\n\
                      [[rust.scope]]\npath = \"b\"\n\
                      [trigger]\n\"rust.test\" = [\"*.rs\", \"docs/spec.md\"]\n\
                      \"rust.test@b\" = [\"b/**\"]\n";
        let tests = |path: &str| -> Vec<String> {
            let mut ids = touched(config, &[path]);
            ids.retain(|id| id.starts_with("rust.test"));
            ids
        };
        assert_eq!(tests("docs/spec.md"), ["rust.test@a"]);
        assert_eq!(tests("b/notes"), ["rust.test@b"]);
        assert!(tests("Cargo.lock").is_empty());
        assert!(touched(config, &["Cargo.lock"]).contains(&"rust.clippy@a".to_owned()));
    }

    #[test]
    fn what_a_touched_check_requires_is_touched() {
        let config = "version = 1\n[js]\n[trigger]\n\"js.test\" = [\"data/*.csv\"]\n";
        assert_eq!(
            touched(config, &["data/a.csv"]),
            ["js.install", "js.test", "repo.typos"]
        );
    }
}
