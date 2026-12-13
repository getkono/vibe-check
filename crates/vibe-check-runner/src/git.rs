//! Git: the merge base, what a pull request changed, files at a revision,
//! the head commit, the tracked file list, and throwaway worktrees.
//!
//! Reads go through `karet-vcs`, whose `range_changes` forces rename
//! detection on regardless of `diff.renames`, so a developer's git config
//! cannot change which checks a change touches. `gix::Repository` is not
//! `Sync`, so these are blocking functions that open the repository per call;
//! the engine calls them before it fans out, or from a blocking task.
//!
//! The merge base is always computed, never taken from a webhook payload: the
//! base tip an event reports drifts as the base branch moves.

use std::collections::BTreeSet;
use std::process::Command;

use camino::{Utf8Path, Utf8PathBuf};
use jiff::Timestamp;

/// Why a git operation failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum GitError {
    /// No common ancestor, usually a shallow clone.
    #[error(
        "no merge base between {base} and {head}; in CI this usually means a shallow clone \
         (set `fetch-depth: 0` on actions/checkout)"
    )]
    NoMergeBase {
        /// Base revision.
        base: String,
        /// Head revision.
        head: String,
    },
    /// A path was not UTF-8. Rejected rather than converted lossily.
    #[error("path is not valid UTF-8: {0}")]
    NonUtf8Path(String),
    /// Anything else.
    #[error("{0}")]
    Git(String),
}

fn open(root: &Utf8Path) -> Result<karet_vcs::Repository, GitError> {
    karet_vcs::Repository::discover(root.as_std_path())
        .map_err(|e| GitError::Git(format!("cannot open a git repository at {root}: {e}")))
}

/// The single conversion boundary from `std` paths; rejects non-UTF-8.
#[allow(
    clippy::disallowed_types,
    reason = "the conversion boundary from karet's std paths; rejects rather than converting lossily"
)]
fn to_utf8(path: std::path::PathBuf) -> Result<Utf8PathBuf, GitError> {
    Utf8PathBuf::from_path_buf(path).map_err(|p| GitError::NonUtf8Path(p.display().to_string()))
}

/// The worktree root containing `dir`.
///
/// # Errors
/// [`GitError`] when `dir` is not inside a git worktree.
pub fn toplevel(dir: &Utf8Path) -> Result<Utf8PathBuf, GitError> {
    let repo = open(dir)?;
    let root = repo
        .worktree_root()
        .ok_or_else(|| GitError::Git(format!("{dir} is in a bare repository")))?;
    to_utf8(root)
}

/// Resolve a revision to a full commit hash.
///
/// # Errors
/// [`GitError::Git`] when it does not resolve.
pub fn resolve(root: &Utf8Path, rev: &str) -> Result<String, GitError> {
    open(root)?
        .resolve_commit(rev)
        .map_err(|e| GitError::Git(format!("cannot resolve `{rev}`: {e}")))
}

/// The merge base of two revisions.
///
/// # Errors
/// [`GitError::NoMergeBase`] when they share no ancestor.
pub fn merge_base(root: &Utf8Path, base: &str, head: &str) -> Result<String, GitError> {
    open(root)?
        .merge_base(base, head)
        .map_err(|e| {
            GitError::Git(format!(
                "computing the merge base of {base} and {head}: {e}"
            ))
        })?
        .ok_or_else(|| GitError::NoMergeBase {
            base: base.to_owned(),
            head: head.to_owned(),
        })
}

/// Paths `head` changed since it diverged from `base`, both sides of a
/// rename included.
///
/// # Errors
/// [`GitError`] on an unresolvable revision or a non-UTF-8 path.
pub fn changed_paths(
    root: &Utf8Path,
    base: &str,
    head: &str,
) -> Result<BTreeSet<Utf8PathBuf>, GitError> {
    let changes = open(root)?
        .range_changes(base, head, true)
        .map_err(|e| GitError::Git(format!("reading changes {base}...{head}: {e}")))?;
    let mut paths = BTreeSet::new();
    for change in changes {
        paths.insert(to_utf8(change.path)?);
        if let Some(old) = change.old_path {
            paths.insert(to_utf8(old)?);
        }
    }
    Ok(paths)
}

/// A file's contents at a revision; `Ok(None)` when absent there.
///
/// # Errors
/// [`GitError`] when the revision does not resolve or `path` is absolute.
pub fn blob_at_rev(
    root: &Utf8Path,
    rev: &str,
    path: &Utf8Path,
) -> Result<Option<Vec<u8>>, GitError> {
    // `file_at_rev` answers `Ok(None)` for a path it cannot place in the
    // worktree, which here would read as "no config at the merge base".
    if path.is_absolute() {
        return Err(GitError::Git(format!(
            "blob_at_rev takes a repository-relative path, got {path}"
        )));
    }
    open(root)?
        .file_at_rev(root.join(path).as_std_path(), rev)
        .map_err(|e| GitError::Git(format!("reading {rev}:{path}: {e}")))
}

/// What the engine needs from the head commit.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct HeadCommit {
    /// Full hash.
    pub sha: String,
    /// Committer date: the clock for waiver expiry.
    pub committer_date: Timestamp,
    /// Full message, for trailers.
    pub message: String,
}

/// The commit `rev` names, or `None` when the repository has no commits.
///
/// # Errors
/// [`GitError`] when the repository cannot be read.
pub fn commit(root: &Utf8Path, rev: &str) -> Result<Option<HeadCommit>, GitError> {
    let repo = open(root)?;
    let Ok(detail) = repo.commit_detail(rev) else {
        return Ok(None);
    };
    let committer_date = Timestamp::from_second(detail.committer.time)
        .map_err(|e| GitError::Git(format!("commit {} has an invalid date: {e}", detail.hash)))?;
    let message = if detail.body.is_empty() {
        detail.summary
    } else {
        format!("{}\n\n{}", detail.summary, detail.body)
    };
    Ok(Some(HeadCommit {
        sha: detail.hash,
        committer_date,
        message,
    }))
}

fn git(root: &Utf8Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(root.as_str())
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("LC_ALL", "C");
    command
}

fn run_git(root: &Utf8Path, args: &[&str]) -> Result<Vec<u8>, GitError> {
    let out = git(root)
        .args(args)
        .output()
        .map_err(|e| GitError::Git(format!("cannot run git: {e}")))?;
    if !out.status.success() {
        return Err(GitError::Git(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(out.stdout)
}

/// Tracked files plus untracked files that are not ignored, sorted.
///
/// # Errors
/// [`GitError`] when git fails or a path is not UTF-8.
pub fn tracked_files(root: &Utf8Path) -> Result<Vec<Utf8PathBuf>, GitError> {
    let out = run_git(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?;
    let mut files = Vec::new();
    for raw in out.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let path = std::str::from_utf8(raw)
            .map_err(|_| GitError::NonUtf8Path(String::from_utf8_lossy(raw).into_owned()))?;
        files.push(Utf8PathBuf::from(path));
    }
    files.sort();
    files.dedup();
    Ok(files)
}

/// The tracked files `git status` lists as differing from `HEAD` or the
/// index, each with its two-letter status, sorted. Untracked files are left
/// out. Read-only: `--no-optional-locks` keeps git from refreshing the
/// index, so asking writes nothing to the repository.
///
/// # Errors
/// [`GitError`] when git fails or a path is not UTF-8.
pub fn tracked_changes(root: &Utf8Path) -> Result<Vec<(String, Utf8PathBuf)>, GitError> {
    let out = run_git(
        root,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=no",
        ],
    )?;
    let utf8 = |raw: &[u8]| {
        std::str::from_utf8(raw)
            .map(str::to_owned)
            .map_err(|_| GitError::NonUtf8Path(String::from_utf8_lossy(raw).into_owned()))
    };
    let mut changes = Vec::new();
    let mut fields = out.split(|b| *b == 0).filter(|s| !s.is_empty());
    while let Some(entry) = fields.next() {
        let (Some(status), Some(path)) = (entry.get(..2), entry.get(3..)) else {
            return Err(GitError::Git(format!(
                "git status printed an entry it does not document: {}",
                String::from_utf8_lossy(entry)
            )));
        };
        let status = utf8(status)?;
        // A rename or copy is followed by the path it came from, which
        // changed too.
        if status.contains(['R', 'C'])
            && let Some(from) = fields.next()
        {
            changes.push((status.clone(), Utf8PathBuf::from(utf8(from)?)));
        }
        changes.push((status, Utf8PathBuf::from(utf8(path)?)));
    }
    changes.sort();
    Ok(changes)
}

/// Check out `rev` detached at `dir`, which must not exist yet.
///
/// # Errors
/// [`GitError`] when git refuses.
pub fn add_worktree(root: &Utf8Path, rev: &str, dir: &Utf8Path) -> Result<(), GitError> {
    run_git(
        root,
        &["worktree", "add", "--detach", "--quiet", dir.as_str(), rev],
    )
    .map(|_| ())
}

/// Remove a worktree made by [`add_worktree`].
///
/// # Errors
/// [`GitError`] when git refuses.
pub fn remove_worktree(root: &Utf8Path, dir: &Utf8Path) -> Result<(), GitError> {
    run_git(root, &["worktree", "remove", "--force", dir.as_str()]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use vibe_check_testkit::TestRepo;

    fn diverged() -> (TestRepo, String) {
        diverged_in(TestRepo::init())
    }

    fn diverged_in(mut repo: TestRepo) -> (TestRepo, String) {
        repo.write("src/lib.rs", "pub fn safe() {}\n");
        repo.write(
            "src/original.rs",
            "pub fn stable_content_for_detection() {}\n",
        );
        let base = repo.commit("chore: base");
        repo.branch("feature");
        repo.write("src/lib.rs", "pub fn changed() {}\n");
        repo.remove("src/original.rs");
        repo.write(
            "src/renamed.rs",
            "pub fn stable_content_for_detection() {}\n",
        );
        repo.commit("feat: change\n\nVibe-Check-Waive: repo.typos (why)");
        (repo, base)
    }

    #[test]
    fn the_change_set_is_against_the_merge_base_and_names_both_sides_of_a_rename() {
        let (mut repo, base) = diverged();
        repo.checkout("master");
        repo.write("unrelated.rs", "x");
        repo.commit("chore: unrelated");
        repo.checkout("feature");

        assert_eq!(merge_base(repo.root(), "master", "feature").unwrap(), base);
        let paths: Vec<String> = changed_paths(repo.root(), "master", "feature")
            .unwrap()
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(paths, ["src/lib.rs", "src/original.rs", "src/renamed.rs"]);
    }

    #[test]
    fn reads_blobs_at_a_revision_and_absent_is_not_an_error() {
        let (repo, base) = diverged();
        assert_eq!(
            blob_at_rev(repo.root(), &base, Utf8Path::new("src/lib.rs"))
                .unwrap()
                .unwrap(),
            b"pub fn safe() {}\n"
        );
        assert!(
            blob_at_rev(repo.root(), &base, Utf8Path::new("src/renamed.rs"))
                .unwrap()
                .is_none()
        );
        assert!(blob_at_rev(repo.root(), &base, &repo.root().join("src/lib.rs")).is_err());
    }

    #[test]
    fn the_head_commit_carries_its_date_and_message() {
        let (repo, _) = diverged();
        let head = commit(repo.root(), "HEAD").unwrap().unwrap();
        assert!(head.message.contains("Vibe-Check-Waive: repo.typos (why)"));
        assert_eq!(head.sha, repo.rev_parse("HEAD"));
        // The fixture's second commit is stamped 2020-01-01T00:02:00Z.
        assert_eq!(head.committer_date.as_second(), 1_577_836_920);
    }

    #[test]
    fn a_sha256_repository_reads_like_a_sha1_one() {
        let (mut repo, base) = diverged_in(TestRepo::init_sha256());
        assert_eq!(base.len(), 64, "the fixture is a SHA-256 repository");
        repo.checkout("master");
        repo.write("unrelated.rs", "x");
        repo.commit("chore: unrelated");
        repo.checkout("feature");

        assert_eq!(
            toplevel(repo.root()).unwrap().canonicalize_utf8().unwrap(),
            repo.root().canonicalize_utf8().unwrap()
        );
        assert_eq!(resolve(repo.root(), "master~1").unwrap(), base);
        assert_eq!(merge_base(repo.root(), "master", "feature").unwrap(), base);
        let paths: Vec<String> = changed_paths(repo.root(), "master", "feature")
            .unwrap()
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(paths, ["src/lib.rs", "src/original.rs", "src/renamed.rs"]);
        assert_eq!(
            blob_at_rev(repo.root(), &base, Utf8Path::new("src/lib.rs"))
                .unwrap()
                .unwrap(),
            b"pub fn safe() {}\n"
        );
        let head = commit(repo.root(), "HEAD").unwrap().unwrap();
        assert_eq!(head.sha, repo.rev_parse("HEAD"));
        assert!(head.message.contains("Vibe-Check-Waive: repo.typos (why)"));
    }

    #[test]
    fn an_empty_repository_has_no_head_commit() {
        let repo = TestRepo::init();
        assert!(commit(repo.root(), "HEAD").unwrap().is_none());
    }

    #[test]
    fn tracked_files_include_untracked_but_not_ignored() {
        let (repo, _) = diverged();
        repo.write(".gitignore", "ignored.txt\n");
        repo.write("ignored.txt", "x");
        repo.write("new.txt", "x");
        let files: Vec<String> = tracked_files(repo.root())
            .unwrap()
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(
            files,
            [".gitignore", "new.txt", "src/lib.rs", "src/renamed.rs"]
        );
    }

    #[test]
    fn tracked_changes_list_modified_and_renamed_files_but_not_untracked_ones() {
        let (repo, _) = diverged();
        assert!(tracked_changes(repo.root()).unwrap().is_empty());
        repo.write("src/lib.rs", "pub fn edited() {}\n");
        repo.write("new.txt", "x");
        repo.git(&["mv", "src/renamed.rs", "src/moved.rs"]);
        let changes: Vec<(String, String)> = tracked_changes(repo.root())
            .unwrap()
            .into_iter()
            .map(|(status, path)| (status, path.into()))
            .collect();
        assert_eq!(
            changes,
            [
                (" M".to_owned(), "src/lib.rs".to_owned()),
                ("R ".to_owned(), "src/moved.rs".to_owned()),
                ("R ".to_owned(), "src/renamed.rs".to_owned()),
            ]
        );
    }

    #[test]
    fn a_worktree_can_be_added_and_removed() {
        let (repo, base) = diverged();
        let dir = tempfile::tempdir().unwrap();
        let at = Utf8Path::from_path(dir.path()).unwrap().join("base");
        add_worktree(repo.root(), &base, &at).unwrap();
        assert!(at.join("src/original.rs").exists());
        remove_worktree(repo.root(), &at).unwrap();
        assert!(!at.exists());
    }
}
