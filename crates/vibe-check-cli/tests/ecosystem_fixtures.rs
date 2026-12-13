//! The JS/TS, Python and Go checks, end to end, against the fixture
//! repositories in `vibe-check-testkit/fixtures`.
//!
//! The fixtures are real projects that pass their pinned tools. The tools
//! here are stubs that behave like the real ones over those projects (same
//! arguments, same output formats, same exit codes) and react to one marker
//! each, so a test can turn a check red by editing the tree. The environment
//! is as hermetic as `fixture_repos.rs`: cleared, stub tools first on `PATH`,
//! `--tools path`, and a temporary `HOME` and cache.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::process::{Command, Output};

use camino::Utf8Path;
use vibe_check_testkit::{TestRepo, ToolStubs};

/// bun: runs the test script. `bun install` installs biome, as
/// `node_modules/.bin/biome` (the `project-biome` stub), only where
/// `package.json` declares `@biomejs/biome` and no `biome-not-installed`
/// marker is in the scope, and tsc, as `node_modules/.bin/tsc` (the
/// `project-tsc` stub), only where it declares `typescript` and no
/// `tsc-not-installed` marker is in the scope. Each install appends the
/// directory it ran in to `installs.log` beside the stub. `bun --no-install
/// FILE ARGS` runs FILE, as bun runs a `node_modules/.bin` script; `bun x
/// --no-install NAME`, which a run must never use, would fall back to the
/// `NAME` on `PATH`, as bun does.
const BUN: &str = r#"case "$1" in
  --version) echo "1.0.0-stub" ;;
  install)
    pwd >> "$(dirname "$0")/installs.log"
    if grep -q '"@biomejs/biome"' package.json && [ ! -e biome-not-installed ]; then
      mkdir -p node_modules/.bin && cp "$(command -v project-biome)" node_modules/.bin/biome
    fi
    if grep -q '"typescript"' package.json && [ ! -e tsc-not-installed ]; then
      mkdir -p node_modules/.bin && cp "$(command -v project-tsc)" node_modules/.bin/tsc
    fi
    exit 0 ;;
  --no-install) shift; exec "$@" ;;
  x)
    [ "$2" = --no-install ] || exit 64
    shift 2
    exec "$@" ;;
  run) exit 0 ;;
  *) exit 64 ;;
esac"#;

/// tsc, as the project's install provides it: reports `const x: number =
/// "…"` the way `tsc --pretty false` does. Like tsc, it checks no file from
/// a solution-style `tsconfig.json` (`"files": []`) unless in build mode
/// (`-b`), which checks every referenced project.
const PROJECT_TSC: &str = r#"if [ "$1" = "--version" ]; then echo "Version 5.9.3"; exit 0; fi
dirs=src
case " $* " in
  *" -b "*) dirs=packages ;;
  *) grep -q '"files": \[\]' tsconfig.json && exit 0 ;;
esac
found=$(grep -rln --include='*.ts' 'number = "' $dirs | sort)
[ -z "$found" ] && exit 0
for f in $found; do echo "$f(1,7): error TS2322: Type 'string' is not assignable to type 'number'."; done
exit 2"#;

/// A `tsc` on `PATH`, as a mise shim would put there: a run must never
/// reach it.
const PATH_TSC: &str = r#"echo "tsc from PATH ran" >&2; exit 0"#;

/// The version the tool map's biome stub prints.
const TOOL_MAP_BIOME: &str = "Version: stub";

/// The version the project's own install of biome prints: the `BIOME` stub
/// installed into `node_modules/.bin` by `bun install`.
const PROJECT_BIOME: &str = "Version: 2.3.11";

/// biome: `debugger` in a `.ts` file is an error, reported by absolute path
/// as `--reporter=github` does.
const BIOME: &str = r#"if [ "$1" = "--version" ]; then echo "Version: stub"; exit 0; fi
found=$(grep -rln --include='*.ts' debugger . | sed 's|^\./||' | sort)
[ -z "$found" ] && exit 0
for f in $found; do
  echo "::error title=lint/suspicious/noDebugger,file=$(pwd)/$f,line=1,endLine=1,col=1,endColumn=9::This is an unexpected use of the debugger statement."
done
exit 1"#;

/// uv: `uv sync` makes an empty `.venv`, appending the directory it ran in
/// to `syncs.log` beside the stub, and `uv run` errors without one. It
/// type-checks clean, and as `uv run pytest` fails every test file
/// containing `assert False`.
const UV: &str = r#"case "$1" in
  --version) echo "uv 0.0.0-stub" ;;
  sync)
    pwd >> "$(dirname "$0")/syncs.log"
    mkdir -p .venv ;;
  run)
    [ -d .venv ] || { echo "error: no .venv: uv sync did not run" >&2; exit 2; }
    [ "$2" = "pytest" ] || exit 0
    found=$(grep -rl 'assert False' tests | sort)
    [ -z "$found" ] && { echo "1 passed"; exit 0; }
    for f in $found; do echo "FAILED $f::test_broken - assert False"; done
    exit 1 ;;
  *) exit 64 ;;
esac"#;

/// ruff: everything is formatted, and `ruff check` reports each `.py` file
/// with an `import os` line by absolute path, as `--output-format json`
/// does. A `ruff-broken` file at the root makes `ruff check` fail with no
/// output, as a run that could not read the project does.
const RUFF: &str = r#"if [ "$1" = "--version" ]; then echo "ruff 0.0.0-stub"; exit 0; fi
if [ "$1" = "check" ]; then
  [ -e ruff-broken ] && exit 2
  found=$(grep -rlx --include='*.py' 'import os' . | sed 's|^\./||' | sort)
  if [ -n "$found" ]; then
    sep='['
    for f in $found; do
      printf '%s{"code":"F401","message":"`os` imported but unused","filename":"%s/%s","location":{"row":1,"column":8}}' "$sep" "$(pwd)" "$f"
      sep=','
    done
    echo ']'
    exit 1
  fi
fi
echo '[]'"#;

/// go: `go test` fails when a test named `TestBroken` exists.
const GO: &str = r#"case "$1" in
  version) echo "go version go0.0.0-stub" ;;
  test)
    if grep -rq 'func TestBroken' .; then
      printf -- '--- FAIL: TestBroken (0.00s)\nFAIL\nFAIL\t%s/calc\t0.01s\nFAIL\n' "$(sed -n 's/^module //p' go.mod)"
      exit 1
    fi
    echo "ok"; exit 0 ;;
  *) exit 64 ;;
esac"#;

/// gofmt: everything is formatted.
const GOFMT: &str = "exit 0";

/// golangci-lint: no issues.
const GOLANGCI_LINT: &str = r#"if [ "$1" = "--version" ]; then echo "golangci-lint has version stub"; exit 0; fi
echo '{"Issues":[]}'"#;

/// govulncheck: exits 0 under `-format json` whatever it finds, as the real
/// one does, and reports a called vulnerability when `go.mod` requires the
/// affected `golang.org/x/text`.
const GOVULNCHECK: &str = r#"if [ "$1" = "-version" ]; then echo "Scanner: govulncheck@stub"; exit 0; fi
echo '{"config":{"protocol_version":"v1.0.0","scanner_name":"govulncheck"}}'
if grep -q 'golang.org/x/text v0.3.5' go.mod; then
  echo '{"finding":{"osv":"GO-2021-0113","fixed_version":"v0.3.7","trace":[{"module":"golang.org/x/text","version":"v0.3.5","package":"golang.org/x/text/language","function":"Parse"}]}}'
fi
exit 0"#;

/// A requirement on a `golang.org/x/text` with a vulnerability the code calls.
const VULNERABLE: &str = "\nrequire golang.org/x/text v0.3.5\n";

struct Fixture {
    repo: TestRepo,
    stubs: ToolStubs,
    home: tempfile::TempDir,
    /// `PATH` for the run: the stubs, then the host's `/usr/bin:/bin`
    /// unless [`Fixture::without_host_path`] narrowed it.
    path: String,
    /// `TMPDIR` for the run, where [`Fixture::symlinked_tmpdir`] set one.
    tmpdir: Option<camino::Utf8PathBuf>,
}

impl Fixture {
    /// The fixture repository `name`, committed on `master`, with every
    /// stub tool installed.
    fn new(name: &str) -> Self {
        let mut repo = TestRepo::init();
        repo.copy_fixture(name);
        repo.commit("chore: fixture");
        let stubs = ToolStubs::new();
        for (tool, body) in [
            ("bun", BUN),
            ("biome", BIOME),
            ("uv", UV),
            ("ruff", RUFF),
            ("go", GO),
            ("gofmt", GOFMT),
            ("golangci-lint", GOLANGCI_LINT),
            ("govulncheck", GOVULNCHECK),
            ("project-tsc", PROJECT_TSC),
            ("tsc", PATH_TSC),
        ] {
            stubs.add(tool, body);
        }
        stubs.add(
            "project-biome",
            &BIOME.replace(TOOL_MAP_BIOME, PROJECT_BIOME),
        );
        let path = stubs.path();
        Self {
            repo,
            stubs,
            home: tempfile::tempdir().unwrap(),
            path,
            tmpdir: None,
        }
    }

    /// The fixture `name` with `config` appended to its `vibe-check.toml`,
    /// committed on `master`.
    fn configured(name: &str, config: &str) -> Self {
        let mut f = Self::new(name);
        let toml = std::fs::read_to_string(f.repo.root().join("vibe-check.toml")).unwrap();
        f.repo.write("vibe-check.toml", format!("{toml}{config}"));
        f.repo.commit("chore: configure");
        f
    }

    /// Run with `TMPDIR` reached through a symlink, as on a host whose
    /// temporary directory is linked elsewhere (macOS's `/var` is
    /// `/private/var`): the merge-base checkout is made under it, and the
    /// tools there report real paths.
    fn symlinked_tmpdir(&mut self) {
        let home = Utf8Path::from_path(self.home.path()).unwrap();
        let real = home.join("real-tmp");
        std::fs::create_dir(&real).unwrap();
        let link = home.join("tmp");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        self.tmpdir = Some(link);
    }

    /// Narrow `PATH` to the stub directory alone, with links to the few
    /// host utilities the stubs and vibe-check call. A host that installs a
    /// toolchain in `/usr/bin` (GitHub's Ubuntu runners ship Go there) would
    /// otherwise stand in for a stub a test removed.
    fn without_host_path(&mut self) {
        for tool in ["git", "grep", "sed", "sort"] {
            let host = ["/usr/bin", "/bin"]
                .iter()
                .map(|dir| Utf8Path::new(dir).join(tool))
                .find(|candidate| candidate.exists())
                .unwrap_or_else(|| panic!("no host {tool} in /usr/bin or /bin"));
            std::os::unix::fs::symlink(host, self.stubs.dir().join(tool)).unwrap();
        }
        self.path = self.stubs.dir().to_string();
    }

    fn vibe_check(&self, args: &[&str]) -> Output {
        let home = Utf8Path::from_path(self.home.path()).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_vibe-check"));
        command
            .env_clear()
            .env("PATH", &self.path)
            .env("HOME", home.as_str())
            .env("XDG_CACHE_HOME", home.join("cache").as_str());
        if let Some(tmpdir) = &self.tmpdir {
            command.env("TMPDIR", tmpdir.as_str());
        }
        command
            .current_dir(self.repo.root())
            .args(args)
            .output()
            .unwrap()
    }

    /// `vibe-check run ARGS --tools path --format json`, as its report.
    fn run(&self, args: &[&str]) -> (i32, serde_json::Value) {
        let mut all = vec!["run"];
        all.extend_from_slice(args);
        all.extend_from_slice(&["--tools", "path", "--format", "json"]);
        let out = self.vibe_check(&all);
        let report = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "not JSON ({e}): {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (out.status.code().expect("exited normally"), report)
    }
}

/// Instance id to outcome.
fn outcomes(report: &serde_json::Value) -> BTreeMap<String, String> {
    report["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["id"].as_str().unwrap().to_owned(),
                r["outcome"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn result<'a>(report: &'a serde_json::Value, id: &str) -> &'a serde_json::Value {
    report["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .unwrap_or_else(|| panic!("no {id} in {report}"))
}

/// `(path, rule, pre_existing)` of each finding of a result.
fn findings(result: &serde_json::Value) -> Vec<(String, String, bool)> {
    result["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["path"].as_str().unwrap_or("-").to_owned(),
                f["rule"].as_str().unwrap_or("-").to_owned(),
                f["pre_existing"].as_bool().unwrap(),
            )
        })
        .collect()
}

#[test]
fn each_fixture_plans_its_ecosystems_checks_in_its_scopes() {
    let expected: [(&str, &[&str]); 4] = [
        ("js", &["js.biome", "js.install", "js.test", "js.typecheck"]),
        (
            "python",
            &[
                "python.format",
                "python.lint",
                "python.sync",
                "python.test",
                "python.typecheck",
            ],
        ),
        ("go", &["go.fmt", "go.lint", "go.test", "go.vuln"]),
        (
            "mixed",
            &[
                "go.fmt@api",
                "go.lint@api",
                "go.test@api",
                "go.vuln@api",
                "js.biome@web",
                "js.install@web",
                "js.test@web",
                "js.typecheck@web",
                "python.format@tools",
                "python.lint@tools",
                "python.sync@tools",
                "python.test@tools",
            ],
        ),
    ];
    for (name, ids) in expected {
        let f = Fixture::new(name);
        let out = f.vibe_check(&["plan", "--format", "json"]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let plan: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let planned: Vec<String> = plan
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                let check = p["def"]["check"].as_str().unwrap();
                match p["def"]["scope"].as_str().unwrap() {
                    "." => check.to_owned(),
                    scope => format!("{check}@{scope}"),
                }
            })
            .collect();
        assert_eq!(planned, ids, "{name}");
    }
}

#[test]
fn each_clean_fixture_passes_every_check() {
    for name in ["js", "python", "go", "mixed"] {
        let f = Fixture::new(name);
        let (code, report) = f.run(&["--no-cache"]);
        let outcomes = outcomes(&report);
        assert_eq!(code, 0, "{name}: {report}");
        assert!(!outcomes.is_empty(), "{name}");
        assert!(
            outcomes.values().all(|o| o == "pass"),
            "{name}: {outcomes:?}"
        );
    }
}

#[test]
fn js_lint_and_type_errors_block_with_located_findings() {
    let f = Fixture::new("js");
    f.repo.write(
        "src/index.ts",
        "export function add(a: number, b: number): number {\n\tdebugger;\n\treturn a + b;\n}\nconst x: number = \"s\";\n",
    );
    let (code, report) = f.run(&["--no-cache"]);
    assert_eq!(code, 1, "{report}");
    let biome = result(&report, "js.biome");
    assert_eq!(biome["outcome"], "fail");
    assert_eq!(
        findings(biome),
        [(
            "src/index.ts".to_owned(),
            "lint/suspicious/noDebugger".to_owned(),
            false
        )]
    );
    let tsc = result(&report, "js.typecheck");
    assert_eq!(tsc["outcome"], "fail");
    assert_eq!(
        findings(tsc),
        [("src/index.ts".to_owned(), "TS2322".to_owned(), false)]
    );
    assert_eq!(result(&report, "js.test")["outcome"], "pass");
    // The project's install of tsc ran, at the version it pins.
    assert_eq!(tsc["tools"]["typescript"], "Version 5.9.3", "{tsc}");
}

#[test]
fn a_tsc_the_install_did_not_provide_is_an_error_naming_the_install_not_the_one_on_path() {
    let mut f = Fixture::new("js");
    f.repo.write("tsc-not-installed", "");
    f.repo.commit("test: an install that leaves tsc out");
    // A tsc is on PATH, where a package manager's exec would find it.
    assert!(f.stubs.dir().join("tsc").is_file());
    let (code, report) = f.run(&["--no-cache"]);
    assert_eq!(code, 1, "{report}");
    assert_eq!(result(&report, "js.install")["outcome"], "pass");
    let tsc = result(&report, "js.typecheck");
    assert_eq!(tsc["outcome"], "error", "{tsc}");
    let summary = tsc["summary"].as_str().unwrap();
    assert_eq!(
        summary,
        "`js.typecheck` runs only the project's own tsc (from typescript), but no \
         `node_modules/.bin/tsc` is installed in `.` or a directory above it: `js.install` \
         did not provide it. No other tsc is run in its place: declare typescript in the \
         scope's package.json so that its install provides it"
    );
    // bun, which would run it, was probed; no tsc ran.
    assert_eq!(
        tools(tsc),
        BTreeMap::from([("bun".to_owned(), "1.0.0-stub".to_owned())])
    );
}

/// A solution-style `tsconfig.json`, as `tsc --init` and Vite write it, over
/// one referenced project.
const SOLUTION_TSCONFIG: &str = "{\n  // Checks nothing itself.\n  \"files\": [],\n  \
     \"references\": [{ \"path\": \"./packages/app\" },],\n}\n";

#[test]
fn a_type_error_in_a_project_a_solution_tsconfig_references_blocks() {
    let f = Fixture::new("js");
    f.repo.write("tsconfig.json", SOLUTION_TSCONFIG);
    f.repo.write(
        "packages/app/tsconfig.json",
        "{\"compilerOptions\": {\"composite\": true, \"strict\": true}}\n",
    );
    f.repo
        .write("packages/app/index.ts", "export const x: number = 1;\n");
    let (code, report) = f.run(&["--no-cache"]);
    assert_eq!(code, 0, "{report}");
    assert_eq!(result(&report, "js.typecheck")["outcome"], "pass");

    // tsc --noEmit would check no file here and pass; build mode checks the
    // referenced project.
    f.repo
        .write("packages/app/index.ts", "export const x: number = \"s\";\n");
    let (code, report) = f.run(&["--no-cache"]);
    assert_eq!(code, 1, "{report}");
    let tsc = result(&report, "js.typecheck");
    assert_eq!(tsc["outcome"], "fail");
    assert_eq!(
        findings(tsc),
        [(
            "packages/app/index.ts".to_owned(),
            "TS2322".to_owned(),
            false
        )]
    );
}

#[test]
fn a_tsconfig_that_cannot_be_read_blocks_rather_than_passing() {
    let f = Fixture::new("js");
    f.repo
        .write("tsconfig.json", "{ \"files\": [], \"references\": [\n");
    let (code, report) = f.run(&["--no-cache"]);
    assert_eq!(code, 1, "{report}");
    let tsc = result(&report, "js.typecheck");
    assert_eq!(tsc["outcome"], "error");
    let summary = tsc["summary"].as_str().unwrap();
    assert!(summary.contains("cannot read `tsconfig.json`"), "{summary}");
}

#[test]
fn a_tsconfig_with_references_extending_a_package_blocks_rather_than_passing() {
    // Its inputs come from a base vibe-check does not follow, so whether tsc
    // checks any file from it cannot be told.
    let f = Fixture::new("js");
    f.repo.write(
        "tsconfig.json",
        "{\"extends\": \"@acme/tsconfig/solution.json\", \
         \"references\": [{\"path\": \"./packages/app\"}]}\n",
    );
    let (code, report) = f.run(&["--no-cache"]);
    assert_eq!(code, 1, "{report}");
    let tsc = result(&report, "js.typecheck");
    assert_eq!(tsc["outcome"], "error");
    let summary = tsc["summary"].as_str().unwrap();
    assert!(
        summary.contains("cannot tell which files `tsconfig.json` gives tsc"),
        "{summary}"
    );
}

#[test]
fn a_failing_pytest_test_blocks_and_names_its_file() {
    let f = Fixture::new("python");
    f.repo.write(
        "tests/test_broken.py",
        "def test_broken() -> None:\n    assert False\n",
    );
    let (code, report) = f.run(&["--no-cache"]);
    assert_eq!(code, 1, "{report}");
    let test = result(&report, "python.test");
    assert_eq!(test["outcome"], "fail");
    assert_eq!(
        findings(test),
        [(
            "tests/test_broken.py".to_owned(),
            "failed".to_owned(),
            false
        )]
    );
}

#[test]
fn a_failing_go_test_blocks_and_names_its_package() {
    let f = Fixture::new("go");
    f.repo.write(
        "calc/broken_test.go",
        "package calc\n\nimport \"testing\"\n\nfunc TestBroken(t *testing.T) { t.Fatal(\"broken\") }\n",
    );
    let (code, report) = f.run(&["--no-cache"]);
    assert_eq!(code, 1, "{report}");
    let test = result(&report, "go.test");
    assert_eq!(test["outcome"], "fail");
    assert_eq!(
        findings(test),
        [("-".to_owned(), "example.com/fixture/calc".to_owned(), false)]
    );
}

#[test]
fn a_missing_go_toolchain_blocks_rather_than_passing() {
    let mut f = Fixture::new("go");
    f.without_host_path();
    std::fs::remove_file(f.stubs.dir().join("go")).unwrap();
    let (code, report) = f.run(&["--no-cache"]);
    assert_eq!(code, 1, "{report}");
    let outcomes = outcomes(&report);
    assert_eq!(outcomes["go.fmt"], "error");
    assert_eq!(outcomes["go.test"], "error");
}

#[test]
fn a_called_vulnerability_already_on_the_merge_base_is_pre_existing() {
    let mut f = Fixture::new("go");
    let go_mod = std::fs::read_to_string(f.repo.root().join("go.mod")).unwrap();
    f.repo.write("go.mod", format!("{go_mod}{VULNERABLE}"));
    f.repo.commit("build: an affected dependency on master");
    f.repo.branch("feature");
    f.repo.write("README.md", "unrelated\n");
    f.repo.commit("docs: unrelated");
    let (code, report) = f.run(&["--base", "master", "--no-cache"]);
    assert_eq!(code, 0, "{report}");
    let vuln = result(&report, "go.vuln");
    assert_eq!(vuln["outcome"], "pre-existing");
    assert_eq!(
        findings(vuln),
        [("go.mod".to_owned(), "GO-2021-0113".to_owned(), true)]
    );
}

#[test]
fn a_called_vulnerability_the_pull_request_adds_blocks() {
    let mut f = Fixture::new("go");
    f.repo.branch("feature");
    let go_mod = std::fs::read_to_string(f.repo.root().join("go.mod")).unwrap();
    f.repo.write("go.mod", format!("{go_mod}{VULNERABLE}"));
    f.repo.commit("build: an affected dependency");
    let (code, report) = f.run(&["--base", "master", "--no-cache"]);
    assert_eq!(code, 1, "{report}");
    let vuln = result(&report, "go.vuln");
    assert_eq!(vuln["outcome"], "fail");
    assert_eq!(
        findings(vuln),
        [("go.mod".to_owned(), "GO-2021-0113".to_owned(), false)]
    );
}

#[test]
fn a_finding_in_one_scope_blocks_only_that_scope() {
    let f = Fixture::new("mixed");
    let index = std::fs::read_to_string(f.repo.root().join("web/src/index.ts")).unwrap();
    f.repo
        .write("web/src/index.ts", format!("{index}debugger;\n"));
    let (code, report) = f.run(&["--no-cache"]);
    assert_eq!(code, 1, "{report}");
    let failing: Vec<String> = outcomes(&report)
        .into_iter()
        .filter(|(_, o)| o != "pass")
        .map(|(id, o)| format!("{id}={o}"))
        .collect();
    assert_eq!(failing, ["js.biome@web=fail"]);
    assert_eq!(
        findings(result(&report, "js.biome@web")),
        [(
            "web/src/index.ts".to_owned(),
            "lint/suspicious/noDebugger".to_owned(),
            false
        )]
    );
}

#[test]
fn an_untouched_scope_is_served_from_the_cache() {
    let mut f = Fixture::new("mixed");
    // As a JS project does: the install's `node_modules` (here, `web`'s
    // tsc) is no input of any check.
    f.repo.write(".gitignore", "node_modules/\n");
    f.repo.commit("chore: ignore node_modules");
    let (code, first) = f.run(&[]);
    assert_eq!(code, 0, "{first}");
    assert!(outcomes(&first).values().all(|o| o == "pass"), "{first}");

    // Nothing changed: every cacheable check is served from the cache, and
    // the vulnerability scan, whose database moves without the tree, runs.
    let (_, second) = f.run(&[]);
    for (id, outcome) in outcomes(&second) {
        let want = if id == "go.vuln@api" {
            "pass"
        } else {
            "cached"
        };
        assert_eq!(outcome, want, "{id}");
    }

    // A change in `web` re-runs the checks that read it. gofmt in the other
    // scope reads only its own Go files, so it stays cached; installs, type
    // checks and tests read the whole repository (a path dependency may
    // point anywhere), and so does ruff (an `extend` may name any path), so
    // they run again.
    let index = std::fs::read_to_string(f.repo.root().join("web/src/index.ts")).unwrap();
    f.repo.write(
        "web/src/index.ts",
        format!("{index}export const one = 1;\n"),
    );
    let (code, third) = f.run(&[]);
    assert_eq!(code, 0, "{third}");
    let cached: Vec<String> = outcomes(&third)
        .into_iter()
        .filter(|(_, o)| o == "cached")
        .map(|(id, _)| id)
        .collect();
    assert_eq!(cached, ["go.fmt@api"]);
    assert_eq!(result(&third, "js.biome@web")["outcome"], "pass");
}

#[test]
fn a_fresh_checkout_serves_project_tools_from_the_cache_and_installs_once_the_tree_changes() {
    let mut f = Fixture::new("js");
    declare_biome(&mut f);
    f.repo.write(".gitignore", "node_modules/\n");
    f.repo.commit("chore: ignore node_modules");
    let installs = || {
        std::fs::read_to_string(f.stubs.dir().join("installs.log"))
            .unwrap_or_default()
            .lines()
            .count()
    };
    let (code, first) = f.run(&[]);
    assert_eq!(code, 0, "{first}");
    assert!(outcomes(&first).values().all(|o| o == "pass"), "{first}");
    assert_eq!(installs(), 1);

    // A fresh checkout with the result cache restored, as in CI: no
    // `node_modules`, and the install is served from the cache, so it
    // provides none. The project's tools are served from the cache too,
    // naming the version their run's entry reported.
    std::fs::remove_dir_all(f.repo.root().join("node_modules")).unwrap();
    let (code, second) = f.run(&[]);
    assert_eq!(code, 0, "{second}");
    assert!(
        outcomes(&second).values().all(|o| o == "cached"),
        "{second}"
    );
    assert_eq!(installs(), 1);
    assert!(!f.repo.root().join("node_modules").exists());
    let tsc = result(&second, "js.typecheck");
    assert_eq!(tsc["tools"]["typescript"], "Version 5.9.3", "{tsc}");
    let biome = result(&second, "js.biome");
    assert_eq!(biome["tools"]["@biomejs/biome"], PROJECT_BIOME, "{biome}");

    // A change: the install runs, and each tool runs its installed entry.
    let index = std::fs::read_to_string(f.repo.root().join("src/index.ts")).unwrap();
    f.repo
        .write("src/index.ts", format!("{index}export const one = 1;\n"));
    let (code, third) = f.run(&[]);
    assert_eq!(code, 0, "{third}");
    assert!(outcomes(&third).values().all(|o| o == "pass"), "{third}");
    assert_eq!(installs(), 2);
    let tsc = result(&third, "js.typecheck");
    assert_eq!(tsc["tools"]["typescript"], "Version 5.9.3", "{tsc}");
    let biome = result(&third, "js.biome");
    assert_eq!(biome["tools"]["@biomejs/biome"], PROJECT_BIOME, "{biome}");
}

/// Lines in the log `name` a stub appends to, beside it.
fn log_lines(f: &Fixture, name: &str) -> usize {
    std::fs::read_to_string(f.stubs.dir().join(name))
        .unwrap_or_default()
        .lines()
        .count()
}

#[test]
fn a_fresh_checkout_runs_the_install_when_a_check_that_requires_it_misses_the_cache() {
    let mut f = Fixture::new("js");
    let index = std::fs::read_to_string(f.repo.root().join("src/index.ts")).unwrap();
    f.repo
        .write("src/index.ts", format!("{index}const x: number = \"s\";\n"));
    f.repo.commit("feat: a type error");
    let (code, first) = f.run(&[]);
    assert_eq!(code, 1, "{first}");
    assert_eq!(result(&first, "js.install")["outcome"], "pass");
    assert_eq!(result(&first, "js.typecheck")["outcome"], "fail");
    assert_eq!(log_lines(&f, "installs.log"), 1);

    // A re-run in a fresh checkout with the result cache restored: the
    // install's pass is cached, the failed type check's is not, so the
    // install runs again and the type check reads what it installed.
    std::fs::remove_dir_all(f.repo.root().join("node_modules")).unwrap();
    let (code, second) = f.run(&[]);
    assert_eq!(code, 1, "{second}");
    assert_eq!(result(&second, "js.install")["outcome"], "pass", "{second}");
    assert_eq!(log_lines(&f, "installs.log"), 2);
    let tsc = result(&second, "js.typecheck");
    assert_eq!(tsc["outcome"], "fail", "{tsc}");
    assert_eq!(
        findings(tsc),
        [("src/index.ts".to_owned(), "TS2322".to_owned(), false)]
    );
    // The test script passed the first time, so it is still served cached.
    assert_eq!(result(&second, "js.test")["outcome"], "cached");
}

#[test]
fn a_fresh_checkout_runs_the_sync_when_a_check_that_requires_it_misses_the_cache() {
    let mut f = Fixture::new("python");
    f.repo.write(
        "tests/test_broken.py",
        "def test_broken() -> None:\n    assert False\n",
    );
    f.repo.commit("test: a failing test");
    let (code, first) = f.run(&[]);
    assert_eq!(code, 1, "{first}");
    assert_eq!(result(&first, "python.sync")["outcome"], "pass");
    assert_eq!(result(&first, "python.test")["outcome"], "fail");
    assert_eq!(log_lines(&f, "syncs.log"), 1);

    // As above, with no `.venv`: the sync runs again, so pytest runs in
    // the environment it made.
    std::fs::remove_dir_all(f.repo.root().join(".venv")).unwrap();
    let (code, second) = f.run(&[]);
    assert_eq!(code, 1, "{second}");
    assert_eq!(
        result(&second, "python.sync")["outcome"],
        "pass",
        "{second}"
    );
    assert_eq!(log_lines(&f, "syncs.log"), 2);
    let test = result(&second, "python.test");
    assert_eq!(test["outcome"], "fail", "{test}");
    assert_eq!(
        findings(test),
        [(
            "tests/test_broken.py".to_owned(),
            "failed".to_owned(),
            false
        )]
    );
    assert_eq!(result(&second, "python.typecheck")["outcome"], "cached");
}

/// `src/index.ts` with a `debugger` statement biome reports.
const DEBUGGER_TS: &str =
    "export function add(a: number, b: number): number {\n\tdebugger;\n\treturn a + b;\n}\n";

#[test]
fn a_biome_finding_already_on_the_merge_base_is_pre_existing_under_a_symlinked_tmpdir() {
    let mut f = Fixture::configured("js", "\n[baseline]\n\"js.biome\" = true\n");
    f.symlinked_tmpdir();
    f.repo.write("src/index.ts", DEBUGGER_TS);
    f.repo.commit("feat: a debugger statement on master");
    f.repo.branch("feature");
    f.repo.write("README.md", "unrelated\n");
    f.repo.commit("docs: unrelated");
    let (code, report) = f.run(&["--base", "master", "--no-cache"]);
    assert_eq!(code, 0, "{report}");
    let biome = result(&report, "js.biome");
    assert_eq!(biome["outcome"], "pre-existing", "{biome}");
    assert_eq!(
        findings(biome),
        [(
            "src/index.ts".to_owned(),
            "lint/suspicious/noDebugger".to_owned(),
            true
        )]
    );

    // A second one the pull request adds blocks, and the summary says the
    // baseline ran and what it matched.
    f.repo.write("src/other.ts", "debugger;\n");
    f.repo.commit("feat: another debugger statement");
    let (code, report) = f.run(&["--base", "master", "--no-cache"]);
    assert_eq!(code, 1, "{report}");
    let biome = result(&report, "js.biome");
    assert_eq!(biome["outcome"], "fail", "{biome}");
    let summary = biome["summary"].as_str().unwrap();
    assert!(
        summary.contains("baseline ran: 1 of 2 finding(s) already on the merge base"),
        "{summary}"
    );
    assert_eq!(
        findings(biome),
        [
            (
                "src/index.ts".to_owned(),
                "lint/suspicious/noDebugger".to_owned(),
                true
            ),
            (
                "src/other.ts".to_owned(),
                "lint/suspicious/noDebugger".to_owned(),
                false
            ),
        ]
    );
}

#[test]
fn a_ruff_finding_already_on_the_merge_base_is_pre_existing_under_a_symlinked_tmpdir() {
    let mut f = Fixture::configured("python", "\n[baseline]\n\"python.lint\" = true\n");
    f.symlinked_tmpdir();
    f.repo.write("src/fixture_py/io.py", "import os\n");
    f.repo.commit("feat: an unused import on master");
    f.repo.branch("feature");
    f.repo.write("README.md", "unrelated\n");
    f.repo.commit("docs: unrelated");
    let (code, report) = f.run(&["--base", "master", "--no-cache"]);
    assert_eq!(code, 0, "{report}");
    let lint = result(&report, "python.lint");
    assert_eq!(lint["outcome"], "pre-existing", "{lint}");
    assert_eq!(
        findings(lint),
        [("src/fixture_py/io.py".to_owned(), "F401".to_owned(), true)]
    );
}

#[test]
fn a_merge_base_run_that_fails_with_no_finding_leaves_the_baseline_unavailable() {
    // As in a merge base that cannot build because a submodule it needs is
    // not checked out there: its run fails, and nothing in its output says
    // which head findings are old.
    let mut f = Fixture::configured("python", "\n[baseline]\n\"python.lint\" = true\n");
    f.repo.write("src/fixture_py/io.py", "import os\n");
    f.repo.write("ruff-broken", "");
    f.repo
        .commit("feat: an unused import on a master ruff cannot read");
    f.repo.branch("feature");
    f.repo.remove("ruff-broken");
    f.repo.commit("fix: let ruff read the project");
    let (code, report) = f.run(&["--base", "master", "--no-cache"]);
    assert_eq!(code, 1, "{report}");
    let lint = result(&report, "python.lint");
    assert_eq!(lint["outcome"], "error", "{lint}");
    let summary = lint["summary"].as_str().unwrap();
    assert!(
        summary.contains(
            "baseline unavailable: the merge base run failed with no finding read from its output"
        ),
        "{summary}"
    );
    assert_eq!(
        findings(lint),
        [("src/fixture_py/io.py".to_owned(), "F401".to_owned(), false)]
    );
}

/// Declare `@biomejs/biome` as a devDependency of the fixture's package.
fn declare_biome(f: &mut Fixture) {
    let manifest = std::fs::read_to_string(f.repo.root().join("package.json")).unwrap();
    let declared = manifest.replace(
        "\"typescript\": \"5.9.3\"",
        "\"@biomejs/biome\": \"2.3.11\",\n\t\t\"typescript\": \"5.9.3\"",
    );
    assert_ne!(declared, manifest);
    f.repo.write("package.json", declared);
    f.repo.commit("build: pin biome in the lockfile");
}

/// Each tool a result reports it ran, to its version.
fn tools(result: &serde_json::Value) -> BTreeMap<String, String> {
    result["tools"]
        .as_object()
        .unwrap_or_else(|| panic!("no tools in {result}"))
        .iter()
        .map(|(tool, version)| (tool.clone(), version.as_str().unwrap().to_owned()))
        .collect()
}

#[test]
fn biome_runs_from_the_tool_map_unless_the_package_declares_it() {
    let mut f = Fixture::new("js");
    let (code, report) = f.run(&["--no-cache"]);
    assert_eq!(code, 0, "{report}");
    let biome = result(&report, "js.biome");
    assert_eq!(biome["outcome"], "pass", "{biome}");
    assert_eq!(
        tools(biome),
        BTreeMap::from([("biome".to_owned(), TOOL_MAP_BIOME.to_owned())])
    );

    declare_biome(&mut f);
    // The project's install passes, and a second run hits the cache.
    for outcome in ["pass", "cached"] {
        let (code, report) = f.run(&["--check", "js.biome"]);
        assert_eq!(code, 0, "{report}");
        let biome = result(&report, "js.biome");
        assert_eq!(biome["outcome"], outcome, "{biome}");
        assert_eq!(tools(biome)["@biomejs/biome"], PROJECT_BIOME);
    }
    f.repo.write("src/index.ts", DEBUGGER_TS);
    f.repo.commit("feat: a debugger statement");
    let (code, report) = f.run(&["--no-cache"]);
    assert_eq!(code, 1, "{report}");
    let biome = result(&report, "js.biome");
    assert_eq!(biome["outcome"], "fail", "{biome}");
    assert_eq!(
        findings(biome),
        [(
            "src/index.ts".to_owned(),
            "lint/suspicious/noDebugger".to_owned(),
            false
        )]
    );
    // The project's install ran, through bun, at the version it pins; the
    // tool map's biome did not.
    assert_eq!(
        tools(biome),
        BTreeMap::from([
            ("@biomejs/biome".to_owned(), PROJECT_BIOME.to_owned()),
            ("bun".to_owned(), "1.0.0-stub".to_owned()),
        ])
    );
}

#[test]
fn a_declared_biome_the_install_did_not_provide_is_an_error_not_the_tool_maps() {
    let mut f = Fixture::new("js");
    declare_biome(&mut f);
    f.repo.write("biome-not-installed", "");
    f.repo.commit("test: an install that leaves biome out");
    // The tool map's biome stub is on PATH, where a package manager's exec
    // would find it.
    assert!(f.stubs.dir().join("biome").is_file());
    let (code, report) = f.run(&["--no-cache"]);
    assert_eq!(code, 1, "{report}");
    assert_eq!(result(&report, "js.install")["outcome"], "pass");
    let biome = result(&report, "js.biome");
    assert_eq!(biome["outcome"], "error", "{biome}");
    let summary = biome["summary"].as_str().unwrap();
    assert_eq!(
        summary,
        "`package.json` declares @biomejs/biome, but no `node_modules/.bin/biome` is installed \
         in `.` or a directory above it: `js.install` did not provide it. The project's \
         lockfile pins its version, so the tool map's is not run in its place"
    );
    // bun, which would run it, was probed; no biome ran.
    assert_eq!(
        tools(biome),
        BTreeMap::from([("bun".to_owned(), "1.0.0-stub".to_owned())])
    );
}

#[test]
fn a_declared_biome_linked_out_of_node_modules_is_an_error() {
    let mut f = Fixture::new("js");
    declare_biome(&mut f);
    f.repo.write("biome-not-installed", "");
    f.repo.commit("test: an install that leaves biome out");
    let bin = f.repo.root().join("node_modules/.bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(f.stubs.dir().join("biome"), bin.join("biome")).unwrap();
    let (_, report) = f.run(&["--no-cache", "--check", "js.biome"]);
    let biome = result(&report, "js.biome");
    assert_eq!(biome["outcome"], "error", "{biome}");
    let summary = biome["summary"].as_str().unwrap();
    assert!(
        summary.starts_with(
            "`package.json` declares @biomejs/biome, but its installed entry cannot be run: \
             node_modules/.bin/biome: resolves outside the repository's node_modules"
        ),
        "{summary}"
    );
}

#[test]
fn a_package_json_that_cannot_be_read_stops_biome_rather_than_run_the_tool_maps() {
    let mut f = Fixture::new("js");
    f.repo.write(
        "package.json",
        "{\"devDependencies\": [\"@biomejs/biome\"]}\n",
    );
    f.repo.commit("build: a malformed manifest");
    let (_, report) = f.run(&["--no-cache", "--check", "js.biome"]);
    let biome = result(&report, "js.biome");
    assert_eq!(biome["outcome"], "error", "{biome}");
    let summary = biome["summary"].as_str().unwrap();
    assert!(
        summary.contains("package.json: its devDependencies is not an object"),
        "{summary}"
    );
}

#[test]
fn a_declared_biome_finding_on_the_merge_base_is_pre_existing_through_the_heads_install() {
    let mut f = Fixture::configured("js", "\n[baseline]\n\"js.biome\" = true\n");
    f.symlinked_tmpdir();
    declare_biome(&mut f);
    f.repo.write("src/index.ts", DEBUGGER_TS);
    f.repo.commit("feat: a debugger statement on master");
    f.repo.branch("feature");
    f.repo.write("README.md", "unrelated\n");
    f.repo.commit("docs: unrelated");
    let (code, report) = f.run(&["--base", "master", "--no-cache"]);
    assert_eq!(code, 0, "{report}");
    let biome = result(&report, "js.biome");
    assert_eq!(biome["outcome"], "pre-existing", "{biome}");
    assert_eq!(
        findings(biome),
        [(
            "src/index.ts".to_owned(),
            "lint/suspicious/noDebugger".to_owned(),
            true
        )]
    );
    assert_eq!(tools(biome)["@biomejs/biome"], PROJECT_BIOME);
    // Removing the merge-base checkout removed the link, not the head's
    // install it pointed to.
    assert!(f.repo.root().join("node_modules/.bin/biome").is_file());
    // Only `js.install` installed, once, in the head: the merge-base run
    // installed nothing.
    let installs = std::fs::read_to_string(f.stubs.dir().join("installs.log")).unwrap();
    let head = f.repo.root().canonicalize_utf8().unwrap();
    assert_eq!(
        installs
            .lines()
            .map(|dir| Utf8Path::new(dir).canonicalize_utf8().unwrap())
            .collect::<Vec<_>>(),
        [head]
    );
}
