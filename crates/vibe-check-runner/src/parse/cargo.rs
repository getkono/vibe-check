//! Parsers for cargo and the Rust tools that run under it.

use serde_json::Value;
use vibe_check_core::result::Finding;

use super::{Ctx, Sink, strip_ansi};

/// The JSON objects among `text`'s lines; anything else is skipped.
fn json_lines(text: &str) -> impl Iterator<Item = Value> + '_ {
    text.lines()
        .map(str::trim)
        .filter(|l| l.starts_with('{'))
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
}

/// The `message` of each `compiler-message` in a `--message-format=json`
/// stream.
fn compiler_messages(text: &str) -> impl Iterator<Item = Value> + '_ {
    json_lines(text).filter_map(|v| {
        (v.get("reason").and_then(Value::as_str) == Some("compiler-message"))
            .then(|| v.get("message").cloned())
            .flatten()
    })
}

/// Diagnostics from rustc, clippy and rustdoc under `--message-format=json`.
///
/// Errors and warnings only; a diagnostic with neither a primary span nor a
/// code is a summary (`aborting due to 2 previous errors`) and is skipped.
/// The rule is the lint or error code; the path is the primary span's file.
pub(crate) fn diagnostics(ctx: &Ctx<'_>, stdout: &str) -> Vec<Finding> {
    let mut sink = Sink::dedup();
    for message in compiler_messages(stdout) {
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
        if primary.is_none() && rule.is_none() {
            continue;
        }
        let Some(text) = message.get("message").and_then(Value::as_str) else {
            continue;
        };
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

/// The diagnostics rustc rendered for humans, in order, without duplicates:
/// what `cargo` would have printed without `--message-format=json`.
pub(crate) fn rendered(stdout: &str) -> String {
    let mut seen = std::collections::BTreeSet::new();
    let mut out = String::new();
    for message in compiler_messages(stdout) {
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

/// Failed tests in cargo-nextest's or libtest's human output.
///
/// One finding per failed test, with the test's id as its identity: nextest's
/// `binary-id test::path`, or libtest's `test::path`. A doctest becomes a
/// finding on its file and line.
pub(crate) fn failed_tests(ctx: &Ctx<'_>, stdout: &str, stderr: &str) -> Vec<Finding> {
    let text = strip_ansi(&format!("{stdout}\n{stderr}"));
    let mut sink = Sink::dedup();
    for line in text.lines() {
        let finding = if let Some((status, id)) = nextest_line(line) {
            ctx.finding(
                None,
                None,
                Some(status.to_ascii_lowercase()),
                format!("`{id}` failed"),
            )
        } else if let Some(name) = libtest_line(line) {
            match doctest(name) {
                Some((path, item, line)) => ctx.finding(
                    Some(path),
                    Some(line),
                    Some("doctest".to_owned()),
                    format!("doctest `{item}` failed"),
                ),
                None => ctx.finding(None, None, None, format!("`{name}` failed")),
            }
        } else {
            continue;
        };
        if !sink.push(finding) {
            break;
        }
    }
    sink.into_findings()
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

#[cfg(test)]
mod tests {
    use camino::Utf8Path;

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
    fn summaries_and_notes_are_not_findings() {
        let line = r#"{"reason":"compiler-message","message":{"level":"error","message":"aborting due to 1 previous error","code":null,"spans":[]}}"#;
        assert!(diagnostics(&ctx(), line).is_empty());
        let note = r#"{"reason":"compiler-message","message":{"level":"note","message":"n","code":{"code":"x"},"spans":[]}}"#;
        assert!(diagnostics(&ctx(), note).is_empty());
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
    fn garbage_is_no_finding() {
        assert!(diagnostics(&ctx(), "{not json\n").is_empty());
        assert!(deny(&ctx(), "", "{\"type\":\"diagnostic\"}\n").is_empty());
    }
}
