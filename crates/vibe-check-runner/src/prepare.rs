//! Everything decided before a check runs: configuration, detection, the
//! merge base and change set, waivers, weakening, and the plan.
//!
//! All git reads happen here, on one thread, before anything fans out.

use std::collections::BTreeMap;
use std::env::consts::OS;

use camino::{Utf8Path, Utf8PathBuf};
use vibe_check_core::catalogue::{self, CheckDef};
use vibe_check_core::config::{self, Config};
use vibe_check_core::ecosystem::{Detected, Ecosystem, detect};
use vibe_check_core::plan::{self, PlanRequest, PlannedCheck};
use vibe_check_core::report;
use vibe_check_core::result::Weakening;
use vibe_check_core::trigger::{self, Change, ChangedPaths};
use vibe_check_core::waiver::{DecisionTime, Waivers, parse_trailers};
use vibe_check_core::weaken;

use crate::cargo_workspace::{self, SelectionError};
use crate::git::{self, HeadCommit};

/// What the caller asks for.
#[derive(Clone, Debug, Default)]
pub struct Request {
    /// The repository root.
    pub root: Utf8PathBuf,
    /// `--base`: the revision the change is compared against.
    pub base: Option<String>,
    /// `--range`: the commits under check, as `FROM..TO`, instead of those
    /// since the merge base with a base revision.
    pub range: Option<String>,
    /// `--check` selectors.
    pub select: Vec<String>,
    /// `--skip` selectors.
    pub skip: Vec<String>,
    /// `--changed`: run only the checks the change touches. Local only.
    pub changed: bool,
    /// The process environment, as a snapshot.
    pub env: BTreeMap<String, String>,
}

impl Request {
    /// Whether this is a CI run: `CI` is set to anything but `false` or `0`.
    #[must_use]
    pub fn is_ci(&self) -> bool {
        self.env
            .get("CI")
            .is_some_and(|v| !v.is_empty() && v != "false" && v != "0")
    }
}

/// Why preparation stopped.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PrepareError {
    /// The configuration or command line is wrong: exit 2.
    #[error("{0}")]
    Usage(String),
    /// The repository could not be read: exit 1.
    #[error("{0}")]
    Failure(String),
}

/// Everything the engine needs.
#[derive(Clone, Debug)]
pub struct Prepared {
    /// Repository root.
    pub root: Utf8PathBuf,
    /// Whether this is a CI run.
    pub ci: bool,
    /// The configuration.
    pub config: Config,
    /// What was detected.
    pub detected: Detected,
    /// Tracked and untracked-unignored files.
    pub tracked: Vec<Utf8PathBuf>,
    /// The head commit, when there is one.
    pub head: Option<HeadCommit>,
    /// The merge base, when one was resolved.
    pub merge_base: Option<String>,
    /// Where the commits `repo.commits` checks start, exclusive: `FROM` of
    /// `--range`, and otherwise the merge base. The two differ when both ends
    /// of a range share history that no single merge base covers.
    pub commits_from: Option<String>,
    /// Paths the change touched, when the merge base is known.
    pub changed: Option<ChangedPaths>,
    /// The plan.
    pub planned: Vec<PlannedCheck>,
    /// `--skip` selectors, validated.
    pub skip: Vec<String>,
    /// Under `--changed`, each planned check the change does not touch, by
    /// instance id, with the reason.
    pub untouched: BTreeMap<String, String>,
    /// Waivers in force.
    pub waivers: Waivers,
    /// Configuration weakening relative to the merge base.
    pub weakenings: Vec<Weakening>,
    /// Lines the report must show.
    pub notices: Vec<String>,
    /// Checks that error before they run, by check name, with the reason.
    pub check_errors: BTreeMap<String, String>,
}

impl Prepared {
    /// Why the run leaves `def` out, if it does: nothing is run for it, its
    /// toolchain included.
    #[must_use]
    pub fn skipped(&self, def: &CheckDef) -> Option<String> {
        if self.skip.iter().any(|s| def.selected_by(s)) {
            return Some("skipped with --skip".to_owned());
        }
        if let Some(platforms) = def.only_on().filter(|_| !def.runs_on(OS)) {
            return Some(format!(
                "runs only on {platforms} (`platforms`), and this is {OS}"
            ));
        }
        self.untouched.get(&def.instance_id()).cloned()
    }
}

/// Read and validate the configuration at `root`.
///
/// # Errors
/// [`PrepareError::Usage`] when there is none or it is invalid,
/// [`PrepareError::Failure`] when it cannot be read.
pub fn read_config(root: &Utf8Path) -> Result<Config, PrepareError> {
    let path = root.join(config::FILE_NAME);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(PrepareError::Usage(format!(
                "no {} at {root}; run `vibe-check init` to create one",
                config::FILE_NAME
            )));
        }
        Err(e) => {
            return Err(PrepareError::Failure(format!("cannot read {path}: {e}")));
        }
    };
    Config::parse(&text).map_err(|e| PrepareError::Usage(e.to_string()))
}

/// The base revision to compare against, before computing the merge base.
fn base_revision(request: &Request, root: &Utf8Path) -> Option<String> {
    if let Some(base) = &request.base {
        return Some(base.clone());
    }
    if let Some(base_ref) = request.env.get("GITHUB_BASE_REF").filter(|r| !r.is_empty()) {
        return Some(format!("origin/{base_ref}"));
    }
    // Not the branch's upstream: a feature branch tracks its own remote copy,
    // which is not what it will merge into.
    karet_vcs::Repository::discover(root.as_std_path())
        .ok()?
        .default_base_branch()
}

/// The commit a `--range` starts from, exclusive, once it is known to end at
/// `head`: every check reads the working tree, so a range that ends anywhere
/// else would report on commits it did not check.
fn range_start(
    root: &Utf8Path,
    range: &str,
    head: Option<&HeadCommit>,
) -> Result<String, PrepareError> {
    let usage = |why: String| PrepareError::Usage(format!("--range `{range}` {why}"));
    let (from, to) = range
        .split_once("..")
        .filter(|(from, to)| !from.is_empty() && !to.is_empty() && !to.starts_with('.'))
        .ok_or_else(|| usage("is not FROM..TO, such as `origin/main..HEAD`".to_owned()))?;
    let resolve = |rev| git::resolve(root, rev).map_err(|e| usage(format!("is unusable: {e}")));
    let (from, to) = (resolve(from)?, resolve(to)?);
    match head {
        Some(head) if head.sha == to => Ok(from),
        _ => Err(usage(format!(
            "ends at {to}, which is not `HEAD`: the checks read the working tree, so check \
             that commit out first"
        ))),
    }
}

/// Refuse a `[[rust.leg]]` that names a package or feature its scope does not
/// have, or that cargo would run without its features, a `[rust.msrv-test]`
/// that names a feature its scope does not have, or that turns on one with a
/// newer toolchain, and a `rust.coverage` that names a package its scope does
/// not have, whichever checks were
/// selected: like a waiver that names nothing, it is a mistake in the file.
fn check_rust_packages(root: &Utf8Path, config: &Config) -> Result<(), PrepareError> {
    let Some(rust) = &config.rust else {
        return Ok(());
    };
    let listed = config.scope_paths(Ecosystem::Rust).unwrap_or_default();
    let scopes = if listed.is_empty() {
        vec![Utf8Path::new(".")]
    } else {
        listed
    };
    let defs = if rust.msrv_test.is_some() {
        catalogue::build(config)
    } else {
        Vec::new()
    };
    let coverage = rust.coverage.as_ref().and_then(|c| c.packages.as_deref());
    for scope in scopes {
        let dir = root.join(scope);
        let steps = defs.iter().filter(|d| d.scope == scope);
        let selects = steps
            .flat_map(|d| &d.steps)
            .filter_map(catalogue::Step::members);
        cargo_workspace::check_legs(&dir, rust.legs_in(scope))
            .and_then(|()| cargo_workspace::check_members(&dir, selects))
            .and_then(|()| cargo_workspace::check_coverage(&dir, coverage.unwrap_or_default()))
            .map_err(|e| match e {
                SelectionError::Unknown(why) | SelectionError::Unapplied(why) => {
                    PrepareError::Usage(format!(
                        "{} is invalid: {why} (scope `{scope}`)",
                        config::FILE_NAME
                    ))
                }
                SelectionError::Unreadable(why) => PrepareError::Failure(format!(
                    "cannot check the packages and features rust.leg, rust.msrv-test and \
                     rust.coverage name in scope `{scope}`: {why}"
                )),
            })?;
    }
    Ok(())
}

/// `changed`, with each path `tracked` lists that is a directory on disk among
/// its directories: a link to one, or another repository inside this one. Git
/// lists neither as a submodule, but the cache key reads them as it does one.
/// So does a path that cannot be looked at to tell.
fn with_directories(
    root: &Utf8Path,
    tracked: &[Utf8PathBuf],
    mut changed: ChangedPaths,
) -> ChangedPaths {
    use std::io::ErrorKind;
    let found = changed.paths.iter().filter(|path| {
        tracked.binary_search(path).is_ok()
            && match root.join(path).metadata() {
                Ok(meta) => meta.is_dir(),
                Err(e) => !matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory),
            }
    });
    changed.directories.extend(found.cloned());
    changed
}

/// Resolve the configuration, the change, waivers and the plan.
///
/// # Errors
/// [`PrepareError::Usage`] for a missing or invalid configuration, an
/// unconfigured ecosystem, an unknown selector, a `[[rust.leg]]` naming an
/// unknown package or feature, or one cargo would run without its features, a
/// `[rust.msrv-test]` naming an unknown feature, a `rust.coverage` naming an unknown package, or
/// `--skip` or `--changed` in CI, or a `--range` that does not resolve, does
/// not end at `HEAD`, or whose ends share no history;
/// [`PrepareError::Failure`] when the repository cannot be read.
pub fn prepare(request: &Request) -> Result<Prepared, PrepareError> {
    let root = request.root.clone();
    let ci = request.is_ci();
    if request.changed && ci {
        return Err(PrepareError::Usage(
            "--changed is for local runs and is rejected when CI is set: it leaves out checks \
             by a rule that is only approximate"
                .to_owned(),
        ));
    }
    let config = read_config(&root)?;
    let tracked = git::tracked_files(&root).map_err(|e| PrepareError::Failure(e.to_string()))?;
    let detected = detect(
        tracked.iter().map(Utf8PathBuf::as_path),
        &config.ignore_paths,
        config.go_scopes(),
    );
    let mut notices = Vec::new();

    let head = git::commit(&root, "HEAD").map_err(|e| PrepareError::Failure(e.to_string()))?;

    let from = match &request.range {
        Some(range) => Some(range_start(&root, range, head.as_ref())?),
        None => None,
    };
    let mut merge_base = None;
    let mut changed = None;
    match (
        from.clone().or_else(|| base_revision(request, &root)),
        &head,
    ) {
        (Some(base), Some(head)) => match git::merge_base(&root, &base, &head.sha) {
            Ok(mb) => {
                match git::changed_paths(&root, &mb, &head.sha) {
                    Ok(paths) => changed = Some(with_directories(&root, &tracked, paths)),
                    Err(e) => notices.push(format!("could not list the changed files: {e}")),
                }
                merge_base = Some(mb);
            }
            // A default base may be missing; one the caller named may not.
            Err(e) if from.is_some() => {
                return Err(PrepareError::Usage(format!("--range is unusable: {e}")));
            }
            Err(e) => notices.push(format!("no merge base with `{base}`: {e}")),
        },
        (None, Some(_)) => notices.push(
            "no base revision found (pass --base); checks that compare against the merge base \
             cannot run"
                .to_owned(),
        ),
        (_, None) => notices.push("the repository has no commits yet".to_owned()),
    }

    let commits_from = from.or_else(|| merge_base.clone());

    let weakenings = match &merge_base {
        Some(mb) => match git::blob_at_rev(&root, mb, config::FILE_NAME.as_ref()) {
            Ok(Some(bytes)) => match Config::parse(&String::from_utf8_lossy(&bytes)) {
                Ok(base_config) => weaken::compare(&base_config, &config),
                Err(e) => {
                    notices.push(format!(
                        "the merge base's {} could not be read ({e}), so weakening is not checked",
                        config::FILE_NAME
                    ));
                    Vec::new()
                }
            },
            Ok(None) => {
                notices.push(format!(
                    "{} is new in this change; there is no merge-base configuration to compare",
                    config::FILE_NAME
                ));
                Vec::new()
            }
            Err(e) => {
                notices.push(format!(
                    "could not read the merge base's configuration: {e}"
                ));
                Vec::new()
            }
        },
        None => Vec::new(),
    };

    let planned = plan::plan(PlanRequest {
        config: &config,
        detected: &detected,
        changed: changed.as_ref(),
        select: &request.select,
    })
    .map_err(|e| PrepareError::Usage(e.to_string()))?;
    check_rust_packages(&root, &config)?;
    let defs: Vec<_> = planned.iter().map(|p| p.def.clone()).collect();

    if !request.skip.is_empty() && ci {
        return Err(PrepareError::Usage(
            "--skip is for local runs and is rejected when CI is set; waive the check in \
             vibe-check.toml with a reason and an expiry, or with a `Vibe-Check-Waive:` trailer"
                .to_owned(),
        ));
    }
    // Not known is not "nothing": without the change, no check may be left out.
    let untouched = if request.changed {
        let range = request.range.is_some();
        let paths = if range {
            changed.clone().ok_or_else(|| notices.join("; "))
        } else {
            git::uncommitted_paths(&root)
                .map(|paths| with_directories(&root, &tracked, paths))
                .map_err(|e| e.to_string())
        };
        let paths = paths.map_err(|e| {
            PrepareError::Failure(format!("--changed cannot tell what changed: {e}"))
        })?;
        let change = Change {
            changed: &paths,
            commits: range && commits_from != head.as_ref().map(|h| h.sha.clone()),
        };
        trigger::untouched(&config, &planned, change)
    } else {
        BTreeMap::new()
    };
    let all_defs = catalogue::build(&config);
    for skip in &request.skip {
        plan::check_target(&all_defs, "--skip", skip, true)
            .map_err(|e| PrepareError::Usage(e.to_string()))?;
    }

    let (mut trailers, problems) = head
        .as_ref()
        .map(|h| parse_trailers(&h.message))
        .unwrap_or_default();
    notices.extend(problems);
    trailers.retain(|t| {
        let known = plan::check_target(&defs, "trailer", &t.check, false).is_ok();
        if !known {
            notices.push(format!(
                "ignored `Vibe-Check-Waive: {}`: no planned check has that name",
                t.check
            ));
        }
        known
    });
    let decision = head
        .as_ref()
        .map(|h| DecisionTime::from_committer_date(h.committer_date));
    let waivers = Waivers::evaluate(&config.waive, &trailers, decision);
    notices.extend(waivers.live_lines());
    notices.extend(waivers.notices.iter().cloned());
    for skip in &request.skip {
        notices.push(format!("`{skip}` skipped with --skip (local runs only)"));
    }
    // One run sees one platform, so it cannot tell whether a job runs on the
    // platforms a check is limited to. Each is listed in every run instead,
    // so that a check nothing runs is in the report and not only in the file.
    for def in &defs {
        if let Some(platforms) = def.only_on() {
            notices.push(format!(
                "`{}` is limited to {platforms}, and skipped on any other platform; one run \
                 cannot tell whether another job covers it",
                def.instance_id()
            ));
        }
    }
    // convco skips these without a word, so each is listed like a waiver,
    // and a range that cannot be listed blocks the check.
    let mut check_errors = BTreeMap::new();
    if let (Some(from), Some(h)) = (&commits_from, &head)
        && defs
            .iter()
            .any(|d| d.check == "repo.commits" && !untouched.contains_key(&d.instance_id()))
    {
        match exempt_commits(&root, from, &h.sha) {
            Ok(lines) => notices.extend(lines),
            Err(why) => {
                check_errors.insert("repo.commits".to_owned(), why);
            }
        }
    }

    Ok(Prepared {
        root,
        ci,
        config,
        detected,
        tracked,
        head,
        merge_base,
        commits_from,
        changed,
        planned,
        skip: request.skip.clone(),
        untouched,
        waivers,
        weakenings,
        notices,
        check_errors,
    })
}

/// How many characters of an exempt commit's subject a notice quotes.
const SUBJECT_SHOWN: usize = 72;

/// A notice for each commit in `base..head` that `repo.commits` exempts,
/// read as convco reads it, so the list is never shorter than what convco
/// skips. A commit that declares an `encoding`, whose message holds a NUL
/// (libgit2 ends the message there, so convco would read a shorter one), or
/// whose message is not UTF-8, cannot be read the same way, so it is an error
/// rather than a guess.
fn exempt_commits(root: &Utf8Path, base: &str, head: &str) -> Result<Vec<String>, String> {
    let cannot = "so the revert commits `repo.commits` exempts cannot be listed";
    let commits = git::raw_commit_messages(root, base, head)
        .map_err(|e| format!("could not read the commits, {cannot}: {e}"))?;
    let mut lines = Vec::new();
    for commit in commits {
        let sha = &commit.sha;
        if let Some(encoding) = &commit.encoding {
            return Err(format!(
                "commit {sha} declares `encoding {}`, {cannot}; rewrite it as UTF-8 without \
                 the header",
                report::inline_untrusted(&String::from_utf8_lossy(encoding), SUBJECT_SHOWN)
            ));
        }
        if commit.message.contains(&0) {
            return Err(format!(
                "commit {sha}'s message contains a NUL byte, which libgit2 truncates at, \
                 {cannot}; rewrite it without the NUL"
            ));
        }
        let Ok(message) = std::str::from_utf8(&commit.message) else {
            return Err(format!(
                "commit {sha}'s message is not UTF-8, {cannot}; rewrite it as UTF-8"
            ));
        };
        if catalogue::is_git_revert(message) {
            lines.push(format!(
                "`repo.commits` exempts {sha} `{}`: its message is git's revert template",
                report::inline_untrusted(message.lines().next().unwrap_or_default(), SUBJECT_SHOWN)
            ));
        }
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use vibe_check_testkit::TestRepo;

    fn request(repo: &TestRepo) -> Request {
        Request {
            root: repo.root().to_owned(),
            base: Some("master".into()),
            ..Request::default()
        }
    }

    #[test]
    fn a_missing_configuration_points_at_init() {
        let mut repo = TestRepo::init();
        repo.write("README.md", "x");
        repo.commit("chore: init");
        let err = prepare(&request(&repo)).unwrap_err();
        assert!(matches!(err, PrepareError::Usage(_)));
        assert!(err.to_string().contains("vibe-check init"));
    }

    #[test]
    fn skip_is_rejected_in_ci() {
        let mut repo = TestRepo::init();
        repo.write("vibe-check.toml", "version = 1\n");
        repo.commit("chore: init");
        let mut req = request(&repo);
        req.skip = vec!["repo.typos".into()];
        assert!(prepare(&req).is_ok());
        req.env.insert("CI".into(), "true".into());
        let err = prepare(&req).unwrap_err();
        assert!(err.to_string().contains("--skip"), "{err}");
        req.env.insert("CI".into(), "false".into());
        assert!(prepare(&req).is_ok());
    }

    #[test]
    fn changed_is_rejected_in_ci_and_reads_the_index_and_the_working_tree() {
        let mut repo = TestRepo::init();
        repo.write("vibe-check.toml", "version = 1\n");
        repo.write("moved.toml", "a = 1\n");
        repo.commit("chore: init");
        let mut req = request(&repo);
        req.changed = true;
        let left_out = |req: &Request| -> Vec<String> {
            let untouched = prepare(req).unwrap().untouched;
            untouched.into_keys().collect()
        };
        let all = left_out(&req);
        assert!(all.contains(&"repo.typos".to_owned()), "{all:?}");
        assert!(all.contains(&"repo.commits".to_owned()), "{all:?}");

        // Untracked, unstaged and staged changes, and a rename's old side.
        for (change, id) in [
            (&["add", "--intent-to-add", "run.sh"][..], "repo.shellcheck"),
            (&["mv", "moved.toml", "moved.txt"][..], "repo.taplo"),
        ] {
            repo.write("run.sh", "true\n");
            assert!(!left_out(&req).contains(&"repo.shellcheck".to_owned()));
            repo.git(change);
            assert!(!left_out(&req).contains(&id.to_owned()), "{id}");
        }

        req.env.insert("CI".into(), "true".into());
        let err = prepare(&req).unwrap_err();
        assert!(matches!(err, PrepareError::Usage(_)));
        assert!(err.to_string().contains("--changed"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_a_range_commits_is_a_directory_unless_it_is_known_not_to_be() {
        let mut repo = TestRepo::init();
        repo.write("vibe-check.toml", "version = 1\n");
        repo.write("dir/a.txt", "a\n");
        repo.commit("chore: init");
        for (target, directory) in [
            ("dir", true),
            ("dir/a.txt", false),
            ("missing", false),
            // It cannot be followed, so what it leads to is not known.
            ("link", true),
        ] {
            std::os::unix::fs::symlink(target, repo.root().join("link")).unwrap();
            repo.commit("chore: link");
            let prepared = prepare(&Request {
                root: repo.root().to_owned(),
                range: Some("HEAD~1..HEAD".into()),
                changed: true,
                ..Request::default()
            })
            .unwrap();
            let link = BTreeSet::from([Utf8PathBuf::from("link")]);
            let changed = prepared.changed.unwrap();
            assert_eq!(changed.paths, link, "{target}");
            assert_eq!(changed.directories == link, directory, "{target}");
            for id in ["repo.actionlint", "repo.zizmor"] {
                assert_eq!(
                    !prepared.untouched.contains_key(id),
                    directory,
                    "{id} {target}"
                );
            }
            repo.remove("link");
            repo.commit("chore: remove the link");
        }
    }

    #[test]
    fn a_range_must_name_two_commits_and_end_at_head() {
        let mut repo = TestRepo::init();
        repo.write("vibe-check.toml", "version = 1\n");
        let first = repo.commit("chore: init");
        repo.write("a.sh", "true\n");
        let second = repo.commit("feat: a");
        repo.write("b.txt", "x");
        let head = repo.commit("feat: b");
        repo.git(&["checkout", "--quiet", "--orphan", "other"]);
        let unrelated = repo.commit("chore: unrelated");
        repo.checkout("master");
        let with = |range: &str, changed| {
            prepare(&Request {
                root: repo.root().to_owned(),
                range: Some(range.to_owned()),
                changed,
                ..Request::default()
            })
        };
        let prepared = with(&format!("{second}..HEAD"), true).unwrap();
        assert_eq!(prepared.commits_from.as_ref(), Some(&second));
        assert_eq!(
            prepared.changed.unwrap().paths,
            BTreeSet::from([Utf8PathBuf::from("b.txt")])
        );
        assert!(prepared.untouched.contains_key("repo.shellcheck"));
        assert!(!prepared.untouched.contains_key("repo.commits"));
        let wider = with(&format!("{first}..{head}"), true).unwrap();
        assert!(!wider.untouched.contains_key("repo.shellcheck"));
        let empty = with("HEAD..HEAD", true).unwrap();
        assert!(empty.untouched.contains_key("repo.commits"));

        for (range, why) in [
            (format!("{first}..{second}"), "not `HEAD`"),
            (format!("{first}...{head}"), "FROM..TO"),
            (format!("{first}.."), "FROM..TO"),
            (format!("..{head}"), "FROM..TO"),
            (head.clone(), "FROM..TO"),
            (format!("{}..{head}", "0".repeat(40)), "unusable"),
            (format!("{unrelated}..{head}"), "no merge base"),
        ] {
            let err = with(&range, false).unwrap_err();
            assert!(matches!(err, PrepareError::Usage(_)), "{range}: {err}");
            assert!(err.to_string().contains(why), "{range}: {err}");
        }
    }

    #[test]
    fn a_range_excludes_all_its_start_reaches_where_one_merge_base_would_not() {
        // Criss-cross: `a` and `b` each merge the other's first commit, so
        // either first commit is a merge base, and starting from one of them
        // would check the other again.
        let mut repo = TestRepo::init();
        repo.write("vibe-check.toml", "version = 1\n");
        repo.commit("chore: init");
        repo.branch("a");
        repo.write("a", "x");
        let a = repo.commit("feat: a");
        repo.checkout("master");
        repo.branch("b");
        repo.write("b", "x");
        let b = repo.commit("feat: b");
        repo.git(&["merge", "--quiet", "--no-edit", "--no-gpg-sign", &a]);
        repo.checkout("a");
        repo.git(&["merge", "--quiet", "--no-edit", "--no-gpg-sign", &b]);
        repo.write("c", "x");
        let own = repo.commit("feat: c");
        let prepared = prepare(&Request {
            root: repo.root().to_owned(),
            range: Some("b..HEAD".into()),
            ..Request::default()
        })
        .unwrap();
        let from = prepared.commits_from.unwrap();
        let listed = |from: &str| {
            let range = format!("{from}..HEAD");
            repo.git(&["rev-list", "--no-merges", &range])
        };
        assert_eq!(listed(&from).trim(), own);
        assert_ne!(listed(&prepared.merge_base.unwrap()).trim(), own);
    }

    #[test]
    fn the_change_set_and_weakening_come_from_the_merge_base() {
        let mut repo = TestRepo::init();
        repo.write("vibe-check.toml", "version = 1\n");
        repo.commit("chore: init");
        repo.branch("feature");
        repo.write("vibe-check.toml", "version = 1\n[repo]\ntypos = false\n");
        repo.write("notes.txt", "x");
        repo.commit("chore: loosen\n\nVibe-Check-Waive: repo.shellcheck (vendored)\nVibe-Check-Waive: nope (x)");
        let prepared = prepare(&request(&repo)).unwrap();
        assert_eq!(
            prepared.changed.unwrap().paths,
            BTreeSet::from([Utf8PathBuf::from("notes.txt"), "vibe-check.toml".into()])
        );
        assert_eq!(prepared.weakenings[0].kind, "check-disabled");
        assert!(prepared.notices.iter().any(|n| n.contains("nope")));
        assert_eq!(
            prepared.waivers.targets().collect::<Vec<_>>(),
            ["repo.shellcheck"]
        );
    }

    #[test]
    fn commits_that_cannot_be_listed_error_the_commit_check() {
        let mut repo = TestRepo::init();
        repo.write("vibe-check.toml", "version = 1\n");
        let base = repo.commit("chore: init");
        repo.branch("feature");
        let head = repo.commit("feat: x");
        assert_eq!(exempt_commits(repo.root(), &base, &head), Ok(Vec::new()));
        let err = exempt_commits(repo.root(), "no-such-rev", &head).unwrap_err();
        assert!(err.contains("could not read the commits"), "{err}");

        // Written as an object: `git commit` would re-encode the bad byte.
        let tree = repo.rev_parse("HEAD^{tree}");
        let who = "a <a@b> 1700000000 +0000";
        let mut object =
            format!("tree {tree}\nparent {head}\nauthor {who}\ncommitter {who}\n\n").into_bytes();
        object.extend_from_slice(b"feat: \xff\n");
        std::fs::write(repo.root().join("object"), object).unwrap();
        let bad = repo
            .git(&["hash-object", "-t", "commit", "-w", "object"])
            .trim()
            .to_owned();
        repo.git(&["update-ref", "HEAD", &bad]);
        let err = exempt_commits(repo.root(), &base, &bad).unwrap_err();
        assert!(
            err.contains(&format!("{bad}'s message is not UTF-8")),
            "{err}"
        );
        let prepared = prepare(&request(&repo)).unwrap();
        assert_eq!(prepared.check_errors.get("repo.commits"), Some(&err));
    }

    #[test]
    fn a_sha256_repository_prepares_like_a_sha1_one() {
        // Issue 160: this repository was refused with "Failed to load the git
        // configuration" before any check ran.
        let mut repo = TestRepo::init_sha256();
        repo.write("vibe-check.toml", "version = 1\n");
        repo.commit("chore: init");
        repo.branch("feature");
        repo.write("notes.txt", "x");
        let head = repo.commit("chore: notes\n\nVibe-Check-Waive: repo.typos (why)");
        let prepared = prepare(&request(&repo)).unwrap();
        assert_eq!(prepared.head.unwrap().sha, head);
        assert_eq!(prepared.merge_base.unwrap().len(), 64);
        assert_eq!(
            prepared.changed.unwrap().paths,
            BTreeSet::from([Utf8PathBuf::from("notes.txt")])
        );
        assert_eq!(
            prepared.waivers.targets().collect::<Vec<_>>(),
            ["repo.typos"]
        );
    }
}
