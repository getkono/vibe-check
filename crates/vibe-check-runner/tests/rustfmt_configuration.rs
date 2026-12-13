//! `rust.fmt` never passes over less than the repository configured: a
//! rustfmt that ignores nightly-only options is an error, and `fmt =
//! "nightly"` runs `cargo +nightly fmt` on a nightly installed once, before
//! any check starts.
//!
//! The stubs log every call; `cargo` prints what rustfmt prints on stderr
//! for a `rustfmt.toml` with a nightly-only option, unless it runs as
//! `cargo +nightly`.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use camino::Utf8Path;
use vibe_check_core::result::{CheckResult, Outcome, Report};
use vibe_check_runner::engine::{self, RunOptions};
use vibe_check_runner::prepare::{self, Request};
use vibe_check_runner::store::ResultCache;
use vibe_check_runner::tools::{Provision, Provisioner, ToolMap};
use vibe_check_testkit::exec::PathExec;
use vibe_check_testkit::{TestRepo, ToolStubs};

/// What rustfmt 1.8 on stable prints for `imports_granularity = "Crate"`.
const WARNING: &str = "Warning: can't set `imports_granularity = Crate`, unstable features are \
                       only available in nightly channel.";

/// `cargo`: rustfmt's nightly-only warning on stderr unless run as
/// `cargo +nightly`; versions for the probes; success otherwise.
fn cargo(state: &Utf8Path) -> String {
    // Inside double quotes, so the backticks must not substitute.
    let warning = WARNING.replace('`', "\\`");
    format!(
        r#"echo "cargo $*" >> {state}/log
case "$*" in
  --version) echo "cargo 1.0.0-stub" ;;
  "+nightly fmt --version") echo "rustfmt 1.0.0-nightly (stub 2026-12-12)" ;;
  +nightly*) ;;
  fmt*) echo "{warning}" >&2 ;;
esac
exit 0"#
    )
}

struct Fixture {
    repo: TestRepo,
    stubs: ToolStubs,
    state: tempfile::TempDir,
}

impl Fixture {
    fn new(fmt: &str) -> Self {
        let mut repo = TestRepo::init();
        repo.write(
            "vibe-check.toml",
            format!(
                "version = 1\n[rust]\nfmt = {fmt}\ntest = \"none\"\ndocs = false\n\
                 deny = false\nadvisories = false\n"
            ),
        );
        repo.write(
            "Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        repo.write("src/lib.rs", "pub fn f() {}\n");
        repo.write("rustfmt.toml", "imports_granularity = \"Crate\"\n");
        repo.write(
            "rust-toolchain.toml",
            "[toolchain]\nchannel = \"stable\"\ncomponents = [\"clippy\"]\n",
        );
        repo.commit("chore: base");
        let state = tempfile::tempdir().unwrap();
        let dir = Utf8Path::from_path(state.path()).unwrap().to_owned();
        let stubs = ToolStubs::new();
        stubs.add(
            "rustup",
            &format!("echo \"rustup $*\" >> {dir}/log\nexit 0"),
        );
        stubs.add("cargo", &cargo(&dir));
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
        self.run_with_path(&self.stubs.path(), false)
    }

    /// Replace the `cargo` stub with one that runs `body` (after logging
    /// the call) for every `cargo fmt` invocation.
    fn cargo_fmt(&self, body: &str) {
        let warning = WARNING.replace('`', "\\`");
        let body = body.replace("WARNING", &warning);
        self.stubs.add(
            "cargo",
            &format!(
                "echo \"cargo $*\" >> {}/log\ncase \"$*\" in\n  --version) echo \"cargo 1.0.0-stub\" \
                 ;;\n  fmt*) {body} ;;\nesac\nexit 0",
                self.state()
            ),
        );
    }

    /// Run with `path` as every check's `PATH`, with or without `--fix`.
    fn run_with_path(&self, path: &str, fix: bool) -> Report {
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
            BTreeMap::new(),
            self.repo.root(),
        )
        .unwrap();
        let options = RunOptions {
            fix,
            jobs: 4,
            timeout: Duration::from_secs(60),
            path_var: Some(path.into()),
        };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(engine::run(
            prepared,
            provisioner,
            Arc::new(PathExec::new(path)),
            ResultCache::new(None),
            options,
        ))
    }
}

fn result<'a>(report: &'a Report, id: &str) -> &'a CheckResult {
    report
        .results
        .iter()
        .find(|r| r.id == id)
        .unwrap_or_else(|| panic!("{id} ran: {report:#?}"))
}

#[test]
fn nightly_only_options_ignored_on_stable_are_an_error_not_a_pass() {
    let f = Fixture::new("true");
    let report = f.run();
    let fmt = result(&report, "rust.fmt");
    assert_eq!(fmt.outcome, Outcome::Error, "{report:#?}");
    assert!(
        fmt.summary
            .contains("`imports_granularity = Crate` (nightly-only)"),
        "{}",
        fmt.summary
    );
    assert!(fmt.summary.contains("fmt = \"nightly\""), "{}", fmt.summary);
    assert_eq!(result(&report, "rust.clippy").outcome, Outcome::Pass);
    assert!(
        f.log()
            .contains(&"cargo fmt --all --check -- --files-with-diff".to_owned()),
        "{:#?}",
        f.log()
    );
}

#[test]
fn unformatted_files_with_ignored_options_are_an_error_not_a_fail() {
    let f = Fixture::new("true");
    // rustfmt found a file to reformat (exit 1, the path on stdout) while
    // dropping a nightly-only option: the diff is not the configured one.
    f.cargo_fmt("echo src/lib.rs; echo \"WARNING\" >&2; exit 1");
    let report = f.run();
    let fmt = result(&report, "rust.fmt");
    assert_eq!(fmt.outcome, Outcome::Error, "{report:#?}");
    assert!(
        fmt.summary
            .contains("`imports_granularity = Crate` (nightly-only)"),
        "{}",
        fmt.summary
    );
    assert!(fmt.findings.is_empty(), "{:#?}", fmt.findings);
}

#[test]
fn a_fix_step_that_ignores_options_is_an_error() {
    let f = Fixture::new("true");
    // The fix step (`cargo fmt --all`) drops the option; the check step
    // after it is clean and silent, so only the fix step can make the error.
    f.cargo_fmt("case \"$*\" in\n    \"fmt --all\") echo \"WARNING\" >&2 ;;\n  esac\n  exit 0");
    let report = f.run_with_path(&f.stubs.path(), true);
    let fmt = result(&report, "rust.fmt");
    assert_eq!(fmt.outcome, Outcome::Error, "{report:#?}");
    assert!(fmt.summary.starts_with("--fix: "), "{}", fmt.summary);
    assert!(
        fmt.summary
            .contains("`imports_granularity = Crate` (nightly-only)"),
        "{}",
        fmt.summary
    );
    assert!(
        !f.log()
            .contains(&"cargo fmt --all --check -- --files-with-diff".to_owned()),
        "the check step never ran after the failed fix: {:#?}",
        f.log()
    );
}

#[test]
fn the_nightly_choice_installs_nightly_once_and_runs_cargo_plus_nightly() {
    let f = Fixture::new("\"nightly\"");
    let report = f.run();
    let fmt = result(&report, "rust.fmt");
    assert_eq!(fmt.outcome, Outcome::Pass, "{report:#?}");
    assert_eq!(result(&report, "rust.clippy").outcome, Outcome::Pass);
    let log = f.log();
    let installs: Vec<&String> = log.iter().filter(|l| l.starts_with("rustup ")).collect();
    assert_eq!(
        installs,
        [
            "rustup toolchain install --no-self-update",
            "rustup toolchain install nightly --profile minimal --component rustfmt \
             --no-self-update",
        ],
        "the file's toolchain for clippy, nightly for fmt, each once: {log:#?}"
    );
    let first_check = log.iter().position(|l| l.starts_with("cargo ")).unwrap();
    assert!(
        log[..first_check].len() == 2,
        "installed before any check: {log:#?}"
    );
    assert!(
        log.contains(&"cargo +nightly fmt --all --check -- --files-with-diff".to_owned()),
        "{log:#?}"
    );
    assert!(!log.iter().any(|l| l.starts_with("cargo fmt")), "{log:#?}");
}

#[test]
fn a_failed_nightly_install_is_an_error_for_fmt_alone() {
    let f = Fixture::new("\"nightly\"");
    f.stubs.add(
        "rustup",
        &format!(
            "echo \"rustup $*\" >> {}/log\ncase \"$*\" in *nightly*) \
             echo 'error: could not download file' >&2; exit 1 ;; esac\nexit 0",
            f.state()
        ),
    );
    let report = f.run();
    let fmt = result(&report, "rust.fmt");
    assert_eq!(fmt.outcome, Outcome::Error, "{report:#?}");
    assert!(
        fmt.summary
            .contains("the Rust toolchain could not be provisioned"),
        "{}",
        fmt.summary
    );
    assert!(fmt.summary.contains("nightly"), "{}", fmt.summary);
    assert_eq!(result(&report, "rust.clippy").outcome, Outcome::Pass);
    assert!(
        !f.log()
            .iter()
            .any(|l| l.starts_with("cargo +nightly fmt --all")),
        "fmt never ran: {:#?}",
        f.log()
    );
}

#[test]
fn the_nightly_choice_without_rustup_is_an_error() {
    let f = Fixture::new("\"nightly\"");
    std::fs::remove_file(f.stubs.dir().join("rustup")).unwrap();
    // Only the stubs: no system directory that could hold a real rustup.
    let report = f.run_with_path(f.stubs.dir().as_str(), false);
    let fmt = result(&report, "rust.fmt");
    assert_eq!(fmt.outcome, Outcome::Error, "{report:#?}");
    assert!(
        fmt.summary.contains("rustup is not installed"),
        "{}",
        fmt.summary
    );
}
