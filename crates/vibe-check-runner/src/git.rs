//! Git: the merge base, what a pull request changed, files at a revision,
//! the head commit, the tracked file list, and throwaway worktrees.
//!
//! Reads go through `karet-vcs`, whose `range_changes` forces rename
//! detection on regardless of `diff.renames`, so a developer's git config
//! cannot change which checks a change touches. `git diff-tree -M` lists the
//! change too and the two lists are joined, because `range_changes` drops or
//! cannot read a path whose type changes to or from a submodule.
//! `gix::Repository` is not `Sync`, so these are blocking functions that open
//! the repository per call; the engine calls them before it fans out, or from
//! a blocking task.
//!
//! The merge base is always computed, never taken from a webhook payload: the
//! base tip an event reports drifts as the base branch moves.

use std::collections::BTreeSet;
use std::process::Command;

use camino::{Utf8Path, Utf8PathBuf};
use jiff::Timestamp;
use vibe_check_core::trigger::ChangedPaths;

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

/// The repository's default branch, as far as this clone can tell.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DefaultBranch {
    /// Its short name, without the remote.
    pub name: String,
    /// Whether `origin/HEAD` records it, rather than it being a guess.
    pub recorded: bool,
}

/// The default branch: what `origin/HEAD` points at, else a checked-out `main`
/// or `master`, else the base branch a run without `--base` compares against,
/// else the checked-out branch. `None` when none of them names one.
///
/// The base branch alone would not do: it is never the checked-out branch, so
/// on `main` it can be another long-lived branch.
///
/// # Errors
/// [`GitError`] when the repository cannot be read.
pub fn default_branch(root: &Utf8Path) -> Result<Option<DefaultBranch>, GitError> {
    // Prints nothing and succeeds when there is no such ref.
    let args = [
        "for-each-ref",
        "--format=%(symref)",
        "refs/remotes/origin/HEAD",
    ];
    let out = run_git(root, &args)?;
    let target = std::str::from_utf8(&out)
        .map_err(|_| GitError::Git("the branch origin/HEAD names is not UTF-8".to_owned()))?;
    if let Some(name) = target.trim_end().strip_prefix("refs/remotes/origin/") {
        return Ok(Some(DefaultBranch {
            name: name.to_owned(),
            recorded: true,
        }));
    }
    let repo = open(root)?;
    let current = repo
        .current_branch()
        .map_err(|e| GitError::Git(format!("reading the checked-out branch: {e}")))?;
    let name = match current {
        Some(name) if matches!(name.as_str(), "main" | "master") => Some(name),
        current => repo
            .default_base_branch()
            .map(|base| base.strip_prefix("origin/").unwrap_or(&base).to_owned())
            .or(current),
    };
    Ok(name.map(|name| DefaultBranch {
        name,
        recorded: false,
    }))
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
/// The listing is what `range_changes` lists together with what git lists,
/// because `range_changes` mishandles gitlinks both ways. It drops every
/// modification whose new mode is a gitlink, so a file turned into a
/// submodule at the same path, or a submodule that now records another
/// commit, is missing from its list; git lists both. And a pull request that
/// turns a submodule into a file or symlink makes `range_changes` read the
/// commit the gitlink records, which lives in the submodule's repository and
/// not in this one, so it fails where git, which never reads a gitlink's
/// commit, does not; then git's list is the listing. A git failure is always
/// an error, and when both fail the error names both.
///
/// The submodules among them come from git's list, which drops none and names
/// one the change removed.
///
/// # Errors
/// [`GitError`] on an unresolvable revision or a non-UTF-8 path.
pub fn changed_paths(root: &Utf8Path, base: &str, head: &str) -> Result<ChangedPaths, GitError> {
    let changes = match open(root)?.range_changes(base, head, true) {
        Ok(changes) => changes,
        Err(e) => {
            return listed_by_git(root, base, head).map_err(|fallback| {
                GitError::Git(format!(
                    "reading changes {base}...{head}: {e}; listing them with git: {fallback}"
                ))
            });
        }
    };
    let mut changed = listed_by_git(root, base, head)?;
    for change in changes {
        changed.paths.insert(to_utf8(change.path)?);
        if let Some(old) = change.old_path {
            changed.paths.insert(to_utf8(old)?);
        }
    }
    Ok(changed)
}

/// [`changed_paths`] as `git diff-tree` lists it, between the merge base and
/// the head, both resolved to hashes first so neither reaches git as an
/// option.
///
/// `-M` forces rename detection as `range_changes` does, whatever
/// `diff.renames` says; `--ignore-submodules=none` lists a submodule whatever
/// `submodule.<name>.ignore` says; `--no-ext-diff` and `--no-textconv` keep
/// any diff driver the repository configures from running, and
/// [`offline_git`] keeps git offline and hookless.
fn listed_by_git(root: &Utf8Path, base: &str, head: &str) -> Result<ChangedPaths, GitError> {
    let head = resolve(root, head)?;
    let base = merge_base(root, base, &head)?;
    let out = offline_git(
        root,
        &[
            "diff-tree",
            "-r",
            "-z",
            "-M",
            "--raw",
            "--ignore-submodules=none",
            "--no-ext-diff",
            "--no-textconv",
            &base,
            &head,
        ],
    )?;
    parse_raw_diff(&out)
}

/// Parse git's `--raw -z` diff: each entry is a field
/// `:<old mode> <new mode> <old object> <new object> <status>` and its path,
/// or for a rename or copy (`R`/`C` and a score) its two paths, old first. A
/// path is a submodule where the mode on either side of it is 160000.
/// An entry git does not document, or a path that is not UTF-8, is an error.
fn parse_raw_diff(out: &[u8]) -> Result<ChangedPaths, GitError> {
    let undocumented = |field: &[u8]| {
        GitError::Git(format!(
            "git diff printed an entry it does not document: {}",
            String::from_utf8_lossy(field)
        ))
    };
    let path = |raw: &[u8]| {
        if raw.is_empty() {
            return Err(undocumented(raw));
        }
        std::str::from_utf8(raw)
            .map(Utf8PathBuf::from)
            .map_err(|_| GitError::NonUtf8Path(String::from_utf8_lossy(raw).into_owned()))
    };
    let Some(body) = out.strip_suffix(b"\0") else {
        return if out.is_empty() {
            Ok(ChangedPaths::default())
        } else {
            Err(undocumented(out))
        };
    };
    let mode = |raw: &[u8]| raw.len() == 6 && raw.iter().all(u8::is_ascii_digit);
    let mut changed = ChangedPaths::default();
    let mut fields = body.split(|b| *b == 0);
    while let Some(entry) = fields.next() {
        let parts: Vec<&[u8]> = entry.split(|b| *b == b' ').collect();
        let [old, new, _, _, status] = parts[..] else {
            return Err(undocumented(entry));
        };
        let old = old.strip_prefix(b":").ok_or_else(|| undocumented(entry))?;
        if !mode(old) || !mode(new) {
            return Err(undocumented(entry));
        }
        // The modes each path of the entry had.
        let modes: &[&[&[u8]]] = match status {
            [b'R' | b'C', score @ ..] if score.iter().all(u8::is_ascii_digit) => &[&[old], &[new]],
            [b'A' | b'D' | b'M' | b'T' | b'U' | b'X'] => &[&[old, new]],
            _ => return Err(undocumented(entry)),
        };
        for modes in modes {
            let path = path(fields.next().ok_or_else(|| undocumented(entry))?)?;
            if modes.contains(&&b"160000"[..]) {
                changed.directories.insert(path.clone());
            }
            changed.paths.insert(path);
        }
    }
    Ok(changed)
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

/// A commit's message as libgit2, and so convco, reads it.
#[derive(Clone, Debug)]
pub struct RawMessage {
    /// Full hash.
    pub sha: String,
    /// The value of the commit's `encoding` header, when it has one.
    pub encoding: Option<Vec<u8>>,
    /// The bytes after the header's blank line, leading newlines removed as
    /// `git_commit_message` removes them, never re-encoded.
    pub message: Vec<u8>,
}

/// Each commit in `base..head`, read as a raw object. `git log` is not used:
/// it re-encodes a message that declares an `encoding`, and keeps leading
/// newlines libgit2 drops, so it can disagree with convco about the message.
/// Replace refs are ignored, as libgit2 ignores them.
///
/// # Errors
/// [`GitError`] when git fails or prints something that is not a commit.
pub fn raw_commit_messages(
    root: &Utf8Path,
    base: &str,
    head: &str,
) -> Result<Vec<RawMessage>, GitError> {
    let range = format!("{base}..{head}");
    let listed = raw_git(root, &["rev-list", &range, "--"], &[])?;
    let batch = raw_git(root, &["cat-file", "--batch"], &listed)?;
    let bad = || GitError::Git("git cat-file printed something that is not a commit".to_owned());
    let mut rest = batch.as_slice();
    let mut commits = Vec::new();
    while !rest.is_empty() {
        let eol = rest.iter().position(|b| *b == b'\n').ok_or_else(bad)?;
        let header = String::from_utf8_lossy(&rest[..eol]).into_owned();
        let mut fields = header.split(' ');
        let (Some(sha), Some("commit"), Some(size), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err(GitError::Git(format!(
                "git cat-file: `{header}` is not a commit"
            )));
        };
        let size: usize = size.parse().map_err(|_| bad())?;
        let body = rest.get(eol + 1..eol + 1 + size).ok_or_else(bad)?;
        rest = rest.get(eol + 2 + size..).ok_or_else(bad)?;
        let (headers, message) = match body.windows(2).position(|w| w == b"\n\n") {
            Some(at) => (&body[..at], &body[at + 2..]),
            None => (body, &[][..]),
        };
        let start = message
            .iter()
            .position(|b| *b != b'\n')
            .unwrap_or(message.len());
        commits.push(RawMessage {
            sha: sha.to_owned(),
            encoding: headers
                .split(|b| *b == b'\n')
                .find_map(|line| line.strip_prefix(b"encoding ".as_slice()))
                .map(<[u8]>::to_vec),
            message: message[start..].to_vec(),
        });
    }
    Ok(commits)
}

/// `git` with `input` on stdin and replace refs ignored; its stdout.
fn raw_git(root: &Utf8Path, args: &[&str], input: &[u8]) -> Result<Vec<u8>, GitError> {
    feed(git(root), args, input)
}

/// [`raw_git`] through `command`, a [`git`] that may carry more environment.
fn feed(mut command: Command, args: &[&str], input: &[u8]) -> Result<Vec<u8>, GitError> {
    use std::io::Write as _;
    use std::process::Stdio;
    let mut child = command
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| GitError::Git(format!("cannot run git: {e}")))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| GitError::Git("git has no stdin".to_owned()))?;
    let input = input.to_vec();
    // A thread, so a long input cannot deadlock against a full stdout pipe.
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let out = child
        .wait_with_output()
        .map_err(|e| GitError::Git(format!("cannot run git: {e}")))?;
    let written = writer
        .join()
        .map_err(|_| GitError::Git("writing to git panicked".to_owned()))?;
    if !out.status.success() {
        return Err(GitError::Git(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    written.map_err(|e| GitError::Git(format!("cannot write to git: {e}")))?;
    Ok(out.stdout)
}

/// Whether a merge is in progress in the checkout at `root`: the commit being
/// made will be a merge commit.
///
/// # Errors
/// [`GitError`] when it cannot be told.
pub fn merging(root: &Utf8Path) -> Result<bool, GitError> {
    // Asked of git, since a linked worktree keeps its own.
    let out = run_git(root, &["rev-parse", "--git-path", "MERGE_HEAD"])?;
    let path = std::str::from_utf8(&out)
        .map_err(|_| GitError::NonUtf8Path(String::from_utf8_lossy(&out).into_owned()))?;
    let path = root.join(path.trim_end_matches(['\r', '\n']));
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(GitError::Git(format!("cannot read {path}: {e}"))),
    }
}

/// How git's scissors line ends, after the comment character. `git commit
/// --verbose` writes the diff below it.
const SCISSORS: &[u8] = b" ------------------------ >8 ------------------------";

/// The commit message git makes of the contents of its message file: without
/// the scissors line and what follows, comment lines (by the repository's
/// `core.commentChar`) and surplus blank lines.
///
/// # Errors
/// [`GitError`] when git fails.
pub fn strip_message(root: &Utf8Path, message: &[u8]) -> Result<Vec<u8>, GitError> {
    let mut kept = Vec::with_capacity(message.len());
    for line in message.split_inclusive(|b| *b == b'\n') {
        let comment = line.trim_ascii_end().strip_suffix(SCISSORS);
        if comment.is_some_and(|c| !c.is_empty() && !c.contains(&b' ')) {
            break;
        }
        kept.extend_from_slice(line);
    }
    raw_git(root, &["stripspace", "--strip-comments"], &kept)
}

/// Tracked files plus untracked files that are not ignored, sorted.
///
/// # Errors
/// [`GitError`] when git fails or a path is not UTF-8.
pub fn tracked_files(root: &Utf8Path) -> Result<Vec<Utf8PathBuf>, GitError> {
    ls_files(root, &["--cached", "--others", "--exclude-standard"])
}

/// Untracked files that are not ignored, sorted. Read-only, like
/// [`tracked_changes`].
///
/// # Errors
/// [`GitError`] when git fails or a path is not UTF-8.
pub fn untracked_files(root: &Utf8Path) -> Result<Vec<Utf8PathBuf>, GitError> {
    ls_files(root, &["--others", "--exclude-standard"])
}

/// [`untracked_files`] of `root` and of every submodule checked out in it,
/// recursively, each path relative to `root`: git lists nothing inside a
/// submodule from outside it.
///
/// # Errors
/// [`GitError`] when git fails or a path is not UTF-8.
pub fn untracked_files_and_in_submodules(root: &Utf8Path) -> Result<Vec<Utf8PathBuf>, GitError> {
    let mut files = untracked_files(root)?;
    for (path, checkout) in checked_out_submodules(root)? {
        let inside = untracked_files_and_in_submodules(&checkout)?;
        files.extend(inside.into_iter().map(|file| path.join(file)));
    }
    files.sort();
    files.dedup();
    Ok(files)
}

/// The diff of the Rust files under `dir` between the commit `base` and the
/// files on disk, with each path relative to `dir`: what is committed,
/// staged, edited, or new and not ignored. Empty where none differs.
///
/// Every option that a repository's or a user's git configuration, or an
/// attribute, could use to change the format is given, so that another program
/// can read it; without `--text`, a `*.rs binary` attribute would leave out
/// what changed.
///
/// # Errors
/// [`GitError`] when git fails or a path is not UTF-8.
pub fn rust_diff(dir: &Utf8Path, base: &str) -> Result<Vec<u8>, GitError> {
    const FORMAT: &[&str] = &[
        "--no-optional-locks",
        "-c",
        "core.quotePath=false",
        "-c",
        "diff.suppressBlankEmpty=false",
        "diff",
        "--patch",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--text",
        "--unified=3",
        "--src-prefix=a/",
        "--dst-prefix=b/",
    ];
    let changed = ["-M", "--ignore-submodules=all", "--relative", base, "--"];
    let mut diff = run_git(dir, &[FORMAT, &changed, &["*.rs"]].concat())?;
    // Git's diff leaves out a file it does not track, but the check is run on
    // it, and its result is served from the cache once it is committed.
    for file in ls_files(dir, &["--others", "--exclude-standard", "--", "*.rs"])? {
        let new = ["--no-index", "--", "/dev/null", file.as_str()];
        let out = git(dir)
            .args([FORMAT, &new].concat())
            .output()
            .map_err(|e| GitError::Git(format!("cannot run git: {e}")))?;
        // It exits 1 where the two differ, as they do unless reading failed.
        if out.status.code() != Some(1) {
            return Err(GitError::Git(format!(
                "git diff of the untracked {file} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        diff.extend(out.stdout);
    }
    Ok(diff)
}

/// The submodules checked out in `root`: each path with where it is. One whose
/// `.git` is no repository is an error: git run there would answer for the
/// repository around it.
fn checked_out_submodules(root: &Utf8Path) -> Result<Vec<(Utf8PathBuf, Utf8PathBuf)>, GitError> {
    let mut found = Vec::new();
    for (path, _) in gitlinks(root)? {
        let checkout = root.join(&path);
        // Not through a link, and not where nobody checked it out.
        let is_dir = checkout.symlink_metadata().is_ok_and(|meta| meta.is_dir());
        if is_dir && checkout.join(".git").symlink_metadata().is_ok() {
            // Prints an empty line at the root of a checkout.
            if offline_git(&checkout, &["rev-parse", "--show-cdup"])? != b"\n" {
                return Err(GitError::Git(format!(
                    "{checkout} is not the root of a git checkout"
                )));
            }
            found.push((path, checkout));
        }
    }
    Ok(found)
}

/// The commit checked out at `dir`, which must be the root of a checkout of
/// its own. Git looks for a repository in the directories above when `dir`
/// holds none it can use, and would answer for the one around a broken
/// submodule.
///
/// # Errors
/// [`GitError`] when `dir` is not such a root, or has no commit to name.
pub fn checked_out_commit(dir: &Utf8Path) -> Result<String, GitError> {
    // `--show-cdup` prints an empty line at the root of a checkout, and the
    // way up to it anywhere below.
    let out = offline_git(dir, &["rev-parse", "--show-cdup", "HEAD^{commit}"])?;
    std::str::from_utf8(&out)
        .ok()
        .and_then(|out| out.strip_prefix('\n')?.strip_suffix('\n'))
        .filter(|sha| !sha.is_empty() && sha.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_owned)
        .ok_or_else(|| GitError::Git(format!("{dir} is not the root of a git checkout")))
}

fn ls_files(root: &Utf8Path, which: &[&str]) -> Result<Vec<Utf8PathBuf>, GitError> {
    let mut args = vec!["--no-optional-locks", "ls-files", "-z"];
    args.extend_from_slice(which);
    let out = run_git(root, &args)?;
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
/// A submodule is listed when it has another commit checked out than the one
/// recorded, or when a tracked file in it, or in a submodule of its own,
/// changed. An untracked file in it does not count. No setting, such as an
/// `ignore = all` in `.gitmodules`, hides one or adds one.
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
            // Lists a submodule for its commit only, whatever the settings
            // say. What changed inside is asked below, since git asks a
            // submodule under the settings it has for its own submodules.
            "--ignore-submodules=dirty",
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
    for (path, checkout) in checked_out_submodules(root)? {
        let listed = changes.iter().any(|(_, changed)| *changed == path);
        if !listed && !tracked_changes(&checkout)?.is_empty() {
            changes.push((" M".to_owned(), path));
        }
    }
    changes.sort();
    Ok(changes)
}

/// Every path that differs between `HEAD`, the index and the working tree,
/// both sides of a rename and untracked files that are not ignored included:
/// what a commit made now could hold. An uncommitted change git would leave
/// out of that commit is listed too, since the checks read the working tree.
/// So any change in a submodule, an untracked file included, lists the
/// submodule's path, whatever `submodule.<name>.ignore` says. A path that is
/// a submodule in `HEAD` or in the index is listed as one, so one the change
/// removed is too.
///
/// # Errors
/// [`GitError`] when git fails or a path is not UTF-8.
pub fn uncommitted_paths(root: &Utf8Path) -> Result<ChangedPaths, GitError> {
    let tracked = tracked_changes(root)?.into_iter().map(|(_, path)| path);
    let mut paths: BTreeSet<_> = tracked.chain(untracked_files(root)?).collect();
    for (path, checkout) in checked_out_submodules(root)? {
        if !paths.contains(&path) && !untracked_files_and_in_submodules(&checkout)?.is_empty() {
            paths.insert(path);
        }
    }
    // Before the first commit too, where there is no `HEAD` to list.
    let staged = offline_git(
        root,
        &[
            "--no-optional-locks",
            "diff",
            "--cached",
            "--raw",
            "-z",
            "--no-color",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
        ],
    )?;
    let mut directories = parse_raw_diff(&staged)?.directories;
    directories.extend(gitlinks(root)?.into_iter().map(|(path, _)| path));
    directories.retain(|path| paths.contains(path));
    Ok(ChangedPaths { paths, directories })
}

/// Put `paths` back to what `commit` records, in the index and the working
/// tree, skipping each path that git could only write by losing something: one
/// `commit` does not record as a file (git would have nothing to write), a
/// submodule, and one where a directory now stands, or a file where a
/// directory above it was (git would remove either to write the path). The
/// caller reads the tree again to learn which paths came back.
///
/// Only for paths known to have matched `commit` before something changed
/// them; anything uncommitted at a path is overwritten. A link at a path or
/// above it is replaced, never written through. `--overlay` keeps git from
/// deleting a file, no hook runs, and nothing is fetched.
///
/// Where git cannot write the index, only the working tree is put back. `git
/// commit -a` holds the index lock while its pre-commit hook runs, and a file
/// left rewritten there would be swept into the next such commit. A path that
/// was staged as well then still differs from `commit`, which the caller sees.
///
/// # Errors
/// [`GitError`] when git fails or a path in `commit` is not UTF-8.
pub fn restore(root: &Utf8Path, commit: &str, paths: &[Utf8PathBuf]) -> Result<(), GitError> {
    if paths.is_empty() {
        return Ok(());
    }
    let recorded = files_at(root, commit)?;
    let mut list = Vec::new();
    for path in paths {
        if recorded.contains(path) && !in_the_way(root, path) {
            list.extend_from_slice(path.as_str().as_bytes());
            list.push(0);
        }
    }
    // An empty list would name no path, which git may read as an error.
    if list.is_empty() {
        return Ok(());
    }
    let Err(both) = raw_git(
        root,
        &restore_args(commit, &["--staged", "--worktree"]),
        &list,
    ) else {
        return Ok(());
    };
    restore_worktree(root, commit, &list)
        .map_err(|e| GitError::Git(format!("{both}; without the index: {e}")))
}

/// `git restore` of the paths on stdin from `commit`, into `targets`.
fn restore_args<'a>(commit: &'a str, targets: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec![
        "--literal-pathspecs",
        "-c",
        "protocol.allow=never",
        "-c",
        "core.hooksPath=/dev/null",
        "restore",
        "--source",
        commit,
    ];
    args.extend_from_slice(targets);
    args.extend_from_slice(&[
        "--overlay",
        "--no-recurse-submodules",
        "--pathspec-from-file=-",
        "--pathspec-file-nul",
    ]);
    args
}

/// [`restore`] for the working tree alone. Git locks the index even for
/// that, so it is given a throwaway index read from `commit`. Not a copy of
/// the real one: git trusts an entry older than its index file, and a copy is
/// newer, so a rewrite of the same size within the same second would be taken
/// for the committed file and skipped.
fn restore_worktree(root: &Utf8Path, commit: &str, list: &[u8]) -> Result<(), GitError> {
    let dir = tempfile::tempdir()
        .map_err(|e| GitError::Git(format!("no temporary directory for an index: {e}")))?;
    let index = dir.path().join("index");
    let with_index = || {
        let mut command = git(root);
        command.env("GIT_INDEX_FILE", &index);
        command
    };
    feed(with_index(), &["read-tree", commit], &[])?;
    feed(with_index(), &restore_args(commit, &["--worktree"]), list).map(|_| ())
}

/// The files and links `commit` records, submodules left out.
fn files_at(root: &Utf8Path, commit: &str) -> Result<BTreeSet<Utf8PathBuf>, GitError> {
    let out = run_git(root, &["ls-tree", "-r", "-z", "--full-tree", commit])?;
    let mut files = BTreeSet::new();
    for raw in out.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let entry = std::str::from_utf8(raw)
            .map_err(|_| GitError::NonUtf8Path(String::from_utf8_lossy(raw).into_owned()))?;
        // `<mode> <type> <object>\t<path>`; a submodule's type is `commit`.
        let Some((meta, path)) = entry.split_once('\t') else {
            return Err(GitError::Git(format!(
                "git ls-tree printed an entry it does not document: {entry}"
            )));
        };
        if meta.split(' ').nth(1) == Some("blob") {
            files.insert(Utf8PathBuf::from(path));
        }
    }
    Ok(files)
}

/// Whether writing the file `path` would make git remove something that is
/// not a link: a directory at the path, or a file at a directory above it.
fn in_the_way(root: &Utf8Path, path: &Utf8Path) -> bool {
    let at = |p: &Utf8Path| root.join(p).symlink_metadata().ok();
    at(path).is_some_and(|meta| meta.is_dir())
        || path
            .ancestors()
            .skip(1)
            .filter(|dir| !dir.as_str().is_empty())
            .any(|dir| at(dir).is_some_and(|meta| !meta.is_dir() && !meta.is_symlink()))
}

/// Check out `rev` detached at `dir`, which must not exist yet, with every
/// submodule `root` has checked out populated at the commit `rev` records
/// for it, offline and from the objects `root` already holds. On a failure
/// nothing is left behind.
///
/// # Errors
/// [`GitError`] when git refuses, or a submodule cannot be checked out at
/// the commit `rev` records from the objects `root` already holds.
pub fn add_worktree(root: &Utf8Path, rev: &str, dir: &Utf8Path) -> Result<(), GitError> {
    run_git(
        root,
        &["worktree", "add", "--detach", "--quiet", dir.as_str(), rev],
    )?;
    if let Err(e) = add_submodule_worktrees(root, dir) {
        let _ = remove_worktree(root, dir);
        return Err(e);
    }
    Ok(())
}

/// Remove a worktree made by [`add_worktree`], its submodule checkouts first.
///
/// # Errors
/// [`GitError`] when git refuses.
pub fn remove_worktree(root: &Utf8Path, dir: &Utf8Path) -> Result<(), GitError> {
    // Removing the outer worktree alone deletes the submodule checkouts'
    // files but leaves each one registered, as a stale worktree, in the
    // head's `.git/modules`; the next run's checkout at that path would
    // then be refused.
    let nested = remove_submodule_worktrees(dir);
    run_git(root, &["worktree", "remove", "--force", dir.as_str()])?;
    nested
}

/// A git command against a submodule's repository: offline, hookless, and
/// unable to fetch a missing object.
///
/// A baseline must not reach the network where the head did not, and the
/// URLs a pull request's `.gitmodules` names are untrusted, so nothing here
/// reads `.gitmodules`, runs a `submodule.<name>.update` command, or fetches:
/// `protocol.allow=never` refuses every transport, and `GIT_NO_LAZY_FETCH`
/// stops a partial clone from fetching an object on demand. Hooks are off so
/// a checkout runs no `post-checkout` from the submodule's repository.
fn offline_git(dir: &Utf8Path, args: &[&str]) -> Result<Vec<u8>, GitError> {
    let out = git(dir)
        .args([
            "-c",
            "protocol.allow=never",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .env("GIT_NO_LAZY_FETCH", "1")
        .output()
        .map_err(|e| GitError::Git(format!("cannot run git: {e}")))?;
    if !out.status.success() {
        return Err(GitError::Git(format!(
            "git {} in {dir} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(out.stdout)
}

/// The submodules `tree`'s index records: each path with the commit
/// recorded for it.
fn gitlinks(tree: &Utf8Path) -> Result<Vec<(Utf8PathBuf, String)>, GitError> {
    let out = run_git(tree, &["ls-files", "--stage", "-z"])?;
    let mut links = Vec::new();
    for raw in out.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let entry = std::str::from_utf8(raw)
            .map_err(|_| GitError::NonUtf8Path(String::from_utf8_lossy(raw).into_owned()))?;
        // `<mode> <object> <stage>\t<path>`; a submodule's mode is 160000.
        let Some((meta, path)) = entry.split_once('\t') else {
            return Err(GitError::Git(format!(
                "git ls-files printed an entry it does not document: {entry}"
            )));
        };
        let mut fields = meta.split(' ');
        if fields.next() != Some("160000") {
            continue;
        }
        let Some(commit) = fields.next() else {
            return Err(GitError::Git(format!(
                "git ls-files printed an entry it does not document: {entry}"
            )));
        };
        links.push((Utf8PathBuf::from(path), commit.to_owned()));
    }
    Ok(links)
}

/// Populate, in the fresh checkout `tree`, each submodule `head` has checked
/// out, at the commit `tree` records for it, recursively.
///
/// Each is a linked worktree of the repository behind the head's own
/// checkout of that submodule (`.git/modules/<name>`), so it is made from
/// objects already on disk: nothing is cloned, and the commit must already
/// be there. A submodule the head never checked out stays empty, as it is in
/// the head. A recorded commit the head's submodule repository lacks is an
/// error, never an empty directory and never a fetch.
fn add_submodule_worktrees(head: &Utf8Path, tree: &Utf8Path) -> Result<(), GitError> {
    for (path, commit) in gitlinks(tree)? {
        let Some(source) = submodule_source(head, &path)? else {
            continue;
        };
        let target = tree.join(&path);
        offline_git(
            &source,
            &["cat-file", "-e", &format!("{commit}^{{commit}}")],
        )
        .map_err(|_| {
            GitError::Git(format!(
                "submodule {path}: the merge base records commit {commit}, which the \
                     head's checkout of it does not hold, and it is not fetched"
            ))
        })?;
        offline_git(
            &source,
            &[
                "worktree",
                "add",
                "--detach",
                "--quiet",
                target.as_str(),
                &commit,
            ],
        )
        .map_err(|e| GitError::Git(format!("submodule {path}: {e}")))?;
        add_submodule_worktrees(&source, &target)?;
    }
    Ok(())
}

/// The head's checkout of the submodule at `path`, when the head has one
/// that git may run in; `None` when the head never checked it out.
///
/// The head's tree is the pull request's, so it is untrusted: a pull request
/// can replace a submodule path the merge base records with a symlink to any
/// repository on the machine, and git run there would read from, and
/// register a worktree in, that repository. So no component of `path` below
/// `head` may be a symlink, the path must resolve inside `head`, and its
/// `.git` must be a file whose `gitdir:` resolves under the head's own
/// `modules` directory, where git keeps the repositories of the submodules
/// it checked out. Anything else is an error, never a skip: skipping would
/// leave the merge base without the submodule and every finding new.
fn submodule_source(head: &Utf8Path, path: &Utf8Path) -> Result<Option<Utf8PathBuf>, GitError> {
    let refuse = |why: String| GitError::Git(format!("submodule {path}: {why}"));
    let io = |at: &Utf8Path, e: std::io::Error| refuse(format!("cannot read {at}: {e}"));
    let mut source = head.to_owned();
    for part in path.components() {
        if !matches!(part, camino::Utf8Component::Normal(_)) {
            return Err(refuse(
                "the recorded path is not a plain relative path".into(),
            ));
        }
        source.push(part);
        match source.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io(&source, e)),
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(refuse(format!(
                    "{source} is a symbolic link in the head's checkout, and git is not run \
                     through it"
                )));
            }
            Ok(meta) if !meta.is_dir() => return Ok(None),
            Ok(_) => {}
        }
    }
    let dot_git = source.join(".git");
    let meta = match dot_git.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io(&dot_git, e)),
        Ok(meta) => meta,
    };
    if !meta.is_file() {
        return Err(refuse(format!(
            "{dot_git} is not a gitfile; run `git submodule absorbgitdirs` so the head's \
             repository holds the submodule's"
        )));
    }
    let real_head = head.canonicalize_utf8().map_err(|e| io(head, e))?;
    let real_source = source.canonicalize_utf8().map_err(|e| io(&source, e))?;
    if !real_source.starts_with(&real_head) {
        return Err(refuse(format!(
            "{source} resolves outside the head's checkout"
        )));
    }
    let text = std::fs::read_to_string(&dot_git).map_err(|e| io(&dot_git, e))?;
    let Some(gitdir) = text.strip_prefix("gitdir: ").map(str::trim_end) else {
        return Err(refuse(format!("{dot_git} does not name a gitdir")));
    };
    let gitdir = source
        .join(gitdir)
        .canonicalize_utf8()
        .map_err(|e| refuse(format!("the gitdir {dot_git} names cannot be read: {e}")))?;
    // A linked worktree keeps its submodules' repositories under its own git
    // dir, a main checkout under the common one; for a main checkout the two
    // are the same.
    let dirs = run_git(
        head,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-dir",
            "--git-common-dir",
        ],
    )?;
    let dirs = std::str::from_utf8(&dirs)
        .map_err(|_| GitError::NonUtf8Path(String::from_utf8_lossy(&dirs).into()))?;
    let mut allowed = Vec::new();
    for dir in dirs.lines().map(Utf8Path::new) {
        let real = dir.canonicalize_utf8().map_err(|e| io(dir, e))?;
        allowed.push(real.join("modules"));
    }
    if !allowed.iter().any(|modules| gitdir.starts_with(modules)) {
        return Err(refuse(format!(
            "its gitdir {gitdir} is outside the head's git directory"
        )));
    }
    Ok(Some(source))
}

/// Remove the submodule checkouts [`add_submodule_worktrees`] made in
/// `tree`, deepest first, each from the repository it was added to. Every
/// one is attempted; the first failure is returned.
fn remove_submodule_worktrees(tree: &Utf8Path) -> Result<(), GitError> {
    let mut result = Ok(());
    for (path, _) in gitlinks(tree)? {
        let sub = tree.join(&path);
        // A linked worktree's `.git` is a file; an unpopulated submodule
        // has none.
        if !sub.join(".git").is_file() {
            continue;
        }
        let removed = remove_submodule_worktrees(&sub).and_then(|()| {
            let common = offline_git(
                &sub,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )?;
            let common = std::str::from_utf8(&common)
                .map_err(|_| GitError::NonUtf8Path(String::from_utf8_lossy(&common).into()))?
                .trim()
                .to_owned();
            offline_git(
                Utf8Path::new(&common),
                &["worktree", "remove", "--force", sub.as_str()],
            )
            .map(|_| ())
        });
        if result.is_ok() {
            result = removed;
        }
    }
    result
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
            .paths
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
            .paths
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
    fn no_setting_hides_a_change_in_a_submodule_or_adds_one() {
        let mut inner = TestRepo::init();
        inner.write("deep.txt", "committed\n");
        inner.commit("chore: inner");
        let mut lib = TestRepo::init();
        lib.write("lib.txt", "committed\n");
        lib.add_submodule("inner", &inner);
        lib.commit("chore: lib");
        let mut repo = TestRepo::init();
        repo.add_submodule("sub", &lib);
        repo.git(&[
            "-C",
            "sub",
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "--quiet",
            "--init",
        ]);
        repo.commit("chore: a submodule");
        let sub = [Utf8PathBuf::from("sub")];
        let tracked = || -> Vec<Utf8PathBuf> {
            let changes = tracked_changes(repo.root()).unwrap();
            changes.into_iter().map(|(_, path)| path).collect()
        };
        let uncommitted = || Vec::from_iter(uncommitted_paths(repo.root()).unwrap().paths);

        for ignore in ["all", "dirty", "untracked", "none"] {
            repo.git(&["config", "submodule.sub.ignore", ignore]);
            repo.git(&["-C", "sub", "config", "submodule.inner.ignore", ignore]);
            assert!(tracked().is_empty(), "{ignore}");
            assert!(uncommitted().is_empty(), "{ignore}");

            for file in ["sub/lib.txt", "sub/inner/deep.txt"] {
                repo.write(file, "changed\n");
                assert_eq!(tracked(), sub, "{ignore}: {file}");
                assert_eq!(uncommitted(), sub, "{ignore}: {file}");
                repo.write(file, "committed\n");
            }
            for file in ["sub/new", "sub/inner/new"] {
                repo.write(file, "x");
                assert!(tracked().is_empty(), "{ignore}: {file}");
                assert_eq!(uncommitted(), sub, "{ignore}: {file}");
                repo.remove(file);
            }
        }

        // Another commit checked out, over the same files, then staged.
        repo.git(&["config", "submodule.sub.ignore", "all"]);
        repo.git(&[
            "-C",
            "sub",
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--quiet",
            "--no-gpg-sign",
            "--allow-empty",
            "--message=chore: empty",
        ]);
        assert_eq!(tracked(), sub);
        repo.git(&["add", "--force", "sub"]);
        assert_eq!(tracked(), sub);
    }

    #[test]
    fn a_submodule_whose_repository_is_broken_has_no_known_changes() {
        let (repo, _lib, _) = with_submodule();
        let dot_git = repo.root().join("vendor/lib/.git");
        std::fs::write(&dot_git, "gitdir: gone\n").unwrap();
        assert!(tracked_changes(repo.root()).is_err());
        assert!(uncommitted_paths(repo.root()).is_err());
        // Git ignores this one and looks further up.
        std::fs::remove_file(&dot_git).unwrap();
        std::fs::create_dir(&dot_git).unwrap();
        let why = tracked_changes(repo.root()).unwrap_err().to_string();
        assert!(why.contains("not the root"), "{why}");
    }

    #[test]
    fn restore_writes_only_the_named_files_the_commit_records() {
        let mut repo = TestRepo::init();
        for path in ["a.txt", "*.txt", "b.txt", "dir/c.txt", "file"] {
            repo.write(path, "committed\n");
        }
        let head = repo.commit("chore: base");
        for path in ["a.txt", "*.txt", "b.txt"] {
            repo.write(path, "changed\n");
        }
        repo.write("new.txt", "mine\n");
        repo.git(&["add", "--all"]);
        // A directory now stands where `file` was, and a file where `dir` was.
        repo.remove("file");
        repo.write("file/kept", "mine\n");
        std::fs::remove_dir_all(repo.root().join("dir")).unwrap();
        repo.write("dir", "mine\n");

        let paths: Vec<Utf8PathBuf> = ["*.txt", "dir/c.txt", "file", "new.txt"]
            .iter()
            .map(Utf8PathBuf::from)
            .collect();
        restore(repo.root(), &head, &paths).unwrap();
        let read = |path: &str| std::fs::read_to_string(repo.root().join(path)).unwrap();
        // `*.txt` is a file name, not a pattern.
        assert_eq!(read("*.txt"), "committed\n");
        assert_eq!(read("a.txt"), "changed\n");
        assert_eq!(read("b.txt"), "changed\n");
        // Nothing is removed to make room, nor for being absent from the commit.
        assert_eq!(read("file/kept"), "mine\n");
        assert_eq!(read("dir"), "mine\n");
        assert_eq!(read("new.txt"), "mine\n");
    }

    #[test]
    fn restore_puts_the_working_tree_back_while_the_index_is_locked() {
        let mut repo = TestRepo::init();
        for path in ["changed", "deleted", "staged"] {
            repo.write(path, "committed\n");
        }
        let head = repo.commit("chore: base");
        // As long as the committed content, and written within the same second.
        repo.write("changed", "half-write");
        repo.remove("deleted");
        repo.write("staged", "output\n");
        repo.git(&["add", "staged"]);
        // As `git commit -a` holds it while the pre-commit hook runs.
        let lock = repo.root().join(".git/index.lock");
        std::fs::write(&lock, "held").unwrap();

        let paths = ["changed", "deleted", "staged"].map(Utf8PathBuf::from);
        restore(repo.root(), &head, &paths).unwrap();
        for path in &paths {
            let content = std::fs::read_to_string(repo.root().join(path)).unwrap();
            assert_eq!(content, "committed\n", "{path}");
        }
        assert_eq!(std::fs::read_to_string(&lock).unwrap(), "held");
        // The index was not written, so what was staged still shows.
        let left: Vec<Utf8PathBuf> = tracked_changes(repo.root())
            .unwrap()
            .into_iter()
            .map(|(_, path)| path)
            .collect();
        assert_eq!(left, ["staged"]);
    }

    #[test]
    fn untracked_files_leave_out_tracked_and_ignored_ones() {
        let (repo, _) = diverged();
        repo.write("src/lib.rs", "pub fn edited() {}\n");
        repo.write("new/clippy.toml", "x");
        repo.write("ignored/.gitignore", "*\n");
        repo.write("ignored/out.txt", "x");
        let files: Vec<String> = untracked_files(repo.root())
            .unwrap()
            .into_iter()
            .map(Into::into)
            .collect();
        assert_eq!(files, ["new/clippy.toml"]);
    }

    #[test]
    fn the_rust_diff_holds_every_change_to_a_rust_file_under_the_directory() {
        let mut repo = TestRepo::init();
        repo.write("a/src/lib.rs", "pub fn one() {}\n");
        repo.write("a/src/same.rs", "pub fn same() {}\n");
        repo.write("b/src/lib.rs", "pub fn other() {}\n");
        repo.write("notes.md", "x\n");
        // Neither may change what is printed.
        repo.write(".gitattributes", "*.rs binary\n");
        repo.git(&["config", "diff.noprefix", "true"]);
        let base = repo.commit("chore: base");
        let diff = |dir: &str| {
            String::from_utf8(rust_diff(&repo.root().join(dir), &base).unwrap()).unwrap()
        };
        assert_eq!(diff("a"), "");

        repo.write("notes.md", "y\n");
        repo.write("b/src/lib.rs", "pub fn changed() {}\n");
        assert_eq!(diff("a"), "", "another directory's change is not its own");

        repo.write("a/src/lib.rs", "pub fn two() {}\n");
        repo.write("a/src/new é.rs", "pub fn new() {}\n");
        let text = diff("a");
        for part in [
            "+++ b/src/lib.rs\n@@ -1 +1 @@\n-pub fn one() {}\n+pub fn two() {}\n",
            "--- /dev/null\n+++ b/src/new é.rs",
            "+pub fn new() {}\n",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert!(!text.contains("changed"), "{text}");
        assert!(diff(".").contains("+++ b/a/src/lib.rs\n"));
    }

    #[test]
    fn untracked_files_in_submodules_are_listed_from_the_outer_root() {
        let mut lib = TestRepo::init();
        lib.write(".gitignore", "ignored\n");
        lib.commit("chore: lib");
        let mut repo = TestRepo::init();
        repo.add_submodule("vendor/lib", &lib);
        repo.commit("chore: a submodule");
        repo.write("new", "x");
        repo.write("vendor/lib/new", "x");
        repo.write("vendor/lib/ignored", "x");
        let list = || untracked_files_and_in_submodules(repo.root()).unwrap();
        assert_eq!(list(), ["new", "vendor/lib/new"]);

        // Never checked out: git run there would list the outer repository.
        std::fs::remove_dir_all(repo.root().join("vendor/lib")).unwrap();
        std::fs::create_dir(repo.root().join("vendor/lib")).unwrap();
        assert_eq!(list(), ["new"]);
    }

    #[test]
    fn the_checked_out_commit_is_never_the_one_of_the_repository_around() {
        let (repo, lib, _) = with_submodule();
        let sub = repo.root().join("vendor/lib");
        assert_eq!(checked_out_commit(&sub).unwrap(), lib.rev_parse("HEAD"));

        // Git ignores a `.git` that is no repository and looks further up.
        std::fs::remove_file(sub.join(".git")).unwrap();
        std::fs::create_dir(sub.join(".git")).unwrap();
        let why = checked_out_commit(&sub).unwrap_err().to_string();
        assert!(why.contains("not the root"), "{why}");

        let unborn = TestRepo::init();
        assert!(checked_out_commit(unborn.root()).is_err());
    }

    #[test]
    fn a_message_is_stripped_as_git_strips_it() {
        let repo = TestRepo::init();
        let strip = |text: &str| {
            String::from_utf8(strip_message(repo.root(), text.as_bytes()).unwrap()).unwrap()
        };
        assert_eq!(
            strip("\n# c\nfeat: x  \n\n\nbody\n# c\n"),
            "feat: x\n\nbody\n"
        );
        assert_eq!(
            strip("feat: x\n# ------------------------ >8 ------------------------\n+diff\n"),
            "feat: x\n"
        );
        assert_eq!(strip("# only a comment\n"), "");
        repo.git(&["config", "core.commentChar", ";"]);
        assert_eq!(strip("; c\n#1 fix\n"), "#1 fix\n");
    }

    #[test]
    fn a_merge_in_progress_is_seen_in_the_checkout_that_has_it() {
        let (repo, base) = diverged();
        let dir = tempfile::tempdir().unwrap();
        let at = Utf8Path::from_path(dir.path()).unwrap().join("linked");
        add_worktree(repo.root(), "HEAD", &at).unwrap();
        assert!(!merging(repo.root()).unwrap());
        assert!(!merging(&at).unwrap());
        let git_dir = repo.git(&["-C", at.as_str(), "rev-parse", "--absolute-git-dir"]);
        std::fs::write(Utf8Path::new(git_dir.trim()).join("MERGE_HEAD"), base).unwrap();
        assert!(merging(&at).unwrap());
        assert!(!merging(repo.root()).unwrap());
        remove_worktree(repo.root(), &at).unwrap();
    }

    #[test]
    fn the_default_branch_is_what_origin_records_else_a_guess() {
        let found = |repo: &TestRepo| {
            let branch = default_branch(repo.root()).unwrap()?;
            Some((branch.name, branch.recorded))
        };
        let guess = |name: &str| Some((name.to_owned(), false));

        let (repo, base) = diverged();
        assert_eq!(found(&repo), guess("master"), "from a feature branch");
        repo.checkout("master");
        repo.git(&["branch", "develop"]);
        assert_eq!(found(&repo), guess("master"), "checked out");
        repo.git(&["checkout", "--quiet", "--detach"]);
        repo.git(&["branch", "-D", "master", "develop"]);
        assert_eq!(found(&repo), None, "nothing names one");
        repo.git(&["update-ref", "refs/remotes/origin/main", &base]);
        assert_eq!(found(&repo), guess("main"), "only on the remote");
        repo.git(&["update-ref", "-d", "refs/remotes/origin/main"]);
        repo.checkout("feature");
        assert_eq!(found(&repo), guess("feature"), "the only branch");

        repo.git(&["update-ref", "refs/remotes/origin/team/trunk", &base]);
        repo.git(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/team/trunk",
        ]);
        assert_eq!(found(&repo), Some(("team/trunk".to_owned(), true)));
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

    /// A repository with `vendor/lib` a submodule: `base` records the
    /// submodule's first commit, and the head, checked out, its second.
    fn with_submodule() -> (TestRepo, TestRepo, String) {
        let mut lib = TestRepo::init();
        lib.write("lib.txt", "first\n");
        lib.commit("chore: first");
        let mut repo = TestRepo::init();
        repo.add_submodule("vendor/lib", &lib);
        let base = repo.commit("chore: vendor lib");
        lib.write("lib.txt", "second\n");
        lib.commit("chore: second");
        repo.git(&["-C", "vendor/lib", "pull", "--quiet", "--no-rebase"]);
        repo.commit("chore: bump lib");
        (repo, lib, base)
    }

    fn worktree_dir() -> (tempfile::TempDir, Utf8PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let at = Utf8Path::from_path(dir.path()).unwrap().join("base");
        (dir, at)
    }

    #[test]
    fn a_worktree_checks_out_the_heads_submodules_at_the_commit_it_records() {
        let (repo, _lib, base) = with_submodule();
        let (_dir, at) = worktree_dir();
        add_worktree(repo.root(), &base, &at).unwrap();
        assert_eq!(
            std::fs::read_to_string(at.join("vendor/lib/lib.txt")).unwrap(),
            "first\n"
        );
        // The head's own checkout is untouched.
        assert_eq!(
            std::fs::read_to_string(repo.root().join("vendor/lib/lib.txt")).unwrap(),
            "second\n"
        );
        remove_worktree(repo.root(), &at).unwrap();
        assert!(!at.exists());
        // Nothing stays registered in the head's submodule repository.
        let listed = repo.git(&["-C", "vendor/lib", "worktree", "list", "--porcelain"]);
        assert_eq!(listed.matches("worktree ").count(), 1, "{listed}");
    }

    #[test]
    fn a_submodule_the_head_never_checked_out_stays_empty() {
        let (repo, _lib, base) = with_submodule();
        repo.git(&["submodule", "deinit", "--quiet", "--force", "vendor/lib"]);
        let (_dir, at) = worktree_dir();
        add_worktree(repo.root(), &base, &at).unwrap();
        assert!(!at.join("vendor/lib/lib.txt").exists());
        remove_worktree(repo.root(), &at).unwrap();
    }

    /// How many worktrees `repo` has registered, its main one included.
    fn worktrees(repo: &Utf8Path) -> usize {
        let out = run_git(repo, &["worktree", "list", "--porcelain"]).unwrap();
        String::from_utf8(out).unwrap().matches("worktree ").count()
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_submodule_path_is_an_error_and_git_never_runs_in_its_target() {
        // `lib` holds the commit the merge base records, so git run through
        // the symlink would succeed and register a worktree there.
        let (repo, lib, base) = with_submodule();
        let moved = repo.root().join("moved");
        for link in ["vendor/lib", "vendor"] {
            let at = repo.root().join(link);
            std::fs::rename(&at, &moved).unwrap();
            let target = if link == "vendor" {
                moved.clone()
            } else {
                lib.root().to_owned()
            };
            std::os::unix::fs::symlink(&target, &at).unwrap();
            let (_dir, out) = worktree_dir();
            let err = add_worktree(repo.root(), &base, &out).unwrap_err();
            assert!(
                err.to_string().contains("is a symbolic link"),
                "{link}: {err}"
            );
            assert!(!out.exists(), "{link}");
            assert_eq!(worktrees(lib.root()), 1, "{link}");
            assert!(
                !repo
                    .root()
                    .join(".git/modules/vendor/lib/worktrees")
                    .exists(),
                "{link}"
            );
            std::fs::remove_file(&at).unwrap();
            std::fs::rename(&moved, &at).unwrap();
        }
        // Restored, the same checkout succeeds.
        let (_dir, out) = worktree_dir();
        add_worktree(repo.root(), &base, &out).unwrap();
        remove_worktree(repo.root(), &out).unwrap();
    }

    #[test]
    fn a_submodule_gitdir_outside_the_heads_modules_is_an_error() {
        let (repo, lib, base) = with_submodule();
        std::fs::write(
            repo.root().join("vendor/lib/.git"),
            format!("gitdir: {}\n", lib.root().join(".git")),
        )
        .unwrap();
        let (_dir, out) = worktree_dir();
        let err = add_worktree(repo.root(), &base, &out).unwrap_err();
        assert!(err.to_string().contains("outside the head's"), "{err}");
        assert!(!out.exists());
        assert_eq!(worktrees(lib.root()), 1);
    }

    #[test]
    fn a_recorded_commit_the_head_lacks_is_an_error_and_leaves_nothing_behind() {
        let (mut repo, mut lib, _) = with_submodule();
        lib.write("lib.txt", "never fetched\n");
        let unfetched = lib.commit("chore: third");
        repo.stage_gitlink("vendor/lib", &unfetched);
        let base = repo.commit_staged("chore: record an unfetched commit");
        let (_dir, at) = worktree_dir();
        let err = add_worktree(repo.root(), &base, &at).unwrap_err();
        assert!(err.to_string().contains("submodule vendor/lib"), "{err}");
        assert!(err.to_string().contains(&unfetched), "{err}");
        assert!(!at.exists());
        let listed = repo.git(&["worktree", "list", "--porcelain"]);
        assert_eq!(listed.matches("worktree ").count(), 1, "{listed}");
    }

    fn listed(paths: &BTreeSet<Utf8PathBuf>) -> Vec<&str> {
        paths.iter().map(|p| p.as_str()).collect()
    }

    /// A pull request that turns the submodule `vendor/lib` into `kind` at
    /// the same path, renaming `src/original.rs` alongside it.
    fn submodule_becomes(kind: &str) -> (TestRepo, TestRepo, String) {
        let (mut repo, lib, _) = with_submodule();
        repo.write(
            "src/original.rs",
            "pub fn stable_content_for_detection() {}\n",
        );
        let base = repo.commit("chore: add a file to rename");
        repo.git(&["rm", "--quiet", "--cached", "vendor/lib"]);
        std::fs::remove_dir_all(repo.root().join("vendor/lib")).unwrap();
        match kind {
            #[cfg(unix)]
            "symlink" => {
                std::os::unix::fs::symlink("../src", repo.root().join("vendor/lib")).unwrap()
            }
            _ => repo.write("vendor/lib", "now a file\n"),
        }
        repo.git(&["mv", "src/original.rs", "src/renamed.rs"]);
        repo.commit("feat: replace the submodule");
        (repo, lib, base)
    }

    #[test]
    fn a_submodule_that_becomes_a_blob_is_listed_without_reading_its_commit() {
        let mut kinds = vec!["file"];
        if cfg!(unix) {
            kinds.push("symlink");
        }
        for kind in kinds {
            let (repo, _lib, base) = submodule_becomes(kind);
            let changed =
                changed_paths(repo.root(), &base, "HEAD").unwrap_or_else(|e| panic!("{kind}: {e}"));
            assert_eq!(listed(&changed.directories), ["vendor/lib"], "{kind}");
            let paths = listed(&changed.paths);
            assert_eq!(
                paths,
                ["src/original.rs", "src/renamed.rs", "vendor/lib"],
                "{kind}"
            );
        }
    }

    #[test]
    fn a_file_that_becomes_a_submodule_is_listed() {
        let mut lib = TestRepo::init();
        lib.write("lib.txt", "first\n");
        lib.commit("chore: first");
        let mut repo = TestRepo::init();
        repo.write("vendor/lib", "a file\n");
        let base = repo.commit("chore: base");
        repo.git(&["rm", "--quiet", "vendor/lib"]);
        repo.add_submodule("vendor/lib", &lib);
        repo.commit("feat: vendor lib as a submodule");
        let changed = changed_paths(repo.root(), &base, "HEAD").unwrap();
        assert_eq!(listed(&changed.directories), ["vendor/lib"]);
        assert_eq!(listed(&changed.paths), [".gitmodules", "vendor/lib"]);
    }

    #[test]
    fn a_submodule_that_records_another_commit_is_listed() {
        let (repo, _lib, base) = with_submodule();
        let changed = changed_paths(repo.root(), &base, "HEAD").unwrap();
        assert_eq!(listed(&changed.directories), ["vendor/lib"]);
        assert_eq!(listed(&changed.paths), ["vendor/lib"]);
    }

    #[test]
    fn no_ignore_setting_hides_a_submodule_a_range_moves_or_removes() {
        let (mut repo, _lib, base) = with_submodule();
        let bumped = repo.rev_parse("HEAD");
        // `.gitmodules` keeps its entry: git reads the setting only for a
        // path that file names.
        repo.git(&["rm", "--quiet", "--cached", "vendor/lib"]);
        repo.commit_staged("chore: remove lib");
        for ignore in ["all", "dirty", "untracked", "none"] {
            repo.git(&["config", "submodule.vendor/lib.ignore", ignore]);
            for (from, to) in [(&base, bumped.as_str()), (&bumped, "HEAD")] {
                let changed = changed_paths(repo.root(), from, to).unwrap();
                assert_eq!(listed(&changed.directories), ["vendor/lib"], "{ignore}");
                assert_eq!(listed(&changed.paths), ["vendor/lib"], "{ignore}");
            }
        }
    }

    #[test]
    fn a_submodule_a_change_removes_or_moves_is_listed_as_one() {
        let (mut repo, _lib, _) = with_submodule();
        let base = repo.rev_parse("HEAD");
        repo.write("a.txt", "a\n");
        let committed = |repo: &TestRepo| changed_paths(repo.root(), &base, "HEAD").unwrap();
        repo.git(&["mv", "vendor/lib", "moved"]);
        let moved = uncommitted_paths(repo.root()).unwrap();
        assert_eq!(listed(&moved.directories), ["moved", "vendor/lib"]);
        assert_eq!(
            listed(&moved.paths),
            [".gitmodules", "a.txt", "moved", "vendor/lib"]
        );
        repo.commit("chore: move lib");
        assert_eq!(committed(&repo), moved);

        repo.git(&["rm", "--quiet", "moved"]);
        // Whatever this says, git's list of the change names the submodule.
        repo.git(&["config", "diff.ignoreSubmodules", "all"]);
        let removed = uncommitted_paths(repo.root()).unwrap();
        assert_eq!(listed(&removed.directories), ["moved"]);
        assert_eq!(listed(&removed.paths), [".gitmodules", "moved"]);
        repo.commit("chore: remove lib");
        assert_eq!(listed(&committed(&repo).directories), ["vendor/lib"]);
        assert_eq!(
            uncommitted_paths(repo.root()).unwrap(),
            ChangedPaths::default()
        );
    }

    #[test]
    fn a_submodule_added_before_the_first_commit_is_listed_as_one() {
        let mut lib = TestRepo::init();
        lib.write("lib.txt", "first\n");
        lib.commit("chore: first");
        let repo = TestRepo::init();
        repo.add_submodule("sub", &lib);
        let changed = uncommitted_paths(repo.root()).unwrap();
        assert_eq!(listed(&changed.directories), ["sub"]);
        assert_eq!(listed(&changed.paths), [".gitmodules", "sub"]);
    }

    #[test]
    fn git_lists_the_same_change_set_as_karet() {
        let (mut repo, _) = diverged();
        repo.checkout("master");
        repo.write("unrelated.rs", "x");
        repo.commit("chore: unrelated");
        assert_eq!(
            listed_by_git(repo.root(), "master", "feature").unwrap(),
            changed_paths(repo.root(), "master", "feature").unwrap()
        );
        let (repo, base) = diverged();
        assert!(listed_by_git(repo.root(), &base, "--output=x").is_err());
    }

    #[test]
    fn the_raw_listing_rejects_what_git_does_not_document() {
        let entries = b":100644 100644 a b R087\0a\0b\0:160000 120000 a b T\0c\0\
                        :160000 160000 a a R100\0d\0e\0:100644 100755 a b M\0f\0";
        let changed = parse_raw_diff(entries).unwrap();
        assert_eq!(listed(&changed.paths), ["a", "b", "c", "d", "e", "f"]);
        assert_eq!(listed(&changed.directories), ["c", "d", "e"]);
        assert_eq!(parse_raw_diff(b"").unwrap(), ChangedPaths::default());
        for bad in [
            &b":100644 100644 a b M\0a"[..],
            b":100644 100644 a b R100\0a\0",
            b":100644 100644 a b Q\0a\0",
            b":100644 100644 a b MM\0a\0",
            b":100644 100644 a b Rx\0a\0b\0",
            b":100644 100644 a b M\0\0",
            b"100644 100644 a b M\0a\0",
            b"::100644 100644 100644 a b c MM\0a\0",
            b":100644 1006 a b M\0a\0",
            b"M\0a\0",
        ] {
            assert!(
                matches!(parse_raw_diff(bad), Err(GitError::Git(_))),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
        assert!(matches!(
            parse_raw_diff(b":100644 100644 a b M\0\xff\0"),
            Err(GitError::NonUtf8Path(_))
        ));
    }
}
