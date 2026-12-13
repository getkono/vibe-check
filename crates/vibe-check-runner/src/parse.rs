//! Turning tool output into findings.
//!
//! Output comes from tools running over pull-request code, so it is
//! untrusted: it arrives already capped by the exec layer, and parsers stop
//! after [`MAX_FINDINGS`]. A parser that cannot read its input yields no
//! findings, never an invented pass — the exit code still decides.
//!
//! Tool-specific parsers (clippy JSON, nextest, cargo-deny, ruff, golangci,
//! biome, typos, dependable) plug in here as further [`OutputFormat`]s.

use camino::Utf8Path;
use vibe_check_core::catalogue::OutputFormat;
use vibe_check_core::result::Finding;

/// Findings kept per check.
pub const MAX_FINDINGS: usize = 5000;

/// Make a path repository-relative: strip `./`, and the scope or root prefix
/// from an absolute path.
fn normalize(path: &str, root: &Utf8Path, scope: &Utf8Path) -> String {
    let path = path.trim();
    let path = path.strip_prefix("./").unwrap_or(path);
    let p = Utf8Path::new(path);
    if p.is_absolute() {
        if let Ok(rel) = p.strip_prefix(root) {
            return rel.to_string();
        }
        return path.to_owned();
    }
    if scope == "." {
        path.to_owned()
    } else {
        scope.join(path).to_string()
    }
}

/// `path:line[:col]: message`.
fn located_line(line: &str) -> Option<(&str, u32, &str)> {
    let mut parts = line.splitn(4, ':');
    let path = parts.next()?;
    if path.is_empty() || path.starts_with(' ') || path.contains('\t') {
        return None;
    }
    let line_no: u32 = parts.next()?.trim().parse().ok()?;
    let rest_a = parts.next()?;
    let message = match (rest_a.trim().parse::<u32>(), parts.next()) {
        (Ok(_col), Some(rest)) => rest,
        _ => {
            // No column: everything after `path:line:` is the message.
            let consumed = path.len() + 1 + line.split(':').nth(1)?.len() + 1;
            line.get(consumed..)?
        }
    };
    let message = message.trim();
    (!message.is_empty()).then_some((path, line_no, message))
}

/// Parse a check's output.
#[must_use]
pub fn findings(
    format: OutputFormat,
    check: &str,
    root: &Utf8Path,
    scope: &Utf8Path,
    stdout: &[u8],
    stderr: &[u8],
) -> Vec<Finding> {
    let stdout = String::from_utf8_lossy(stdout);
    let mut out = Vec::new();
    match format {
        OutputFormat::ExitCode => {}
        OutputFormat::Located => {
            let stderr = String::from_utf8_lossy(stderr);
            for line in stdout.lines().chain(stderr.lines()) {
                if let Some((path, line_no, message)) = located_line(line) {
                    out.push(Finding::new(
                        check,
                        Some(normalize(path, root, scope)),
                        Some(line_no),
                        None,
                        message.to_owned(),
                    ));
                }
                if out.len() >= MAX_FINDINGS {
                    break;
                }
            }
        }
        OutputFormat::PathList => {
            for line in stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
                out.push(Finding::new(
                    check,
                    Some(normalize(line, root, scope)),
                    None,
                    None,
                    "not formatted".to_owned(),
                ));
                if out.len() >= MAX_FINDINGS {
                    break;
                }
            }
        }
        OutputFormat::Sarif => sarif(check, root, scope, &stdout, &mut out),
    }
    out
}

fn sarif(check: &str, root: &Utf8Path, scope: &Utf8Path, text: &str, out: &mut Vec<Finding>) {
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(text) else {
        return;
    };
    let runs = doc.get("runs").and_then(|r| r.as_array());
    for run in runs.into_iter().flatten() {
        let results = run.get("results").and_then(|r| r.as_array());
        for result in results.into_iter().flatten() {
            let rule = result
                .get("ruleId")
                .and_then(|r| r.as_str())
                .map(str::to_owned);
            let message = result
                .pointer("/message/text")
                .and_then(|m| m.as_str())
                .unwrap_or("(no message)")
                .to_owned();
            let location = result.pointer("/locations/0/physicalLocation");
            let path = location
                .and_then(|l| l.pointer("/artifactLocation/uri"))
                .and_then(|u| u.as_str())
                .map(|u| normalize(u.strip_prefix("file://").unwrap_or(u), root, scope));
            let line = location
                .and_then(|l| l.pointer("/region/startLine"))
                .and_then(serde_json::Value::as_u64)
                .and_then(|l| u32::try_from(l).ok());
            out.push(Finding::new(check, path, line, rule, message));
            if out.len() >= MAX_FINDINGS {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = "/repo";

    fn parse(format: OutputFormat, scope: &str, stdout: &str) -> Vec<Finding> {
        findings(
            format,
            "c",
            Utf8Path::new(ROOT),
            Utf8Path::new(scope),
            stdout.as_bytes(),
            b"",
        )
    }

    #[test]
    fn located_lines_with_and_without_columns() {
        let found = parse(
            OutputFormat::Located,
            ".",
            "src/a.sh:3:5: warning: quote this [SC2086]\n\
             ./b.py:10: E501 line too long\n\
             Found 2 errors.\n\
             /repo/c.rs:1:1: absolute\n",
        );
        let summary: Vec<(String, u32, String)> = found
            .iter()
            .map(|f| (f.path.clone().unwrap(), f.line.unwrap(), f.message.clone()))
            .collect();
        assert_eq!(
            summary,
            [
                ("src/a.sh".into(), 3, "warning: quote this [SC2086]".into()),
                ("b.py".into(), 10, "E501 line too long".into()),
                ("c.rs".into(), 1, "absolute".into()),
            ]
        );
    }

    #[test]
    fn scope_relative_paths_become_repository_relative() {
        let found = parse(OutputFormat::PathList, "svc", "main.go\n\n");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path.as_deref(), Some("svc/main.go"));
    }

    #[test]
    fn sarif_results_become_findings_and_garbage_becomes_none() {
        let doc = r#"{"version":"2.1.0","runs":[{"results":[
            {"ruleId":"excessive-permissions","message":{"text":"too broad"},
             "locations":[{"physicalLocation":{"artifactLocation":{"uri":".github/workflows/ci.yml"},
             "region":{"startLine":7}}}]}]}]}"#;
        let found = parse(OutputFormat::Sarif, ".", doc);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rule.as_deref(), Some("excessive-permissions"));
        assert_eq!(found[0].line, Some(7));
        assert!(parse(OutputFormat::Sarif, ".", "not json").is_empty());
    }

    #[test]
    fn findings_are_capped() {
        let many: String = (0..MAX_FINDINGS + 10).map(|i| format!("f{i}\n")).collect();
        assert_eq!(
            parse(OutputFormat::PathList, ".", &many).len(),
            MAX_FINDINGS
        );
    }

    #[test]
    fn exit_code_format_extracts_nothing() {
        assert!(parse(OutputFormat::ExitCode, ".", "a.rs:1:1: x\n").is_empty());
    }
}
