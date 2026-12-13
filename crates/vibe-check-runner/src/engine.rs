//! Running a prepared plan and producing the report.
//!
//! For each planned check, in order of the decisions that can apply:
//!
//! 1. `--skip` → skipped (local only; rejected in CI before we get here).
//! 2. Needs a merge base and has none → error in CI, skipped locally.
//! 3. A prerequisite did not pass → error.
//! 4. A Rust check whose toolchain could not be provisioned → error.
//! 5. A tool that reads its project from a file that is in neither the
//!    scope nor a directory above it (tsc with no `tsconfig.json`, which
//!    prints its help and exits 1) → error naming the file; nothing runs.
//!    Checked again in the merge-base checkout before a baseline run.
//! 6. A tool is unavailable → error, with how to install it and the failing
//!    command's own error lines. Each tool is probed through mise scoped to
//!    that tool alone ([`Provisioner`]), so a pin no check needs cannot fail
//!    a check, and a tool that could not be provisioned is never a pass or a
//!    failure.
//! 7. Inputs unchanged since a cached pass → cached.
//! 8. Run `--fix` steps if asked, then the check's steps. A step that failed
//!    because a tool could not be provisioned is an error, not a failure, and
//!    so is a step whose tool says it ignored part of its configuration
//!    (rustfmt skipping nightly-only options), whatever its exit status.
//!    That includes a repository's own command (a freshness command) whose
//!    program is not installed, or is a mise shim that could not start it:
//!    a freshness failure means the command ran and the tree differs, or
//!    the command itself failed.
//!
//!    A check that rewrites tracked files (a freshness command) runs between
//!    a record of the tree, read through git, and a restore, pass or fail,
//!    of the tracked files that were clean and that the command changed,
//!    through `git checkout-index` alone (`TreeRecord`), so a failed
//!    command's partial writes never become the next check's diff. Nothing
//!    else is written and nothing is removed. Its `git diff` failure is
//!    excused only for changes that were in the tree before vibe-check
//!    started, read from one record taken before any check runs: a file the
//!    command changed, or one an earlier check in the run changed (a
//!    `build.rs` regenerating a committed file during `rust.clippy`), fails
//!    it, and so does a submodule it changed. Untracked files it created are left
//!    and named, and do not yet decide the result. A change it staged, or
//!    made to a file that already had uncommitted changes, is left as it is
//!    and is an error, and so is a tree that cannot be recorded or put back.
//! 9. A failure with baseline on → re-run on the merge base, over only the
//!    input files the merge base has; findings that exist there (as many
//!    copies as there) are pre-existing, and if all are, the result is too —
//!    unless either output was truncated or the base did not fail at the same
//!    step with the same exit code, which keeps it blocking.
//! 10. A blocking result with a live waiver → waived.
//!
//! Before any check starts, the Rust toolchain each planned Rust check's
//! toolchain file names (or rustup's nightly, for `[rust] fmt = "nightly"`)
//! is installed once, serially: left to the first use of
//! `cargo` in each check, rustup's component installs race one another on a
//! fresh machine.
//!
//! Checks run concurrently up to `jobs`, except that checks sharing an
//! exclusive resource (cargo's `target/`, or every `js.install`) run one at a time, a check that
//! rewrites tracked files (a freshness command) runs alone after all the
//! others, and a check waits for its prerequisites. Results are sorted by id, so completion order
//! never reaches the report.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use camino::{Utf8Path, Utf8PathBuf};
use tokio::sync::{OnceCell, Semaphore};
use vibe_check_core::cache::{self, KeyInputs};
use vibe_check_core::catalogue::{
    Arg, CheckDef, Inputs, OutputFormat, PassWhen, Step, WORKTREE_WRITER,
};
use vibe_check_core::ecosystem::Ecosystem;
use vibe_check_core::plan::PlannedCheck;
use vibe_check_core::result::{CheckResult, Finding, Outcome, Report, fingerprint_counts};

use crate::cargo_workspace;
use crate::clock::Stopwatch;
use crate::exec::{Exec, ExecError, ProcessOutput, keyed_env};
use crate::git;
use crate::guard::caught;
use crate::parse;
use crate::prepare::Prepared;
use crate::store::ResultCache;
use crate::tools::{
    NIGHTLY_TOOL, Provision, Provisioner, error_excerpt, provisioning_failure, rust_toolchain_dir,
    which,
};

/// Report format version.
pub const REPORT_VERSION: u32 = 1;

/// Lines of tool output kept in a result.
const LOG_LINES: usize = 60;

/// How a run behaves.
#[derive(Clone, Debug)]
pub struct RunOptions {
    /// Run fix steps first.
    pub fix: bool,
    /// Concurrent checks.
    pub jobs: usize,
    /// Per-step time limit.
    pub timeout: Duration,
    /// `PATH`, for locating tools in path mode.
    pub path_var: Option<std::ffi::OsString>,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            fix: false,
            jobs: 4,
            timeout: Duration::from_secs(3600),
            path_var: None,
        }
    }
}

struct Engine {
    prepared: Prepared,
    provisioner: Provisioner,
    exec: Arc<dyn Exec>,
    cache: ResultCache,
    options: RunOptions,
    /// Per tool and the directory it was probed in
    /// ([`Provisioner::probe_scope`]), its version or why it is unavailable.
    tools: Mutex<BTreeMap<(String, Utf8PathBuf), Result<String, String>>>,
    /// Per Rust check instance id, why its toolchain could not be
    /// provisioned.
    toolchain_errors: BTreeMap<String, String>,
    probe_lock: tokio::sync::Mutex<()>,
    hashes: Mutex<BTreeMap<Utf8PathBuf, String>>,
    base_tree: OnceCell<Result<Utf8PathBuf, String>>,
    base_dir: Mutex<Option<tempfile::TempDir>>,
    /// The inherited environment every check's tools see, as it enters the
    /// cache key: read once, so every check in a run keys on the same values.
    key_env: Vec<(String, String)>,
    /// The tree as it was before any check ran, taken only when a check
    /// that rewrites tracked files is planned (`Ok(None)` otherwise): the
    /// one record that tells a change already there when vibe-check started
    /// from one a check made during the run. `Err` is why it could not be
    /// read, which every such check reports as an error.
    run_start: Result<Option<Arc<TreeRecord>>, String>,
}

/// The last lines of a process's output, stdout read as `format` would
/// show it to a human.
fn tail(output: &ProcessOutput, format: OutputFormat) -> String {
    let mut text = String::from_utf8_lossy(&output.stderr).into_owned();
    let stdout = parse::readable_stdout(format, &output.stdout);
    let stdout = String::from_utf8_lossy(&stdout);
    if !stdout.trim().is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&stdout);
    }
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(LOG_LINES);
    let mut out = lines[start..].join("\n");
    if out.len() > 16 * 1024 {
        let mut cut = out.len() - 16 * 1024;
        while !out.is_char_boundary(cut) {
            cut += 1;
        }
        out = out[cut..].to_owned();
    }
    if output.truncated {
        out.push_str("\n(output truncated)");
    }
    out
}

/// The outcome of running a check's steps in one tree.
struct StepsOutcome {
    outcome: Outcome,
    summary: String,
    findings: Vec<Finding>,
    log: String,
    /// Which step decided the outcome, and its exit code: a baseline compares
    /// only failures of the same step with the same code.
    failed_at: Option<(usize, Option<i32>)>,
    /// Output was cut at [`crate::exec::OUTPUT_CAP`] or findings at
    /// [`parse::MAX_FINDINGS`], so the findings are not the whole story.
    incomplete: bool,
}

impl StepsOutcome {
    fn error(summary: String, log: String) -> Self {
        Self {
            outcome: Outcome::Error,
            summary,
            findings: Vec::new(),
            log,
            failed_at: None,
            incomplete: false,
        }
    }
}

/// Why a head failure and a merge-base run cannot be compared finding for
/// finding, if they cannot.
fn incomparable(head: &StepsOutcome, base: &StepsOutcome) -> Option<String> {
    if head.incomplete {
        return Some("the output was truncated, so not every finding was read".to_owned());
    }
    if base.incomplete {
        return Some(
            "the merge-base output was truncated, so not every finding was read".to_owned(),
        );
    }
    if base.outcome != Outcome::Fail || base.failed_at != head.failed_at {
        return Some(
            "the merge base did not fail the same way (step and exit code), so the failure \
             may hold something no finding names"
                .to_owned(),
        );
    }
    None
}

/// What a path held in the worktree, as a digest: enough to tell whether a
/// command changed it, without keeping its content.
#[derive(Clone, PartialEq, Eq, Debug)]
enum Fingerprint {
    Absent,
    File { digest: [u8; 32], executable: bool },
    Link(Utf8PathBuf),
    Directory,
}

fn fingerprint(path: &Utf8Path) -> Result<Fingerprint, String> {
    let failed = |e: std::io::Error| format!("cannot read `{path}`: {e}");
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(Fingerprint::Absent);
        }
        Err(e) => return Err(failed(e)),
    };
    if meta.is_symlink() {
        return path.read_link_utf8().map(Fingerprint::Link).map_err(failed);
    }
    if meta.is_dir() {
        return Ok(Fingerprint::Directory);
    }
    let mut hasher = blake3::Hasher::new();
    let mut file = std::fs::File::open(path).map_err(failed)?;
    std::io::copy(&mut file, &mut hasher).map_err(failed)?;
    Ok(Fingerprint::File {
        digest: *hasher.finalize().as_bytes(),
        executable: is_executable(&meta),
    })
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &std::fs::Metadata) -> bool {
    false
}

/// `git` in `root`, as the engine's own tree bookkeeping runs it: pathspecs
/// literal, and the environment that could point it at another repository
/// removed.
fn git_in(root: &Utf8Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root.as_str())
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("LC_ALL", "C")
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "`git {}` failed: {}",
            args.first().copied().unwrap_or_default(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

/// The NUL-separated entries of `git`'s `-z` output, each as UTF-8.
fn z_entries(out: &[u8]) -> Result<Vec<&str>, String> {
    out.split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|raw| {
            std::str::from_utf8(raw)
                .map_err(|_| format!("a path is not UTF-8: {}", String::from_utf8_lossy(raw)))
        })
        .collect()
}

/// What `git status` lists in a tree, submodules left out.
struct Status {
    /// Tracked paths that differ from `HEAD` in the index or the worktree.
    tracked: BTreeSet<Utf8PathBuf>,
    /// Untracked paths git does not ignore, each file listed.
    untracked: BTreeSet<Utf8PathBuf>,
}

fn status(root: &Utf8Path) -> Result<Status, String> {
    let out = git_in(
        root,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignored=no",
            "--no-renames",
            "--ignore-submodules=all",
        ],
    )?;
    let mut listed = Status {
        tracked: BTreeSet::new(),
        untracked: BTreeSet::new(),
    };
    for line in z_entries(&out)? {
        let (Some(code), Some(path)) = (line.get(..2), line.get(3..)) else {
            return Err(format!("unreadable `git status` entry: {line}"));
        };
        let path = Utf8PathBuf::from(path);
        if code == "??" {
            listed.untracked.insert(path);
        } else {
            listed.tracked.insert(path);
        }
    }
    Ok(listed)
}

/// Every path in `root`'s index, with its mode, object, and stage (all of
/// a conflicted path's stages).
fn index_entries(root: &Utf8Path) -> Result<BTreeMap<Utf8PathBuf, String>, String> {
    let out = git_in(root, &["ls-files", "--stage", "-z"])?;
    let mut entries: BTreeMap<Utf8PathBuf, String> = BTreeMap::new();
    for line in z_entries(&out)? {
        let Some((info, path)) = line.split_once('\t') else {
            return Err(format!("unreadable `git ls-files` entry: {line}"));
        };
        let entry = entries.entry(Utf8PathBuf::from(path)).or_default();
        if !entry.is_empty() {
            entry.push(';');
        }
        entry.push_str(info);
    }
    Ok(entries)
}

/// An index entry that is a submodule.
fn is_gitlink(info: &str) -> bool {
    info.starts_with("160000 ")
}

/// What a command did to a tree, as [`TreeRecord::compare`] reads it.
#[derive(Debug, Default, PartialEq, Eq)]
struct TreeEffect {
    /// Tracked paths that were clean (index, `HEAD` and worktree agreed)
    /// and that differ in the worktree now.
    changed: Vec<Utf8PathBuf>,
    /// Tracked paths that had uncommitted changes and differ from how they
    /// were: whose change is whose cannot be told.
    unattributable: Vec<Utf8PathBuf>,
    /// Paths whose index entry changed (staged, added, or removed),
    /// submodules aside.
    staged: Vec<Utf8PathBuf>,
    /// Untracked paths git did not list before.
    created: Vec<Utf8PathBuf>,
    /// Submodules changed, added, removed, or checked out.
    submodules: Vec<Utf8PathBuf>,
}

impl TreeEffect {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// The state of a worktree before a command that may rewrite it, read
/// through git: the index, which tracked paths have uncommitted changes
/// (and a digest of each), which untracked paths git lists, and each
/// submodule's state.
///
/// After the command, [`TreeRecord::settle`] puts back only tracked paths
/// that were clean and that the command changed, and only through
/// `git checkout-index`. Nothing else is written, and nothing is removed:
/// a change to a path that already had uncommitted changes, a staged change,
/// an untracked path the command created, and a submodule it changed are
/// all left as the command left them and reported. A restore that rewrote
/// or deleted from a recorded copy can destroy a file the copy did not
/// foresee (one below a link the command made, or one whose name differs
/// only in case on a case-insensitive filesystem); git's own checkout
/// replaces a link the command put over a tracked directory rather than
/// writing through it.
struct TreeRecord {
    root: Utf8PathBuf,
    index: BTreeMap<Utf8PathBuf, String>,
    dirty: BTreeMap<Utf8PathBuf, Fingerprint>,
    untracked: BTreeSet<Utf8PathBuf>,
    /// Each submodule in the index, and its state where it is checked out.
    submodules: BTreeMap<Utf8PathBuf, Option<SubmoduleRecord>>,
}

/// A checked-out submodule before the command ran.
struct SubmoduleRecord {
    head: Vec<u8>,
    tree: TreeRecord,
}

impl SubmoduleRecord {
    fn take(dir: &Utf8Path) -> Result<Option<Self>, String> {
        if dir.join(".git").symlink_metadata().is_err() {
            return Ok(None);
        }
        Ok(Some(Self {
            head: git_in(dir, &["rev-parse", "HEAD"])?,
            tree: TreeRecord::take(dir)?,
        }))
    }

    fn changed(&self, dir: &Utf8Path) -> Result<bool, String> {
        Ok(dir.join(".git").symlink_metadata().is_err()
            || git_in(dir, &["rev-parse", "HEAD"])? != self.head
            || !self.tree.compare()?.is_empty())
    }
}

impl TreeRecord {
    fn take(root: &Utf8Path) -> Result<Self, String> {
        let listed = status(root)?;
        let index = index_entries(root)?;
        let mut dirty = BTreeMap::new();
        for path in listed.tracked {
            let print = fingerprint(&root.join(&path))?;
            dirty.insert(path, print);
        }
        let mut submodules = BTreeMap::new();
        for (path, info) in &index {
            if is_gitlink(info) {
                submodules.insert(path.clone(), SubmoduleRecord::take(&root.join(path))?);
            }
        }
        Ok(Self {
            root: root.to_owned(),
            index,
            dirty,
            untracked: listed.untracked,
            submodules,
        })
    }

    /// What differs from the record now, read without changing anything.
    fn compare(&self) -> Result<TreeEffect, String> {
        let listed = status(&self.root)?;
        let index = index_entries(&self.root)?;
        let mut effect = TreeEffect::default();
        let paths: BTreeSet<&Utf8PathBuf> = self.index.keys().chain(index.keys()).collect();
        for path in paths {
            let (before, now) = (self.index.get(path), index.get(path));
            if before == now {
                continue;
            }
            if before.into_iter().chain(now).any(|info| is_gitlink(info)) {
                effect.submodules.push(path.clone());
            } else {
                effect.staged.push(path.clone());
            }
        }
        effect.changed = listed
            .tracked
            .iter()
            .filter(|path| {
                self.index.contains_key(*path)
                    && !self.dirty.contains_key(*path)
                    && !effect.staged.contains(path)
            })
            .cloned()
            .collect();
        for (path, before) in &self.dirty {
            if fingerprint(&self.root.join(path))? != *before {
                effect.unattributable.push(path.clone());
            }
        }
        effect.created = listed
            .untracked
            .difference(&self.untracked)
            .cloned()
            .collect();
        for (path, before) in &self.submodules {
            if effect.submodules.contains(path) {
                continue;
            }
            let dir = self.root.join(path);
            let changed = match before {
                None => dir.join(".git").symlink_metadata().is_ok(),
                Some(before) => before.changed(&dir)?,
            };
            if changed {
                effect.submodules.push(path.clone());
            }
        }
        effect.submodules.sort();
        Ok(effect)
    }

    /// Put back, through git, every clean tracked path the command changed,
    /// then report what the command did; `Err` is a tree that could not be
    /// read or put back.
    ///
    /// `git checkout-index` is plumbing, so no hook of the repository's
    /// runs, and it takes paths literally. It never writes through a link:
    /// a link the command put where a tracked directory was is replaced by
    /// the directory. Where it would remove something to write the file (a
    /// directory now at the path, or a file where a directory above it
    /// was), the path is left as it is and named instead.
    fn settle(&self) -> Result<TreeEffect, String> {
        let before = self.compare()?;
        let mut restorable = Vec::new();
        let mut blocked = Vec::new();
        for path in &before.changed {
            if self.in_the_way(path) {
                blocked.push(path.clone());
            } else {
                restorable.push(path.as_str());
            }
        }
        for chunk in restorable.chunks(512) {
            let mut args = vec!["checkout-index", "--force", "--"];
            args.extend_from_slice(chunk);
            git_in(&self.root, &args)?;
        }
        if !blocked.is_empty() {
            return Err(format!(
                "a directory, or a file where a directory was, now stands at {}; restoring \
                 them would remove it, so they are left as the command left them",
                listed(&blocked)
            ));
        }
        let after = self.compare()?;
        if !after.changed.is_empty() {
            return Err(format!(
                "these could not be restored from the index: {}",
                listed(&after.changed)
            ));
        }
        Ok(TreeEffect {
            changed: before.changed,
            ..after
        })
    }

    /// Whether restoring `path` would make git remove something that is
    /// not a link: a directory at the path itself, or a file at a
    /// directory above it.
    fn in_the_way(&self, path: &Utf8Path) -> bool {
        let at = |p: &Utf8Path| self.root.join(p).symlink_metadata().ok();
        if at(path).is_some_and(|meta| meta.is_dir()) {
            return true;
        }
        path.ancestors()
            .skip(1)
            .filter(|p| !p.as_str().is_empty())
            .any(|p| at(p).is_some_and(|meta| meta.is_file()))
    }
}

/// Up to ten paths, backquoted, and how many more.
fn listed(paths: &[Utf8PathBuf]) -> String {
    let mut shown: Vec<String> = paths.iter().take(10).map(|p| format!("`{p}`")).collect();
    if paths.len() > 10 {
        shown.push(format!("and {} more", paths.len() - 10));
    }
    shown.join(", ")
}

/// Why a worktree writer's result cannot be decided from what its command
/// did, if it cannot: it staged a change (the worktree is restored from the
/// index, so the tree cannot be put back), or it changed a tracked path
/// that already had uncommitted changes (whose change is whose cannot be
/// told). Either is left as the command left it.
fn unattributable(command: &str, effect: &TreeEffect) -> Option<String> {
    let mut why = Vec::new();
    if !effect.staged.is_empty() {
        why.push(format!(
            "`{command}` staged changes to {}, and the tree is restored from the index, so \
             it cannot be put back as it was",
            listed(&effect.staged)
        ));
    }
    if !effect.unattributable.is_empty() {
        why.push(format!(
            "`{command}` changed {}, which had uncommitted changes before it ran, so whether \
             they are stale cannot be told; they are left as it left them",
            listed(&effect.unattributable)
        ));
    }
    if why.is_empty() {
        return None;
    }
    why.extend(left_untracked(effect));
    Some(why.join("; "))
}

/// The untracked paths a command left, which are never removed.
fn left_untracked(effect: &TreeEffect) -> Option<String> {
    (!effect.created.is_empty()).then(|| {
        format!(
            "untracked paths that were not there before it ran are left in place: {}",
            listed(&effect.created)
        )
    })
}

/// The tracked paths and submodules that differ from the record taken
/// before any check ran (`since_start`, read after the command's own
/// changes were put back), less the submodules the command itself changed
/// (`own`): what an earlier check in this run changed.
fn changed_during_run(since_start: &TreeEffect, own: &TreeEffect) -> Vec<Utf8PathBuf> {
    let earlier: BTreeSet<&Utf8PathBuf> = since_start
        .changed
        .iter()
        .chain(&since_start.unattributable)
        .chain(&since_start.staged)
        .chain(
            since_start
                .submodules
                .iter()
                .filter(|p| !own.submodules.contains(p)),
        )
        .collect();
    earlier.into_iter().cloned().collect()
}

/// Decide a worktree writer's result from what changed since vibe-check
/// started, not from whatever `git diff` sees. Only a change that was in
/// the tree before the run started (a developer's uncommitted edit) is
/// excused. A change to a clean tracked path or to a submodule by the
/// command fails it, and so does a `git diff` failure while anything an
/// earlier check in this run changed (`earlier`, [`changed_during_run`])
/// is still in the tree; the command's own failure stands. Only a failure
/// of the last step, the `git diff` that follows the command, is
/// reconsidered.
fn attribute(def: &CheckDef, ran: &mut StepsOutcome, effect: &TreeEffect, earlier: &[Utf8PathBuf]) {
    if !matches!(ran.outcome, Outcome::Pass | Outcome::Fail) {
        return;
    }
    let command = def.steps.first().map_or_else(String::new, Step::display);
    let diff_step = def.steps.len().checked_sub(1);
    let diff_failed = ran.outcome == Outcome::Fail
        && ran.failed_at.map(|(step, _)| step) == diff_step
        && def.steps.last().is_some_and(|s| s.program == "git");
    let own_failure = ran.outcome == Outcome::Fail && !diff_failed;
    let mut blame = Vec::new();
    if !effect.changed.is_empty() {
        blame.push(format!(
            "`{command}` changed {} committed file(s), restored from the index: {}",
            effect.changed.len(),
            listed(&effect.changed)
        ));
    }
    if !effect.submodules.is_empty() {
        blame.push(format!(
            "`{command}` changed submodule(s) {}, which are left as it left them: \
             submodules are never restored",
            listed(&effect.submodules)
        ));
    }
    if diff_failed && !earlier.is_empty() {
        blame.push(format!(
            "`git diff` reports changes made during this run, by a check before `{command}`, \
             to {}; only changes that were in the tree before vibe-check started are excused",
            listed(earlier)
        ));
    }
    let mut parts = Vec::new();
    if own_failure {
        parts.push(ran.summary.clone());
    }
    if own_failure || !blame.is_empty() {
        ran.outcome = Outcome::Fail;
        parts.extend(blame);
    } else if diff_failed {
        ran.outcome = Outcome::Pass;
        ran.findings.clear();
        ran.log.clear();
        ran.failed_at = None;
        ran.incomplete = false;
        parts.push(
            "passed; the changes `git diff` reports were in the tree before vibe-check \
             started, and only those are excused"
                .to_string(),
        );
    } else {
        parts.push(ran.summary.clone());
    }
    parts.extend(left_untracked(effect));
    parts.retain(|p| !p.is_empty());
    ran.summary = parts.join("; ");
}

/// Why `def` cannot run in `tree` (the worktree root, or the merge-base
/// checkout), if a file its tool reads its project from
/// ([`CheckDef::project_files`]) is in neither its scope nor any directory
/// above it within `tree`. Looked for on disk, as the tool looks for it.
fn missing_project_file(def: &CheckDef, tree: &Utf8Path) -> Option<String> {
    if def.project_files.is_empty() {
        return None;
    }
    let scope = if def.scope == "." {
        Utf8Path::new("")
    } else {
        def.scope.as_path()
    };
    let found = scope.ancestors().any(|dir| {
        def.project_files
            .iter()
            .any(|name| tree.join(dir).join(name).is_file())
    });
    if found {
        return None;
    }
    let names = def
        .project_files
        .iter()
        .map(|n| format!("`{n}`"))
        .collect::<Vec<_>>()
        .join(" or ");
    let program = def.steps.first().map_or_else(String::new, Step::display);
    Some(format!(
        "no {names} in `{}` or a directory above it in the repository, so `{program}` \
         has no project to check; add one, or turn the check off in vibe-check.toml",
        def.scope
    ))
}

impl Engine {
    fn head_sha(&self) -> Option<&str> {
        self.prepared.head.as_ref().map(|h| h.sha.as_str())
    }

    /// Files a check reads, repository-relative.
    fn input_files(&self, def: &CheckDef) -> Vec<Utf8PathBuf> {
        self.prepared
            .tracked
            .iter()
            .filter(|p| def.inputs.matches(&def.scope, p))
            .cloned()
            .collect()
    }

    fn hash_files(&self, files: &[Utf8PathBuf]) -> Vec<(Utf8PathBuf, String)> {
        let mut out = Vec::with_capacity(files.len());
        for file in files {
            let known = self.hashes.lock().ok().and_then(|h| h.get(file).cloned());
            let hash = known.unwrap_or_else(|| {
                let hash = match std::fs::read(self.prepared.root.join(file)) {
                    Ok(bytes) => blake3::hash(&bytes).to_hex().to_string(),
                    Err(_) => "absent".to_owned(),
                };
                if let Ok(mut h) = self.hashes.lock() {
                    h.insert(file.clone(), hash.clone());
                }
                hash
            });
            out.push((file.clone(), hash));
        }
        out
    }

    /// Probe a tool once per run and directory it is probed in: present,
    /// and what version, for a check scoped at `scope`.
    async fn tool_version(&self, tool: &str, scope: &Utf8Path) -> Result<String, String> {
        let at = (
            tool.to_owned(),
            self.provisioner.probe_scope(scope, tool).to_owned(),
        );
        if let Some(known) = self.tools.lock().ok().and_then(|t| t.get(&at).cloned()) {
            return known;
        }
        let _guard = self.probe_lock.lock().await;
        if let Some(known) = self.tools.lock().ok().and_then(|t| t.get(&at).cloned()) {
            return known;
        }
        let result = self.probe(tool, &at.1).await;
        if let Ok(mut t) = self.tools.lock() {
            t.insert(at, result.clone());
        }
        result
    }

    async fn probe(&self, tool: &str, scope: &Utf8Path) -> Result<String, String> {
        if let Some(e) = self.provisioner.pin_error(scope, Some(tool)) {
            return Err(e.to_owned());
        }
        let hint = self.provisioner.install_hint(tool);
        let Some(def) = self.provisioner.map().get(tool) else {
            return Err(format!("`{tool}` is not in the tool map"));
        };
        if self.provisioner.mode == Provision::Path
            && which(&def.bin, self.options.path_var.as_deref()).is_none()
        {
            return Err(format!("`{}` is not on PATH; {hint}", def.bin));
        }
        let Some(command) = self.provisioner.version_command(scope, tool) else {
            return Err(format!("`{tool}` has no version command"));
        };
        let mut plan =
            self.provisioner
                .plan(scope, Some(tool), command, self.prepared.root.join(scope));
        plan.timeout = Duration::from_secs(600);
        match self.exec.run(&plan).await {
            Ok(out) if out.succeeded() => {
                let text = if out.stdout.is_empty() {
                    out.stderr
                } else {
                    out.stdout
                };
                Ok(String::from_utf8_lossy(&text)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_owned())
            }
            Ok(out) => Err(format!(
                "`{}` is unavailable ({}); {hint}",
                plan.display(),
                error_excerpt(&tail(&out, OutputFormat::ExitCode))
            )),
            Err(e) => Err(format!("{e}; {hint}")),
        }
    }

    /// A step's arguments, with `tree` the checkout it runs in (the
    /// worktree root, or the merge-base checkout).
    fn expand(
        &self,
        def: &CheckDef,
        step: &Step,
        tree: &Utf8Path,
        base: Option<&str>,
        files: &[Utf8PathBuf],
    ) -> Result<Vec<String>, String> {
        let head = self.head_sha();
        let mut args = Vec::new();
        for arg in &step.args {
            match arg {
                Arg::Lit(s) => args.push(s.clone()),
                Arg::Base => args.push(base.ok_or("no merge base")?.to_owned()),
                Arg::Head => args.push(head.ok_or("no head commit")?.to_owned()),
                Arg::Range => args.push(format!(
                    "{}..{}",
                    base.ok_or("no merge base")?,
                    head.ok_or("no head commit")?
                )),
                Arg::Files => args.extend(files.iter().map(|f| {
                    if def.scope == "." {
                        f.to_string()
                    } else {
                        f.strip_prefix(&def.scope)
                            .map_or_else(|_| f.to_string(), ToString::to_string)
                    }
                })),
                Arg::ExcludeWithoutRustVersion => args.extend(
                    cargo_workspace::exclude_without_rust_version(&tree.join(&def.scope))?,
                ),
            }
        }
        Ok(args)
    }

    /// Run steps in `tree` (the worktree root, or the merge-base checkout).
    async fn run_steps(
        &self,
        def: &CheckDef,
        steps: &[Step],
        tree: &Utf8Path,
        files: &[Utf8PathBuf],
    ) -> StepsOutcome {
        if let Some(why) = missing_project_file(def, tree) {
            return StepsOutcome::error(why, String::new());
        }
        let base = self.prepared.merge_base.as_deref();
        let mut last: Option<ProcessOutput> = None;
        for (index, step) in steps.iter().enumerate() {
            let args = match self.expand(def, step, tree, base, files) {
                Ok(args) => args,
                Err(e) => {
                    return StepsOutcome::error(
                        format!("cannot build `{}`: {e}", step.display()),
                        String::new(),
                    );
                }
            };
            let tool = step.tool.as_deref();
            let scope = def.scope.as_path();
            if let Some(e) = self.provisioner.pin_error(scope, tool) {
                return StepsOutcome::error(e.to_owned(), String::new());
            }
            let command = self.provisioner.command(scope, tool, &step.program, &args);
            let via_mise = self.provisioner.via_mise(scope, tool);
            let mut plan = self
                .provisioner
                .plan(scope, tool, command, tree.join(scope));
            plan.env.extend(step.env.clone());
            plan.timeout = self.options.timeout;
            let output = match self.exec.run(&plan).await {
                Ok(output) => output,
                Err(e) => {
                    let hint = match (&e, &step.tool) {
                        (ExecError::NotFound { .. }, Some(tool)) => {
                            format!("; {}", self.provisioner.install_hint(tool))
                        }
                        _ => String::new(),
                    };
                    return StepsOutcome::error(format!("{e}{hint}"), String::new());
                }
            };
            if output.timed_out {
                return StepsOutcome::error(
                    format!(
                        "`{}` timed out after {}s",
                        step.display(),
                        self.options.timeout.as_secs()
                    ),
                    tail(&output, def.output),
                );
            }
            // Whatever its exit status, a tool that ignored part of the
            // configuration checked less than was asked: neither its pass nor
            // its findings stand for the check.
            if let Some(why) = parse::ignored_configuration(def.output, &output.stderr) {
                return StepsOutcome::error(
                    format!("`{}` could not run as configured: {why}", step.display()),
                    tail(&output, def.output),
                );
            }
            if !output.succeeded() {
                let findings = parse::findings(
                    def.output,
                    &def.check,
                    tree,
                    &def.scope,
                    &output.stdout,
                    &output.stderr,
                );
                if findings.is_empty()
                    && let Some(why) = provisioning_failure(&output.stderr, via_mise)
                {
                    // The tool never ran, so its exit code says nothing
                    // about the code: this check could not run.
                    return StepsOutcome::error(
                        format!(
                            "`{}` could not run: a tool failed to provision ({why})",
                            step.display()
                        ),
                        tail(&output, def.output),
                    );
                }
                let code = output
                    .exit_code
                    .map_or_else(|| "a signal".to_owned(), |c| format!("exit {c}"));
                return StepsOutcome {
                    outcome: Outcome::Fail,
                    summary: if findings.is_empty() {
                        format!("`{}` failed ({code})", step.display())
                    } else {
                        format!("{} finding(s) ({code})", findings.len())
                    },
                    incomplete: output.truncated || findings.len() >= parse::MAX_FINDINGS,
                    findings,
                    log: tail(&output, def.output),
                    failed_at: Some((index, output.exit_code)),
                };
            }
            last = Some(output);
        }
        let Some(output) = last else {
            return StepsOutcome::error("the check has no steps".to_owned(), String::new());
        };
        let findings = parse::findings(
            def.output,
            &def.check,
            tree,
            &def.scope,
            &output.stdout,
            &output.stderr,
        );
        // Under ExitZeroAndNoFindings the findings are the verdict, so output
        // cut off at the cap, or that cannot be read, cannot pass: no findings
        // read from it is not no findings.
        if def.pass_when == PassWhen::ExitZeroAndNoFindings
            && findings.is_empty()
            && (output.truncated || !parse::readable(def.output, &output.stdout))
        {
            return StepsOutcome::error(
                format!(
                    "`{}` exited 0, but its output was {}, so whether it found anything is unknown",
                    steps.last().map_or_else(String::new, Step::display),
                    if output.truncated {
                        "cut off at the output cap"
                    } else {
                        "not readable"
                    }
                ),
                tail(&output, def.output),
            );
        }
        if def.pass_when == PassWhen::ExitZeroAndNoFindings && !findings.is_empty() {
            return StepsOutcome {
                outcome: Outcome::Fail,
                summary: format!("{} finding(s)", findings.len()),
                incomplete: output.truncated || findings.len() >= parse::MAX_FINDINGS,
                findings,
                log: tail(&output, def.output),
                failed_at: Some((steps.len(), output.exit_code)),
            };
        }
        StepsOutcome {
            outcome: Outcome::Pass,
            summary: "passed".to_owned(),
            findings: Vec::new(),
            log: String::new(),
            failed_at: None,
            incomplete: false,
        }
    }

    /// A checkout of the merge base, made once per run.
    async fn base_tree(&self) -> Result<Utf8PathBuf, String> {
        self.base_tree
            .get_or_init(|| async {
                let base = self
                    .prepared
                    .merge_base
                    .clone()
                    .ok_or_else(|| "no merge base".to_owned())?;
                let dir =
                    tempfile::tempdir().map_err(|e| format!("no temporary directory: {e}"))?;
                let at = Utf8Path::from_path(dir.path())
                    .ok_or_else(|| "temporary directory is not UTF-8".to_owned())?
                    .join("base");
                let root = self.prepared.root.clone();
                let target = at.clone();
                tokio::task::spawn_blocking(move || git::add_worktree(&root, &base, &target))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())?;
                if let Ok(mut slot) = self.base_dir.lock() {
                    *slot = Some(dir);
                }
                Ok(at)
            })
            .await
            .clone()
    }

    async fn baseline(&self, def: &CheckDef, head: &StepsOutcome, result: &mut CheckResult) {
        let tree = match self.base_tree().await {
            Ok(tree) => tree,
            Err(e) => {
                result.summary = format!("{}; baseline unavailable: {e}", result.summary);
                return;
            }
        };
        // The head's input list names files the pull request added; passed to
        // the base run they are missing there, so the tool fails differently
        // and the two runs can never compare. Keep only files the merge base has.
        let listed = {
            let tree = tree.clone();
            tokio::task::spawn_blocking(move || git::tracked_files(&tree))
                .await
                .map_err(|e| e.to_string())
                .and_then(|listed| listed.map_err(|e| e.to_string()))
        };
        let at_base: BTreeSet<Utf8PathBuf> = match listed {
            Ok(files) => files.into_iter().collect(),
            Err(e) => {
                result.summary = format!("{}; baseline unavailable: {e}", result.summary);
                return;
            }
        };
        let files: Vec<Utf8PathBuf> = self
            .input_files(def)
            .into_iter()
            .filter(|f| at_base.contains(f))
            .collect();
        if files.is_empty() && def.steps.iter().any(|s| s.args.contains(&Arg::Files)) {
            // None of the files it reads exist on the merge base, so no finding
            // can already be there: every one is new.
            result.apply_baseline(&BTreeMap::new(), None);
            return;
        }
        let base = self.run_steps(def, &def.steps, &tree, &files).await;
        match base.outcome {
            Outcome::Error => {
                result.summary = format!(
                    "{}; baseline unavailable: the merge base run errored ({})",
                    result.summary, base.summary
                );
            }
            _ => {
                let reason = incomparable(head, &base);
                result.apply_baseline(&fingerprint_counts(&base.findings), reason.as_deref());
            }
        }
    }

    async fn run_check(
        &self,
        planned: &PlannedCheck,
        prior: &BTreeMap<String, Outcome>,
    ) -> CheckResult {
        let def = &planned.def;
        let id = def.instance_id();
        let make = |outcome, summary: String| CheckResult::new(&id, &def.check, outcome, summary);

        if self.prepared.skip.iter().any(|s| def.selected_by(s)) {
            return make(Outcome::Skipped, "skipped with --skip".to_owned());
        }
        if def.needs_base && (self.prepared.merge_base.is_none() || self.head_sha().is_none()) {
            return if self.prepared.ci {
                make(
                    Outcome::Error,
                    "needs a merge base and none was resolved; fetch full history \
                     (`fetch-depth: 0`) or pass --base"
                        .to_owned(),
                )
            } else {
                make(
                    Outcome::Skipped,
                    "needs a merge base; none was resolved locally (pass --base)".to_owned(),
                )
            };
        }
        for required in &def.requires {
            match prior.get(required) {
                Some(Outcome::Pass | Outcome::Cached | Outcome::Skipped) => {}
                Some(other) => {
                    return make(
                        Outcome::Error,
                        format!(
                            "prerequisite `{required}` did not pass ({})",
                            other.as_str()
                        ),
                    );
                }
                None => {
                    return make(
                        Outcome::Error,
                        format!("prerequisite `{required}` did not run"),
                    );
                }
            }
        }
        if def.ecosystem == Ecosystem::Rust
            && let Some(e) = self.toolchain_errors.get(&def.instance_id())
        {
            return make(Outcome::Error, e.clone());
        }
        // Before the cache: a project file need not be tracked, so removing
        // one can leave the cache key unchanged.
        if let Some(why) = missing_project_file(def, &self.prepared.root) {
            return make(Outcome::Error, why);
        }

        let steps_tools: Vec<&str> = if self.options.fix {
            def.tools()
        } else {
            let mut t: Vec<&str> = def.steps.iter().filter_map(|s| s.tool.as_deref()).collect();
            t.sort_unstable();
            t.dedup();
            t
        };
        let mut versions = Vec::new();
        for tool in steps_tools {
            match self.tool_version(tool, &def.scope).await {
                Ok(version) => versions.push((tool.to_owned(), version)),
                Err(e) => return make(Outcome::Error, e),
            }
        }

        let files = self.input_files(def);
        if def.steps.iter().any(|s| s.args.contains(&Arg::Files)) && files.is_empty() {
            return make(Outcome::Pass, "no matching files".to_owned());
        }

        let key = if self.options.fix {
            None
        } else {
            let (hashed, range) = match def.inputs {
                Inputs::Files { .. } | Inputs::Repository => (self.hash_files(&files), None),
                Inputs::CommitRange => (
                    Vec::new(),
                    self.prepared
                        .merge_base
                        .clone()
                        .zip(self.head_sha().map(str::to_owned)),
                ),
                Inputs::Uncacheable => (Vec::new(), None),
            };
            cache::key(
                def,
                &KeyInputs {
                    tool_versions: versions,
                    files: hashed,
                    range,
                    env: self.key_env.clone(),
                },
            )
        };
        if let Some(key) = &key
            && self.cache.get(key).is_some()
        {
            return make(
                Outcome::Cached,
                "inputs unchanged since a cached pass".to_owned(),
            );
        }

        // A check that rewrites tracked files has the committed files it
        // changed put back, pass or fail: what a failed command half-wrote
        // must not become the next check's diff, and a change that was
        // there before it ran is not its finding.
        let record = if def.exclusive.as_deref() == Some(WORKTREE_WRITER) {
            let root = self.prepared.root.clone();
            let taken = tokio::task::spawn_blocking(move || TreeRecord::take(&root))
                .await
                .map_err(|e| e.to_string())
                .and_then(|taken| taken);
            match taken {
                Ok(record) => Some(record),
                Err(e) => {
                    return make(
                        Outcome::Error,
                        format!("cannot record the tree before the command runs: {e}"),
                    );
                }
            }
        } else {
            None
        };
        let ran = self.fix_then_run(def, &files).await;
        let ran = match record {
            Some(record) => match self.restore_tree(def, record, ran).await {
                Ok(ran) => ran,
                Err(why) => return make(Outcome::Error, why),
            },
            None => ran,
        };
        let ran = match ran {
            Ok(ran) => ran,
            Err(fix) => return make(Outcome::Error, format!("--fix: {fix}")),
        };
        let mut result = make(ran.outcome, ran.summary.clone());
        result.findings = ran.findings.clone();
        result.log = ran.log.clone();

        if result.outcome == Outcome::Fail && planned.baseline {
            self.baseline(def, &ran, &mut result).await;
        }
        if result.outcome.is_blocking()
            && let Some(waiver) = self.prepared.waivers.for_check(def)
        {
            result.summary = format!("{} (waived)", result.summary);
            result.waived_outcome = Some(result.outcome);
            result.outcome = Outcome::Waived;
            result.waiver = Some(waiver.clone());
        }
        if let Some(key) = &key {
            self.cache.put(key, &result);
        }
        result
    }

    /// `--fix` steps if asked, then the check's steps, in the worktree. `Err`
    /// is why the fix steps errored.
    async fn fix_then_run(
        &self,
        def: &CheckDef,
        files: &[Utf8PathBuf],
    ) -> Result<StepsOutcome, String> {
        if self.options.fix && !def.fix.is_empty() {
            let fixed = self
                .run_steps(def, &def.fix, &self.prepared.root, files)
                .await;
            if fixed.outcome == Outcome::Error {
                return Err(fixed.summary);
            }
        }
        Ok(self
            .run_steps(def, &def.steps, &self.prepared.root, files)
            .await)
    }

    /// Put back the clean tracked files a worktree writer's command changed
    /// since `record` ([`TreeRecord::settle`]), and decide its result from
    /// what it did alone ([`attribute`]). The outer `Err` is a tree that
    /// could not be read or put back, or a change that cannot be attributed
    /// ([`unattributable`]): the check errors, naming what is left.
    async fn restore_tree(
        &self,
        def: &CheckDef,
        record: TreeRecord,
        ran: Result<StepsOutcome, String>,
    ) -> Result<Result<StepsOutcome, String>, String> {
        let command = def.steps.first().map_or_else(String::new, Step::display);
        let effect = tokio::task::spawn_blocking(move || record.settle())
            .await
            .map_err(|e| e.to_string())
            .and_then(|settled| settled)
            .map_err(|e| format!("the tree could not be restored after `{command}`: {e}"))?;
        if let Some(why) = unattributable(&command, &effect) {
            return Err(why);
        }
        // With the command's own changes put back, whatever still differs
        // from the record taken before any check ran was changed during
        // this run, by an earlier check.
        let start = match &self.run_start {
            Ok(Some(start)) => Arc::clone(start),
            Ok(None) => {
                return Err(
                    "the tree was not recorded before the run started, so a change made \
                     during it cannot be told from one that was already there"
                        .to_owned(),
                );
            }
            Err(e) => {
                return Err(format!(
                    "the tree could not be recorded before the run started: {e}"
                ));
            }
        };
        let since_start = tokio::task::spawn_blocking(move || start.compare())
            .await
            .map_err(|e| e.to_string())
            .and_then(|compared| compared)
            .map_err(|e| format!("the tree could not be compared with the run's start: {e}"))?;
        let earlier = changed_during_run(&since_start, &effect);
        Ok(ran.map(|mut ran| {
            attribute(def, &mut ran, &effect, &earlier);
            ran
        }))
    }

    async fn cleanup(&self) {
        let dir = self.base_dir.lock().ok().and_then(|mut d| d.take());
        if let (Some(dir), Some(Ok(at))) = (dir, self.base_tree.get()) {
            let root = self.prepared.root.clone();
            let at = at.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = git::remove_worktree(&root, &at);
                drop(dir);
            })
            .await;
        }
    }
}

/// Group planned checks into waves: each wave's prerequisites are in
/// earlier waves, and each check that rewrites tracked files
/// ([`WORKTREE_WRITER`]) is a wave of its own after all the others, so no
/// other check reads a file while it is being regenerated.
fn waves(planned: &[PlannedCheck]) -> Vec<Vec<usize>> {
    let (writers, readers): (Vec<usize>, Vec<usize>) = (0..planned.len())
        .partition(|&i| planned[i].def.exclusive.as_deref() == Some(WORKTREE_WRITER));
    let mut out = reader_waves(planned, &readers);
    out.extend(writers.into_iter().map(|i| vec![i]));
    out
}

/// [`waves`] for the checks at `indices`, by prerequisite depth.
fn reader_waves(planned: &[PlannedCheck], indices: &[usize]) -> Vec<Vec<usize>> {
    let ids: BTreeMap<String, usize> = planned
        .iter()
        .enumerate()
        .map(|(i, p)| (p.def.instance_id(), i))
        .collect();
    let mut depth = vec![0_usize; planned.len()];
    // Requirement chains are short and acyclic by construction; bound the
    // relaxation anyway.
    for _ in 0..planned.len() {
        let mut changed = false;
        for (i, p) in planned.iter().enumerate() {
            for required in &p.def.requires {
                if let Some(&j) = ids.get(required)
                    && depth[i] <= depth[j]
                {
                    depth[i] = depth[j] + 1;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    let mut out: Vec<Vec<usize>> = Vec::new();
    for &i in indices {
        let d = depth[i];
        if out.len() <= d {
            out.resize_with(d + 1, Vec::new);
        }
        out[d].push(i);
    }
    out
}

/// A Rust toolchain a check needs installed before it starts.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum RustToolchain {
    /// The one the toolchain file in this repository-relative directory
    /// names.
    File(Utf8PathBuf),
    /// rustup's nightly, for a step run on [`NIGHTLY_TOOL`].
    Nightly,
}

/// Install the Rust toolchain every planned Rust check runs on, once per
/// toolchain and one at a time, before any check starts: the one its
/// scope's toolchain file names, or rustup's nightly for a check whose steps
/// run on [`NIGHTLY_TOOL`] (`[rust] fmt = "nightly"`), which never reads the
/// file. Returns, per Rust check instance id, why its toolchain could not be
/// provisioned, and one notice per failed install.
///
/// A scope no tracked toolchain file covers uses the default toolchain, and
/// a `rustup` that is not installed means the toolchain is not rustup's to
/// manage: neither is provisioned here, and the `cargo` probe reports a
/// toolchain that does not work. Nightly is different: `cargo +nightly` is
/// rustup's syntax, so without rustup the check cannot run, and says so.
async fn provision_rust_toolchains(
    prepared: &Prepared,
    provisioner: &Provisioner,
    exec: &dyn Exec,
    timeout: Duration,
) -> (BTreeMap<String, String>, Vec<String>) {
    let tracked: BTreeSet<Utf8PathBuf> = prepared.tracked.iter().cloned().collect();
    let mut installed: BTreeMap<RustToolchain, Result<(), String>> = BTreeMap::new();
    let mut errors = BTreeMap::new();
    let mut notices = Vec::new();
    for planned in &prepared.planned {
        let def = &planned.def;
        if def.ecosystem != Ecosystem::Rust || prepared.skip.iter().any(|s| def.selected_by(s)) {
            continue;
        }
        let toolchain = if def.tools().contains(&NIGHTLY_TOOL) {
            RustToolchain::Nightly
        } else if let Some(dir) = rust_toolchain_dir(&tracked, &def.scope) {
            RustToolchain::File(dir)
        } else {
            continue;
        };
        let result = if let Some(known) = installed.get(&toolchain) {
            known.clone()
        } else {
            let result =
                install_rust_toolchain(prepared, provisioner, exec, timeout, &toolchain).await;
            if let Err(e) = &result {
                notices.push(e.clone());
            }
            installed.insert(toolchain, result.clone());
            result
        };
        if let Err(e) = result {
            errors.insert(def.instance_id(), e);
        }
    }
    (errors, notices)
}

/// `rustup toolchain install`: in the toolchain file's directory, or for
/// nightly with rustfmt at the repository root.
async fn install_rust_toolchain(
    prepared: &Prepared,
    provisioner: &Provisioner,
    exec: &dyn Exec,
    timeout: Duration,
    toolchain: &RustToolchain,
) -> Result<(), String> {
    // Routed as the steps that use it are.
    let (tool, command, dir) = match toolchain {
        RustToolchain::File(dir) => ("cargo", provisioner.rust_toolchain_install(), dir.as_path()),
        RustToolchain::Nightly => (
            NIGHTLY_TOOL,
            provisioner.rust_nightly_install(),
            Utf8Path::new(""),
        ),
    };
    let mut plan = provisioner.plan(
        Utf8Path::new("."),
        Some(tool),
        command,
        prepared.root.join(dir),
    );
    plan.timeout = timeout;
    let shown = if dir.as_str().is_empty() {
        "the repository root".to_owned()
    } else {
        format!("`{dir}`")
    };
    let failed = |why: &str| {
        format!(
            "the Rust toolchain could not be provisioned: `{}` in {shown} {why}",
            plan.display()
        )
    };
    match exec.run(&plan).await {
        Ok(out) if out.timed_out => Err(failed(&format!("timed out after {}s", timeout.as_secs()))),
        Ok(out) if out.succeeded() => Ok(()),
        Ok(out) => {
            let code = out
                .exit_code
                .map_or_else(|| "a signal".to_owned(), |c| format!("exit {c}"));
            let why = error_excerpt(&tail(&out, OutputFormat::ExitCode));
            Err(failed(&format!("failed ({code}): {why}")))
        }
        Err(ExecError::NotFound { .. }) if *toolchain == RustToolchain::Nightly => Err(failed(
            "did not start: rustup is not installed, and `[rust] fmt = \"nightly\"` runs \
             `cargo +nightly`, which needs it",
        )),
        Err(ExecError::NotFound { .. }) => {
            tracing::debug!("rustup is not installed; the Rust toolchain is not provisioned");
            Ok(())
        }
        Err(e) => Err(failed(&format!("did not start: {e}"))),
    }
}

/// Run every planned check and build the report.
pub async fn run(
    prepared: Prepared,
    provisioner: Provisioner,
    exec: Arc<dyn Exec>,
    cache: ResultCache,
    options: RunOptions,
) -> Report {
    let stopwatch = Stopwatch::start();
    // Before anything that could write the tree, toolchain installs
    // included: a change already here is the developer's, and only that
    // may excuse a freshness check's `git diff`.
    let run_start = if prepared
        .planned
        .iter()
        .any(|p| p.def.exclusive.as_deref() == Some(WORKTREE_WRITER))
    {
        let root = prepared.root.clone();
        tokio::task::spawn_blocking(move || TreeRecord::take(&root))
            .await
            .map_err(|e| e.to_string())
            .and_then(|taken| taken)
            .map(|record| Some(Arc::new(record)))
    } else {
        Ok(None)
    };
    let jobs = options.jobs.max(1);
    let mut notices = prepared.notices.clone();
    if provisioner.mode == Provision::Path {
        notices.push(
            "tools are taken from PATH, so their versions are not pinned by vibe-check".to_owned(),
        );
    }
    let (toolchain_errors, provisioning) =
        provision_rust_toolchains(&prepared, &provisioner, exec.as_ref(), options.timeout).await;
    notices.extend(provisioning);
    let engine = Arc::new(Engine {
        prepared,
        provisioner,
        exec,
        cache,
        options,
        tools: Mutex::new(BTreeMap::new()),
        toolchain_errors,
        probe_lock: tokio::sync::Mutex::new(()),
        hashes: Mutex::new(BTreeMap::new()),
        base_tree: OnceCell::new(),
        base_dir: Mutex::new(None),
        key_env: keyed_env(std::env::vars()),
        run_start,
    });

    let semaphore = Arc::new(Semaphore::new(jobs));
    let mut locks: BTreeMap<String, Arc<tokio::sync::Mutex<()>>> = BTreeMap::new();
    for p in &engine.prepared.planned {
        if let Some(group) = &p.def.exclusive {
            locks.entry(group.clone()).or_default();
        }
    }
    let mut outcomes: BTreeMap<String, Outcome> = BTreeMap::new();
    let mut results: Vec<CheckResult> = Vec::new();

    for wave in waves(&engine.prepared.planned) {
        let mut set = tokio::task::JoinSet::new();
        let prior = Arc::new(outcomes.clone());
        for index in wave {
            let engine = Arc::clone(&engine);
            let semaphore = Arc::clone(&semaphore);
            let prior = Arc::clone(&prior);
            let lock = engine.prepared.planned[index]
                .def
                .exclusive
                .as_ref()
                .and_then(|g| locks.get(g).cloned());
            set.spawn(async move {
                let planned = &engine.prepared.planned[index];
                let id = planned.def.instance_id();
                let _exclusive = match &lock {
                    Some(lock) => Some(lock.lock().await),
                    None => None,
                };
                let _permit = semaphore.acquire().await;
                let started = Stopwatch::start();
                let mut result = match caught(engine.run_check(planned, &prior)).await {
                    Ok(result) => result,
                    Err(_) => CheckResult::new(
                        &id,
                        &planned.def.check,
                        Outcome::Error,
                        "vibe-check panicked while running this check",
                    ),
                };
                result.duration_ms = started.elapsed_ms();
                result
            });
        }
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok(result) => {
                    outcomes.insert(result.id.clone(), result.outcome);
                    results.push(result);
                }
                Err(e) => notices.push(format!("a check task failed to complete: {e}")),
            }
        }
    }
    engine.cleanup().await;

    // A check whose task was lost entirely still appears, as an error.
    for p in &engine.prepared.planned {
        let id = p.def.instance_id();
        if !outcomes.contains_key(&id) {
            results.push(CheckResult::new(
                &id,
                &p.def.check,
                Outcome::Error,
                "the check did not report a result",
            ));
        }
    }
    results.sort_by(|a, b| a.id.cmp(&b.id));
    tracing::debug!(elapsed_ms = stopwatch.elapsed_ms(), "run finished");

    Report {
        version: REPORT_VERSION,
        base: engine.prepared.merge_base.clone(),
        head: engine.head_sha().map(str::to_owned),
        results,
        weakenings: engine.prepared.weakenings.clone(),
        notices,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vibe_check_core::config::Config;

    fn failed(step: usize, code: i32, incomplete: bool) -> StepsOutcome {
        StepsOutcome {
            outcome: Outcome::Fail,
            summary: String::new(),
            findings: Vec::new(),
            log: String::new(),
            failed_at: Some((step, Some(code))),
            incomplete,
        }
    }

    #[test]
    fn only_the_same_complete_failure_is_comparable() {
        assert_eq!(
            incomparable(&failed(0, 1, false), &failed(0, 1, false)),
            None
        );
        assert!(incomparable(&failed(0, 1, true), &failed(0, 1, false)).is_some());
        assert!(incomparable(&failed(0, 1, false), &failed(0, 1, true)).is_some());
        assert!(incomparable(&failed(0, 101, false), &failed(0, 1, false)).is_some());
        assert!(incomparable(&failed(1, 1, false), &failed(0, 1, false)).is_some());
        let mut passed = failed(0, 0, false);
        passed.outcome = Outcome::Pass;
        passed.failed_at = None;
        assert!(incomparable(&failed(0, 1, false), &passed).is_some());
    }

    #[test]
    fn a_project_file_is_found_in_the_scope_or_above_it_and_named_when_missing() {
        let config = Config::parse(
            "version = 1\n[js]\n[[js.scope]]\npath = \"packages/a\"\n\
             [[js.scope]]\npath = \"packages/b\"\n",
        )
        .unwrap();
        let defs = vibe_check_core::catalogue::build(&config);
        let typecheck = |scope: &str| {
            defs.iter()
                .find(|d| d.check == "js.typecheck" && d.scope == scope)
                .unwrap()
        };
        let dir = tempfile::tempdir().unwrap();
        let tree = Utf8Path::from_path(dir.path()).unwrap();
        std::fs::create_dir_all(tree.join("packages/a")).unwrap();
        std::fs::create_dir_all(tree.join("packages/b")).unwrap();

        let why = missing_project_file(typecheck("packages/a"), tree).unwrap();
        assert!(why.contains("no `tsconfig.json` in `packages/a`"), "{why}");

        std::fs::write(tree.join("packages/a/tsconfig.json"), "{}").unwrap();
        assert_eq!(missing_project_file(typecheck("packages/a"), tree), None);
        assert!(missing_project_file(typecheck("packages/b"), tree).is_some());

        // tsc walks up from where it runs, so a root tsconfig.json serves
        // every scope below it.
        std::fs::write(tree.join("tsconfig.json"), "{}").unwrap();
        assert_eq!(missing_project_file(typecheck("packages/b"), tree), None);

        // A check that reads no project file never asks.
        let install = defs.iter().find(|d| d.check == "js.install").unwrap();
        assert_eq!(
            missing_project_file(install, Utf8Path::new("/nonexistent")),
            None
        );
    }

    #[test]
    fn prerequisites_run_in_an_earlier_wave() {
        let config = Config::parse("version = 1\n[js]\n[python]\n").unwrap();
        let planned: Vec<PlannedCheck> = vibe_check_core::catalogue::build(&config)
            .into_iter()
            .map(|def| PlannedCheck {
                def,
                baseline: false,
                touched: None,
            })
            .collect();
        let waves = waves(&planned);
        let wave_of = |id: &str| {
            waves
                .iter()
                .position(|w| w.iter().any(|&i| planned[i].def.instance_id() == id))
                .unwrap()
        };
        assert!(wave_of("js.install") < wave_of("js.test"));
        assert!(wave_of("python.sync") < wave_of("python.test"));
        assert_eq!(wave_of("repo.typos"), 0);
    }

    #[test]
    fn a_worktree_writer_runs_alone_after_everything_else() {
        let config = Config::parse(
            "version = 1\n[js]\n[repo]\n\
             [[repo.freshness]]\nname = \"a\"\ncommand = [\"gen\"]\n\
             [[repo.freshness]]\nname = \"b\"\ncommand = [\"gen\"]\n",
        )
        .unwrap();
        let planned: Vec<PlannedCheck> = vibe_check_core::catalogue::build(&config)
            .into_iter()
            .map(|def| PlannedCheck {
                def,
                baseline: false,
                touched: None,
            })
            .collect();
        let waves: Vec<Vec<String>> = waves(&planned)
            .into_iter()
            .filter(|w| !w.is_empty())
            .map(|w| w.iter().map(|&i| planned[i].def.instance_id()).collect())
            .collect();
        let n = waves.len();
        assert!(n >= 3, "{waves:?}");
        assert_eq!(waves[n - 2], ["repo.freshness.a"]);
        assert_eq!(waves[n - 1], ["repo.freshness.b"]);
        assert!(
            waves[..n - 2]
                .iter()
                .flatten()
                .all(|id| !id.starts_with("repo.freshness."))
        );
    }

    fn read(repo: &vibe_check_testkit::TestRepo, path: &str) -> Option<String> {
        std::fs::read_to_string(repo.root().join(path)).ok()
    }

    fn paths(list: &[&str]) -> Vec<Utf8PathBuf> {
        list.iter().map(Utf8PathBuf::from).collect()
    }

    #[test]
    fn settling_restores_clean_files_and_touches_nothing_else() {
        let mut repo = vibe_check_testkit::TestRepo::init();
        repo.write("generated.txt", "committed\n");
        repo.write("source.in", "committed\n");
        repo.write("deleted.txt", "committed\n");
        repo.commit("base");
        // Uncommitted work that was there before the command ran.
        repo.write("source.in", "mine\n");
        repo.write("notes.md", "untracked and mine\n");

        let record = TreeRecord::take(repo.root()).unwrap();
        // What a command does to the tree.
        repo.write("generated.txt", "half-written");
        repo.remove("deleted.txt");
        repo.write("out/new.txt", "created\n");

        let effect = record.settle().unwrap();
        assert_eq!(
            effect,
            TreeEffect {
                changed: paths(&["deleted.txt", "generated.txt"]),
                created: paths(&["out/new.txt"]),
                ..TreeEffect::default()
            }
        );
        assert_eq!(read(&repo, "generated.txt").unwrap(), "committed\n");
        assert_eq!(read(&repo, "deleted.txt").unwrap(), "committed\n");
        // Never removed, and the work that was already there is kept.
        assert_eq!(read(&repo, "out/new.txt").unwrap(), "created\n");
        assert_eq!(read(&repo, "source.in").unwrap(), "mine\n");
        assert_eq!(read(&repo, "notes.md").unwrap(), "untracked and mine\n");
    }

    #[test]
    fn a_command_that_rewrites_uncommitted_work_cannot_be_judged() {
        let mut repo = vibe_check_testkit::TestRepo::init();
        repo.write("generated.txt", "committed\n");
        repo.commit("base");
        repo.write("generated.txt", "mine\n");
        let record = TreeRecord::take(repo.root()).unwrap();
        repo.write("generated.txt", "committed\n");
        let effect = record.settle().unwrap();
        assert_eq!(effect.unattributable, paths(&["generated.txt"]));
        assert!(effect.changed.is_empty(), "{effect:?}");
        let why = unattributable("gen", &effect).unwrap();
        assert!(why.contains("`generated.txt`"), "{why}");
        // Left as the command left it.
        assert_eq!(read(&repo, "generated.txt").unwrap(), "committed\n");
    }

    #[test]
    fn a_command_that_stages_its_output_cannot_be_put_back() {
        let mut repo = vibe_check_testkit::TestRepo::init();
        repo.write("generated.txt", "committed\n");
        repo.commit("base");
        let record = TreeRecord::take(repo.root()).unwrap();
        repo.write("generated.txt", "changed\n");
        repo.git(&["add", "generated.txt"]);
        let effect = record.settle().unwrap();
        assert_eq!(effect.staged, paths(&["generated.txt"]));
        assert!(effect.changed.is_empty(), "{effect:?}");
        assert!(unattributable("gen", &effect).is_some());
        assert_eq!(read(&repo, "generated.txt").unwrap(), "changed\n");
    }

    #[test]
    fn a_command_that_empties_gitignore_never_loses_what_it_ignored() {
        let mut repo = vibe_check_testkit::TestRepo::init();
        repo.write(".gitignore", ".env\nsecret/\n");
        repo.commit("base");
        repo.write(".env", "TOKEN=1\n");
        repo.write("secret/key", "key\n");

        let record = TreeRecord::take(repo.root()).unwrap();
        repo.write(".gitignore", "");
        repo.write("out/new.txt", "created\n");
        let effect = record.settle().unwrap();
        assert_eq!(effect.changed, paths(&[".gitignore"]));
        // Read once the ignore rules are back.
        assert_eq!(effect.created, paths(&["out/new.txt"]));
        assert_eq!(read(&repo, ".env").unwrap(), "TOKEN=1\n");
        assert_eq!(read(&repo, "secret/key").unwrap(), "key\n");
        assert_eq!(read(&repo, ".gitignore").unwrap(), ".env\nsecret/\n");
    }

    #[test]
    fn a_path_ignored_only_outside_the_tree_is_kept_and_named() {
        let mut repo = vibe_check_testkit::TestRepo::init();
        repo.write("a.txt", "a\n");
        repo.commit("base");
        let exclude = repo.root().join(".git/info/exclude");
        std::fs::write(&exclude, ".env\n").unwrap();
        repo.write(".env", "TOKEN=1\n");

        let record = TreeRecord::take(repo.root()).unwrap();
        // Nothing in the tree puts this ignore rule back.
        std::fs::write(&exclude, "").unwrap();
        let effect = record.settle().unwrap();
        assert_eq!(effect.created, paths(&[".env"]));
        assert_eq!(read(&repo, ".env").unwrap(), "TOKEN=1\n");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_swapped_in_for_a_directory_is_never_written_through() {
        let mut repo = vibe_check_testkit::TestRepo::init();
        repo.write("d/a.txt", "committed\n");
        repo.write("notes/a.txt", "committed\n");
        repo.commit("base");
        repo.write("keep/u.txt", "mine\n");
        let outside = tempfile::tempdir().unwrap();
        let outside = Utf8Path::from_path(outside.path()).unwrap().to_owned();
        std::fs::write(outside.join("a.txt"), "theirs\n").unwrap();

        let record = TreeRecord::take(repo.root()).unwrap();
        // `mv d d.old; ln -s keep d`, and the same to outside the tree.
        let root = repo.root();
        std::fs::rename(root.join("d"), root.join("d.old")).unwrap();
        std::os::unix::fs::symlink("keep", root.join("d")).unwrap();
        std::fs::rename(root.join("notes"), root.join("notes.old")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("notes")).unwrap();

        let effect = record.settle().unwrap();
        assert_eq!(effect.changed, paths(&["d/a.txt", "notes/a.txt"]));
        assert!(!root.join("d").is_symlink() && !root.join("notes").is_symlink());
        assert_eq!(read(&repo, "d/a.txt").unwrap(), "committed\n");
        assert_eq!(read(&repo, "notes/a.txt").unwrap(), "committed\n");
        // Nothing was written through either link.
        assert_eq!(read(&repo, "keep/u.txt").unwrap(), "mine\n");
        assert_eq!(read(&repo, "keep/a.txt"), None);
        assert_eq!(
            std::fs::read_to_string(outside.join("a.txt")).unwrap(),
            "theirs\n"
        );
        assert_eq!(read(&repo, "d.old/a.txt").unwrap(), "committed\n");
        assert_eq!(effect.created, paths(&["d.old/a.txt", "notes.old/a.txt"]));
    }

    #[test]
    fn a_case_only_rename_loses_nothing() {
        let mut repo = vibe_check_testkit::TestRepo::init();
        repo.write("Readme.md", "committed\n");
        repo.commit("base");
        repo.write("Notes.txt", "mine\n");

        let record = TreeRecord::take(repo.root()).unwrap();
        let root = repo.root();
        std::fs::rename(root.join("Notes.txt"), root.join("notes.txt")).unwrap();
        std::fs::rename(root.join("Readme.md"), root.join("readme.md")).unwrap();

        let effect = record.settle().unwrap();
        // Whatever the filesystem makes of the names, nothing is removed.
        assert_eq!(read(&repo, "notes.txt").unwrap(), "mine\n");
        assert_eq!(read(&repo, "Readme.md").unwrap(), "committed\n");
        assert_eq!(read(&repo, "readme.md").unwrap(), "committed\n");
        assert!(effect.unattributable.is_empty() && effect.staged.is_empty());
    }

    #[test]
    fn a_directory_where_a_committed_file_was_is_left_and_named() {
        let mut repo = vibe_check_testkit::TestRepo::init();
        repo.write("out.txt", "committed\n");
        repo.commit("base");
        let record = TreeRecord::take(repo.root()).unwrap();
        // Restoring the file would remove this directory and what is in it.
        repo.remove("out.txt");
        repo.write("out.txt/kept", "mine\n");
        let why = record.settle().unwrap_err();
        assert!(why.contains("`out.txt`"), "{why}");
        assert_eq!(read(&repo, "out.txt/kept").unwrap(), "mine\n");
    }

    fn freshness_def() -> CheckDef {
        let config = Config::parse(
            "version = 1\n[repo]\n[[repo.freshness]]\nname = \"gen\"\ncommand = [\"gen\"]\n",
        )
        .unwrap();
        vibe_check_core::catalogue::build(&config)
            .into_iter()
            .find(|d| d.check == "repo.freshness.gen")
            .unwrap()
    }

    #[test]
    fn a_diff_the_command_did_not_make_is_not_its_failure() {
        let def = freshness_def();
        let created = TreeEffect {
            created: paths(&["out/new.txt"]),
            ..TreeEffect::default()
        };
        let mut ran = failed(1, 1, false);
        attribute(&def, &mut ran, &created, &[]);
        assert_eq!(ran.outcome, Outcome::Pass, "{}", ran.summary);
        assert!(ran.summary.contains("`out/new.txt`"), "{}", ran.summary);

        let changed = TreeEffect {
            changed: paths(&["generated.txt"]),
            ..TreeEffect::default()
        };
        let mut ran = failed(1, 1, false);
        attribute(&def, &mut ran, &changed, &[]);
        assert_eq!(ran.outcome, Outcome::Fail);
        assert!(ran.summary.contains("`generated.txt`"), "{}", ran.summary);

        // The command's own failure stands, whatever it changed.
        let mut ran = failed(0, 1, false);
        attribute(&def, &mut ran, &TreeEffect::default(), &[]);
        assert_eq!(ran.outcome, Outcome::Fail);
    }

    #[test]
    fn a_diff_an_earlier_check_made_is_never_excused() {
        let def = freshness_def();
        let earlier = paths(&["src/gen.rs"]);
        let mut ran = failed(1, 1, false);
        attribute(&def, &mut ran, &TreeEffect::default(), &earlier);
        assert_eq!(ran.outcome, Outcome::Fail, "{}", ran.summary);
        assert!(ran.summary.contains("`src/gen.rs`"), "{}", ran.summary);
        assert!(ran.summary.contains("during this run"), "{}", ran.summary);

        // `git diff` did not fail: nothing to reconsider.
        let mut ran = failed(1, 1, false);
        ran.outcome = Outcome::Pass;
        ran.failed_at = None;
        attribute(&def, &mut ran, &TreeEffect::default(), &earlier);
        assert_eq!(ran.outcome, Outcome::Pass, "{}", ran.summary);
    }

    #[test]
    fn what_changed_during_the_run_is_read_from_the_run_start_record() {
        let mut repo = vibe_check_testkit::TestRepo::init();
        repo.write("gen.rs", "fresh\n");
        repo.write("mine.txt", "a\n");
        repo.commit("base");
        repo.write("mine.txt", "edited before the run\n");
        let start = TreeRecord::take(repo.root()).unwrap();
        // An earlier check rewrites a committed file.
        repo.write("gen.rs", "regenerated\n");
        let since = start.compare().unwrap();
        assert_eq!(
            changed_during_run(&since, &TreeEffect::default()),
            paths(&["gen.rs"])
        );
        // And then an edit the developer had made before the run changes too.
        repo.write("mine.txt", "changed again\n");
        let since = start.compare().unwrap();
        assert_eq!(
            changed_during_run(&since, &TreeEffect::default()),
            paths(&["gen.rs", "mine.txt"])
        );
    }

    #[test]
    fn a_submodule_the_command_changed_fails_whatever_git_diff_said() {
        let def = freshness_def();
        let sub = TreeEffect {
            submodules: paths(&["vendor/lib"]),
            ..TreeEffect::default()
        };
        // `git diff` saw the submodule, and nothing else changed.
        let mut ran = failed(1, 1, false);
        attribute(&def, &mut ran, &sub, &[]);
        assert_eq!(ran.outcome, Outcome::Fail);
        assert!(ran.summary.contains("`vendor/lib`"), "{}", ran.summary);
        assert!(!ran.summary.contains("before"), "{}", ran.summary);

        // `git diff` did not see it.
        let mut ran = failed(1, 1, false);
        ran.outcome = Outcome::Pass;
        ran.failed_at = None;
        attribute(&def, &mut ran, &sub, &[]);
        assert_eq!(ran.outcome, Outcome::Fail);

        // The command's own failure is kept, and the submodule named too.
        let mut ran = failed(0, 1, false);
        ran.summary = "gen exited 1".to_owned();
        attribute(&def, &mut ran, &sub, &[]);
        assert_eq!(ran.outcome, Outcome::Fail);
        assert!(ran.summary.starts_with("gen exited 1"), "{}", ran.summary);
        assert!(ran.summary.contains("`vendor/lib`"), "{}", ran.summary);
    }

    /// A repository with `sub` as a checked-out submodule holding `lib.txt`.
    fn with_submodule() -> (vibe_check_testkit::TestRepo, vibe_check_testkit::TestRepo) {
        let mut upstream = vibe_check_testkit::TestRepo::init();
        upstream.write("lib.txt", "v1\n");
        upstream.commit("lib");
        let mut repo = vibe_check_testkit::TestRepo::init();
        repo.write("a.txt", "a\n");
        repo.git(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "--quiet",
            "add",
            upstream.root().as_str(),
            "sub",
        ]);
        repo.commit("base");
        (repo, upstream)
    }

    #[test]
    fn a_change_inside_a_submodule_is_seen_and_not_restored() {
        let (repo, _upstream) = with_submodule();
        let record = TreeRecord::take(repo.root()).unwrap();
        assert!(record.compare().unwrap().is_empty());

        repo.write("sub/lib.txt", "v2\n");
        let effect = record.settle().unwrap();
        assert_eq!(effect.submodules, paths(&["sub"]));
        assert!(effect.changed.is_empty(), "{effect:?}");
        // Left as the command left it.
        assert_eq!(read(&repo, "sub/lib.txt").unwrap(), "v2\n");
    }
}
