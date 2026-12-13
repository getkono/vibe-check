//! `vibe-check init`: an explicit configuration for what was detected.
//!
//! Every choice is written out, defaults included, so the file a repository
//! commits says what runs rather than relying on what this build defaults to.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use camino::{Utf8Component, Utf8Path, Utf8PathBuf};

use crate::config::VERSION;
use crate::ecosystem::{Detected, Ecosystem};

fn scopes(out: &mut String, section: &str, detected: &Detected, ecosystem: Ecosystem) {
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
        let _ = write!(out, "\n[[{section}.scope]]\npath = \"{dir}\"\n");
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
/// that no fixture is also scoped.
#[must_use]
pub fn config_for(detected: &Detected, fixtures: &BTreeSet<Utf8PathBuf>) -> String {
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
             powerset = false\nunused-deps = false\n",
        );
        scopes(&mut out, "rust", detected, Ecosystem::Rust);
    }
    if detected.contains(Ecosystem::Js) {
        out.push_str(
            "\n[js]\npackage-manager = \"bun\"\ncheck = \"biome\"\ntypecheck = \"tsc\"\n\
             test = \"script\"\n",
        );
        scopes(&mut out, "js", detected, Ecosystem::Js);
    }
    if detected.contains(Ecosystem::Python) {
        out.push_str(
            "\n[python]\nmanager = \"uv\"\ncheck = \"ruff\"\ntypecheck = \"none\"\n\
             test = \"pytest\"\n",
        );
        scopes(&mut out, "python", detected, Ecosystem::Python);
    }
    if detected.contains(Ecosystem::Go) {
        out.push_str("\n[go]\nfmt = true\nlint = \"golangci-lint\"\ntest = true\nvuln = true\n");
        scopes(&mut out, "go", detected, Ecosystem::Go);
    }
    out.push_str(
        "\n[repo]\ncommits = \"conventional\"\nactions = [\"actionlint\", \"zizmor\"]\n\
         shell = [\"shellcheck\"]\ntoml = \"taplo\"\ntypos = true\ndeps = \"dependable\"\n",
    );
    out
}

/// Where `init --workflow` writes.
pub const WORKFLOW_PATH: &str = ".github/workflows/vibe-check.yml";

/// A GitHub Actions workflow that runs vibe-check on pull requests.
#[must_use]
pub fn workflow() -> String {
    "\
name: vibe-check

on:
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
"
    .to_owned()
}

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
        let text = config_for(&found, &BTreeSet::new());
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
        let config = Config::parse(&config_for(&found, &BTreeSet::new())).unwrap();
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

        let lone = Config::parse(&config_for(&detected(&["go.mod"]), &BTreeSet::new())).unwrap();
        assert!(
            lone.go.unwrap().scope.is_empty(),
            "a lone root module is the default"
        );

        let fixtures = Config::parse(&config_for(
            &detected(&["go.mod", "testdata/go.mod", "_examples/go.mod"]),
            &BTreeSet::new(),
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
        let explicit = Config::parse(&config_for(&found, &BTreeSet::new())).unwrap();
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
        let text = config_for(&found, &fixtures);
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

    #[test]
    fn the_workflow_pins_checkout_and_never_uses_pull_request_target() {
        let text = workflow();
        assert!(!text.contains("pull_request_target"));
        assert!(text.contains("actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1"));
        assert!(text.contains("persist-credentials: false"));
    }
}
