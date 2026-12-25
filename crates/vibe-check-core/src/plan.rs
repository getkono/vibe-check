//! Planning: configuration + detected ecosystems + changed paths → the checks
//! to run, each with the reason it is there.
//!
//! A detected but unconfigured ecosystem is an error, not a silent omission:
//! a repository that gains a `package.json` and no `[js]` section would
//! otherwise have its JavaScript go unchecked without anyone deciding that.
//! For the same reason a marker outside every configured `[[<eco>.scope]]` is
//! an error: a monorepo that scopes `svc-a` and gains `svc-b/go.mod` would
//! otherwise have `svc-b` go unchecked while the `[go]` section looks complete.
//!
//! Go is stricter still: every `go.mod` directory must be a scope itself, not
//! merely lie inside one. `go test ./...`, `golangci-lint run` and
//! `govulncheck ./...` stop at any directory holding its own `go.mod`, so a
//! module nested in a scope (`svc-a/tools/go.mod` under `svc-a`, or `svc/go.mod`
//! under the root) is reached by none of them.

use std::collections::BTreeSet;

use camino::{Utf8Component, Utf8Path, Utf8PathBuf};
use serde::Serialize;

use crate::catalogue::{self, CheckDef};
use crate::config::{Config, Scope, path_components};
use crate::ecosystem::{Detected, Ecosystem, marker_path};
use crate::trigger::ChangedPaths;

/// What planning reads.
#[derive(Clone, Copy, Debug)]
pub struct PlanRequest<'a> {
    /// The parsed configuration.
    pub config: &'a Config,
    /// Ecosystems found in the tracked files.
    pub detected: &'a Detected,
    /// Paths the pull request changed, when a merge base is known.
    pub changed: Option<&'a ChangedPaths>,
    /// `--check` selectors; empty means every configured check.
    pub select: &'a [String],
}

/// One check in the plan.
#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
pub struct PlannedCheck {
    /// What to run.
    pub def: CheckDef,
    /// Whether findings on the merge base are non-blocking.
    pub baseline: bool,
    /// Whether the pull request changed one of the check's inputs; `None`
    /// when nothing is known about the change (no merge base, or inputs that
    /// are not files).
    pub touched: Option<bool>,
}

/// Why a plan could not be made. Every variant is a configuration or usage
/// error: exit 2.
#[derive(Clone, PartialEq, Eq, Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PlanError {
    /// An ecosystem is present and the configuration does not mention it.
    #[error(
        "found `{evidence}` but {file} has no [{ecosystem}] section. Run `vibe-check init` \
         to generate one, add a [{ecosystem}] section, or add \"{ecosystem}\" to `ignore`",
        file = crate::config::FILE_NAME
    )]
    Unconfigured {
        /// The ecosystem.
        ecosystem: Ecosystem,
        /// The marker file that revealed it.
        evidence: Utf8PathBuf,
    },
    /// An ecosystem is configured, but a directory holding its marker lies
    /// outside every `[[<ecosystem>.scope]]`, so no check would read it.
    #[error(
        "found `{evidence}` outside every [[{ecosystem}.scope]] in {file} (scopes: {scopes}). \
         Add a [[{ecosystem}.scope]] with path = \"{dir}\", {ignore_paths}\
         or add \"{ecosystem}\" to `ignore`",
        file = crate::config::FILE_NAME,
        ignore_paths = ignore_paths_fix(dir)
    )]
    OutsideScope {
        /// The ecosystem.
        ecosystem: Ecosystem,
        /// The marker file that lies outside.
        evidence: Utf8PathBuf,
        /// The directory holding it.
        dir: Utf8PathBuf,
        /// The configured scope paths, comma-separated.
        scopes: String,
    },
    /// A Go module lies inside a `[[go.scope]]` without being one, so the
    /// scope's `./...` stops at its `go.mod` and no check reads it.
    #[error(
        "found `{evidence}` inside [[go.scope]] `{scope}` in {file}, but it is its own Go \
         module, which `./...` from `{scope}` does not reach. Add a [[go.scope]] with \
         path = \"{dir}\", {ignore_paths}or add \"go\" to `ignore`",
        file = crate::config::FILE_NAME,
        ignore_paths = ignore_paths_fix(dir)
    )]
    NestedGoModule {
        /// The nested module's `go.mod`.
        evidence: Utf8PathBuf,
        /// The directory holding it.
        dir: Utf8PathBuf,
        /// The scope it lies inside (`.` for the root).
        scope: Utf8PathBuf,
    },
    /// A `--check`, `--skip`, waiver, baseline or trigger key names nothing.
    #[error(
        "{origin} names `{target}`, which is not a check this configuration can run; \
         `vibe-check plan` lists the checks"
    )]
    UnknownTarget {
        /// Where the name came from.
        origin: String,
        /// The name.
        target: String,
    },
}

/// The `ignore-paths` fix for a marker directory outside every scope, or
/// nothing for the root: `detect` prefix-matches `ignore-paths` entries by
/// whole components, and `.` is a prefix of no repository-relative path, so
/// suggesting it there would name a fix that changes nothing.
fn ignore_paths_fix(dir: &Utf8Path) -> String {
    if dir.components().all(|c| matches!(c, Utf8Component::CurDir)) {
        String::new()
    } else {
        format!("list `{dir}` in `ignore-paths`, ")
    }
}

/// Reject a detected `go.mod` directory that is not itself a `[[go.scope]]`.
///
/// Containment, which [`Config::covers`] decides and is right for Cargo and JS
/// workspaces, is not enough for Go: every Go check runs `./...` (or walks the
/// module) from the scope directory, and the Go tools stop at a nested
/// `go.mod`. A directory outside every scope is reported as
/// [`PlanError::OutsideScope`] before this runs, so each directory here lies
/// inside at least one scope.
fn nested_go_module(config: &Config, detected: &Detected) -> Result<(), PlanError> {
    let Some(dirs) = detected.roots.get(&Ecosystem::Go) else {
        return Ok(());
    };
    let root = [Scope {
        path: Utf8PathBuf::from("."),
    }];
    let scopes = match config.go_scopes() {
        [] => &root[..],
        listed => listed,
    };
    for dir in dirs {
        let parts = path_components(dir);
        if scopes.iter().any(|s| path_components(&s.path) == parts) {
            continue;
        }
        // The innermost scope holding it is the one whose `./...` stops short.
        let Some(scope) = scopes
            .iter()
            .filter(|s| parts.starts_with(&path_components(&s.path)))
            .max_by_key(|s| path_components(&s.path).len())
        else {
            continue;
        };
        return Err(PlanError::NestedGoModule {
            evidence: marker_path(Ecosystem::Go, dir).unwrap_or_else(|| dir.clone()),
            dir: dir.clone(),
            scope: scope.path.clone(),
        });
    }
    Ok(())
}

/// Whether `target` names something: an ecosystem, a catalogue id, or an
/// instance id in `defs`.
fn names_something(defs: &[CheckDef], target: &str, allow_ecosystem: bool) -> bool {
    (allow_ecosystem
        && Ecosystem::LANGUAGES
            .iter()
            .chain([&Ecosystem::Repo])
            .any(|e| e.as_str() == target))
        || catalogue::known_check_ids().contains(&target)
        || defs
            .iter()
            .any(|d| d.check == target || d.instance_id() == target)
}

/// Reject a selector, waiver target, baseline key or trigger key that names
/// nothing.
///
/// # Errors
/// [`PlanError::UnknownTarget`] naming `origin`.
pub fn check_target(
    defs: &[CheckDef],
    origin: &str,
    target: &str,
    allow_ecosystem: bool,
) -> Result<(), PlanError> {
    if names_something(defs, target, allow_ecosystem) {
        Ok(())
    } else {
        Err(PlanError::UnknownTarget {
            origin: origin.to_owned(),
            target: target.to_owned(),
        })
    }
}

/// Make the plan.
///
/// # Errors
/// [`PlanError`] for an unconfigured ecosystem, a detected directory outside
/// every configured scope, a Go module that is not itself a scope, or a name
/// that matches nothing.
pub fn plan(request: PlanRequest<'_>) -> Result<Vec<PlannedCheck>, PlanError> {
    let config = request.config;
    for ecosystem in Ecosystem::LANGUAGES {
        if !request.detected.contains(ecosystem) || config.ignore.contains(&ecosystem) {
            continue;
        }
        if !config.configures(ecosystem) {
            return Err(PlanError::Unconfigured {
                ecosystem,
                evidence: request
                    .detected
                    .evidence(ecosystem)
                    .unwrap_or_else(|| Utf8PathBuf::from(ecosystem.as_str())),
            });
        }
        // A section is not enough: a marker added outside every scope (a new
        // `svc-b/go.mod` beside a scoped `svc-a`) would otherwise go unchecked.
        let outside = request.detected.roots.get(&ecosystem).and_then(|dirs| {
            dirs.iter()
                .find(|dir| !config.covers(ecosystem, dir.as_path()))
        });
        if let Some(dir) = outside {
            let scopes = config
                .scope_paths(ecosystem)
                .unwrap_or_default()
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(PlanError::OutsideScope {
                ecosystem,
                evidence: marker_path(ecosystem, dir).unwrap_or_else(|| dir.clone()),
                dir: dir.clone(),
                scopes,
            });
        }
        if ecosystem == Ecosystem::Go {
            nested_go_module(config, request.detected)?;
        }
    }

    let all = catalogue::build(config);
    for key in config.baseline.keys() {
        check_target(&all, "a [baseline] key", key, false)?;
    }
    for key in config.trigger.keys() {
        check_target(&all, "a [trigger] key", key, false)?;
    }
    for waiver in &config.waive {
        check_target(&all, "a [[waive]] entry", &waiver.check, false)?;
    }
    for selector in request.select {
        check_target(&all, "--check", selector, true)?;
    }

    let mut wanted: BTreeSet<String> = all
        .iter()
        .filter(|d| request.select.is_empty() || request.select.iter().any(|s| d.selected_by(s)))
        .map(CheckDef::instance_id)
        .collect();
    // Prerequisites of anything selected come along, transitively.
    loop {
        let before = wanted.len();
        for def in &all {
            if wanted.contains(&def.instance_id()) {
                wanted.extend(def.requires.iter().cloned());
            }
        }
        if wanted.len() == before {
            break;
        }
    }

    Ok(all
        .into_iter()
        .filter(|d| wanted.contains(&d.instance_id()))
        .map(|def| {
            let baseline = config
                .baseline
                .get(&def.check)
                .or_else(|| config.baseline.get(&def.instance_id()))
                .copied()
                .unwrap_or(def.baseline_default);
            let touched = match (&def.inputs, request.changed) {
                (
                    catalogue::Inputs::Files { .. } | catalogue::Inputs::Repository,
                    Some(changed),
                ) => Some(changed.touch(&def.inputs, &def.scope)),
                (catalogue::Inputs::CommitRange, Some(_)) => Some(true),
                _ => None,
            };
            PlannedCheck {
                def,
                baseline,
                touched,
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ecosystem::detect;

    fn detected(files: &[&str]) -> Detected {
        let paths: Vec<Utf8PathBuf> = files.iter().map(Utf8PathBuf::from).collect();
        detect(paths.iter().map(Utf8PathBuf::as_path), &[], &[])
    }

    fn changed(path: &str) -> ChangedPaths {
        ChangedPaths {
            paths: BTreeSet::from([Utf8PathBuf::from(path)]),
            ..ChangedPaths::default()
        }
    }

    fn ids(planned: &[PlannedCheck]) -> Vec<String> {
        planned.iter().map(|p| p.def.instance_id()).collect()
    }

    #[test]
    fn a_detected_ecosystem_without_a_section_is_an_error_naming_init() {
        let config = Config::parse("version = 1\n").unwrap();
        let err = plan(PlanRequest {
            config: &config,
            detected: &detected(&["web/package.json"]),
            changed: None,
            select: &[],
        })
        .unwrap_err();
        let message = err.to_string();
        assert!(message.contains("web/package.json"), "{message}");
        assert!(message.contains("vibe-check init"), "{message}");
        assert!(message.contains("[js]"), "{message}");
    }

    #[test]
    fn a_marker_outside_every_scope_is_an_error_naming_the_fix() {
        let config = Config::parse("version = 1\n[go]\n[[go.scope]]\npath = \"svc-a\"\n").unwrap();
        let err = plan(PlanRequest {
            config: &config,
            detected: &detected(&["svc-a/go.mod", "svc-b/go.mod"]),
            changed: None,
            select: &[],
        })
        .unwrap_err();
        assert_eq!(
            err,
            PlanError::OutsideScope {
                ecosystem: Ecosystem::Go,
                evidence: Utf8PathBuf::from("svc-b/go.mod"),
                dir: Utf8PathBuf::from("svc-b"),
                scopes: "svc-a".to_owned(),
            }
        );
        let message = err.to_string();
        assert!(message.contains("svc-b/go.mod"), "{message}");
        assert!(message.contains("[[go.scope]]"), "{message}");
        assert!(message.contains("ignore-paths"), "{message}");

        let root = plan(PlanRequest {
            config: &config,
            detected: &detected(&["go.mod", "svc-a/go.mod"]),
            changed: None,
            select: &[],
        });
        assert!(
            matches!(&root, Err(PlanError::OutsideScope { dir, .. }) if dir == "."),
            "a root marker is outside a scope list that does not name the root"
        );
        let message = root.unwrap_err().to_string();
        assert!(
            !message.contains("ignore-paths"),
            "`ignore-paths` cannot exclude the root, so it is not offered: {message}"
        );
        assert!(message.contains("path = \".\""), "{message}");
    }

    #[test]
    fn markers_inside_a_scope_or_an_unscoped_section_plan() {
        let scoped = Config::parse(
            "version = 1\n[go]\n[[go.scope]]\npath = \"svc-a\"\n[[go.scope]]\npath = \"svc-b\"\n",
        )
        .unwrap();
        let planned = plan(PlanRequest {
            config: &scoped,
            detected: &detected(&["svc-a/go.mod", "svc-b/go.mod"]),
            changed: None,
            select: &["go".to_owned()],
        })
        .unwrap();
        assert!(ids(&planned).contains(&"go.test@svc-b".to_owned()));

        let unscoped = Config::parse("version = 1\n[rust]\n").unwrap();
        assert!(
            plan(PlanRequest {
                config: &unscoped,
                detected: &detected(&["Cargo.toml", "crates/a/Cargo.toml"]),
                changed: None,
                select: &[],
            })
            .is_ok(),
            "a section with no scope covers the whole tree"
        );
    }

    #[test]
    fn a_module_nested_in_an_underscore_scope_is_detected_and_flagged() {
        let config = Config::parse("version = 1\n[go]\n[[go.scope]]\npath = \"_tools\"\n").unwrap();
        let go_scopes = config.go_scopes();
        let go = |files: &[&str]| {
            let paths: Vec<Utf8PathBuf> = files.iter().map(Utf8PathBuf::from).collect();
            plan(PlanRequest {
                config: &config,
                detected: &detect(paths.iter().map(Utf8PathBuf::as_path), &[], go_scopes),
                changed: None,
                select: &[],
            })
        };
        assert_eq!(
            go(&["_tools/go.mod", "_tools/sub/go.mod"]),
            Err(PlanError::NestedGoModule {
                evidence: Utf8PathBuf::from("_tools/sub/go.mod"),
                dir: Utf8PathBuf::from("_tools/sub"),
                scope: Utf8PathBuf::from("_tools"),
            }),
            "`./...` from `_tools` stops at `_tools/sub/go.mod`, so it must be flagged"
        );
        let planned = go(&["_tools/go.mod"]).unwrap();
        assert!(
            ids(&planned).contains(&"go.test@_tools".to_owned()),
            "the scope's own module is still detected: {:?}",
            ids(&planned)
        );
    }

    #[test]
    fn a_go_module_nested_in_a_scope_is_an_error_naming_the_fix() {
        let go = |config: &str, files: &[&str]| {
            plan(PlanRequest {
                config: &Config::parse(config).unwrap(),
                detected: &detected(files),
                changed: None,
                select: &[],
            })
        };
        let err = go(
            "version = 1\n[go]\n[[go.scope]]\npath = \"svc-a\"\n",
            &["svc-a/go.mod", "svc-a/tools/go.mod"],
        )
        .unwrap_err();
        assert_eq!(
            err,
            PlanError::NestedGoModule {
                evidence: Utf8PathBuf::from("svc-a/tools/go.mod"),
                dir: Utf8PathBuf::from("svc-a/tools"),
                scope: Utf8PathBuf::from("svc-a"),
            }
        );
        let message = err.to_string();
        assert!(message.contains("path = \"svc-a/tools\""), "{message}");
        assert!(message.contains("ignore-paths"), "{message}");

        assert_eq!(
            go("version = 1\n[go]\n", &["go.mod", "svc/go.mod"]),
            Err(PlanError::NestedGoModule {
                evidence: Utf8PathBuf::from("svc/go.mod"),
                dir: Utf8PathBuf::from("svc"),
                scope: Utf8PathBuf::from("."),
            }),
            "a section with no scope is the root, whose `./...` stops at `svc/go.mod`"
        );
        assert!(
            matches!(
                go("version = 1\n[go]\n", &["svc/go.mod"]),
                Err(PlanError::NestedGoModule { .. })
            ),
            "a module below an unscoped root is unreached even with no root module"
        );

        let nested = go(
            "version = 1\n[go]\n[[go.scope]]\npath = \".\"\n[[go.scope]]\npath = \"a\"\n",
            &["go.mod", "a/go.mod", "a/b/go.mod"],
        );
        assert!(
            matches!(&nested, Err(PlanError::NestedGoModule { scope, .. }) if scope == "a"),
            "the innermost holding scope is named: {nested:?}"
        );

        let planned = go(
            "version = 1\n[go]\n[[go.scope]]\npath = \".\"\n[[go.scope]]\npath = \"svc\"\n",
            &["go.mod", "svc/go.mod"],
        )
        .unwrap();
        assert!(ids(&planned).contains(&"go.test@svc".to_owned()));
        assert!(ids(&planned).contains(&"go.test".to_owned()));
        assert!(
            go(
                "version = 1\n[go]\n[[go.scope]]\npath = \"./svc\"\n",
                &["svc/go.mod"]
            )
            .is_ok(),
            "scopes compare as directories, not strings"
        );

        assert!(
            go(
                "version = 1\n[rust]\n",
                &["Cargo.toml", "crates/a/Cargo.toml"]
            )
            .is_ok(),
            "containment still suffices outside Go"
        );
        assert!(
            go(
                "version = 1\nignore = [\"go\"]\n[go]\n",
                &["go.mod", "svc/go.mod"]
            )
            .is_ok(),
            "an ignored Go is not checked for nesting"
        );
        assert!(
            go(
                "version = 1\n[go]\n",
                &[
                    "go.mod",
                    "testdata/mod/go.mod",
                    "pkg/testdata/go.mod",
                    "_examples/go.mod",
                    ".tools/go.mod",
                ]
            )
            .is_ok(),
            "fixture modules in trees `./...` skips are not unreached modules"
        );
    }

    #[test]
    fn an_ignored_ecosystem_outside_its_scopes_is_not_an_error() {
        let config =
            Config::parse("version = 1\nignore = [\"go\"]\n[go]\n[[go.scope]]\npath = \"svc-a\"\n")
                .unwrap();
        assert!(
            plan(PlanRequest {
                config: &config,
                detected: &detected(&["svc-b/go.mod"]),
                changed: None,
                select: &[],
            })
            .is_ok()
        );
    }

    #[test]
    fn an_ignored_ecosystem_is_not_an_error() {
        let config = Config::parse("version = 1\nignore = [\"js\"]\n").unwrap();
        assert!(
            plan(PlanRequest {
                config: &config,
                detected: &detected(&["package.json"]),
                changed: None,
                select: &[],
            })
            .is_ok()
        );
    }

    #[test]
    fn selection_brings_prerequisites_along() {
        let config = Config::parse("version = 1\n[js]\n").unwrap();
        let planned = plan(PlanRequest {
            config: &config,
            detected: &detected(&["package.json"]),
            changed: None,
            select: &["js.test".to_owned()],
        })
        .unwrap();
        assert_eq!(ids(&planned), ["js.install", "js.test"]);
    }

    #[test]
    fn a_selector_or_waiver_that_names_nothing_is_an_error() {
        let config = Config::parse("version = 1\n").unwrap();
        let err = plan(PlanRequest {
            config: &config,
            detected: &Detected::default(),
            changed: None,
            select: &["rust.clipy".to_owned()],
        })
        .unwrap_err();
        assert!(err.to_string().contains("rust.clipy"));

        let config = Config::parse(
            "version = 1\n[[waive]]\ncheck = \"nope\"\nreason = \"r\"\nuntil = 2027-01-01\n",
        )
        .unwrap();
        assert!(
            plan(PlanRequest {
                config: &config,
                detected: &Detected::default(),
                changed: None,
                select: &[],
            })
            .is_err()
        );

        let config =
            Config::parse("version = 1\n[trigger]\n\"rust.clipy\" = [\"*.rs\"]\n").unwrap();
        let err = plan(PlanRequest {
            config: &config,
            detected: &Detected::default(),
            changed: None,
            select: &[],
        })
        .unwrap_err();
        assert!(err.to_string().contains("[trigger]"), "{err}");
    }

    #[test]
    fn a_legs_id_works_wherever_a_check_is_named_and_the_whole_checks_does_not_cover_it() {
        let config = |rest: &str| {
            Config::parse(&format!(
                "version = 1\n[rust]\n[[rust.scope]]\npath = \"svc\"\n[[rust.leg]]\n\
                 name = \"fault\"\npackages = [\"p\"]\nfeatures = [\"f\"]\nchecks = [\"test\"]\n\
                 {rest}"
            ))
            .unwrap()
        };
        let planned = |rest: &str, select: &[&str]| {
            plan(PlanRequest {
                config: &config(rest),
                detected: &detected(&["svc/Cargo.toml"]),
                changed: None,
                select: &select.iter().map(|&s| s.to_owned()).collect::<Vec<_>>(),
            })
        };
        for id in ["rust.test#fault", "rust.test#fault@svc"] {
            assert_eq!(
                ids(&planned("", &[id]).unwrap()),
                ["rust.test#fault@svc"],
                "{id}"
            );
            // `--skip` is checked the same way.
            assert!(check_target(&catalogue::build(&config("")), "--skip", id, true).is_ok());
            let rest = format!(
                "[[waive]]\ncheck = \"{id}\"\nreason = \"r\"\nuntil = 2027-01-01\n\
                 [baseline]\n\"{id}\" = true\n"
            );
            for p in planned(&rest, &[]).unwrap() {
                assert_eq!(
                    p.baseline,
                    p.def.check == "rust.test#fault" || p.def.baseline_default
                );
            }
        }
        assert_eq!(
            ids(&planned("", &["rust.test"]).unwrap()),
            ["rust.test@svc"]
        );
        let covers = "[baseline]\n\"rust.test\" = true\n";
        let leg = &planned(covers, &["rust.test#fault"]).unwrap()[0];
        assert!(!leg.baseline);
        assert!(planned("", &["rust.test#other"]).is_err());
        assert!(planned("", &["rust.clippy#fault"]).is_err());
    }

    #[test]
    fn baseline_defaults_and_overrides() {
        let config = Config::parse(
            "version = 1\n[baseline]\n\"repo.typos\" = true\n\"repo.dependable\" = false\n",
        )
        .unwrap();
        let planned = plan(PlanRequest {
            config: &config,
            detected: &Detected::default(),
            changed: None,
            select: &[],
        })
        .unwrap();
        let baseline = |id: &str| planned.iter().find(|p| p.def.check == id).unwrap().baseline;
        assert!(baseline("repo.typos"));
        assert!(!baseline("repo.dependable"));
        assert!(!baseline("repo.shellcheck"));
    }

    #[test]
    fn touched_reflects_the_changed_paths() {
        let config = Config::parse("version = 1\n[go]\n").unwrap();
        let changed = changed("README.md");
        let planned = plan(PlanRequest {
            config: &config,
            detected: &detected(&["go.mod"]),
            changed: Some(&changed),
            select: &["go.fmt".to_owned(), "go.lint".to_owned()],
        })
        .unwrap();
        let touched = |id: &str| planned.iter().find(|p| p.def.check == id).unwrap().touched;
        assert_eq!(touched("go.fmt"), Some(false), "a README is not Go source");
        assert_eq!(
            touched("go.lint"),
            Some(true),
            "a compile check reads every tracked file"
        );
    }

    #[test]
    fn a_changed_submodule_touches_the_checks_that_find_their_own_files() {
        let config = Config::parse("version = 1\n[go]\n[repo]\n").unwrap();
        let mut changed = changed("sub");
        let touched = |changed: &ChangedPaths| {
            let select = ["go.fmt".to_owned(), "repo.taplo".to_owned()];
            let planned = plan(PlanRequest {
                config: &config,
                detected: &detected(&["go.mod"]),
                changed: Some(changed),
                select: &select,
            });
            let planned = planned.unwrap();
            select.map(|id| planned.iter().find(|p| p.def.check == id).unwrap().touched)
        };
        assert_eq!(touched(&changed), [Some(false); 2], "a file of that name");
        changed.directories = changed.paths.clone();
        assert_eq!(touched(&changed), [Some(true), Some(false)]);
    }

    #[test]
    fn a_scoped_check_is_touched_by_the_inputs_it_reads_outside_its_scope() {
        let config = Config::parse(
            "version = 1\n[rust]\n[[rust.scope]]\npath = \"crates/a\"\n\
             [python]\n[[python.scope]]\npath = \"crates/a\"\n",
        )
        .unwrap();
        let touched = |path: &str, id: &str| {
            let changed = changed(path);
            plan(PlanRequest {
                config: &config,
                detected: &detected(&["crates/a/Cargo.toml", "crates/a/pyproject.toml"]),
                changed: Some(&changed),
                select: &["rust.fmt".to_owned(), "python.lint".to_owned()],
            })
            .unwrap()
            .into_iter()
            .find(|p| p.def.check == id)
            .unwrap()
            .touched
        };
        // `cargo fmt --all` formats path dependencies wherever they sit.
        for outside in ["rustfmt.toml", "shared/src/lib.rs", "shared/Cargo.toml"] {
            assert_eq!(touched(outside, "rust.fmt"), Some(true), "{outside}");
        }
        for above in ["pyproject.toml", "ruff.toml", "crates/.gitignore"] {
            assert_eq!(touched(above, "python.lint"), Some(true), "{above}");
        }
        assert_eq!(touched("crates/a/notes.md", "python.lint"), Some(true));
        assert_eq!(
            touched("config/ruff-base.toml", "python.lint"),
            Some(true),
            "ruff's `extend` can name any path"
        );
    }
}
