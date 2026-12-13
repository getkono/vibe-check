//! `vibe-check init`: an explicit configuration for what was detected.
//!
//! Every choice is written out, defaults included, so the file a repository
//! commits says what runs rather than relying on what this build defaults to.

use std::fmt::Write as _;

use camino::Utf8PathBuf;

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

/// The configuration file for a repository with these ecosystems.
#[must_use]
pub fn config_for(detected: &Detected) -> String {
    let mut out = format!(
        "# vibe-check configuration. Every key is documented by `vibe-check schema`.\n\
         version = {VERSION}\n"
    );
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
        let text = config_for(&found);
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
        let config = Config::parse(&config_for(&found)).unwrap();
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

        let lone = Config::parse(&config_for(&detected(&["go.mod"]))).unwrap();
        assert!(
            lone.go.unwrap().scope.is_empty(),
            "a lone root module is the default"
        );

        let fixtures = Config::parse(&config_for(&detected(&[
            "go.mod",
            "testdata/go.mod",
            "_examples/go.mod",
        ])))
        .unwrap();
        assert!(
            fixtures.go.unwrap().scope.is_empty(),
            "fixture modules `./...` skips get no scope"
        );
    }

    #[test]
    fn the_generated_file_matches_the_defaults_it_spells_out() {
        let found = detected(&["Cargo.toml", "package.json", "go.mod", "pyproject.toml"]);
        let explicit = Config::parse(&config_for(&found)).unwrap();
        let implicit =
            Config::parse("version = 1\n[rust]\n[js]\n[python]\n[go]\n[repo]\n").unwrap();
        assert_eq!(catalogue::build(&explicit), catalogue::build(&implicit));
    }

    #[test]
    fn the_workflow_pins_checkout_and_never_uses_pull_request_target() {
        let text = workflow();
        assert!(!text.contains("pull_request_target"));
        assert!(text.contains("actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1"));
        assert!(text.contains("persist-credentials: false"));
    }
}
