//! A `[[repo.command]]` marked `order = "first"` starts before the checks it
//! shares an exclusive group with, and before nothing it must wait for.
//!
//! Every stub appends a line to one log when it starts and when it ends, so
//! what is asserted is the order commands ran in, never the report's, which is
//! sorted by id.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use camino::Utf8Path;
use vibe_check_core::result::{Outcome, Report};
use vibe_check_runner::engine::{self, RunOptions};
use vibe_check_runner::prepare::{self, Prepared, Request};
use vibe_check_runner::store::ResultCache;
use vibe_check_runner::tools::{Provision, Provisioner, ToolMap};
use vibe_check_testkit::exec::PathExec;
use vibe_check_testkit::{TestRepo, ToolStubs};

/// The Rust checks that share the `cargo` group and need only `cargo`, and no
/// builtin repository check.
const CONFIG: &str = "version = 1
[rust]
fmt = false
test = \"cargo\"
deny = false
advisories = false
[repo]
commits = \"none\"
actions = []
shell = []
toml = \"none\"
typos = false
deps = \"none\"
";

/// A `[[repo.command]]` running the `gate` stub, which logs `name`.
fn command(name: &str, extra: &str) -> String {
    format!("[[repo.command]]\nname = \"{name}\"\ncommand = [\"gate\", \"{name}\"]\n{extra}")
}

const FIRST: &str = "group = \"cargo\"\norder = \"first\"\n";

struct Fixture {
    repo: TestRepo,
    stubs: ToolStubs,
    state: tempfile::TempDir,
}

impl Fixture {
    fn new(commands: &str) -> Self {
        let mut repo = TestRepo::init();
        repo.write("vibe-check.toml", format!("{CONFIG}{commands}"));
        repo.write(
            "Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        repo.write("src/lib.rs", "pub fn f() {}\n");
        repo.commit("chore: base");
        let state = tempfile::tempdir().unwrap();
        let log = Utf8Path::from_path(state.path()).unwrap().join("log");
        let stubs = ToolStubs::new();
        // A version probe is not the check starting.
        stubs.add(
            "cargo",
            &format!(
                "[ \"$1\" = \"--version\" ] && {{ echo \"cargo 1.0.0-stub\"; exit 0; }}\n\
                 echo \"start cargo $1\" >> {log}\nsleep 0.05\necho \"end cargo $1\" >> {log}"
            ),
        );
        stubs.add(
            "gate",
            &format!(
                "echo \"start $1\" >> {log}\nsleep 0.05\necho \"end $1\" >> {log}\n\
                 [ \"$1\" != broken ]"
            ),
        );
        Self { repo, stubs, state }
    }

    fn prepare(&self) -> Prepared {
        prepare::prepare(&Request {
            root: self.repo.root().to_owned(),
            env: BTreeMap::new(),
            ..Request::default()
        })
        .unwrap()
    }

    fn run(&self, prepared: Prepared, jobs: usize) -> Report {
        let provisioner = Provisioner::new(
            Provision::Path,
            ToolMap::builtin().unwrap(),
            Default::default(),
            self.repo.root(),
        )
        .unwrap();
        let options = RunOptions {
            jobs,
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

    /// Each line the stubs logged, in the order they ran.
    fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.state.path().join("log"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// What started, in order.
    fn started(&self) -> Vec<String> {
        self.log()
            .iter()
            .filter_map(|line| line.strip_prefix("start "))
            .map(str::to_owned)
            .collect()
    }
}

/// Asserts that every check in `report` passed.
fn assert_passed(report: &Report) {
    for result in &report.results {
        assert_eq!(result.outcome, Outcome::Pass, "{}: {report:#?}", result.id);
    }
}

#[test]
fn a_command_marked_first_starts_before_every_cargo_check() {
    let f = Fixture::new(&command("arch", FIRST));
    let mut prepared = f.prepare();
    // The plan is sorted by id, which already puts `repo.*` before `rust.*`:
    // reversed, only the mark can put the command first.
    prepared.planned.reverse();
    let report = f.run(prepared, 1);
    assert_passed(&report);
    let started = f.started();
    assert_eq!(started[0], "arch", "{started:?}");
    for check in ["cargo clippy", "cargo test", "cargo doc"] {
        assert!(started.iter().any(|s| s == check), "{check}: {started:?}");
    }
}

#[test]
fn commands_marked_first_start_in_config_order_before_any_unmarked_one() {
    // Listed against the order of their ids, which is how the plan is sorted,
    // and after unmarked commands whose ids sort before all of them.
    let commands = [
        command("a-unmarked", "group = \"cargo\"\n"),
        command("z", FIRST),
        command("m", FIRST),
        command("b-unmarked", "group = \"cargo\"\n"),
        command("c", FIRST),
    ]
    .concat();
    // One job, and more jobs than checks: there the group alone orders them.
    for jobs in [1, 16] {
        let f = Fixture::new(&commands);
        let report = f.run(f.prepare(), jobs);
        assert_passed(&report);
        let started = f.started();
        assert_eq!(
            started[..5],
            ["z", "m", "c", "a-unmarked", "b-unmarked"],
            "{jobs} job(s): {started:?}"
        );
        assert!(
            started[5..].iter().all(|s| s.starts_with("cargo ")),
            "{jobs} job(s): {started:?}"
        );
        // The group is still exclusive: each ends before the next starts.
        for pair in f.log().chunks(2) {
            let name = pair[0].strip_prefix("start ").unwrap();
            assert_eq!(pair[1], format!("end {name}"), "{:?}", f.log());
        }
    }
}

#[test]
fn without_a_group_first_is_offered_a_job_before_the_other_checks() {
    let commands = [
        command("a-unmarked", ""),
        command("lines", "order = \"first\"\n"),
    ]
    .concat();
    let f = Fixture::new(&commands);
    assert_passed(&f.run(f.prepare(), 1));
    assert_eq!(f.started()[..2], ["lines", "a-unmarked"]);
}

#[test]
fn a_command_marked_first_that_fails_stops_nothing_after_it() {
    let f = Fixture::new(&command("broken", FIRST));
    let report = f.run(f.prepare(), 1);
    for result in &report.results {
        let expected = if result.id == "repo.command.broken" {
            Outcome::Fail
        } else {
            Outcome::Pass
        };
        assert_eq!(result.outcome, expected, "{}: {report:#?}", result.id);
    }
    assert!(f.started().contains(&"cargo test".to_owned()));
}

#[test]
fn a_command_marked_first_waits_for_its_prerequisites_and_is_over_before_a_writer() {
    let commands = [
        command("arch", FIRST),
        command("setup", ""),
        "[[repo.freshness]]\nname = \"gen\"\ncommand = [\"gate\", \"writer\"]\n".to_owned(),
    ]
    .concat();
    let f = Fixture::new(&commands);
    let mut prepared = f.prepare();
    // No key gives a repository command a prerequisite today; the engine must
    // hold to one all the same.
    prepared
        .planned
        .iter_mut()
        .find(|p| p.def.check == "repo.command.arch")
        .unwrap()
        .def
        .requires = vec!["repo.command.setup".to_owned()];
    assert_passed(&f.run(prepared, 16));
    let log = f.log();
    let at = |line: &str| {
        log.iter()
            .position(|l| l == line)
            .unwrap_or_else(|| panic!("no `{line}` in {log:?}"))
    };
    assert!(at("end setup") < at("start arch"), "{log:?}");
    // The writer starts once everything else has ended.
    assert_eq!(at("start writer"), log.len() - 2, "{log:?}");
}
