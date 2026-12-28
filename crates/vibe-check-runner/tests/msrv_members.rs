//! `rust.msrv` excludes the workspace members that declare no
//! `rust-version`, and blocks where no member declares one or a member's
//! manifest cannot be read, rather than passing a check that built nothing.
//! `rust.msrv-fresh` resolves afresh and builds in a throwaway copy of the
//! tree, leaving the committed `Cargo.lock` as it was.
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
    check: &'static str,
}

impl Fixture {
    /// A workspace of `members`, each `(name, rust-version)`, checked by
    /// `rust.msrv`.
    fn new(members: &[(&str, Option<&str>)]) -> Self {
        Self::with("true", "rust.msrv", members)
    }

    /// A workspace of `members` under `msrv = MSRV`, checked by `check`.
    /// The cargo stub's `generate-lockfile` logs the directory it ran in,
    /// the resolver setting and the scope's `src/lib.rs` as it found them,
    /// then rewrites `Cargo.lock` there, or fails where a `FAIL_RESOLVE`
    /// file is in reach. `metadata` prints the `METADATA` file, if any, and a
    /// command for the package `two` fails where there is a `FAIL_TWO` file.
    fn with(msrv: &str, check: &'static str, members: &[(&str, Option<&str>)]) -> Self {
        let mut repo = TestRepo::init();
        repo.write(
            "vibe-check.toml",
            format!("version = 1\n[rust]\nmsrv = {msrv}\n"),
        );
        repo.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n");
        repo.write("Cargo.lock", "# committed\nversion = 4\n");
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
            &format!(
                "echo \"cargo $*\" >> {log}\n\
                 [ \"$1\" = \"--version\" ] && echo \"cargo 1.0.0-stub\"\n\
                 [ \"$1\" = metadata ] && [ -f METADATA ] && cat METADATA\n\
                 case \"$*\" in *\"-p two\"*) [ -f FAIL_TWO ] && exit 101 ;; esac\n\
                 if [ \"$1\" = generate-lockfile ]; then\n\
                 echo \"resolved in $(pwd) with $CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS\" >> {log}\n\
                 echo \"lib.rs: $(cat crates/core/src/lib.rs)\" >> {log}\n\
                 [ -f FAIL_RESOLVE ] && exit 101\n\
                 echo '# regenerated' > Cargo.lock\n\
                 fi\n\
                 exit 0"
            ),
        );
        stubs.add("cargo-hack", "echo \"cargo-hack 0.0.0-stub\"\nexit 0");
        Self {
            repo,
            stubs,
            state,
            check,
        }
    }

    fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.state.path().join("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn run(&self) -> CheckResult {
        self.run_against(None)
    }

    /// A run, comparing a failure against `base` where it is given.
    fn run_against(&self, base: Option<String>) -> CheckResult {
        let prepared = prepare::prepare(&Request {
            root: self.repo.root().to_owned(),
            select: vec![self.check.to_owned()],
            base,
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

/// The directory `generate-lockfile` ran in, and the resolver setting it
/// saw, from the stub's log.
fn resolved_in(f: &Fixture) -> (String, String) {
    let line = f
        .log()
        .into_iter()
        .find_map(|l| l.strip_prefix("resolved in ").map(str::to_owned))
        .expect("generate-lockfile ran");
    let (dir, resolver) = line.split_once(" with ").unwrap();
    (dir.to_owned(), resolver.to_owned())
}

fn committed_lockfile(f: &Fixture) -> String {
    std::fs::read_to_string(f.repo.root().join("Cargo.lock")).unwrap()
}

#[test]
fn fresh_resolves_and_builds_in_a_copy_and_leaves_the_tree_alone() {
    let f = Fixture::with(
        "\"fresh\"",
        "rust.msrv-fresh",
        &[("core", Some("1.80")), ("xtask", None)],
    );
    // An uncommitted edit is part of the tree under test, so the copy has it.
    f.repo
        .write("crates/core/src/lib.rs", "pub fn edited() {}\n");
    let result = f.run();
    assert_eq!(result.outcome, Outcome::Pass, "{result:#?}");
    assert_eq!(
        f.hack_runs(),
        [
            "cargo hack check --rust-version --workspace --locked --exclude xtask \
             --message-format=json --all-features"
        ]
    );
    let (dir, resolver) = resolved_in(&f);
    assert_eq!(resolver, "fallback");
    assert_ne!(Utf8Path::new(&dir), f.repo.root());
    assert!(!Utf8Path::new(&dir).exists(), "the copy {dir} is removed");
    assert!(
        f.log().iter().any(|l| l == "lib.rs: pub fn edited() {}"),
        "{:#?}",
        f.log()
    );
    assert_eq!(committed_lockfile(&f), "# committed\nversion = 4\n");
}

#[test]
fn a_fresh_resolution_that_fails_blocks() {
    let f = Fixture::with("\"both\"", "rust.msrv-fresh", &[("core", Some("1.80"))]);
    // Untracked and not ignored: in the tree, so in the copy.
    f.repo.write("FAIL_RESOLVE", "");
    let result = f.run();
    assert_eq!(result.outcome, Outcome::Fail, "{result:#?}");
    assert!(
        result.summary.contains("cargo generate-lockfile"),
        "{}",
        result.summary
    );
    assert_eq!(f.hack_runs(), Vec::<String>::new());
    assert_eq!(committed_lockfile(&f), "# committed\nversion = 4\n");
}

#[test]
fn a_fresh_baseline_resolves_in_a_copy_of_the_merge_base() {
    let mut f = Fixture::with("\"fresh\"", "rust.msrv-fresh", &[("core", Some("1.80"))]);
    f.repo.write("FAIL_RESOLVE", "");
    let base = f.repo.commit("chore: fail on the base");
    f.repo.write(
        "vibe-check.toml",
        "version = 1\n[rust]\nmsrv = \"fresh\"\n[baseline]\n\"rust.msrv-fresh\" = true\n",
    );
    f.repo.commit("chore: baseline the fresh check");
    let result = f.run_against(Some(base));
    assert!(
        !result.summary.contains("baseline unavailable"),
        "{result:#?}"
    );
    // Once in the head's copy, once in the base's: never in the shared
    // merge-base checkout, whose committed lockfile later baselines read.
    let dirs: Vec<String> = f
        .log()
        .into_iter()
        .filter_map(|l| l.strip_prefix("resolved in ").map(str::to_owned))
        .collect();
    assert_eq!(dirs.len(), 2, "{:#?}", f.log());
    for dir in dirs {
        assert!(dir.contains("/tree with "), "{dir}");
    }
}

#[test]
fn members_that_need_different_features_each_run() {
    let mut f = Fixture::with(
        "false\n[rust.msrv-test]\nfeatures = [\"x\"]",
        "rust.msrv-test",
        &[("one", Some("1.80")), ("two", Some("1.80"))],
    );
    f.repo.write(
        "crates/two/Cargo.toml",
        "[package]\nname = \"two\"\nversion = \"0.1.0\"\nrust-version = \"1.80\"\n\
         [features]\nx = []\n",
    );
    f.repo.write(
        "METADATA",
        r#"{"packages": [
            {"name": "one", "rust_version": "1.80", "features": {}},
            {"name": "two", "rust_version": "1.80", "features": {"x": []}}
        ]}"#,
    );
    f.repo.commit("feat: a feature only one member has");
    let runs = [
        "cargo hack test --rust-version --locked -p one",
        "cargo hack test --rust-version --locked -p two --features x",
    ];
    let result = f.run();
    assert_eq!(result.outcome, Outcome::Pass, "{result:#?}");
    assert_eq!(f.hack_runs(), runs);

    // The first run still passes, so the second alone fails the check.
    f.repo.write("FAIL_TWO", "");
    let result = f.run();
    assert_eq!(result.outcome, Outcome::Fail, "{result:#?}");
    assert_eq!(f.hack_runs(), [runs, runs].concat());
}

#[test]
fn members_cargo_cannot_list_block_without_running() {
    let toolchain = "true\n[[rust.msrv-test.toolchain]]\nversion = \"1.88\"\n\
                     features = [\"core\"]";
    for check in ["rust.msrv", "rust.msrv-test"] {
        let mut f = Fixture::with(toolchain, check, &[("core", Some("1.80"))]);
        f.repo.write(
            "crates/core/Cargo.toml",
            "[package]\nname = \"core\"\nversion = \"0.1.0\"\nrust-version = \"1.80\"\n\
             [features]\ncore = []\n",
        );
        f.repo.commit("feat: a feature");
        // The stub prints nothing for `cargo metadata`.
        let result = f.run();
        assert_eq!(result.outcome, Outcome::Error, "{result:#?}");
        assert!(
            result
                .summary
                .contains("cannot read what `cargo metadata` printed"),
            "{}",
            result.summary
        );
        assert_eq!(f.hack_runs(), Vec::<String>::new());
    }
}
