//! Turning tool output into findings.
//!
//! Output comes from tools running over pull-request code, so it is
//! untrusted: it arrives already capped by the exec layer, and parsers stop
//! after [`MAX_FINDINGS`]. A parser that cannot read its input yields no
//! findings, never an invented pass — the exit code still decides.
//!
//! Every parser chooses what goes into a finding's fingerprint (see
//! [`vibe_check_core::result::fingerprint`]): the path, the rule and the
//! message, never a line number, a version or a commit hash, so the same
//! problem on the merge base and on the head is recognised as one problem.
//! What a parser adds as a finding's detail, such as a failed test's panic
//! message, is not part of it, but for the cause of a failed link: its message
//! is the same for every cause.
//!
//! Generic line formats live here; tool-specific ones live in `parse/cargo.rs`
//! (rustc, clippy, rustdoc, nextest, libtest, cargo-mutants, cargo-deny),
//! `parse/repo.rs` (taplo, convco, dependable), `parse/js.rs` (biome, tsc),
//! `parse/python.rs` (ruff, pyright, pytest) and `parse/go.rs`
//! (golangci-lint, `go test`, govulncheck).

use std::collections::BTreeSet;

use camino::Utf8Path;
use vibe_check_core::catalogue::OutputFormat;
use vibe_check_core::result::Finding;

mod cargo;
mod go;
mod js;
mod python;
mod repo;

pub(crate) use cargo::{cross_did_not_build, mutants_not_tested};

/// Findings kept per check.
pub const MAX_FINDINGS: usize = 5000;

/// What every parser needs to build a finding.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Ctx<'a> {
    /// The catalogue id, which every fingerprint includes.
    pub check: &'a str,
    /// The tree the check ran in, stripped from absolute paths.
    pub root: &'a Utf8Path,
    /// The check's scope, joined to relative paths.
    pub scope: &'a Utf8Path,
}

impl Ctx<'_> {
    /// `path` made repository-relative.
    #[must_use]
    pub fn path(&self, path: &str) -> String {
        normalize(path, self.root, self.scope)
    }

    /// A finding for this check.
    #[must_use]
    pub fn finding(
        &self,
        path: Option<&str>,
        line: Option<u32>,
        rule: Option<String>,
        message: String,
    ) -> Finding {
        Finding::new(self.check, path.map(|p| self.path(p)), line, rule, message)
    }
}

/// Collects findings up to [`MAX_FINDINGS`], optionally dropping repeats.
#[derive(Debug, Default)]
pub(crate) struct Sink {
    out: Vec<Finding>,
    seen: Option<BTreeSet<(String, Option<u32>)>>,
}

impl Sink {
    /// A sink that keeps every finding.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A sink that drops a finding with the fingerprint and line of one it
    /// already holds: cargo reports a library's diagnostic once per target
    /// that compiles it, and nextest repeats every failure in its summary.
    #[must_use]
    pub fn dedup() -> Self {
        Self {
            out: Vec::new(),
            seen: Some(BTreeSet::new()),
        }
    }

    /// Add a finding. Returns `false` once the sink is full.
    pub fn push(&mut self, finding: Finding) -> bool {
        if self.is_full() {
            return false;
        }
        if let Some(seen) = &mut self.seen
            && !seen.insert((finding.fingerprint.clone(), finding.line))
        {
            return true;
        }
        self.out.push(finding);
        !self.is_full()
    }

    /// Whether [`MAX_FINDINGS`] have been kept.
    #[must_use]
    pub fn is_full(&self) -> bool {
        self.out.len() >= MAX_FINDINGS
    }

    /// The findings, in the order they were reported.
    #[must_use]
    pub fn into_findings(self) -> Vec<Finding> {
        self.out
    }
}

/// Remove ANSI escape sequences, which some tools emit even into a pipe.
#[must_use]
pub fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            // CSI: parameters, then one final byte in `@`..=`~`.
            Some('[') => {
                chars.next();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            // A two-character escape, such as the `ESC ( B` charset reset.
            Some('(' | ')') => {
                chars.next();
                chars.next();
            }
            Some(_) => {
                chars.next();
            }
            None => {}
        }
    }
    out
}

/// A trailing ` [rule]` (shellcheck's `[SC2086]`, actionlint's
/// `[expression]`), split off the message.
fn split_rule(message: &str) -> (&str, Option<String>) {
    if let Some(body) = message.strip_suffix(']')
        && let Some((text, rule)) = body.rsplit_once(" [")
        && !rule.is_empty()
        && !rule.contains(char::is_whitespace)
    {
        return (text.trim_end(), Some(rule.to_owned()));
    }
    (message, None)
}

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

/// Whether a located message is an error: mypy's `error: …` or ty's
/// `error[rule] …`, never a `warning` or `note`.
fn is_error(message: &str) -> bool {
    message
        .strip_prefix("error")
        .is_some_and(|rest| rest.starts_with(':') || rest.starts_with('['))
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
    let ctx = Ctx { check, root, scope };
    let stdout = String::from_utf8_lossy(stdout);
    let stderr = String::from_utf8_lossy(stderr);
    let mut out = Vec::new();
    match format {
        OutputFormat::ExitCode => {}
        OutputFormat::Located | OutputFormat::LocatedErrors => {
            let errors_only = format == OutputFormat::LocatedErrors;
            for line in stdout.lines().chain(stderr.lines()) {
                if let Some((path, line_no, message)) = located_line(line)
                    && (!errors_only || is_error(message))
                {
                    let (message, rule) = split_rule(message);
                    out.push(ctx.finding(Some(path), Some(line_no), rule, message.to_owned()));
                }
                if out.len() >= MAX_FINDINGS {
                    break;
                }
            }
        }
        OutputFormat::PathList | OutputFormat::Rustfmt => {
            for line in stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
                out.push(ctx.finding(Some(line), None, None, "not formatted".to_owned()));
                if out.len() >= MAX_FINDINGS {
                    break;
                }
            }
        }
        OutputFormat::Sarif => sarif(check, root, scope, &stdout, &mut out),
        OutputFormat::CargoJson => out = cargo::diagnostics(&ctx, &stdout),
        OutputFormat::RustTests => out = cargo::failed_tests(&ctx, &stdout, &stderr),
        OutputFormat::CargoMutants => out = cargo::mutants(&ctx, &stdout),
        OutputFormat::CargoDeny => out = cargo::deny(&ctx, &stdout, &stderr),
        OutputFormat::Taplo => out = repo::taplo(&ctx, &stdout, &stderr),
        OutputFormat::Convco => out = repo::convco(&ctx, &stdout, &stderr),
        OutputFormat::Dependable => out = repo::dependable(&ctx, &stdout),
        OutputFormat::Biome => out = js::biome(&ctx, &stdout, &stderr),
        OutputFormat::Tsc => out = js::tsc(&ctx, &stdout, &stderr),
        OutputFormat::Ruff => out = python::ruff(&ctx, &stdout),
        OutputFormat::Pyright => out = python::pyright(&ctx, &stdout),
        OutputFormat::Pytest => out = python::pytest(&ctx, &stdout, &stderr),
        OutputFormat::GolangciLint => out = go::golangci_lint(&ctx, &stdout),
        OutputFormat::GoTest => out = go::go_test(&ctx, &stdout, &stderr),
        OutputFormat::Govulncheck => out = go::govulncheck(&ctx, &stdout),
    }
    out
}

/// Whether `stdout` is a document `format` can be read from at all, so that
/// no findings means the tool found nothing rather than that its output was
/// unreadable. This matters only where the findings decide the outcome
/// (SARIF and govulncheck's stream, whose tools exit 0 over findings); a
/// line format with no matching line is a clean run.
#[must_use]
pub fn readable(format: OutputFormat, stdout: &[u8]) -> bool {
    match format {
        OutputFormat::Sarif => serde_json::from_slice::<serde_json::Value>(stdout)
            .is_ok_and(|doc| doc.get("runs").is_some_and(serde_json::Value::is_array)),
        OutputFormat::Govulncheck => go::govulncheck_readable(stdout),
        _ => true,
    }
}

/// Why a step that ran under `format` checked less than the repository
/// configured, if its stderr says the tool ignored part of the
/// configuration: rustfmt skipping nightly-only options on another
/// toolchain, or options it does not know. Its exit status and findings then
/// describe a narrower check than the one asked for, so neither may pass it.
#[must_use]
pub fn ignored_configuration(format: OutputFormat, stderr: &[u8]) -> Option<String> {
    if format != OutputFormat::Rustfmt {
        return None;
    }
    let ignored = cargo::rustfmt_ignored(&String::from_utf8_lossy(stderr));
    if ignored.is_empty() {
        return None;
    }
    let nightly = ignored.iter().any(|o| o.ends_with("(nightly-only)"));
    Some(format!(
        "rustfmt ignored configured options, so it checked less than the repository \
         configured: {}{}",
        ignored.join(", "),
        if nightly {
            "; set `[rust] fmt = \"nightly\"` to format on nightly, or remove the \
             nightly-only options"
        } else {
            ""
        }
    ))
}

/// A failed check's output as a human reads it: cargo's JSON stream becomes
/// the diagnostics rustc rendered, golangci-lint's one-line document is
/// dropped (its text report is on stderr), govulncheck's stream of database
/// records becomes one line per called vulnerability, and anything else is
/// returned unchanged.
#[must_use]
pub fn readable_stdout(format: OutputFormat, stdout: &[u8]) -> Vec<u8> {
    match format {
        OutputFormat::CargoJson => cargo::rendered(&String::from_utf8_lossy(stdout)).into_bytes(),
        OutputFormat::GolangciLint => Vec::new(),
        OutputFormat::Govulncheck => {
            let ctx = Ctx {
                check: "",
                root: Utf8Path::new("/"),
                scope: Utf8Path::new("."),
            };
            go::govulncheck(&ctx, &String::from_utf8_lossy(stdout))
                .iter()
                .map(|f| format!("{}\n", f.message))
                .collect::<String>()
                .into_bytes()
        }
        _ => stdout.to_vec(),
    }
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
        let summary: Vec<(String, u32, Option<String>, String)> = found
            .iter()
            .map(|f| {
                (
                    f.path.clone().unwrap(),
                    f.line.unwrap(),
                    f.rule.clone(),
                    f.message.clone(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (
                    "src/a.sh".into(),
                    3,
                    Some("SC2086".into()),
                    "warning: quote this".into()
                ),
                ("b.py".into(), 10, None, "E501 line too long".into()),
                ("c.rs".into(), 1, None, "absolute".into()),
            ]
        );
    }

    #[test]
    fn located_errors_drop_warnings_and_notes() {
        // mypy's and ty's non-failing lines share the error lines' shape.
        let found = parse(
            OutputFormat::LocatedErrors,
            ".",
            "a.py:1: error: bad  [assignment]\n\
             a.py:1: note: See https://mypy.rtfd.io\n\
             a.py:2:3: error[invalid-assignment] bad\n\
             a.py:3:1: warning[unused-ignore-comment] unused\n\
             a.py:4:1: errorish: not an error\n",
        );
        let lines: Vec<u32> = found.iter().map(|f| f.line.unwrap()).collect();
        assert_eq!(lines, [1, 2]);
        assert_eq!(found[0].rule.as_deref(), Some("assignment"));
        // The same text read as plain `Located` keeps every line.
        let all = parse(
            OutputFormat::Located,
            ".",
            "a.py:1: note: n\na.py:3:1: warning[w] w\n",
        );
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn a_trailing_bracket_is_a_rule_only_when_it_is_one_word() {
        assert_eq!(
            split_rule("msg [SC2086]"),
            ("msg", Some("SC2086".to_owned()))
        );
        assert_eq!(split_rule("see [the docs]"), ("see [the docs]", None));
        assert_eq!(split_rule("x[0]"), ("x[0]", None));
        assert_eq!(split_rule("empty []"), ("empty []", None));
    }

    #[test]
    fn ansi_sequences_are_stripped() {
        assert_eq!(strip_ansi("\u{1b}[31m-a\u{1b}(B\u{1b}[m b"), "-a b");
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
    fn only_a_sarif_document_with_runs_is_readable() {
        assert!(readable(OutputFormat::Sarif, br#"{"runs":[]}"#));
        assert!(!readable(OutputFormat::Sarif, br#"{"runs":[{"results":["#));
        assert!(!readable(OutputFormat::Sarif, b""));
        assert!(!readable(OutputFormat::Sarif, br#"{"version":"2.1.0"}"#));
        assert!(readable(OutputFormat::PathList, b""));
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
    fn only_rustfmt_output_reports_ignored_configuration() {
        let warning = b"Warning: can't set `imports_granularity = Crate`, unstable features \
                        are only available in nightly channel.\n";
        let why = ignored_configuration(OutputFormat::Rustfmt, warning).unwrap();
        assert!(
            why.contains("`imports_granularity = Crate` (nightly-only)"),
            "{why}"
        );
        assert!(why.contains("fmt = \"nightly\""), "{why}");
        assert_eq!(ignored_configuration(OutputFormat::PathList, warning), None);
        assert_eq!(ignored_configuration(OutputFormat::Rustfmt, b""), None);
        let unknown = ignored_configuration(
            OutputFormat::Rustfmt,
            b"Warning: Unknown configuration option `frobnicate_width`\n",
        )
        .unwrap();
        assert!(!unknown.contains("nightly"), "{unknown}");
        assert_eq!(
            parse(OutputFormat::Rustfmt, "crates/a", "src/lib.rs\n")[0]
                .path
                .as_deref(),
            Some("crates/a/src/lib.rs")
        );
    }

    #[test]
    fn exit_code_format_extracts_nothing() {
        assert!(parse(OutputFormat::ExitCode, ".", "a.rs:1:1: x\n").is_empty());
    }
}
