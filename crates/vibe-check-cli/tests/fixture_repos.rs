//! The binary, end to end, against fixture repositories.
//!
//! Hermetic: the child's environment is cleared, `PATH` holds stub tools and
//! the system directories that provide `sh` and `git`, `HOME` and the cache
//! are temporary, and `--tools path` keeps mise out of it. Each test is one
//! rule from the design: pass and fail, fail-closed on a missing tool or an
//! unconfigured ecosystem, waivers and their expiry, the commit trailer,
//! `--skip` refused in CI, the baseline, the result cache, and weakening.
//! The lockfile tests alone put the real cargo on `PATH`, since what they
//! assert is cargo's own refusal; they stay offline.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Output, Stdio};

use camino::{Utf8Path, Utf8PathBuf};
use vibe_check_testkit::{TestRepo, ToolStubs};

/// Only `repo.typos` runs, so each test controls exactly one check.
const TYPOS_ONLY: &str = "version = 1
[repo]
commits = \"none\"
actions = []
shell = []
toml = \"none\"
typos = true
deps = \"none\"
";

/// A typos stand-in: reports every `*.txt` containing `teh`, in the
/// `path:line:col: message` form `typos --format brief` uses.
const TYPOS_STUB: &str = r#"if [ "$1" = "--version" ]; then echo "typos-stub 1.0"; exit 0; fi
found=$(grep -rl --include='*.txt' teh . | sed 's|^\./||' | sort)
if [ -z "$found" ]; then exit 0; fi
for f in $found; do echo "$f:1:1: \`teh\` should be \`the\`"; done
exit 2"#;

struct Fixture {
    repo: TestRepo,
    stubs: ToolStubs,
    home: tempfile::TempDir,
}

impl Fixture {
    fn new(config: &str) -> Self {
        let mut repo = TestRepo::init();
        repo.write("vibe-check.toml", config);
        repo.write("a.txt", "the\n");
        repo.commit("chore: base");
        let stubs = ToolStubs::new();
        stubs.add("typos", TYPOS_STUB);
        Self {
            repo,
            stubs,
            home: tempfile::tempdir().unwrap(),
        }
    }

    /// `vibe-check run ARGS --tools path` with the hermetic environment,
    /// plus `extra`.
    fn run_with(&self, args: &[&str], extra: &[(&str, &str)]) -> Output {
        self.run_command(args, extra).output().unwrap()
    }

    /// The command [`Self::run_with`] runs, not yet started.
    fn run_command(&self, args: &[&str], extra: &[(&str, &str)]) -> Command {
        let home = Utf8Path::from_path(self.home.path()).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_vibe-check"));
        command
            .env_clear()
            .env("PATH", self.stubs.path())
            .env("HOME", home.as_str())
            .env("XDG_CACHE_HOME", home.join("cache").as_str())
            .current_dir(self.repo.root())
            .arg("run")
            .args(args)
            .args(["--tools", "path"])
            .envs(extra.iter().copied());
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_with(args, &[])
    }

    fn run_ci(&self, args: &[&str]) -> Output {
        self.run_with(args, &[("CI", "true")])
    }

    fn sub(&self, args: &[&str]) -> Output {
        self.sub_with(args, &[])
    }

    /// [`Self::sub`], plus `extra` in the environment.
    fn sub_with(&self, args: &[&str], extra: &[(&str, &str)]) -> Output {
        let home = Utf8Path::from_path(self.home.path()).unwrap();
        Command::new(env!("CARGO_BIN_EXE_vibe-check"))
            .env_clear()
            .env("PATH", self.stubs.path())
            .env("HOME", home.as_str())
            .current_dir(self.repo.root())
            .args(args)
            .envs(extra.iter().copied())
            .output()
            .unwrap()
    }
}

fn code(output: &Output) -> i32 {
    output.status.code().expect("exited normally")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn outcome_of(output: &Output, id: &str) -> String {
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {}{}", stdout(output), stderr(output)));
    report["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .unwrap_or_else(|| panic!("no {id} in {report}"))["outcome"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// The JSON report's result for `id`.
fn result_of(output: &Output, id: &str) -> serde_json::Value {
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {}{}", stdout(output), stderr(output)));
    report["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .unwrap_or_else(|| panic!("no {id} in {report}"))
        .clone()
}

#[test]
fn a_clean_tree_passes_and_a_finding_blocks() {
    let mut f = Fixture::new(TYPOS_ONLY);
    let clean = f.run(&["--base", "master", "--no-cache"]);
    assert_eq!(code(&clean), 0, "{}{}", stdout(&clean), stderr(&clean));
    assert!(stdout(&clean).contains("PASS"), "{}", stdout(&clean));

    f.repo.write("b.txt", "teh\n");
    f.repo.commit("docs: typo");
    let dirty = f.run(&["--base", "master", "--no-cache"]);
    assert_eq!(code(&dirty), 1, "{}{}", stdout(&dirty), stderr(&dirty));
    assert!(
        stdout(&dirty).contains("b.txt:1: `teh` should be `the`"),
        "{}",
        stdout(&dirty)
    );
}

#[test]
fn a_missing_tool_blocks_rather_than_passing() {
    let f = Fixture::new(TYPOS_ONLY);
    std::fs::remove_file(f.stubs.dir().join("typos")).unwrap();
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.typos"), "error");
    assert!(
        stdout(&out).contains("mise use aqua:crate-ci/typos"),
        "{}",
        stdout(&out)
    );
}

/// `run --format github` with `GITHUB_OUTPUT` set, returning the outputs it
/// appended: what the action's cache-save decision reads (#171).
fn github_outputs(f: &Fixture, args: &[&str]) -> (Output, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = Utf8Path::from_path(dir.path()).unwrap().join("output");
    let mut all = vec!["--format", "github"];
    all.extend_from_slice(args);
    let out = f.run_with(&all, &[("GITHUB_OUTPUT", path.as_str())]);
    let written = std::fs::read_to_string(&path).unwrap_or_default();
    (out, written)
}

#[test]
fn the_github_format_writes_the_errored_and_executed_counts_to_github_output() {
    let f = Fixture::new(TYPOS_ONLY);
    let (clean, written) = github_outputs(&f, &["--no-cache"]);
    assert_eq!(code(&clean), 0, "{}{}", stdout(&clean), stderr(&clean));
    assert_eq!(written, "errored=0\nexecuted=1\n");

    // Every check errored, as in the trial that saved an empty cache.
    std::fs::remove_file(f.stubs.dir().join("typos")).unwrap();
    let (errored, written) = github_outputs(&f, &["--no-cache"]);
    assert_eq!(
        code(&errored),
        1,
        "{}{}",
        stdout(&errored),
        stderr(&errored)
    );
    assert_eq!(written, "errored=1\nexecuted=0\n");
}

#[test]
fn a_waived_error_still_counts_as_errored_in_github_output() {
    // Fixture commits are dated 2020-01-01 (UTC), so the waiver is live.
    let waived = format!(
        "{ZIZMOR_ONLY}[[waive]]\ncheck = \"repo.zizmor\"\nreason = \"tool outage\"\nuntil = 2020-01-01\n"
    );
    let mut f = Fixture::new(&waived);
    // zizmor runs and prints a document that cannot be read: an ERROR, which
    // the waiver turns into WAIVED.
    f.stubs.add(
        "zizmor",
        "if [ \"$1\" = \"--version\" ]; then echo \"zizmor-stub 1.0\"; exit 0; fi\n\
         printf 'not sarif'\nexit 0",
    );
    f.repo.write(".github/workflows/ci.yml", "on: push\n");
    f.repo.commit("ci: a workflow");
    let (out, written) = github_outputs(&f, &["--no-cache"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(written, "errored=1\nexecuted=0\n");
    let json = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(outcome_of(&json, "repo.zizmor"), "waived");
    assert!(
        stdout(&json).contains("\"waived_outcome\": \"error\""),
        "{}",
        stdout(&json)
    );
}

#[test]
fn a_run_served_from_the_result_cache_executed_nothing() {
    let f = Fixture::new(TYPOS_ONLY);
    let (first, written) = github_outputs(&f, &[]);
    assert_eq!(code(&first), 0, "{}{}", stdout(&first), stderr(&first));
    assert_eq!(written, "errored=0\nexecuted=1\n");
    let (second, written) = github_outputs(&f, &[]);
    assert_eq!(code(&second), 0, "{}{}", stdout(&second), stderr(&second));
    assert_eq!(written, "errored=0\nexecuted=0\n");
}

#[test]
fn an_unconfigured_ecosystem_is_a_usage_error_pointing_at_init() {
    let mut f = Fixture::new(TYPOS_ONLY);
    f.repo.write("Cargo.toml", "[package]\nname = \"x\"\n");
    f.repo.commit("feat: rust");
    let out = f.run(&["--no-cache"]);
    assert_eq!(code(&out), 2, "{}{}", stdout(&out), stderr(&out));
    assert!(stderr(&out).contains("vibe-check init"), "{}", stderr(&out));
    assert!(stderr(&out).contains("[rust]"), "{}", stderr(&out));
}

#[test]
fn an_unknown_config_key_is_a_usage_error() {
    let f = Fixture::new(&format!("{TYPOS_ONLY}tyops = true\n"));
    let out = f.run(&[]);
    assert_eq!(code(&out), 2, "{}", stderr(&out));
    assert!(stderr(&out).contains("tyops"), "{}", stderr(&out));
}

#[test]
fn a_mise_tools_key_read_as_a_flag_is_a_usage_error_naming_it() {
    let mut f = Fixture::new(TYPOS_ONLY);
    f.repo
        .write("mise.toml", "[tools]\n\"-Cclean/rust\" = \"1.90\"\n");
    f.repo.commit("chore: mise");
    let out = f.run(&["--no-cache"]);
    assert_eq!(code(&out), 2, "{}{}", stdout(&out), stderr(&out));
    assert!(stderr(&out).contains("-Cclean/rust"), "{}", stderr(&out));
    assert!(!stdout(&out).contains("PASS"), "{}", stdout(&out));
}

#[test]
fn a_root_pin_in_any_mise_file_that_cannot_be_read_is_a_usage_error_naming_it() {
    for (path, text) in [
        (".tool-versions", "-Cclean/rust 1.90\n"),
        (".config/mise/conf.d/ci.toml", "[tools\n"),
    ] {
        let mut f = Fixture::new(TYPOS_ONLY);
        f.repo.write(path, text);
        f.repo.commit("chore: mise");
        let out = f.run(&["--no-cache"]);
        assert_eq!(code(&out), 2, "{path}: {}{}", stdout(&out), stderr(&out));
        assert!(stderr(&out).contains(path), "{}", stderr(&out));
        assert!(!stdout(&out).contains("PASS"), "{}", stdout(&out));
    }
}

#[test]
fn a_live_waiver_waives_and_an_expired_one_blocks_again() {
    // Fixture commits are dated 2020-01-01 (UTC), whatever today is.
    let live = format!(
        "{TYPOS_ONLY}[[waive]]\ncheck = \"repo.typos\"\nreason = \"vendored text\"\nuntil = 2020-01-01\n"
    );
    let mut f = Fixture::new(&live);
    f.repo.write("b.txt", "teh\n");
    f.repo.commit("docs: typo");
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.typos"), "waived");
    assert!(stdout(&out).contains("vendored text"));

    let expired = live.replace("2020-01-01", "2019-12-31");
    let mut f = Fixture::new(&expired);
    f.repo.write("b.txt", "teh\n");
    f.repo.commit("docs: typo");
    let out = f.run(&["--no-cache"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert!(
        stdout(&out).contains("expired on 2019-12-31"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn a_trailer_on_the_head_commit_waives_that_check() {
    let mut f = Fixture::new(TYPOS_ONLY);
    f.repo.write("b.txt", "teh\n");
    f.repo
        .commit("docs: quote a typo\n\nVibe-Check-Waive: repo.typos (quoting a typo on purpose)");
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.typos"), "waived");
    assert!(stdout(&out).contains("quoting a typo on purpose"));

    // The next commit does not carry it.
    f.repo.write("c.txt", "fine\n");
    f.repo.commit("docs: more");
    let out = f.run(&["--no-cache"]);
    assert_eq!(code(&out), 1, "{}", stdout(&out));
}

#[test]
fn skip_works_locally_and_is_refused_in_ci() {
    let mut f = Fixture::new(TYPOS_ONLY);
    f.repo.write("b.txt", "teh\n");
    f.repo.commit("docs: typo");
    let local = f.run(&["--no-cache", "--skip", "repo.typos", "--format", "json"]);
    assert_eq!(code(&local), 0, "{}{}", stdout(&local), stderr(&local));
    assert_eq!(outcome_of(&local, "repo.typos"), "skipped");
    assert!(stdout(&local).contains("--skip"));

    let ci = f.run_ci(&["--no-cache", "--skip", "repo.typos"]);
    assert_eq!(code(&ci), 2, "{}{}", stdout(&ci), stderr(&ci));
    assert!(
        stderr(&ci).contains("rejected when CI is set"),
        "{}",
        stderr(&ci)
    );
}

#[test]
fn findings_already_on_the_merge_base_are_pre_existing() {
    let config = format!("{TYPOS_ONLY}[baseline]\n\"repo.typos\" = true\n");
    let mut f = Fixture::new(&config);
    f.repo.write("old.txt", "teh\n");
    f.repo.commit("docs: an old typo on master");
    f.repo.branch("feature");
    f.repo.write("c.txt", "unrelated\n");
    f.repo.commit("docs: unrelated");
    let out = f.run(&["--base", "master", "--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.typos"), "pre-existing");

    f.repo.write("new.txt", "teh\n");
    f.repo.commit("docs: a new typo");
    let out = f.run(&["--base", "master", "--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.typos"), "fail");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let findings = report["results"][0]["findings"].as_array().unwrap();
    let new: Vec<&str> = findings
        .iter()
        .filter(|f| f["pre_existing"] == false)
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(new, ["new.txt"]);
}

#[test]
fn a_baseline_matches_findings_a_tool_reports_by_absolute_path() {
    // rustfmt and taplo print absolute paths; on the merge-base run those sit
    // under the base checkout, not the worktree, and must still match.
    let config = format!("{TYPOS_ONLY}[baseline]\n\"repo.typos\" = true\n");
    let mut f = Fixture::new(&config);
    f.stubs.add(
        "typos",
        &TYPOS_STUB.replace(r"s|^\./||", r#"s|^\./|'"$(pwd)"'/|"#),
    );
    f.repo.write("old.txt", "teh\n");
    f.repo.commit("docs: an old typo on master");
    f.repo.branch("feature");
    f.repo.write("c.txt", "unrelated\n");
    f.repo.commit("docs: unrelated");
    let out = f.run(&["--base", "master", "--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.typos"), "pre-existing");

    f.repo.write("new.txt", "teh\n");
    f.repo.commit("docs: a new typo");
    let out = f.run(&["--base", "master", "--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let findings = report["results"][0]["findings"].as_array().unwrap();
    let mut paths: Vec<(&str, bool)> = findings
        .iter()
        .map(|f| {
            (
                f["path"].as_str().unwrap(),
                f["pre_existing"].as_bool().unwrap(),
            )
        })
        .collect();
    paths.sort_unstable();
    assert_eq!(paths, [("new.txt", false), ("old.txt", true)]);
}

/// A repository whose typos stand-in needs `vendor/lib`, a submodule, as a
/// build needs a path dependency: without it the stub fails with no finding
/// read. The submodule carries a typo, so a finding exists on both sides.
/// Returns the fixture, on branch `feature`, and the submodule's source.
fn submodule_fixture() -> (Fixture, TestRepo) {
    let config = format!("{TYPOS_ONLY}[baseline]\n\"repo.typos\" = true\n");
    let mut f = Fixture::new(&config);
    f.stubs.add(
        "typos",
        &TYPOS_STUB.replacen(
            '\n',
            "\n[ -f vendor/lib/lib.txt ] || { echo 'vendor/lib: no such path dependency' >&2; exit 3; }\n",
            1,
        ),
    );
    let mut lib = TestRepo::init();
    lib.write("lib.txt", "teh\n");
    lib.commit("chore: a library with an old typo");
    f.repo.add_submodule("vendor/lib", &lib);
    f.repo.commit("chore: vendor lib");
    (f, lib)
}

#[test]
fn a_baseline_runs_on_the_merge_base_with_the_heads_submodules() {
    let (mut f, _lib) = submodule_fixture();
    f.repo.branch("feature");
    f.repo.write("c.txt", "unrelated\n");
    f.repo.commit("docs: unrelated");
    let out = f.run(&["--base", "master", "--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.typos"), "pre-existing");

    f.repo.write("new.txt", "teh\n");
    f.repo.commit("docs: a new typo");
    let out = f.run(&["--base", "master", "--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, "repo.typos");
    assert_eq!(result["outcome"], "fail", "{result}");
    let mut paths: Vec<(&str, bool)> = result["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["path"].as_str().unwrap(),
                f["pre_existing"].as_bool().unwrap(),
            )
        })
        .collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        [("new.txt", false), ("vendor/lib/lib.txt", true)],
        "{result}"
    );
}

#[test]
fn a_submodule_commit_the_head_does_not_hold_makes_the_baseline_unavailable() {
    let (mut f, mut lib) = submodule_fixture();
    lib.write("lib.txt", "teh, again\n");
    let unfetched = lib.commit("chore: never fetched");
    f.repo.stage_gitlink("vendor/lib", &unfetched);
    f.repo
        .commit_staged("chore: record a commit this clone never fetched");
    f.repo.branch("feature");
    f.repo.write("c.txt", "unrelated\n");
    // Records the submodule's checked-out commit again, which this clone has.
    f.repo.commit("docs: unrelated");
    let out = f.run(&["--base", "master", "--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, "repo.typos");
    assert_eq!(result["outcome"], "error", "{result}");
    let summary = result["summary"].as_str().unwrap();
    assert!(summary.contains("baseline unavailable"), "{summary}");
    assert!(summary.contains(&unfetched), "{summary}");
}

#[cfg(unix)]
#[test]
fn a_pull_request_that_symlinks_a_submodule_path_makes_the_baseline_unavailable() {
    let (mut f, lib) = submodule_fixture();
    f.repo.branch("feature");
    // The pull request replaces the submodule with a symlink to another
    // repository on the machine, one that holds the commit the merge base
    // records, so git run through it would succeed there; and it adds a
    // finding, so the baseline is consulted.
    f.repo.git(&["rm", "--quiet", "--cached", "vendor/lib"]);
    let at = f.repo.root().join("vendor/lib");
    std::fs::remove_dir_all(&at).unwrap();
    std::os::unix::fs::symlink(lib.root(), &at).unwrap();
    f.repo.write("new.txt", "teh\n");
    f.repo.commit("chore: link lib");
    let out = f.run(&["--base", "master", "--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, "repo.typos");
    assert_eq!(result["outcome"], "error", "{result}");
    let summary = result["summary"].as_str().unwrap();
    assert!(summary.contains("baseline unavailable"), "{summary}");
    assert!(summary.contains("symbolic link"), "{summary}");
    let listed = lib.git(&["worktree", "list", "--porcelain"]);
    assert_eq!(listed.matches("worktree ").count(), 1, "{listed}");
}

/// Only `repo.zizmor` runs, over one workflow file.
const ZIZMOR_ONLY: &str = "version = 1
[repo]
commits = \"none\"
actions = [\"zizmor\"]
shell = []
toml = \"none\"
typos = false
deps = \"none\"
";

/// A zizmor stand-in that exits 0, as the real one does under
/// `--format sarif`, and prints `SARIF` as its document.
fn zizmor_fixture(sarif: &str) -> Fixture {
    let mut f = Fixture::new(ZIZMOR_ONLY);
    f.stubs.add(
        "zizmor",
        &format!(
            "if [ \"$1\" = \"--version\" ]; then echo \"zizmor-stub 1.0\"; exit 0; fi\n\
             printf '%s' '{sarif}'\nexit 0"
        ),
    );
    f.repo.write(".github/workflows/ci.yml", "on: push\n");
    f.repo.commit("ci: a workflow");
    f
}

#[test]
fn zizmor_passes_only_on_a_readable_sarif_document_with_no_results() {
    let clean = zizmor_fixture(r#"{"version":"2.1.0","runs":[{"results":[]}]}"#);
    let out = clean.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.zizmor"), "pass");

    let found = zizmor_fixture(
        r#"{"runs":[{"results":[{"ruleId":"template-injection","message":{"text":"m"}}]}]}"#,
    );
    let out = found.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.zizmor"), "fail");

    // A document cut off part-way parses to no findings, and must not pass.
    let cut = zizmor_fixture(r#"{"version":"2.1.0","runs":[{"results":[{"ruleId":"#);
    let out = cut.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.zizmor"), "error");
}

/// Both workflow linters over a repository with no workflow, each a stand-in
/// that exits 3 with no `.github/workflows/ci.yml` to read, as the real ones
/// do, and reports one finding when that file contains `BAD`.
fn workflow_fixture(config: &str) -> Fixture {
    let config = ZIZMOR_ONLY.replace("[\"zizmor\"]", "[\"actionlint\", \"zizmor\"]") + config;
    let f = Fixture::new(&config);
    f.stubs.add("shellcheck", SHELLCHECK_STUB);
    let read = "ci=.github/workflows/ci.yml\n\
                [ -f $ci ] || { echo 'no project was found' >&2; exit 3; }\n";
    f.stubs.add(
        "actionlint",
        &format!(
            "if [ \"$1\" = \"-version\" ]; then echo \"actionlint-stub 1.0\"; exit 0; fi\n{read}\
             if grep -q BAD $ci; then echo \"$ci:1:1: BAD [syntax-check]\"; exit 1; fi"
        ),
    );
    f.stubs.add(
        "zizmor",
        &format!(
            "if [ \"$1\" = \"--version\" ]; then echo \"zizmor-stub 1.0\"; exit 0; fi\n{read}\
             echo '{{\"version\":\"2.1.0\",\"runs\":[{{\"results\":[]}}]}}'"
        ),
    );
    f
}

#[test]
fn a_repository_with_no_workflow_passes_the_workflow_linters_and_says_so() {
    let mut f = workflow_fixture("");
    // Twice: the reason is not lost to a cached pass.
    for _ in 0..2 {
        let out = f.run(&["--format", "json"]);
        assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
        for id in ["repo.actionlint", "repo.zizmor"] {
            let result = result_of(&out, id);
            assert_eq!(result["outcome"], "pass", "{result}");
            let summary = result["summary"].as_str().unwrap();
            assert!(summary.contains("no workflow to check"), "{result}");
        }
    }

    // `.github/workflows` with nothing in it that is a workflow: exit 3 still
    // blocks, though the inputs git lists have not changed.
    std::fs::create_dir_all(f.repo.root().join(".github/workflows")).unwrap();
    let out = f.run(&["--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    for id in ["repo.actionlint", "repo.zizmor"] {
        assert_eq!(outcome_of(&out, id), "fail");
    }

    f.repo.write(".github/workflows/ci.yml", "BAD\n");
    f.repo.commit("ci: a workflow");
    let out = f.run(&["--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, "repo.actionlint");
    assert_eq!(result["findings"].as_array().unwrap().len(), 1, "{result}");
    assert_eq!(outcome_of(&out, "repo.zizmor"), "pass");
}

#[test]
fn findings_in_the_first_workflow_are_new_against_a_merge_base_without_one() {
    let mut f = workflow_fixture("[baseline]\n\"repo.actionlint\" = true\n");
    f.repo.branch("feature");
    f.repo.write(".github/workflows/ci.yml", "BAD\n");
    f.repo.commit("ci: the first workflow");
    let out = f.run(&["--base", "master", "--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, "repo.actionlint");
    assert_eq!(result["outcome"], "fail", "{result}");
    assert_eq!(result["findings"][0]["pre_existing"], false, "{result}");
}

/// [`workflow_fixture`] with a workflow in it.
fn one_workflow() -> Fixture {
    let mut f = workflow_fixture("");
    f.repo.write(".github/workflows/ci.yml", "on: push\n");
    f.repo.commit("ci: a workflow");
    f
}

#[test]
fn actionlint_is_an_error_without_a_working_shellcheck() {
    let f = one_workflow();
    let run = || f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(outcome_of(&run(), "repo.actionlint"), "pass");

    let shim = "echo 'mise ERROR No version is set for shim: shellcheck' >&2; exit 1";
    f.stubs.add("shellcheck", shim);
    let failing = run();
    std::fs::remove_file(f.stubs.dir().join("shellcheck")).unwrap();
    // Unless the machine running this test has one in /usr/bin or /bin.
    let installed = ["/usr/bin/shellcheck", "/bin/shellcheck"]
        .iter()
        .any(|path| Utf8Path::new(path).exists());
    let missing = (!installed).then(run);
    for out in std::iter::once(failing).chain(missing) {
        assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
        let result = result_of(&out, "repo.actionlint");
        assert_eq!(result["outcome"], "error", "{result}");
        let summary = result["summary"].as_str().unwrap();
        assert!(summary.contains("shellcheck"), "{summary}");
        assert_eq!(outcome_of(&out, "repo.zizmor"), "pass");
    }
}

/// Runs `f` twice, upgrades its shellcheck from 0.12.0 to 0.13.0, and runs it
/// twice more: each version's first pass of `id` runs, and names the version.
fn assert_a_new_shellcheck_misses_the_cache(f: &Fixture, id: &str) {
    let assert_runs_then_cached = |version: &str| {
        for outcome in ["pass", "cached"] {
            let result = result_of(&f.run(&["--format", "json"]), id);
            assert_eq!(result["outcome"], outcome, "{result}");
            assert_eq!(result["tools"]["shellcheck"], version, "{result}");
        }
    };
    assert_runs_then_cached("0.12.0");
    let newer = SHELLCHECK_STUB.replace("version: 0.12.0", "version: 0.13.0");
    assert_ne!(newer, SHELLCHECK_STUB);
    f.stubs.add("shellcheck", &newer);
    assert_runs_then_cached("0.13.0");
}

#[test]
fn a_cached_actionlint_pass_misses_when_shellcheck_reports_another_version() {
    assert_a_new_shellcheck_misses_the_cache(&one_workflow(), "repo.actionlint");
}

#[test]
fn a_cached_shellcheck_pass_misses_when_shellcheck_reports_another_version() {
    let mut f = Fixture::new(SHELLCHECK_BASELINE);
    f.stubs.add("shellcheck", SHELLCHECK_STUB);
    f.repo.write("ok.sh", "echo fine\n");
    f.repo.commit("feat: a script");
    assert_a_new_shellcheck_misses_the_cache(&f, "repo.shellcheck");
}

#[test]
fn a_shellcheck_whose_version_cannot_be_read_is_an_error() {
    let f = one_workflow();
    f.stubs.add(
        "shellcheck",
        "echo 'ShellCheck - shell script analysis tool'",
    );
    let out = f.run(&["--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, "repo.actionlint");
    assert_eq!(result["outcome"], "error", "{result}");
    let summary = result["summary"].as_str().unwrap();
    assert!(summary.contains("printed no version"), "{summary}");
}

#[test]
fn a_govulncheck_pass_names_its_version_and_is_never_cached() {
    let mut f = Fixture::new(
        &(TYPOS_ONLY.to_owned() + "[go]\nfmt = false\nlint = \"none\"\ntest = false\n"),
    );
    f.repo.write("go.mod", "module example.com/m\n\ngo 1.27\n");
    f.repo.commit("feat: a module");
    // The version output is the real one's.
    f.stubs.add(
        "govulncheck",
        r#"if [ "$1" = "-version" ]; then
  printf 'Go: go1.27.5\nScanner: govulncheck@v1.11.0\nDB: https://vuln.go.dev\n'; exit 0
fi
echo '{"config":{"protocol_version":"v1.0.0","scanner_name":"govulncheck"}}'"#,
    );
    for _ in 0..2 {
        let result = result_of(&f.run(&["--format", "json"]), "go.vuln");
        assert_eq!(result["outcome"], "pass", "{result}");
        assert_eq!(
            result["tools"]["govulncheck"], "govulncheck@v1.11.0",
            "{result}"
        );
    }
}

/// A mise stand-in for `mise exec SPEC... -- PROGRAM ARGS` that logs each
/// call, after the value of the variable that puts the tools it provides
/// first on `PATH`, to `mise.log` beside the stubs.
const MISE_EXEC_STUB: &str = r#"[ "$1" = exec ] || exit 2
echo "${MISE_ACTIVATE_AGGRESSIVE:-0} $*" >> "$(dirname "$0")/mise.log"
while [ "$1" != -- ]; do shift; done
shift
exec "$@""#;

#[test]
fn mise_provides_actionlint_with_the_pinned_shellcheck_ahead_of_any_other() {
    let f = one_workflow();
    let args = ["run", "--tools", "mise", "--no-cache", "--format", "json"];
    f.stubs.add("mise", MISE_EXEC_STUB);
    let out = f.sub(&args);
    assert_eq!(outcome_of(&out, "repo.actionlint"), "pass", "{out:?}");
    let log = std::fs::read_to_string(f.stubs.dir().join("mise.log")).unwrap();
    let call = log
        .lines()
        .find(|line| line.contains("-- actionlint -oneline"))
        .unwrap_or_else(|| panic!("actionlint did not run: {log}"));
    let words: Vec<&str> = call.split(' ').collect();
    assert_eq!(words[..2], ["1", "exec"], "{call}");
    assert!(words[2].starts_with("aqua:rhysd/actionlint@"), "{call}");
    assert!(words[3].starts_with("aqua:koalaman/shellcheck@"), "{call}");
    assert_eq!(
        words[4..],
        [
            "--",
            "actionlint",
            "-oneline",
            "-no-color",
            "-shellcheck=shellcheck",
            "-pyflakes="
        ]
    );

    // The pinned one cannot be installed, whatever else is on `PATH`.
    let refuse = "case \"$*\" in *koalaman/shellcheck@*)\n\
                  echo 'mise ERROR Failed to install aqua:koalaman/shellcheck' >&2; exit 1;;\n\
                  esac\n";
    f.stubs.add("mise", &format!("{refuse}{MISE_EXEC_STUB}"));
    let out = f.sub(&args);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, "repo.actionlint");
    assert_eq!(result["outcome"], "error", "{result}");
    let summary = result["summary"].as_str().unwrap();
    assert!(summary.contains("koalaman/shellcheck"), "{summary}");
}

/// A shellcheck stand-in that takes its files as arguments, as the real one
/// does: a named file that is missing is exit 2, and a script containing `BAD`
/// is a finding and exit 1. Its version output is the real one's.
const SHELLCHECK_STUB: &str = r#"if [ "$1" = "--version" ]; then
  echo "ShellCheck - shell script analysis tool"
  echo "version: 0.12.0"
  echo "license: GNU General Public License, version 3"
  echo "website: https://www.shellcheck.net"
  exit 0
fi
shift
for f in "$@"; do [ -f "$f" ] || { echo "$f: does not exist" >&2; exit 2; }; done
code=0
for f in "$@"; do
  if grep -q BAD "$f"; then echo "$f:1:1: warning: BAD [SC0000]"; code=1; fi
done
exit $code"#;

const SHELLCHECK_BASELINE: &str = "version = 1
[repo]
commits = \"none\"
actions = []
shell = [\"shellcheck\"]
toml = \"none\"
typos = false
deps = \"none\"
[baseline]
\"repo.shellcheck\" = true
";

#[test]
fn a_file_the_pull_request_added_does_not_spoil_a_files_baseline() {
    let mut f = Fixture::new(SHELLCHECK_BASELINE);
    f.stubs.add("shellcheck", SHELLCHECK_STUB);
    f.repo.write("old.sh", "BAD\n");
    f.repo.commit("chore: an old finding on master");
    f.repo.branch("feature");
    f.repo.write("new.sh", "echo fine\n");
    f.repo.commit("feat: a clean script the merge base lacks");
    let out = f.run(&["--base", "master", "--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.shellcheck"), "pre-existing");

    // A new file with a finding is still new, and blocks.
    f.repo.write("worse.sh", "BAD\n");
    f.repo.commit("feat: a new finding");
    let out = f.run(&["--base", "master", "--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.shellcheck"), "fail");
}

#[test]
fn a_files_baseline_with_no_input_on_the_merge_base_finds_nothing_pre_existing() {
    let mut f = Fixture::new(SHELLCHECK_BASELINE);
    f.stubs.add("shellcheck", SHELLCHECK_STUB);
    f.repo.branch("feature");
    f.repo.write("new.sh", "BAD\n");
    f.repo.commit("feat: the first script, with a finding");
    let out = f.run(&["--base", "master", "--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.shellcheck"), "fail");
}

#[test]
fn an_unchanged_tree_is_served_from_the_cache_and_a_change_misses_it() {
    let f = Fixture::new(TYPOS_ONLY);
    let first = f.run(&["--format", "json"]);
    assert_eq!(
        outcome_of(&first, "repo.typos"),
        "pass",
        "{}",
        stderr(&first)
    );
    let second = f.run(&["--format", "json"]);
    assert_eq!(outcome_of(&second, "repo.typos"), "cached");

    f.repo.write("a.txt", "still fine\n");
    let third = f.run(&["--format", "json"]);
    assert_eq!(outcome_of(&third, "repo.typos"), "pass");

    // A different tool version is a different key.
    f.stubs.add(
        "typos",
        &TYPOS_STUB.replace("typos-stub 1.0", "typos-stub 2.0"),
    );
    let fourth = f.run(&["--format", "json"]);
    assert_eq!(outcome_of(&fourth, "repo.typos"), "pass");

    // So is a different build flag the tool inherits, while a different
    // temporary directory is not.
    let flagged = [("RUSTFLAGS", "-Dwarnings")];
    let fifth = f.run_with(&["--format", "json"], &flagged);
    assert_eq!(outcome_of(&fifth, "repo.typos"), "pass");
    let sixth = f.run_with(&["--format", "json"], &flagged);
    assert_eq!(outcome_of(&sixth, "repo.typos"), "cached");
    let seventh = f.run_with(
        &["--format", "json"],
        &[("RUSTFLAGS", "-Dwarnings"), ("TMPDIR", "/tmp")],
    );
    assert_eq!(outcome_of(&seventh, "repo.typos"), "cached");
}

#[test]
fn a_cached_pass_misses_when_a_file_stops_being_executable() {
    use std::os::unix::fs::PermissionsExt;
    let mut f = Fixture::new(&format!(
        "{TYPOS_ONLY}[[repo.command]]\nname = \"script\"\ncommand = [\"./s.sh\"]\n"
    ));
    let id = "repo.command.script";
    let outcome = |f: &Fixture| outcome_of(&f.run(&["--check", id, "--format", "json"]), id);
    let set_mode = |f: &Fixture, mode| {
        let mode = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(f.repo.root().join("s.sh"), mode).unwrap();
    };
    f.repo.write("s.sh", "#!/bin/sh\nexit 0\n");
    set_mode(&f, 0o755);
    f.repo.commit("feat: a script");
    assert_eq!(outcome(&f), "pass");
    assert_eq!(outcome(&f), "cached");

    set_mode(&f, 0o644);
    f.repo.commit("chore: drop the executable bit");
    assert_eq!(outcome(&f), "error", "it cannot be started");

    set_mode(&f, 0o755);
    assert_eq!(outcome(&f), "cached", "the state that passed is back");
}

/// A repository with a submodule, `sub`, that passes `repo.typos`.
fn clean_submodule_fixture() -> Fixture {
    let mut lib = TestRepo::init();
    lib.write("lib.txt", "the\n");
    lib.commit("chore: base");
    let mut f = Fixture::new(TYPOS_ONLY);
    f.repo.add_submodule("sub", &lib);
    f.repo.commit("chore: a submodule");
    f
}

fn typos_outcome(f: &Fixture) -> String {
    outcome_of(&f.run(&["--format", "json"]), "repo.typos")
}

#[test]
fn a_cached_pass_misses_when_a_submodule_moves_to_another_commit() {
    let mut f = clean_submodule_fixture();
    assert_eq!(typos_outcome(&f), "pass");
    assert_eq!(typos_outcome(&f), "cached");
    let old = f.repo.git(&["-C", "sub", "rev-parse", "HEAD"]);

    f.repo.write("sub/lib.txt", "teh\n");
    f.repo.git(&[
        "-C",
        "sub",
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "--quiet",
        "--no-gpg-sign",
        "-am",
        "docs: a typo",
    ]);
    f.repo.commit("chore: move the submodule");
    assert_eq!(typos_outcome(&f), "fail");

    f.repo
        .git(&["-C", "sub", "checkout", "--quiet", old.trim()]);
    assert_eq!(typos_outcome(&f), "cached", "the state that passed is back");
}

#[test]
fn a_cached_pass_misses_on_an_uncommitted_change_in_a_submodule() {
    let f = clean_submodule_fixture();
    assert_eq!(typos_outcome(&f), "pass");
    f.repo.write("sub/lib.txt", "teh\n");
    assert_eq!(typos_outcome(&f), "fail");
    f.repo.write("sub/lib.txt", "the\n");
    assert_eq!(typos_outcome(&f), "cached");
    f.repo.write("sub/new.txt", "teh\n");
    assert_eq!(typos_outcome(&f), "fail", "an untracked file");
}

#[test]
fn no_pass_is_cached_while_a_submodule_cannot_be_read() {
    let f = clean_submodule_fixture();
    // Files where git expects a submodule nobody checked out: it lists none.
    f.repo.remove("sub/.git");
    assert_eq!(typos_outcome(&f), "pass");
    assert_eq!(typos_outcome(&f), "pass");
    f.repo.write("sub/lib.txt", "teh\n");
    assert_eq!(typos_outcome(&f), "fail");
}

/// The checks that find their files themselves, each a stand-in that reports a
/// finding when a file it reads in the submodule `sub`, or in the linked
/// directory `link`, contains `BAD`.
fn finding_fixture() -> Fixture {
    let mut lib = TestRepo::init();
    lib.write("action.yml", "name: a\n");
    lib.write("a.go", "package a\n");
    lib.commit("chore: base");
    let config = ZIZMOR_ONLY.replace("[\"zizmor\"]", "[\"actionlint\", \"zizmor\"]");
    let go = "[go]\nlint = \"none\"\ntest = false\nvuln = false\n";
    let mut f = Fixture::new(&(config + go));
    f.stubs.add("shellcheck", SHELLCHECK_STUB);
    f.stubs.add("go", "echo 'go version go0.0.0-stub'");
    f.stubs.add(
        "gofmt",
        "if grep -q BAD sub/a.go; then echo sub/a.go; fi\nexit 0",
    );
    f.stubs.add(
        "actionlint",
        "if [ \"$1\" = \"-version\" ]; then echo 'actionlint-stub 1.0'; exit 0; fi\n\
         if cat sub/action.yml link/action.yml 2>/dev/null | grep -q BAD; then\n\
         echo '.github/workflows/ci.yml:1:1: BAD [action]'; exit 1; fi",
    );
    f.stubs.add(
        "zizmor",
        "if [ \"$1\" = \"--version\" ]; then echo 'zizmor-stub 1.0'; exit 0; fi\n\
         found=\n\
         if grep -qs BAD sub/action.yml; then\n\
         found='{\"ruleId\":\"template-injection\",\"message\":{\"text\":\"m\"}}'; fi\n\
         echo \"{\\\"version\\\":\\\"2.1.0\\\",\\\"runs\\\":[{\\\"results\\\":[$found]}]}\"",
    );
    f.repo.write("go.mod", "module a\n");
    f.repo.write(".github/workflows/ci.yml", "on: push\n");
    f.repo.write("notes.txt", "one\n");
    f.repo.add_submodule("sub", &lib);
    f.repo.commit("chore: a submodule");
    f
}

/// The outcomes of `go.fmt`, `repo.actionlint` and `repo.zizmor`.
fn finding_outcomes(f: &Fixture) -> [String; 3] {
    let out = f.run(&["--format", "json"]);
    ["go.fmt", "repo.actionlint", "repo.zizmor"].map(|id| outcome_of(&out, id))
}

#[test]
fn a_check_that_finds_its_own_files_misses_the_cache_when_a_submodule_changes() {
    let f = finding_fixture();
    assert_eq!(finding_outcomes(&f), ["pass"; 3]);
    assert_eq!(finding_outcomes(&f), ["cached"; 3]);
    f.repo.write("notes.txt", "two\n");
    assert_eq!(
        finding_outcomes(&f),
        ["cached"; 3],
        "a file none of them reads"
    );

    f.repo.write("sub/action.yml", "BAD\n");
    f.repo.write("sub/a.go", "BAD\n");
    assert_eq!(finding_outcomes(&f), ["fail"; 3]);

    f.repo.write("sub/action.yml", "name: a\n");
    f.repo.write("sub/a.go", "package a\n");
    assert_eq!(finding_outcomes(&f), ["cached"; 3], "what passed is back");

    // Files where git expects a submodule nobody checked out: it lists none,
    // so no pass can be keyed on them.
    f.repo.remove("sub/.git");
    assert_eq!(finding_outcomes(&f), ["pass"; 3]);
    assert_eq!(finding_outcomes(&f), ["pass"; 3]);
}

#[test]
fn a_cached_actionlint_pass_misses_when_a_link_leads_to_another_action() {
    let mut f = finding_fixture();
    // Both actions are inputs throughout: only where `link` leads changes.
    f.repo.write("good/action.yml", "name: a\n");
    f.repo.write("bad/action.yml", "BAD\n");
    let link = f.repo.root().join("link");
    std::os::unix::fs::symlink("good", &link).unwrap();
    f.repo.commit("chore: a linked action");
    let outcome = |f: &Fixture| finding_outcomes(f)[1].clone();
    assert_eq!(outcome(&f), "pass");
    assert_eq!(outcome(&f), "cached");

    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink("bad", &link).unwrap();
    assert_eq!(outcome(&f), "fail");
}

#[test]
fn no_pass_is_cached_for_a_scope_behind_a_link() {
    let config = "version = 1\nignore-paths = [\"b\"]\n[go]\nlint = \"none\"\n\
                  test = false\nvuln = false\n[[go.scope]]\npath = \"link\"\n";
    let mut f = Fixture::new(config);
    f.stubs.add("go", "echo 'go version go0.0.0-stub'");
    f.stubs.add("gofmt", "grep -l BAD *.go\nexit 0");
    f.repo.write("b/go.mod", "module b\n");
    f.repo.write("b/a.go", "package b\n");
    std::os::unix::fs::symlink("b", f.repo.root().join("link")).unwrap();
    f.repo.commit("chore: a linked scope");
    let outcome = |f: &Fixture| outcome_of(&f.run(&["--format", "json"]), "go.fmt@link");
    assert_eq!(outcome(&f), "pass");
    assert_eq!(outcome(&f), "pass", "git lists its files as `b`'s");
    f.repo.write("b/a.go", "BAD\n");
    assert_eq!(outcome(&f), "fail");
}

#[test]
fn no_pass_that_reads_the_repository_is_cached_for_a_scope_linked_outside_it() {
    let config = "version = 1\n[go]\nlint = \"none\"\nvuln = false\n\
                  [[go.scope]]\npath = \"link\"\n";
    let mut f = Fixture::new(config);
    f.stubs.add(
        "go",
        "if [ \"$1\" = \"version\" ]; then echo 'go version go0.0.0-stub'; exit 0; fi\n\
         if grep -q BAD a.go; then echo 'FAIL b'; exit 1; fi\n\
         echo 'ok b 0.001s'",
    );
    f.stubs.add("gofmt", "exit 0");
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("go.mod"), "module b\n").unwrap();
    std::fs::write(outside.path().join("a.go"), "package b\n").unwrap();
    std::os::unix::fs::symlink(outside.path(), f.repo.root().join("link")).unwrap();
    f.repo.commit("chore: a scope linked outside");
    let outcome = |f: &Fixture| outcome_of(&f.run(&["--format", "json"]), "go.test@link");
    assert_eq!(outcome(&f), "pass");
    assert_eq!(outcome(&f), "pass", "no listing of the repository names it");
    std::fs::write(outside.path().join("a.go"), "BAD\n").unwrap();
    assert_eq!(outcome(&f), "fail");
}

/// Only `js.biome` (and the install it requires) runs.
const BIOME_ONLY: &str = "version = 1
[js]
package-manager = \"bun\"
check = \"biome\"
typecheck = \"none\"
test = \"none\"
[repo]
commits = \"none\"
actions = []
shell = []
toml = \"none\"
typos = false
deps = \"none\"
";

/// A biome stand-in that, like the real one, formats every file its
/// configuration includes, YAML as well as TypeScript: any file holding
/// `UNFORMATTED` is reported the way `--reporter=github` does.
const BIOME_STUB: &str = r#"if [ "$1" = "--version" ]; then echo "Version: stub"; exit 0; fi
found=$(grep -rl --exclude-dir=.git UNFORMATTED . | sed 's|^\./||' | sort)
[ -z "$found" ] && exit 0
for f in $found; do
  echo "::error title=format,file=$(pwd)/$f,line=1,endLine=1,col=1,endColumn=1::File content differs from formatting output"
done
exit 1"#;

#[test]
fn a_cached_biome_pass_misses_when_a_yaml_file_it_formats_changes() {
    // The v0.2.0-rc.1 trial: a cached pass keyed on JS sources alone hid an
    // unformatted workflow file.
    let mut f = Fixture::new(BIOME_ONLY);
    f.stubs.add(
        "bun",
        "if [ \"$1\" = \"--version\" ]; then echo \"1.0.0-stub\"; fi\nexit 0",
    );
    f.stubs.add("biome", BIOME_STUB);
    f.repo.write("package.json", "{\"name\": \"fixture\"}\n");
    f.repo.write("bun.lock", "{}\n");
    f.repo.write("src/index.ts", "export const one = 1;\n");
    f.repo
        .write(".github/workflows/ci.yml", "on: push\njobs: {}\n");
    f.repo.commit("feat: a package and a workflow");

    let first = f.run(&["--check", "js.biome", "--format", "json"]);
    assert_eq!(outcome_of(&first, "js.biome"), "pass", "{}", stderr(&first));
    let second = f.run(&["--check", "js.biome", "--format", "json"]);
    assert_eq!(outcome_of(&second, "js.biome"), "cached");

    f.repo
        .write(".github/workflows/ci.yml", "on:   push   # UNFORMATTED\n");
    let third = f.run(&["--check", "js.biome", "--format", "json"]);
    assert_eq!(code(&third), 1, "{}{}", stdout(&third), stderr(&third));
    assert_eq!(outcome_of(&third, "js.biome"), "fail");
}

#[test]
fn a_cached_scoped_biome_pass_misses_when_a_file_outside_its_scope_changes() {
    // A scope's `biome.json` can extend a file anywhere, which is not a
    // configuration name in a directory above the scope.
    let config = BIOME_ONLY.replace(
        "test = \"none\"\n",
        "test = \"none\"\n[[js.scope]]\npath = \"web\"\n",
    );
    let mut f = Fixture::new(&config);
    f.stubs.add(
        "bun",
        "if [ \"$1\" = \"--version\" ]; then echo \"1.0.0-stub\"; fi\nexit 0",
    );
    f.stubs.add("biome", BIOME_STUB);
    f.repo.write("web/package.json", "{\"name\": \"web\"}\n");
    f.repo.write("web/bun.lock", "{}\n");
    f.repo.write(
        "web/biome.json",
        "{\"extends\": [\"../config/biome-base.json\"]}\n",
    );
    f.repo.write("web/src/index.ts", "export const one = 1;\n");
    f.repo.write("config/biome-base.json", "{}\n");
    f.repo
        .commit("feat: a scoped package extending shared configuration");

    let id = "js.biome@web";
    let first = f.run(&["--check", id, "--format", "json"]);
    assert_eq!(outcome_of(&first, id), "pass", "{}", stderr(&first));
    let second = f.run(&["--check", id, "--format", "json"]);
    assert_eq!(outcome_of(&second, id), "cached");

    f.repo
        .write("config/biome-base.json", "{\"formatter\": {}}\n");
    let third = f.run(&["--check", id, "--format", "json"]);
    assert_eq!(outcome_of(&third, id), "pass", "{}", stderr(&third));
}

/// A typos stand-in that passes only when it sees the host's `FFMPEG_DIR`.
const NEEDS_FFMPEG_DIR: &str = r#"if [ "$1" = "--version" ]; then echo "typos-stub 1.0"; exit 0; fi
if [ "$FFMPEG_DIR" = "/opt/ffmpeg" ]; then exit 0; fi
echo "a.txt:1:1: \`FFMPEG_DIR\` is unset" ; exit 2"#;

#[test]
fn a_variable_named_in_env_pass_reaches_the_check_and_keys_its_result() {
    let host = [("FFMPEG_DIR", "/opt/ffmpeg")];
    let unlisted = Fixture::new(TYPOS_ONLY);
    unlisted.stubs.add("typos", NEEDS_FFMPEG_DIR);
    let out = unlisted.run_with(&["--no-cache", "--format", "json"], &host);
    assert_eq!(
        outcome_of(&out, "repo.typos"),
        "fail",
        "not passed by default"
    );

    let f = Fixture::new(&format!("{TYPOS_ONLY}[env]\npass = [\"FFMPEG_DIR\"]\n"));
    f.stubs.add("typos", NEEDS_FFMPEG_DIR);
    let first = f.run_with(&["--format", "json"], &host);
    assert_eq!(code(&first), 0, "{}{}", stdout(&first), stderr(&first));
    assert_eq!(outcome_of(&first, "repo.typos"), "pass");
    assert!(
        !stdout(&first).contains("/opt/ffmpeg"),
        "the value stays out of the report"
    );
    let second = f.run_with(&["--format", "json"], &host);
    assert_eq!(outcome_of(&second, "repo.typos"), "cached");
    let other = f.run_with(&["--format", "json"], &[("FFMPEG_DIR", "/opt/other")]);
    assert_eq!(
        outcome_of(&other, "repo.typos"),
        "fail",
        "a different value misses the cache"
    );
}

#[test]
fn a_secret_looking_name_in_env_pass_is_a_config_error() {
    let f = Fixture::new(&format!("{TYPOS_ONLY}[env]\npass = [\"NPM_TOKEN\"]\n"));
    let out = f.run(&["--no-cache"]);
    assert_eq!(code(&out), 2, "{}{}", stdout(&out), stderr(&out));
    assert!(
        stderr(&out).contains("env.pass-secrets"),
        "{}",
        stderr(&out)
    );
}

/// `repo.freshness.gen` regenerates `generated.txt` from `source.in`; a
/// `.in` file is invisible to the typos stub, the `.txt` it becomes is not.
fn freshness_fixture() -> Fixture {
    let config = format!("{TYPOS_ONLY}[[repo.freshness]]\nname = \"gen\"\ncommand = [\"gen\"]\n");
    let mut f = Fixture::new(&config);
    f.repo.write("source.in", "the\n");
    f.repo.write("generated.txt", "the\n");
    f.repo.commit("build: generated file");
    f.stubs.add("gen", "cat source.in > generated.txt");
    f
}

#[test]
fn a_fresh_generated_file_passes() {
    let f = freshness_fixture();
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.freshness.gen"), "pass");
}

#[test]
fn a_stale_generated_file_blocks_and_no_other_check_reads_the_rewrite() {
    let mut f = freshness_fixture();
    f.repo.write("source.in", "teh\n");
    f.repo.commit("build: change the source, not the output");
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.freshness.gen"), "fail");
    // Regeneration writes `teh` into `generated.txt`. Freshness runs alone
    // after every other check, so typos saw the committed file, not that.
    assert_eq!(outcome_of(&out, "repo.typos"), "pass");
    let result = result_of(&out, "repo.freshness.gen");
    let summary = result["summary"].as_str().unwrap();
    assert!(summary.contains("`generated.txt`"), "{summary}");
    // The regeneration is undone: the tree is as the run found it.
    assert_eq!(f.repo.git(&["status", "--porcelain"]), "");
}

/// [`freshness_fixture`] with a check that runs before `gen`, whose command
/// is a stub each test supplies.
fn two_freshness_checks(broken: &str) -> Fixture {
    let config = format!(
        "{TYPOS_ONLY}[[repo.freshness]]\nname = \"broken\"\ncommand = [\"broken\"]\n\
         [[repo.freshness]]\nname = \"gen\"\ncommand = [\"gen\"]\n"
    );
    let mut f = Fixture::new(&config);
    f.repo.write("source.in", "the\n");
    f.repo.write("generated.txt", "the\n");
    f.repo.write("openapi.json", "{}\n");
    f.repo.commit("build: generated files");
    f.stubs.add("gen", "cat source.in > generated.txt");
    f.stubs.add("broken", broken);
    f
}

#[test]
fn a_failed_freshness_command_leaves_nothing_for_the_next_one() {
    // The command fails part-way through writing a committed file.
    let f = two_freshness_checks("printf '{' > openapi.json\nexit 1");
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let broken = result_of(&out, "repo.freshness.broken");
    assert_eq!(broken["outcome"], "fail", "{broken}");
    let summary = broken["summary"].as_str().unwrap();
    assert!(summary.contains("exit 1"), "{summary}");
    assert!(summary.contains("`openapi.json`"), "{summary}");
    assert_eq!(outcome_of(&out, "repo.freshness.gen"), "pass");
    assert_eq!(f.repo.git(&["status", "--porcelain"]), "");
}

#[test]
fn a_freshness_pass_over_a_file_left_changed_is_not_cached() {
    // `broken` rewrites a file with uncommitted changes, which is never
    // restored, so `gen` runs on a tree its cache key does not describe.
    let f = two_freshness_checks("printf '{' > openapi.json");
    f.repo.write("openapi.json", "{\"mine\": 1}\n");
    let out = f.run(&["--format", "json"]);
    assert_eq!(outcome_of(&out, "repo.freshness.broken"), "fail");
    assert_eq!(outcome_of(&out, "repo.freshness.gen"), "pass");
    f.repo.write("openapi.json", "{\"mine\": 1}\n");
    let again = f.run(&["--format", "json"]);
    assert_eq!(outcome_of(&again, "repo.freshness.gen"), "pass");
    // The check before it ran on the files its key names.
    assert_eq!(outcome_of(&again, "repo.typos"), "cached");
}

#[test]
fn uncommitted_work_is_kept_and_not_blamed_on_a_freshness_command() {
    let mut f = freshness_fixture();
    f.repo.write("readme.md", "committed\n");
    f.repo.commit("docs: readme");
    f.repo.write("readme.md", "mine\n");
    f.repo.write("notes.md", "mine\n");
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.freshness.gen"), "pass");
    let read = |path: &str| std::fs::read_to_string(f.repo.root().join(path)).unwrap();
    assert_eq!(read("readme.md"), "mine\n");
    assert_eq!(read("notes.md"), "mine\n");
}

#[test]
fn a_freshness_command_that_creates_a_file_fails_until_it_is_tracked() {
    let mut f = freshness_fixture();
    f.stubs.add(
        "gen",
        "cat source.in > generated.txt\nmkdir -p out\ncat source.in > out/new.txt",
    );
    f.repo.write("notes.md", "mine\n");
    let args = ["--format", "json"];
    // The first run leaves the file, and the second writes it again as it is.
    for run in ["first", "second"] {
        let out = f.run(&args);
        assert_eq!(code(&out), 1, "{run}: {}{}", stdout(&out), stderr(&out));
        let result = result_of(&out, "repo.freshness.gen");
        assert_eq!(result["outcome"], "fail", "{run}: {result}");
        let summary = result["summary"].as_str().unwrap();
        assert!(summary.contains("`out/new.txt`"), "{run}: {summary}");
        assert!(!summary.contains("notes.md"), "{run}: {summary}");
        assert!(!summary.contains("generated.txt"), "{run}: {summary}");
    }
    assert!(f.repo.root().join("out/new.txt").exists());

    f.repo.git(&["add", "out/new.txt"]);
    let out = f.run(&args);
    assert_eq!(outcome_of(&out, "repo.freshness.gen"), "pass");
    f.repo.commit("build: the new generated file");
    let out = f.run(&args);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
}

#[test]
fn a_freshness_pass_is_not_reused_once_the_file_is_untracked_again() {
    let mut f = freshness_fixture();
    f.stubs.add(
        "gen",
        "cat source.in > generated.txt\ncat source.in > new.txt",
    );
    let args = ["--format", "json"];
    f.repo.write("new.txt", "the\n");
    f.repo.git(&["add", "new.txt"]);
    let staged = f.run(&args);
    assert_eq!(outcome_of(&staged, "repo.freshness.gen"), "pass");
    f.repo.git(&["reset", "--quiet"]);
    let unstaged = f.run(&args);
    assert_eq!(code(&unstaged), 1, "{}", stdout(&unstaged));
    assert_eq!(outcome_of(&unstaged, "repo.freshness.gen"), "fail");
    // Committed, it is tracked as it was when staged.
    f.repo.commit("build: the new generated file");
    let committed = f.run(&args);
    assert_eq!(outcome_of(&committed, "repo.freshness.gen"), "cached");
    f.repo.git(&["reset", "--quiet", "HEAD~"]);
    let undone = f.run(&args);
    assert_eq!(code(&undone), 1, "{}", stdout(&undone));
    assert_eq!(outcome_of(&undone, "repo.freshness.gen"), "fail");
}

#[test]
fn a_freshness_pass_is_not_reused_over_an_untracked_file_in_a_submodule() {
    let mut lib = TestRepo::init();
    lib.write("lib.txt", "the\n");
    lib.commit("chore: base");
    let mut f = freshness_fixture();
    f.repo.add_submodule("sub", &lib);
    f.repo.commit("chore: a submodule");
    f.stubs
        .add("gen", "cat source.in > generated.txt\necho x > sub/new");
    let args = ["--format", "json"];
    f.repo.write("sub/new", "x\n");
    f.repo.git(&["-C", "sub", "add", "new"]);
    let staged = f.run(&args);
    assert_eq!(outcome_of(&staged, "repo.freshness.gen"), "pass");
    f.repo.git(&["-C", "sub", "reset", "--quiet"]);
    let unstaged = f.run(&args);
    assert_eq!(code(&unstaged), 1, "{}", stdout(&unstaged));
    assert_eq!(outcome_of(&unstaged, "repo.freshness.gen"), "fail");
}

#[test]
fn a_freshness_command_may_create_ignored_files() {
    let mut f = freshness_fixture();
    f.repo.write(".gitignore", "cache/\n");
    f.repo.commit("chore: ignore the generator's cache");
    f.stubs.add(
        "gen",
        "cat source.in > generated.txt\nmkdir -p cache\necho x > cache/state",
    );
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.freshness.gen"), "pass");
}

#[test]
fn a_freshness_pass_over_a_new_file_is_not_cached() {
    // `gen` runs with a file its cache key does not name, and is not blamed
    // for the one `broken` left.
    let f = two_freshness_checks("echo x > new.json");
    let out = f.run(&["--format", "json"]);
    assert_eq!(outcome_of(&out, "repo.freshness.broken"), "fail");
    assert_eq!(outcome_of(&out, "repo.freshness.gen"), "pass");
    f.repo.remove("new.json");
    let again = f.run(&["--format", "json"]);
    assert_eq!(outcome_of(&again, "repo.freshness.gen"), "pass");
    assert_eq!(outcome_of(&again, "repo.typos"), "cached");
}

#[test]
fn a_stale_file_an_earlier_check_regenerated_still_blocks() {
    // The earlier check hides the staleness from `gen`; the tree guard
    // names the file instead.
    let mut f = freshness_fixture();
    f.repo.write("source.in", "new\n");
    f.repo.commit("build: change the source, not the output");
    f.stubs.add(
        "typos",
        &format!("[ \"$1\" = --version ] || cat source.in > generated.txt\n{TYPOS_STUB}"),
    );
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let tree = result_of(&out, "vibe-check.tree");
    assert_eq!(tree["outcome"], "error", "{tree}");
    let summary = tree["summary"].as_str().unwrap();
    assert!(summary.contains("`generated.txt`"), "{summary}");
}

#[test]
fn fix_restores_a_stale_file_and_accepts_one_already_regenerated() {
    let mut f = freshness_fixture();
    f.repo.write("source.in", "new\n");
    f.repo.commit("build: change the source, not the output");
    let args = ["--fix", "--no-cache", "--format", "json"];
    let out = f.run(&args);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, "repo.freshness.gen");
    assert_eq!(result["outcome"], "fail", "{result}");
    let summary = result["summary"].as_str().unwrap();
    assert!(summary.contains("`generated.txt`"), "{summary}");
    assert_eq!(f.repo.git(&["status", "--porcelain"]), "");

    // Regenerated before `gen` runs, the file is up to date in the working
    // tree, and like any other fix it is left there to be committed.
    f.stubs.add(
        "typos",
        &format!("[ \"$1\" = --version ] || cat source.in > generated.txt\n{TYPOS_STUB}"),
    );
    let out = f.run(&args);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.freshness.gen"), "pass");
    let generated = std::fs::read_to_string(f.repo.root().join("generated.txt")).unwrap();
    assert_eq!(generated, "new\n");
}

#[test]
fn a_freshness_command_that_commits_its_change_is_an_error() {
    let mut f = freshness_fixture();
    f.repo.write("source.in", "new\n");
    f.repo.commit("build: change the source, not the output");
    f.stubs.add(
        "gen",
        "cat source.in > generated.txt\n\
         git -c user.name=gen -c user.email=gen@example.com -c commit.gpgsign=false \
         commit --quiet --all --message hidden",
    );
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, "repo.freshness.gen");
    assert_eq!(result["outcome"], "error", "{result}");
    let summary = result["summary"].as_str().unwrap();
    assert!(summary.contains("moved `HEAD`"), "{summary}");
}

#[test]
fn a_freshness_command_never_runs_over_a_tree_that_cannot_be_read() {
    // The earlier check breaks the index, so `git status` fails.
    let f = freshness_fixture();
    let ran = f.stubs.dir().join("ran");
    f.stubs.add("gen", &format!("touch '{ran}'"));
    f.stubs.add(
        "typos",
        &format!("[ \"$1\" = --version ] || echo broken > .git/index\n{TYPOS_STUB}"),
    );
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, "repo.freshness.gen");
    assert_eq!(result["outcome"], "error", "{result}");
    let summary = result["summary"].as_str().unwrap();
    assert!(summary.contains("so nothing ran"), "{summary}");
    assert!(!ran.exists(), "the command ran");
}

#[test]
fn a_freshness_rewrite_is_undone_while_the_index_is_locked() {
    // `git commit -a` holds the lock while its pre-commit hook runs.
    let mut f = freshness_fixture();
    f.repo.write("source.in", "new\n");
    f.repo.commit("build: change the source, not the output");
    let lock = f.repo.root().join(".git/index.lock");
    std::fs::write(&lock, "").unwrap();
    let out = f.run(&["--no-cache", "--format", "json"]);
    let result = result_of(&out, "repo.freshness.gen");
    assert_eq!(result["outcome"], "fail", "{result}");
    std::fs::remove_file(&lock).unwrap();
    assert_eq!(f.repo.git(&["status", "--porcelain"]), "");
}

/// `repo.command.lines` runs the repository's own `lines` gate, a stub whose
/// body each test supplies.
fn repo_command_fixture(body: &str) -> Fixture {
    let config = format!(
        "{TYPOS_ONLY}[[repo.command]]\nname = \"lines\"\ncommand = [\"lines\", \"--max\", \"3\"]\n"
    );
    let f = Fixture::new(&config);
    f.stubs.add("lines", body);
    f
}

#[test]
fn a_repo_command_passes_on_exit_zero_under_its_own_name() {
    let f = repo_command_fixture("[ \"$1 $2\" = '--max 3' ]");
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, "repo.command.lines");
    assert_eq!(result["outcome"], "pass", "{result}");
}

#[test]
fn a_repo_command_that_exits_non_zero_blocks() {
    let f = repo_command_fixture("echo 'src/big.rs is over the ceiling' >&2\nexit 1");
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.command.lines"), "fail");
}

#[test]
fn a_repo_command_description_reaches_every_format_and_a_cached_pass() {
    let config = format!(
        "{TYPOS_ONLY}[[repo.command]]\nname = \"lines\"\ncommand = [\"lines\"]\n\
         description = \"NFR-24 — no long files\"\n"
    );
    let f = Fixture::new(&config);
    f.stubs.add("lines", "exit 0");
    for outcome in ["pass", "cached"] {
        let result = result_of(&f.run(&["--format", "json"]), "repo.command.lines");
        assert_eq!(result["outcome"], outcome, "{result}");
        assert_eq!(result["description"], "NFR-24 — no long files", "{result}");
    }
    for format in ["human", "github"] {
        let text = stdout(&f.run(&["--no-cache", "--format", format]));
        assert!(text.contains("NFR-24 — no long files: "), "{text}");
    }
}

/// The operating system this test runs on, and one it does not.
const THIS_OS: &str = std::env::consts::OS;
const OTHER_OS: &str = if cfg!(target_os = "macos") {
    "linux"
} else {
    "macos"
};

/// [`TYPOS_ONLY`] and `repo.command.gate`, limited to `platforms`.
fn limited_to(platforms: &str) -> String {
    format!(
        "{TYPOS_ONLY}[[repo.command]]\nname = \"gate\"\ncommand = [\"gate\"]\n\
         platforms = [{platforms}]\n"
    )
}

#[test]
fn a_command_for_another_platform_is_skipped_with_the_reason_and_starts_nothing() {
    let f = Fixture::new(&limited_to(&format!("\"{OTHER_OS}\"")));
    let ran = Utf8Path::from_path(f.home.path()).unwrap().join("ran");
    f.stubs.add("gate", &format!(": > {ran}\nexit 1"));
    for select in [&[][..], &["--check", "repo.command.gate"]] {
        let args = [&["--no-cache", "--format", "json"], select].concat();
        let out = f.run_ci(&args);
        assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
        let result = result_of(&out, "repo.command.gate");
        assert_eq!(result["outcome"], "skipped", "{result}");
        assert_eq!(
            result["summary"],
            format!("runs only on {OTHER_OS} (`platforms`), and this is {THIS_OS}")
        );
    }
    assert!(!ran.exists(), "the command started");

    let notice = format!("`repo.command.gate` is limited to {OTHER_OS}, and skipped on any other");
    let plan = stdout(&f.sub(&["plan"]));
    assert!(plan.contains(&format!("; only on {OTHER_OS})\n")), "{plan}");
    assert!(plan.contains(&notice), "{plan}");
    for format in ["human", "github"] {
        let report = stdout(&f.run(&["--no-cache", "--format", format]));
        assert!(report.contains(&notice), "{report}");
    }
}

#[test]
fn a_command_for_this_platform_runs_and_its_limit_is_in_the_report() {
    let f = Fixture::new(&limited_to(&format!("\"{OTHER_OS}\", \"{THIS_OS}\"")));
    f.stubs.add("gate", "exit 1");
    let out = f.run_ci(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.command.gate"), "fail");
    assert!(
        stdout(&out).contains("`repo.command.gate` is limited to linux, macos"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn the_json_plan_lists_the_platforms_of_a_limited_command_alone() {
    let f = Fixture::new(&limited_to("\"macos\", \"linux\""));
    let out = f.sub(&["plan", "--format", "json"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let plan: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let def = |id: &str| {
        plan.as_array()
            .unwrap()
            .iter()
            .map(|p| &p["def"])
            .find(|def| def["check"] == id)
            .unwrap_or_else(|| panic!("no {id} in {plan}"))
    };
    assert_eq!(
        def("repo.command.gate")["platforms"],
        serde_json::json!(["linux", "macos"])
    );
    let unlimited = def("repo.typos");
    assert!(unlimited.get("platforms").is_none(), "{unlimited}");
}

/// Untracked files are watched because of the repository's own commands. One
/// that is skipped cannot have written any.
#[test]
fn a_skipped_command_is_not_blamed_for_a_file_a_builtin_check_left() {
    for (platform, tree_error) in [(OTHER_OS, false), (THIS_OS, true)] {
        let f = Fixture::new(&limited_to(&format!("\"{platform}\"")));
        f.stubs.add("gate", "exit 0");
        f.stubs.add(
            "typos",
            "if [ \"$1\" = \"--version\" ]; then echo 1.0; exit 0; fi\n: > left.log",
        );
        let out = f.run_ci(&["--no-cache", "--format", "json"]);
        assert_eq!(
            stdout(&out).contains("vibe-check.tree"),
            tree_error,
            "{}",
            stdout(&out)
        );
        assert_eq!(code(&out), i32::from(tree_error), "{}", stdout(&out));
    }
}

/// The second check ends only once the test has read the first one's line, so
/// a line held back to the end of the run would fail it.
#[test]
fn each_outcome_is_on_stderr_before_a_later_check_ends() {
    for format in ["human", "github"] {
        let f = repo_command_fixture("exit 1");
        let seen = Utf8Path::from_path(f.home.path()).unwrap().join("seen");
        // Gives up after about 20 seconds, and then passes.
        f.stubs.add(
            "lines",
            &format!(
                "n=0\nwhile [ $n -lt 400 ]; do\n  [ -e {seen} ] && exit 1\n  \
                 sleep 0.05\n  n=$((n + 1))\ndone"
            ),
        );
        let mut child = f
            .run_command(&["--no-cache", "--jobs", "2", "--format", format], &[])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut progress = BufReader::new(child.stderr.take().unwrap());
        let mut first = String::new();
        progress.read_line(&mut first).unwrap();
        std::fs::write(&seen, "").unwrap();
        let mut rest = String::new();
        progress.read_to_string(&mut rest).unwrap();
        let out = child.wait_with_output().unwrap();

        assert!(first.starts_with("PASS         repo.typos  "), "{first}");
        assert!(
            rest.starts_with("FAIL         repo.command.lines  "),
            "{rest}"
        );
        assert_eq!(rest.lines().count(), 1, "{rest}");
        assert_eq!(code(&out), 1, "{}", stdout(&out));
        // The report is sorted by id, not by which check ended first.
        let report = stdout(&out);
        let at = |line: &str| report.find(line).unwrap_or_else(|| panic!("{report}"));
        assert!(
            at("FAIL         repo.command.lines") < at("PASS         repo.typos"),
            "{report}"
        );
    }
}

#[test]
fn the_json_format_writes_no_progress_and_one_document() {
    let f = repo_command_fixture("exit 1");
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(outcome_of(&out, "repo.command.lines"), "fail");
    assert_eq!(stderr(&out), "");
}

#[test]
fn a_file_name_a_command_chose_cannot_run_a_workflow_command_from_stderr() {
    let f = freshness_fixture();
    f.stubs.add(
        "gen",
        "cat source.in > generated.txt\n: > \"$(printf 'a\\n::error::b ##[error]c')\"",
    );
    let out = f.run(&["--no-cache", "--format", "github"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let progress = stderr(&out);
    assert!(
        progress.contains("a\\u{a}::error::b ##\\u{5b}error]c"),
        "{progress}"
    );
    for line in progress.lines() {
        assert!(!line.trim_start().starts_with("::"), "{progress}");
        assert!(!line.contains("##["), "{progress}");
    }
}

/// A gate the repository carries itself: a script, run without cargo, that
/// fails when a tracked `*.rs` file is over the line limit.
#[test]
fn a_line_count_script_gates_the_tracked_rust_files() {
    let config = format!(
        "{TYPOS_ONLY}[[repo.command]]\nname = \"line-limit\"\n\
         command = [\"sh\", \"scripts/line-limit.sh\", \"3\"]\n\
         group = \"none\"\norder = \"first\"\n"
    );
    let mut f = Fixture::new(&config);
    f.repo.write(
        "scripts/line-limit.sh",
        "status=0\n\
         for file in $(git ls-files '*.rs'); do\n\
           lines=$(wc -l < \"$file\")\n\
           [ \"$lines\" -le \"$1\" ] && continue\n\
           echo \"$file is over the limit of $1 lines\"\n\
           status=1\n\
         done\n\
         exit $status\n",
    );
    f.repo.write("lib/ok.rs", "// 1\n// 2\n// 3\n");
    f.repo.commit("feat: at the limit");
    // Over the limit, but not tracked.
    f.repo.write("scratch.rs", "// 1\n// 2\n// 3\n// 4\n");
    let args = ["--no-cache", "--format", "json", "--check"];
    let args = [args.as_slice(), &["repo.command.line-limit"]].concat();
    let out = f.run(&args);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.command.line-limit"), "pass");

    f.repo.remove("scratch.rs");
    f.repo.write("lib/big.rs", "// 1\n// 2\n// 3\n// 4\n");
    f.repo.commit("feat: over the limit");
    let out = f.run(&args);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, "repo.command.line-limit");
    assert_eq!(result["outcome"], "fail", "{result}");
    assert_eq!(
        result["log"], "lib/big.rs is over the limit of 3 lines",
        "{result}"
    );
}

/// A repository whose `repo.command.ratchet` fails when the number in
/// `coverage` is below the one at the merge base, starting at 80.
fn ratchet_fixture() -> Fixture {
    let config = format!(
        "{TYPOS_ONLY}[[repo.command]]\nname = \"ratchet\"\n\
         command = [\"sh\", \"scripts/ratchet.sh\", \"{{base}}\"]\n"
    );
    let mut f = Fixture::new(&config);
    f.repo.write(
        "scripts/ratchet.sh",
        "before=$(git show \"$1:coverage\") || exit 2\n\
         now=$(cat coverage)\n\
         [ \"$now\" -ge \"$before\" ] && exit 0\n\
         echo \"coverage fell from $before to $now since $1\"\n\
         exit 1\n",
    );
    f.repo.write("coverage", "80\n");
    f.repo.commit("feat: a ratchet");
    f
}

const RATCHET: &str = "repo.command.ratchet";

#[test]
fn a_ratchet_given_the_merge_base_passes_and_fails_against_its_value() {
    let mut f = ratchet_fixture();
    let base = f.repo.rev_parse("HEAD");
    f.repo.branch("feature");
    let args = ["--base", "master", "--format", "json", "--check", RATCHET];

    f.repo.write("coverage", "81\n");
    f.repo.commit("test: cover more");
    let out = f.run_ci(&args);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, RATCHET), "pass");

    f.repo.write("coverage", "79\n");
    f.repo.commit("test: cover less");
    let out = f.run_ci(&args);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, RATCHET);
    assert_eq!(result["outcome"], "fail", "{result}");
    assert_eq!(
        result["log"],
        format!("coverage fell from 80 to 79 since {base}"),
        "{result}"
    );
}

#[test]
fn a_command_given_the_merge_base_runs_again_when_only_that_commit_differs() {
    let mut f = ratchet_fixture();
    // A command that does not ask for the base, to show it stays cached.
    let config = std::fs::read_to_string(f.repo.root().join("vibe-check.toml")).unwrap();
    f.repo.write(
        "vibe-check.toml",
        format!("{config}[[repo.command]]\nname = \"plain\"\ncommand = [\"true\"]\n"),
    );
    let low = f.repo.commit("feat: a second gate");
    f.repo.write("coverage", "90\n");
    let high = f.repo.commit("test: cover more");
    f.repo.write("coverage", "85\n");
    f.repo.commit("test: cover less");
    let outcomes = |base: &str| {
        let out = f.run(&["--base", base, "--format", "json"]);
        [RATCHET, "repo.command.plain"].map(|id| outcome_of(&out, id))
    };
    assert_eq!(outcomes(&low), ["pass", "pass"]);
    assert_eq!(outcomes(&low), ["cached", "cached"]);
    assert_eq!(outcomes(&high), ["fail", "cached"]);
    assert_eq!(outcomes(&low), ["cached", "cached"]);
}

#[test]
fn a_command_given_the_merge_base_errors_in_ci_and_skips_locally_without_one() {
    let f = ratchet_fixture();
    let args = ["--no-cache", "--format", "json", "--check", RATCHET];
    let local = f.run(&args);
    assert_eq!(code(&local), 0, "{}", stderr(&local));
    assert_eq!(outcome_of(&local, RATCHET), "skipped");
    let ci = f.run_ci(&args);
    assert_eq!(code(&ci), 1, "{}", stderr(&ci));
    assert_eq!(outcome_of(&ci, RATCHET), "error");
}

#[test]
fn a_repo_command_that_rewrites_a_tracked_file_is_an_error() {
    let f = repo_command_fixture("echo rewritten > vibe-check.toml");
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let tree = result_of(&out, "vibe-check.tree");
    assert_eq!(tree["outcome"], "error", "{tree}");
    let summary = tree["summary"].as_str().unwrap();
    assert!(summary.contains("`vibe-check.toml`"), "{summary}");
}

/// Adds a submodule, `sub`, that `.gitmodules` tells git to ignore.
fn add_ignored_submodule(f: &mut Fixture) {
    let mut lib = TestRepo::init();
    lib.write("lib.txt", "the\n");
    lib.commit("chore: base");
    f.repo.add_submodule("sub", &lib);
    f.repo
        .git(&["config", "-f", ".gitmodules", "submodule.sub.ignore", "all"]);
    f.repo.commit("chore: a submodule");
}

#[test]
fn a_repo_command_that_writes_to_an_ignored_submodule_is_an_error() {
    let mut f = repo_command_fixture("echo x >> sub/lib.txt");
    add_ignored_submodule(&mut f);
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let tree = result_of(&out, "vibe-check.tree");
    assert_eq!(tree["outcome"], "error", "{tree}");
    let summary = tree["summary"].as_str().unwrap();
    assert!(summary.contains("`sub`"), "{summary}");
}

#[test]
fn a_freshness_command_that_writes_to_an_ignored_submodule_is_an_error() {
    let mut f = freshness_fixture();
    add_ignored_submodule(&mut f);
    f.stubs.add("gen", "echo x >> sub/lib.txt");
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, "repo.freshness.gen");
    assert_eq!(result["outcome"], "error", "{result}");
    let summary = result["summary"].as_str().unwrap();
    assert!(summary.contains("`sub`"), "{summary}");
}

/// The only blocking result of this run belongs to no planned check, so
/// stderr would show nothing but passes without a line of its own for it.
#[test]
fn a_changed_tree_is_the_last_outcome_on_stderr() {
    let f = repo_command_fixture("echo rewritten > vibe-check.toml");
    for format in ["human", "github"] {
        let out = f.run(&["--no-cache", "--format", format]);
        f.repo.git(&["checkout", "--", "vibe-check.toml"]);
        assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
        let progress = stderr(&out);
        let lines: Vec<&str> = progress.lines().collect();
        assert_eq!(lines.len(), 3, "{progress}");
        assert!(
            lines[..2].iter().all(|line| line.starts_with("PASS  ")),
            "{progress}"
        );
        assert!(
            lines[2].starts_with("ERROR        vibe-check.tree  ")
                && lines[2].contains("`vibe-check.toml`"),
            "{progress}"
        );
    }
}

#[test]
fn a_repo_command_that_leaves_an_untracked_file_is_an_error() {
    let f = repo_command_fixture("echo x > clippy.toml");
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let tree = result_of(&out, "vibe-check.tree");
    assert_eq!(tree["outcome"], "error", "{tree}");
    let summary = tree["summary"].as_str().unwrap();
    assert!(summary.contains("`clippy.toml`"), "{summary}");
    assert!(
        tree["log"].as_str().unwrap().contains(
            "clippy.toml: changed while running repo.command.lines (or a builtin check \
                 in the same wave may have written it: repo.typos)\n"
        ),
        "{tree}"
    );
}

#[test]
fn an_untracked_file_present_before_the_run_is_not_blamed_on_a_repo_command() {
    let f = repo_command_fixture("exit 0");
    f.repo.write("notes/draft.md", "local work\n");
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert!(
        !stdout(&out).contains("vibe-check.tree"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn builtin_output_the_repository_does_not_ignore_is_not_a_tree_error() {
    // Cargo writes `target/` with no self-ignore; a repository without a
    // `.gitignore` entry for it still has an unchanged commit under test.
    let f = Fixture::new(TYPOS_ONLY);
    f.stubs.add(
        "typos",
        &format!("mkdir -p target/debug && echo x > target/debug/out.d\n{TYPOS_STUB}"),
    );
    let out = f.run(&["--format", "json"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert!(
        !stdout(&out).contains("vibe-check.tree"),
        "{}",
        stdout(&out)
    );
    assert!(f.repo.root().join("target/debug/out.d").exists());
    // The output is an input of the next run's key, so that run stores a
    // pass under the new key and the one after serves it: nothing blocks
    // caching.
    f.run(&["--format", "json"]);
    let again = f.run(&["--format", "json"]);
    assert_eq!(
        outcome_of(&again, "repo.typos"),
        "cached",
        "{}",
        stdout(&again)
    );
}

/// A freshness check whose command runs `bun`, as the Sunrise trial's did.
fn bun_freshness_fixture() -> Fixture {
    let config = format!(
        "{TYPOS_ONLY}[[repo.freshness]]\nname = \"i18n\"\ncommand = [\"bun\", \"run\", \"build.ts\"]\n"
    );
    Fixture::new(&config)
}

#[test]
fn a_freshness_command_whose_program_is_not_installed_errors() {
    let f = bun_freshness_fixture();
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, "repo.freshness.i18n");
    assert_eq!(result["outcome"], "error", "{result}");
    let summary = result["summary"].as_str().unwrap();
    assert!(summary.contains("`bun` was not found"), "{summary}");
}

#[test]
fn a_freshness_command_whose_toolchain_a_shim_cannot_start_errors_with_the_cause() {
    let f = bun_freshness_fixture();
    // What a mise shim prints when the tool it stands for is not installed.
    f.stubs.add(
        "bun",
        "echo 'mise ERROR \"bun\" couldn'\"'\"'t exec process: No such file or directory (os error 2)' >&2\n\
         echo 'mise ERROR Run with --verbose or MISE_VERBOSE=1 for more information' >&2\n\
         exit 1",
    );
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, "repo.freshness.i18n");
    assert_eq!(result["outcome"], "error", "{result}");
    let summary = result["summary"].as_str().unwrap();
    assert!(summary.contains("failed to provision"), "{summary}");
    assert!(summary.contains("couldn't exec process"), "{summary}");
    assert!(!summary.contains("--verbose"), "{summary}");
}

#[test]
fn installs_in_one_js_workspace_never_overlap() {
    // A workspace root and its member, each its own scope. The stub fails an
    // install that starts while another runs, as two installs into one
    // `node_modules` do. The pause only widens the window: serialized
    // installs pass however long it is.
    let config = format!(
        "{TYPOS_ONLY}[js]\ncheck = \"none\"\ntypecheck = \"none\"\ntest = \"none\"\n\
         [[js.scope]]\npath = \".\"\n[[js.scope]]\npath = \"web\"\n"
    );
    let mut f = Fixture::new(&config);
    f.repo.write(
        "package.json",
        "{\"name\": \"root\", \"workspaces\": [\"web\"]}\n",
    );
    f.repo.write("web/package.json", "{\"name\": \"web\"}\n");
    f.repo.commit("feat: a workspace");
    let busy = f.stubs.dir().join("installing");
    f.stubs.add(
        "bun",
        &format!(
            "[ \"$1\" = install ] || {{ echo 1.0.0; exit 0; }}\n\
             mkdir '{busy}' || exit 1\n\
             sleep 0.3\n\
             rmdir '{busy}'"
        ),
    );
    let out = f.run(&["--no-cache", "--format", "json", "--jobs", "4"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "js.install"), "pass");
    assert_eq!(outcome_of(&out, "js.install@web"), "pass");
}

/// `js.typecheck` alone, under bun, whose install provides a tsc that
/// records that it ran and prints tsc's answer to a run with no project:
/// its help, and exit 1. `extra` is appended to the config.
fn typecheck_fixture(extra: &str) -> Fixture {
    let config = format!("{TYPOS_ONLY}[js]\ncheck = \"none\"\ntest = \"none\"\n{extra}");
    let mut f = Fixture::new(&config);
    f.repo.write(
        "package.json",
        "{\"name\": \"a\", \"devDependencies\": {\"typescript\": \"5.9.3\"}}\n",
    );
    f.repo.write("src/a.ts", "export const a: number = 1;\n");
    f.repo.commit("feat: a package");
    let ran = f.stubs.dir().join("tsc-ran");
    f.stubs.add(
        "project-tsc",
        &format!(
            "[ \"$1\" = --version ] && {{ echo 'Version 5.9.3'; exit 0; }}\n\
             touch '{ran}'\n\
             if [ -f tsconfig.json ]; then\n\
             echo \"src/a.ts(1,14): error TS2322: Type 'string' is not assignable to type 'number'.\"\n\
             exit 2\n\
             fi\n\
             echo 'Version 5.9.3'\n\
             echo 'tsc: The TypeScript Compiler - Version 5.9.3'\n\
             echo 'COMMON COMMANDS'\n\
             exit 1"
        ),
    );
    f.stubs.add(
        "bun",
        "case \"$1\" in\n\
         --version) echo 1.0.0 ;;\n\
         install) mkdir -p node_modules/.bin && cp \"$(command -v project-tsc)\" node_modules/.bin/tsc ;;\n\
         --no-install) shift; exec \"$@\" ;;\n\
         *) exit 64 ;;\n\
         esac",
    );
    f
}

#[test]
fn typecheck_without_a_tsconfig_errors_naming_it_and_never_runs_tsc() {
    let f = typecheck_fixture("");
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, "js.typecheck");
    assert_eq!(result["outcome"], "error", "{result}");
    let summary = result["summary"].as_str().unwrap();
    assert!(summary.contains("no `tsconfig.json`"), "{summary}");
    assert!(
        result["findings"].as_array().is_none_or(Vec::is_empty),
        "{result}"
    );
    assert!(
        !stdout(&out).contains("TypeScript Compiler"),
        "{}",
        stdout(&out)
    );
    assert!(!f.stubs.dir().join("tsc-ran").exists(), "tsc ran");
}

#[test]
fn typecheck_with_a_tsconfig_runs_tsc_and_reports_its_findings() {
    let mut f = typecheck_fixture("");
    f.repo.write("tsconfig.json", "{}\n");
    f.repo.commit("build: tsconfig");
    let out = f.run(&["--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, "js.typecheck");
    assert_eq!(result["outcome"], "fail", "{result}");
    assert_eq!(result["findings"][0]["rule"], "TS2322", "{result}");
    assert!(f.stubs.dir().join("tsc-ran").exists(), "tsc did not run");
}

#[test]
fn a_baseline_whose_merge_base_lacks_the_tsconfig_is_unavailable_and_the_head_blocks() {
    let mut f = typecheck_fixture("[baseline]\n\"js.typecheck\" = true\n");
    f.repo.branch("feature");
    f.repo.write("tsconfig.json", "{}\n");
    f.repo.commit("build: tsconfig");
    let out = f.run(&["--base", "master", "--no-cache", "--format", "json"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, "js.typecheck");
    assert_eq!(result["outcome"], "error", "{result}");
    let summary = result["summary"].as_str().unwrap();
    assert!(summary.contains("baseline unavailable"), "{summary}");
    assert!(summary.contains("no `tsconfig.json`"), "{summary}");
    assert_eq!(result["findings"][0]["rule"], "TS2322", "{result}");
    assert_eq!(result["findings"][0]["pre_existing"], false, "{result}");
}

#[test]
fn a_failure_is_never_cached() {
    let f = Fixture::new(TYPOS_ONLY);
    f.repo.write("b.txt", "teh\n");
    for _ in 0..2 {
        let out = f.run(&["--format", "json"]);
        assert_eq!(outcome_of(&out, "repo.typos"), "fail");
    }
}

#[test]
fn weakening_the_config_against_the_merge_base_is_surfaced() {
    let mut f = Fixture::new(TYPOS_ONLY);
    f.repo.branch("feature");
    f.repo.write(
        "vibe-check.toml",
        format!(
            "{TYPOS_ONLY}[[waive]]\ncheck = \"repo.typos\"\nreason = \"later\"\nuntil = 2030-01-01\n"
        ),
    );
    f.repo.commit("chore: waive typos");
    let out = f.run(&["--base", "master", "--no-cache", "--format", "github"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("waiver-added"), "{}", stdout(&out));
    assert!(stdout(&out).contains("::warning title=vibe-check configuration weakened::"));
}

/// Rust, one command with a `trigger` and one without, and a stub for every
/// program a run could start, each appending its name to a file.
fn changed_fixture() -> Fixture {
    let config = TYPOS_ONLY.replace("commits = \"none\"", "commits = \"conventional\"")
        + "[[repo.command]]\nname = \"any\"\ncommand = [\"gate\"]\n\
           [[repo.command]]\nname = \"spec\"\ncommand = [\"gate\"]\n\
           trigger = [\"docs/requirements.md\"]\n\
           [rust]\ntest = \"cargo\"\ndeny = false\nadvisories = false\n";
    let mut f = Fixture::new(&config);
    let log = f.repo.root().join(".git/spawned");
    for name in ["cargo", "rustup", "typos", "convco", "gate", "mise"] {
        f.stubs.add(
            name,
            &format!("echo {name} >> '{log}'\necho \"{name}-stub 1.0\""),
        );
    }
    f.repo.write(
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    );
    f.repo
        .write("rust-toolchain.toml", "[toolchain]\nchannel = \"stable\"\n");
    f.repo.write("src/lib.rs", "pub fn f() {}\n");
    f.repo.write("README.md", "a\n");
    f.repo.write("docs/requirements.md", "a\n");
    f.repo.commit("feat: a crate");
    f
}

/// Every check of [`changed_fixture`], as `run --changed` left it: whether it
/// ran, asserting that each it did not run says why.
fn ran_changed(f: &Fixture, args: &[&str]) -> std::collections::BTreeMap<String, bool> {
    let mut all = vec!["--changed", "--no-cache", "--format", "json"];
    all.extend_from_slice(args);
    let out = f.run(&all);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let results = report["results"].as_array().unwrap();
    results
        .iter()
        .map(|r| {
            let skipped = r["outcome"] == "skipped";
            let summary = r["summary"].as_str().unwrap();
            assert_eq!(summary.contains("untouched by this change"), skipped, "{r}");
            (r["id"].as_str().unwrap().to_owned(), !skipped)
        })
        .collect()
}

#[test]
fn changed_runs_only_the_checks_a_staged_edit_touches() {
    let f = changed_fixture();
    let ran = |path: &str| -> Vec<String> {
        f.repo.write(path, "b\n");
        f.repo.git(&["add", path]);
        let ran = ran_changed(&f, &[]);
        f.repo.git(&["reset", "--quiet", "--hard"]);
        ran.into_iter()
            .filter_map(|(id, ran)| ran.then_some(id))
            .collect()
    };
    assert_eq!(ran("README.md"), ["repo.command.any", "repo.typos"]);
    assert_eq!(
        ran("docs/requirements.md"),
        ["repo.command.any", "repo.command.spec", "repo.typos"]
    );
    assert_eq!(
        ran("src/lib.rs"),
        [
            "repo.command.any",
            "repo.typos",
            "rust.clippy",
            "rust.docs",
            "rust.fmt",
            "rust.test"
        ]
    );
}

#[test]
fn changed_runs_the_checks_that_find_their_own_files_when_a_submodule_changes() {
    let mut f = finding_fixture();
    let found = ["go.fmt", "repo.actionlint", "repo.zizmor"];
    let ran = |f: &Fixture, args: &[&str]| -> Vec<String> {
        let ran = ran_changed(f, args).into_iter();
        ran.filter_map(|(id, ran)| ran.then_some(id)).collect()
    };
    let none: [&str; 0] = [];
    assert_eq!(ran(&f, &[]), none);
    f.repo.write("sub/action.yml", "name: b\n");
    assert_eq!(ran(&f, &[]), found, "a tracked file");
    f.repo.git(&["-C", "sub", "reset", "--quiet", "--hard"]);
    f.repo.write("sub/new.yml", "name: b\n");
    assert_eq!(ran(&f, &[]), found, "an untracked file");
    f.repo.remove("sub/new.yml");

    // Neither is a submodule, though the tools read both.
    f.repo.write("other/action.yml", "name: a\n");
    f.repo.commit("chore: another action");
    std::os::unix::fs::symlink("other", f.repo.root().join("link")).unwrap();
    assert_eq!(ran(&f, &[]), found, "a link to a directory");
    f.repo.remove("link");
    std::os::unix::fs::symlink("notes.txt", f.repo.root().join("link")).unwrap();
    assert_eq!(ran(&f, &[]), none, "a link to a file");
    f.repo.remove("link");
    f.repo.git(&["init", "--quiet", "nested"]);
    f.repo.write("nested/action.yml", "name: a\n");
    assert_eq!(ran(&f, &[]), found, "a repository of its own");
    std::fs::remove_dir_all(f.repo.root().join("nested")).unwrap();

    let range = ["--range", "HEAD~1..HEAD"];
    let ignore = ["config", "-f", ".gitmodules", "submodule.sub.ignore", "all"];
    f.repo.git(&ignore);
    f.repo.commit("chore: ignore the submodule");
    assert_eq!(ran(&f, &range), none, "no change in the submodule");
    f.repo.git(&[
        "-C",
        "sub",
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "--quiet",
        "--no-gpg-sign",
        "--allow-empty",
        "--message=chore: empty",
    ]);
    assert_eq!(ran(&f, &[]), found, "a bump");
    f.repo.git(&["add", "--force", "sub"]);
    f.repo.commit_staged("chore: bump the submodule");
    assert_eq!(ran(&f, &range), found, "a committed bump");

    f.repo.git(&["rm", "--quiet", "sub"]);
    assert_eq!(ran(&f, &[]), found, "a removed submodule");
    f.repo.commit("chore: remove the submodule");
    assert_eq!(ran(&f, &range), found, "a committed removal");
}

#[test]
fn changed_with_nothing_touched_starts_no_tool() {
    let f = changed_fixture();
    let log = f.repo.root().join(".git/spawned");
    let ran = ran_changed(&f, &[]);
    assert!(ran.len() > 6 && ran.values().all(|ran| !ran), "{ran:?}");
    assert!(!log.exists(), "{}", std::fs::read_to_string(&log).unwrap());
    // Through mise too, which `mise env` or an install would start.
    f.repo.write("README.md", "b\n");
    let args = [
        "--changed",
        "--no-cache",
        "--check",
        "rust",
        "--tools",
        "mise",
    ];
    let out = f.sub(&[&["run"][..], &args].concat());
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert!(!log.exists(), "{}", std::fs::read_to_string(&log).unwrap());
    // The stubs do record what a full run starts.
    f.run(&["--no-cache"]);
    assert!(std::fs::read_to_string(&log).unwrap().contains("cargo"));
}

#[test]
fn changed_is_refused_in_ci() {
    let f = Fixture::new(TYPOS_ONLY);
    let out = f.run_ci(&["--changed"]);
    assert_eq!(code(&out), 2, "{}{}", stdout(&out), stderr(&out));
    assert!(stderr(&out).contains("--changed"), "{}", stderr(&out));
}

#[test]
fn a_check_needing_a_base_errors_in_ci_and_skips_locally_without_one() {
    let config = TYPOS_ONLY.replace("commits = \"none\"", "commits = \"conventional\"");
    let f = Fixture::new(&config);
    f.stubs.add("convco", "echo convco-stub; exit 0");
    let local = f.run(&["--no-cache", "--format", "json", "--check", "repo.commits"]);
    assert_eq!(code(&local), 0, "{}", stderr(&local));
    assert_eq!(outcome_of(&local, "repo.commits"), "skipped");
    let ci = f.run_ci(&["--no-cache", "--format", "json", "--check", "repo.commits"]);
    assert_eq!(code(&ci), 1, "{}", stderr(&ci));
    assert_eq!(outcome_of(&ci, "repo.commits"), "error");
}

#[test]
fn the_commit_range_reaches_the_tool() {
    let config = TYPOS_ONLY.replace("commits = \"none\"", "commits = \"conventional\"");
    let mut f = Fixture::new(&config);
    let base = f.repo.rev_parse("HEAD");
    f.stubs.add(
        "convco",
        "if [ \"$1\" = \"--version\" ]; then echo convco-stub; exit 0; fi\nprintf '%s\\n' \"$*\" >&2; exit 1",
    );
    f.repo.branch("feature");
    f.repo.write("c.txt", "x\n");
    let head = f.repo.commit("not conventional");
    let out = f.run(&["--base", "master", "--no-cache", "--check", "repo.commits"]);
    assert_eq!(code(&out), 1);
    assert!(
        stdout(&out).contains(&format!(
            "check --ignore-message-pattern {} {base}..{head}",
            vibe_check_core::catalogue::GIT_REVERT_PATTERN
        )),
        "{}",
        stdout(&out)
    );
}

/// A convco stand-in for one message on stdin: the scope must match the
/// `scopeRegex` of the `.convco` in the directory it runs in, as convco reads
/// it, and otherwise be plain letters.
const CONVCO_STDIN: &str = r#"for last; do :; done
[ "$1 $last" = "check --from-stdin" ] || { echo "unexpected: $*" >&2; exit 2; }
IFS= read -r subject
scope=$(sed -n 's/^scopeRegex: //p' .convco 2>/dev/null)
if echo "$subject" | grep -Eq "^[a-z]+(\((${scope:-[a-z]+})\))?: ."; then exit 0; fi
echo "FAIL  -  not conventional  $subject"; exit 1"#;

/// `vibe-check commit-msg` on a file holding `message`.
fn commit_msg(f: &Fixture, message: &str) -> (i32, String) {
    let file = f.repo.root().join(".git/COMMIT_EDITMSG");
    std::fs::write(&file, message).unwrap();
    let out = f.sub(&["commit-msg", file.as_str(), "--tools", "path"]);
    (code(&out), format!("{}{}", stdout(&out), stderr(&out)))
}

#[test]
fn commit_msg_applies_the_repositorys_convention_to_one_message() {
    let config = TYPOS_ONLY.replace("commits = \"none\"", "commits = \"conventional\"");
    let f = Fixture::new(&config);
    f.stubs.add("convco", CONVCO_STDIN);
    assert_eq!(commit_msg(&f, "feat(a,b): x\n").0, 1);
    f.repo.write(".convco", "scopeRegex: [a-z,]+\n");
    assert_eq!(commit_msg(&f, "feat(a,b): x\n"), (0, String::new()));
    assert_eq!(
        commit_msg(&f, "# a comment\n\nfeat(a,b): x\n# another\n").0,
        0
    );
    let (bad, text) = commit_msg(&f, "bad message\n# a comment\n");
    assert_eq!(bad, 1, "{text}");
    assert!(text.contains("`bad message`: not conventional"), "{text}");
    let (empty, text) = commit_msg(&f, "# feat: only a comment\n");
    assert_eq!(empty, 1, "{text}");
    assert!(text.contains("empty"), "{text}");

    // Exempt from `repo.commits`, so exempt here, and said so.
    let hash = "0123456789abcdef0123456789abcdef01234567";
    let revert = format!("Revert \"feat: x\"\n\nThis reverts commit {hash}.\n\n# c\n");
    let (exempt, text) = commit_msg(&f, &revert);
    assert_eq!(exempt, 0, "{text}");
    assert!(text.contains("revert template"), "{text}");
    std::fs::write(f.repo.root().join(".git/MERGE_HEAD"), hash).unwrap();
    let (merging, text) = commit_msg(&f, "Merge branch 'x'\n");
    assert_eq!(merging, 0, "{text}");
    assert!(text.contains("a merge is in progress"), "{text}");
}

/// The `mise` stub models `mise exec` for vibe-check's own convco pin: it runs
/// the command with a variable of its own, as mise does for the repository's
/// `[env]`, and refuses anything else.
#[test]
fn commit_msg_runs_the_pinned_convco_through_mise_with_the_passed_variables() {
    let config = TYPOS_ONLY.replace("commits = \"none\"", "commits = \"conventional\"");
    let f = Fixture::new(&format!("{config}[env]\npass = [\"FFMPEG_DIR\"]\n"));
    f.repo.write("mise.toml", "[env]\nFROM_MISE = \"yes\"\n");
    f.stubs.add(
        "mise",
        "case \"$1 $2 $3\" in\n\
         'exec github:convco/convco@'*' --') shift 3; FROM_MISE=yes exec \"$@\" ;;\n\
         esac\necho \"unexpected: $*\" >&2; exit 2",
    );
    f.stubs.add(
        "convco",
        &format!(
            "[ \"$FROM_MISE $FFMPEG_DIR $NOT_PASSED\" = 'yes /opt/ffmpeg ' ] || \
             {{ echo \"env: $FROM_MISE $FFMPEG_DIR $NOT_PASSED\" >&2; exit 2; }}\n{CONVCO_STDIN}"
        ),
    );
    let file = f.repo.root().join(".git/COMMIT_EDITMSG");
    for (message, expected, says) in [
        ("feat: x\n", 0, ""),
        ("bad message\n", 1, "FAIL repo.commits\n"),
    ] {
        std::fs::write(&file, message).unwrap();
        let out = f.sub_with(
            &["commit-msg", file.as_str(), "--tools", "mise"],
            &[("FFMPEG_DIR", "/opt/ffmpeg"), ("NOT_PASSED", "x")],
        );
        assert_eq!(code(&out), expected, "{}{}", stdout(&out), stderr(&out));
        assert!(stdout(&out).starts_with(says), "{}", stdout(&out));
    }
}

#[test]
fn commit_msg_that_cannot_judge_the_message_never_passes_it() {
    let config = TYPOS_ONLY.replace("commits = \"none\"", "commits = \"conventional\"");
    let f = Fixture::new(&config);
    let (missing, text) = commit_msg(&f, "feat: x\n");
    assert_eq!(missing, 1, "{text}");
    assert!(text.contains("ERROR") && text.contains("convco"), "{text}");
    f.stubs
        .add("convco", "echo 'cannot read .convco' >&2; exit 1");
    let (broken, text) = commit_msg(&f, "feat: x\n");
    assert_eq!(broken, 1, "{text}");
    assert!(
        text.contains("ERROR") && text.contains("cannot read .convco"),
        "{text}"
    );
    let out = f.sub(&["commit-msg", "no-such-file"]);
    assert_eq!(code(&out), 2, "{}", stderr(&out));
    f.stubs.add("convco", "exit 0");
    let (unread, text) = commit_msg(&f, "bad message\n");
    assert_eq!(unread, 1, "{text}");
    assert!(
        text.contains("ERROR") && text.contains("without reading"),
        "{text}"
    );
    f.stubs.add("convco", "cat >/dev/null");
    let file = f.repo.root().join(".git/COMMIT_EDITMSG");
    std::fs::write(&file, b"feat: caf\xe9\n").unwrap();
    let out = f.sub(&["commit-msg", file.as_str(), "--tools", "path"]);
    assert_eq!(code(&out), 1, "{}", stderr(&out));
    assert!(stdout(&out).contains("not UTF-8"), "{}", stdout(&out));

    let off = Fixture::new(TYPOS_ONLY);
    let (off, text) = commit_msg(&off, "anything\n");
    assert_eq!(off, 0, "{text}");
    assert!(text.contains("`repo.commits` is off"), "{text}");
}

#[test]
fn a_range_checks_exactly_its_own_commits() {
    let config = TYPOS_ONLY.replace("commits = \"none\"", "commits = \"conventional\"");
    let mut f = Fixture::new(&config);
    // Reads the range it is given, as convco does, and lists its commits.
    f.stubs.add(
        "convco",
        "if [ \"$1\" = \"--version\" ]; then echo convco-stub; exit 0; fi\n\
         for range; do :; done\n\
         git log --format='FAIL  %h  bad  %s' \"$range\"; exit 1",
    );
    f.repo.branch("feature");
    f.repo.write("c.txt", "x\n");
    let pushed = f.repo.commit("already pushed");
    f.repo.write("c.txt", "y\n");
    f.repo.commit("first new");
    f.repo.write("c.txt", "z\n");
    let head = f.repo.commit("second new");
    let args = ["--no-cache", "--format", "json", "--check", "repo.commits"];
    let messages = |more: &[&str]| -> Vec<String> {
        let out = f.run(&[&args[..], more].concat());
        assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
        let result = result_of(&out, "repo.commits");
        let findings = result["findings"].as_array().unwrap();
        let text = |f: &serde_json::Value| f["message"].as_str().unwrap().to_owned();
        findings.iter().map(text).collect()
    };
    let range = format!("{pushed}..{head}");
    let new = ["`second new`: bad", "`first new`: bad"];
    assert_eq!(messages(&["--range", &range]), new);
    assert_eq!(messages(&["--range", &range, "--changed"]), new);
    assert_eq!(messages(&["--base", "master"]).len(), 3);

    // The checks would run on `HEAD`, not on what the range ends at.
    let out = f.run(&["--range", &format!("master..{pushed}")]);
    assert_eq!(code(&out), 2, "{}{}", stdout(&out), stderr(&out));
    assert!(stderr(&out).contains("not `HEAD`"), "{}", stderr(&out));
}

#[test]
fn each_revert_commit_exempt_from_conventional_commits_is_listed() {
    let config = TYPOS_ONLY.replace("commits = \"none\"", "commits = \"conventional\"");
    let mut f = Fixture::new(&config);
    f.stubs.add("convco", "echo convco-stub; exit 0");
    f.repo.branch("feature");
    f.repo.write("c.txt", "x\n");
    let added = f.repo.commit("feat: add c");
    f.repo.git(&["revert", "--no-edit", &added]);
    let reverted = f.repo.rev_parse("HEAD");
    f.repo.write("d.txt", "x\n");
    let hand = f.repo.commit("Revert \"feat: add c\"\n\nanything else");
    let out = f.run(&["--base", "master", "--no-cache", "--check", "repo.commits"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let text = stdout(&out);
    assert!(
        text.contains(&format!(
            "`repo.commits` exempts {reverted} `Revert \"feat: add c\"`"
        )),
        "{text}"
    );
    assert!(!text.contains(&format!("exempts {hand}")), "{text}");
    assert!(!text.contains(&format!("exempts {added}")), "{text}");
}

/// A commit whose message is stored as-is: `git commit -m` would strip it.
fn commit_verbatim(f: &Fixture, config: &[&str], message: &str) -> String {
    let mut args: Vec<&str> = config.iter().flat_map(|c| ["-c", c]).collect();
    args.extend([
        "commit",
        "--quiet",
        "--allow-empty",
        "--no-gpg-sign",
        "--cleanup=verbatim",
        "-m",
        message,
    ]);
    f.repo.git(&args);
    f.repo.rev_parse("HEAD")
}

#[test]
fn a_revert_with_leading_newlines_is_listed_as_convco_reads_it() {
    // libgit2 drops a message's leading newlines, so convco skips this one.
    let config = TYPOS_ONLY.replace("commits = \"none\"", "commits = \"conventional\"");
    let f = Fixture::new(&config);
    f.stubs.add("convco", "echo convco-stub; exit 0");
    f.repo.branch("feature");
    let hash = "0123456789abcdef0123456789abcdef01234567";
    let subject = format!("Revert \"{}`x\"", "a".repeat(80));
    let sha = commit_verbatim(
        &f,
        &[],
        &format!("\n\n{subject}\n\nThis reverts commit {hash}.\n"),
    );
    let out = f.run(&["--base", "master", "--no-cache", "--check", "repo.commits"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let shown = vibe_check_core::report::inline_untrusted(&subject, 72);
    assert!(shown.ends_with('…'), "{shown}");
    assert!(
        stdout(&out).contains(&format!("`repo.commits` exempts {sha} `{shown}`")),
        "{}",
        stdout(&out)
    );
}

#[test]
fn a_commit_that_declares_an_encoding_blocks_the_commit_check() {
    let config = TYPOS_ONLY.replace("commits = \"none\"", "commits = \"conventional\"");
    let f = Fixture::new(&config);
    f.stubs.add("convco", "echo convco-stub; exit 0");
    f.repo.branch("feature");
    let sha = commit_verbatim(&f, &["i18n.commitEncoding=ISO-8859-1"], "feat: x\n");
    let out = f.run(&["--base", "master", "--no-cache", "--check", "repo.commits"]);
    assert_eq!(code(&out), 1, "{}", stdout(&out));
    let text = stdout(&out);
    assert!(text.contains("error"), "{text}");
    assert!(
        text.contains(&format!("commit {sha} declares `encoding ISO-8859-1`")),
        "{text}"
    );
    assert!(!text.contains("convco-stub"), "{text}");
}

#[test]
fn a_revert_followed_by_a_nul_blocks_the_commit_check() {
    // libgit2 ends a message at its first NUL, so convco skips this commit as
    // a revert while the bytes after the NUL go unread: it must not pass.
    let config = TYPOS_ONLY.replace("commits = \"none\"", "commits = \"conventional\"");
    let f = Fixture::new(&config);
    f.stubs.add("convco", "echo convco-stub; exit 0");
    f.repo.branch("feature");
    let tree = f.repo.rev_parse("HEAD^{tree}");
    let parent = f.repo.rev_parse("HEAD");
    let who = "A <a@example.com> 1700000000 +0000";
    let object = format!(
        "tree {tree}\nparent {parent}\nauthor {who}\ncommitter {who}\n\n\
         Revert \"feat: x\"\n\nThis reverts commit {parent}.\n\0anything\n"
    );
    let file = f.repo.root().join(".git").join("nul-commit");
    std::fs::write(&file, object).unwrap();
    let sha = f
        .repo
        .git(&[
            "hash-object",
            "--literally",
            "-t",
            "commit",
            "-w",
            file.as_str(),
        ])
        .trim()
        .to_owned();
    f.repo.git(&["update-ref", "HEAD", &sha]);
    let out = f.run(&["--base", "master", "--no-cache", "--check", "repo.commits"]);
    assert_eq!(code(&out), 1, "{}", stdout(&out));
    let text = stdout(&out);
    assert!(
        text.contains(&format!("commit {sha}'s message contains a NUL byte")),
        "{text}"
    );
    assert!(!text.contains(&format!("exempts {sha}")), "{text}");
    assert!(!text.contains("convco-stub"), "{text}");
}

#[test]
fn a_panic_exits_one() {
    let f = Fixture::new(TYPOS_ONLY);
    let home = Utf8Path::from_path(f.home.path()).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_vibe-check"))
        .env_clear()
        .env("PATH", f.stubs.path())
        .env("HOME", home.as_str())
        .env("VIBE_CHECK_PANIC", "1")
        .current_dir(f.repo.root())
        .arg("plan")
        .output()
        .unwrap();
    assert_eq!(code(&out), 1, "{}", stderr(&out));
    assert!(
        stderr(&out).contains("nothing was checked"),
        "{}",
        stderr(&out)
    );
}

/// A `Cargo.lock` that does not match [`cargo_fixture`]'s manifest: it
/// records the package at a version the manifest no longer declares.
const STALE_LOCK: &str = "# This file is automatically @generated by Cargo.\n\
# It is not intended for manual editing.\n\
version = 4\n\
\n\
[[package]]\n\
name = \"fixture\"\n\
version = \"0.0.9\"\n";

/// A crate with no dependencies, with `lockfile` as its committed
/// `Cargo.lock`, and only `rust.test` (`cargo test`) of the Rust checks on.
fn cargo_fixture(lockfile: Option<&str>) -> Fixture {
    let config = format!(
        "{TYPOS_ONLY}[rust]\nfmt = false\nclippy = false\ntest = \"cargo\"\ndocs = false\n\
         deny = false\nadvisories = false\n"
    );
    let mut f = Fixture::new(&config);
    f.repo.write(
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    );
    f.repo.write("src/lib.rs", "pub fn f() {}\n");
    if let Some(lockfile) = lockfile {
        f.repo.write("Cargo.lock", lockfile);
    }
    f.repo.commit("feat: crate");
    f
}

/// Runs the fixture with the real cargo of the toolchain building these
/// tests, ahead of the stubs. Still offline: resolving a crate with no
/// dependencies reads no registry, and cargo's error comes before any build.
fn run_with_cargo(f: &Fixture) -> Output {
    let toolchain = Utf8Path::new(env!("CARGO")).parent().unwrap();
    let path = format!("{toolchain}:{}", f.stubs.path());
    f.run_with(
        &["--no-cache", "--format", "json"],
        &[("PATH", path.as_str()), ("CARGO_NET_OFFLINE", "true")],
    )
}

#[test]
fn a_stale_lockfile_fails_the_cargo_check_and_is_left_as_committed() {
    let f = cargo_fixture(Some(STALE_LOCK));
    let out = run_with_cargo(&f);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, "rust.test");
    assert_eq!(result["outcome"], "fail", "{result}");
    let log = result["log"].as_str().unwrap();
    assert!(log.contains("Cargo.lock"), "{log}");
    assert!(log.contains("--locked"), "{log}");
    let summary = result["summary"].as_str().unwrap();
    assert!(summary.contains("cargo update --workspace"), "{summary}");
    let lockfile = std::fs::read_to_string(f.repo.root().join("Cargo.lock")).unwrap();
    assert_eq!(lockfile, STALE_LOCK);
}

#[test]
fn a_missing_lockfile_fails_the_cargo_check_and_none_is_written() {
    let f = cargo_fixture(None);
    let out = run_with_cargo(&f);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, "rust.test");
    assert_eq!(result["outcome"], "fail", "{result}");
    let log = result["log"].as_str().unwrap();
    assert!(log.contains("Cargo.lock"), "{log}");
    let summary = result["summary"].as_str().unwrap();
    assert!(summary.contains("commit Cargo.lock"), "{summary}");
    assert!(!f.repo.root().join("Cargo.lock").exists());
}

/// The key under test, as its line in `[rust]`.
const DENY_WARNINGS: &str = "rustflags = [\"-D\", \"warnings\"]\n";

/// `rust.test` and `rust.msrv`, and a cargo command that logs the
/// `RUSTFLAGS` it saw to `flags.log` beside the stubs.
fn warning_config(rustflags: &str) -> String {
    format!(
        "{TYPOS_ONLY}[[repo.command]]\nname = \"lean\"\ncommand = [\"lean\"]\n\
         group = \"cargo\"\n[rust]\nfmt = false\nclippy = false\ntest = \"cargo\"\n\
         docs = false\ndeny = false\nadvisories = false\nmsrv = true\n{rustflags}"
    )
}

/// [`warning_config`] over a crate with an unused variable.
fn warning_fixture(rustflags: &str) -> Fixture {
    let mut f = Fixture::new(&warning_config(rustflags));
    f.repo.write(".gitignore", "target\n");
    f.repo.write(
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
         rust-version = \"1.70\"\n\n[workspace]\n",
    );
    f.repo
        .write("Cargo.lock", STALE_LOCK.replace("0.0.9", "0.1.0"));
    f.repo
        .write("src/lib.rs", "pub fn f() { let unused = 1; }\n");
    f.repo.commit("feat: a crate that warns");
    // As cargo-hack does, but on the toolchain at hand.
    f.stubs.add(
        "cargo-hack",
        "shift\n[ \"$1\" = \"--version\" ] && echo 'cargo-hack 0.0.0-stub' && exit 0\n\
         [ \"$2\" = \"--rust-version\" ] || exit 64\nshift 2\nexec cargo check \"$@\"",
    );
    f.stubs.add(
        "lean",
        "echo \"[$RUSTFLAGS]\" >> \"$(dirname \"$0\")/flags.log\"",
    );
    f
}

/// Runs the fixture with the real cargo, and the result cache on.
fn run_cached_with_cargo(f: &Fixture, args: &[&str], rustflags: Option<&str>) -> Output {
    let toolchain = Utf8Path::new(env!("CARGO")).parent().unwrap();
    let path = format!("{toolchain}:{}", f.stubs.path());
    let mut env = vec![("PATH", path.as_str()), ("CARGO_NET_OFFLINE", "true")];
    env.extend(rustflags.map(|flags| ("RUSTFLAGS", flags)));
    f.run_with(&[args, &["--format", "json"]].concat(), &env)
}

/// The notices about `rust.rustflags` in the JSON report.
fn rustflags_notices(output: &Output) -> usize {
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let notices = report["notices"].as_array().unwrap();
    notices
        .iter()
        .filter(|n| n.as_str().unwrap().contains("`rust.rustflags`"))
        .count()
}

#[test]
fn configured_rustflags_fail_a_warning_that_passes_without_them() {
    let without = warning_fixture("");
    let out = run_cached_with_cargo(&without, &[], None);
    for id in ["rust.test", "rust.msrv", "repo.command.lean"] {
        assert_eq!(outcome_of(&out, id), "pass", "{}", stdout(&out));
    }

    let with = warning_fixture(DENY_WARNINGS);
    let out = run_cached_with_cargo(&with, &[], None);
    for id in ["rust.test", "rust.msrv"] {
        let result = result_of(&out, id);
        assert_eq!(result["outcome"], "fail", "{result}");
        let log = result["log"].as_str().unwrap();
        assert!(log.contains("unused variable"), "{log}");
    }
    assert_eq!(rustflags_notices(&out), 0);
    let seen = |f: &Fixture| std::fs::read_to_string(f.stubs.dir().join("flags.log")).unwrap();
    assert_eq!(seen(&without), "[]\n");
    assert_eq!(seen(&with), "[-D warnings]\n");

    // The caller's flags do not rescue it.
    let out = run_cached_with_cargo(&with, &[], Some("-A unused"));
    assert_eq!(outcome_of(&out, "rust.test"), "fail", "{}", stdout(&out));
    assert_eq!(outcome_of(&out, "rust.msrv"), "fail", "{}", stdout(&out));
    assert_eq!(rustflags_notices(&out), 1);
}

#[test]
fn a_callers_rustflags_change_neither_the_verdict_nor_the_cache_key_beside_the_key() {
    let ids = ["rust.test", "rust.msrv", "repo.command.lean"];
    for (rustflags, second) in [(DENY_WARNINGS, "cached"), ("", "pass")] {
        let mut f = warning_fixture(rustflags);
        f.repo.write("src/lib.rs", "pub fn f() {}\n");
        f.repo.commit("fix: the warning");
        let out = run_cached_with_cargo(&f, &[], None);
        for id in ids {
            assert_eq!(outcome_of(&out, id), "pass", "{}", stdout(&out));
        }
        for (flags, notices) in [("-D warnings", 0), ("--cfg other", 1)] {
            let out = run_cached_with_cargo(&f, &[], Some(flags));
            for id in ids {
                assert_eq!(outcome_of(&out, id), second, "{flags}: {}", stdout(&out));
            }
            let expected = if rustflags.is_empty() { 0 } else { notices };
            assert_eq!(rustflags_notices(&out), expected, "{flags}");
        }
    }
}

#[test]
fn an_empty_rustflags_list_drops_the_callers_flags_and_says_so() {
    let caller = Some("-D warnings");
    let inherits = warning_fixture("");
    let out = run_cached_with_cargo(&inherits, &[], caller);
    for id in ["rust.test", "rust.msrv"] {
        assert_eq!(outcome_of(&out, id), "fail", "{}", stdout(&out));
    }
    assert_eq!(rustflags_notices(&out), 0);

    let empty = warning_fixture("rustflags = []\n");
    let out = run_cached_with_cargo(&empty, &[], caller);
    for id in ["rust.test", "rust.msrv", "repo.command.lean"] {
        assert_eq!(outcome_of(&out, id), "pass", "{}", stdout(&out));
    }
    assert_eq!(rustflags_notices(&out), 1);
    let said = stdout(&out);
    assert!(
        said.contains("`rust.rustflags` (no flags) replaced"),
        "{said}"
    );

    let seen = |f: &Fixture| std::fs::read_to_string(f.stubs.dir().join("flags.log")).unwrap();
    assert_eq!(seen(&inherits), "[-D warnings]\n");
    assert_eq!(seen(&empty), "[]\n");
}

#[test]
fn a_baseline_run_uses_the_heads_rustflags() {
    let baseline = "[baseline]\n\"rust.msrv\" = true\n";
    let mut f = warning_fixture("");
    f.repo.branch("feature");
    f.repo.write(
        "vibe-check.toml",
        format!("{}{baseline}", warning_config(DENY_WARNINGS)),
    );
    f.repo.commit("ci: deny warnings");
    let args = ["--base", "master", "--check", "rust.msrv"];
    let out = run_cached_with_cargo(&f, &args, None);
    // Without the flags the merge base would pass, and the finding be new.
    assert_eq!(
        outcome_of(&out, "rust.msrv"),
        "pre-existing",
        "{}",
        stdout(&out)
    );
}

/// `rust.test` with cargo and the default features, over a workspace member
/// `store` with a feature `fault` and one failing test behind it, and a leg
/// `x` of `package`, `feature` and `checks`.
fn leg_fixture(package: &str, feature: &str, checks: &str) -> Fixture {
    let mut f = Fixture::new(&format!(
        "{TYPOS_ONLY}[rust]\nfmt = false\ntest = \"cargo\"\nfeatures = \"default\"\n\
         docs = false\ndeny = false\nadvisories = false\n[[rust.leg]]\nname = \"x\"\n\
         packages = [\"{package}\"]\nfeatures = [\"{feature}\"]\nchecks = [{checks}]\n"
    ));
    f.repo.write(".gitignore", "target\n");
    f.repo.write(
        "Cargo.toml",
        "[workspace]\nresolver = \"2\"\nmembers = [\"store\"]\n",
    );
    f.repo.write(
        "store/Cargo.toml",
        "[package]\nname = \"store\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [features]\nfault = []\n",
    );
    f.repo.write(
        "Cargo.lock",
        STALE_LOCK
            .replace("0.0.9", "0.1.0")
            .replace("fixture", "store"),
    );
    f.repo.write(
        "store/src/lib.rs",
        "#[cfg(feature = \"fault\")]\npub fn f() { let unused = 1; }\n\
         #[test]\nfn holds() {}\n\
         #[cfg(feature = \"fault\")]\n#[test]\nfn survives() { panic!(\"torn write\") }\n",
    );
    f.repo.commit("feat: a store with a fault feature");
    f
}

#[test]
fn a_leg_fails_on_what_only_its_feature_compiles_and_the_whole_scope_passes() {
    let f = leg_fixture("store", "fault", "\"test\", \"clippy\"");
    let out = run_cached_with_cargo(&f, &[], None);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    for (id, expected) in [
        ("rust.test", "pass"),
        ("rust.clippy", "pass"),
        ("rust.test#x", "fail"),
        ("rust.clippy#x", "fail"),
    ] {
        assert_eq!(outcome_of(&out, id), expected, "{id}: {}", stdout(&out));
    }
    // The name in the finding and the cause in the log, as for `rust.test`.
    assert_eq!(messages(&out, "rust.test#x"), ["`survives` failed"]);
    let result = result_of(&out, "rust.test#x");
    assert!(
        result["log"].as_str().unwrap().contains("torn write"),
        "{result}"
    );
    let lints = messages(&out, "rust.clippy#x");
    assert!(lints.iter().any(|m| m.contains("unused")), "{lints:?}");

    // `--skip` takes the leg's id, and leaves the whole check alone.
    let skip = ["--skip", "rust.test#x", "--skip", "rust.clippy#x"];
    let out = run_cached_with_cargo(&f, &skip, None);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
}

#[test]
fn a_leg_without_default_features_and_a_bench_that_does_not_link_are_reported() {
    let mut f = leg_fixture("store", "fault", "\"test\", \"bench-build\"");
    let config = std::fs::read_to_string(f.repo.root().join("vibe-check.toml")).unwrap();
    f.repo.write(
        "vibe-check.toml",
        config.replace(
            "features = [\"fault\"]",
            "default-features = false\nfeatures = []",
        ),
    );
    f.repo.write(
        "store/Cargo.toml",
        "[package]\nname = \"store\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [features]\ndefault = [\"std\"]\nstd = []\n\n\
         [[bench]]\nname = \"scan\"\nharness = false\n",
    );
    f.repo.write(
        "store/src/lib.rs",
        "#[test]\nfn hosted() { if cfg!(not(feature = \"std\")) { panic!(\"bare\") } }\n",
    );
    f.repo.write(
        "store/benches/scan.rs",
        "extern \"C\" { fn in_no_library(); }\nfn main() { unsafe { in_no_library() } }\n",
    );
    f.repo.commit("feat: a bare leg");
    let out = run_cached_with_cargo(&f, &[], None);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    // With the default features the test passes, and clippy, which type-checks
    // the bench, does not link it.
    assert_eq!(outcome_of(&out, "rust.test"), "pass", "{}", stdout(&out));
    assert_eq!(outcome_of(&out, "rust.clippy"), "pass", "{}", stdout(&out));
    assert_eq!(messages(&out, "rust.test#x"), ["`hosted` failed"]);
    let result = result_of(&out, "rust.bench-build#x");
    assert_eq!(result["outcome"], "fail", "{result}");
    let finding = &result["findings"][0];
    assert_eq!(finding["path"], "store/benches/scan.rs", "{result}");
    let message = finding["message"].as_str().unwrap();
    assert!(message.starts_with("linking with"), "{result}");
}

#[test]
fn a_leg_naming_an_unknown_package_or_feature_is_a_usage_error() {
    for (package, feature, named) in [
        ("shop", "fault", "the package `shop`"),
        ("store", "chaos", "the feature `chaos`"),
    ] {
        let f = leg_fixture(package, feature, "\"test\"");
        // Whether or not the leg was selected.
        for args in [&[][..], &["--check", "repo.typos"]] {
            let out = f.run(args);
            assert_eq!(code(&out), 2, "{}{}", stdout(&out), stderr(&out));
            assert!(stderr(&out).contains(named), "{}", stderr(&out));
        }
    }

    // A manifest that cannot be read does not say, and does not pass.
    let f = leg_fixture("store", "fault", "\"test\"");
    std::fs::write(f.repo.root().join("store/Cargo.toml"), "[package").unwrap();
    let out = f.run(&["--check", "repo.typos"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert!(
        stderr(&out).contains("store/Cargo.toml"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn a_leg_whose_features_cargo_would_not_turn_on_is_a_usage_error() {
    let mut f = leg_fixture("store", "fault", "\"test\"");
    let root = |edition: &str| {
        format!(
            "[package]\nname = \"root\"\nversion = \"0.1.0\"\nedition = \"{edition}\"\n\n\
             [features]\nfault = []\n\n[workspace]\nmembers = [\"store\"]\n"
        )
    };
    f.repo.write("src/lib.rs", "");
    f.repo.write(
        "Cargo.lock",
        STALE_LOCK
            .replace("0.0.9", "0.1.0")
            .replace("fixture", "root")
            + "\n[[package]]\nname = \"store\"\nversion = \"0.1.0\"\n",
    );
    // Resolver 1: `-p store --features fault` turns on the root's `fault` and
    // passes over the failing test.
    f.repo.write("Cargo.toml", root("2018"));
    f.repo.commit("feat: a root package");
    let out = run_cached_with_cargo(&f, &["--check", "rust.test#x"], None);
    assert_eq!(code(&out), 2, "{}{}", stdout(&out), stderr(&out));
    assert!(stderr(&out).contains("resolver 1"), "{}", stderr(&out));

    // Resolver 2, from the edition: the leg reaches the test.
    f.repo.write("Cargo.toml", root("2021"));
    f.repo.commit("feat: a newer edition");
    let out = run_cached_with_cargo(&f, &["--check", "rust.test#x"], None);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(messages(&out, "rust.test#x"), ["`survives` failed"]);
}

/// `rust.test` with nextest over a workspace of `members`, each a name and
/// its source file, and a leg `x` over the first. The tests run on the real
/// cargo, but `cargo nextest` is a stub that passes.
fn nextest_fixture(members: &[(&str, &str, &str)]) -> Fixture {
    let first = members[0].0;
    let mut f = Fixture::new(&format!(
        "{TYPOS_ONLY}[rust]\nfmt = false\nclippy = false\ntest = \"nextest\"\ndocs = false\n\
         features = \"default\"\ndeny = false\nadvisories = false\n[[rust.leg]]\n\
         name = \"x\"\npackages = [\"{first}\"]\nfeatures = [\"f\"]\nchecks = [\"test\"]\n"
    ));
    f.repo.write(".gitignore", "target\n");
    let names: Vec<&str> = members.iter().map(|(name, ..)| *name).collect();
    f.repo.write(
        "Cargo.toml",
        format!("[workspace]\nresolver = \"2\"\nmembers = {names:?}\n"),
    );
    let mut lock = "version = 3\n".to_owned();
    for (name, file, source) in members {
        f.repo.write(
            format!("{name}/Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
                 [features]\nf = []\n"
            ),
        );
        f.repo.write(format!("{name}/src/{file}"), *source);
        lock += &format!("\n[[package]]\nname = \"{name}\"\nversion = \"0.1.0\"\n");
    }
    f.repo.write("Cargo.lock", lock);
    f.repo.commit("feat: a workspace");
    f.stubs.add("cargo-nextest", "echo 'cargo-nextest 1.0'");
    f
}

/// A library whose one doctest fails.
const BAD_DOCTEST: &str = "/// ```\n/// panic!(\"stale example\");\n/// ```\npub fn f() {}\n";

#[test]
fn nextest_passes_without_a_library_and_a_doctest_still_blocks_with_one() {
    let bin = ("a", "main.rs", "fn main() {}\n");
    let run = |f: &Fixture| run_cached_with_cargo(f, &["--no-cache"], None);

    let out = run(&nextest_fixture(&[bin, ("b", "main.rs", "fn main() {}\n")]));
    for id in ["rust.test", "rust.test#x"] {
        assert_eq!(outcome_of(&out, id), "pass", "{id}: {}", stdout(&out));
        // The plan names the doctest step, so the result says it did not run.
        let summary = result_of(&out, id)["summary"].to_string();
        assert!(summary.contains("--doc"), "{id}: {summary}");
        assert!(summary.contains("left out"), "{id}: {summary}");
    }

    // A library without a failing doctest passes with the step run.
    let out = run(&nextest_fixture(&[("a", "lib.rs", "pub fn f() {}\n")]));
    assert_eq!(result_of(&out, "rust.test")["summary"], "passed");

    // One library among the members: its doctests run for the workspace, and
    // not for the leg, which does not name it.
    let mixed = nextest_fixture(&[bin, ("b", "lib.rs", BAD_DOCTEST)]);
    let out = run(&mixed);
    assert_eq!(outcome_of(&out, "rust.test"), "fail", "{}", stdout(&out));
    assert!(
        messages(&out, "rust.test")[0].contains("doctest"),
        "{}",
        stdout(&out)
    );
    assert_eq!(outcome_of(&out, "rust.test#x"), "pass", "{}", stdout(&out));

    // A leg over a library runs its doctests.
    let out = run(&nextest_fixture(&[("a", "lib.rs", BAD_DOCTEST)]));
    assert_eq!(outcome_of(&out, "rust.test#x"), "fail", "{}", stdout(&out));

    // The tests of a workspace without a library still decide.
    let failing = nextest_fixture(&[bin]);
    failing.stubs.add(
        "cargo-nextest",
        "[ \"$2\" = run ] && exit 100\necho 'cargo-nextest 1.0'",
    );
    let out = run(&failing);
    assert_eq!(outcome_of(&out, "rust.test"), "fail", "{}", stdout(&out));
}

#[test]
fn a_library_no_manifest_lists_as_a_member_keeps_its_doctests() {
    // Cargo adds a path dependency under the root to the workspace by itself.
    let mut f = nextest_fixture(&[("a", "main.rs", "fn main() {}\n")]);
    let manifest = std::fs::read_to_string(f.repo.root().join("a/Cargo.toml")).unwrap();
    f.repo.write(
        "a/Cargo.toml",
        format!("{manifest}\n[dependencies]\nb = {{ path = \"../b\" }}\n"),
    );
    f.repo.write(
        "b/Cargo.toml",
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    f.repo.write("b/src/lib.rs", BAD_DOCTEST);
    f.repo.write(
        "Cargo.lock",
        "version = 3\n\n[[package]]\nname = \"a\"\nversion = \"0.1.0\"\ndependencies = [\n \
         \"b\",\n]\n\n[[package]]\nname = \"b\"\nversion = \"0.1.0\"\n",
    );
    f.repo.commit("feat: a library");
    let out = run_cached_with_cargo(&f, &["--no-cache"], None);
    assert_eq!(outcome_of(&out, "rust.test"), "fail", "{}", stdout(&out));
    assert!(
        messages(&out, "rust.test")[0].contains("doctest"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn doctests_run_where_cargo_does_not_say_whether_there_is_a_library() {
    let f = stub_suite_fixture("test = \"nextest\"\n");
    // The stub's `cargo metadata` fails, and so does its `cargo test`.
    suite(&f, "[ \"$1\" = test ] && exit 101; exit 0");
    let out = run_in_temp(&f, &["--no-cache"]);
    assert_eq!(outcome_of(&out, "rust.test"), "fail", "{}", stdout(&out));
    let summary = result_of(&out, "rust.test")["summary"].to_string();
    assert!(summary.contains("--doc"), "{summary}");
}

/// A Rust crate whose `cargo` is a stub: every step logs its `$TMPDIR`,
/// `$TMP` and `$TEMP` to `temps` beside the stubs, then runs [`suite`]'s
/// script. `keys` are lines of `[rust]`; only the checks they turn on run.
fn stub_suite_fixture(keys: &str) -> Fixture {
    let mut f = Fixture::new(&format!(
        "{TYPOS_ONLY}[rust]\nfmt = false\nclippy = false\ndocs = false\ndeny = false\n\
         advisories = false\n{keys}"
    ));
    f.repo
        .write("Cargo.toml", "[package]\nname = \"fixture\"\n");
    f.repo.commit("feat: crate");
    for tool in ["cargo-nextest", "cargo-llvm-cov"] {
        f.stubs.add(tool, "echo 'stub 1.0'");
    }
    suite(&f, "");
    std::fs::create_dir(caller_temp(&f)).unwrap();
    f
}

/// Make `script` what each cargo step of [`stub_suite_fixture`] does. The
/// stub has no `cargo metadata`, which is not a step.
fn suite(f: &Fixture, script: &str) {
    f.stubs.add(
        "cargo",
        &format!(
            "[ \"$1\" = \"--version\" ] && echo 'cargo 0.0.0-stub' && exit 0\n\
             [ \"$1\" = metadata ] && exit 1\n\
             echo \"$TMPDIR $TMP $TEMP\" >> \"$(dirname \"$0\")/temps\"\n{script}"
        ),
    );
}

/// The `TMPDIR` the caller of [`run_in_temp`] has.
fn caller_temp(f: &Fixture) -> Utf8PathBuf {
    Utf8Path::from_path(f.home.path()).unwrap().join("tmp")
}

/// A JSON run whose caller has a `TMPDIR` of its own.
fn run_in_temp(f: &Fixture, args: &[&str]) -> Output {
    let temp = caller_temp(f);
    f.run_with(
        &[args, &["--format", "json"]].concat(),
        &[("TMPDIR", temp.as_str())],
    )
}

/// What is in the caller's temporary directory.
fn left_in_temp(f: &Fixture) -> Vec<String> {
    let entries = caller_temp(f).read_dir_utf8().unwrap();
    entries.map(|e| e.unwrap().file_name().to_owned()).collect()
}

#[test]
fn a_test_suite_runs_in_a_temporary_directory_removed_however_it_ends() {
    let f = stub_suite_fixture("test = \"nextest\"\ncoverage = 80\n");
    for (script, expected) in [
        ("touch \"$TMPDIR/left\"", "pass"),
        ("mkdir -p \"$TMPDIR/a/b\"; chmod 500 \"$TMPDIR/a\"", "pass"),
        ("touch \"$TMPDIR/left\"; exit 1", "fail"),
        // The next step then has no cargo to run.
        ("touch \"$TMPDIR/left\"; rm \"$0\"", "error"),
    ] {
        for check in ["rust.test", "rust.coverage"] {
            suite(&f, script);
            let out = run_in_temp(&f, &["--no-cache", "--check", check]);
            assert_eq!(outcome_of(&out, check), expected, "{}", stdout(&out));
            assert_eq!(left_in_temp(&f), [""; 0], "{check}: {script}");
        }
    }

    let log = f.stubs.dir().join("temps");
    std::fs::remove_file(&log).unwrap();
    suite(&f, "");
    run_in_temp(&f, &["--no-cache"]);
    let seen = std::fs::read_to_string(log).unwrap();
    let mut dirs = Vec::new();
    for line in seen.lines() {
        let named: Vec<&str> = line.split(' ').collect();
        assert_eq!(named, [named[0]; 3], "{seen}");
        assert_eq!(Utf8Path::new(named[0]).parent(), Some(&*caller_temp(&f)));
        dirs.push(named[0]);
    }
    // nextest and doctests, then coverage's clean, tests and two reports.
    assert_eq!(dirs.len(), 6, "{seen}");
    dirs.sort_unstable();
    dirs.dedup();
    assert_eq!(dirs.len(), 2, "one directory for each check: {seen}");
}

/// The messages of `id`'s findings.
fn messages(output: &Output, id: &str) -> Vec<String> {
    let result = result_of(output, id);
    // Left out of the document when there are none.
    let findings = result["findings"].as_array();
    findings
        .into_iter()
        .flatten()
        .map(|f| f["message"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn a_crate_whose_test_leaves_a_matching_path_fails_until_it_is_removed() {
    let mut f = Fixture::new(&warning_config("test-leaks = [\"sift-*\"]\n"));
    f.repo.write(".gitignore", "target\n");
    f.repo.write(
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    );
    f.repo
        .write("Cargo.lock", STALE_LOCK.replace("0.0.9", "0.1.0"));
    std::fs::create_dir(caller_temp(&f)).unwrap();
    let toolchain = Utf8Path::new(env!("CARGO")).parent().unwrap();
    let path = format!("{toolchain}:{}", f.stubs.path());
    let temp = caller_temp(&f);
    let env = [
        ("PATH", path.as_str()),
        ("CARGO_NET_OFFLINE", "true"),
        ("TMPDIR", temp.as_str()),
    ];
    for (name, cleanup, expected) in [
        ("sift-leak-1", "", "fail"),
        ("sift-leak-1", "std::fs::remove_dir(&dir).unwrap();", "pass"),
        ("other-1", "", "pass"),
    ] {
        f.repo.write(
            "src/lib.rs",
            format!(
                "#[test]\nfn t() {{\n    let dir = std::env::temp_dir().join(\"{name}\");\n    \
                 std::fs::create_dir(&dir).unwrap();\n    {cleanup}\n}}\n"
            ),
        );
        f.repo.commit("test: scratch");
        let args = ["--check", "rust.test", "--format", "json"];
        let out = f.run_with(&args, &env);
        assert_eq!(outcome_of(&out, "rust.test"), expected, "{}", stdout(&out));
        let found = messages(&out, "rust.test");
        if expected == "fail" {
            assert_eq!(code(&out), 1);
            assert_eq!(
                found,
                ["the tests left `$TMPDIR/sift-leak-1` behind, which matches `sift-*`"]
            );
        } else {
            assert_eq!(found, [""; 0]);
        }
        assert_eq!(left_in_temp(&f), [""; 0]);
    }
}

#[test]
fn leftovers_are_judged_for_each_runner_and_for_coverage() {
    for runner in ["cargo", "nextest"] {
        let f = stub_suite_fixture(&format!(
            "test = \"{runner}\"\ncoverage = 80\ntest-leaks = [\"sift-*\", \"x?\"]\n"
        ));
        for (script, expected, count) in [
            ("touch \"$TMPDIR/sift-1\" \"$TMPDIR/x1\"", "fail", 2),
            (
                "touch \"$TMPDIR/x\"; mkdir -p \"$TMPDIR/a/sift-1\"",
                "pass",
                0,
            ),
            // A suite that failed is reported for its own failure.
            ("touch \"$TMPDIR/sift-1\"; exit 3", "fail", 0),
        ] {
            suite(&f, script);
            let out = run_in_temp(&f, &["--no-cache"]);
            for check in ["rust.test", "rust.coverage"] {
                assert_eq!(outcome_of(&out, check), expected, "{}", stdout(&out));
                assert_eq!(messages(&out, check).len(), count, "{}", stdout(&out));
            }
            assert_eq!(left_in_temp(&f), [""; 0]);
        }
    }
}

/// `rust.coverage` at 90 with `keys` in its table, over a workspace of a root
/// package `core`, with an untested file in `vendor/`, and an untested member
/// `ffi`. The stub measures the files `measured` lists as `PACKAGE PATH COVERED
/// LINES`, with the packages and exclusion of its command line, as
/// cargo-llvm-cov does.
fn coverage_fixture(keys: &str) -> Fixture {
    let mut f = stub_suite_fixture(&format!(
        "test = \"cargo\"\n[rust.coverage]\nlines = 90\n{keys}"
    ));
    f.repo.write(
        "Cargo.toml",
        "[package]\nname = \"core\"\n[workspace]\nmembers = [\"ffi\"]\n",
    );
    f.repo
        .write("ffi/Cargo.toml", "[package]\nname = \"ffi\"\n");
    f.repo.write(
        "measured",
        "core src/lib.rs 19 20\ncore src/vendor/v.rs 0 20\nffi ffi/src/lib.rs 0 20\n",
    );
    f.repo.commit("feat: a workspace");
    suite(
        &f,
        "[ \"$1 $2\" = 'llvm-cov report' ] || exit 0\n\
         packages=' ' ignored='^$' floor=0\n\
         while [ $# -gt 0 ]; do\n\
         case $1 in\n\
         --workspace) packages=' core ffi ' ;;\n\
         -p) packages=\"$packages$2 \"; shift ;;\n\
         --ignore-filename-regex) ignored=$2; shift ;;\n\
         --fail-under-lines) floor=$2; shift ;;\n\
         esac\n\
         shift\n\
         done\n\
         awk -v packages=\"$packages\" -v ignored=\"$ignored\" -v floor=\"$floor\" '\n\
         index(packages, \" \" $1 \" \") && $2 !~ ignored { covered += $3; lines += $4 }\n\
         END { p = 100 * covered / lines; print \"TOTAL \" p \"%\"; exit p < floor }' measured",
    );
    f
}

#[test]
fn coverage_leaves_out_an_excluded_file_and_an_unlisted_member() {
    let packages = "packages = [\"core\"]\n";
    let ignored = "ignore-filename-regex = \"/vendor/\"\n";
    for (keys, percent, expected) in [
        ("", "31.6667%", "fail"),
        (packages, "47.5%", "fail"),
        (ignored, "47.5%", "fail"),
        (&format!("{packages}{ignored}"), "95%", "pass"),
    ] {
        let f = coverage_fixture(keys);
        let out = run_in_temp(&f, &["--no-cache", "--check", "rust.coverage"]);
        let result = result_of(&out, "rust.coverage");
        assert_eq!(result["outcome"], expected, "{keys}: {}", stdout(&out));
        if expected == "fail" {
            let log = result["log"].as_str().unwrap();
            assert!(log.contains(&format!("TOTAL {percent}")), "{keys}: {log}");
        }
    }
}

#[test]
fn coverage_an_earlier_run_left_is_not_measured() {
    let f = stub_suite_fixture("test = \"cargo\"\ncoverage = 90\n");
    // As cargo-llvm-cov does, the tests add to the profiles already there,
    // and a report merges them all.
    let covering = |lines: u32| {
        format!(
            "profiles=\"$(dirname \"$0\")/profiles\"\n\
             case \"$1 $2\" in\n\
             'llvm-cov clean') rm -f \"$profiles\" ;;\n\
             'llvm-cov --no-report') echo {lines} >> \"$profiles\" ;;\n\
             'llvm-cov report') echo \"TOTAL $(sort -n \"$profiles\" | tail -n 1)%\"\n\
             grep -qx 100 \"$profiles\" ;;\n\
             esac"
        )
    };
    for (lines, expected) in [(100, "pass"), (0, "fail")] {
        suite(&f, &covering(lines));
        let out = run_in_temp(&f, &["--no-cache", "--check", "rust.coverage"]);
        let result = result_of(&out, "rust.coverage");
        assert_eq!(result["outcome"], expected, "{}", stdout(&out));
        if expected == "fail" {
            let log = result["log"].as_str().unwrap();
            assert!(log.contains("TOTAL 0%"), "{log}");
        }
    }
}

#[test]
fn narrowing_coverage_misses_the_cache_and_is_reported() {
    let mut f = coverage_fixture(
        "packages = [\"core\", \"ffi\"]\nignore-filename-regex = \"/vendor/|^ffi/\"\n",
    );
    let args = ["--base", "master", "--check", "rust.coverage"];
    for expected in ["pass", "cached"] {
        let out = run_in_temp(&f, &args);
        assert_eq!(outcome_of(&out, "rust.coverage"), expected);
        assert!(!stdout(&out).contains("coverage-narrowed"));
    }
    f.repo.branch("feature");
    let config = std::fs::read_to_string(f.repo.root().join("vibe-check.toml")).unwrap();
    for (from, to) in [(", \"ffi\"", ""), ("|^ffi/", "|^ffi/|/gen/")] {
        assert!(config.contains(from));
        f.repo.write("vibe-check.toml", config.replace(from, to));
        f.repo.commit("ci: measure less");
        for expected in ["pass", "cached"] {
            let out = run_in_temp(&f, &args);
            assert_eq!(outcome_of(&out, "rust.coverage"), expected, "{to}");
            let said = stdout(&out);
            assert!(said.contains("coverage-narrowed"), "{said}");
        }
    }
}

#[test]
fn a_coverage_package_that_is_not_a_member_is_a_usage_error() {
    let f = coverage_fixture("packages = [\"core\", \"shop\"]\n");
    // Whether or not the check was selected.
    for args in [&[][..], &["--check", "repo.typos"]] {
        let out = f.run(args);
        assert_eq!(code(&out), 2, "{}{}", stdout(&out), stderr(&out));
        let said = stderr(&out);
        assert!(
            said.contains("rust.coverage names the package `shop`"),
            "{said}"
        );
    }

    // A manifest that cannot be read does not say, and does not pass.
    let f = coverage_fixture("packages = [\"core\"]\n");
    f.repo.write("ffi/Cargo.toml", "[package");
    let out = f.run(&["--check", "repo.typos"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert!(stderr(&out).contains("ffi/Cargo.toml"), "{}", stderr(&out));
}

#[test]
fn a_leftover_already_on_the_merge_base_can_be_baselined() {
    let mut f = stub_suite_fixture("test = \"cargo\"\ntest-leaks = [\"sift-*\"]\n");
    let config = std::fs::read_to_string(f.repo.root().join("vibe-check.toml")).unwrap();
    f.repo.branch("feature");
    f.repo.write(
        "vibe-check.toml",
        format!("{config}[baseline]\n\"rust.test\" = true\n"),
    );
    f.repo.commit("ci: adopt test-leaks");
    let args = ["--no-cache", "--base", "master"];
    // A new name every time, as `mktemp` gives.
    suite(&f, "mktemp -d \"$TMPDIR/sift-XXXXXX\"");
    let out = run_in_temp(&f, &args);
    assert_eq!(outcome_of(&out, "rust.test"), "pre-existing");
    assert_eq!(left_in_temp(&f), [""; 0]);

    // One more than the merge base leaves is new.
    f.repo.write("more", "");
    f.repo.commit("test: leave more");
    suite(
        &f,
        "mktemp -d \"$TMPDIR/sift-XXXXXX\"\n[ ! -e more ] || touch \"$TMPDIR/sift-more\"",
    );
    let out = run_in_temp(&f, &args);
    assert_eq!(outcome_of(&out, "rust.test"), "fail");
    let result = result_of(&out, "rust.test");
    let findings = result["findings"].as_array().unwrap();
    let old = findings.iter().filter(|f| f["pre_existing"] == true);
    assert_eq!((old.count(), findings.len()), (1, 2), "{result}");

    // Past the cap on findings not every one is compared, so none is excused.
    suite(
        &f,
        "cd \"$TMPDIR\" && seq 5001 | sed 's/^/sift-/' | xargs touch",
    );
    let out = run_in_temp(&f, &args);
    assert_eq!(outcome_of(&out, "rust.test"), "fail");
    let result = result_of(&out, "rust.test");
    let summary = result["summary"].as_str().unwrap();
    assert!(summary.contains("left 5001 path(s)"), "{summary}");
    assert!(summary.contains("truncated"), "{summary}");
    assert_eq!(result["findings"].as_array().unwrap().len(), 5000);
}

#[test]
fn a_temporary_directory_that_cannot_be_made_read_or_removed_never_passes() {
    let summary = |out: &Output| result_of(out, "rust.test")["summary"].to_string();
    // What a suite that replaces its directory with a file leaves.
    let replaced = "rm -r \"$TMPDIR\"; touch \"$TMPDIR\"";
    for keys in [
        "test = \"cargo\"\n",
        "test = \"cargo\"\ntest-leaks = [\"a-*\"]\n",
    ] {
        let f = stub_suite_fixture(keys);
        let args = ["--no-cache"];
        suite(&f, replaced);
        let out = run_in_temp(&f, &args);
        assert_eq!(outcome_of(&out, "rust.test"), "error", "{}", stdout(&out));
        assert_eq!(code(&out), 1);
        let why = if keys.contains("leaks") {
            "cannot be listed"
        } else {
            "cannot be removed"
        };
        assert!(summary(&out).contains(why), "{}", summary(&out));

        // A suite that failed keeps its result, and says so as well.
        suite(&f, &format!("{replaced}; exit 3"));
        let out = run_in_temp(&f, &args);
        assert_eq!(outcome_of(&out, "rust.test"), "fail", "{}", stdout(&out));
        for part in ["exit 3", "cannot be removed"] {
            assert!(summary(&out).contains(part), "{}", summary(&out));
        }

        suite(&f, "");
        let log = f.stubs.dir().join("temps");
        std::fs::remove_file(&log).unwrap();
        std::fs::remove_dir_all(caller_temp(&f)).unwrap();
        let out = run_in_temp(&f, &args);
        assert_eq!(outcome_of(&out, "rust.test"), "error", "{}", stdout(&out));
        let why = "no temporary directory";
        assert!(summary(&out).contains(why), "{}", summary(&out));
        assert!(!log.exists(), "the tests ran");
    }
}

#[test]
fn a_cargo_env_that_forces_the_temporary_directory_is_an_error_beside_test_leaks() {
    let mut f = stub_suite_fixture("test = \"cargo\"\ntest-leaks = [\"sift-*\"]\n");
    let forced = "[env]\nTMPDIR = { value = \"/elsewhere\", force = true }\n";
    let user = Utf8Path::from_path(f.home.path()).unwrap().join(".cargo");
    std::fs::create_dir(&user).unwrap();
    std::fs::write(user.join("config.toml"), forced).unwrap();
    let forces = |f: &Fixture| {
        let out = run_in_temp(f, &["--no-cache"]);
        assert_eq!(outcome_of(&out, "rust.test"), "error", "{}", stdout(&out));
        let summary = result_of(&out, "rust.test")["summary"].to_string();
        assert!(summary.contains("config.toml forces `TMPDIR`"), "{summary}");
    };
    forces(&f);
    std::fs::remove_dir_all(user).unwrap();
    f.repo.write(".cargo/config.toml", forced);
    f.repo.commit("build: force");
    forces(&f);
    assert!(!f.stubs.dir().join("temps").exists(), "the tests ran");

    // Without the key there is nothing to miss.
    let config = std::fs::read_to_string(f.repo.root().join("vibe-check.toml")).unwrap();
    f.repo.write(
        "vibe-check.toml",
        config.replace("test-leaks = [\"sift-*\"]\n", ""),
    );
    f.repo.commit("ci: drop test-leaks");
    let out = run_in_temp(&f, &["--no-cache"]);
    assert_eq!(outcome_of(&out, "rust.test"), "pass", "{}", stdout(&out));
}

#[test]
fn concurrent_runs_see_only_their_own_leftovers() {
    let keys = "test = \"cargo\"\ntest-leaks = [\"sift-*\"]\n";
    let fixtures = [stub_suite_fixture(keys), stub_suite_fixture(keys)];
    // Both share the first's temporary directory, and each waits, within its
    // suite, until the other has left its path.
    let shared = caller_temp(&fixtures[0]);
    let meet = fixtures[0].stubs.dir();
    for (index, f) in fixtures.iter().enumerate() {
        let other = 1 - index;
        suite(
            f,
            &format!(
                "touch \"$TMPDIR/sift-{index}\" {meet}/left-{index}\nn=0\n\
                 while [ ! -e {meet}/left-{other} ]; do\n\
                 n=$((n + 1)); [ $n -gt 600 ] && exit 1; sleep 0.1\ndone"
            ),
        );
    }
    let args = ["--no-cache", "--format", "json"];
    let run = |f: &Fixture| f.run_with(&args, &[("TMPDIR", shared.as_str())]);
    let outputs = std::thread::scope(|scope| {
        let runs = fixtures.each_ref().map(|f| scope.spawn(|| run(f)));
        runs.map(|r| r.join().unwrap())
    });
    for (index, out) in outputs.iter().enumerate() {
        let found = messages(out, "rust.test");
        assert_eq!(found.len(), 1, "{}", stdout(out));
        let own = format!("`$TMPDIR/sift-{index}`");
        assert!(found[0].contains(&own), "{found:?}");
    }
    assert_eq!(left_in_temp(&fixtures[0]), [""; 0]);
}

/// A `package.json` with a `test` script, so `init` proposes `js.test`.
const WITH_TEST_SCRIPT: &str = r#"{"scripts": {"test": "vitest run"}}"#;

#[test]
fn init_writes_a_config_that_plans_and_refuses_to_overwrite() {
    let mut repo = TestRepo::init();
    repo.write("Cargo.toml", "[package]\nname = \"x\"\n");
    repo.write("web/package.json", WITH_TEST_SCRIPT);
    repo.commit("chore: init");
    let f = Fixture {
        repo,
        stubs: ToolStubs::new(),
        home: tempfile::tempdir().unwrap(),
    };
    let out = f.sub(&["init", "--workflow"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert!(
        f.repo
            .root()
            .join(".github/workflows/vibe-check.yml")
            .exists()
    );
    let again = f.sub(&["init"]);
    assert_eq!(code(&again), 2, "{}", stderr(&again));

    let plan = f.sub(&["plan", "--format", "github-matrix"]);
    assert_eq!(code(&plan), 0, "{}", stderr(&plan));
    let matrix: serde_json::Value = serde_json::from_slice(&plan.stdout).unwrap();
    let checks: Vec<&str> = matrix["include"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["check"].as_str().unwrap())
        .collect();
    assert!(checks.contains(&"rust.clippy"), "{checks:?}");
    assert!(checks.contains(&"js.test@web"), "{checks:?}");
    assert!(
        !checks.contains(&"js.install@web"),
        "prerequisites run inside their dependents' jobs"
    );
}

/// A run on the default branch, as `actions/checkout` leaves it after a push,
/// with the arguments the generated workflow passes for that event.
#[test]
fn the_generated_workflow_has_a_merge_base_on_the_default_branch() {
    let config = TYPOS_ONLY.replace("commits = \"none\"", "commits = \"conventional\"");
    let f = Fixture::new(&config);
    f.stubs.add("convco", "echo convco-stub; exit 0");
    f.repo.git(&["branch", "--move", "trunk"]);
    f.repo
        .git(&["update-ref", "refs/remotes/origin/trunk", "HEAD"]);
    f.repo.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/trunk",
    ]);
    let out = f.sub(&["init", "--workflow", "--force"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert!(!stdout(&out).contains("note:"), "{}", stdout(&out));
    let path = f.repo.root().join(".github/workflows/vibe-check.yml");
    let workflow = std::fs::read_to_string(path).unwrap();
    assert!(workflow.contains("      - \"trunk\"\n"), "{workflow}");
    let args: Vec<&str> = workflow
        .split_once("!= 'pull_request' && '")
        .and_then(|(_, rest)| rest.split_once('\''))
        .expect("arguments for events other than pull_request")
        .0
        .split(' ')
        .collect();
    assert_eq!(args, ["--base", "origin/trunk"]);

    f.repo.write("vibe-check.toml", &config);
    let only = ["--no-cache", "--format", "json", "--check", "repo.commits"];
    let out = f.run_ci(&[&only[..], &args].concat());
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(outcome_of(&out, "repo.commits"), "pass");
    // What the arguments are for: this branch is not one a run would guess.
    let out = f.run_ci(&only);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
}

#[test]
fn init_says_when_it_guessed_the_default_branch_and_refuses_without_one() {
    let f = Fixture::new(TYPOS_ONLY);
    let path = f.repo.root().join(".github/workflows/vibe-check.yml");
    f.repo.git(&["checkout", "--quiet", "--detach"]);
    f.repo.git(&["branch", "-D", "master"]);
    let out = f.sub(&["init", "--workflow", "--force"]);
    assert_eq!(code(&out), 2, "{}", stderr(&out));
    assert!(stderr(&out).contains("set-head"), "{}", stderr(&out));
    let config = std::fs::read_to_string(f.repo.root().join("vibe-check.toml")).unwrap();
    assert_eq!(config, TYPOS_ONLY, "nothing is written");
    assert!(!path.exists());

    f.repo.branch("master");
    let out = f.sub(&["init", "--workflow", "--force"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert!(
        stdout(&out).contains("note: the workflow takes `master`"),
        "{}",
        stdout(&out)
    );
    assert!(path.exists());
}

/// Run `init` in a fresh repository holding `files`, returning its stdout and
/// the configuration it wrote.
fn init_in(files: &[(&str, &str)]) -> (String, String) {
    let mut repo = TestRepo::init();
    for (path, text) in files {
        repo.write(path, text);
    }
    repo.commit("chore: init");
    let f = Fixture {
        repo,
        stubs: ToolStubs::new(),
        home: tempfile::tempdir().unwrap(),
    };
    let out = f.sub(&["init"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let written = std::fs::read_to_string(f.repo.root().join("vibe-check.toml")).unwrap();
    (stdout(&out), written)
}

#[test]
fn init_takes_the_js_package_manager_from_each_lockfile() {
    for (lockfile, pm) in [
        ("bun.lock", "bun"),
        ("bun.lockb", "bun"),
        ("pnpm-lock.yaml", "pnpm"),
        ("package-lock.json", "npm"),
    ] {
        let lock = format!("crates/ffi/web/{lockfile}");
        let (said, written) = init_in(&[
            ("crates/ffi/web/package.json", WITH_TEST_SCRIPT),
            (lock.as_str(), "{}"),
        ]);
        assert!(
            written.contains(&format!("package-manager = \"{pm}\"\n")),
            "{lockfile}: {written}"
        );
        assert!(!said.contains("note:"), "{lockfile}: {said}");
    }
}

#[test]
fn init_falls_back_to_the_package_manager_field_and_notes_disagreeing_scopes() {
    let (_, field) = init_in(&[("package.json", "{\"packageManager\": \"pnpm@9.1.0\"}")]);
    assert!(field.contains("package-manager = \"pnpm\"\n"), "{field}");

    let (said, written) = init_in(&[
        ("web/package.json", "{}"),
        ("web/package-lock.json", "{}"),
        ("app/package.json", "{\"packageManager\": \"bun@1.2.0\"}"),
        ("tools/package.json", "{}"),
        ("tools/package-lock.json", "{}"),
    ]);
    assert!(written.contains("package-manager = \"npm\"\n"), "{written}");
    assert!(
        written.contains("[[js.scope]]\npath = \"app\"\npackage-manager = \"bun\"\n"),
        "{written}"
    );
    assert!(
        written.contains("[[js.scope]]\npath = \"web\"\n\n"),
        "a scope that agrees takes the section's: {written}"
    );
    assert!(written.contains("# note: JS scopes disagree"), "{written}");
    assert!(
        said.contains("note: JS scopes disagree on the package manager"),
        "{said}"
    );
    assert!(
        said.contains("`app` uses bun (`packageManager` in app/package.json)"),
        "{said}"
    );
}

#[test]
fn init_turns_js_test_off_where_a_package_has_no_test_script() {
    let (said, written) = init_in(&[("package.json", WITH_TEST_SCRIPT)]);
    assert!(written.contains("\ntest = \"script\"\n"), "{written}");
    assert!(!said.contains("note:"), "{said}");

    let placeholder = r#"{"scripts": {"test": "echo \"Error: no test specified\" && exit 1"}}"#;
    for manifest in ["{}", placeholder] {
        let (said, written) = init_in(&[("package.json", manifest)]);
        assert!(written.contains("\ntest = \"none\"\n"), "{written}");
        assert!(
            written.contains("# note: js.test is \"none\" because package.json has no `test`"),
            "{written}"
        );
        assert!(
            said.contains("note: js.test is \"none\" because package.json"),
            "{said}"
        );
    }

    let (said, written) = init_in(&[
        ("web/package.json", WITH_TEST_SCRIPT),
        ("app/package.json", "{\"scripts\": {\"build\": \"tsc\"}}"),
    ]);
    assert!(written.contains("\ntest = \"script\"\n"), "{written}");
    assert!(
        written.contains("[[js.scope]]\npath = \"app\"\ntest = \"none\"\n"),
        "{written}"
    );
    assert!(
        said.contains("because app/package.json has no `test` script"),
        "{said}"
    );
}

#[test]
fn init_does_not_take_mise_tool_state_for_a_project() {
    let (said, written) = init_in(&[
        ("Cargo.toml", "[package]\nname = \"x\"\n"),
        (
            ".mise/locks/pipx-hyfetch/2.1.0/pyproject.toml",
            "[project]\n",
        ),
        (".mise/locks/pipx-hyfetch/2.1.0/uv.lock", ""),
    ]);
    assert!(said.contains("detected: rust\n"), "{said}");
    assert!(!written.contains("[python]"), "{written}");
}

#[test]
fn init_lists_fixtures_and_cargo_excluded_trees_in_ignore_paths() {
    let mut repo = TestRepo::init();
    repo.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/a\"]\nexclude = [\"crates/a/samples\"]\n",
    );
    repo.write("crates/a/Cargo.toml", "[package]\nname = \"a\"\n");
    repo.write("crates/a/samples/sample-bun/package.json", "{}");
    repo.write("crates/a/samples/sample-go/go.mod", "module x\n");
    repo.write("bench/fixtures/py/pyproject.toml", "[project]\n");
    repo.write("web/package.json", WITH_TEST_SCRIPT);
    repo.commit("chore: init");
    let f = Fixture {
        repo,
        stubs: ToolStubs::new(),
        home: tempfile::tempdir().unwrap(),
    };
    let out = f.sub(&["init"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let said = stdout(&out);
    assert!(said.contains("detected: rust, js\n"), "{said}");
    assert!(
        said.contains(
            "ignored as test fixtures (listed in `ignore-paths`): bench/fixtures, crates/a/samples"
        ),
        "{said}"
    );
    let written = std::fs::read_to_string(f.repo.root().join("vibe-check.toml")).unwrap();
    assert!(
        written.contains("ignore-paths = [\n  \"bench/fixtures\",\n  \"crates/a/samples\",\n]"),
        "{written}"
    );
    assert!(
        !written.contains("[python]") && !written.contains("[go]"),
        "{written}"
    );

    let plan = f.sub(&["plan", "--format", "github-matrix"]);
    assert_eq!(code(&plan), 0, "{}", stderr(&plan));
    let matrix: serde_json::Value = serde_json::from_slice(&plan.stdout).unwrap();
    let checks: Vec<&str> = matrix["include"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["check"].as_str().unwrap())
        .collect();
    assert!(checks.contains(&"js.test@web"), "{checks:?}");
    assert!(
        !checks
            .iter()
            .any(|c| c.contains("samples") || c.contains("fixtures")),
        "{checks:?}"
    );
}

#[test]
fn schema_tools_and_cache_spec_print_json() {
    let f = Fixture::new(TYPOS_ONLY);
    for args in [
        vec!["schema"],
        vec!["tools", "--format", "json"],
        vec!["ci", "cache-spec"],
    ] {
        let out = f.sub(&args);
        assert_eq!(code(&out), 0, "{args:?}: {}", stderr(&out));
        assert!(
            serde_json::from_slice::<serde_json::Value>(&out.stdout).is_ok(),
            "{args:?}: {}",
            stdout(&out)
        );
    }
}

/// The Rust checks of the MSRV fixture, before its `[rust.msrv-test]`.
fn msrv_config(test: &str) -> String {
    format!(
        "{TYPOS_ONLY}[rust]\nfmt = false\nclippy = false\ntest = \"none\"\ndocs = false\n\
         deny = false\nadvisories = false\nmsrv = true\n{test}"
    )
}

/// A `toolchain` entry giving `h3` Rust 1.94.
const H3_TOOLCHAIN: &str =
    "[[rust.msrv-test.toolchain]]\nversion = \"1.94\"\nfeatures = [\"h3\"]\n";

/// A crate whose `rust-version` is 1.85 and whose `h3` needs 1.94, with a
/// cargo that runs the real one as if it were each version: `new_api` exists
/// only on 1.94 or later.
fn msrv_fixture(test: &str) -> Fixture {
    let mut f = Fixture::new(&msrv_config(test));
    f.repo.write(".gitignore", "target\n");
    f.repo.write(
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
         rust-version = \"1.85\"\n\n[features]\ndefault = [\"std\"]\nstd = []\nwkt = []\n\
         h3 = []\n\n[workspace]\n",
    );
    f.repo
        .write("Cargo.lock", STALE_LOCK.replace("0.0.9", "0.1.0"));
    f.repo.write(
        "src/lib.rs",
        "#![allow(unexpected_cfgs)]\n#[cfg(rust_1_94)]\npub fn new_api() {}\n\
         #[cfg(feature = \"h3\")]\npub fn h3() { new_api() }\n\
         #[cfg(all(test, feature = \"wkt\"))]\n#[test]\nfn wkt() {}\n",
    );
    f.repo.commit("feat: a crate with a floor");
    f.stubs.add(
        "cargo",
        &format!(
            "echo \"$*\" >> \"$(dirname \"$0\")/cargo.log\"\n\
             case \"$1\" in\n\
             +1.94) RUSTFLAGS='--cfg rust_1_94' ; export RUSTFLAGS ; shift ;;\n\
             esac\n\
             if [ \"$1\" = hack ]; then\n\
             shift\n\
             verb=$1 ; shift\n\
             [ \"$1\" = --rust-version ] && shift\n\
             if [ \"$1\" = --workspace ]; then shift ; fi\n\
             set -- \"$verb\" \"$@\"\n\
             fi\n\
             PATH=\"{}:$PATH\" exec {} \"$@\"",
            Utf8Path::new(env!("CARGO")).parent().unwrap(),
            env!("CARGO"),
        ),
    );
    f.stubs.add("cargo-hack", "echo 'cargo-hack 0.0.0-stub'");
    f.stubs.add("rustup", "exit 0");
    f
}

/// Adds a test that uses the newer API to `f`.
fn test_the_newer_api(f: &mut Fixture) {
    f.repo
        .write("tests/new.rs", "#[test]\nfn new() { fixture::new_api() }\n");
    f.repo.commit("test: the new API");
}

fn run_msrv(f: &Fixture) -> Output {
    let env = [("CARGO_NET_OFFLINE", "true")];
    f.run_with(&["--format", "json", "--check", "rust"], &env)
}

#[test]
fn a_test_that_needs_more_than_the_msrv_fails_only_where_tests_run_there() {
    let features = "[rust.msrv-test]\nfeatures = [\"wkt\"]\n";
    let on = format!("{features}{H3_TOOLCHAIN}");
    // Without a toolchain for it, `rust.msrv` would build `h3` at the
    // rust-version, so this one builds the default features.
    let mut off = msrv_fixture("features = \"default\"\n");
    test_the_newer_api(&mut off);
    let out = run_msrv(&off);
    assert_eq!(outcome_of(&out, "rust.msrv"), "pass", "{}", stdout(&out));

    let mut f = msrv_fixture(&on);
    let out = run_msrv(&f);
    for id in ["rust.msrv", "rust.msrv-test", "rust.msrv-test#1.94"] {
        assert_eq!(outcome_of(&out, id), "pass", "{id}: {}", stdout(&out));
    }
    let log = std::fs::read_to_string(f.stubs.dir().join("cargo.log")).unwrap();
    for line in [
        "hack check --rust-version --locked -p fixture --no-default-features \
         --features default,std,wkt --message-format=json",
        "hack test --rust-version --locked -p fixture --features wkt",
        "+1.94 hack test --locked -p fixture --features h3",
    ] {
        assert!(log.lines().any(|l| l == line), "{line}: {log}");
    }

    test_the_newer_api(&mut f);
    let out = run_msrv(&f);
    assert_eq!(outcome_of(&out, "rust.msrv"), "pass", "{}", stdout(&out));
    let result = result_of(&out, "rust.msrv-test");
    assert_eq!(result["outcome"], "fail", "{result}");
    assert!(
        result["log"].as_str().unwrap().contains("new_api"),
        "{result}"
    );
    assert_eq!(
        outcome_of(&out, "rust.msrv-test#1.94"),
        "pass",
        "{}",
        stdout(&out)
    );
}

#[test]
fn a_feature_msrv_test_names_must_exist_and_need_no_newer_toolchain() {
    let entry = |feature: &str| H3_TOOLCHAIN.replace("h3", feature);
    for (test, why) in [
        (
            "[rust.msrv-test]\nfeatures = [\"nope\"]\n".to_owned(),
            "names the feature `nope`",
        ),
        (entry("nope"), "names the feature `nope`"),
        (
            format!(
                "[rust.msrv-test]\nfeatures = [\"default\"]\n{}",
                entry("std")
            ),
            "the feature `default` of `fixture` turns on one",
        ),
    ] {
        let out = run_msrv(&msrv_fixture(&test));
        assert_eq!(code(&out), 2, "{test}: {}", stdout(&out));
        assert!(stderr(&out).contains(why), "{test}: {}", stderr(&out));
    }
}

/// A crate that does not compile for wasm32-wasip1, checked for `targets`. The
/// stub cargo runs the real one for this machine, as if it were that target,
/// and the stub cross runs that cargo after `cross`.
fn target_fixture(targets: &str, cross: &str) -> Fixture {
    let mut f = Fixture::new(&format!(
        "{TYPOS_ONLY}[rust]\nfmt = false\nclippy = false\ntest = \"none\"\ndocs = false\n\
         deny = false\nadvisories = false\ntargets = [{targets}]\n"
    ));
    f.repo.write(".gitignore", "target\n");
    f.repo.write(
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    );
    f.repo
        .write("Cargo.lock", STALE_LOCK.replace("0.0.9", "0.1.0"));
    f.repo.write(
        "src/lib.rs",
        "#![allow(unexpected_cfgs)]\n#[cfg(wasi)]\npub fn f() -> u8 { missing() }\n",
    );
    f.repo.commit("feat: a crate for two targets");
    f.stubs.add(
        "cargo",
        &format!(
            "if [ \"$1\" = check ]; then\n\
             [ \"$5\" = wasm32-wasip1 ] && RUSTFLAGS='--cfg wasi' && export RUSTFLAGS\n\
             shift 5\n\
             set -- check --workspace --release \"$@\"\n\
             fi\n\
             PATH=\"{}:$PATH\" exec {} \"$@\"",
            Utf8Path::new(env!("CARGO")).parent().unwrap(),
            env!("CARGO"),
        ),
    );
    f.stubs.add("cross", &format!("{cross}\nexec cargo \"$@\""));
    f.stubs.add("cross-util", "echo 'cross 0.0.0-stub'");
    f.stubs.add("rustup", "exit 0");
    f
}

#[test]
fn each_target_is_reported_alone_with_its_compiler_errors() {
    for (entry, id) in [
        ("\"wasm32-wasip1\"", "rust.targets#wasm32-wasip1"),
        (
            "{ triple = \"wasm32-wasip1\", tool = \"cross\" }",
            "rust.targets#wasm32-wasip1",
        ),
    ] {
        let f = target_fixture(&format!("\"x86_64-unknown-linux-musl\", {entry}"), "");
        let out = run_msrv(&f);
        assert_eq!(code(&out), 1, "{}", stderr(&out));
        let musl = outcome_of(&out, "rust.targets#x86_64-unknown-linux-musl");
        assert_eq!(musl, "pass", "{}", stdout(&out));
        let result = result_of(&out, id);
        assert_eq!(result["outcome"], "fail", "{entry}: {result}");
        let finding = &result["findings"][0];
        assert_eq!(finding["path"], "src/lib.rs", "{result}");
        assert_eq!(finding["line"], 3, "{result}");
        assert_eq!(finding["rule"], "E0425", "{result}");
    }
}

#[test]
fn a_target_cross_did_not_build_in_a_container_is_an_error() {
    let entry = "{ triple = \"x86_64-unknown-linux-musl\", tool = \"cross\" }";
    let id = "rust.targets#x86_64-unknown-linux-musl";
    for (cross, outcome, why) in [
        ("", "pass", "passed"),
        (
            "echo 'Error: no container engine found' >&2 ; exit 1",
            "error",
            "no container engine found",
        ),
        ("exit 0", "error", "did not get to build"),
        (
            "echo '[cross] note: Falling back to `cargo` on the host.' >&2",
            "error",
            "no container image for this target",
        ),
    ] {
        let out = run_msrv(&target_fixture(entry, cross));
        let result = result_of(&out, id);
        assert_eq!(result["outcome"], outcome, "{cross}: {result}");
        let summary = result["summary"].as_str().unwrap();
        assert!(summary.contains(why), "{cross}: {summary}");
    }
}

#[test]
fn a_cross_run_whose_output_was_cut_off_never_passes() {
    let entry = "{ triple = \"wasm32-wasip1\", tool = \"cross\" }";
    let id = "rust.targets#wasm32-wasip1";
    let flood = "yes | head -c 9000000";
    let fell_back = "echo '[cross] note: Falling back to `cargo` on the host.' >&2";
    let built = "echo '{\"reason\":\"build-finished\",\"success\":true}'";
    for (cross, why) in [
        (
            format!("{fell_back}; {flood}; exit 0"),
            "no container image for this target",
        ),
        // The message that ends cargo's stream is past the cap.
        (format!("{flood}; {built}; exit 0"), "cut off"),
        (format!("{built}; {flood} >&2; exit 0"), "cut off"),
    ] {
        let out = run_msrv(&target_fixture(entry, &cross));
        let result = result_of(&out, id);
        assert_eq!(result["outcome"], "error", "{cross}: {result}");
        let summary = result["summary"].as_str().unwrap();
        assert!(summary.contains(why), "{cross}: {summary}");
    }

    // A failed build still reports the compiler errors that were read.
    let cross = format!("cargo \"$@\"; {flood}; exit 101");
    let out = run_msrv(&target_fixture(entry, &cross));
    let result = result_of(&out, id);
    assert_eq!(result["outcome"], "fail", "{result}");
    assert_eq!(result["findings"][0]["rule"], "E0425", "{result}");
}

#[test]
fn a_stale_lockfile_fails_before_cross_can_rewrite_it() {
    // Any run of cross can, one that only asks for its version included.
    let entry = "{ triple = \"x86_64-unknown-linux-musl\", tool = \"cross\" }";
    let mut f = target_fixture(entry, "touch \"$(dirname \"$0\")/cross-ran\"");
    f.repo.write("Cargo.lock", STALE_LOCK);
    f.repo.commit("chore: a stale lockfile");
    let out = run_msrv(&f);
    let result = result_of(&out, "rust.targets#x86_64-unknown-linux-musl");
    assert_eq!(result["outcome"], "fail", "{result}");
    let summary = result["summary"].as_str().unwrap();
    assert!(summary.contains("Cargo.lock is missing or"), "{summary}");
    assert!(!f.stubs.dir().join("cross-ran").exists());
}

#[test]
fn a_target_that_is_not_one_is_a_usage_error() {
    for (targets, why) in [
        ("", "rust.targets is empty"),
        ("\"x86_64-linux-musl\"", "is not a target rustup has"),
    ] {
        let out = run_msrv(&target_fixture(targets, ""));
        assert_eq!(code(&out), 2, "{targets}: {}", stdout(&out));
        assert!(stderr(&out).contains(why), "{targets}: {}", stderr(&out));
    }
}

/// A branch off `master` in a workspace whose member `m` is the scope, checked
/// for `mutants`. The stub cargo-mutants logs its arguments and what it sees of
/// the environment, keeps the diff it was given, and then runs `result`.
fn mutants_fixture(result: &str) -> Fixture {
    let repo = TYPOS_ONLY.replacen('\n', "\nignore-paths = [\"ws\"]\n", 1);
    let mut f = Fixture::new(&format!(
        "{repo}[rust]\nfmt = false\nclippy = false\ntest = \"none\"\ndocs = false\n\
         deny = false\nadvisories = false\nmutants = true\nrustflags = [\"-D\", \"warnings\"]\n\
         [[rust.scope]]\npath = \"ws/m\"\n"
    ));
    f.repo.write(".gitignore", "target\n");
    f.repo.write(
        "ws/Cargo.toml",
        "[workspace]\nmembers = [\"m\", \"n\"]\nresolver = \"2\"\n",
    );
    for name in ["m", "n"] {
        f.repo.write(
            format!("ws/{name}/Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        );
        f.repo
            .write(format!("ws/{name}/src/lib.rs"), "pub fn f() {}\n");
    }
    f.repo.commit("feat: a workspace");
    f.repo.branch("feature");
    f.stubs.add(
        "cargo",
        &format!(
            "here=$(dirname \"$0\")\n\
             [ \"$1\" = locate-project ] && PATH=\"{}:$PATH\" exec {} \"$@\"\n\
             [ \"$1\" = --version ] && echo 'cargo 0.0.0-stub' && exit 0\n\
             echo \"$1\" >> \"$here/cargo.log\"\n\
             [ \"$1\" = mutants ] || exit 0\n\
             echo \"RUSTFLAGS=[$RUSTFLAGS] CARGO_TARGET_DIR=[$CARGO_TARGET_DIR]\" > \"$here/env\"\n\
             cp \"$4\" \"$here/diff\"\n{result}",
            Utf8Path::new(env!("CARGO")).parent().unwrap(),
            env!("CARGO"),
        ),
    );
    f.stubs
        .add("cargo-mutants", "echo 'cargo-mutants 0.0.0-stub'");
    f
}

const MUTANTS: &str = "rust.mutants@ws/m";

fn run_mutants(f: &Fixture, base: &str) -> Output {
    let args = ["--base", base, "--format", "json", "--check", MUTANTS];
    f.run_with(&args, &[("CI", "true"), ("RUSTFLAGS", "--cfg theirs")])
}

/// What the stub cargo ran, but for the queries that build nothing.
fn cargo_log(f: &Fixture) -> Vec<String> {
    std::fs::read_to_string(f.stubs.dir().join("cargo.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_mutant_the_tests_miss_or_time_out_on_is_a_finding_on_its_line() {
    let mut f = mutants_fixture(
        "echo 'MISSED   m/src/lib.rs:2:20: replace > with < in g'\n\
         echo 'TIMEOUT  n/src/lib.rs:1:1: replace f with ()'\nexit 3",
    );
    f.repo.write(
        "ws/m/src/lib.rs",
        "pub fn f() {}\npub fn g(a: u8) -> bool { a > 1 }\n",
    );
    f.repo.write("outside.rs", "fn not_of_the_workspace() {}\n");
    f.repo.commit("feat: a change");
    let out = run_mutants(&f, "master");
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    let result = result_of(&out, MUTANTS);
    assert_eq!(result["outcome"], "fail", "{result}");
    let found: Vec<String> = result["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| format!("{}:{} {}", f["path"], f["line"], f["rule"]))
        .collect();
    assert_eq!(
        found,
        [
            "\"ws/m/src/lib.rs\":2 \"missed\"",
            "\"ws/n/src/lib.rs\":1 \"timeout\""
        ]
    );
    assert_eq!(cargo_log(&f), ["fetch", "mutants"]);

    // The paths of the diff are the workspace's, which is above the scope.
    let diff = std::fs::read_to_string(f.stubs.dir().join("diff")).unwrap();
    assert!(diff.contains("+++ b/m/src/lib.rs\n"), "{diff}");
    assert!(
        diff.contains("+pub fn g(a: u8) -> bool { a > 1 }"),
        "{diff}"
    );
    assert!(!diff.contains("not_of_the_workspace"), "{diff}");
    // The caller's flags are capped; the configured ones are not applied.
    let env = std::fs::read_to_string(f.stubs.dir().join("env")).unwrap();
    assert_eq!(env, "RUSTFLAGS=[--cfg theirs] CARGO_TARGET_DIR=[target]\n");
}

#[test]
fn a_change_to_no_rust_file_passes_without_building() {
    let mut f = mutants_fixture("exit 1");
    f.repo.write("ws/m/README.md", "words\n");
    f.repo.commit("docs: words");
    let result = result_of(&run_mutants(&f, "master"), MUTANTS);
    assert_eq!(result["outcome"], "pass", "{result}");
    let summary = result["summary"].as_str().unwrap();
    assert!(summary.contains("no Rust file changed"), "{summary}");
    assert!(cargo_log(&f).is_empty(), "{:?}", cargo_log(&f));

    // A new file counts before it is committed.
    f.repo.write("ws/m/src/new.rs", "pub fn new() {}\n");
    let result = result_of(&run_mutants(&f, "master"), MUTANTS);
    assert_eq!(result["outcome"], "error", "{result}");
}

#[test]
fn mutants_without_a_merge_base_is_an_error_in_ci() {
    let f = mutants_fixture("exit 0");
    f.repo.checkout("master");
    let args = ["--no-cache", "--format", "json", "--check", MUTANTS];
    let result = result_of(&f.run_ci(&args), MUTANTS);
    assert_eq!(result["outcome"], "error", "{result}");
    assert!(cargo_log(&f).is_empty());
}

#[test]
fn a_mutation_run_that_tested_nothing_is_an_error() {
    for (exit, why) in [
        (1, "failed before it tested every mutant"),
        (4, "do not build or pass without a mutation"),
        (5, "failed before it tested every mutant"),
    ] {
        let mut f = mutants_fixture(&format!("exit {exit}"));
        f.repo.write("ws/m/src/lib.rs", "pub fn g() {}\n");
        f.repo.commit("feat: a change");
        let result = result_of(&run_mutants(&f, "master"), MUTANTS);
        assert_eq!(result["outcome"], "error", "{exit}: {result}");
        let summary = result["summary"].as_str().unwrap();
        assert!(summary.contains(why), "{exit}: {summary}");
    }
}

#[test]
fn a_mutation_run_is_repeated_when_only_the_merge_base_differs() {
    let mut f = mutants_fixture("exit 0");
    f.repo.write("ws/m/src/lib.rs", "pub fn g() {}\n");
    let nearer = f.repo.commit("feat: a change");
    f.repo.write("ws/n/src/lib.rs", "pub fn g() {}\n");
    f.repo.commit("feat: another");
    let outcome = |base: &str| outcome_of(&run_mutants(&f, base), MUTANTS);
    assert_eq!(outcome(&nearer), "pass");
    assert_eq!(outcome(&nearer), "cached");
    assert_eq!(outcome("master"), "pass");
}
