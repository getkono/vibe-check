//! Every builtin check against real tool output.
//!
//! `tests/fixtures/<check>/<case>/` holds the `stdout` and `stderr` the
//! check's tool printed for a failing input, captured from the pinned
//! version and with the capture directory rewritten to `/repo`, and
//! `expected`: one line per finding the check's parser must produce, as
//! `path:line [rule] message` with `-` for an absent field, followed by the
//! finding's detail, if any, one line each indented by four. Where the
//! variants of one check read different formats (`python.typecheck` under
//! mypy, pyright or ty), a case also holds `format`, the output format it
//! was captured in, and every format needs a case of its own.
//!
//! A check whose output is parsed must have at least one case, and every case
//! must yield at least one finding: a fixture of a failure that parses to
//! nothing is the silent-parser bug this test exists to catch. A check that
//! is decided by its exit code alone is listed in [`EXIT_CODE_ONLY`] with the
//! reason, so giving one a parser means removing it from there.
//!
//! After a deliberate parser change, regenerate the expectations with
//! `VIBE_CHECK_BLESS=1 cargo test -p vibe-check-runner --test builtin_fixtures`
//! and review the diff.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};

use camino::{Utf8Path, Utf8PathBuf};
use vibe_check_core::catalogue::{self, OutputFormat};
use vibe_check_core::result::Finding;
use vibe_check_runner::parse;

/// Checks with no parser, and why none is worth having.
const EXIT_CODE_ONLY: &[(&str, &str)] = &[
    (
        "js.install",
        "an install either resolves the lockfile or does not",
    ),
    (
        "js.test",
        "the package's own script, run by whatever test runner it names",
    ),
    (
        "python.sync",
        "a sync either resolves the lockfile or does not",
    ),
    (
        "rust.coverage",
        "one number against a threshold; the log says which",
    ),
    (
        "rust.semver",
        "cargo-semver-checks has no machine-readable output",
    ),
    (
        "rust.unused-deps",
        "cargo-shear has no machine-readable output",
    ),
];

/// The root the fixtures were captured under.
const ROOT: &str = "/repo";

fn fixtures() -> Utf8PathBuf {
    Utf8Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn sorted_dirs(dir: &Utf8Path) -> Vec<Utf8PathBuf> {
    let Ok(entries) = dir.read_dir_utf8() else {
        return Vec::new();
    };
    let mut out: Vec<Utf8PathBuf> = entries
        .map(|e| e.unwrap().into_path())
        .filter(|p| p.is_dir())
        .collect();
    out.sort();
    out
}

fn read(path: &Utf8Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn render(findings: &[Finding]) -> String {
    findings
        .iter()
        .map(|f| {
            let line = f.line.map_or_else(|| "-".to_owned(), |l| l.to_string());
            let detail: String = f
                .detail
                .iter()
                .flat_map(|d| d.lines())
                .map(|l| format!("    {l}\n"))
                .collect();
            format!(
                "{}:{line} [{}] {}\n{detail}",
                f.path.as_deref().unwrap_or("-"),
                f.rule.as_deref().unwrap_or("-"),
                f.message
            )
        })
        .collect()
}

/// Every output format each builtin check reads, across its variants.
/// Freshness checks and repository commands are the repository's own
/// commands, so they have no fixed output. A check only a `[[rust.leg]]` runs
/// goes by its id without the leg's name.
fn checks() -> BTreeMap<String, BTreeSet<OutputFormat>> {
    let mut out: BTreeMap<String, BTreeSet<OutputFormat>> = BTreeMap::new();
    for def in catalogue::every_variant() {
        if !def.check.starts_with("repo.freshness.") && !def.check.starts_with("repo.command.") {
            let id = def.check.split('#').next().unwrap().to_owned();
            out.entry(id).or_default().insert(def.output);
        }
    }
    out
}

fn format_named(name: &str) -> Option<OutputFormat> {
    checks()
        .into_values()
        .flatten()
        .find(|f| f.as_str() == name)
}

#[test]
fn every_parsed_check_matches_its_fixtures() {
    let bless = std::env::var_os("VIBE_CHECK_BLESS").is_some();
    let mut failures = Vec::new();
    for (id, formats) in checks() {
        let parsed: BTreeSet<OutputFormat> = formats
            .iter()
            .copied()
            .filter(|f| *f != OutputFormat::ExitCode)
            .collect();
        if parsed.is_empty() {
            continue;
        }
        let mut covered = BTreeSet::new();
        for case in sorted_dirs(&fixtures().join(&id)) {
            let format = match read(&case.join("format")).trim() {
                "" if parsed.len() == 1 => parsed.first().copied(),
                "" => {
                    failures.push(format!(
                        "{case}: {id} reads several formats; name this case's in `format`"
                    ));
                    continue;
                }
                name => format_named(name).filter(|f| parsed.contains(f)),
            };
            let Some(format) = format else {
                failures.push(format!("{case}: `format` names no format {id} reads"));
                continue;
            };
            covered.insert(format);
            let found = parse::findings(
                format,
                &id,
                Utf8Path::new(ROOT),
                Utf8Path::new("."),
                read(&case.join("stdout")).as_bytes(),
                read(&case.join("stderr")).as_bytes(),
            );
            if found.is_empty() {
                failures.push(format!("{case}: the parser found nothing"));
            }
            let rendered = render(&found);
            if bless {
                std::fs::write(case.join("expected"), &rendered).unwrap();
            } else if rendered != read(&case.join("expected")) {
                failures.push(format!(
                    "{case}: findings differ from `expected`:\n{rendered}"
                ));
            }
        }
        for missing in parsed.difference(&covered) {
            failures.push(format!(
                "{id}: no fixture of its `{}` output under tests/fixtures/{id}/",
                missing.as_str()
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn exit_code_checks_are_exactly_the_listed_ones() {
    let actual: Vec<String> = checks()
        .into_iter()
        .filter(|(_, formats)| formats.contains(&OutputFormat::ExitCode))
        .map(|(id, _)| id)
        .collect();
    let listed: Vec<String> = EXIT_CODE_ONLY
        .iter()
        .map(|(id, _)| (*id).to_owned())
        .collect();
    assert_eq!(actual, listed);
}

#[test]
fn no_fixture_names_a_check_that_does_not_exist() {
    let known = checks();
    for dir in sorted_dirs(&fixtures()) {
        let name = dir.file_name().unwrap();
        assert!(
            known.contains_key(name),
            "tests/fixtures/{name} is no check"
        );
    }
}

/// What `tsc --noEmit` prints with no `tsconfig.json` in reach, cut short:
/// its help, on stdout, with exit 1.
const TSC_HELP: &str = "Version 5.9.3
tsc: The TypeScript Compiler - Version 5.9.3

COMMON COMMANDS

  tsc
  Compiles the current project (tsconfig.json in the working directory.)

  tsc app.ts util.ts
  Ignoring tsconfig.json, compiles the specified files with default compiler options.

COMMAND LINE FLAGS

--help, -h
Print this message.

--project, -p
Compile the project given the path to its configuration file, or to a folder with a 'tsconfig.json'.
";

#[test]
fn tsc_help_text_is_never_a_finding() {
    // The engine never runs tsc without a project; should tsc print its
    // help anyway, none of it may be read as a type error.
    let found = parse::findings(
        OutputFormat::Tsc,
        "js.typecheck",
        Utf8Path::new(ROOT),
        Utf8Path::new("."),
        TSC_HELP.as_bytes(),
        b"",
    );
    assert!(found.is_empty(), "{}", render(&found));
    let js_typecheck = catalogue::every_variant()
        .into_iter()
        .find(|d| d.check == "js.typecheck")
        .unwrap();
    assert_eq!(js_typecheck.project_files, ["tsconfig.json"]);
}

#[test]
fn a_finding_that_moves_keeps_its_fingerprint() {
    // The same clippy finding, reported two lines further down.
    let case = fixtures().join("rust.clippy/len-zero/stdout");
    let text = read(&case);
    let moved = text.replace("\"line_start\":6", "\"line_start\":8");
    assert_ne!(text, moved);
    let parse = |t: &str| {
        parse::findings(
            OutputFormat::CargoJson,
            "rust.clippy",
            Utf8Path::new(ROOT),
            Utf8Path::new("."),
            t.as_bytes(),
            b"",
        )
    };
    let (a, b) = (parse(&text), parse(&moved));
    assert_eq!(a[0].fingerprint, b[0].fingerprint);
    assert_ne!(a[0].line, b[0].line);
}
