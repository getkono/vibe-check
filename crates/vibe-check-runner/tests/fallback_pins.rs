//! A JS package manager the repository pins runs at that version in each
//! scope, through mise, and a pin that cannot be read is an error naming its
//! file, never a run of another version.
//!
//! The `mise` stub logs each `mise exec` with the directory it ran in, then
//! runs the command; the `bun` stub reports a version and succeeds.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use camino::{Utf8Path, Utf8PathBuf};
use vibe_check_core::result::{Outcome, Report};
use vibe_check_runner::engine::{self, RunOptions};
use vibe_check_runner::prepare::{self, Request};
use vibe_check_runner::store::ResultCache;
use vibe_check_runner::tools::{self, Provision, Provisioner, ToolMap};
use vibe_check_testkit::exec::PathExec;
use vibe_check_testkit::{TestRepo, ToolStubs};

const CONFIG: &str = "version = 1
[js]
package-manager = \"bun\"
check = \"none\"
typecheck = \"none\"
test = \"none\"

[[js.scope]]
path = \"web\"

[[js.scope]]
path = \"api\"

[[js.scope]]
path = \"docs\"
";

#[test]
fn each_scope_runs_the_bun_its_repository_pins() {
    let mut repo = TestRepo::init();
    repo.write("vibe-check.toml", CONFIG);
    repo.write(
        "web/package.json",
        r#"{"name": "web", "packageManager": "bun@1.3.0+sha512.abc"}"#,
    );
    repo.write("api/package.json", r#"{"name": "api"}"#);
    repo.write("api/.bun-version", "^1\n");
    repo.write("docs/package.json", r#"{"name": "docs"}"#);
    for scope in ["web", "api", "docs"] {
        repo.write(format!("{scope}/bun.lock"), "{}\n");
    }
    repo.commit("chore: base");

    let state = tempfile::tempdir().unwrap();
    let log = Utf8Path::from_path(state.path()).unwrap().join("log");
    let stubs = ToolStubs::new();
    stubs.add(
        "mise",
        &format!("echo \"mise $* [$(basename \"$PWD\")]\" >> {log}\nshift 3\nexec \"$@\""),
    );
    stubs.add(
        "bun",
        "[ \"$1\" = \"--version\" ] && echo \"1.0.0-stub\"\nexit 0",
    );

    let root = repo.root().to_owned();
    let prepared = prepare::prepare(&Request {
        root: root.clone(),
        select: vec!["js".to_owned()],
        env: BTreeMap::new(),
        ..Request::default()
    })
    .unwrap();
    let uses: Vec<(Utf8PathBuf, String)> = prepared
        .planned
        .iter()
        .flat_map(|p| {
            p.def
                .tools()
                .into_iter()
                .map(|t| (p.def.scope.clone(), t.to_owned()))
        })
        .collect();
    let provisioner = Provisioner::new(
        Provision::Mise,
        ToolMap::builtin().unwrap(),
        BTreeMap::new(),
        &root,
    )
    .unwrap()
    .resolve_fallbacks(uses, &|path| tools::read_pin_file(&root, path));
    let options = RunOptions {
        jobs: 4,
        timeout: Duration::from_secs(60),
        path_var: Some(stubs.path().into()),
        ..RunOptions::default()
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let report: Report = runtime.block_on(engine::run(
        prepared,
        provisioner,
        Arc::new(PathExec::new(stubs.path())),
        ResultCache::new(None),
        options,
    ));

    let outcome = |id: &str| {
        report
            .results
            .iter()
            .find(|r| r.id == id)
            .unwrap_or_else(|| panic!("{id}: {report:#?}"))
    };
    assert_eq!(
        outcome("js.install@web").outcome,
        Outcome::Pass,
        "{report:#?}"
    );
    assert_eq!(
        outcome("js.install@docs").outcome,
        Outcome::Pass,
        "{report:#?}"
    );
    let api = outcome("js.install@api");
    assert_eq!(api.outcome, Outcome::Error, "{report:#?}");
    assert!(api.summary.contains("api/.bun-version"), "{}", api.summary);

    let log = std::fs::read_to_string(&log).unwrap();
    for line in [
        "mise exec core:bun@1.3.0 -- bun --version [web]",
        "mise exec core:bun@1.3.0 -- bun install --frozen-lockfile [web]",
        "mise exec core:bun@1.4.5 -- bun install --frozen-lockfile [docs]",
    ] {
        assert!(log.lines().any(|l| l == line), "{line} not in {log}");
    }
    assert!(
        !log.contains("[api]"),
        "a scope whose pin cannot be read runs nothing: {log}"
    );
}
