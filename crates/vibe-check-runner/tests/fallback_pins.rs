//! A JS package manager the repository pins runs at that version in each
//! scope, through mise, and a pin that cannot be read is an error naming its
//! file, never a run of another version. So does a check tool or toolchain
//! the root's mise configuration pins.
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
    .resolve_fallbacks(uses, &[], &tools::RepoFiles { root: &root });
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

/// A pin in a `conf.d` fragment, a `.local` file or the selected
/// environment's file, read from the checkout on disk, names the key mise
/// is told to provide; the file of highest precedence names it.
#[test]
fn every_mise_configuration_file_on_disk_names_the_pin() {
    let repo = TestRepo::init();
    repo.write(
        "web/.config/mise/conf.d/js.toml",
        "[tools]\n\"aqua:oven-sh/bun\" = \"1.2.0\"\n",
    );
    repo.write("api/mise.toml", "[tools]\nbun = \"1.1.0\"\n");
    repo.write("api/mise.local.toml", "[tools]\n\"core:bun\" = \"1.3.0\"\n");
    repo.write(
        "docs/mise.staging.toml",
        "[tools]\n\"core:bun\" = \"1.3.1\"\n",
    );
    repo.write(
        "other/mise.staging.toml",
        "[tools]\n\"core:bun\" = \"1.3.1\"\n",
    );
    let root = repo.root().to_owned();
    let uses = ["web", "api", "docs", "other"].map(|s| (Utf8PathBuf::from(s), "bun".to_owned()));
    let env = |name: &str| (name == "MISE_ENV").then(|| "staging".to_owned());
    let envs = tools::mise_environments(&env);
    let provisioner = |envs: &[String]| {
        Provisioner::new(
            Provision::Mise,
            ToolMap::builtin().unwrap(),
            BTreeMap::new(),
            &root,
        )
        .unwrap()
        .resolve_fallbacks(uses.clone(), envs, &tools::RepoFiles { root: &root })
    };
    let staging = provisioner(&envs);
    let spec = |p: &Provisioner, scope: &str| {
        p.command(Utf8Path::new(scope), Some("bun"), "bun", &[]).1[1].clone()
    };
    assert_eq!(spec(&staging, "web"), "aqua:oven-sh/bun");
    assert_eq!(
        spec(&staging, "api"),
        "core:bun",
        "mise.local.toml outranks mise.toml"
    );
    assert_eq!(spec(&staging, "docs"), "core:bun");
    let none = provisioner(&[]);
    assert_eq!(
        spec(&none, "other"),
        "core:bun@1.4.5",
        "an environment not selected pins nothing"
    );
}

/// A check tool or toolchain pinned in any mise configuration file at the
/// root, `.tool-versions` included, read from the checkout on disk, names
/// the key mise is told to provide in place of the tool map's pin; one that
/// cannot be read is an error naming it.
#[test]
fn every_mise_configuration_file_at_the_root_pins_a_check_tool() {
    let repo = TestRepo::init();
    repo.write(
        ".config/mise/config.toml",
        "[tools]\n\"aqua:EmbarkStudios/cargo-deny\" = \"0.20.0\"\n",
    );
    repo.write(".tool-versions", "shellcheck 0.11.0\nrust 1.90.0\n");
    repo.write("mise.toml", "[tools]\nrust = \"1.89.0\"\n");
    repo.write(".mise.toml", "[tools]\n\"core:rust\" = \"1.91.0\"\n");
    let root = repo.root().to_owned();
    let pins = tools::root_mise_pins(&[], &tools::RepoFiles { root: &root }).unwrap();
    let p = Provisioner::new(Provision::Mise, ToolMap::builtin().unwrap(), pins, &root).unwrap();
    let spec = |tool: &str, program: &str| {
        p.command(Utf8Path::new("."), Some(tool), program, &[])
            .1
            .get(1)
            .cloned()
    };
    assert_eq!(
        spec("cargo-deny", "cargo").as_deref(),
        Some("aqua:EmbarkStudios/cargo-deny")
    );
    assert_eq!(
        spec("shellcheck", "shellcheck").as_deref(),
        Some("shellcheck")
    );
    assert_eq!(
        spec("cargo", "cargo").as_deref(),
        Some("core:rust"),
        ".mise.toml outranks mise.toml and .tool-versions"
    );
    assert_eq!(
        spec("actionlint", "actionlint").as_deref(),
        Some("aqua:rhysd/actionlint@1.7.12"),
        "a tool the repository does not pin runs at the tool map's version"
    );

    repo.write(".config/mise/conf.d/ci.toml", "[tools\n");
    let err = tools::root_mise_pins(&[], &tools::RepoFiles { root: &root }).unwrap_err();
    assert!(
        err.starts_with(".config/mise/conf.d/ci.toml: "),
        "an unparsable pin file is an error, not the tool map's version: {err}"
    );
}

/// A root pin file that a symbolic link resolves outside the repository is
/// an error, never read.
#[test]
fn a_root_pin_file_linked_outside_the_repository_is_refused() {
    let repo = TestRepo::init();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("tool-versions");
    std::fs::write(&target, "shellcheck 0.11.0\n").unwrap();
    let root = repo.root().to_owned();
    std::os::unix::fs::symlink(&target, root.join(".tool-versions")).unwrap();
    let err = tools::root_mise_pins(&[], &tools::RepoFiles { root: &root }).unwrap_err();
    assert!(err.starts_with(".tool-versions: "), "{err}");
    assert!(err.contains("outside the repository root"), "{err}");
}
