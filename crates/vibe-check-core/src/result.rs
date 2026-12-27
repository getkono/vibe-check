//! The result model and the exit-code contract.
//!
//! Fail-closed is the one rule that matters: a check that could not run is an
//! [`Outcome::Error`], and an error blocks exactly like a failure. Nothing
//! that went wrong is ever reported as a pass.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// What happened to one check.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// The check ran and passed.
    Pass,
    /// The check ran and found problems. Blocks.
    Fail,
    /// The check could not run or could not be read. Blocks.
    Error,
    /// Not run: deselected locally with `--skip`, or a local run without a
    /// merge base for a check that needs one.
    Skipped,
    /// Failed or errored, and a live waiver covers it.
    Waived,
    /// A previous run passed with identical inputs.
    Cached,
    /// Failed, but every finding already exists on the merge base.
    PreExisting,
}

impl Outcome {
    /// Whether this outcome blocks the change.
    #[must_use]
    pub const fn is_blocking(self) -> bool {
        matches!(self, Self::Fail | Self::Error)
    }

    /// The lowercase name used in every output format.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Error => "error",
            Self::Skipped => "skipped",
            Self::Waived => "waived",
            Self::Cached => "cached",
            Self::PreExisting => "pre-existing",
        }
    }
}

/// One problem a tool reported.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Finding {
    /// Stable identity across line shifts: see [`fingerprint`].
    pub fingerprint: String,
    /// Repository-relative path, when the tool named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// 1-based line, when the tool named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// The tool's rule identifier, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// What is wrong.
    pub message: String,
    /// Why, when the tool said more than the message holds: a failed test's
    /// panic message and location. Untrusted tool output, bounded by
    /// [`Finding::with_detail`], and outside the [`fingerprint`], so the same
    /// failure with a different panic text is still the same finding. Only a
    /// failed link's fingerprint is made from its cause as well.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Whether the same finding exists on the merge base.
    #[serde(default)]
    pub pre_existing: bool,
}

/// Lines of a [`Finding::detail`] kept.
pub const DETAIL_MAX_LINES: usize = 12;
/// Bytes of a [`Finding::detail`] kept.
pub const DETAIL_MAX_BYTES: usize = 1024;

impl Finding {
    /// This finding with `detail` attached, bounded to [`DETAIL_MAX_LINES`]
    /// lines and [`DETAIL_MAX_BYTES`] bytes, with a final `…` where anything
    /// was cut. Blank lines around it and trailing whitespace are dropped, and
    /// a detail with nothing left is none.
    #[must_use]
    pub fn with_detail(mut self, detail: Option<&str>) -> Self {
        self.detail = detail.and_then(bound_detail);
        self
    }

    /// A finding with its fingerprint computed for `check`.
    #[must_use]
    pub fn new(
        check: &str,
        path: Option<String>,
        line: Option<u32>,
        rule: Option<String>,
        message: String,
    ) -> Self {
        let fingerprint = fingerprint(check, path.as_deref(), rule.as_deref(), &message);
        Self {
            fingerprint,
            path,
            line,
            rule,
            message,
            detail: None,
            pre_existing: false,
        }
    }
}

/// `detail` cut to [`DETAIL_MAX_LINES`] lines and [`DETAIL_MAX_BYTES`] bytes
/// on a character boundary, or `None` when nothing but whitespace is left.
fn bound_detail(detail: &str) -> Option<String> {
    let lines: Vec<&str> = detail.lines().map(str::trim_end).collect();
    let start = lines.iter().position(|l| !l.is_empty())?;
    let end = lines.iter().rposition(|l| !l.is_empty())? + 1;
    let lines = &lines[start..end];
    let mut out = String::new();
    let mut cut = lines.len() > DETAIL_MAX_LINES;
    for line in lines.iter().take(DETAIL_MAX_LINES) {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
    }
    if out.len() > DETAIL_MAX_BYTES {
        let mut at = DETAIL_MAX_BYTES;
        while !out.is_char_boundary(at) {
            at -= 1;
        }
        out.truncate(at);
        cut = true;
    }
    if cut {
        out.push('…');
    }
    Some(out)
}

/// The identity of a finding: the check, the path, the rule and the message,
/// but not the line, so a finding that only moved is still the same finding.
///
/// A path inside a cargo build script's `OUT_DIR` enters with that prefix
/// replaced by `<OUT_DIR:pkg>/`, because the directory's hash differs
/// between the head checkout and the merge-base worktree.
#[must_use]
pub fn fingerprint(check: &str, path: Option<&str>, rule: Option<&str>, message: &str) -> String {
    let path = path.map(stable_out_dir_path);
    let mut hasher = blake3::Hasher::new();
    for part in [
        check,
        path.as_deref().unwrap_or(""),
        rule.unwrap_or(""),
        message.trim(),
    ] {
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    format!("blake3:{}", &hasher.finalize().to_hex()[..32])
}

/// `path` with a cargo build script's output directory replaced by
/// `<OUT_DIR:pkg>/`: `<target-dir>/<profile>/build/<pkg>-<hash>/out/`, or
/// `build/<pkg>/<hash>/out/` under cargo's newer build-dir layout.
///
/// Cargo derives `<hash>` from the package's build inputs and the workspace
/// location, so the head checkout and the merge-base worktree put the same
/// generated file under different names, and a baseline could never match a
/// finding in generated code. The target dir and profile go too: they say
/// where cargo built, not which file it generated. Any other path is
/// returned unchanged.
fn stable_out_dir_path(path: &str) -> std::borrow::Cow<'_, str> {
    fn is_hash(s: &str) -> bool {
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())
    }
    let parts: Vec<&str> = path.split('/').collect();
    // The innermost `build/.../out` wins; `found` is where the generated
    // file's own path starts, after that `out`.
    let found = (0..parts.len()).rev().find_map(|i| {
        let after = parts.get(i + 1..)?;
        if parts[i] != "build" {
            return None;
        }
        match after {
            [hashed, "out", ..] => {
                let (pkg, hash) = hashed.rsplit_once('-')?;
                (!pkg.is_empty() && is_hash(hash)).then_some((i + 3, pkg))
            }
            [pkg, hash, "out", ..] => (!pkg.is_empty() && is_hash(hash)).then_some((i + 4, *pkg)),
            _ => None,
        }
    });
    match found {
        Some((start, pkg)) => {
            let mut stable = format!("<OUT_DIR:{pkg}>");
            for part in &parts[start..] {
                stable.push('/');
                stable.push_str(part);
            }
            std::borrow::Cow::Owned(stable)
        }
        None => std::borrow::Cow::Borrowed(path),
    }
}

/// A waiver that changed an outcome, carried on the result so it is printed.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct AppliedWaiver {
    /// Where the waiver came from: `vibe-check.toml` or a commit trailer.
    pub source: String,
    /// The waiver's stated reason.
    pub reason: String,
    /// Last day it applies, for config waivers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
}

/// The result of one check instance.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct CheckResult {
    /// Instance id, such as `rust.clippy` or `js.test@web`.
    pub id: String,
    /// Catalogue id.
    pub check: String,
    /// What happened.
    pub outcome: Outcome,
    /// The repository's own line saying what the check is, where its
    /// configuration gives one. Shown beside `summary`, never instead of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// One line explaining the outcome.
    pub summary: String,
    /// Findings the tool reported, when its output is structured.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<Finding>,
    /// The tail of the tool's output, for failures and errors.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub log: String,
    /// The waiver that turned a block into `waived`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiver: Option<AppliedWaiver>,
    /// For a [`Outcome::Waived`] result, the blocking outcome the waiver
    /// covered (`fail` or `error`). A waiver hides the block, not what
    /// happened: a waived ERROR still ran nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waived_outcome: Option<Outcome>,
    /// Each tool the check ran, to the version it reported: by tool-map id
    /// for a tool the tool map (or the repository's mise pin) provides, and
    /// by package name (`@biomejs/biome`) for the project's own install of
    /// it. Empty where the check stopped before its tools were probed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, String>,
    /// Wall-clock duration in milliseconds. Display only.
    #[serde(default)]
    pub duration_ms: u64,
}

impl CheckResult {
    /// A result with no findings, log or waiver.
    #[must_use]
    pub fn new(id: &str, check: &str, outcome: Outcome, summary: impl Into<String>) -> Self {
        Self {
            id: id.to_owned(),
            check: check.to_owned(),
            outcome,
            description: None,
            summary: summary.into(),
            findings: Vec::new(),
            log: String::new(),
            waiver: None,
            waived_outcome: None,
            tools: BTreeMap::new(),
            duration_ms: 0,
        }
    }

    /// Mark findings that also exist on the merge base, and downgrade a
    /// failure to [`Outcome::PreExisting`] when every finding does.
    ///
    /// `base_counts` is how many times each fingerprint occurs on the merge
    /// base. A fingerprint carries no line number, so the head may repeat one
    /// the base has: only as many head copies as the base has are
    /// pre-existing, and every copy beyond that is new.
    ///
    /// `incomparable` is the caller's reason the two runs cannot be compared
    /// finding for finding: an output cut at a cap, or a base run that failed
    /// differently (another step or exit code), so the head failure may hold
    /// something no parser turned into a finding. Findings are still marked,
    /// but the failure keeps blocking.
    ///
    /// A failure with no findings cannot be compared either, so it keeps
    /// blocking: "we could not tell what is new" is not "nothing is new".
    ///
    /// Whatever the verdict, the summary says the baseline ran and how many
    /// findings it matched, so a run where nothing matched is told apart
    /// from one where no baseline ran at all.
    pub fn apply_baseline(
        &mut self,
        base_counts: &BTreeMap<String, usize>,
        incomparable: Option<&str>,
    ) {
        let mut left = base_counts.clone();
        for finding in &mut self.findings {
            finding.pre_existing = match left.get_mut(&finding.fingerprint) {
                Some(n) if *n > 0 => {
                    *n -= 1;
                    true
                }
                _ => false,
            };
        }
        if self.outcome != Outcome::Fail {
            return;
        }
        if self.findings.is_empty() {
            self.summary = format!(
                "{}; baseline ran, but the failure names no finding to compare, so it \
                 still blocks",
                self.summary
            );
            return;
        }
        let matched = self.findings.iter().filter(|f| f.pre_existing).count();
        if matched < self.findings.len() {
            self.summary = format!(
                "{}; baseline ran: {matched} of {} finding(s) already on the merge base",
                self.summary,
                self.findings.len()
            );
            return;
        }
        match incomparable {
            Some(reason) => {
                self.summary = format!(
                    "{}; every finding is on the merge base, but it still blocks: {reason}",
                    self.summary
                );
            }
            None => {
                self.outcome = Outcome::PreExisting;
                self.summary = format!(
                    "{} finding(s), all already present on the merge base",
                    self.findings.len()
                );
            }
        }
    }

    /// Record that the baseline for this failure could not be established:
    /// the merge-base checkout could not be made, or its run errored or
    /// produced nothing comparable. No finding is pre-existing, and the
    /// result becomes [`Outcome::Error`], because the check could not do
    /// what it was configured to do. It blocks either way; the outcome says
    /// why.
    pub fn baseline_unavailable(&mut self, why: &str) {
        for finding in &mut self.findings {
            finding.pre_existing = false;
        }
        self.outcome = Outcome::Error;
        self.summary = format!("{}; baseline unavailable: {why}", self.summary);
    }
}

/// How many times each fingerprint occurs in `findings`.
#[must_use]
pub fn fingerprint_counts(findings: &[Finding]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for finding in findings {
        *counts.entry(finding.fingerprint.clone()).or_insert(0) += 1;
    }
    counts
}

/// A configuration change that makes checking weaker than on the merge base.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Weakening {
    /// What kind of weakening.
    pub kind: String,
    /// What, specifically.
    pub detail: String,
}

/// Everything one run produced.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct Report {
    /// Report format version.
    pub version: u32,
    /// The merge base, when one was resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The head commit, when the repository has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// One result per planned check instance, sorted by id.
    pub results: Vec<CheckResult>,
    /// Configuration changes that weaken checking relative to the merge base.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub weakenings: Vec<Weakening>,
    /// Waivers and skips in force, and other things the reader must see.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notices: Vec<String>,
}

/// Exit status: nothing blocks.
pub const EXIT_OK: u8 = 0;
/// Exit status: at least one check failed or could not run.
pub const EXIT_BLOCKING: u8 = 1;
/// Exit status: the configuration or command line was rejected.
pub const EXIT_USAGE: u8 = 2;

impl Report {
    /// Whether any result blocks.
    #[must_use]
    pub fn is_blocking(&self) -> bool {
        self.results.iter().any(|r| r.outcome.is_blocking())
    }

    /// The process exit status for this report.
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        if self.is_blocking() {
            EXIT_BLOCKING
        } else {
            EXIT_OK
        }
    }

    /// How many results have each outcome, in outcome order.
    #[must_use]
    pub fn tally(&self) -> Vec<(Outcome, usize)> {
        let mut counts = BTreeMap::new();
        for result in &self.results {
            *counts.entry(result.outcome).or_insert(0_usize) += 1;
        }
        counts.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failing(findings: Vec<Finding>) -> CheckResult {
        let mut result = CheckResult::new("c", "c", Outcome::Fail, "failed");
        result.findings = findings;
        result
    }

    #[test]
    fn only_fail_and_error_block() {
        for outcome in [
            Outcome::Pass,
            Outcome::Skipped,
            Outcome::Waived,
            Outcome::Cached,
            Outcome::PreExisting,
        ] {
            assert!(!outcome.is_blocking(), "{outcome:?}");
        }
        assert!(Outcome::Fail.is_blocking());
        assert!(Outcome::Error.is_blocking());
    }

    #[test]
    fn an_empty_report_exits_zero_and_a_blocking_one_exits_one() {
        let mut report = Report::default();
        assert_eq!(report.exit_code(), EXIT_OK);
        report
            .results
            .push(CheckResult::new("a", "a", Outcome::Error, "missing tool"));
        assert_eq!(report.exit_code(), EXIT_BLOCKING);
        assert_ne!(EXIT_USAGE, EXIT_BLOCKING);
    }

    #[test]
    fn a_fingerprint_ignores_the_line_but_not_the_message() {
        let a = Finding::new("x", Some("f.rs".into()), Some(1), None, "unused".into());
        let b = Finding::new("x", Some("f.rs".into()), Some(9), None, "unused".into());
        let c = Finding::new("x", Some("f.rs".into()), Some(1), None, "unsafe".into());
        assert_eq!(a.fingerprint, b.fingerprint);
        assert_ne!(a.fingerprint, c.fingerprint);
        let other_check = Finding::new("y", Some("f.rs".into()), Some(1), None, "unused".into());
        assert_ne!(a.fingerprint, other_check.fingerprint);
    }

    #[test]
    fn a_detail_is_bounded_and_outside_the_fingerprint() {
        let plain = Finding::new("c", None, None, None, "`t` failed".into());
        let detailed = plain
            .clone()
            .with_detail(Some("\n  \npanicked at src/a.rs:1:1:\nboom  \r\n\n"));
        assert_eq!(
            detailed.detail.as_deref(),
            Some("panicked at src/a.rs:1:1:\nboom")
        );
        assert_eq!(plain.fingerprint, detailed.fingerprint);
        assert_eq!(plain.clone().with_detail(Some(" \n\t\n")).detail, None);

        let many: String = (0..50).map(|i| format!("line {i}\n")).collect();
        let cut = plain.clone().with_detail(Some(&many)).detail.unwrap();
        assert_eq!(cut.lines().count(), DETAIL_MAX_LINES);
        assert!(cut.ends_with("line 11…"), "{cut}");

        let wide = "é".repeat(DETAIL_MAX_BYTES);
        let cut = plain.clone().with_detail(Some(&wide)).detail.unwrap();
        assert!(
            cut.len() <= DETAIL_MAX_BYTES + '…'.len_utf8(),
            "{}",
            cut.len()
        );
        assert!(cut.ends_with('…'));

        // Byte DETAIL_MAX_BYTES falls inside a character: the cut backs off
        // to that character's start instead of panicking in `truncate`.
        let skewed = format!("a{}", "é".repeat(DETAIL_MAX_BYTES));
        assert!(!skewed.is_char_boundary(DETAIL_MAX_BYTES));
        let cut = plain.clone().with_detail(Some(&skewed)).detail.unwrap();
        assert_eq!(cut, format!("a{}…", "é".repeat(DETAIL_MAX_BYTES / 2 - 1)));

        let crabs = format!("ab{}", "🦀".repeat(DETAIL_MAX_BYTES / 4));
        assert!(!crabs.is_char_boundary(DETAIL_MAX_BYTES));
        let cut = plain.with_detail(Some(&crabs)).detail.unwrap();
        assert_eq!(
            cut,
            format!("ab{}…", "🦀".repeat((DETAIL_MAX_BYTES - 2) / 4))
        );
    }

    #[test]
    fn a_report_without_details_still_reads() {
        let finding: Finding =
            serde_json::from_str(r#"{"fingerprint":"f","message":"m"}"#).unwrap();
        assert_eq!(finding.detail, None);
        assert!(!serde_json::to_string(&finding).unwrap().contains("detail"));
    }

    #[test]
    fn a_fingerprint_is_not_confused_by_field_boundaries() {
        assert_ne!(
            fingerprint("ab", Some("c"), None, "m"),
            fingerprint("a", Some("bc"), None, "m")
        );
    }

    #[test]
    fn a_build_script_out_dir_path_drops_its_hash_profile_and_target_dir() {
        assert_eq!(
            stable_out_dir_path(
                "impls/kynos/target/debug/build/bench-impl-kynos-9a54c517e2266613/out/ops.rs"
            ),
            "<OUT_DIR:bench-impl-kynos>/ops.rs"
        );
        assert_eq!(
            stable_out_dir_path("target/release/build/a-0f/out/gen/x.rs"),
            "<OUT_DIR:a>/gen/x.rs"
        );
        assert_eq!(
            stable_out_dir_path("target/debug/build/pkg/f25a721808114788/out/x.rs"),
            "<OUT_DIR:pkg>/x.rs",
            "cargo's newer build-dir layout"
        );
        for unchanged in [
            "src/build/out/x.rs",
            "src/build/tool-notahash/out/x.rs",
            "build/-0f/out/x.rs",
            "build/pkg-/out/x.rs",
            "target/debug/build/pkg-0f/output/x.rs",
            "src/lib.rs",
        ] {
            assert_eq!(stable_out_dir_path(unchanged), unchanged);
        }
    }

    #[test]
    fn a_finding_in_build_script_output_is_pre_existing_across_build_hashes() {
        let finding = |hash: &str| {
            Finding::new(
                "rust.test@impls/kynos",
                Some(format!(
                    "impls/kynos/target/debug/build/bench-impl-kynos-{hash}/out/ops.rs"
                )),
                Some(12),
                Some("doctest".into()),
                "doctest `ops::add` failed".into(),
            )
        };
        let base_finding = finding("9b0ed0fc495c038a");
        let head_finding = finding("9a54c517e2266613");
        assert_eq!(base_finding.fingerprint, head_finding.fingerprint);
        assert_eq!(
            head_finding.path.as_deref(),
            Some("impls/kynos/target/debug/build/bench-impl-kynos-9a54c517e2266613/out/ops.rs"),
            "the reported path stays the real one"
        );

        let base = fingerprint_counts(std::slice::from_ref(&base_finding));
        let mut result = failing(vec![head_finding]);
        result.apply_baseline(&base, None);
        assert_eq!(result.outcome, Outcome::PreExisting);

        let other_pkg = Finding::new(
            "rust.test@impls/kynos",
            Some("impls/kynos/target/debug/build/other-9b0ed0fc495c038a/out/ops.rs".into()),
            Some(12),
            Some("doctest".into()),
            "doctest `ops::add` failed".into(),
        );
        assert_ne!(base_finding.fingerprint, other_pkg.fingerprint);
    }

    #[test]
    fn baseline_downgrades_only_when_every_finding_is_old() {
        let old = Finding::new("c", Some("a".into()), None, None, "old".into());
        let new = Finding::new("c", Some("a".into()), None, None, "new".into());
        let base = fingerprint_counts(std::slice::from_ref(&old));

        let mut all_old = failing(vec![old.clone()]);
        all_old.apply_baseline(&base, None);
        assert_eq!(all_old.outcome, Outcome::PreExisting);

        let mut mixed = failing(vec![old, new]);
        mixed.apply_baseline(&base, None);
        assert_eq!(mixed.outcome, Outcome::Fail);
        assert!(mixed.findings[0].pre_existing);
        assert!(!mixed.findings[1].pre_existing);
    }

    #[test]
    fn a_repeat_beyond_the_base_count_is_new() {
        let at_1 = Finding::new("c", Some("a".into()), Some(1), None, "x".into());
        let at_9 = Finding::new("c", Some("a".into()), Some(9), None, "x".into());
        assert_eq!(at_1.fingerprint, at_9.fingerprint);
        let base = fingerprint_counts(std::slice::from_ref(&at_1));

        let mut repeated = failing(vec![at_1.clone(), at_9]);
        repeated.apply_baseline(&base, None);
        assert_eq!(repeated.outcome, Outcome::Fail);
        assert_eq!(
            repeated.findings.iter().filter(|f| f.pre_existing).count(),
            1
        );

        let both = fingerprint_counts(&[at_1.clone(), at_1.clone()]);
        let mut same = failing(vec![at_1.clone(), at_1]);
        same.apply_baseline(&both, None);
        assert_eq!(same.outcome, Outcome::PreExisting);
    }

    #[test]
    fn an_incomparable_run_keeps_blocking_even_when_every_finding_is_old() {
        let old = Finding::new("c", Some("a".into()), None, None, "old".into());
        let base = fingerprint_counts(std::slice::from_ref(&old));
        let mut result = failing(vec![old]);
        result.apply_baseline(&base, Some("the head output was truncated"));
        assert_eq!(result.outcome, Outcome::Fail);
        assert!(result.findings[0].pre_existing);
        assert!(result.summary.contains("truncated"), "{}", result.summary);
    }

    #[test]
    fn a_failure_without_findings_cannot_be_baselined() {
        let mut result = failing(Vec::new());
        result.apply_baseline(&BTreeMap::new(), None);
        assert_eq!(result.outcome, Outcome::Fail);
        assert!(
            result.summary.contains("baseline ran"),
            "{}",
            result.summary
        );
    }

    #[test]
    fn a_baseline_that_ran_says_how_many_findings_it_matched() {
        let old = Finding::new("c", Some("a".into()), None, None, "old".into());
        let new = Finding::new("c", Some("a".into()), None, None, "new".into());
        let base = fingerprint_counts(std::slice::from_ref(&old));

        let mut mixed = failing(vec![old, new.clone()]);
        mixed.apply_baseline(&base, None);
        assert!(
            mixed
                .summary
                .ends_with("baseline ran: 1 of 2 finding(s) already on the merge base"),
            "{}",
            mixed.summary
        );

        let mut none = failing(vec![new]);
        none.apply_baseline(&base, None);
        assert_eq!(none.outcome, Outcome::Fail);
        assert!(
            none.summary
                .ends_with("baseline ran: 0 of 1 finding(s) already on the merge base"),
            "{}",
            none.summary
        );
    }

    #[test]
    fn an_unavailable_baseline_is_an_error_with_every_finding_new() {
        let mut found = Finding::new("c", Some("a".into()), None, None, "x".into());
        found.pre_existing = true;
        let mut result = failing(vec![found]);
        result.baseline_unavailable("the merge base run errored");
        assert_eq!(result.outcome, Outcome::Error);
        assert!(result.outcome.is_blocking());
        assert!(!result.findings[0].pre_existing);
        assert!(
            result
                .summary
                .ends_with("; baseline unavailable: the merge base run errored"),
            "{}",
            result.summary
        );
    }
}
