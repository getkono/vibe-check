//! Rendering a [`Report`] or a plan: human text, JSON, GitHub workflow
//! commands, and a Markdown job summary.
//!
//! Every waiver, skip and weakening is printed in every format. A bail-out
//! that is only visible in one output is a bail-out someone will miss.

use std::fmt::Write as _;

use crate::plan::PlannedCheck;
use crate::result::{CheckResult, Outcome, Report};

/// How many findings per check a human or GitHub rendering shows.
const FINDINGS_SHOWN: usize = 20;

fn label(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Pass => "PASS",
        Outcome::Fail => "FAIL",
        Outcome::Error => "ERROR",
        Outcome::Skipped => "SKIP",
        Outcome::Waived => "WAIVED",
        Outcome::Cached => "CACHED",
        Outcome::PreExisting => "PRE-EXISTING",
    }
}

fn tally_line(report: &Report) -> String {
    let parts: Vec<String> = report
        .tally()
        .into_iter()
        .map(|(outcome, n)| format!("{n} {}", outcome.as_str()))
        .collect();
    let verdict = if report.is_blocking() {
        "blocking"
    } else {
        "ok"
    };
    format!(
        "{} check(s): {} — {verdict}",
        report.results.len(),
        if parts.is_empty() {
            "none".to_owned()
        } else {
            parts.join(", ")
        }
    )
}

fn waiver_line(result: &CheckResult) -> Option<String> {
    let waiver = result.waiver.as_ref()?;
    Some(format!(
        "{} waived by {}{}: {}",
        result.id,
        waiver.source,
        waiver
            .until
            .as_deref()
            .map(|u| format!(" until {u}"))
            .unwrap_or_default(),
        waiver.reason
    ))
}

/// Plain text for a terminal.
#[must_use]
pub fn human(report: &Report) -> String {
    let mut out = String::new();
    let width = report.results.iter().map(|r| r.id.len()).max().unwrap_or(0);
    for result in &report.results {
        let _ = writeln!(
            out,
            "{:<12} {:<width$}  {}",
            label(result.outcome),
            result.id,
            result.summary
        );
    }
    for result in report
        .results
        .iter()
        .filter(|r| r.outcome.is_blocking() || r.outcome == Outcome::Waived)
    {
        let new: Vec<_> = result.findings.iter().filter(|f| !f.pre_existing).collect();
        if new.is_empty() && result.log.is_empty() {
            continue;
        }
        let _ = writeln!(out, "\n--- {} ({})", result.id, result.outcome.as_str());
        for finding in new.iter().take(FINDINGS_SHOWN) {
            let location = match (&finding.path, finding.line) {
                (Some(p), Some(l)) => format!("{p}:{l}: "),
                (Some(p), None) => format!("{p}: "),
                _ => String::new(),
            };
            let _ = writeln!(out, "  {location}{}", finding.message);
        }
        if new.len() > FINDINGS_SHOWN {
            let _ = writeln!(out, "  … and {} more", new.len() - FINDINGS_SHOWN);
        }
        if new.is_empty() {
            for line in result.log.lines() {
                let _ = writeln!(out, "  {line}");
            }
        }
    }
    let waivers: Vec<String> = report.results.iter().filter_map(waiver_line).collect();
    if !waivers.is_empty() {
        let _ = writeln!(out, "\nWaivers in force:");
        for line in waivers {
            let _ = writeln!(out, "  {line}");
        }
    }
    if !report.weakenings.is_empty() {
        let _ = writeln!(out, "\nConfiguration weaker than on the merge base:");
        for w in &report.weakenings {
            let _ = writeln!(out, "  [{}] {}", w.kind, w.detail);
        }
    }
    if !report.notices.is_empty() {
        let _ = writeln!(out, "\nNotices:");
        for notice in &report.notices {
            let _ = writeln!(out, "  {notice}");
        }
    }
    let _ = writeln!(out, "\n{}", tally_line(report));
    out
}

/// The report as pretty JSON.
#[must_use]
pub fn json(report: &Report) -> String {
    serde_json::to_string_pretty(report)
        .unwrap_or_else(|e| format!("{{\"error\":\"cannot render report: {e}\"}}"))
}

/// Escape the message part of a workflow command.
fn escape_data(s: &str) -> String {
    s.replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

/// Escape a property value of a workflow command.
fn escape_property(s: &str) -> String {
    escape_data(s).replace(':', "%3A").replace(',', "%2C")
}

/// GitHub Actions workflow commands: one annotation per new finding of a
/// blocking or waived check, or one per such check without findings, followed
/// by the human text.
#[must_use]
pub fn github(report: &Report) -> String {
    let mut out = String::new();
    for result in &report.results {
        let level = match result.outcome {
            Outcome::Fail | Outcome::Error => "error",
            Outcome::Waived => "warning",
            _ => continue,
        };
        let title = escape_property(&format!("{} ({})", result.id, result.outcome.as_str()));
        let new: Vec<_> = result.findings.iter().filter(|f| !f.pre_existing).collect();
        if new.is_empty() {
            let _ = writeln!(
                out,
                "::{level} title={title}::{}",
                escape_data(&result.summary)
            );
        }
        for finding in new.iter().take(FINDINGS_SHOWN * 5) {
            let mut props = format!("title={title}");
            if let Some(path) = &finding.path {
                let _ = write!(props, ",file={}", escape_property(path));
                if let Some(line) = finding.line {
                    let _ = write!(props, ",line={line}");
                }
            }
            let _ = writeln!(out, "::{level} {props}::{}", escape_data(&finding.message));
        }
    }
    for line in report.results.iter().filter_map(waiver_line) {
        let _ = writeln!(
            out,
            "::warning title=vibe-check waiver::{}",
            escape_data(&line)
        );
    }
    for w in &report.weakenings {
        let _ = writeln!(
            out,
            "::warning title=vibe-check configuration weakened::{}",
            escape_data(&format!("[{}] {}", w.kind, w.detail))
        );
    }
    out.push_str(&human(report));
    out
}

/// A Markdown job summary.
#[must_use]
pub fn markdown(report: &Report) -> String {
    let mut out = String::from("## vibe-check\n\n");
    let _ = writeln!(out, "**{}**\n", tally_line(report));
    out.push_str("| Result | Check | Summary |\n|---|---|---|\n");
    for result in &report.results {
        let _ = writeln!(
            out,
            "| {} | `{}` | {} |",
            label(result.outcome),
            result.id,
            result.summary.replace('|', "\\|")
        );
    }
    let waivers: Vec<String> = report.results.iter().filter_map(waiver_line).collect();
    if !waivers.is_empty() {
        out.push_str("\n### Waivers in force\n\n");
        for line in waivers {
            let _ = writeln!(out, "- {line}");
        }
    }
    if !report.weakenings.is_empty() {
        out.push_str("\n### Configuration weaker than on the merge base\n\n");
        for w in &report.weakenings {
            let _ = writeln!(out, "- **{}**: {}", w.kind, w.detail);
        }
    }
    if !report.notices.is_empty() {
        out.push_str("\n### Notices\n\n");
        for notice in &report.notices {
            let _ = writeln!(out, "- {notice}");
        }
    }
    out
}

/// The plan as text: each check, why it runs, and what it runs.
#[must_use]
pub fn plan_human(planned: &[PlannedCheck]) -> String {
    let mut out = String::new();
    for p in planned {
        let touched = match p.touched {
            Some(true) => "touched by this change",
            Some(false) => "untouched by this change",
            None => "change unknown",
        };
        let _ = writeln!(
            out,
            "{}  ({}; {}{})",
            p.def.instance_id(),
            p.def.summary,
            touched,
            if p.baseline { "; baseline" } else { "" }
        );
        for step in &p.def.steps {
            let _ = writeln!(out, "    $ {}", step.display());
        }
    }
    let _ = writeln!(out, "{} check(s) planned", planned.len());
    out
}

/// The plan as JSON.
#[must_use]
pub fn plan_json(planned: &[PlannedCheck]) -> String {
    serde_json::to_string_pretty(planned)
        .unwrap_or_else(|e| format!("{{\"error\":\"cannot render plan: {e}\"}}"))
}

/// A GitHub Actions matrix, one entry per check instance that is not only a
/// prerequisite of another: `{"include":[{"check":"rust.clippy"},…]}`.
#[must_use]
pub fn plan_github_matrix(planned: &[PlannedCheck]) -> String {
    let required: std::collections::BTreeSet<&str> = planned
        .iter()
        .flat_map(|p| p.def.requires.iter().map(String::as_str))
        .collect();
    let include: Vec<serde_json::Value> = planned
        .iter()
        .map(|p| p.def.instance_id())
        .filter(|id| !required.contains(id.as_str()))
        .map(|id| serde_json::json!({ "check": id }))
        .collect();
    serde_json::json!({ "include": include }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::result::{AppliedWaiver, Finding, Weakening};

    fn sample() -> Report {
        let mut fail = CheckResult::new("rust.clippy", "rust.clippy", Outcome::Fail, "1 finding");
        fail.findings.push(Finding::new(
            "rust.clippy",
            Some("src/a,b.rs".into()),
            Some(3),
            None,
            "100% wrong\nreally".into(),
        ));
        let mut waived = CheckResult::new("repo.typos", "repo.typos", Outcome::Waived, "failed");
        waived.waiver = Some(AppliedWaiver {
            source: "vibe-check.toml".into(),
            reason: "vendored".into(),
            until: Some("2027-01-01".into()),
        });
        Report {
            version: 1,
            base: None,
            head: None,
            results: vec![
                fail,
                waived,
                CheckResult::new("rust.fmt", "rust.fmt", Outcome::Pass, "ok"),
            ],
            weakenings: vec![Weakening {
                kind: "check-disabled".into(),
                detail: "`rust.docs`".into(),
            }],
            notices: vec!["`repo.commits` skipped with --skip".into()],
        }
    }

    #[test]
    fn every_format_prints_waivers_weakenings_and_notices() {
        let report = sample();
        for text in [human(&report), github(&report), markdown(&report)] {
            assert!(text.contains("vendored"), "{text}");
            assert!(text.contains("check-disabled"), "{text}");
            assert!(text.contains("--skip"), "{text}");
        }
        let json = json(&report);
        assert!(json.contains("vendored") && json.contains("check-disabled"));
    }

    #[test]
    fn annotations_escape_their_payloads() {
        let text = github(&sample());
        assert!(
            text.contains("file=src/a%2Cb.rs,line=3::100%25 wrong%0Areally"),
            "{text}"
        );
        assert!(text.contains("::warning title=repo.typos (waived)::failed"));
    }

    #[test]
    fn the_tally_names_the_verdict() {
        let text = human(&sample());
        assert!(
            text.contains("3 check(s): 1 pass, 1 fail, 1 waived — blocking"),
            "{text}"
        );
    }
}
