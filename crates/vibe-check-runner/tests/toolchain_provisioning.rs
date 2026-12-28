//! The Rust toolchain is provisioned once, serially, before any Rust check
//! starts, and a tool that could not be provisioned is an error, never a
//! failure or a pass.
//!
//! The stubs model a fresh runner: `rustup` installs the toolchain the
//! repository's `rust-toolchain.toml` names and fails, as rustup does when
//! two installs race on `~/.rustup/downloads`, if another install is already
//! in progress; `cargo`, like rustup's proxy, installs the toolchain on first
//! use when it is not there yet.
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
use vibe_check_runner::tools::{Provision, Provisioner, ToolMap};
use vibe_check_testkit::exec::PathExec;
use vibe_check_testkit::{TestRepo, ToolStubs};

/// The default Rust checks, whose tools are stubbed here; the run selects
/// only them.
const CONFIG: &str = "version = 1
[rust]
test = \"cargo\"
";

/// The rustup error a lost race prints, from getkono/euripos run 49068610421.
const RACE: &str = "error: component download failed for clippy-x86_64-unknown-linux-gnu: \
                    could not rename 'downloaded' file from 'x.partial' to 'x': No such file \
                    or directory (os error 2)";

/// `rustup toolchain install`, failing when another install holds the lock.
fn rustup(state: &Utf8Path) -> String {
    format!(
        r#"echo "rustup $*" >> {state}/log
mkdir {state}/lock 2>/dev/null || {{ echo "{RACE}" >&2; exit 1; }}
sleep 0.3
touch {state}/installed
rmdir {state}/lock"#
    )
}

/// `cargo`: installs the toolchain on first use, as rustup's proxy does,
/// then succeeds at everything.
fn cargo(state: &Utf8Path) -> String {
    format!(
        r#"echo "cargo $*" >> {state}/log
[ -e {state}/installed ] || rustup toolchain install || exit 1
[ "$1" = "--version" ] && echo "cargo 1.0.0-stub"
exit 0"#
    )
}

struct Fixture {
    repo: TestRepo,
    stubs: ToolStubs,
    state: tempfile::TempDir,
}

impl Fixture {
    fn new(toolchain_file: bool) -> Self {
        Self::with(toolchain_file, CONFIG)
    }

    fn with(toolchain_file: bool, config: &str) -> Self {
        let mut repo = TestRepo::init();
        repo.write("vibe-check.toml", config);
        repo.write(
            "Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
             rust-version = \"1.85\"\n[features]\nh3 = []\n",
        );
        repo.write("src/lib.rs", "pub fn f() {}\n");
        if toolchain_file {
            repo.write(
                "rust-toolchain.toml",
                "[toolchain]\nchannel = \"stable\"\ncomponents = [\"clippy\", \"llvm-tools\"]\n",
            );
        }
        repo.commit("chore: base");
        let state = tempfile::tempdir().unwrap();
        let dir = Utf8Path::from_path(state.path()).unwrap().to_owned();
        let stubs = ToolStubs::new();
        stubs.add("rustup", &rustup(&dir));
        stubs.add("cargo", &cargo(&dir));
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
        let provisioner = Provisioner::new(
            Provision::Path,
            ToolMap::builtin().unwrap(),
            Default::default(),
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

fn outcomes(report: &Report) -> BTreeMap<String, Outcome> {
    report
        .results
        .iter()
        .map(|r| (r.id.clone(), r.outcome))
        .collect()
}

#[test]
fn the_toolchain_is_installed_once_before_any_rust_check_starts() {
    let f = Fixture::new(true);
    let report = f.run();
    let outcomes = outcomes(&report);
    assert!(outcomes.keys().any(|id| id == "rust.deny"), "{outcomes:?}");
    for (id, outcome) in &outcomes {
        assert_eq!(*outcome, Outcome::Pass, "{id}: {report:#?}");
    }
    let log = f.log();
    let installs: Vec<&String> = log.iter().filter(|l| l.starts_with("rustup ")).collect();
    assert_eq!(
        installs,
        ["rustup toolchain install --no-self-update"],
        "{log:#?}"
    );
    assert!(log[0].starts_with("rustup "), "installed first: {log:#?}");
}

#[test]
fn a_failed_install_is_one_error_that_blocks_every_rust_check() {
    let f = Fixture::new(true);
    f.stubs.add(
        "rustup",
        &format!(
            "echo \"rustup $*\" >> {}/log\necho \"{RACE}\" >&2\nexit 1",
            f.state()
        ),
    );
    let report = f.run();
    let outcomes = outcomes(&report);
    assert!(!outcomes.is_empty());
    for result in &report.results {
        assert_eq!(result.outcome, Outcome::Error, "{}: {report:#?}", result.id);
        assert!(
            result
                .summary
                .contains("the Rust toolchain could not be provisioned"),
            "{}: {}",
            result.id,
            result.summary
        );
    }
    let installs = f.log().iter().filter(|l| l.starts_with("rustup ")).count();
    assert_eq!(installs, 1, "provisioned once: {:#?}", f.log());
    let notices: Vec<&String> = report
        .notices
        .iter()
        .filter(|n| n.contains("could not be provisioned"))
        .collect();
    assert_eq!(notices.len(), 1, "reported once: {:#?}", report.notices);
    assert!(notices[0].contains("could not rename 'downloaded' file"));
}

#[test]
fn a_tool_that_fails_to_provision_mid_check_is_an_error_not_a_failure() {
    // No toolchain file, so nothing is provisioned up front, and cargo-deny's
    // own run of cargo loses the race.
    let f = Fixture::new(false);
    f.stubs.add(
        "cargo",
        &format!(
            r#"echo "cargo $*" >> {}/log
case "$1" in
  --version) echo "cargo 1.0.0-stub" ;;
  deny) echo "{RACE}" >&2; exit 1 ;;
esac
exit 0"#,
            f.state()
        ),
    );
    let report = f.run();
    let deny = report.results.iter().find(|r| r.id == "rust.deny").unwrap();
    assert_eq!(deny.outcome, Outcome::Error, "{report:#?}");
    assert!(
        deny.summary.contains("a tool failed to provision"),
        "{}",
        deny.summary
    );
    assert!(
        !f.log().iter().any(|l| l.starts_with("rustup ")),
        "no toolchain file, nothing provisioned: {:#?}",
        f.log()
    );
}

/// Tests of a feature that needs a newer toolchain, beside the default checks.
fn newer() -> String {
    format!("{CONFIG}[[rust.msrv-test.toolchain]]\nversion = \"1.94\"\nfeatures = [\"h3\"]\n")
}

/// The checks of [`newer`], over a cargo that lists the fixture's package.
fn newer_fixture() -> Fixture {
    let f = Fixture::with(true, &newer());
    f.stubs.add("cargo-hack", "echo \"cargo-hack 0.0.0-stub\"");
    let metadata = r#"{"packages":[{"name":"a","rust_version":"1.85","features":{"h3":[]}}]}"#;
    f.stubs.add(
        "cargo",
        &format!(
            "[ \"$1\" = metadata ] && echo '{metadata}' && exit 0\n{}",
            cargo(f.state())
        ),
    );
    f
}

#[test]
fn a_newer_toolchain_for_a_feature_is_installed_before_any_check_starts() {
    let f = newer_fixture();
    let report = f.run();
    for (id, outcome) in outcomes(&report) {
        assert_eq!(outcome, Outcome::Pass, "{id}: {report:#?}");
    }
    let log = f.log();
    let install = "rustup toolchain install 1.94 --profile minimal --no-self-update";
    let installs: Vec<&String> = log.iter().filter(|l| l.starts_with("rustup ")).collect();
    assert_eq!(
        installs,
        ["rustup toolchain install --no-self-update", install],
        "{log:#?}"
    );
    assert!(log[1] == install, "installed first: {log:#?}");
    let run = "cargo +1.94 hack test --locked -p a --features h3".to_owned();
    assert!(log.contains(&run), "{log:#?}");
}

#[test]
fn a_newer_toolchain_that_cannot_be_installed_blocks_its_own_check_alone() {
    for (rustup, why) in [
        (
            Some("[ \"$3\" = 1.94 ] && exit 1\nexit 0"),
            "failed (exit 1)",
        ),
        (None, "rustup is not installed"),
    ] {
        let f = newer_fixture();
        // The toolchain file's install is stubbed as done.
        std::fs::write(f.state().join("installed"), "").unwrap();
        match rustup {
            Some(body) => f.stubs.add("rustup", body),
            None => std::fs::remove_file(f.stubs.dir().join("rustup")).unwrap(),
        }
        let report = f.run();
        for result in &report.results {
            let expected = if result.id == "rust.msrv-test#1.94" {
                assert!(result.summary.contains(why), "{}", result.summary);
                Outcome::Error
            } else {
                Outcome::Pass
            };
            assert_eq!(result.outcome, expected, "{}: {report:#?}", result.id);
        }
    }
}

/// The default checks, and one for each of two other targets.
fn targets() -> String {
    format!("{CONFIG}targets = [\"wasm32-wasip1\", \"x86_64-unknown-linux-musl\"]\n")
}

#[test]
fn a_target_is_installed_into_the_toolchain_before_any_check_starts() {
    for toolchain_file in [true, false] {
        let f = Fixture::with(toolchain_file, &targets());
        let report = f.run();
        for (id, outcome) in outcomes(&report) {
            assert_eq!(outcome, Outcome::Pass, "{id}: {report:#?}");
        }
        let log = f.log();
        let mut expected = vec![
            "rustup target add wasm32-wasip1",
            "rustup target add x86_64-unknown-linux-musl",
        ];
        if toolchain_file {
            expected.insert(0, "rustup toolchain install --no-self-update");
        }
        assert_eq!(log[..expected.len()], expected, "{log:#?}");
        let run = "cargo check --workspace --release --target wasm32-wasip1 \
                   --message-format=json --locked --all-features";
        assert!(log.iter().any(|l| l == run), "{log:#?}");
    }
}

#[test]
fn a_target_is_installed_into_the_toolchain_its_scope_uses() {
    // The scope's own toolchain file, one above it, and none at all.
    for (file, dir) in [
        (Some("crates/app/rust-toolchain.toml"), "crates/app"),
        (Some("crates/rust-toolchain.toml"), "crates"),
        (None, "crates/app"),
    ] {
        let config = "version = 1\n[rust]\ntest = \"cargo\"\n\
                      targets = [\"wasm32-wasip1\"]\n[[rust.scope]]\n\
                      path = \".\"\n[[rust.scope]]\npath = \"crates/app\"\n";
        let mut f = Fixture::with(false, config);
        f.repo.write(
            "crates/app/Cargo.toml",
            "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        f.repo.write("crates/app/src/lib.rs", "pub fn f() {}\n");
        if let Some(file) = file {
            f.repo.write(file, "[toolchain]\nchannel = \"1.94\"\n");
        }
        f.repo.commit("feat: a nested workspace");
        f.stubs.add(
            "rustup",
            &format!(
                "echo \"$PWD $*\" >> {0}/rustup-log\ntouch {0}/installed",
                f.state()
            ),
        );
        let report = f.run();
        for (id, outcome) in outcomes(&report) {
            assert_eq!(outcome, Outcome::Pass, "{id}: {report:#?}");
        }
        let log = std::fs::read_to_string(f.state().join("rustup-log")).unwrap();
        let root = f.repo.root().canonicalize_utf8().unwrap();
        let expected =
            [root.clone(), root.join(dir)].map(|d| format!("{d} target add wasm32-wasip1"));
        let added: Vec<&str> = log.lines().filter(|l| l.contains(" target ")).collect();
        assert_eq!(added, expected, "{file:?}: {log}");
    }
}

#[test]
fn a_target_that_cannot_be_installed_blocks_its_own_check_alone() {
    let f = Fixture::with(true, &targets());
    std::fs::write(f.state().join("installed"), "").unwrap();
    f.stubs.add(
        "rustup",
        "[ \"$3\" = wasm32-wasip1 ] || exit 0\n\
         echo \"error: component 'rust-std' for target '$3' is unavailable\" >&2\nexit 1",
    );
    let report = f.run();
    for result in &report.results {
        let expected = if result.id == "rust.targets#wasm32-wasip1" {
            let why = "failed (exit 1): error: component 'rust-std'";
            assert!(result.summary.contains(why), "{}", result.summary);
            Outcome::Error
        } else {
            Outcome::Pass
        };
        assert_eq!(result.outcome, expected, "{}: {report:#?}", result.id);
    }
}

#[test]
fn a_target_without_rustup_is_an_error() {
    // No toolchain file, so nothing but the targets needs rustup.
    let f = Fixture::with(false, &targets());
    std::fs::write(f.state().join("installed"), "").unwrap();
    std::fs::remove_file(f.stubs.dir().join("rustup")).unwrap();
    let report = f.run();
    for result in &report.results {
        let expected = if result.id.starts_with("rust.targets#") {
            let why = "rustup is not installed";
            assert!(result.summary.contains(why), "{}", result.summary);
            Outcome::Error
        } else {
            Outcome::Pass
        };
        assert_eq!(result.outcome, expected, "{}: {report:#?}", result.id);
    }
}

#[test]
fn a_toolchain_that_cannot_be_installed_is_not_asked_for_a_target() {
    let f = Fixture::with(true, &targets());
    f.stubs.add(
        "rustup",
        &format!("echo \"rustup $*\" >> {}/log\nexit 1", f.state()),
    );
    let report = f.run();
    for result in &report.results {
        assert_eq!(result.outcome, Outcome::Error, "{}: {report:#?}", result.id);
    }
    let log = f.log();
    assert_eq!(log, ["rustup toolchain install --no-self-update"]);
}
