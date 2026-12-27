//! Rendering a [`Report`] or a plan: human text, JSON, GitHub workflow
//! commands, and a Markdown job summary.
//!
//! Every waiver, skip and weakening is printed in every format. A bail-out
//! that is only visible in one output is a bail-out someone will miss.

use std::borrow::Cow;
use std::fmt::Write as _;

use crate::plan::PlannedCheck;
use crate::result::{CheckResult, Outcome, Report};

/// How many findings per check a human or GitHub rendering shows.
const FINDINGS_SHOWN: usize = 20;

/// How many characters of a check's headline its [`progress`] line shows.
const PROGRESS_SHOWN: usize = 200;

/// Untrusted text, such as a commit subject, made safe to quote inside a
/// backtick code span in a notice, which every format prints: at most `max`
/// characters, then `…`, with backticks, control characters and bidi
/// controls written as `\u{..}`, so it cannot close the span, start a line,
/// or reorder what a reader sees.
#[must_use]
pub fn inline_untrusted(text: &str, max: usize) -> String {
    one_line(text, max, |c| c == '`')
}

/// At most `max` characters of `text`, then `…`, with control characters,
/// bidi controls and whatever `escaped` names written as `\u{..}`.
fn one_line(text: &str, max: usize, escaped: impl Fn(char) -> bool) -> String {
    let mut out = String::new();
    for (n, c) in text.chars().enumerate() {
        if n == max {
            out.push('…');
            break;
        }
        if escaped(c)
            || c.is_control()
            || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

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

/// What a result's line says: its outcome's explanation, after the
/// repository's own description of the check where there is one.
fn headline(result: &CheckResult) -> Cow<'_, str> {
    match &result.description {
        Some(description) => Cow::Owned(format!("{description}: {}", result.summary)),
        None => Cow::Borrowed(&result.summary),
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
            headline(result)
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
            for line in finding.detail.iter().flat_map(|d| d.lines()) {
                let _ = writeln!(out, "      {line}");
            }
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

/// The line that says how one check ended, written while others still run:
/// its outcome, id and headline, as [`human`] shows them, on one line and cut
/// short, since the report that follows has the whole of it.
///
/// The headline can carry text from pull-request code, such as the name of a
/// file a command wrote, and these lines are not inside [`github`]'s
/// `::stop-commands::`. The runner reads two forms of workflow command: `::`
/// at the start of a line, which the label and the escaped line breaks rule
/// out, and the older `##[` anywhere in one, which is escaped.
#[must_use]
pub fn progress(result: &CheckResult) -> String {
    format!(
        "{:<12} {}  {}",
        label(result.outcome),
        one_line(&result.id, usize::MAX, |_| false),
        one_line(&headline(result), PROGRESS_SHOWN, |_| false)
    )
    .replace("##[", "##\\u{5b}")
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
/// by the human text with workflow commands switched off. A finding's detail
/// follows its message inside the same escaped annotation data.
///
/// The human text carries untrusted output — finding messages and details,
/// and the log
/// tails of failed checks come from tools run over pull-request code — and
/// the runner treats any line that starts with `::` after leading whitespace
/// as a command. So it is printed between `::stop-commands::{stop_token}` and
/// `::{stop_token}::`, and nothing in it is processed as a command.
///
/// `stop_token` must be one the tools could not have predicted: a tool that
/// prints `::{stop_token}::` turns commands back on for the rest of the text.
/// This crate is pure, so the caller supplies it; it should be non-empty and
/// freshly random per run.
#[must_use]
pub fn github(report: &Report, stop_token: &str) -> String {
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
                escape_data(&headline(result))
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
            let message = match &finding.detail {
                Some(detail) => format!("{}\n{detail}", finding.message),
                None => finding.message.clone(),
            };
            let _ = writeln!(out, "::{level} {props}::{}", escape_data(&message));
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
    let _ = writeln!(out, "::stop-commands::{stop_token}");
    out.push_str(&human(report));
    let _ = writeln!(out, "::{stop_token}::");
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
            headline(result).replace('|', "\\|")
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
            "{}  ({}; {}{}{})",
            p.def.instance_id(),
            p.def.description.as_ref().unwrap_or(&p.def.summary),
            touched,
            if p.baseline { "; baseline" } else { "" },
            p.def
                .only_on()
                .map(|platforms| format!("; only on {platforms}"))
                .unwrap_or_default()
        );
        for step in &p.def.steps {
            let _ = writeln!(out, "    $ {}", step.display());
        }
        for step in &p.def.solution_steps {
            let _ = writeln!(
                out,
                "    $ {}  (instead, for a solution-style project)",
                step.display()
            );
        }
        // A required project tool's steps are the check's own, shown above.
        if let Some(project) = p.def.project_tool.as_ref().filter(|p| !p.required) {
            for step in project.steps(&project.shown_bin()) {
                let _ = writeln!(
                    out,
                    "    $ {}  (instead, where package.json declares {})",
                    step.display(),
                    project.package
                );
            }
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
        for text in [human(&report), github(&report, "token"), markdown(&report)] {
            assert!(text.contains("vendored"), "{text}");
            assert!(text.contains("check-disabled"), "{text}");
            assert!(text.contains("--skip"), "{text}");
        }
        let json = json(&report);
        assert!(json.contains("vendored") && json.contains("check-disabled"));
    }

    /// The workflow commands the Actions runner would process in `text`: it
    /// trims leading whitespace, treats a line starting `::` as a command, and
    /// while stopped processes only the line `::{token}::`.
    fn commands_run(text: &str) -> (Vec<&str>, bool) {
        let mut stopped: Option<&str> = None;
        let mut run = Vec::new();
        for line in text.lines().map(str::trim_start) {
            if let Some(token) = stopped {
                if line.strip_prefix("::").and_then(|l| l.strip_suffix("::")) == Some(token) {
                    stopped = None;
                    run.push(line);
                }
                continue;
            }
            if line.starts_with("::") {
                stopped = line.strip_prefix("::stop-commands::");
                run.push(line);
            }
        }
        (run, stopped.is_none())
    }

    #[test]
    fn tool_output_cannot_run_workflow_commands() {
        let hostile = "::error file=src/evil.rs,line=1::spoofed\n\
                       \t ::add-mask::secret\n\
                       ::stop-commands::guess\n\
                       ::guess::";
        let mut report = sample();
        report.results[0].findings[0].message = hostile.into();
        let mut logged = CheckResult::new("js.biome", "js.biome", Outcome::Fail, "exit 1");
        logged.log = hostile.into();
        report.results.push(logged);
        let mut detailed = CheckResult::new("rust.test", "rust.test", Outcome::Fail, "exit 101");
        detailed.findings.push(
            Finding::new("rust.test", None, None, None, "`t` failed".into())
                .with_detail(Some("::warning file=src/x.rs::detail spoof\n::guess::")),
        );
        report.results.push(detailed);

        let token = "t0k3n";
        let text = github(&report, token);
        for (shown, why) in [
            ("  ::error file=src/evil.rs", "finding message"),
            ("  \t ::add-mask::secret", "log tail"),
            (
                "      ::warning file=src/x.rs::detail spoof",
                "finding detail",
            ),
        ] {
            assert!(text.contains(shown), "{why} is printed: {text}");
        }
        let (run, resumed) = commands_run(&text);
        assert!(resumed, "commands are switched back on: {run:?}");
        assert_eq!(
            run[run.len() - 2..],
            ["::stop-commands::t0k3n", "::t0k3n::"]
        );
        for command in &run[..run.len() - 2] {
            assert!(
                command.starts_with("::error title=") || command.starts_with("::warning title="),
                "only vibe-check's own annotations run: {command}"
            );
        }
        assert!(
            run.iter()
                .any(|c| c.ends_with("::::error file=src/evil.rs,line=1::spoofed%0A\t ::add-mask::secret%0A::stop-commands::guess%0A::guess::")),
            "the finding's own annotation carries the hostile text only as escaped data: {run:?}"
        );
        assert!(
            run.iter()
                .any(|c| c
                    .ends_with("::`t` failed%0A::warning file=src/x.rs::detail spoof%0A::guess::")),
            "the detail rides in its finding's annotation as escaped data: {run:?}"
        );
    }

    #[test]
    fn a_progress_line_is_one_line_that_cannot_run_a_workflow_command() {
        let id = "repo.command.arch@a\n::error::id";
        let mut result = CheckResult::new(
            id,
            "repo.command.arch",
            Outcome::Fail,
            "`arch` wrote x\r\n::add-mask::a\u{202e} ##[error]b ###[warning]c",
        );
        result.description = Some("::error::D-59".into());
        assert_eq!(
            progress(&result),
            "FAIL         repo.command.arch@a\\u{a}::error::id  ::error::D-59: `arch` wrote \
             x\\u{d}\\u{a}::add-mask::a\\u{202e} ##\\u{5b}error]b ###\\u{5b}warning]c"
        );

        let long = CheckResult::new("a", "a", Outcome::Pass, "é".repeat(PROGRESS_SHOWN + 1));
        assert_eq!(
            progress(&long),
            format!("PASS         a  {}…", "é".repeat(PROGRESS_SHOWN))
        );
    }

    #[test]
    fn a_description_is_shown_beside_the_outcome_in_every_format() {
        let id = "repo.command.arch";
        let mut report = sample();
        report.results = vec![CheckResult::new(id, id, Outcome::Fail, "`arch` exit 1")];
        let without = [
            human(&report),
            github(&report, "token"),
            markdown(&report),
            json(&report),
        ];
        // Absent, every line is what it was before descriptions existed.
        assert!(without[0].contains("FAIL         repo.command.arch  `arch` exit 1\n"));
        assert!(
            without[1].starts_with("::error title=repo.command.arch (fail)::`arch` exit 1\n"),
            "{}",
            without[1]
        );
        assert!(without[2].contains("| FAIL | `repo.command.arch` | `arch` exit 1 |\n"));
        assert!(!without[3].contains("description"));

        report.results[0].description = Some("D-59 — 100% one-way | edges".into());
        let human = human(&report);
        let line = "repo.command.arch  D-59 — 100% one-way | edges: `arch` exit 1\n";
        assert!(human.contains(line), "{human}");
        let github = github(&report, "token");
        assert!(
            github.starts_with(
                "::error title=repo.command.arch (fail)::D-59 — 100%25 one-way | edges: \
                 `arch` exit 1\n"
            ),
            "{github}"
        );
        assert!(github.contains(line), "{github}");
        let markdown = markdown(&report);
        assert!(
            markdown.contains("| D-59 — 100% one-way \\| edges: `arch` exit 1 |\n"),
            "{markdown}"
        );
        let json: serde_json::Value = serde_json::from_str(&json(&report)).unwrap();
        assert_eq!(
            json["results"][0]["description"],
            "D-59 — 100% one-way | edges"
        );
        assert_eq!(json["results"][0]["summary"], "`arch` exit 1");
    }

    #[test]
    fn a_plan_names_a_command_by_its_description_and_the_platforms_it_is_limited_to() {
        let plan = |extra: &str| {
            let config = crate::config::Config::parse(&format!(
                "version = 1\n[repo]\n[[repo.command]]\nname = \"arch\"\n\
                 command = [\"arch\"]\n{extra}"
            ))
            .unwrap();
            let planned: Vec<PlannedCheck> = crate::catalogue::build(&config)
                .into_iter()
                .map(|def| PlannedCheck {
                    def,
                    baseline: false,
                    touched: None,
                })
                .collect();
            plan_human(&planned)
        };
        let (without, with) = (plan(""), plan("description = \"D-59\"\n"));
        assert!(
            without.contains("repo.command.arch  (repository command `arch`; "),
            "{without}"
        );
        assert!(with.contains("repo.command.arch  (D-59; "), "{with}");
        assert!(!with.contains("only on"), "{with}");
        let limited = plan("platforms = [\"macos\", \"linux\"]\n");
        assert!(
            limited.contains("; change unknown; only on linux, macos)\n"),
            "{limited}"
        );
    }

    #[test]
    fn a_finding_detail_is_printed_under_its_message() {
        let mut report = sample();
        report.results[0].findings[0] = report.results[0].findings[0]
            .clone()
            .with_detail(Some("panicked at src/a.rs:1:1:\nboom"));
        let text = human(&report);
        assert!(
            text.contains("really\n      panicked at src/a.rs:1:1:\n      boom\n"),
            "{text}"
        );
        assert!(json(&report).contains(r#""detail": "panicked at src/a.rs:1:1:\nboom""#));
    }

    #[test]
    fn annotations_escape_their_payloads() {
        let text = github(&sample(), "token");
        assert!(
            text.contains("file=src/a%2Cb.rs,line=3::100%25 wrong%0Areally"),
            "{text}"
        );
        assert!(text.contains("::warning title=repo.typos (waived)::failed"));
    }

    #[test]
    fn untrusted_inline_text_is_capped_and_cannot_escape_its_code_span() {
        assert_eq!(
            inline_untrusted("Revert \"feat: x\"", 72),
            "Revert \"feat: x\""
        );
        assert_eq!(
            inline_untrusted("a`b\r::error::x\u{202e}c\u{7}", 72),
            "a\\u{60}b\\u{d}::error::x\\u{202e}c\\u{7}"
        );
        assert_eq!(
            inline_untrusted(&"é".repeat(100), 72),
            format!("{}…", "é".repeat(72))
        );
        assert_eq!(inline_untrusted(&"x".repeat(72), 72), "x".repeat(72));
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
