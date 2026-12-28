//! `vibe-check init`: an explicit configuration for what was detected.
//!
//! Every choice is written out, defaults included, so the file a repository
//! commits says what runs rather than relying on what this build defaults to.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use camino::{Utf8Component, Utf8Path, Utf8PathBuf};

use crate::config::{JsTest, PackageManager, VERSION};
use crate::ecosystem::{Detected, Ecosystem};

/// Every package manager, in the order a tie between them is broken.
const PACKAGE_MANAGERS: [PackageManager; 3] = [
    PackageManager::Bun,
    PackageManager::Pnpm,
    PackageManager::Npm,
];

/// The configuration value naming a package manager.
const fn package_manager_name(pm: PackageManager) -> &'static str {
    match pm {
        PackageManager::Bun => "bun",
        PackageManager::Pnpm => "pnpm",
        PackageManager::Npm => "npm",
    }
}

/// The package manager whose lockfile has this file name, if any.
#[must_use]
pub fn lockfile_package_manager(file_name: &str) -> Option<PackageManager> {
    match file_name {
        "bun.lock" | "bun.lockb" => Some(PackageManager::Bun),
        "pnpm-lock.yaml" => Some(PackageManager::Pnpm),
        "package-lock.json" => Some(PackageManager::Npm),
        _ => None,
    }
}

/// The package manager a `package.json`'s `packageManager` field names
/// (`"pnpm@9.1.0"`), from the file's text. `None` when the text does not
/// parse, has no such field, or names a manager vibe-check does not support.
#[must_use]
pub fn package_manager_field(package_json: &str) -> Option<PackageManager> {
    let value: serde_json::Value = serde_json::from_str(package_json).ok()?;
    let field = value.get("packageManager")?.as_str()?;
    let name = field.split_once('@').map_or(field, |(name, _)| name);
    PACKAGE_MANAGERS
        .into_iter()
        .find(|pm| package_manager_name(*pm) == name.trim())
}

/// The JS directories `init` configures: the root alone when it has a
/// `package.json` (it covers the tree, so no scope is written), otherwise
/// each directory holding one, matching the `[[js.scope]]` entries written.
#[must_use]
pub fn js_units(detected: &Detected) -> Vec<Utf8PathBuf> {
    let Some(dirs) = detected.roots.get(&Ecosystem::Js) else {
        return Vec::new();
    };
    let root = Utf8PathBuf::from(".");
    if dirs.contains(&root) {
        vec![root]
    } else {
        dirs.iter().cloned().collect()
    }
}

/// The `test` script `npm init` writes, which fails on purpose. A package
/// carrying it has no tests.
const NPM_PLACEHOLDER_TEST: &str = "Error: no test specified";

/// Whether a `package.json`, from its text, has a `test` script that
/// `js.test` can run. `false` when the text does not parse, has no
/// `scripts.test` string, or that string is blank or the placeholder
/// `npm init` writes (`echo "Error: no test specified" && exit 1`).
///
/// Decided per package, so a caller can choose `js.test` for each scope.
#[must_use]
pub fn has_test_script(package_json: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(package_json) else {
        return false;
    };
    value
        .get("scripts")
        .and_then(|s| s.get("test"))
        .and_then(serde_json::Value::as_str)
        .is_some_and(|script| !script.trim().is_empty() && !script.contains(NPM_PLACEHOLDER_TEST))
}

/// The `js.test` values `init` writes, and why when one is not the default.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct JsTestChoice {
    /// The value written to `js.test`.
    pub test: JsTest,
    /// Scopes written with their own `test = "none"` because they have no
    /// test script while others do. Empty when `test` suits every unit.
    pub none_in: Vec<Utf8PathBuf>,
    /// Why some unit's tests are off, written as a comment above `js.test`
    /// and printed by `init`. `None` when every unit has a test script.
    pub note: Option<String>,
}

/// Choose `js.test` for the JS units `init` configures (see [`js_units`]),
/// with `package_json` the text of each unit's manifest keyed by unit
/// directory. A unit with no entry there counts as having no test script.
///
/// `"script"` runs `<pm> run test`, which fails where there is no `test`
/// script (see [`has_test_script`]). So `js.test` is `"script"` when any unit
/// has one, and each scope without one gets its own `test = "none"`; when no
/// unit has one it is `"none"`. Either way a note names the units without.
#[must_use]
pub fn choose_js_test(
    units: &[Utf8PathBuf],
    package_json: &BTreeMap<Utf8PathBuf, String>,
) -> JsTestChoice {
    let missing: Vec<Utf8PathBuf> = units
        .iter()
        .filter(|unit| {
            !package_json
                .get(*unit)
                .is_some_and(|text| has_test_script(text))
        })
        .cloned()
        .collect();
    if missing.is_empty() {
        return JsTestChoice::default();
    }
    let manifests = missing
        .iter()
        .map(|unit| manifest(unit))
        .collect::<Vec<_>>()
        .join(", ");
    // Only some units lack a script: `[js]` keeps `"script"` for the rest,
    // and each of these scopes turns its own tests off.
    let (test, none_in, subject, undo) = if missing.len() < units.len() {
        (
            JsTest::Script,
            missing,
            "the scopes below set test = \"none\"",
            "remove that scope's test = \"none\"",
        )
    } else {
        (
            JsTest::None,
            Vec::new(),
            "js.test is \"none\"",
            "set test = \"script\"",
        )
    };
    let note = format!(
        "{subject} because {manifests} has no `test` script (the `npm init` placeholder \
         counts as none). Add a `test` script and {undo} to run it"
    );
    JsTestChoice {
        test,
        none_in,
        note: Some(note),
    }
}

/// What `init` writes for `[js]`, and what it has to say about how it chose.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct JsChoice {
    /// The value written to `js.package-manager`.
    pub package_manager: PackageManager,
    /// Scopes written with their own `package-manager`, because the evidence
    /// for them names another manager than `package_manager`.
    pub scope_package_managers: BTreeMap<Utf8PathBuf, PackageManager>,
    /// Notes for the user: scopes that disagree, or several lockfiles in one
    /// directory. Empty when the evidence was unambiguous.
    pub notes: Vec<String>,
    /// The value written to `js.test`. [`choose_js_package_manager`] leaves
    /// it at the default; `init` sets it from [`choose_js_test`].
    pub test: JsTestChoice,
}

/// `dir` and each directory above it, innermost first, ending at `.`.
fn self_and_ancestors(dir: &Utf8Path) -> Vec<Utf8PathBuf> {
    let mut out = Vec::new();
    let mut current = Some(dir);
    while let Some(d) = current {
        if d.as_str().is_empty() || d == "." {
            break;
        }
        out.push(d.to_owned());
        current = d.parent();
    }
    out.push(Utf8PathBuf::from("."));
    out
}

/// Choose `js.package-manager` for the JS units `init` configures (see
/// [`js_units`]).
///
/// Each unit takes the manager of the lockfile in its directory, or failing
/// that in the nearest directory above it holding one, among the
/// repository-relative `tracked` paths. A unit with no lockfile falls back to
/// the `packageManager` field of its `package.json`, whose text `package_json`
/// holds keyed by unit directory. A directory holding lockfiles of several
/// managers takes the one the field names, else the first of bun, pnpm, npm,
/// and is noted. When units disagree, `js.package-manager` takes the most
/// common choice (ties in that same order), each unit whose evidence names
/// another manager gets it as its own `package-manager`, and the disagreement
/// is noted. A unit with no evidence follows `js.package-manager`. With no
/// evidence at all the choice is bun, the default.
#[must_use]
pub fn choose_js_package_manager<'a>(
    tracked: impl IntoIterator<Item = &'a Utf8Path>,
    units: &[Utf8PathBuf],
    package_json: &BTreeMap<Utf8PathBuf, String>,
) -> JsChoice {
    let mut lockfiles: BTreeMap<Utf8PathBuf, Vec<(PackageManager, Utf8PathBuf)>> = BTreeMap::new();
    for path in tracked {
        let Some(pm) = path.file_name().and_then(lockfile_package_manager) else {
            continue;
        };
        let dir = match path.parent() {
            Some(parent) if !parent.as_str().is_empty() => parent.to_owned(),
            _ => Utf8PathBuf::from("."),
        };
        lockfiles
            .entry(dir)
            .or_default()
            .push((pm, path.to_owned()));
    }

    let mut notes = Vec::new();
    // Unit directory to the manager chosen for it and the evidence.
    let mut chosen: Vec<(&Utf8PathBuf, PackageManager, String)> = Vec::new();
    for unit in units {
        let field = package_json
            .get(unit)
            .and_then(|text| package_manager_field(text));
        let found = self_and_ancestors(unit)
            .into_iter()
            .find_map(|dir| lockfiles.get(&dir));
        let Some(found) = found else {
            if let Some(pm) = field {
                chosen.push((unit, pm, format!("`packageManager` in {}", manifest(unit))));
            }
            continue;
        };
        let kinds: Vec<PackageManager> = PACKAGE_MANAGERS
            .into_iter()
            .filter(|pm| found.iter().any(|(f, _)| f == pm))
            .collect();
        let pm = match field {
            Some(f) if kinds.contains(&f) => f,
            _ => kinds[0],
        };
        let evidence = found
            .iter()
            .filter(|(f, _)| *f == pm)
            .map(|(_, path)| path.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        if kinds.len() > 1 {
            let all = found
                .iter()
                .map(|(_, path)| path.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            notes.push(format!(
                "JS scope `{unit}` has lockfiles for more than one package manager ({all}); \
                 chose {} from {evidence}",
                package_manager_name(pm)
            ));
        }
        chosen.push((unit, pm, evidence));
    }

    let counts: Vec<(PackageManager, usize)> = PACKAGE_MANAGERS
        .into_iter()
        .map(|pm| (pm, chosen.iter().filter(|(_, c, _)| *c == pm).count()))
        .collect();
    // `max_by_key` keeps the last maximum, so scan in reverse to keep the
    // first in tie-break order.
    let package_manager = counts
        .iter()
        .rev()
        .filter(|(_, n)| *n > 0)
        .max_by_key(|(_, n)| *n)
        .map_or(PackageManager::default(), |(pm, _)| *pm);
    let scope_package_managers: BTreeMap<Utf8PathBuf, PackageManager> = chosen
        .iter()
        .filter(|(_, pm, _)| *pm != package_manager)
        .map(|(unit, pm, _)| ((*unit).clone(), *pm))
        .collect();
    if !scope_package_managers.is_empty() {
        let each = chosen
            .iter()
            .map(|(unit, pm, evidence)| {
                format!("`{unit}` uses {} ({evidence})", package_manager_name(*pm))
            })
            .collect::<Vec<_>>()
            .join("; ");
        notes.push(format!(
            "JS scopes disagree on the package manager: {each}. init wrote \"{}\" to \
             `js.package-manager` and set `package-manager` on each scope that uses another",
            package_manager_name(package_manager)
        ));
    }
    JsChoice {
        package_manager,
        scope_package_managers,
        notes,
        test: JsTestChoice::default(),
    }
}

fn manifest(unit: &Utf8Path) -> String {
    if unit == "." {
        "package.json".to_owned()
    } else {
        format!("{unit}/package.json")
    }
}

/// Write a `[[<section>.scope]]` for each unit, followed by whatever `keys`
/// returns for its directory (a `[[js.scope]]`'s overrides).
fn scopes(
    out: &mut String,
    section: &str,
    detected: &Detected,
    ecosystem: Ecosystem,
    keys: &dyn Fn(&Utf8Path) -> String,
) {
    let Some(dirs) = detected.roots.get(&ecosystem) else {
        return;
    };
    // A root manifest covers the tree (a Cargo workspace, a JS workspace);
    // without one, each directory with a manifest is its own unit. Go is the
    // exception: `./...` stops at a nested `go.mod`, so every module is its own
    // scope, the root included, and planning rejects one that is not. A lone
    // root module needs none: a section with no scope already means the root.
    let root = dirs.contains(&Utf8PathBuf::from("."));
    if root && (ecosystem != Ecosystem::Go || dirs.len() == 1) {
        return;
    }
    for dir in dirs {
        let _ = write!(
            out,
            "\n[[{section}.scope]]\npath = \"{dir}\"\n{}",
            keys(dir)
        );
    }
}

/// The root Cargo workspace's `exclude` entries, repository-relative, from the
/// text of the root `Cargo.toml`.
///
/// Best effort, because it only shapes the file `init` proposes: a manifest
/// that does not parse, or has no `[workspace] exclude`, yields nothing. An
/// entry is dropped when it holds a glob character, is absolute, climbs with
/// `..`, or names the root, since none of those is a directory prefix
/// `ignore-paths` can hold. `./` and trailing separators are normalised away,
/// because `ignore-paths` matches whole components.
#[must_use]
pub fn cargo_workspace_excludes(manifest: &str) -> Vec<Utf8PathBuf> {
    let Ok(table) = manifest.parse::<toml::Table>() else {
        return Vec::new();
    };
    let Some(entries) = table
        .get("workspace")
        .and_then(|w| w.get("exclude"))
        .and_then(toml::Value::as_array)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.iter().filter_map(toml::Value::as_str) {
        if entry.contains(['*', '?', '[']) {
            continue;
        }
        let mut path = Utf8PathBuf::new();
        let mut usable = true;
        for component in Utf8Path::new(entry).components() {
            match component {
                Utf8Component::Normal(name) => path.push(name),
                Utf8Component::CurDir => {}
                _ => usable = false,
            }
        }
        if usable && !path.as_str().is_empty() && !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

/// The configuration file for a repository with these ecosystems, listing
/// `fixtures` (see [`crate::ecosystem::fixture_paths`]) in `ignore-paths`.
/// `detected` is expected to have been detected with `fixtures` ignored, so
/// that no fixture is also scoped. `js` is the package manager chosen by
/// [`choose_js_package_manager`], whose notes are written as comments above
/// that key, and the test choice from [`choose_js_test`], whose note is
/// written as a comment above `test`.
#[must_use]
pub fn config_for(detected: &Detected, fixtures: &BTreeSet<Utf8PathBuf>, js: &JsChoice) -> String {
    let mut out = format!(
        "# vibe-check configuration. Every key is documented by `vibe-check schema`.\n\
         version = {VERSION}\n"
    );
    if !fixtures.is_empty() {
        out.push_str(
            "\n# Test fixtures and Cargo-excluded trees: their manifests are sample\n\
             # input, not part of this repository's build, so they mark no ecosystem.\n\
             ignore-paths = [\n",
        );
        for path in fixtures {
            let _ = writeln!(out, "  {},", toml::Value::from(path.as_str()));
        }
        out.push_str("]\n");
    }
    if detected.contains(Ecosystem::Rust) {
        out.push_str(
            "\n[rust]\nfmt = true\nclippy = true\ntest = \"nextest\"\nfeatures = \"all\"\n\
             docs = true\ndeny = true\nadvisories = true\nmsrv = false\nsemver = false\n\
             powerset = false\nmutants = false\nunused-deps = false\n",
        );
        scopes(&mut out, "rust", detected, Ecosystem::Rust, &no_keys);
    }
    if detected.contains(Ecosystem::Js) {
        out.push_str("\n[js]\n");
        for note in &js.notes {
            for line in note.lines() {
                let _ = writeln!(out, "# note: {line}");
            }
        }
        let _ = write!(
            out,
            "package-manager = \"{}\"\ncheck = \"biome\"\ntypecheck = \"tsc\"\n",
            package_manager_name(js.package_manager)
        );
        if let Some(note) = &js.test.note {
            for line in note.lines() {
                let _ = writeln!(out, "# note: {line}");
            }
        }
        let _ = writeln!(out, "test = \"{}\"", js_test_name(js.test.test));
        let overrides = |dir: &Utf8Path| {
            let mut keys = String::new();
            if let Some(pm) = js.scope_package_managers.get(dir) {
                let _ = writeln!(keys, "package-manager = \"{}\"", package_manager_name(*pm));
            }
            if js.test.none_in.iter().any(|d| d == dir) {
                let _ = writeln!(keys, "test = \"{}\"", js_test_name(JsTest::None));
            }
            keys
        };
        scopes(&mut out, "js", detected, Ecosystem::Js, &overrides);
    }
    if detected.contains(Ecosystem::Python) {
        out.push_str(
            "\n[python]\nmanager = \"uv\"\ncheck = \"ruff\"\ntypecheck = \"none\"\n\
             test = \"pytest\"\n",
        );
        scopes(&mut out, "python", detected, Ecosystem::Python, &no_keys);
    }
    if detected.contains(Ecosystem::Go) {
        out.push_str("\n[go]\nfmt = true\nlint = \"golangci-lint\"\ntest = true\nvuln = true\n");
        scopes(&mut out, "go", detected, Ecosystem::Go, &no_keys);
    }
    out.push_str(
        "\n[repo]\ncommits = \"conventional\"\nactions = [\"actionlint\", \"zizmor\"]\n\
         shell = [\"shellcheck\"]\ntoml = \"taplo\"\ntypos = true\ndeps = \"dependable\"\n",
    );
    out
}

fn no_keys(_: &Utf8Path) -> String {
    String::new()
}

/// The configuration value naming a `js.test` choice.
const fn js_test_name(test: JsTest) -> &'static str {
    match test {
        JsTest::Script => "script",
        JsTest::None => "none",
    }
}

/// Where `init --workflow` writes.
pub const WORKFLOW_PATH: &str = ".github/workflows/vibe-check.yml";

/// A GitHub Actions workflow that runs vibe-check on pull requests, in a merge
/// queue, and on pushes to `default_branch`.
///
/// The push run is what warms a pull request's first run: GitHub lets a pull
/// request restore only its own caches and those saved on the branch it
/// targets or on the default branch. Only `pull_request` events name a base
/// branch, so the others are given one.
///
/// # Errors
/// When `default_branch` holds a character that YAML, a branch filter or an
/// expression would read as something else.
pub fn workflow(default_branch: &str) -> Result<String, String> {
    let plain = |c: char| c.is_alphanumeric() || "._/@-".contains(c);
    if default_branch.is_empty() || !default_branch.chars().all(plain) {
        return Err(format!(
            "the default branch `{default_branch}` has a name the generated workflow cannot \
             hold; run `init` without `--workflow` and write the workflow by hand"
        ));
    }
    Ok(WORKFLOW.replace("DEFAULT_BRANCH", default_branch))
}

const WORKFLOW: &str = "\
name: vibe-check

on:
  # A run on the default branch saves the caches that pull requests restore.
  push:
    branches:
      - \"DEFAULT_BRANCH\"
  pull_request:
  merge_group:

permissions:
  contents: read

jobs:
  vibe-check:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
        with:
          # vibe-check computes the merge base itself, so it needs history.
          fetch-depth: 0
          persist-credentials: false
      # Pin this to a release commit SHA; `v0` is the moving major tag.
      - uses: getkono/vibe-check@v0
        with:
          # A pull request names its own base branch; the other events do not.
          args: ${{ github.event_name != 'pull_request' && '--base origin/DEFAULT_BRANCH' || '' }}
";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalogue;
    use crate::config::Config;
    use crate::ecosystem::detect;
    use crate::plan::{PlanRequest, plan};

    fn detected(files: &[&str]) -> Detected {
        let paths: Vec<Utf8PathBuf> = files.iter().map(Utf8PathBuf::from).collect();
        detect(paths.iter().map(Utf8PathBuf::as_path), &[], &[])
    }

    #[test]
    fn the_generated_file_parses_and_plans_for_what_was_detected() {
        let found = detected(&[
            "Cargo.toml",
            "crates/a/Cargo.toml",
            "web/package.json",
            "svc/go.mod",
            "pyproject.toml",
        ]);
        let text = config_for(&found, &BTreeSet::new(), &JsChoice::default());
        let config = Config::parse(&text).unwrap();
        assert!(config.js.as_ref().unwrap().scope[0].path == "web");
        assert!(config.rust.as_ref().unwrap().scope.is_empty());
        let planned = plan(PlanRequest {
            config: &config,
            detected: &found,
            changed: None,
            select: &[],
        })
        .unwrap();
        assert!(planned.iter().any(|p| p.def.instance_id() == "go.test@svc"));
    }

    #[test]
    fn every_go_module_gets_its_own_scope_and_the_result_plans() {
        let found = detected(&[
            "go.mod",
            "svc/go.mod",
            "svc/tools/go.mod",
            "Cargo.toml",
            "crates/a/Cargo.toml",
        ]);
        let config =
            Config::parse(&config_for(&found, &BTreeSet::new(), &JsChoice::default())).unwrap();
        let go: Vec<&str> = config
            .go
            .as_ref()
            .unwrap()
            .scope
            .iter()
            .map(|s| s.path.as_str())
            .collect();
        assert_eq!(go, [".", "svc", "svc/tools"]);
        assert!(
            config.rust.as_ref().unwrap().scope.is_empty(),
            "a root Cargo manifest still covers the tree"
        );
        let planned = plan(PlanRequest {
            config: &config,
            detected: &found,
            changed: None,
            select: &["go.test".to_owned()],
        })
        .unwrap();
        let ids: Vec<String> = planned.iter().map(|p| p.def.instance_id()).collect();
        assert_eq!(ids, ["go.test", "go.test@svc", "go.test@svc/tools"]);

        let lone = Config::parse(&config_for(
            &detected(&["go.mod"]),
            &BTreeSet::new(),
            &JsChoice::default(),
        ))
        .unwrap();
        assert!(
            lone.go.unwrap().scope.is_empty(),
            "a lone root module is the default"
        );

        let fixtures = Config::parse(&config_for(
            &detected(&["go.mod", "testdata/go.mod", "_examples/go.mod"]),
            &BTreeSet::new(),
            &JsChoice::default(),
        ))
        .unwrap();
        assert!(
            fixtures.go.unwrap().scope.is_empty(),
            "fixture modules `./...` skips get no scope"
        );
    }

    #[test]
    fn the_generated_file_matches_the_defaults_it_spells_out() {
        let found = detected(&["Cargo.toml", "package.json", "go.mod", "pyproject.toml"]);
        let explicit =
            Config::parse(&config_for(&found, &BTreeSet::new(), &JsChoice::default())).unwrap();
        let implicit =
            Config::parse("version = 1\n[rust]\n[js]\n[python]\n[go]\n[repo]\n").unwrap();
        assert_eq!(catalogue::build(&explicit), catalogue::build(&implicit));
    }

    #[test]
    fn cargo_excludes_are_normalised_and_unusable_entries_dropped() {
        let manifest = "[workspace]\nmembers = [\"crates/*\"]\nexclude = [\n\
                        \"./crates/a/tests/fixtures/\", \"bench\", \"bench\", \"x/*\",\n\
                        \"../outside\", \"/abs\", \".\", 3]\n";
        assert_eq!(
            cargo_workspace_excludes(manifest),
            [
                Utf8PathBuf::from("crates/a/tests/fixtures"),
                Utf8PathBuf::from("bench")
            ]
        );
        assert!(cargo_workspace_excludes("[package]\nname = \"x\"\n").is_empty());
        assert!(cargo_workspace_excludes("not toml [").is_empty());
    }

    #[test]
    fn fixtures_are_written_to_ignore_paths_and_not_scoped() {
        let files: Vec<Utf8PathBuf> = [
            "Cargo.toml",
            "crates/a/Cargo.toml",
            "crates/a/tests/fixtures/sample-bun/package.json",
            "crates/a/tests/fixtures/sample-go/go.mod",
            "bench/py/pyproject.toml",
        ]
        .iter()
        .map(Utf8PathBuf::from)
        .collect();
        let all = detect(files.iter().map(Utf8PathBuf::as_path), &[], &[]);
        let fixtures = crate::ecosystem::fixture_paths(
            &all,
            &cargo_workspace_excludes("[workspace]\nexclude = [\"bench\"]\n"),
        );
        let ignored: Vec<Utf8PathBuf> = fixtures.iter().cloned().collect();
        let found = detect(files.iter().map(Utf8PathBuf::as_path), &ignored, &[]);
        let text = config_for(&found, &fixtures, &JsChoice::default());
        let config = Config::parse(&text).unwrap();
        assert_eq!(
            config.ignore_paths,
            [
                Utf8PathBuf::from("bench"),
                Utf8PathBuf::from("crates/a/tests/fixtures")
            ]
        );
        assert!(config.rust.is_some());
        assert!(config.js.is_none() && config.python.is_none() && config.go.is_none());
        assert!(text.contains("# Test fixtures"), "{text}");
        plan(PlanRequest {
            config: &config,
            detected: &detect(
                files.iter().map(Utf8PathBuf::as_path),
                &config.ignore_paths,
                &[],
            ),
            changed: None,
            select: &[],
        })
        .unwrap();
    }

    /// The choice for a repository whose tracked files are `files`, with
    /// `package_json` the text of each unit's manifest that has one.
    fn choice(files: &[&str], package_json: &[(&str, &str)]) -> JsChoice {
        let paths: Vec<Utf8PathBuf> = files.iter().map(Utf8PathBuf::from).collect();
        let found = detect(paths.iter().map(Utf8PathBuf::as_path), &[], &[]);
        let manifests = package_json
            .iter()
            .map(|(dir, text)| (Utf8PathBuf::from(*dir), (*text).to_owned()))
            .collect();
        choose_js_package_manager(
            paths.iter().map(Utf8PathBuf::as_path),
            &js_units(&found),
            &manifests,
        )
    }

    #[test]
    fn each_lockfile_chooses_its_package_manager() {
        for (lockfile, pm) in [
            ("bun.lock", PackageManager::Bun),
            ("bun.lockb", PackageManager::Bun),
            ("pnpm-lock.yaml", PackageManager::Pnpm),
            ("package-lock.json", PackageManager::Npm),
        ] {
            let root = choice(&["package.json", lockfile], &[]);
            assert_eq!(
                root,
                JsChoice {
                    package_manager: pm,
                    ..JsChoice::default()
                },
                "{lockfile}"
            );
            let nested = choice(
                &["web/package.json", &format!("web/{lockfile}")],
                &[("web", r#"{"packageManager": "bun@1.2.0"}"#)],
            );
            assert_eq!(
                nested.package_manager, pm,
                "the lockfile outranks the field"
            );
            assert!(nested.notes.is_empty(), "{:?}", nested.notes);
        }
    }

    #[test]
    fn a_lockfile_above_the_scope_governs_it() {
        let found = choice(
            &[
                "pnpm-lock.yaml",
                "apps/a/package.json",
                "apps/b/package.json",
            ],
            &[],
        );
        assert_eq!(found.package_manager, PackageManager::Pnpm);
        assert!(found.notes.is_empty());
    }

    #[test]
    fn the_package_manager_field_is_the_fallback_and_bun_the_default() {
        let field = choice(
            &["package.json"],
            &[(
                ".",
                r#"{"name": "x", "packageManager": "pnpm@9.1.0+sha512.abc"}"#,
            )],
        );
        assert_eq!(field.package_manager, PackageManager::Pnpm);
        assert_eq!(
            choice(
                &["package.json"],
                &[(".", r#"{"packageManager": "npm@10"}"#)]
            )
            .package_manager,
            PackageManager::Npm
        );
        for text in [r#"{"packageManager": "yarn@4.0.0"}"#, "{}", "not json"] {
            assert_eq!(
                choice(&["package.json"], &[(".", text)]),
                JsChoice::default(),
                "{text}"
            );
        }
        assert_eq!(choice(&["package.json"], &[]), JsChoice::default());
    }

    #[test]
    fn scopes_that_disagree_are_noted_and_the_most_common_wins() {
        let found = choice(
            &[
                "web/package.json",
                "web/package-lock.json",
                "app/package.json",
                "app/bun.lock",
                "admin/package.json",
                "admin/package-lock.json",
            ],
            &[],
        );
        assert_eq!(found.package_manager, PackageManager::Npm);
        assert_eq!(found.notes.len(), 1, "{:?}", found.notes);
        let note = &found.notes[0];
        assert!(note.contains("disagree"), "{note}");
        assert!(note.contains("`app` uses bun (app/bun.lock)"), "{note}");
        assert!(
            note.contains("`web` uses npm (web/package-lock.json)"),
            "{note}"
        );

        let tie = choice(
            &[
                "a/package.json",
                "a/package-lock.json",
                "b/package.json",
                "b/pnpm-lock.yaml",
            ],
            &[],
        );
        assert_eq!(
            tie.package_manager,
            PackageManager::Pnpm,
            "ties go to the first of bun, pnpm, npm"
        );
        assert_eq!(tie.notes.len(), 1);
        assert_eq!(
            found.scope_package_managers,
            BTreeMap::from([(Utf8PathBuf::from("app"), PackageManager::Bun)]),
            "only the scope that differs from the section gets its own"
        );

        let text = config_for(
            &detected(&["a/package.json", "b/package.json"]),
            &BTreeSet::new(),
            &tie,
        );
        let config = Config::parse(&text).unwrap();
        assert!(text.contains("# note: JS scopes disagree"), "{text}");
        assert!(
            text.contains("[[js.scope]]\npath = \"a\"\npackage-manager = \"npm\"\n"),
            "{text}"
        );
        let js = config.js.as_ref().unwrap();
        assert_eq!(js.package_manager, PackageManager::Pnpm);
        let units: Vec<(Utf8PathBuf, PackageManager)> = js
            .units()
            .into_iter()
            .map(|(p, s)| (p, s.package_manager))
            .collect();
        assert_eq!(
            units,
            [
                ("a".into(), PackageManager::Npm),
                ("b".into(), PackageManager::Pnpm)
            ]
        );
        let install = |id: &str| {
            catalogue::build(&config)
                .into_iter()
                .find(|d| d.instance_id() == id)
                .unwrap()
                .steps[0]
                .display()
        };
        assert_eq!(install("js.install@a"), "npm ci");
        assert_eq!(install("js.install@b"), "pnpm install --frozen-lockfile");
    }

    #[test]
    fn a_scope_without_evidence_follows_the_section() {
        let found = choice(
            &[
                "a/package.json",
                "a/package-lock.json",
                "b/package.json",
                "b/package-lock.json",
                "c/package.json",
                "c/bun.lock",
                "d/package.json",
            ],
            &[],
        );
        assert_eq!(found.package_manager, PackageManager::Npm);
        assert_eq!(
            found.scope_package_managers,
            BTreeMap::from([(Utf8PathBuf::from("c"), PackageManager::Bun)])
        );
        let agreed = choice(
            &["a/package.json", "a/pnpm-lock.yaml", "b/package.json"],
            &[],
        );
        assert!(agreed.scope_package_managers.is_empty());
        assert!(agreed.notes.is_empty(), "{:?}", agreed.notes);
    }

    #[test]
    fn several_lockfiles_in_one_directory_defer_to_the_field_and_are_noted() {
        let files = ["package.json", "bun.lock", "package-lock.json"];
        let field = choice(&files, &[(".", r#"{"packageManager": "npm@10.0.0"}"#)]);
        assert_eq!(field.package_manager, PackageManager::Npm);
        assert_eq!(field.notes.len(), 1, "{:?}", field.notes);
        assert!(
            field.notes[0].contains("more than one"),
            "{:?}",
            field.notes
        );
        assert_eq!(choice(&files, &[]).package_manager, PackageManager::Bun);
    }

    #[test]
    fn only_a_real_test_script_counts() {
        for text in [
            r#"{"scripts": {"test": "vitest run"}}"#,
            r#"{"scripts": {"test": "bun test"}}"#,
        ] {
            assert!(has_test_script(text), "{text}");
        }
        for text in [
            "{}",
            "not json",
            r#"{"scripts": {}}"#,
            r#"{"scripts": {"build": "tsc"}}"#,
            r#"{"scripts": {"test": ""}}"#,
            r#"{"scripts": {"test": "  "}}"#,
            r#"{"scripts": {"test": 3}}"#,
            r#"{"scripts": {"test": "echo \"Error: no test specified\" && exit 1"}}"#,
        ] {
            assert!(!has_test_script(text), "{text}");
        }
    }

    /// The test choice for units whose manifests are `package_json`.
    fn test_choice(package_json: &[(&str, &str)]) -> JsTestChoice {
        let manifests: BTreeMap<Utf8PathBuf, String> = package_json
            .iter()
            .map(|(dir, text)| (Utf8PathBuf::from(*dir), (*text).to_owned()))
            .collect();
        let units: Vec<Utf8PathBuf> = manifests.keys().cloned().collect();
        choose_js_test(&units, &manifests)
    }

    #[test]
    fn a_unit_without_a_test_script_turns_off_its_own_tests() {
        let script = r#"{"scripts": {"test": "vitest run"}}"#;
        assert_eq!(
            test_choice(&[("web", script), ("app", script)]),
            JsTestChoice::default()
        );

        let root = test_choice(&[(".", "{}")]);
        assert_eq!(root.test, JsTest::None);
        let note = root.note.unwrap();
        assert!(note.contains("package.json has no `test` script"), "{note}");
        assert!(note.starts_with("js.test is \"none\""), "{note}");

        let mixed = test_choice(&[("web", script), ("app", r#"{"scripts": {}}"#)]);
        assert_eq!(mixed.test, JsTest::Script, "the unit with a script runs it");
        assert_eq!(mixed.none_in, [Utf8PathBuf::from("app")]);
        let note = mixed.note.clone().unwrap();
        assert!(note.contains("app/package.json has no"), "{note}");
        assert!(!note.contains("web/package.json"), "{note}");

        let none = test_choice(&[("web", "{}"), ("app", "{}")]);
        assert_eq!(none.test, JsTest::None);
        assert!(none.none_in.is_empty(), "the section already says none");

        let unread = choose_js_test(&[Utf8PathBuf::from("web")], &BTreeMap::new());
        assert_eq!(unread.test, JsTest::None, "a unit with no manifest text");

        let text = config_for(
            &detected(&["web/package.json", "app/package.json"]),
            &BTreeSet::new(),
            &JsChoice {
                test: mixed,
                ..JsChoice::default()
            },
        );
        assert!(text.contains("\ntest = \"script\"\n"), "{text}");
        assert!(
            text.contains("[[js.scope]]\npath = \"app\"\ntest = \"none\"\n"),
            "{text}"
        );
        let config = Config::parse(&text).unwrap();
        let tests: Vec<String> = catalogue::build(&config)
            .iter()
            .filter(|d| d.check == "js.test")
            .map(catalogue::CheckDef::instance_id)
            .collect();
        assert_eq!(tests, ["js.test@web"]);
    }

    #[test]
    fn a_none_test_choice_is_written_with_its_reason() {
        let found = detected(&["package.json"]);
        let js = JsChoice {
            test: test_choice(&[(".", "{}")]),
            ..JsChoice::default()
        };
        let text = config_for(&found, &BTreeSet::new(), &js);
        assert!(
            text.contains("# note: js.test is \"none\" because package.json has no `test` script"),
            "{text}"
        );
        assert!(text.contains("\ntest = \"none\"\n"), "{text}");
        let config = Config::parse(&text).unwrap();
        assert_eq!(config.js.unwrap().test, JsTest::None);

        let script = config_for(&found, &BTreeSet::new(), &JsChoice::default());
        assert!(script.contains("\ntest = \"script\"\n"), "{script}");
        assert!(!script.contains("# note"), "{script}");
    }

    #[test]
    fn the_workflow_pins_checkout_and_never_uses_pull_request_target() {
        let text = workflow("main").unwrap();
        assert!(!text.contains("pull_request_target"));
        assert!(text.contains("actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1"));
        assert!(text.contains("persist-credentials: false"));
    }

    #[test]
    fn the_workflow_runs_on_the_default_branch_with_an_explicit_base() {
        let text = workflow("release/1.x").unwrap();
        assert!(
            text.contains("\n  push:\n    branches:\n      - \"release/1.x\"\n"),
            "{text}"
        );
        assert!(
            text.contains(
                "args: ${{ github.event_name != 'pull_request' && '--base origin/release/1.x' || '' }}\n"
            ),
            "{text}"
        );
        assert!(!text.contains("DEFAULT_BRANCH"), "{text}");
    }

    #[test]
    fn a_branch_name_the_workflow_would_misread_is_refused() {
        for name in ["", "it's", "a\"b", "a+", "!a", "a}}b"] {
            assert!(workflow(name).is_err(), "{name}");
        }
    }
}
