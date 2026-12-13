//! Tools provisioned through mise are provisioned one at a time: a pin in
//! the repository's `mise.toml` that no check needs cannot fail a check, a
//! tool mise cannot provision is an error carrying mise's own error, never a
//! pass or a failure, and mise never reads the user's own configuration.
//!
//! The `mise` stub models `mise exec`: with no tool named it installs the
//! whole toolset and fails on the repository's Java pin, as it did in the
//! getkono/euripos trial (run 49068037228); with tools named it installs
//! those only, failing for any listed in the state directory's `fail` file
//! (at the probe) or `fail-step` file (on the check's own run), and
//! otherwise runs the command.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use camino::Utf8Path;
use vibe_check_core::result::{Outcome, Report};
use vibe_check_runner::engine::{self, RunOptions};
use vibe_check_runner::prepare::{self, Request};
use vibe_check_runner::store::ResultCache;
use vibe_check_runner::tools::{self, NO_MISE_CONFIG, Provision, Provisioner, ToolMap};
use vibe_check_testkit::exec::PathExec;
use vibe_check_testkit::{TestRepo, ToolStubs};

const CONFIG: &str = "version = 1
[rust]
test = \"cargo\"
";

/// The repository's own pins: one that does not resolve and no Rust check
/// needs, and cargo-deny's.
const MISE_TOML: &str = "[tools]
java = \"temurin-21.0.12+101.0.LTS\"
\"aqua:EmbarkStudios/cargo-deny\" = \"0.20.0\"
";

/// What mise prints when an install fails: the cause, then two lines of
/// footer that say nothing about it.
const FOOTER: &str = "mise ERROR Version: 2026.11.14 linux-x64 (2026-11-24)
mise ERROR Run with --verbose or MISE_VERBOSE=1 for more information";
const JAVA: &str = "mise ERROR Failed to install core:java@temurin-21.0.12+101.0.LTS: no \
                    matching version";
const EXE: &str = "mise ERROR Failed to install aqua:EmbarkStudios/cargo-deny: option `exe` \
                   is not used by the github backend";

fn mise(state: &Utf8Path) -> String {
    format!(
        r#"echo "mise $* [$MISE_GLOBAL_CONFIG_FILE] [$MISE_SYSTEM_CONFIG_FILE] [$MISE_CEILING_PATHS]" >> {state}/log
[ "$1" = exec ] || exit 2
shift
tools=""
while [ $# -gt 0 ] && [ "$1" != "--" ]; do tools="$tools $1"; shift; done
shift
if [ -z "$tools" ]; then
  cat {state}/java {state}/footer >&2; exit 1
fi
for file in fail fail-step; do
  [ -e {state}/$file ] || continue
  [ $file = fail-step ] && [ "$2" = "--version" ] && continue
  case "$tools" in *"$(cat {state}/$file)"*)
    cat {state}/exe {state}/footer >&2; exit 1 ;;
  esac
done
exec "$@""#
    )
}

/// The checks that run cargo-deny.
const DENY: &[&str] = &["rust.advisories", "rust.deny"];

struct Fixture {
    repo: TestRepo,
    stubs: ToolStubs,
    state: tempfile::TempDir,
}

impl Fixture {
    fn new(mise_toml: &str) -> Self {
        let mut repo = TestRepo::init();
        repo.write("vibe-check.toml", CONFIG);
        repo.write("mise.toml", mise_toml);
        repo.write(
            "Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        repo.write("src/lib.rs", "pub fn f() {}\n");
        repo.commit("chore: base");
        let state = tempfile::tempdir().unwrap();
        let dir = Utf8Path::from_path(state.path()).unwrap().to_owned();
        for (name, text) in [("java", JAVA), ("exe", EXE), ("footer", FOOTER)] {
            std::fs::write(dir.join(name), format!("{text}\n")).unwrap();
        }
        let stubs = ToolStubs::new();
        stubs.add("mise", &mise(&dir));
        stubs.add(
            "cargo",
            "[ \"$1\" = \"--version\" ] && echo \"cargo 1.0.0-stub\"\nexit 0",
        );
        stubs.add(
            "cargo-deny",
            "[ \"$1\" = \"--version\" ] && echo \"cargo-deny 0.0.0-stub\"\nexit 0",
        );
        Self { repo, stubs, state }
    }

    fn state(&self) -> &Utf8Path {
        Utf8Path::from_path(self.state.path()).unwrap()
    }

    fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.state().join("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn run(&self) -> Report {
        let prepared = prepare::prepare(&Request {
            root: self.repo.root().to_owned(),
            select: vec!["rust".to_owned()],
            env: BTreeMap::new(),
            ..Request::default()
        })
        .unwrap();
        let pins = tools::repo_mise_pins(&[(
            self.repo.root().join("mise.toml"),
            std::fs::read_to_string(self.repo.root().join("mise.toml")).unwrap(),
        )])
        .unwrap();
        let provisioner = Provisioner::new(
            Provision::Mise,
            ToolMap::builtin().unwrap(),
            pins,
            self.repo.root(),
        )
        .unwrap();
        let options = RunOptions {
            jobs: 8,
            timeout: Duration::from_secs(60),
            path_var: Some(self.stubs.path().into()),
            ..RunOptions::default()
        };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(engine::run(
            prepared,
            provisioner,
            Arc::new(PathExec::new(self.stubs.path())),
            ResultCache::new(None),
            options,
        ))
    }
}

#[test]
fn a_pin_no_check_needs_touches_no_rust_check() {
    let f = Fixture::new(MISE_TOML);
    let report = f.run();
    assert!(report.results.iter().any(|r| r.id == "rust.deny"));
    for result in &report.results {
        assert_eq!(result.outcome, Outcome::Pass, "{}: {report:#?}", result.id);
    }
    let log = f.log();
    assert!(
        log.iter()
            .any(|l| l.starts_with("mise exec aqua:EmbarkStudios/cargo-deny -- cargo deny")),
        "the repository's cargo-deny pin is used, under its own key: {log:#?}"
    );
    let ceiling = f.repo.root().parent().unwrap();
    for line in &log {
        assert!(
            !line.starts_with("mise exec --"),
            "a bare mise exec: {line}"
        );
        assert!(
            line.ends_with(&format!(
                "[{NO_MISE_CONFIG}] [{NO_MISE_CONFIG}] [{ceiling}]"
            )),
            "mise read the user's own configuration, or one above the repository: {line}"
        );
    }
}

#[test]
fn a_tool_mise_cannot_provision_is_an_error_carrying_mises_own_error() {
    let f = Fixture::new("[tools]\njava = \"temurin-21.0.12+101.0.LTS\"\n");
    std::fs::write(f.state().join("fail"), "cargo-deny").unwrap();
    let report = f.run();
    for result in &report.results {
        if DENY.contains(&result.id.as_str()) {
            assert_eq!(result.outcome, Outcome::Error, "{report:#?}");
            assert!(
                result
                    .summary
                    .contains("option `exe` is not used by the github backend"),
                "{}",
                result.summary
            );
            assert!(!result.summary.contains("--verbose"), "{}", result.summary);
        } else {
            assert_eq!(result.outcome, Outcome::Pass, "{}: {report:#?}", result.id);
        }
    }
}

#[test]
fn a_tool_that_fails_to_provision_on_its_own_run_is_never_a_pass_or_a_failure() {
    let f = Fixture::new("[tools]\njava = \"temurin-21.0.12+101.0.LTS\"\n");
    std::fs::write(f.state().join("fail-step"), "cargo-deny").unwrap();
    let report = f.run();
    for result in &report.results {
        if DENY.contains(&result.id.as_str()) {
            assert_eq!(result.outcome, Outcome::Error, "{report:#?}");
            assert!(
                result.summary.contains("a tool failed to provision")
                    && result
                        .summary
                        .contains("option `exe` is not used by the github backend"),
                "{}",
                result.summary
            );
        } else {
            assert_eq!(result.outcome, Outcome::Pass, "{}: {report:#?}", result.id);
        }
    }
}
