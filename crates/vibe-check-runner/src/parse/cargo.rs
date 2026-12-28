//! Parsers for cargo and the Rust tools that run under it.

use std::collections::{BTreeMap, BTreeSet};

use camino::Utf8Path;
use serde_json::Value;
use vibe_check_core::result::{Finding, fingerprint};

use super::{Ctx, Sink, located_line, strip_ansi};
use crate::exec::ProcessOutput;

/// The JSON objects among `text`'s lines; anything else is skipped.
fn json_lines(text: &str) -> impl Iterator<Item = Value> + '_ {
    text.lines()
        .map(str::trim)
        .filter(|l| l.starts_with('{'))
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
}

/// The `message` of each `compiler-message` in a `--message-format=json`
/// stream, with the source file of the target it is about.
fn compiler_messages(text: &str) -> impl Iterator<Item = (Value, Option<String>)> + '_ {
    json_lines(text).filter_map(|v| {
        if v.get("reason").and_then(Value::as_str) != Some("compiler-message") {
            return None;
        }
        let source = v.pointer("/target/src_path").and_then(Value::as_str);
        Some((v.get("message")?.clone(), source.map(str::to_owned)))
    })
}

/// Whether `text`, an error with neither a span nor a code, says that rustc
/// could not link (`` linking with `cc` failed: exit status: 1 ``) or could not
/// start the linker (`` linker `cc` not found ``).
fn is_link_error(text: &str) -> bool {
    text.starts_with("linking with `") || text.starts_with("linker `")
}

/// Whether a link error's note is the linker's command line: quoted arguments,
/// after the variables rustc set (`LC_ALL="C" PATH="…" "cc" …`, up to at least
/// 1.85) or removed (`env -u NAME …`), if it shows them.
fn is_command_line(note: &str) -> bool {
    let note = note.trim_start();
    let sets_variable = note.split_once("=\"").is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    });
    note.starts_with('"') || note.starts_with("env -") || sets_variable
}

/// What the linker printed: a link error's notes, but for the command line and
/// the remark that some of it is left out.
fn linker_output(message: &Value) -> String {
    let notes = message.get("children").and_then(Value::as_array);
    notes
        .into_iter()
        .flatten()
        .filter_map(|note| note.get("message").and_then(Value::as_str))
        .filter(|note| !is_command_line(note) && !note.starts_with("some arguments are omitted"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Why a link failed, for its fingerprint: the distinct lines of `output`,
/// without what differs between two builds of the same code. That is where a
/// symbol is used (lld's `>>>` lines, and GNU ld's `in function` lines and
/// section offsets), the checkout's own path, the name of rustc's temporary
/// directory, and hashes.
///
/// Anything else that differs makes the failure a new one, which blocks.
fn link_cause(root: &Utf8Path, output: &str) -> String {
    let root = format!("{root}/");
    let lines: BTreeSet<String> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with(">>>") && !l.contains(": in function `"))
        .map(|line| {
            let used_at = line.find("undefined reference to ").unwrap_or(0);
            without_hashes(&line[used_at..].replace(&root, ""))
        })
        .collect();
    lines.into_iter().collect::<Vec<_>>().join("\n")
}

/// `text` with a run of 16 or more lowercase hexadecimal digits, and each path
/// component `rustcXXXXXX`, replaced by a fixed word.
fn without_hashes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for part in text.split_inclusive(|c: char| !c.is_ascii_alphanumeric()) {
        let word = part.trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
        let end = &part[word.len()..];
        // The `17h…E` of a mangled Rust symbol is a hash inside a word.
        let digits = |c: char| matches!(c, '0'..='9' | 'a'..='f');
        let hash = word
            .split(|c| !digits(c))
            .filter(|run| run.len() >= 16)
            .max_by_key(|run| run.len());
        if word.len() == 11 && word.starts_with("rustc") && out.ends_with('/') && end == "/" {
            out.push_str("<tmp>");
        } else if let Some(hash) = hash {
            out.push_str(&word.replace(hash, "<hash>"));
        } else {
            out.push_str(word);
        }
        out.push_str(end);
    }
    out
}

/// Diagnostics from rustc, clippy and rustdoc under `--message-format=json`.
///
/// Errors and warnings only; a diagnostic with neither a primary span nor a
/// code is a summary (`aborting due to 2 previous errors`) and is skipped,
/// unless it is a link error, which has neither: that is a finding on the
/// source file of the target that did not link, with what the linker printed as
/// its detail and the cause in its fingerprint ([`link_cause`]), so a target
/// that already failed to link on the merge base blocks on a new cause.
/// The rule is the lint or error code; the path is the primary span's file.
pub(crate) fn diagnostics(ctx: &Ctx<'_>, stdout: &str) -> Vec<Finding> {
    let mut sink = Sink::dedup();
    for (message, source) in compiler_messages(stdout) {
        let level = message.get("level").and_then(Value::as_str).unwrap_or("");
        if !(level.starts_with("error") || level == "warning") {
            continue;
        }
        let rule = message
            .pointer("/code/code")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let primary = message
            .get("spans")
            .and_then(Value::as_array)
            .and_then(|spans| {
                spans
                    .iter()
                    .find(|s| s.get("is_primary").and_then(Value::as_bool) == Some(true))
            });
        let Some(text) = message.get("message").and_then(Value::as_str) else {
            continue;
        };
        if primary.is_none() && rule.is_none() {
            if is_link_error(text) {
                let output = strip_ansi(&linker_output(&message));
                let mut finding = ctx.finding(source.as_deref(), None, None, text.to_owned());
                let identity = format!("{text}\n{}", link_cause(ctx.root, &output));
                finding.fingerprint =
                    fingerprint(ctx.check, finding.path.as_deref(), None, &identity);
                if !sink.push(finding.with_detail(Some(&output))) {
                    break;
                }
            }
            continue;
        }
        let path = primary.and_then(|s| s.get("file_name").and_then(Value::as_str));
        let line = primary
            .and_then(|s| s.get("line_start").and_then(Value::as_u64))
            .and_then(|l| u32::try_from(l).ok());
        if !sink.push(ctx.finding(path, line, rule, text.to_owned())) {
            break;
        }
    }
    sink.into_findings()
}

/// Whether cargo built, or tried to: the `build-finished` message that ends its
/// `--message-format=json` stream, whether the build passed or failed. Without
/// one, cargo stopped before any crate was compiled, or never started.
fn build_finished(stdout: &str) -> bool {
    json_lines(stdout).any(|v| v.get("reason").and_then(Value::as_str) == Some("build-finished"))
}

/// What cross prints when it has no container image for the target, and runs
/// this machine's cargo instead.
const CROSS_FELL_BACK: &str = "Falling back to `cargo` on the host";

/// Why a run of cross says nothing about the target, if so: cargo did not run
/// in a container, or never got as far as building there. Its exit status
/// does not tell: a missing container engine is a failure like a compiler
/// error is, and a build on this machine a pass.
///
/// Output cut off at the cap may be missing either message, so it cannot
/// support a pass. A run that failed blocks as it is, and keeps the compiler
/// errors that were read.
pub(crate) fn cross_did_not_build(output: &ProcessOutput) -> Option<&'static str> {
    if String::from_utf8_lossy(&output.stderr).contains(CROSS_FELL_BACK) {
        Some(
            "cross has no container image for this target, and used the cargo of this machine; \
             name an image in `Cross.toml`, or check the target with `tool = \"cargo\"`",
        )
    } else if output.truncated {
        output.succeeded().then_some(
            "its output was cut off at the output cap, so whether cargo built in the container is \
             unknown",
        )
    } else if build_finished(&String::from_utf8_lossy(&output.stdout)) {
        None
    } else {
        Some("cargo did not get to build in the container; cross needs Docker or Podman running")
    }
}

/// The diagnostics rustc rendered for humans, in order, without duplicates:
/// what `cargo` would have printed without `--message-format=json`.
pub(crate) fn rendered(stdout: &str) -> String {
    let mut seen = std::collections::BTreeSet::new();
    let mut out = String::new();
    for (message, _) in compiler_messages(stdout) {
        if let Some(text) = message.get("rendered").and_then(Value::as_str)
            && seen.insert(text.to_owned())
        {
            out.push_str(text);
        }
    }
    out
}

/// Statuses cargo-nextest prints for a test that did not pass.
fn nextest_failure(status: &str) -> bool {
    matches!(status, "FAIL" | "TIMEOUT" | "ABORT" | "LEAK-FAIL") || status.starts_with("SIG")
}

/// `FAIL [   0.004s] (1/2) crate::bin tests::name`, from nextest.
fn nextest_line(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    let (status, rest) = line.split_once(' ')?;
    if !nextest_failure(status) {
        return None;
    }
    let rest = rest.trim_start().strip_prefix('[')?;
    let (_, rest) = rest.split_once(']')?;
    let rest = rest.trim_start();
    // Newer releases print a `(N/M)` counter before the test id.
    let rest = match rest.strip_prefix('(').and_then(|r| r.split_once(") ")) {
        Some((counter, id)) if counter.contains('/') => id,
        _ => rest,
    };
    let id = rest.trim();
    (!id.is_empty()).then_some((status, id))
}

/// `test name ... FAILED`, from libtest. Indented lines are nextest echoing
/// the test binary's own output, already counted from nextest's status line.
fn libtest_line(line: &str) -> Option<&str> {
    let name = line.strip_prefix("test ")?.strip_suffix(" ... FAILED")?;
    (!name.is_empty()).then_some(name)
}

/// A doctest's name, `src/lib.rs - module::item (line 12)`, as its file, its
/// item and its line, so the fingerprint survives the item moving.
fn doctest(name: &str) -> Option<(&str, &str, u32)> {
    let (path, rest) = name.split_once(" - ")?;
    let (item, line) = rest.rsplit_once(" (line ")?;
    let line = line.strip_suffix(')')?.parse().ok()?;
    Some((path, item, line))
}

/// libtest's captured output for each failed test: the lines under its
/// `---- name stdout ----` header, up to the next header, the `failures:`
/// list that follows the last one, or the `test result:` line. A name
/// captured twice (two test binaries) keeps its first block.
fn libtest_outputs(lines: &[&str]) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    let mut current: Option<(&str, Vec<String>)> = None;
    for line in lines {
        let header = line
            .strip_prefix("---- ")
            .and_then(|l| l.strip_suffix(" stdout ----"));
        if header.is_some() || *line == "failures:" || line.starts_with("test result: ") {
            if let Some((name, block)) = current.take() {
                out.entry(name.to_owned()).or_insert(block);
            }
            current = header.map(|name| (name, Vec::new()));
        } else if let Some((_, block)) = &mut current {
            block.push((*line).to_owned());
        }
    }
    if let Some((name, block)) = current {
        out.entry(name.to_owned()).or_insert(block);
    }
    out
}

/// The output nextest echoes under a failed test's status line: `  stdout ───`
/// and `  stderr ───` sections whose lines are indented by four, ending at
/// the first line that is neither blank nor so indented. Stderr, where the
/// panic is, when it holds anything; stdout otherwise.
fn nextest_output(after: &[&str]) -> Vec<String> {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut in_stderr = None;
    for line in after {
        match line.strip_prefix("  ").filter(|l| !l.starts_with(' ')) {
            Some(header) if header.starts_with("stdout ─") => {
                in_stderr = Some(false);
                continue;
            }
            Some(header) if header.starts_with("stderr ─") => {
                in_stderr = Some(true);
                continue;
            }
            _ => {}
        }
        let Some(in_stderr) = in_stderr else {
            break;
        };
        let content = if line.trim().is_empty() {
            ""
        } else if let Some(content) = line.strip_prefix("    ") {
            content
        } else {
            break;
        };
        if in_stderr {
            stderr.push(content.to_owned());
        } else {
            stdout.push(content.to_owned());
        }
    }
    if stderr.iter().any(|l| !l.is_empty()) {
        stderr
    } else {
        stdout
    }
}

/// Why a test failed, from its captured output: from the first panic on,
/// which carries the message and its location, or the whole output when
/// nothing panicked (a test returning `Err`). libtest's hint to set
/// `RUST_BACKTRACE` is dropped. [`Finding::with_detail`] bounds it.
fn failure_cause(output: &[String]) -> Option<String> {
    let start = output
        .iter()
        .position(|l| l.contains(" panicked at "))
        .unwrap_or(0);
    let cause: Vec<&str> = output[start..]
        .iter()
        .map(String::as_str)
        .filter(|l| !l.starts_with("note: run with `RUST_BACKTRACE="))
        .collect();
    Some(cause.join("\n")).filter(|c| !c.trim().is_empty())
}

/// Failed tests in cargo-nextest's or libtest's human output.
///
/// One finding per failed test, with the test's id as its identity: nextest's
/// `binary-id test::path`, or libtest's `test::path`. A doctest becomes a
/// finding on its file and line. Each carries the cause of its failure as its
/// detail, from the output nextest echoes under its status line or the block
/// libtest prints for it, which stays out of the fingerprint.
pub(crate) fn failed_tests(ctx: &Ctx<'_>, stdout: &str, stderr: &str) -> Vec<Finding> {
    let text = strip_ansi(&format!("{stdout}\n{stderr}"));
    let lines: Vec<&str> = text.lines().collect();
    let captured = libtest_outputs(&lines);
    let mut sink = Sink::dedup();
    for (at, line) in lines.iter().enumerate() {
        let finding = if let Some((status, id)) = nextest_line(line) {
            ctx.finding(
                None,
                None,
                Some(status.to_ascii_lowercase()),
                format!("`{id}` failed"),
            )
            .with_detail(failure_cause(&nextest_output(&lines[at + 1..])).as_deref())
        } else if let Some(name) = libtest_line(line) {
            let finding = match doctest(name) {
                Some((path, item, line)) => ctx.finding(
                    Some(path),
                    Some(line),
                    Some("doctest".to_owned()),
                    format!("doctest `{item}` failed"),
                ),
                None => ctx.finding(None, None, None, format!("`{name}` failed")),
            };
            finding.with_detail(captured.get(name).and_then(|o| failure_cause(o)).as_deref())
        } else {
            continue;
        };
        if !sink.push(finding) {
            break;
        }
    }
    sink.into_findings()
}

/// The mutants no test failed for, and those the tests timed out on, from
/// cargo-mutants' lines under `--no-times`:
/// `MISSED   src/lib.rs:6:7: replace > with < in f`. The rule says which.
pub(crate) fn mutants(ctx: &Ctx<'_>, stdout: &str) -> Vec<Finding> {
    let mut sink = Sink::new();
    for line in strip_ansi(stdout).lines() {
        let Some((status, rest)) = line.split_once(' ') else {
            continue;
        };
        let (rule, why) = match status {
            "MISSED" => ("missed", "no test that ran fails with this mutation"),
            "TIMEOUT" => ("timeout", "the tests time out with this mutation"),
            _ => continue,
        };
        let Some((path, line, mutation)) = located_line(rest.trim_start()) else {
            continue;
        };
        let message = format!("{why}: {mutation}");
        if !sink.push(ctx.finding(Some(path), Some(line), Some(rule.to_owned()), message)) {
            break;
        }
    }
    sink.into_findings()
}

/// Why a run of cargo-mutants did not test the mutants, if so. It exits 0 where the
/// tests caught every mutant, 2 where they missed one and 3 where they timed
/// out on one. Any other status, such as 4 where the tests fail without a
/// mutation or 5 where the diff is not of this tree, says nothing about them.
pub(crate) fn mutants_not_tested(output: &ProcessOutput) -> Option<&'static str> {
    match output.exit_code {
        Some(0 | 2 | 3) => None,
        Some(4) => Some("the tests do not build or pass without a mutation"),
        _ => Some("cargo-mutants failed before it tested every mutant"),
    }
}

/// cargo-deny's `--format json` diagnostics of severity `error`.
///
/// The rule is the advisory id where there is one, and cargo-deny's
/// diagnostic code (`banned`, `rejected`, `unlicensed`, …) otherwise. Every
/// message gains the crate it is about, from `graphs/0/Krate/name`: an
/// advisory's title does not always name it, and some messages never do —
/// `rejected` is `failed to satisfy license requirements` for every crate, so
/// without the name N rejected crates would be one finding and a newly
/// rejected one would match a pre-existing one. Versions are left out, and
/// the `name = 1.2.3` cargo-deny writes into its own messages is cut to
/// `name`, so a bump that is still affected is still the same finding.
pub(crate) fn deny(ctx: &Ctx<'_>, stdout: &str, stderr: &str) -> Vec<Finding> {
    let mut sink = Sink::dedup();
    for value in json_lines(stderr).chain(json_lines(stdout)) {
        if value.get("type").and_then(Value::as_str) != Some("diagnostic") {
            continue;
        }
        let Some(fields) = value.get("fields") else {
            continue;
        };
        if fields.get("severity").and_then(Value::as_str) != Some("error") {
            continue;
        }
        let Some(message) = fields.get("message").and_then(Value::as_str) else {
            continue;
        };
        let advisory = fields.pointer("/advisory/id").and_then(Value::as_str);
        let rule = advisory
            .or_else(|| fields.get("code").and_then(Value::as_str))
            .map(str::to_owned);
        let message = without_versions(message);
        let message = match fields
            .pointer("/graphs/0/Krate/name")
            .and_then(Value::as_str)
        {
            Some(krate) => format!("{krate}: {message}"),
            None => message,
        };
        if !sink.push(ctx.finding(None, None, rule, message)) {
            break;
        }
    }
    sink.into_findings()
}

/// `message` with every ` = VERSION` cargo-deny writes after a crate name
/// removed: `crate 'winapi = 0.3.9' is explicitly banned` becomes
/// `crate 'winapi' is explicitly banned`. A version starts with a digit and
/// runs over the characters semver allows.
fn without_versions(message: &str) -> String {
    const SEPARATOR: &str = " = ";
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(at) = rest.find(SEPARATOR) {
        let after = &rest[at + SEPARATOR.len()..];
        let len = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+')))
            .unwrap_or(after.len());
        if after.starts_with(|c: char| c.is_ascii_digit()) {
            out.push_str(&rest[..at]);
            rest = &after[len..];
        } else {
            out.push_str(&rest[..at + SEPARATOR.len()]);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// What rustfmt prints, once per run and package, for each option of its
/// configuration that it ignores, and why it ignored it.
const RUSTFMT_IGNORED: &[(&str, &str)] = &[
    (
        "unstable features are only available in nightly channel",
        "nightly-only",
    ),
    ("unknown configuration option", "unknown to this rustfmt"),
];

/// Each option rustfmt's stderr says it ignored, with why, in the order
/// first reported: `` `imports_granularity = Crate` (nightly-only) ``.
/// rustfmt names the option in backticks; a line that names none is kept
/// whole, so a reworded warning is still reported rather than dropped.
pub(crate) fn rustfmt_ignored(stderr: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in stderr.lines() {
        let line = strip_ansi(line);
        let lower = line.to_ascii_lowercase();
        let Some((_, why)) = RUSTFMT_IGNORED.iter().find(|(m, _)| lower.contains(m)) else {
            continue;
        };
        let option = line
            .split_once('`')
            .and_then(|(_, rest)| rest.split_once('`'))
            .map_or_else(|| line.trim().to_owned(), |(name, _)| format!("`{name}`"));
        let entry = format!("{option} ({why})");
        if !out.contains(&entry) {
            out.push(entry);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> Ctx<'static> {
        Ctx {
            check: "c",
            root: Utf8Path::new("/repo"),
            scope: Utf8Path::new("."),
        }
    }

    #[test]
    fn nextest_status_lines_with_and_without_a_counter() {
        assert_eq!(
            nextest_line("        FAIL [   0.007s] (1/2) demo tests::fails"),
            Some(("FAIL", "demo tests::fails"))
        );
        assert_eq!(
            nextest_line("   SIGSEGV [   0.100s] demo::it crashes"),
            Some(("SIGSEGV", "demo::it crashes"))
        );
        assert_eq!(nextest_line("        PASS [   0.013s] (2/2) demo ok"), None);
        assert_eq!(nextest_line("  TRY 1 FAIL [   0.1s] demo flaky"), None);
    }

    #[test]
    fn a_doctest_keeps_its_file_and_line_out_of_the_fingerprint() {
        let a = failed_tests(&ctx(), "test src/lib.rs - add (line 3) ... FAILED\n", "");
        let b = failed_tests(&ctx(), "test src/lib.rs - add (line 9) ... FAILED\n", "");
        assert_eq!(a[0].path.as_deref(), Some("src/lib.rs"));
        assert_eq!((a[0].line, b[0].line), (Some(3), Some(9)));
        assert_eq!(a[0].fingerprint, b[0].fingerprint);
    }

    #[test]
    fn an_echoed_libtest_line_inside_nextest_output_is_not_counted_twice() {
        let found = failed_tests(
            &ctx(),
            "",
            "        FAIL [   0.007s] demo tests::fails\n    test tests::fails ... FAILED\n\
             FAIL [   0.007s] demo tests::fails\n",
        );
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn each_libtest_failure_carries_its_own_block() {
        let stdout = "test a ... FAILED\ntest b ... FAILED\ntest c ... FAILED\n\nfailures:\n\n\
                      ---- a stdout ----\nprinted first\n\
                      thread 'a' (7) panicked at src/a.rs:1:2:\nboom\n\
                      note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n\n\
                      ---- b stdout ----\nError: \"no home\"\n\n\
                      failures:\n    a\n    b\n    c\n\ntest result: FAILED. 0 passed; 3 failed\n";
        let found = failed_tests(&ctx(), stdout, "");
        let details: Vec<Option<&str>> = found.iter().map(|f| f.detail.as_deref()).collect();
        assert_eq!(
            details,
            [
                Some("thread 'a' (7) panicked at src/a.rs:1:2:\nboom"),
                Some("Error: \"no home\""),
                None,
            ]
        );
        let bare = failed_tests(&ctx(), "test a ... FAILED\n", "");
        assert_eq!(found[0].fingerprint, bare[0].fingerprint);
    }

    #[test]
    fn a_nextest_failure_carries_stderr_or_else_stdout() {
        let stderr = "        FAIL [   0.007s] demo a\n  stdout ───\n    hello\n\n  stderr ───\n\n    \
                      thread 'a' panicked at src/a.rs:1:2:\n    boom\n\
                      \x20 Cancelling due to test failure\n        \
                      FAIL [   0.007s] demo b\n  stdout ───\n    only stdout\n\
                      error: test run failed\n        \
                      FAIL [   0.007s] demo a\n";
        let found = failed_tests(&ctx(), "", stderr);
        let details: Vec<Option<&str>> = found.iter().map(|f| f.detail.as_deref()).collect();
        assert_eq!(
            details,
            [
                Some("thread 'a' panicked at src/a.rs:1:2:\nboom"),
                Some("only stdout"),
            ]
        );
    }

    #[test]
    fn summaries_and_notes_are_not_findings() {
        let line = r#"{"reason":"compiler-message","message":{"level":"error","message":"aborting due to 1 previous error","code":null,"spans":[]}}"#;
        assert!(diagnostics(&ctx(), line).is_empty());
        let note = r#"{"reason":"compiler-message","message":{"level":"note","message":"n","code":{"code":"x"},"spans":[]}}"#;
        assert!(diagnostics(&ctx(), note).is_empty());
    }

    #[test]
    fn a_link_error_is_a_finding_on_its_target() {
        let line = |source: &str, text: &str| {
            format!(
                "{{\"reason\":\"compiler-message\",\"target\":{{\"src_path\":\"{source}\"}},\
                 \"message\":{{\"level\":\"error\",\"message\":\"{text}\",\"code\":null,\
                 \"spans\":[],\"children\":[]}}}}\n"
            )
        };
        let failed = "linking with `cc` failed: exit status: 1";
        // Two targets are two findings, and one reported twice is one.
        let text = line("benches/a.rs", failed)
            + &line("benches/b.rs", failed)
            + &line("benches/b.rs", failed)
            + &line("benches/c.rs", "linker `cc` not found")
            + &line("benches/d.rs", "aborting due to 1 previous error");
        let found: Vec<(Option<String>, String)> = diagnostics(&ctx(), &text)
            .into_iter()
            .map(|f| (f.path, f.message))
            .collect();
        let expected = [
            ("benches/a.rs", failed),
            ("benches/b.rs", failed),
            ("benches/c.rs", "linker `cc` not found"),
        ]
        .map(|(path, text)| (Some(path.to_owned()), text.to_owned()));
        assert_eq!(found, expected);
    }

    /// The finding for a link error with `notes`, in a check run in `root`.
    fn link_error(root: &str, notes: &[&str]) -> Finding {
        let children: Vec<Value> = notes
            .iter()
            .map(|n| serde_json::json!({ "message": n }))
            .collect();
        let line = serde_json::json!({
            "reason": "compiler-message",
            "target": { "src_path": format!("{root}/benches/scan.rs") },
            "message": {
                "level": "error", "code": null, "spans": [], "children": children,
                "message": "linking with `cc` failed: exit status: 1",
            },
        });
        let root = Utf8Path::new(root);
        let mut found = diagnostics(&Ctx { root, ..ctx() }, &line.to_string());
        assert_eq!(found.len(), 1);
        found.remove(0)
    }

    #[test]
    fn a_link_errors_detail_leaves_out_the_command_line() {
        let long = format!("\"cc\" \"-m64\" \"{}\"", "x".repeat(3000));
        for command in [
            format!(" {long}"),
            // As rustc 1.80.0 prints it.
            format!("LC_ALL=\"C\" PATH=\"/usr/bin:/bin\" VSLANG=\"1033\" {long}"),
            format!("env -u SDKROOT LC_ALL=\"C\" {long}"),
        ] {
            let found = link_error("/repo", &[&command, "ld: cannot find -lfoo"]);
            assert_eq!(found.detail.as_deref(), Some("ld: cannot find -lfoo"));
        }
        for output in ["env: 'cc': not found", "ld: bad option --defsym=\"a\""] {
            let found = link_error("/repo", &[output]);
            assert_eq!(found.detail.as_deref(), Some(output));
        }
    }

    #[test]
    fn a_link_errors_fingerprint_holds_its_cause_and_not_the_build() {
        // What rustc 1.80.0 with GNU ld and a current rustc with lld print.
        let gnu = |root: &str, hash: &str, at: &str, symbol: &str| {
            let object = format!("scan.{hash}-cgu.0");
            let output = format!(
                "/usr/bin/ld: {root}/target/release/deps/scan-{hash}.{object}.rcgu.o: in \
                 function `scan::main':\n{object}:(.text._ZN4scan4main17h{hash}E+{at}): \
                 undefined reference to `{symbol}'\ncollect2: error: ld returned 1 exit status\n"
            );
            link_error(root, &[&output]).fingerprint
        };
        let lld = |root: &str, hash: &str, at: &str, symbol: &str| {
            let output = format!(
                "rust-lld: error: undefined symbol: {symbol}\n>>> referenced by scan.rs:{at}\n\
                 >>>               {root}/target/scan-{hash}.rcgu.o:(scan::main)\n\
                 rust-lld: error: cannot open {root}/target/rustc{}/libdemo-{hash}.rlib\n",
                &hash[..6]
            );
            link_error(root, &[&output]).fingerprint
        };
        let (one, two) = ("44794523e94e320c", "560763af39a0c3b6");
        for print in [&gnu as &dyn Fn(&str, &str, &str, &str) -> String, &lld] {
            let base = print("/base", one, "0x2", "missing");
            assert_eq!(base, print("/head", two, "0x9", "missing"));
            assert_ne!(base, print("/base", one, "0x2", "also_missing"));
        }
        // One more cause beside the old one is new too.
        let old = "undefined reference to `a'";
        let both = format!("{old}\nundefined reference to `b'");
        assert_ne!(
            link_error("/repo", &[old]).fingerprint,
            link_error("/repo", &[&both]).fingerprint
        );
        // A hash inside a mangled name goes, and the name stays.
        assert_eq!(
            without_hashes(&format!("_ZN4scan4main17h{one}E in rustcAb12Cd/x")),
            "_ZN4scan4main17h<hash>E in rustcAb12Cd/x"
        );
    }

    #[test]
    fn the_readable_log_is_each_rendered_diagnostic_once() {
        let line = r#"{"reason":"compiler-message","message":{"level":"error","message":"m","code":null,"spans":[],"rendered":"error: m\n"}}"#;
        let artifact = r#"{"reason":"compiler-artifact"}"#;
        let stream = format!("{line}\n{artifact}\n{line}\n");
        assert_eq!(rendered(&stream), "error: m\n");
        assert_eq!(
            super::super::readable_stdout(
                vibe_check_core::catalogue::OutputFormat::CargoJson,
                stream.as_bytes()
            ),
            b"error: m\n"
        );
    }

    fn deny_line(code: &str, krate: &str, version: &str, message: &str) -> String {
        format!(
            r#"{{"type":"diagnostic","fields":{{"severity":"error","code":"{code}","message":"{message}","graphs":[{{"Krate":{{"name":"{krate}","version":"{version}"}}}}]}}}}"#
        )
    }

    #[test]
    fn each_rejected_crate_is_its_own_finding() {
        let rejected = "failed to satisfy license requirements";
        let one = deny(&ctx(), "", &deny_line("rejected", "a", "1.0.0", rejected));
        let two = deny(
            &ctx(),
            "",
            &format!(
                "{}\n{}\n",
                deny_line("rejected", "a", "1.0.0", rejected),
                deny_line("rejected", "b", "2.0.0", rejected)
            ),
        );
        assert_eq!(two.len(), 2);
        assert_eq!(one[0].message, "a: failed to satisfy license requirements");
        assert_ne!(two[0].fingerprint, two[1].fingerprint);
    }

    #[test]
    fn a_version_bump_keeps_a_deny_finding() {
        let at = |version: &str| {
            deny(
                &ctx(),
                "",
                &deny_line(
                    "banned",
                    "winapi",
                    version,
                    &format!("crate 'winapi = {version}' is explicitly banned"),
                ),
            )
        };
        let (old, new) = (at("0.3.9"), at("0.3.10-rc.1+build"));
        assert_eq!(
            old[0].message,
            "winapi: crate 'winapi' is explicitly banned"
        );
        assert_eq!(old[0].fingerprint, new[0].fingerprint);
    }

    #[test]
    fn only_a_version_after_the_separator_is_cut() {
        assert_eq!(
            without_versions("demo = 0.1.0 is unlicensed"),
            "demo is unlicensed"
        );
        assert_eq!(without_versions("a = b, c = 1"), "a = b, c");
        assert_eq!(without_versions("trailing = "), "trailing = ");
    }

    #[test]
    fn rustfmt_names_each_ignored_option_once() {
        let stderr = "Warning: can't set `imports_granularity = Crate`, unstable features are \
                      only available in nightly channel.\n\
                      \u{1b}[33mWarning: can't set `group_imports = StdExternalCrate`, unstable \
                      features are only available in nightly channel.\u{1b}[0m\n\
                      Warning: can't set `imports_granularity = Crate`, unstable features are \
                      only available in nightly channel.\n\
                      Warning: Unknown configuration option `frobnicate_width`\n\
                      \n\
                      Diff in /repo/src/lib.rs:1:\n";
        assert_eq!(
            rustfmt_ignored(stderr),
            [
                "`imports_granularity = Crate` (nightly-only)",
                "`group_imports = StdExternalCrate` (nightly-only)",
                "`frobnicate_width` (unknown to this rustfmt)",
            ]
        );
        assert_eq!(
            rustfmt_ignored("Warning: some features are only available in nightly channel\n"),
            Vec::<String>::new()
        );
        assert_eq!(
            rustfmt_ignored("Warning: unstable features are only available in nightly channel.\n"),
            ["Warning: unstable features are only available in nightly channel. (nightly-only)"]
        );
        assert!(rustfmt_ignored("Diff in src/lib.rs at line 1:\n").is_empty());
    }

    #[test]
    fn each_mutant_the_tests_did_not_catch_is_a_finding() {
        let stdout = "Found 3 mutants to test\n\
                      ok       Unmutated baseline\n\
                      MISSED   src/a b.rs:6:7: replace > with < in f\n\
                      CAUGHT   src/lib.rs:7:1: replace g with ()\n\
                      TIMEOUT  src/lib.rs:11:11: replace += with *= in <impl S for T>::h\n\
                      3 mutants tested: 1 missed, 1 caught, 1 timeouts\n";
        let found: Vec<String> = mutants(&ctx(), stdout)
            .into_iter()
            .map(|f| {
                let (path, line, rule) = (f.path.unwrap(), f.line.unwrap(), f.rule.unwrap());
                format!("{path}:{line} [{rule}] {}", f.message)
            })
            .collect();
        assert_eq!(
            found,
            [
                "src/a b.rs:6 [missed] no test that ran fails with this mutation: replace > with < in f",
                "src/lib.rs:11 [timeout] the tests time out with this mutation: \
                 replace += with *= in <impl S for T>::h",
            ]
        );
    }

    #[test]
    fn a_cross_run_counts_only_where_cargo_built_in_the_container() {
        let built = |success: bool| {
            format!(
                "{{\"reason\":\"compiler-artifact\"}}\n\
                 {{\"reason\":\"build-finished\",\"success\":{success}}}\n"
            )
        };
        let why = |stdout: &str, stderr: &str| {
            let output = ProcessOutput {
                exit_code: Some(0),
                stdout: stdout.into(),
                stderr: stderr.into(),
                ..ProcessOutput::default()
            };
            cross_did_not_build(&output).unwrap_or("built")
        };
        assert_eq!(
            why(&built(true), "    Finished `release` profile\n"),
            "built"
        );
        assert_eq!(why(&built(false), "error: could not compile\n"), "built");
        // cross 0.2.5, with no Docker or Podman on `PATH`.
        let no_engine = "Error: \n   0: no container engine found\n";
        assert!(why("", no_engine).contains("needs Docker or Podman"));
        // cross 0.2.5, for a target it has no image for.
        let fell_back = "[cross] warning: `cross` does not provide a Docker image for target \
                         x86_64-apple-darwin, specify a custom image in `Cross.toml`.\n\
                         [cross] note: Falling back to `cargo` on the host.\n";
        for success in [true, false] {
            assert!(why(&built(success), fell_back).contains("no container image"));
        }
    }

    #[test]
    fn garbage_is_no_finding() {
        assert!(diagnostics(&ctx(), "{not json\n").is_empty());
        assert!(deny(&ctx(), "", "{\"type\":\"diagnostic\"}\n").is_empty());
    }
}
