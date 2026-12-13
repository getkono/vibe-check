//! `rust.msrv` excludes the workspace members that declare no
//! `rust-version`, and blocks where no member declares one or a member's
//! manifest cannot be read, rather than passing a check that built nothing.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use camino::Utf8Path;
use vibe_check_core::result::{CheckResult, Outcome};
use vibe_check_runner::engine::{self, RunOptions};
use vibe_check_runner::prepare::{self, Request};
use vibe_check_runner::store::ResultCache;
use vibe_check_runner::tools::{Provision, Provisioner, ToolMap};
use vibe_check_testkit::exec::PathExec;
use vibe_check_testkit::{TestRepo, ToolStubs};

struct Fixture {
    repo: TestRepo,
    stubs: ToolStubs,
    state: tempfile::TempDir,
}

impl Fixture {
    /// A workspace of `members`, each `(name, rust-version)`.
    fn new(members: &[(&str, Option<&str>)]) -> Self {
        let mut repo = TestRepo::init();
        repo.write("vibe-check.toml", "version = 1\n[rust]\nmsrv = true\n");
        repo.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n");
        for (name, rust_version) in members {
            let floor =
                rust_version.map_or_else(String::new, |v| format!("rust-version = \"{v}\"\n"));
            repo.write(
                format!("crates/{name}/Cargo.toml"),
                format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n{floor}"),
            );
            repo.write(format!("crates/{name}/src/lib.rs"), "pub fn f() {}\n");
        }
        repo.commit("chore: base");
        let state = tempfile::tempdir().unwrap();
        let log = Utf8Path::from_path(state.path()).unwrap().join("log");
        let stubs = ToolStubs::new();
        stubs.add(
            "cargo",
            &format!("echo \"cargo $*\" >> {log}\n[ \"$1\" = \"--version\" ] && echo \"cargo 1.0.0-stub\"\nexit 0"),
        );
        stubs.add("cargo-hack", "echo \"cargo-hack 0.0.0-stub\"\nexit 0");
        Self { repo, stubs, state }
    }

    fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.state.path().join("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn run(&self) -> CheckResult {
        let prepared = prepare::prepare(&Request {
            root: self.repo.root().to_owned(),
            select: vec!["rust.msrv".to_owned()],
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
            timeout: Duration::from_secs(60),
            path_var: Some(self.stubs.path().into()),
            ..RunOptions::default()
        };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let report = runtime.block_on(engine::run(
            prepared,
            provisioner,
            Arc::new(PathExec::new(self.stubs.path())),
            ResultCache::new(None),
            options,
        ));
        let mut results = report.results;
        assert_eq!(results.len(), 1, "{results:#?}");
        results.remove(0)
    }

    fn hack_runs(&self) -> Vec<String> {
        self.log()
            .into_iter()
            .filter(|l| l.starts_with("cargo hack "))
            .collect()
    }
}

#[test]
fn members_without_a_rust_version_are_excluded() {
    let f = Fixture::new(&[("core", Some("1.80")), ("ffi", None), ("xtask", None)]);
    let result = f.run();
    assert_eq!(result.outcome, Outcome::Pass, "{result:#?}");
    assert_eq!(
        f.hack_runs(),
        [
            "cargo hack check --rust-version --workspace --locked --exclude ffi --exclude xtask \
             --message-format=json --all-features"
        ]
    );
}

#[test]
fn no_member_with_a_rust_version_blocks_without_running() {
    let f = Fixture::new(&[("ffi", None)]);
    let result = f.run();
    assert_eq!(result.outcome, Outcome::Error, "{result:#?}");
    assert!(
        result
            .summary
            .contains("no workspace member declares a rust-version"),
        "{}",
        result.summary
    );
    assert_eq!(f.hack_runs(), Vec::<String>::new());
}

#[test]
fn an_unparsable_member_manifest_blocks_and_is_named() {
    let mut f = Fixture::new(&[("core", Some("1.80"))]);
    f.repo.write("crates/broken/Cargo.toml", "[package\n");
    f.repo.commit("chore: break a manifest");
    let result = f.run();
    assert_eq!(result.outcome, Outcome::Error, "{result:#?}");
    assert!(
        result
            .summary
            .contains("cannot parse crates/broken/Cargo.toml"),
        "{}",
        result.summary
    );
    assert_eq!(f.hack_runs(), Vec::<String>::new());
}
