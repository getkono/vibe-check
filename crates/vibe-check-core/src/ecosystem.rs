//! Ecosystems, and detecting them from a repository's file list.
//!
//! Detection is a pure function of the tracked paths, so it is the same on
//! every machine and needs no filesystem access to test. A marker file is what
//! makes an ecosystem present: `Cargo.toml` for Rust, `package.json` for
//! JS/TS, `pyproject.toml` for Python, `go.mod` for Go.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use camino::{Utf8Component, Utf8Path, Utf8PathBuf};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::config::{Scope, path_components};

/// A language ecosystem vibe-check knows how to check, plus the repo-wide
/// section that is not tied to one language.
#[derive(
    Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum Ecosystem {
    /// Rust, detected by `Cargo.toml`.
    Rust,
    /// JavaScript and TypeScript, detected by `package.json`.
    Js,
    /// Python, detected by `pyproject.toml`.
    Python,
    /// Go, detected by `go.mod`.
    Go,
    /// Repository-wide hygiene: workflows, shell, TOML, typos, commits,
    /// dependencies. Always applicable, so never "detected".
    Repo,
}

impl Ecosystem {
    /// Every language ecosystem, in a fixed order. `Repo` is excluded because
    /// it is not detected.
    pub const LANGUAGES: [Self; 4] = [Self::Rust, Self::Js, Self::Python, Self::Go];

    /// The config section and check-id prefix for this ecosystem.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Js => "js",
            Self::Python => "python",
            Self::Go => "go",
            Self::Repo => "repo",
        }
    }

    /// The file whose presence marks this ecosystem, if it is detectable.
    #[must_use]
    pub const fn marker(self) -> Option<&'static str> {
        match self {
            Self::Rust => Some("Cargo.toml"),
            Self::Js => Some("package.json"),
            Self::Python => Some("pyproject.toml"),
            Self::Go => Some("go.mod"),
            Self::Repo => None,
        }
    }
}

impl fmt::Display for Ecosystem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What detection found: for each ecosystem, the directories holding a marker.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize)]
pub struct Detected {
    /// Ecosystem to the sorted set of directories (repository-relative, `.`
    /// for the root) where its marker file was found.
    pub roots: BTreeMap<Ecosystem, BTreeSet<Utf8PathBuf>>,
}

impl Detected {
    /// Whether the ecosystem was found anywhere.
    #[must_use]
    pub fn contains(&self, ecosystem: Ecosystem) -> bool {
        self.roots.contains_key(&ecosystem)
    }

    /// The first marker file found for an ecosystem, for error messages.
    #[must_use]
    pub fn evidence(&self, ecosystem: Ecosystem) -> Option<Utf8PathBuf> {
        marker_path(ecosystem, self.roots.get(&ecosystem)?.iter().next()?)
    }
}

/// The repository-relative path of an ecosystem's marker file in a detected
/// directory (`.` for the root), for error messages.
#[must_use]
pub fn marker_path(ecosystem: Ecosystem, dir: &Utf8Path) -> Option<Utf8PathBuf> {
    let marker = ecosystem.marker()?;
    Some(if dir == "." {
        Utf8PathBuf::from(marker)
    } else {
        dir.join(marker)
    })
}

/// Directories whose contents never mark an ecosystem: vendored or generated
/// trees, and tool-manager state (mise keeps `.mise/locks/<tool>/<version>/`
/// with the `pyproject.toml` of each pipx tool it pins), that happen to
/// contain a manifest.
const IGNORED_COMPONENTS: [&str; 5] = ["node_modules", "vendor", "target", ".venv", ".mise"];

/// Whether the go tool skips `dir` when expanding `./...` from the innermost
/// of `go_scopes` holding it (the root `.` when none does): a directory named
/// `testdata`, or one whose name begins with `_` or `.`, below that start. A
/// `go.mod` there is a fixture, not a module any Go check is meant to reach,
/// so it marks nothing (see `go help packages`).
///
/// The names count only below the start because the go tool only applies
/// them there: `./...` run inside a scope named `_tools` walks `_tools`, so a
/// `_tools/sub/go.mod` is a module that scope's checks stop short of, and
/// planning must see it to say so.
fn go_skips(dir: &Utf8Path, go_scopes: &[Scope]) -> bool {
    let parts = path_components(dir);
    let start = go_scopes
        .iter()
        .map(|s| path_components(&s.path))
        .filter(|scope| parts.starts_with(scope))
        .map(|scope| scope.len())
        .max()
        .unwrap_or(0);
    parts[start..].iter().any(|c| match c {
        Utf8Component::Normal(name) => {
            *name == "testdata" || name.starts_with('_') || name.starts_with('.')
        }
        _ => false,
    })
}

/// Detect ecosystems from repository-relative tracked paths.
///
/// Paths under `node_modules`, `vendor`, `target`, `.venv` or `.mise` are
/// ignored, and
/// so is anything the caller lists in `ignore_paths` (prefix match on whole
/// components). A `go.mod` in a directory `./...` skips (`testdata`, or a
/// `_`- or `.`-prefixed name) does not mark Go, where the names count only
/// below the innermost of `go_scopes` (the configured `[[go.scope]]` paths)
/// holding it, or below the root when none does.
#[must_use]
pub fn detect<'a>(
    paths: impl IntoIterator<Item = &'a Utf8Path>,
    ignore_paths: &[Utf8PathBuf],
    go_scopes: &[Scope],
) -> Detected {
    let mut detected = Detected::default();
    for path in paths {
        if path
            .components()
            .any(|c| IGNORED_COMPONENTS.contains(&c.as_str()))
            || ignore_paths.iter().any(|p| path.starts_with(p))
        {
            continue;
        }
        let Some(name) = path.file_name() else {
            continue;
        };
        for ecosystem in Ecosystem::LANGUAGES {
            if ecosystem.marker() == Some(name) {
                let dir = match path.parent() {
                    Some(parent) if !parent.as_str().is_empty() => parent.to_owned(),
                    _ => Utf8PathBuf::from("."),
                };
                if ecosystem == Ecosystem::Go && go_skips(&dir, go_scopes) {
                    continue;
                }
                detected.roots.entry(ecosystem).or_default().insert(dir);
            }
        }
    }
    detected
}

/// Directory names that hold test fixtures by convention. A manifest below
/// one is sample input for a test, not a unit of the repository.
pub const FIXTURE_DIRS: [&str; 3] = ["fixtures", "testdata", "__fixtures__"];

/// The fixture trees holding a detected marker directory, for `init` to list
/// in `ignore-paths` instead of scoping them.
///
/// A marker directory is a fixture when it lies under one of `excluded` (the
/// root Cargo workspace's `exclude` entries, repository-relative), which
/// yields that entry, or under a component named in [`FIXTURE_DIRS`], which
/// yields the path through the first such component. The root is never a
/// fixture. Only `init` consults this: at run time `ignore-paths` alone
/// decides, so an explicit configuration still governs.
#[must_use]
pub fn fixture_paths(detected: &Detected, excluded: &[Utf8PathBuf]) -> BTreeSet<Utf8PathBuf> {
    let mut fixtures = BTreeSet::new();
    for dir in detected.roots.values().flatten() {
        if dir == "." {
            continue;
        }
        if let Some(exclude) = excluded.iter().find(|e| dir.starts_with(e)) {
            fixtures.insert(exclude.clone());
            continue;
        }
        let mut prefix = Utf8PathBuf::new();
        for component in dir.components() {
            prefix.push(component);
            if FIXTURE_DIRS.contains(&component.as_str()) {
                fixtures.insert(prefix);
                break;
            }
        }
    }
    fixtures
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_trees_and_cargo_excludes_are_fixture_paths() {
        let files = paths(&[
            "Cargo.toml",
            "crates/a/Cargo.toml",
            "crates/a/tests/fixtures/sample-bun/package.json",
            "crates/a/tests/fixtures/sample-py/pyproject.toml",
            "bench/fixtures/go/go.mod",
            "web/__fixtures__/app/package.json",
            "samples/kit/package.json",
            "testdata/pyproject.toml",
            "web/package.json",
        ]);
        let detected = detect(files.iter().map(Utf8PathBuf::as_path), &[], &[]);
        let found = fixture_paths(&detected, &[Utf8PathBuf::from("samples")]);
        assert_eq!(
            found,
            BTreeSet::from(
                [
                    "bench/fixtures",
                    "crates/a/tests/fixtures",
                    "samples",
                    "testdata",
                    "web/__fixtures__",
                ]
                .map(Utf8PathBuf::from)
            )
        );
        let ignored: Vec<Utf8PathBuf> = found.into_iter().collect();
        let rest = detect(files.iter().map(Utf8PathBuf::as_path), &ignored, &[]);
        assert_eq!(
            rest.roots.keys().copied().collect::<Vec<_>>(),
            [Ecosystem::Rust, Ecosystem::Js]
        );
        assert_eq!(
            rest.roots[&Ecosystem::Js],
            BTreeSet::from([Utf8PathBuf::from("web")])
        );
    }

    #[test]
    fn a_fixture_name_that_is_not_a_whole_component_is_not_a_fixture() {
        let files = paths(&["my-fixtures/package.json", "testdata-gen/go.mod"]);
        let detected = detect(files.iter().map(Utf8PathBuf::as_path), &[], &[]);
        assert!(fixture_paths(&detected, &[]).is_empty());
    }

    fn paths(list: &[&str]) -> Vec<Utf8PathBuf> {
        list.iter().map(Utf8PathBuf::from).collect()
    }

    #[test]
    fn markers_detect_their_ecosystem_and_directory() {
        let files = paths(&["Cargo.toml", "web/package.json", "src/lib.rs", "go.mod"]);
        let detected = detect(files.iter().map(Utf8PathBuf::as_path), &[], &[]);
        assert!(detected.contains(Ecosystem::Rust));
        assert!(detected.contains(Ecosystem::Go));
        assert!(!detected.contains(Ecosystem::Python));
        assert_eq!(
            detected.roots[&Ecosystem::Js],
            BTreeSet::from([Utf8PathBuf::from("web")])
        );
        assert_eq!(
            detected.evidence(Ecosystem::Js).as_deref(),
            Some(Utf8Path::new("web/package.json"))
        );
        assert_eq!(
            detected.evidence(Ecosystem::Rust).as_deref(),
            Some(Utf8Path::new("Cargo.toml"))
        );
    }

    #[test]
    fn vendored_and_ignored_trees_do_not_count() {
        let files = paths(&[
            "node_modules/x/package.json",
            "vendor/go.mod",
            "fixtures/py/pyproject.toml",
            ".mise/locks/pipx-hyfetch/2.1.0/pyproject.toml",
            "tools/.mise/locks/x/1/package.json",
        ]);
        let detected = detect(
            files.iter().map(Utf8PathBuf::as_path),
            &[Utf8PathBuf::from("fixtures")],
            &[],
        );
        assert_eq!(detected, Detected::default());
    }

    #[test]
    fn go_modules_in_trees_dot_dot_dot_skips_do_not_count() {
        let files = paths(&[
            "go.mod",
            "testdata/go.mod",
            "pkg/testdata/fixture/go.mod",
            "_examples/go.mod",
            "internal/.cache/go.mod",
            "svc/go.mod",
            "testdata/package.json",
        ]);
        let detected = detect(files.iter().map(Utf8PathBuf::as_path), &[], &[]);
        assert_eq!(
            detected.roots[&Ecosystem::Go],
            BTreeSet::from([Utf8PathBuf::from("."), Utf8PathBuf::from("svc")])
        );
        assert_eq!(
            detected.roots[&Ecosystem::Js],
            BTreeSet::from([Utf8PathBuf::from("testdata")]),
            "only Go's `./...` skips these trees"
        );
    }

    #[test]
    fn go_skip_names_count_only_below_the_scope_holding_the_module() {
        let files = paths(&[
            "_tools/go.mod",
            "_tools/sub/go.mod",
            "_tools/testdata/go.mod",
            "_tools/sub/_x/go.mod",
            "_other/go.mod",
        ]);
        let scopes = [Scope {
            path: Utf8PathBuf::from("./_tools"),
        }];
        let detected = detect(files.iter().map(Utf8PathBuf::as_path), &[], &scopes);
        assert_eq!(
            detected.roots[&Ecosystem::Go],
            BTreeSet::from([Utf8PathBuf::from("_tools"), Utf8PathBuf::from("_tools/sub")]),
            "`./...` from `_tools` walks `_tools` itself; only names below it skip"
        );

        let unscoped = detect(files.iter().map(Utf8PathBuf::as_path), &[], &[]);
        assert!(
            !unscoped.contains(Ecosystem::Go),
            "with no scope `./...` starts at the root, which skips `_tools`"
        );
    }
}
