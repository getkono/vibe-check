//! Parsers for the Python tools: ruff, pyright and pytest. mypy and ty print
//! located lines, which the generic parser reads.

use serde_json::Value;
use vibe_check_core::result::Finding;

use super::{Ctx, Sink, strip_ansi};

/// ruff's `--output-format json` array, from `ruff check` and from
/// `ruff format --check` alike: `code` is the rule (`F401`, or `unformatted`
/// from the formatter; `null` for a syntax error, which then goes by `name`
/// if it has one), `filename` is absolute.
pub(crate) fn ruff(ctx: &Ctx<'_>, stdout: &str) -> Vec<Finding> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(stdout.trim()) else {
        return Vec::new();
    };
    let mut sink = Sink::dedup();
    for item in &items {
        let Some(message) = item.get("message").and_then(Value::as_str) else {
            continue;
        };
        let rule = item
            .get("code")
            .and_then(Value::as_str)
            .or_else(|| item.get("name").and_then(Value::as_str))
            .map(str::to_owned);
        let path = item.get("filename").and_then(Value::as_str);
        let line = item
            .pointer("/location/row")
            .and_then(Value::as_u64)
            .and_then(|l| u32::try_from(l).ok());
        if !sink.push(ctx.finding(path, line, rule, message.to_owned())) {
            break;
        }
    }
    sink.into_findings()
}

/// pyright's `--outputjson` document: each `generalDiagnostics` entry of
/// severity `error`, which is what fails a run. Lines are zero-based there.
/// A message's first line names the problem; the indented lines after it
/// elaborate on the types involved.
pub(crate) fn pyright(ctx: &Ctx<'_>, stdout: &str) -> Vec<Finding> {
    let Ok(doc) = serde_json::from_str::<Value>(stdout.trim()) else {
        return Vec::new();
    };
    let mut sink = Sink::dedup();
    let diagnostics = doc.get("generalDiagnostics").and_then(Value::as_array);
    for diagnostic in diagnostics.into_iter().flatten() {
        if diagnostic.get("severity").and_then(Value::as_str) != Some("error") {
            continue;
        }
        let Some(message) = diagnostic.get("message").and_then(Value::as_str) else {
            continue;
        };
        let path = diagnostic.get("file").and_then(Value::as_str);
        let line = diagnostic
            .pointer("/range/start/line")
            .and_then(Value::as_u64)
            .and_then(|l| u32::try_from(l + 1).ok());
        let rule = diagnostic
            .get("rule")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let message = message.lines().next().unwrap_or_default().to_owned();
        if !sink.push(ctx.finding(path, line, rule, message)) {
            break;
        }
    }
    sink.into_findings()
}

/// pytest's short test summary: `FAILED path::test - reason` and
/// `ERROR path[::test] - reason`.
///
/// The reason is left out of the finding. It holds the values an assertion
/// compared, so the same failing test would be a new finding every time
/// those changed.
pub(crate) fn pytest(ctx: &Ctx<'_>, stdout: &str, stderr: &str) -> Vec<Finding> {
    let text = strip_ansi(&format!("{stdout}\n{stderr}"));
    let mut sink = Sink::dedup();
    for line in text.lines() {
        let (status, rest) = if let Some(rest) = line.strip_prefix("FAILED ") {
            ("failed", rest)
        } else if let Some(rest) = line.strip_prefix("ERROR ") {
            ("error", rest)
        } else {
            continue;
        };
        let id = rest.split_once(" - ").map_or(rest, |(id, _)| id).trim();
        if id.is_empty() || id.contains(char::is_whitespace) {
            continue;
        }
        let path = id.split_once("::").map_or(id, |(path, _)| path);
        let message = if status == "failed" {
            format!("`{id}` failed")
        } else {
            format!("`{id}` errored")
        };
        if !sink.push(ctx.finding(Some(path), None, Some(status.to_owned()), message)) {
            break;
        }
    }
    sink.into_findings()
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
    fn ruff_garbage_is_no_finding_and_a_syntax_error_goes_by_name() {
        assert!(ruff(&ctx(), "not json").is_empty());
        assert!(ruff(&ctx(), "{}").is_empty());
        let found = ruff(
            &ctx(),
            r#"[{"code":null,"name":"syntax-error","filename":"/repo/a.py",
                "location":{"row":3,"column":1},"message":"Expected an expression"}]"#,
        );
        assert_eq!(found[0].rule.as_deref(), Some("syntax-error"));
        assert_eq!(found[0].path.as_deref(), Some("a.py"));
        assert_eq!(found[0].line, Some(3));
    }

    #[test]
    fn pyright_skips_warnings_and_counts_lines_from_one() {
        let found = pyright(
            &ctx(),
            r#"{"generalDiagnostics":[
                {"file":"/repo/a.py","severity":"warning","message":"w","range":{"start":{"line":0}}},
                {"file":"/repo/a.py","severity":"error","message":"e","range":{"start":{"line":4}}}
            ]}"#,
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].line, Some(5));
        assert_eq!(found[0].rule, None);
    }

    #[test]
    fn pytest_findings_leave_out_the_assertion() {
        let a = pytest(&ctx(), "FAILED tests/t.py::test_a - assert 2 == 3\n", "");
        let b = pytest(&ctx(), "FAILED tests/t.py::test_a - assert 4 == 3\n", "");
        assert_eq!(a[0].fingerprint, b[0].fingerprint);
        assert_eq!(a[0].path.as_deref(), Some("tests/t.py"));
        assert_eq!(a[0].message, "`tests/t.py::test_a` failed");
        let found = pytest(&ctx(), "ERROR tests/t.py\nERROR: usage\n", "");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rule.as_deref(), Some("error"));
    }
}
