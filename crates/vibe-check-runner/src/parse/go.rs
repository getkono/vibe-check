//! Parsers for the Go tools: golangci-lint, `go test` and govulncheck.
//! `gofmt -l` prints a path list, which the generic parser reads.

use std::collections::BTreeSet;

use camino::Utf8Path;
use serde_json::Value;
use vibe_check_core::result::Finding;

use super::{Ctx, Sink, located_line, strip_ansi};

/// golangci-lint's JSON document: `Issues[]`, each with the linter that
/// reported it, its text and its position.
pub(crate) fn golangci_lint(ctx: &Ctx<'_>, stdout: &str) -> Vec<Finding> {
    let Some(doc) = first_json(stdout) else {
        return Vec::new();
    };
    let mut sink = Sink::dedup();
    let issues = doc.get("Issues").and_then(Value::as_array);
    for issue in issues.into_iter().flatten() {
        let Some(text) = issue.get("Text").and_then(Value::as_str) else {
            continue;
        };
        let path = issue.pointer("/Pos/Filename").and_then(Value::as_str);
        let line = issue
            .pointer("/Pos/Line")
            .and_then(Value::as_u64)
            .and_then(|l| u32::try_from(l).ok());
        let rule = issue
            .get("FromLinter")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if !sink.push(ctx.finding(path, line, rule, text.to_owned())) {
            break;
        }
    }
    sink.into_findings()
}

/// The JSON document on the first line that starts one: golangci-lint ends
/// its document with a newline, and a configuration that adds a text output
/// on stdout puts other lines around it.
fn first_json(text: &str) -> Option<Value> {
    text.lines()
        .filter(|l| l.trim_start().starts_with('{'))
        .find_map(|l| serde_json::from_str(l).ok())
}

/// `go test`'s failures: each `--- FAIL: Name` (subtests included), named
/// with the package from the `FAIL\t<package>` line that closes it, and each
/// package that failed to build or set up, with the compiler and vet errors
/// that say why (`file.go:3:28: undefined: x`, at the start of a line).
///
/// The `file_test.go:12: got 2` lines a test logs are indented, and left
/// out: they hold the values compared, so the same failing test would be a
/// new finding every time those changed.
pub(crate) fn go_test(ctx: &Ctx<'_>, stdout: &str, stderr: &str) -> Vec<Finding> {
    let text = strip_ansi(&format!("{stdout}\n{stderr}"));
    let mut sink = Sink::dedup();
    let mut pending: Vec<String> = Vec::new();
    for line in text.lines() {
        if let Some((path, line_no, message)) = located_line(line)
            && Utf8Path::new(path).extension() == Some("go")
        {
            let finding = ctx.finding(
                Some(path),
                Some(line_no),
                Some("build".to_owned()),
                message.to_owned(),
            );
            if !sink.push(finding) {
                break;
            }
            continue;
        }
        if let Some(rest) = line.trim_start().strip_prefix("--- FAIL: ") {
            let name = rest.split_once(" (").map_or(rest, |(name, _)| name).trim();
            if !name.is_empty() {
                pending.push(name.to_owned());
            }
            continue;
        }
        let Some(rest) = line.strip_prefix("FAIL\t") else {
            continue;
        };
        let mut fields = rest.split('\t');
        let package = fields.next().unwrap_or_default().trim();
        let package = package.split_once(' ').map_or(package, |(p, _)| p);
        if package.is_empty() {
            continue;
        }
        let broken = if rest.contains("[build failed]") {
            Some(("build-failed", "build"))
        } else if rest.contains("[setup failed]") {
            Some(("setup-failed", "set up"))
        } else {
            None
        };
        let mut findings: Vec<Finding> = pending
            .drain(..)
            .map(|name| {
                ctx.finding(
                    None,
                    None,
                    Some(package.to_owned()),
                    format!("`{name}` failed"),
                )
            })
            .collect();
        if let Some((rule, verb)) = broken {
            findings.push(ctx.finding(
                None,
                None,
                Some(rule.to_owned()),
                format!("package `{package}` did not {verb}"),
            ));
        } else if findings.is_empty() {
            findings.push(ctx.finding(
                None,
                None,
                Some(package.to_owned()),
                format!("package `{package}` failed"),
            ));
        }
        for finding in findings {
            if !sink.push(finding) {
                return sink.into_findings();
            }
        }
    }
    sink.into_findings()
}

/// The JSON values in a stream of concatenated, pretty-printed documents,
/// as govulncheck writes them, or `None` if any of it is not JSON.
fn json_stream(text: &str) -> Option<Vec<Value>> {
    serde_json::Deserializer::from_str(text)
        .into_iter::<Value>()
        .collect::<Result<Vec<_>, _>>()
        .ok()
}

/// govulncheck's `-format json` stream: one finding per vulnerability (OSV
/// id) and module whose vulnerable code the module under scan calls, which
/// is a `finding` whose first trace frame names a function. Imported and
/// required-only vulnerabilities are reported too, but do not fail
/// govulncheck's own text mode, and do not fail this check.
///
/// The path is the scope's `go.mod`, which requires the module. Versions are
/// left out, so an upgrade that is still affected is still the same finding.
pub(crate) fn govulncheck(ctx: &Ctx<'_>, stdout: &str) -> Vec<Finding> {
    let Some(values) = json_stream(stdout) else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    let mut sink = Sink::new();
    for value in &values {
        let Some(finding) = value.get("finding") else {
            continue;
        };
        let Some(osv) = finding.get("osv").and_then(Value::as_str) else {
            continue;
        };
        let Some(frame) = finding.pointer("/trace/0") else {
            continue;
        };
        if frame.get("function").and_then(Value::as_str).is_none() {
            continue;
        }
        let module = frame
            .get("module")
            .and_then(Value::as_str)
            .unwrap_or("an unknown module");
        if !seen.insert((osv.to_owned(), module.to_owned())) {
            continue;
        }
        let finding = ctx.finding(
            Some("go.mod"),
            None,
            Some(osv.to_owned()),
            format!("`{module}` is affected by {osv}, and the code calls it"),
        );
        if !sink.push(finding) {
            break;
        }
    }
    sink.into_findings()
}

/// Whether `stdout` is a whole govulncheck stream: every value parses and one
/// is the `config` message govulncheck writes first.
pub(crate) fn govulncheck_readable(stdout: &[u8]) -> bool {
    let text = String::from_utf8_lossy(stdout);
    json_stream(&text).is_some_and(|values| values.iter().any(|v| v.get("config").is_some()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> Ctx<'static> {
        Ctx {
            check: "c",
            root: Utf8Path::new("/repo"),
            scope: Utf8Path::new("svc"),
        }
    }

    #[test]
    fn golangci_garbage_is_no_finding() {
        assert!(golangci_lint(&ctx(), "not json\n").is_empty());
        assert!(golangci_lint(&ctx(), "{\"Issues\":null}\n").is_empty());
    }

    #[test]
    fn go_test_names_failures_with_their_package() {
        let found = go_test(
            &ctx(),
            "--- FAIL: TestA (0.00s)\n    a_test.go:7: got 2\n    \
             --- FAIL: TestA/sub (0.00s)\nFAIL\nFAIL\tex.com/a\t0.01s\n\
             ok  \tex.com/b\t0.01s\n\
             FAIL\tex.com/c [build failed]\nFAIL\n",
            "# ex.com/c\nc/c.go:3:28: undefined: x\n",
        );
        let summary: Vec<(Option<&str>, &str)> = found
            .iter()
            .map(|f| (f.rule.as_deref(), f.message.as_str()))
            .collect();
        assert_eq!(
            summary,
            [
                (Some("ex.com/a"), "`TestA` failed"),
                (Some("ex.com/a"), "`TestA/sub` failed"),
                (Some("build-failed"), "package `ex.com/c` did not build"),
                (Some("build"), "undefined: x"),
            ]
        );
        assert_eq!(found[3].path.as_deref(), Some("svc/c/c.go"));
        assert!(found[..3].iter().all(|f| f.path.is_none()));
    }

    #[test]
    fn govulncheck_counts_called_vulnerabilities_once() {
        let stream = r#"{"config":{"protocol_version":"v1.0.0"}}
{"finding":{"osv":"GO-1","trace":[{"module":"m","version":"v1"}]}}
{"finding":{"osv":"GO-1","trace":[{"module":"m","version":"v1","package":"m/p","function":"F"}]}}
{"finding":{"osv":"GO-1","trace":[{"module":"m","version":"v1","package":"m/p","function":"G"}]}}
{"finding":{"osv":"GO-2","trace":[{"module":"m","version":"v1","package":"m/p"}]}}"#;
        let found = govulncheck(&ctx(), stream);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rule.as_deref(), Some("GO-1"));
        assert_eq!(found[0].path.as_deref(), Some("svc/go.mod"));
        assert!(govulncheck_readable(stream.as_bytes()));
        assert!(!govulncheck_readable(b"{\"config\":{}}\n{\"finding\":"));
        assert!(!govulncheck_readable(b""));
        assert!(govulncheck(&ctx(), "{\"finding\":").is_empty());
    }
}
