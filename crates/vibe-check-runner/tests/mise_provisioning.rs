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
//! otherwise runs the command. Unless told not to (`MISE_LOCKFILE=false`,
//! `MISE_NO_HOOKS=1`), it also does what mise did to the getkono/kynos and
//! kynos-bench trial clones: extends a tracked `mise.lock` with entries for
//! other platforms, and runs the configuration's `postinstall` hook, which
//! here rewrites a tracked `hk.pkl`. Like mise, it refuses every install
//! when the repository turns locked mode on and lockfiles are off.
//!
//! The tools `mise exec` provides are the programs in the state directory's
//! `provided` directory. Like mise, it puts them after the directories already
//! on `PATH`, or first where `MISE_ACTIVATE_AGGRESSIVE=1`.
//!
//! `mise env` installs nothing and prints the state directory's `env` file,
//! the environment the configuration declares, or fails as mise does for a
//! configuration it does not trust where there is an `env-fail` file. An
//! `env-NAME` file stands for the `[env]` of the directory called `NAME`. For
//! a shell it prints the `env-script` file, or fails where that says `exit 1`.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use camino::Utf8Path;
use vibe_check_core::result::{Outcome, Report};
use vibe_check_runner::engine::{self, RunOptions};
use vibe_check_runner::exec::OUTPUT_CAP;
use vibe_check_runner::prepare::{self, Request};
use vibe_check_runner::store::ResultCache;
use vibe_check_runner::tools::{self, NO_MISE_CONFIG, Provision, Provisioner, RepoFiles, ToolMap};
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
echo "$(pwd -P) $(cd "$MISE_CEILING_PATHS" && pwd -P)" >> {state}/ceilings
echo "$(pwd -P)|mise $*" >> {state}/calls
if [ "$1" = env ] && [ "$2 $3" = "--shell bash" ]; then
  [ -e {state}/env-script ] || exit 0
  ! grep -q '^exit 1$' {state}/env-script || {{ echo 'mise ERROR no script' >&2; exit 1; }}
  cat {state}/env-script; exit 0
fi
if [ "$1" = env ]; then
  [ "$2" = --json ] || exit 2
  [ ! -e {state}/env-fail ] || {{ echo 'mise ERROR Config files in mise.toml are not trusted.' >&2; exit 1; }}
  echo 'mise WARN  missing: java@temurin-21.0.12+101.0.LTS' >&2
  here=$(pwd -P)
  echo "$here|$MISE_TRUSTED_CONFIG_PATHS|$CARGO_PKG_NAME" >> {state}/env-calls
  for file in "{state}/env-${{here##*/}}" {state}/env; do
    [ ! -e "$file" ] || {{ cat "$file"; exit 0; }}
  done
  echo '{{}}'
  exit 0
fi
if [ "$1" = run ]; then
  echo "mise $* [$PKG_CONFIG_PATH]" >> {state}/seen; exit 0
fi
[ "$1" = exec ] || exit 2
if grep -q '^locked = true' mise.toml && [ "$MISE_LOCKFILE" = false ] && [ "$MISE_LOCKED" != false ]; then
  echo 'mise ERROR locked mode requires lockfile to be enabled' >&2
  echo 'hint: Remove `lockfile = false` or set `lockfile = true`, or disable locked mode' >&2
  cat {state}/footer >&2; exit 1
fi
[ "$MISE_LOCKFILE" = false ] || [ ! -e mise.lock ] || echo '[[tools.other-platform]]' >> mise.lock
[ "$MISE_NO_HOOKS" = 1 ] || echo 'hooks installed' >> hk.pkl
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
if [ "$MISE_ACTIVATE_AGGRESSIVE" = 1 ]; then
  PATH="{state}/provided:$PATH"
else
  PATH="$PATH:{state}/provided"
fi
export PATH
exec "$@""#
    )
}

/// The checks that run cargo-deny.
const DENY: &[&str] = &["rust.advisories", "rust.deny"];

struct Fixture {
    repo: TestRepo,
    stubs: ToolStubs,
    state: tempfile::TempDir,
    /// The mise environments in force.
    envs: Vec<String>,
    /// The checks selected.
    select: Vec<String>,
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
        repo.write("mise.lock", "[[tools.java]]\nversion = \"21\"\n");
        repo.write("hk.pkl", "amends \"hk\"\n");
        repo.commit("chore: base");
        let state = tempfile::tempdir().unwrap();
        let dir = Utf8Path::from_path(state.path()).unwrap().to_owned();
        for (name, text) in [("java", JAVA), ("exe", EXE), ("footer", FOOTER)] {
            std::fs::write(dir.join(name), format!("{text}\n")).unwrap();
        }
        let stubs = ToolStubs::new();
        stubs.add("mise", &mise(&dir));
        // On its test run, cargo rewrites the file named in `touch`, as a
        // tool's own `postinstall` could, which mise cannot turn off. Its
        // `deny` fails where the state directory holds `deny-fail`, and its
        // `clippy` where it holds `clippy-fail`.
        stubs.add(
            "cargo",
            &format!(
                "echo \"cargo $* [$PKG_CONFIG_PATH] [$RUSTDOCFLAGS]\" >> {dir}/seen\n\
                 [ \"$1\" = \"--version\" ] && echo \"cargo 1.0.0-stub\" && exit 0\n\
                 [ \"$1\" = test ] && [ -e {dir}/touch ] && echo changed >> \"$(cat {dir}/touch)\"\n\
                 [ \"$1\" = deny ] && [ -e {dir}/deny-fail ] && exit 1\n\
                 [ \"$1\" = clippy ] && [ -e {dir}/clippy-fail ] && exit 1\n\
                 exit 0"
            ),
        );
        stubs.add(
            "cargo-deny",
            "[ \"$1\" = \"--version\" ] && echo \"cargo-deny 0.0.0-stub\"\nexit 0",
        );
        // What the repository's own commands see of the environment.
        stubs.add(
            "gate",
            &format!("echo \"gate [$PKG_CONFIG_PATH] [$MISE_NO_HOOKS]\" >> {dir}/seen\nexit 0"),
        );
        stubs.add(
            "rustup",
            &format!("echo \"rustup $* [$PKG_CONFIG_PATH]\" >> {dir}/seen\nexit 0"),
        );
        Self {
            repo,
            stubs,
            state,
            envs: Vec::new(),
            select: vec!["rust".to_owned()],
        }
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

    /// Each command that logged the environment it saw.
    fn seen(&self) -> Vec<String> {
        std::fs::read_to_string(self.state().join("seen"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Each `mise env` call: the directory it ran in, the paths it was told
    /// to trust, and the `CARGO_PKG_NAME` it saw.
    fn env_calls(&self) -> Vec<[String; 3]> {
        std::fs::read_to_string(self.state().join("env-calls"))
            .unwrap_or_default()
            .lines()
            .map(|line| {
                let fields: Vec<String> = line.split('|').map(str::to_owned).collect();
                fields.try_into().unwrap()
            })
            .collect()
    }

    /// The environment `mise env` prints.
    fn declare_env(&self, json: &str) {
        std::fs::write(self.state().join("env"), json).unwrap();
    }

    fn run(&self) -> Report {
        self.run_with(ResultCache::new(None))
    }

    fn run_with(&self, cache: ResultCache) -> Report {
        self.run_against(cache, None)
    }

    /// A run, comparing against `base` where it is given.
    fn run_against(&self, cache: ResultCache, base: Option<String>) -> Report {
        let prepared = prepare::prepare(&Request {
            root: self.repo.root().to_owned(),
            select: self.select.clone(),
            base,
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
        .unwrap()
        .resolve_fallbacks(
            Vec::new(),
            &self.envs,
            &RepoFiles {
                root: self.repo.root(),
            },
        );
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
            cache,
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
    // The run resolves the repository root, as the tools it runs see it.
    let root = f.repo.root().canonicalize_utf8().unwrap();
    let ceiling = root.parent().unwrap();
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
fn a_baseline_run_stops_mise_above_the_merge_base_checkout() {
    let mut f = Fixture::new(MISE_TOML);
    let base = f.repo.git(&["rev-parse", "HEAD"]).trim().to_owned();
    f.repo.write(
        "vibe-check.toml",
        format!("{CONFIG}[baseline]\n\"rust.deny\" = true\n"),
    );
    f.repo.write("src/lib.rs", "pub fn g() {}\n");
    f.repo.commit("feat: head");
    std::fs::write(f.state().join("deny-fail"), "").unwrap();
    let report = f.run_against(ResultCache::new(None), Some(base));

    let deny = report
        .results
        .iter()
        .find(|r| r.id == "rust.deny")
        .unwrap_or_else(|| panic!("{report:#?}"));
    assert!(
        !deny.summary.contains("baseline unavailable"),
        "the merge base never ran: {}",
        deny.summary
    );
    let head = f.repo.root().canonicalize_utf8().unwrap();
    let lines = std::fs::read_to_string(f.state().join("ceilings")).unwrap();
    let mut in_base = 0;
    for line in lines.lines() {
        let (cwd, ceiling) = line
            .split_once(' ')
            .unwrap_or_else(|| panic!("no ceiling: {line}"));
        let cwd = Utf8Path::new(cwd);
        // Every check here is scoped at the root, so it runs in its tree's root.
        assert_eq!(
            Some(Utf8Path::new(ceiling)),
            cwd.parent(),
            "mise could read configuration above the tree it ran in: {line}"
        );
        if !cwd.starts_with(&head) {
            in_base += 1;
        }
    }
    assert!(
        in_base > 0,
        "no command ran in the merge base: {lines} {report:#?}"
    );
}

/// The cargo-deny command lines of a baselined `rust.deny` run whose head
/// commits `Cargo.lock`, split into those run in the head and those run in
/// the merge base, which commits one only when `base_has_lockfile`.
fn deny_lines_by_tree(base_has_lockfile: bool) -> (Vec<String>, Vec<String>) {
    let mut f = Fixture::new(MISE_TOML);
    if base_has_lockfile {
        f.repo.write("Cargo.lock", "version = 4\n");
        f.repo.commit("chore: lockfile");
    }
    let base = f.repo.git(&["rev-parse", "HEAD"]).trim().to_owned();
    f.repo.write(
        "vibe-check.toml",
        format!("{CONFIG}[baseline]\n\"rust.deny\" = true\n"),
    );
    f.repo.write("Cargo.lock", "version = 4\n\n# head\n");
    f.repo.commit("feat: head");
    std::fs::write(f.state().join("deny-fail"), "").unwrap();
    let report = f.run_against(ResultCache::new(None), Some(base));
    assert!(
        report.results.iter().any(|r| r.id == "rust.deny"),
        "{report:#?}"
    );
    // One line per mise call holds both its directory and its arguments:
    // calls overlap, so two files' lines need not be in the same order.
    let head = f.repo.root().canonicalize_utf8().unwrap();
    let calls = std::fs::read_to_string(f.state().join("calls")).unwrap();
    let (mut in_head, mut in_base) = (Vec::new(), Vec::new());
    for call in calls.lines() {
        let (cwd, line) = call.split_once('|').unwrap();
        let line = line.to_owned();
        if !line.contains("-- cargo deny") || !line.contains(" check bans") {
            continue;
        }
        if Utf8Path::new(cwd).starts_with(&head) {
            in_head.push(line);
        } else {
            in_base.push(line);
        }
    }
    assert!(!in_head.is_empty() && !in_base.is_empty(), "{report:#?}");
    (in_head, in_base)
}

#[test]
fn a_merge_base_with_no_lockfile_runs_its_baseline_unlocked() {
    let (in_head, in_base) = deny_lines_by_tree(false);
    for line in &in_head {
        assert!(line.contains(" --locked "), "{line}");
    }
    for line in &in_base {
        assert!(!line.contains("--locked"), "{line}");
    }
}

#[test]
fn a_merge_base_with_a_lockfile_runs_its_baseline_locked() {
    let (in_head, in_base) = deny_lines_by_tree(true);
    for line in in_head.iter().chain(&in_base) {
        assert!(line.contains(" --locked "), "{line}");
    }
}

#[test]
fn a_cargo_subcommand_earlier_on_path_never_replaces_the_pinned_one() {
    let mut f = Fixture::new(MISE_TOML);
    f.repo.write(
        "vibe-check.toml",
        CONFIG.replace("\"cargo\"", "\"nextest\""),
    );
    f.repo.commit("chore: nextest");
    // As cargo does, run the first `cargo-SUBCOMMAND` on `PATH`.
    f.stubs.add(
        "cargo",
        "case \"$1\" in deny|nextest) exec \"cargo-$1\" \"$@\";; esac\n\
         [ \"$1\" = \"--version\" ] && echo \"cargo 1.0.0-stub\"\nexit 0",
    );
    // The one mise provides, and another in a directory before it.
    let state = f.state().to_owned();
    let provided = state.join("provided");
    std::fs::create_dir(&provided).unwrap();
    for bin in ["cargo-deny", "cargo-nextest"] {
        let stub =
            |from: &str| format!("echo \"{from} {bin} $*\" >> {state}/ran\necho \"{bin} 1.0.0\"");
        f.stubs.add(bin, &stub("pinned"));
        std::fs::rename(f.stubs.dir().join(bin), provided.join(bin)).unwrap();
        f.stubs.add(bin, &stub("earlier"));
    }
    f.run();
    let ran = std::fs::read_to_string(state.join("ran")).unwrap();
    for call in ["pinned cargo-deny deny", "pinned cargo-nextest nextest run"] {
        assert!(
            ran.lines().any(|line| line.starts_with(call)),
            "no `{call}`: {ran}"
        );
    }
    assert!(!ran.contains("earlier"), "{ran}");
}

#[test]
fn a_cargo_subcommand_in_cargos_home_never_replaces_the_pinned_one() {
    let mut f = Fixture::new(MISE_TOML);
    f.repo.write(
        "vibe-check.toml",
        CONFIG.replace("\"cargo\"", "\"nextest\""),
    );
    f.repo.commit("chore: nextest");
    let state = f.state().to_owned();
    // As cargo does, look for `cargo-SUBCOMMAND` in its home's `bin` first,
    // unless `PATH` holds that directory. The stub mise sets no `[env]`, so
    // the home it declares is read from a file.
    f.stubs.add(
        "cargo",
        &format!(
            "bin=$(cat {state}/home)/bin\n\
             case \":$PATH:\" in *\":$bin:\"*) ;; *) PATH=\"$bin:$PATH\";; esac\n\
             case \"$1\" in deny|nextest) exec \"cargo-$1\" \"$@\";; esac\n\
             [ \"$1\" = \"--version\" ] && echo \"cargo 1.0.0-stub\"\nexit 0"
        ),
    );
    let provided = state.join("provided");
    std::fs::create_dir(&provided).unwrap();
    let absolute = state.join("cargo-home");
    let root = f.repo.root().canonicalize_utf8().unwrap();
    // The second is relative to the directory cargo runs in.
    for (declared, home) in [
        (absolute.clone(), absolute),
        (".cargo-home".into(), root.join(".cargo-home")),
    ] {
        let bins = home.join("bin");
        std::fs::create_dir_all(&bins).unwrap();
        std::fs::write(state.join("home"), home.as_str()).unwrap();
        for bin in ["cargo-deny", "cargo-nextest"] {
            for (from, dir) in [("pinned", &provided), ("home", &bins)] {
                let run = format!("echo \"{from} {bin} $*\" >> {state}/ran\necho \"{bin} 1.0.0\"");
                f.stubs.add(bin, &run);
                std::fs::rename(f.stubs.dir().join(bin), dir.join(bin)).unwrap();
            }
        }
        f.declare_env(&format!(r#"{{"CARGO_HOME": "{declared}"}}"#));
        f.run();
        let ran = std::fs::read_to_string(state.join("ran")).unwrap();
        for call in ["pinned cargo-deny deny", "pinned cargo-nextest nextest run"] {
            assert!(
                ran.lines().any(|line| line.starts_with(call)),
                "{declared}: no `{call}`: {ran}"
            );
        }
        assert!(!ran.contains("home "), "{declared}: {ran}");
        std::fs::remove_file(state.join("ran")).unwrap();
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

fn status(repo: &TestRepo) -> String {
    repo.git(&["status", "--porcelain"])
}

#[test]
fn provisioning_leaves_the_tracked_files_alone() {
    let f = Fixture::new(MISE_TOML);
    assert_eq!(status(&f.repo), "");
    let report = f.run();
    assert!(
        f.log().iter().any(|l| l.starts_with("mise exec ")),
        "nothing ran through mise: {:#?}",
        f.log()
    );
    for result in &report.results {
        assert_eq!(result.outcome, Outcome::Pass, "{}: {report:#?}", result.id);
    }
    assert!(
        !report.results.iter().any(|r| r.id == engine::TREE_CHECK),
        "{report:#?}"
    );
    assert_eq!(
        status(&f.repo),
        "",
        "mise wrote mise.lock or ran a hook while provisioning"
    );
}

#[test]
fn a_check_that_changes_a_tracked_file_is_an_error_naming_it() {
    let f = Fixture::new(MISE_TOML);
    std::fs::write(f.state().join("touch"), "src/lib.rs").unwrap();
    let report = f.run();
    let tree: Vec<_> = report
        .results
        .iter()
        .filter(|r| r.id == engine::TREE_CHECK)
        .collect();
    assert_eq!(tree.len(), 1, "{report:#?}");
    assert_eq!(tree[0].outcome, Outcome::Error);
    assert!(
        tree[0].summary.contains("`src/lib.rs`"),
        "{}",
        tree[0].summary
    );
    assert!(
        tree[0].log.contains("src/lib.rs: changed while running ")
            && tree[0].log.contains("rust.test"),
        "{}",
        tree[0].log
    );
    assert_eq!(report.exit_code(), 1, "the run blocks");
    assert_eq!(
        status(&f.repo),
        " M src/lib.rs\n",
        "the guard only reports: it restores nothing"
    );
}

#[test]
fn a_file_already_modified_and_changed_again_is_named_too() {
    let f = Fixture::new(MISE_TOML);
    f.repo.write("src/lib.rs", "pub fn edited() {}\n");
    std::fs::write(f.state().join("touch"), "src/lib.rs").unwrap();
    let report = f.run();
    let tree = report
        .results
        .iter()
        .find(|r| r.id == engine::TREE_CHECK)
        .unwrap_or_else(|| panic!("{report:#?}"));
    assert!(tree.summary.contains("`src/lib.rs`"), "{}", tree.summary);
}

#[test]
fn an_edit_made_before_the_run_is_not_blamed_on_it() {
    let f = Fixture::new(MISE_TOML);
    f.repo.write("src/lib.rs", "pub fn edited() {}\n");
    let report = f.run();
    assert!(
        !report.results.iter().any(|r| r.id == engine::TREE_CHECK),
        "{report:#?}"
    );
}

fn outcome(report: &Report, id: &str) -> Outcome {
    report
        .results
        .iter()
        .find(|r| r.id == id)
        .unwrap_or_else(|| panic!("no {id}: {report:#?}"))
        .outcome
}

#[test]
fn a_run_that_changed_a_tracked_file_stores_no_pass_in_the_cache() {
    let f = Fixture::new(MISE_TOML);
    let cache = tempfile::tempdir().unwrap();
    let cache = Utf8Path::from_path(cache.path()).unwrap().to_owned();
    let cached = || ResultCache::new(Some(cache.clone()));

    // A clean run stores its passes: the re-run below is not vacuous.
    assert_eq!(outcome(&f.run_with(cached()), "rust.test"), Outcome::Pass);
    assert_eq!(outcome(&f.run_with(cached()), "rust.test"), Outcome::Cached);

    let f = Fixture::new(MISE_TOML);
    std::fs::write(f.state().join("touch"), "hk.pkl").unwrap();
    let cache = tempfile::tempdir().unwrap();
    let cache = Utf8Path::from_path(cache.path()).unwrap().to_owned();
    let cached = || ResultCache::new(Some(cache.clone()));
    let first = f.run_with(cached());
    assert_eq!(outcome(&first, "rust.test"), Outcome::Pass);
    assert_eq!(outcome(&first, engine::TREE_CHECK), Outcome::Error);

    // The same commit again, as a fresh checkout would have it.
    f.repo.git(&["checkout", "--", "hk.pkl"]);
    assert_eq!(status(&f.repo), "");
    let again = f.run_with(cached());
    assert_eq!(
        outcome(&again, "rust.test"),
        Outcome::Pass,
        "a pass from the run that rewrote hk.pkl was served from the cache"
    );
    assert_eq!(outcome(&again, engine::TREE_CHECK), Outcome::Error);
    assert_eq!(again.exit_code(), 1, "the re-run still blocks");
}

#[test]
fn a_repository_in_locked_mode_is_an_error_naming_the_conflict() {
    let f = Fixture::new(&format!("[settings]\nlocked = true\n\n{MISE_TOML}"));
    let report = f.run();
    for id in DENY {
        let result = report
            .results
            .iter()
            .find(|r| r.id == *id)
            .unwrap_or_else(|| panic!("no {id}: {report:#?}"));
        assert_eq!(result.outcome, Outcome::Error, "{report:#?}");
        assert!(
            result.summary.contains(tools::LOCKED_CONFLICT)
                && result
                    .summary
                    .contains("locked mode requires lockfile to be enabled"),
            "{}",
            result.summary
        );
    }
    assert_eq!(report.exit_code(), 1, "locked mode is not switched off");
}

/// A fixture whose only `[env]` is in a file `MISE_ENV=trial` selects, as in
/// the Beam trial (run 49176337043), with a command of the repository's own.
fn with_selected_env() -> Fixture {
    let mut f = Fixture::new(MISE_TOML);
    f.repo.write(
        "vibe-check.toml",
        format!("{CONFIG}[[repo.command]]\nname = \"gate\"\ncommand = [\"gate\"]\n"),
    );
    f.repo.write(
        "mise.trial.toml",
        "[env]\nPKG_CONFIG_PATH = \"/opt/ffmpeg/lib/pkgconfig\"\n",
    );
    f.repo
        .write("rust-toolchain.toml", "[toolchain]\nchannel = \"stable\"\n");
    f.repo.commit("chore: trial");
    f.envs = vec!["trial".to_owned()];
    f.select.push("repo.command.gate".to_owned());
    f.declare_env(
        r#"{"PKG_CONFIG_PATH": "/opt/ffmpeg/lib/pkgconfig", "RUSTDOCFLAGS": "-A warnings"}"#,
    );
    f
}

#[test]
fn the_mise_env_of_the_repository_reaches_every_command_mise_does_not_run() {
    let f = with_selected_env();
    // `MISE_NO_HOOKS` is declared because a command inherits the caller's,
    // which is `1` when vibe-check itself runs this test. The declared value
    // replaces an inherited one, and loses to one vibe-check sets.
    f.declare_env(
        r#"{"PKG_CONFIG_PATH": "/opt/ffmpeg/lib/pkgconfig", "RUSTDOCFLAGS": "-A warnings",
            "MISE_NO_HOOKS": "declared"}"#,
    );
    let report = f.run();
    for result in &report.results {
        assert_eq!(result.outcome, Outcome::Pass, "{}: {report:#?}", result.id);
    }
    let seen = f.seen();
    for prefix in [
        "rustup toolchain install",
        "cargo --version",
        "cargo clippy",
        "cargo test",
        "gate ",
    ] {
        let lines: Vec<&String> = seen.iter().filter(|l| l.starts_with(prefix)).collect();
        assert!(!lines.is_empty(), "`{prefix}` never ran: {seen:#?}");
        for line in lines {
            assert!(line.contains("[/opt/ffmpeg/lib/pkgconfig]"), "{line}");
        }
    }
    // mise's isolation stays on mise's own call.
    assert!(
        seen.contains(&"gate [/opt/ffmpeg/lib/pkgconfig] [declared]".to_owned()),
        "{seen:#?}"
    );
    // What a check itself sets wins over the repository's configuration.
    let doc = seen.iter().find(|l| l.starts_with("cargo doc")).unwrap();
    assert!(doc.ends_with("[-D warnings]"), "{doc}");
    // Read, never installed: the unresolvable Java pin fails nothing.
    let log = f.log();
    assert!(
        log.iter().any(|l| l.starts_with("mise env --json")),
        "{log:#?}"
    );
    assert!(
        !log.iter().any(|l| l.starts_with("mise exec --")),
        "{log:#?}"
    );
}

#[test]
fn a_mise_env_that_would_replace_the_configured_rustflags_is_an_error() {
    let mut f = with_selected_env();
    f.repo.write(
        "vibe-check.toml",
        format!("{CONFIG}rustflags = [\"-D\", \"warnings\"]\n"),
    );
    f.repo.commit("chore: flags");
    // rust.test runs cargo directly, rust.deny through mise.
    f.select = vec!["rust.test".to_owned(), "rust.deny".to_owned()];
    for (declared, expected) in [
        (r#"{"RUSTFLAGS": "-D  warnings"}"#, Outcome::Pass),
        (
            r#"{"CARGO_ENCODED_RUSTFLAGS": "-D\u001fwarnings"}"#,
            Outcome::Pass,
        ),
        (r#"{"RUSTFLAGS": "-A warnings"}"#, Outcome::Error),
        (r#"{"CARGO_ENCODED_RUSTFLAGS": ""}"#, Outcome::Error),
    ] {
        f.declare_env(declared);
        let report = f.run();
        for id in ["rust.test", "rust.deny"] {
            assert_eq!(outcome(&report, id), expected, "{declared}: {report:#?}");
        }
        for result in report
            .results
            .iter()
            .filter(|r| r.outcome == Outcome::Error)
        {
            assert!(
                result.summary.contains("rust.rustflags"),
                "{}",
                result.summary
            );
        }
    }
}

#[test]
fn a_mise_env_that_would_replace_the_target_directory_of_mutants_is_an_error() {
    let mut f = with_selected_env();
    let base = f.repo.git(&["rev-parse", "HEAD"]).trim().to_owned();
    f.repo
        .write("vibe-check.toml", format!("{CONFIG}mutants = true\n"));
    f.repo.write("src/lib.rs", "pub fn g() {}\n");
    f.repo.commit("feat: head");
    f.select = vec!["rust.mutants".to_owned(), "rust.test".to_owned()];
    f.stubs
        .add("cargo-mutants", "echo 'cargo-mutants 0.0.0-stub'");
    let seen = f.state().join("seen");
    f.stubs.add(
        "cargo",
        &format!(
            "[ \"$1\" = locate-project ] && echo \"$(pwd -P)/Cargo.toml\" && exit 0\n\
             echo \"cargo $1 [$CARGO_TARGET_DIR]\" >> {seen}\nexit 0"
        ),
    );
    let mutated = || {
        let seen = f.seen();
        seen.into_iter().find(|l| l.starts_with("cargo mutants"))
    };
    f.declare_env(r#"{"CARGO_TARGET_DIR": "/shared"}"#);
    let report = f.run_against(ResultCache::new(None), Some(base.clone()));
    assert_eq!(
        outcome(&report, "rust.mutants"),
        Outcome::Error,
        "{report:#?}"
    );
    let mut results = report.results.iter();
    let result = results.find(|r| r.id == "rust.mutants").unwrap();
    assert!(
        result.summary.contains("sets `CARGO_TARGET_DIR`"),
        "{}",
        result.summary
    );
    assert_eq!(mutated(), None);
    // A check that names no target directory of its own builds in that one.
    assert_eq!(outcome(&report, "rust.test"), Outcome::Pass, "{report:#?}");

    for declared in [r#"{"CARGO_TARGET_DIR": "target"}"#, "{}"] {
        std::fs::remove_file(&seen).unwrap();
        f.declare_env(declared);
        let report = f.run_against(ResultCache::new(None), Some(base.clone()));
        assert_eq!(
            outcome(&report, "rust.mutants"),
            Outcome::Pass,
            "{declared}: {report:#?}"
        );
        assert_eq!(mutated().unwrap(), "cargo mutants [target]", "{declared}");
    }
}

#[test]
fn a_temporary_directory_the_mise_env_names_is_the_one_tests_use() {
    let mut f = with_selected_env();
    f.select = vec!["rust.test".to_owned()];
    let log = f.state().join("temp");
    f.stubs.add(
        "cargo",
        &format!("[ \"$1\" = test ] && echo \"$TMPDIR|$TMP|$TEMP\" > {log}\nexit 0"),
    );
    // What the tests see of this process's own, which vibe-check sets when it
    // runs this test: a private directory there is not one of the run's below.
    let [tmpdir, tmp, temp] = ["TMPDIR", "TMP", "TEMP"].map(|name| {
        let value = std::env::var_os(name).unwrap_or_default();
        value.into_string().unwrap()
    });
    f.declare_env(r#"{"TMPDIR": "/declared"}"#);
    assert_eq!(outcome(&f.run(), "rust.test"), Outcome::Pass);
    let seen = std::fs::read_to_string(&log).unwrap();
    assert_eq!(seen, format!("/declared|{tmp}|{temp}\n"));

    // Leftovers there could be anyone's, so none can be asserted on.
    std::fs::remove_file(&log).unwrap();
    f.repo.write(
        "vibe-check.toml",
        format!("{CONFIG}test-leaks = [\"a-*\"]\n"),
    );
    f.repo.commit("chore: leaks");
    for name in ["TMPDIR", "TMP", "TEMP"] {
        f.declare_env(&format!(r#"{{"{name}": "/declared"}}"#));
        let report = f.run();
        assert_eq!(outcome(&report, "rust.test"), Outcome::Error);
        let summary = &report.results[0].summary;
        assert!(summary.contains(&format!("sets `{name}`")), "{summary}");
    }
    // Nor where it unsets one, which its JSON does not say.
    f.declare_env("{}");
    for name in ["TMPDIR", "TMP", "TEMP"] {
        std::fs::write(f.state().join("env-script"), format!("unset {name}\n")).unwrap();
        let report = f.run();
        assert_eq!(outcome(&report, "rust.test"), Outcome::Error);
        let summary = &report.results[0].summary;
        assert!(summary.contains(&format!("unsets `{name}`")), "{summary}");
    }
    std::fs::write(f.state().join("env-script"), "exit 1\n").unwrap();
    let report = f.run();
    assert_eq!(outcome(&report, "rust.test"), Outcome::Error);
    let summary = &report.results[0].summary;
    assert!(
        summary.contains("mise configuration is unknown"),
        "{summary}"
    );
    assert!(!log.exists(), "the tests ran");

    // Nor is it unset by a value with a line that says so.
    let script = "unset OTHER\nexport A='b\nunset TMPDIR\nc'\n";
    std::fs::write(f.state().join("env-script"), script).unwrap();
    assert_eq!(outcome(&f.run(), "rust.test"), Outcome::Pass);
    let seen = std::fs::read_to_string(&log).unwrap();
    let named: Vec<&str> = seen.trim_end().split('|').collect();
    assert_eq!(named, [named[0]; 3], "{seen}");
    assert!(named[0].contains("/vc-"), "{seen}");
    assert_ne!(
        named[0], tmpdir,
        "the caller's directory, not a private one"
    );
}

#[test]
fn a_cargo_home_the_mise_env_names_that_forces_the_temporary_directory_is_an_error() {
    let mut f = with_selected_env();
    f.select = vec!["rust.test".to_owned()];
    f.repo.write(
        "vibe-check.toml",
        format!("{CONFIG}test-leaks = [\"a-*\"]\n"),
    );
    f.repo.commit("chore: leaks");
    let home = f.state().join("cargo-home");
    let file = home.join("config.toml");
    std::fs::create_dir(&home).unwrap();
    f.declare_env(&format!(r#"{{"CARGO_HOME": "{home}"}}"#));
    let tested = || f.seen().iter().any(|l| l.starts_with("cargo test"));

    let forced = "[env]\nTMPDIR = { value = \"/forced\", force = true }\n";
    std::fs::write(&file, forced).unwrap();
    let report = f.run();
    assert_eq!(outcome(&report, "rust.test"), Outcome::Error);
    let summary = &report.results[0].summary;
    assert!(
        summary.contains(&format!("the `[env]` of {file} forces `TMPDIR`")),
        "{summary}"
    );
    assert!(!tested(), "the tests ran: {:#?}", f.seen());

    // Without `force`, cargo keeps the directory the check gave it.
    std::fs::write(&file, "[env]\nTMPDIR = \"/default\"\n").unwrap();
    let report = f.run();
    assert_eq!(outcome(&report, "rust.test"), Outcome::Pass, "{report:#?}");
    assert!(tested(), "the tests never ran: {:#?}", f.seen());
}

#[test]
fn a_mise_env_that_cannot_be_read_is_an_error_and_nothing_runs_without_it() {
    let f = with_selected_env();
    std::fs::write(f.state().join("env-fail"), "").unwrap();
    let report = f.run();
    assert!(!report.results.is_empty());
    for result in &report.results {
        assert_eq!(result.outcome, Outcome::Error, "{}: {report:#?}", result.id);
        assert!(
            result.summary.contains("are not trusted"),
            "{}: {}",
            result.id,
            result.summary
        );
    }
    assert_eq!(report.exit_code(), 1);
    assert!(
        !f.seen()
            .iter()
            .any(|l| l.starts_with("cargo clippy") || l.starts_with("gate")),
        "{:#?}",
        f.seen()
    );
}

#[test]
fn a_mise_env_that_was_cut_off_is_an_error_and_nothing_runs_without_it() {
    let f = with_selected_env();
    // Whitespace past the cap, so what is kept still reads as the whole
    // environment: only the cut itself says it may not be.
    let declared = r#"{"PKG_CONFIG_PATH": "/opt/ffmpeg/lib/pkgconfig"}"#;
    f.declare_env(&format!("{declared}{}", " ".repeat(OUTPUT_CAP)));
    let report = f.run();
    assert!(!report.results.is_empty());
    for result in &report.results {
        assert_eq!(result.outcome, Outcome::Error, "{}: {report:#?}", result.id);
        assert!(
            result
                .summary
                .contains("the output of `mise env --json` was cut off"),
            "{}: {}",
            result.id,
            result.summary
        );
    }
    assert_eq!(report.exit_code(), 1);
    assert_eq!(f.seen(), Vec::<String>::new());
}

#[test]
fn a_changed_mise_env_value_misses_the_cache() {
    let f = with_selected_env();
    let cache = tempfile::tempdir().unwrap();
    let cache = Utf8Path::from_path(cache.path()).unwrap().to_owned();
    let cached = || ResultCache::new(Some(cache.clone()));
    assert_eq!(outcome(&f.run_with(cached()), "rust.test"), Outcome::Pass);
    assert_eq!(outcome(&f.run_with(cached()), "rust.test"), Outcome::Cached);
    // As a template or an untracked `_.file` changes it: no tracked file moves.
    f.declare_env(r#"{"PKG_CONFIG_PATH": "/opt/ffmpeg-8/lib/pkgconfig"}"#);
    assert_eq!(outcome(&f.run_with(cached()), "rust.test"), Outcome::Pass);
}

#[test]
fn only_the_merge_base_checkouts_mise_configuration_is_trusted_by_path() {
    let mut f = with_selected_env();
    let base = f.repo.git(&["rev-parse", "HEAD"]).trim().to_owned();
    f.repo.write(
        "vibe-check.toml",
        format!("{CONFIG}[baseline]\n\"rust.clippy\" = true\n"),
    );
    f.repo.commit("feat: head");
    f.select = vec!["rust.clippy".to_owned()];
    std::fs::write(f.state().join("clippy-fail"), "").unwrap();
    let report = f.run_against(ResultCache::new(None), Some(base));

    let head = f.repo.root().canonicalize_utf8().unwrap();
    let (in_head, in_base): (Vec<_>, Vec<_>) = f
        .env_calls()
        .into_iter()
        .partition(|[dir, ..]| Utf8Path::new(dir).starts_with(&head));
    assert!(!in_head.is_empty() && !in_base.is_empty(), "{report:#?}");
    // Not compared with "": the run inherits the caller's `MISE_*`.
    for [dir, trusted, _] in &in_head {
        assert_ne!(trusted, dir, "the repository's own trust was assumed");
    }
    for [dir, trusted, _] in &in_base {
        assert_eq!(trusted, dir, "mise would refuse the merge base");
    }
}

/// The passed variables are ones cargo sets for every test process and no
/// check inherits, since a test cannot safely set its own environment.
#[test]
fn a_passed_variable_reaches_mise_env_and_loses_to_what_it_declares() {
    let mut f = with_selected_env();
    f.repo.write(
        "vibe-check.toml",
        format!(
            "{CONFIG}[env]\npass = [\"CARGO_PKG_NAME\", \"CARGO_PKG_VERSION\"]\n\
             [[repo.command]]\nname = \"gate\"\ncommand = [\"gate\"]\n"
        ),
    );
    f.repo.commit("chore: pass");
    f.stubs.add(
        "gate",
        &format!(
            "echo \"gate [$CARGO_PKG_NAME] [$CARGO_PKG_VERSION]\" >> {}/seen",
            f.state()
        ),
    );
    f.select = vec!["repo.command.gate".to_owned()];
    f.declare_env(r#"{"CARGO_PKG_NAME": "from-mise"}"#);
    let report = f.run();
    assert_eq!(
        outcome(&report, "repo.command.gate"),
        Outcome::Pass,
        "{report:#?}"
    );
    let calls = f.env_calls();
    assert!(!calls.is_empty(), "{report:#?}");
    for [_, _, passed] in &calls {
        assert_eq!(passed, env!("CARGO_PKG_NAME"));
    }
    assert_eq!(
        f.seen(),
        [concat!(
            "gate [from-mise] [",
            env!("CARGO_PKG_VERSION"),
            "]"
        )]
    );
}

#[test]
fn a_repository_command_that_is_mise_itself_is_left_to_apply_its_own_env() {
    let mut f = with_selected_env();
    f.repo.write(
        "vibe-check.toml",
        format!(
            "{CONFIG}[[repo.command]]\nname = \"gate\"\n\
             command = [\"mise\", \"run\", \"gate\"]\n"
        ),
    );
    f.repo.commit("chore: a mise task");
    f.select = vec!["repo.command.gate".to_owned()];
    let report = f.run();
    assert_eq!(
        outcome(&report, "repo.command.gate"),
        Outcome::Pass,
        "{report:#?}"
    );
    assert_eq!(f.seen(), ["mise run gate []"]);
}

#[test]
fn a_scopes_own_mise_env_reaches_its_checks_and_its_projects_tool() {
    let mut f = with_selected_env();
    f.repo.write(
        "vibe-check.toml",
        format!(
            "{CONFIG}[js]\npackage-manager = \"npm\"\ncheck = \"none\"\ntest = \"none\"\n\
             [[js.scope]]\npath = \"web\"\n"
        ),
    );
    f.repo.write(".gitignore", "node_modules\n");
    f.repo.write("web/package.json", "{\"name\": \"web\"}\n");
    f.repo.write("web/tsconfig.json", "{}\n");
    f.repo
        .write("web/mise.toml", "[env]\nPKG_CONFIG_PATH = \"/web\"\n");
    f.repo.commit("feat: web");
    std::fs::write(f.state().join("env-web"), r#"{"PKG_CONFIG_PATH": "/web"}"#).unwrap();
    let log = |name: &str| {
        format!(
            "echo \"{name} $* [$PKG_CONFIG_PATH]\" >> {}/seen\n\
             [ \"$1\" != --version ] || echo 1.0.0\n",
            f.state()
        )
    };
    f.stubs.add("project-tsc", &log("tsc"));
    f.stubs.add(
        "npm",
        &format!(
            "{}[ \"$1\" != ci ] || {{ mkdir -p node_modules/.bin && \
             cp \"$(command -v project-tsc)\" node_modules/.bin/tsc; }}",
            log("npm")
        ),
    );
    f.select = vec!["js".to_owned(), "rust.test".to_owned()];
    let report = f.run();
    for id in ["js.install@web", "js.typecheck@web", "rust.test"] {
        assert_eq!(outcome(&report, id), Outcome::Pass, "{id}: {report:#?}");
    }
    let seen = f.seen();
    for (command, value) in [
        ("npm ci", "[/web]"),
        // The project's own tool: its version probe, then the check.
        ("tsc --version", "[/web]"),
        ("tsc --noEmit", "[/web]"),
        // The root's checks keep the root's.
        ("cargo test", "[/opt/ffmpeg/lib/pkgconfig]"),
    ] {
        let lines: Vec<&String> = seen.iter().filter(|l| l.starts_with(command)).collect();
        assert!(!lines.is_empty(), "`{command}` never ran: {seen:#?}");
        for line in lines {
            assert!(line.contains(value), "{line}");
        }
    }
}
