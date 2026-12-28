//! `rust.mutants` gets a time limit of its own, and no other check does.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use vibe_check_runner::engine::{self, RunOptions};
use vibe_check_runner::prepare::{self, Request};
use vibe_check_runner::store::ResultCache;
use vibe_check_runner::tools::{Provision, Provisioner, ToolMap};
use vibe_check_testkit::exec::FakeExec;
use vibe_check_testkit::{TestRepo, ToolStubs};

#[test]
fn a_mutation_run_has_hours_where_other_checks_have_the_runs_limit() {
    let mut repo = TestRepo::init();
    repo.write(
        "vibe-check.toml",
        "version = 1\n[rust]\ntest = \"none\"\nmutants = true\n",
    );
    repo.write("Cargo.toml", "[package]\nname = \"a\"\n");
    repo.write("src/lib.rs", "pub fn f() {}\n");
    let base = repo.commit("chore: base");
    repo.write("src/lib.rs", "pub fn g() {}\n");
    repo.commit("feat: a change");

    // The tools are looked for on this `PATH`, and answered by the fake.
    let stubs = ToolStubs::new();
    stubs.add("cargo", "exit 0");
    stubs.add("cargo-mutants", "exit 0");
    let manifest = repo.root().join("Cargo.toml");
    let exec = Arc::new(
        FakeExec::new()
            .with_success("cargo", "cargo 0.0.0\n")
            .with_success("cargo-mutants", "cargo-mutants 0.0.0\n")
            .with_success(
                "cargo locate-project --workspace --message-format plain",
                format!("{manifest}\n"),
            ),
    );
    let prepared = prepare::prepare(&Request {
        root: repo.root().to_owned(),
        base: Some(base),
        select: vec!["rust.mutants".to_owned(), "rust.clippy".to_owned()],
        env: BTreeMap::new(),
        ..Request::default()
    })
    .unwrap();
    let provisioner = Provisioner::new(
        Provision::Path,
        ToolMap::builtin().unwrap(),
        Default::default(),
        repo.root(),
    )
    .unwrap();
    let limit = Duration::from_secs(60);
    let report = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(engine::run(
            prepared,
            provisioner,
            exec.clone(),
            ResultCache::new(None),
            RunOptions {
                timeout: limit,
                path_var: Some(stubs.path().into()),
                ..RunOptions::default()
            },
        ));
    let limit_of = |subcommand: &str| {
        let calls = exec.calls();
        let call = calls
            .iter()
            .find(|c| c.program == "cargo" && c.args[0] == subcommand);
        call.unwrap_or_else(|| panic!("no {subcommand}: {report:#?}"))
            .timeout
    };
    assert_eq!(limit_of("clippy"), limit);
    // Longer than any other check's hour, and shorter than a GitHub job's six.
    let hours = |n: u64| Duration::from_secs(n * 3600);
    assert_eq!(limit_of("mutants"), hours(5));
}
