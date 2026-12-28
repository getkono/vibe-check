//! Running a prepared plan and producing the report.
//!
//! For each planned check, in order of the decisions that can apply:
//!
//! 1. `--skip`, or `--changed` and the change does not touch the check →
//!    skipped (local only; both are rejected in CI before we get here).
//!    So is a repository command whose `platforms` leave out this one, in CI
//!    too: another job runs it.
//!    Nothing is run for a skipped check, its toolchain included.
//! 2. Needs a merge base and has none → error in CI, skipped locally.
//! 3. A prerequisite did not pass → error.
//! 4. A Rust check whose toolchain could not be provisioned → error.
//! 5. A tool that reads its project from a file that is in neither the
//!    scope nor a directory above it (tsc with no `tsconfig.json`, which
//!    prints its help and exits 1) → error naming the file; nothing runs.
//!    So is one that cannot be read to tell whether it is a solution-style
//!    project; one that is runs the check's solution steps (`tsc -b`)
//!    rather than steps that would check no file (the `project` module).
//!    Checked again in the merge-base checkout before a baseline run.
//!    A workflow linter with nothing to read (actionlint where there is no
//!    `.github/workflows`), which would exit 3, passes without running, once
//!    its tool is known to be available, and the result says why.
//! 6. A tool is unavailable → error, with how to install it and the failing
//!    command's own error lines. Each tool is probed through mise scoped to
//!    that tool alone ([`Provisioner`]), so a pin no check needs cannot fail
//!    a check, and a tool that could not be provisioned is never a pass or a
//!    failure. A check whose tool the scope's package declares as a
//!    dependency ([`ProjectTool`]) runs the project's own install of it, at
//!    the version its lockfile pins: the installed `node_modules/.bin`
//!    entry, resolved inside the repository's `node_modules` and run by
//!    that path. Never the package manager's exec, which falls back to
//!    `PATH` (bun, pnpm), installs first (pnpm) or asks the registry (npm).
//!    A `package.json` that cannot be read, or a declared tool the install
//!    did not provide, is an error, never the tool map's version in its
//!    place. tsc has no tool-map entry and always runs this way, so a scope
//!    whose install did not provide it errors naming `js.install`. The
//!    version each tool reported is in the result and in the cache key. A
//!    baseline run of such a check runs the head's entry, with the head's
//!    `node_modules` linked into the merge-base checkout, which has none;
//!    no installer runs there.
//!    A command that runs directly, not through mise (a toolchain the
//!    repository does not pin, a repository's own command), gets the
//!    environment the repository's mise configuration declares, as
//!    `mise env` prints it (`MiseEnvs`); one that cannot be read is an
//!    error, never a run without it. So is one that would replace the
//!    configured `rust.rustflags` with other flags.
//! 7. Inputs unchanged since a cached pass → cached. A submodule is one input,
//!    keyed on the commit it has checked out and on the files in it
//!    (`input_state`), for every check whose tool may read inside it;
//!    while an input cannot be read, or the scope is reached through a link
//!    (`scope_in_place`), the check runs and its pass is not stored. A check that runs the
//!    project's install of its tool asks the cache before looking for the
//!    installed entry (step 6 comes after this one for it): a checkout
//!    whose install was itself served from the cache has no
//!    `node_modules`. Its pass is stored under that key, which names the
//!    package but not its version, and under one that adds the version the
//!    entry reported, and only by a run that ran the entry. The first key
//!    exists only for a check whose inputs are every tracked file, the
//!    lockfile that pinned that version among them. A prerequisite (an
//!    install) is served from the cache only when every check that requires
//!    it is too, or is decided without running its steps: the result cache
//!    is restored without `node_modules` or `.venv`, so a dependent that
//!    runs needs its install to have run in this invocation.
//! 8. Run `--fix` steps if asked, then the check's steps. A step that failed
//!    because a tool could not be provisioned is an error, not a failure, and
//!    so is a step whose tool says it ignored part of its configuration
//!    (rustfmt skipping nightly-only options), whatever its exit status.
//!    That includes a repository's own command (a freshness command) whose
//!    program is not installed, or is a mise shim that could not start it:
//!    a freshness failure means the command ran and changed a tracked file
//!    or wrote an untracked one that is not ignored, or the command itself
//!    failed. It includes cross where cargo built nothing in a container:
//!    no container engine is running, or cross has no image for the target and
//!    used the cargo of this machine. It includes cargo-mutants where it exited
//!    before testing the mutants, since the tests fail without one, say. A
//!    check whose steps rewrite tracked files
//!    on purpose (`rust.msrv-fresh`'s `cargo generate-lockfile`) runs them
//!    in a throwaway copy of the tree instead, removed when it finishes; a
//!    copy that cannot be made is an error. Its baseline run gets its own
//!    copy of the merge-base checkout, which later baseline runs share.
//!    A check given the diff from the merge base ([`Arg::Diff`],
//!    `rust.mutants`) gets it in a temporary file, and passes without running
//!    a step where no Rust file of its Cargo workspace changed.
//!    A check that runs a test suite (`rust.test`, `rust.msrv-test`,
//!    `rust.coverage`, `rust.mutants`) gets a temporary directory of its own, shared by its
//!    steps and removed when they end ([`PrivateTemp`]); one that cannot be
//!    made or removed is an error. A repository whose mise `[env]` names the temporary directory
//!    chose one itself, and the check uses that. Under `rust.test-leaks`,
//!    a suite that passed fails when it left a matching entry there, and a
//!    directory that cannot be listed is an error; so is a mise `[env]` that
//!    sets or unsets the variables naming it, or a cargo `[env]` that forces
//!    them, since the leftovers would then be elsewhere.
//!    The doctest step of `rust.test` is left out where `cargo metadata`
//!    shows that none of its packages has a library that can have doctests,
//!    since cargo refuses to run it there; the result says so. Where
//!    that cannot be read, the step runs.
//! 9. A failure with baseline on → re-run on the merge base, over only the
//!    input files the merge base has; findings that exist there (as many
//!    copies as there) are pre-existing, and if all are, the result is too —
//!    unless either output was truncated or the base did not fail at the same
//!    step with the same exit code, which keeps it blocking.
//! 10. A blocking result with a live waiver → waived.
//!
//! Before any check starts, the Rust toolchain each planned Rust check's
//! toolchain file names (or rustup's nightly, for `[rust] fmt = "nightly"`),
//! each a `[[rust.msrv-test.toolchain]]` names, and the standard library of each
//! target `rust.targets` checks with cargo, is installed once, serially: left
//! to the first use of `cargo` in each check, rustup's component installs race
//! one another on a fresh machine.
//!
//! Checks run concurrently up to `jobs`, except that checks sharing an
//! exclusive resource (cargo's `target/`, the `node_modules` of a JS
//! workspace) run one at a time, a check that
//! rewrites tracked files (a freshness command) runs alone after all the
//! others, and a check waits for its prerequisites. Within a wave, whenever a
//! job is free it goes to the first waiting check whose resource is free, the
//! repository's commands marked `order = "first"` ahead of the rest
//! (`queue`), so a cheap gate is never behind a long `cargo test`. Results
//! are sorted by id, so completion order never reaches the report. It reaches
//! only the caller of [`run_observed`], which is handed each result as its
//! check ends, so a failure can be shown before the slowest check is over.
//!
//! A check runner must leave the tree it checks as it found it: a file a
//! check rewrote (a `mise.lock` provisioning extended, say) is no longer
//! the commit under test, and a later freshness diff or commit picks it up.
//! So `git status` is read, and each listed file hashed, before the Rust
//! toolchains are provisioned and again after that and after each wave of
//! checks; a tracked file whose state changed is an error,
//! [`TREE_CHECK`], naming the file and what ran while it changed. A tracked
//! file in a submodule counts as a change to the submodule, even one that
//! `.gitmodules` tells git to ignore. Around a
//! wave holding a repository's own command (`repo.command.*`), untracked
//! files that are not ignored are listed too, before and after, and one
//! that appeared or changed (a `clippy.toml` a concurrent check would read)
//! is an error naming those commands, and any builtin check in the same
//! wave as a possible writer. Only then: builtin tools leave
//! output (`target/`, `__pycache__/`) a repository may not ignore, which
//! is not a change to the commit under test, and only a repository's own
//! command is an unknown writer. Untracked files are compared by their
//! metadata, not hashed, so a large unignored build tree costs a listing.
//! Either comparison sees only what lasts to the end of a wave. The
//! guard only reads: it never restores or deletes anything. It stops
//! before the checks that rewrite tracked files on purpose (freshness
//! commands, whose own results name what they changed), and is off under
//! `--fix`, whose job is to rewrite them. A state that cannot be read is an
//! error too: "could not look" is not "nothing changed". Passes are stored
//! in the result cache only once the run is over, and only when the guard
//! saw nothing change: a pass keyed on the inputs before a rewrite would
//! otherwise come back cached on a re-run, which then rewrites nothing and
//! reports no error.
//!
//! Around each freshness command the same state is read, before and after,
//! and the command is judged by the difference alone: a tracked file it
//! changed fails it, and a change that was already there does not. The files
//! it changed that had no uncommitted changes are then put back to `HEAD`,
//! pass or fail, so a command that failed part-way leaves no half-written
//! file for the next one, or the next run, to read. A file that had
//! uncommitted changes is never written, since no copy of them exists
//! anywhere else, and nothing is ever deleted. A clean path that could not be put back (a submodule, a
//! file it newly staged, a file it replaced with a directory) is an error
//! naming it, and so is a `HEAD` it moved. Once a command has left any of
//! these files changed, no later pass is cached: it did not run on the files
//! its key names.
//!
//! An untracked file that is not ignored fails the command that created or
//! wrote it, in a submodule too: it is a generated file nobody committed. It
//! stays where it is. Untracked files are compared by their metadata, as
//! above, so writing one again with the same content still fails: otherwise
//! the file a first run left behind would make the next run pass, still
//! uncommitted. One the command never touched is not blamed on it, and
//! neither is one it removed, which leaves nothing to commit. They are listed
//! after the restore, so a file the command only un-ignored, by editing a
//! clean `.gitignore`, is not blamed either. The cache key of a freshness
//! check marks which files are untracked, so a pass stored while a generated
//! file was staged or committed is not served once it is untracked again.
//!
//! One limit follows: a generator that writes only when the content differs
//! never touches the file its first run left, so the first run fails and the
//! next passes with the file still untracked. Nothing then tells that file
//! from a developer's notes, and failing on every untracked file would fail
//! on those too. A fresh checkout does not have the file, so there, as in CI,
//! the check fails until it is committed.
//!
//! What is judged is the working tree. A committed file that an earlier
//! check regenerated is up to date there, so the freshness command changes
//! nothing and passes. In a plain run [`TREE_CHECK`] names that file. Under
//! `--fix` nothing does: the rewrite is left for the user to commit, like
//! every other fix, and a run on the commit without it reports it stale.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use camino::{Utf8Path, Utf8PathBuf};
use tokio::sync::OnceCell;
use vibe_check_core::cache::{self, KeyInputs};
use vibe_check_core::catalogue::{
    Arg, CARGO_TARGET_DIR, CROSS_TOOL, CheckDef, Inputs, MUTANTS_TOOL, OutputFormat, Packages,
    PassWhen, ProjectTool, RUSTFLAGS, Step, WORKTREE_WRITER, instance_id,
};
use vibe_check_core::config::{ENCODED_RUSTFLAGS, EnvConfig, leak_matches};
use vibe_check_core::ecosystem::Ecosystem;
use vibe_check_core::plan::PlannedCheck;
use vibe_check_core::result::{
    CheckResult, Finding, Outcome, Report, fingerprint as fingerprint_of, fingerprint_counts,
};

use crate::cargo_workspace;
use crate::clock::Stopwatch;
use crate::exec::{
    Exec, ExecError, PrivateTemp, ProcessOutput, ProcessPlan, TEMP_VARS, cargo_forced_temp,
    cargo_home, keyed_env, passed_env,
};
use crate::git;
use crate::guard::caught;
use crate::parse;
use crate::prepare::Prepared;
use crate::project::{self, ProjectFile};
use crate::store::ResultCache;
use crate::tools::{
    NIGHTLY_TOOL, Provision, Provisioner, RepoFiles, ToolDef, declares_package, error_excerpt,
    installed_bin, package_json, parse_mise_env, provisioning_failure, rust_toolchain_dir, which,
};

/// Report format version.
pub const REPORT_VERSION: u32 = 1;

/// Lines of tool output kept in a result.
const LOG_LINES: usize = 60;

/// The id of the error a run reports when a tracked file changed while it
/// ran. Not a catalogue check, so nothing selects, skips or waives it.
pub const TREE_CHECK: &str = "vibe-check.tree";

/// Each tracked file `git status` lists, to its status and what is there
/// ([`content_state`]): a file that was already modified and changed again
/// still differs.
type TreeState = BTreeMap<Utf8PathBuf, String>;

fn tree_state(root: &Utf8Path) -> Result<TreeState, String> {
    let changes = git::tracked_changes(root).map_err(|e| e.to_string())?;
    changes
        .into_iter()
        .map(|(status, path)| {
            let content = content_state(&root.join(&path))
                .map_err(|e| format!("cannot read `{path}`: {e}"))?;
            Ok((path, format!("{status} {content}")))
        })
        .collect()
}

/// What is at `path`, so that two reads differ whenever it changed: a hash of
/// a file and whether it is executable, a link's target, and for a submodule
/// its `HEAD` and the state of its own tracked files.
fn content_state(path: &Utf8Path) -> Result<String, String> {
    use std::io::ErrorKind;
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok("absent".to_owned());
        }
        Err(e) => return Err(e.to_string()),
    };
    if meta.is_symlink() {
        let target = path.read_link_utf8().map_err(|e| e.to_string())?;
        return Ok(format!("link to {target}"));
    }
    if meta.is_dir() {
        if path.join(".git").symlink_metadata().is_err() {
            return Ok("directory".to_owned());
        }
        let head = head_of(path)?;
        return Ok(format!("submodule at {head:?} {:?}", tree_state(path)?));
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    Ok(format!(
        "{}{}",
        blake3::hash(&bytes).to_hex(),
        if executable(&meta) { " executable" } else { "" }
    ))
}

/// What the cache key records for the input at `path`: a hash of a file's
/// content and its [`execute_bits`], read through a link; the target of a link
/// to anything else; and for a submodule, or another repository inside this
/// one, its [`checkout_state`]. `None` when it cannot be read, so that no pass
/// is keyed on it.
fn input_state(path: &Utf8Path) -> Option<String> {
    use std::io::ErrorKind;
    if let Ok(bytes) = std::fs::read(path) {
        // All three bits: which one applies depends on who runs the check.
        let bits = execute_bits(&path.metadata().ok()?);
        return Some(format!("{} execute {bits:03o}", blake3::hash(&bytes)));
    }
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            // Never `absent`: keys stored before submodules were read hold that
            // for every one, whatever it held, and must not match one deleted.
            return Some("missing".to_owned());
        }
        Err(_) => return None,
    };
    if meta.is_symlink() {
        // Git is not run through a link, which can lead out of the repository.
        if path.join(".git").symlink_metadata().is_ok() {
            return None;
        }
        return Some(format!("link to {}", path.read_link_utf8().ok()?));
    }
    if meta.is_dir() {
        return checkout_state(path);
    }
    None
}

/// The commit checked out in the submodule at `path`, and a hash of what each
/// file in it that is not ignored holds, in nested submodules too. The files
/// are read rather than asked of `git status`, which leaves out what
/// `submodule.<name>.ignore` or `git update-index --assume-unchanged` says to.
fn checkout_state(path: &Utf8Path) -> Option<String> {
    if path.join(".git").symlink_metadata().is_err() {
        // A submodule nobody checked out. Git lists no file under its path,
        // so one that is there would go unseen.
        let empty = path.read_dir_utf8().ok()?.next().is_none();
        return empty.then(|| "empty directory".to_owned());
    }
    let head = git::checked_out_commit(path).ok()?;
    let mut files = Vec::new();
    for file in git::tracked_files(path).ok()? {
        let at = path.join(&file);
        files.push((file, at.read_link_utf8().ok(), input_state(&at)?));
    }
    let files = blake3::hash(format!("{files:?}").as_bytes()).to_hex();
    Some(format!("checkout of {head} holding {files}"))
}

/// Whether `path` is a directory, or a link to one, or cannot be looked at to
/// tell: its [`input_state`] then settles whether a pass can be keyed on it.
fn may_be_dir(path: &Utf8Path) -> bool {
    use std::io::ErrorKind;
    match path.metadata() {
        Ok(meta) => meta.is_dir(),
        Err(e) => !matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory),
    }
}

/// Whether `scope` is where its path says: no link on the way to it, from
/// `root`. Git lists what is behind a link under another path, or not at all.
fn scope_in_place(root: &Utf8Path, scope: &Utf8Path) -> bool {
    let real = |path: &Utf8Path| path.canonicalize_utf8().ok();
    real(root).is_some_and(|root| real(&root.join(scope)) == Some(root.join(scope)))
}

fn executable(meta: &std::fs::Metadata) -> bool {
    execute_bits(meta) != 0
}

/// The owner, group and other execute bits; none where there are no modes.
#[cfg(unix)]
fn execute_bits(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111
}

#[cfg(not(unix))]
fn execute_bits(_: &std::fs::Metadata) -> u32 {
    0
}

/// The commit checked out at `root`; `None` before the first one.
fn head_of(root: &Utf8Path) -> Result<Option<String>, String> {
    git::commit(root, "HEAD")
        .map(|head| head.map(|head| head.sha))
        .map_err(|e| e.to_string())
}

/// The tree before a check that rewrites tracked files ran (module docs).
struct BeforeWriter {
    head: Option<String>,
    state: TreeState,
    untracked: TreeState,
}

/// What a check that rewrites tracked files did to the tree.
#[derive(Debug, Default, PartialEq, Eq)]
struct Written {
    /// Changed, had no uncommitted changes, and put back.
    restored: Vec<Utf8PathBuf>,
    /// Changed over uncommitted changes, and left as they are.
    uncommitted: Vec<Utf8PathBuf>,
    /// Changed, had no uncommitted changes, and could not be put back.
    stuck: Vec<Utf8PathBuf>,
    /// Untracked and not ignored, created or written, and left as they are.
    untracked: Vec<Utf8PathBuf>,
    /// Untracked and not ignored before, and no longer so. Not a failure, but
    /// the tree is not the one the command found.
    gone: Vec<Utf8PathBuf>,
}

impl Written {
    /// Whether the tree is not as the command found it.
    fn left_changed(&self) -> bool {
        let Self {
            restored: _,
            uncommitted,
            stuck,
            untracked,
            gone,
        } = self;
        [uncommitted, stuck, untracked, gone]
            .iter()
            .any(|list| !list.is_empty())
    }
}

impl BeforeWriter {
    fn read(root: &Utf8Path) -> Result<Self, String> {
        Ok(Self {
            head: head_of(root)?,
            state: tree_state(root)?,
            untracked: untracked_state(root, git::untracked_files_and_in_submodules)?,
        })
    }

    /// Put back each tracked file that changed since and had no uncommitted
    /// changes then, and say what happened to every file that changed,
    /// untracked ones included.
    fn settle(&self, root: &Utf8Path) -> Result<Written, String> {
        if head_of(root)? != self.head {
            return Err("it moved `HEAD`, so what it changed cannot be told".to_owned());
        }
        let mut written = self.settle_tracked(root)?;
        // After the restore, which can put back a rewritten `.gitignore`.
        let now = untracked_state(root, git::untracked_files_and_in_submodules)?;
        for (path, state) in &now {
            // A file the command took out of the index is already named.
            let named = written.uncommitted.contains(path) || written.stuck.contains(path);
            if !named && self.untracked.get(path) != Some(state) {
                written.untracked.push(path.clone());
            }
        }
        written.gone = self
            .untracked
            .keys()
            .filter(|path| !now.contains_key(*path))
            .cloned()
            .collect();
        Ok(written)
    }

    fn settle_tracked(&self, root: &Utf8Path) -> Result<Written, String> {
        let now = tree_state(root)?;
        let changed: BTreeSet<&Utf8PathBuf> = self
            .state
            .keys()
            .chain(now.keys())
            .filter(|path| self.state.get(*path) != now.get(*path))
            .collect();
        if changed.is_empty() {
            return Ok(Written::default());
        }
        let clean: Vec<Utf8PathBuf> = changed
            .iter()
            .filter(|path| !self.state.contains_key(**path))
            .map(|path| (*path).clone())
            .collect();
        if let Some(head) = &self.head {
            git::restore(root, head, &clean).map_err(|e| e.to_string())?;
        }
        let after = tree_state(root)?;
        let mut written = Written::default();
        for path in changed {
            let list = if self.state.contains_key(path) {
                &mut written.uncommitted
            } else if after.contains_key(path) {
                &mut written.stuck
            } else {
                &mut written.restored
            };
            list.push(path.clone());
        }
        Ok(written)
    }
}

/// Up to ten paths in backquotes, and how many more there are.
fn listed(paths: &[Utf8PathBuf]) -> String {
    let mut shown: Vec<String> = paths.iter().take(10).map(|p| format!("`{p}`")).collect();
    if paths.len() > 10 {
        shown.push(format!("and {} more", paths.len() - 10));
    }
    shown.join(", ")
}

/// Decide the result of a check that rewrites tracked files: `ran`, its
/// command's own result, and what the command did to the tree. The summary
/// names up to ten files of a kind; the log names every untracked one when
/// there are more, since nothing else in the report would.
fn judge_writer(command: &str, mut ran: StepsOutcome, written: &Written) -> StepsOutcome {
    let mut did = Vec::new();
    if !written.restored.is_empty() {
        did.push(format!(
            "`{command}` changed {}, now restored",
            listed(&written.restored)
        ));
    }
    if !written.uncommitted.is_empty() {
        did.push(format!(
            "`{command}` changed {} over uncommitted changes, so nothing restored them",
            listed(&written.uncommitted)
        ));
    }
    if !written.stuck.is_empty() {
        did.push(format!(
            "`{command}` changed {}, which could not be restored: put them back by hand",
            listed(&written.stuck)
        ));
    }
    if !written.untracked.is_empty() {
        did.push(format!(
            "`{command}` created or wrote {}, neither tracked nor ignored, and left in place",
            listed(&written.untracked)
        ));
    }
    if written.untracked.len() > 10 {
        if !ran.log.is_empty() && !ran.log.ends_with('\n') {
            ran.log.push('\n');
        }
        for path in &written.untracked {
            ran.log.push_str(&format!("{path}: created or written\n"));
        }
    }
    if did.is_empty() {
        return ran;
    }
    if ran.outcome == Outcome::Pass {
        ran.outcome = Outcome::Fail;
        did.push(if written.untracked.is_empty() {
            "run it and commit the result".to_owned()
        } else {
            "run it and commit the result, or ignore a file that is not meant to be committed"
                .to_owned()
        });
    } else {
        did.insert(0, ran.summary);
    }
    if !written.stuck.is_empty() {
        ran.outcome = Outcome::Error;
    }
    ran.summary = did.join("; ");
    ran
}

/// Each untracked file `list` finds, to its metadata: cheap to read for a
/// large unignored build tree, and it changes whenever the file is written
/// (module docs).
fn untracked_state(
    root: &Utf8Path,
    list: fn(&Utf8Path) -> Result<Vec<Utf8PathBuf>, git::GitError>,
) -> Result<TreeState, String> {
    let files = list(root).map_err(|e| e.to_string())?;
    Ok(files
        .into_iter()
        .map(|path| {
            let state = match std::fs::symlink_metadata(root.join(&path)) {
                Ok(meta) => fingerprint(&meta),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => "absent".to_owned(),
                Err(e) => format!("unreadable ({})", e.kind()),
            };
            (path, state)
        })
        .collect())
}

#[cfg(unix)]
fn fingerprint(meta: &std::fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt;
    // ctime too: a write that restores the mtime still moves it.
    format!(
        "{} {} {} {} {}.{} {}.{}",
        meta.dev(),
        meta.ino(),
        meta.mode(),
        meta.size(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec()
    )
}

#[cfg(not(unix))]
fn fingerprint(meta: &std::fs::Metadata) -> String {
    // No ctime here; the modification time is read as a debug string so the
    // clock type never appears (it is compared, never interpreted).
    format!("{} {:?}", meta.len(), meta.modified().ok())
}

/// Watches the tracked files across a run, and the untracked ones around
/// a wave holding a repository's own command (module docs).
struct TreeGuard {
    root: Utf8PathBuf,
    /// The state last read, or why it could not be (either listing).
    last: Result<TreeState, String>,
    /// The untracked files before the wave being watched for them.
    untracked: Option<TreeState>,
    /// Each changed file, to what ran while it changed.
    changed: BTreeMap<Utf8PathBuf, BTreeSet<String>>,
}

impl TreeGuard {
    async fn read(
        root: &Utf8Path,
        state: fn(&Utf8Path) -> Result<TreeState, String>,
    ) -> Result<TreeState, String> {
        let root = root.to_owned();
        tokio::task::spawn_blocking(move || state(&root))
            .await
            .unwrap_or_else(|e| Err(format!("the read did not complete: {e}")))
    }

    fn untracked_state(root: &Utf8Path) -> Result<TreeState, String> {
        untracked_state(root, git::untracked_files)
    }

    async fn start(root: &Utf8Path) -> Self {
        Self {
            root: root.to_owned(),
            last: Self::read(root, tree_state).await,
            untracked: None,
            changed: BTreeMap::new(),
        }
    }

    /// List the untracked files, so the next [`observe`](Self::observe)
    /// also blames those that appeared or changed.
    async fn watch_untracked(&mut self) {
        if self.last.is_err() {
            return;
        }
        match Self::read(&self.root, Self::untracked_state).await {
            Ok(state) => self.untracked = Some(state),
            Err(e) => self.last = Err(e),
        }
    }

    fn blame(&mut self, before: &TreeState, after: &TreeState, during: &str) {
        for path in before.keys().chain(after.keys()) {
            if before.get(path) != after.get(path) {
                self.changed
                    .entry(path.clone())
                    .or_default()
                    .insert(during.to_owned());
            }
        }
    }

    /// Read the state again, blaming any change to a tracked file since
    /// the last read on `during`, and any change to the untracked files
    /// since [`watch_untracked`](Self::watch_untracked) on `commands`.
    async fn observe(&mut self, during: &str, commands: &str) {
        let untracked = self.untracked.take();
        let Ok(before) = self.last.clone() else {
            return;
        };
        let now = Self::read(&self.root, tree_state).await;
        if let Ok(after) = &now {
            self.blame(&before, after, during);
        }
        self.last = now;
        if let (Some(before), Ok(_)) = (untracked, &self.last) {
            match Self::read(&self.root, Self::untracked_state).await {
                Ok(after) => self.blame(&before, &after, commands),
                Err(e) => self.last = Err(e),
            }
        }
    }

    /// Whether every read succeeded and no tracked file changed.
    fn clean(&self) -> bool {
        self.last.is_ok() && self.changed.is_empty()
    }

    /// The error to report, if a tracked file changed or the state could
    /// not be read.
    fn result(self) -> Option<CheckResult> {
        let mut result = if let Err(e) = &self.last {
            CheckResult::new(
                TREE_CHECK,
                TREE_CHECK,
                Outcome::Error,
                format!(
                    "could not read the state of the working tree, so whether a check \
                     changed a file is unknown: {e}"
                ),
            )
        } else if self.changed.is_empty() {
            return None;
        } else {
            let files: Vec<String> = self.changed.keys().map(|p| format!("`{p}`")).collect();
            CheckResult::new(
                TREE_CHECK,
                TREE_CHECK,
                Outcome::Error,
                format!(
                    "the run changed tracked files or left untracked ones, so the tree \
                     is no longer the commit under test: {}",
                    files.join(", ")
                ),
            )
        };
        result.log = self
            .changed
            .iter()
            .map(|(path, during)| {
                let during: Vec<&str> = during.iter().map(String::as_str).collect();
                format!("{path}: changed while {}\n", during.join("; "))
            })
            .collect();
        Some(result)
    }
}

/// How a run behaves.
#[derive(Clone, Debug)]
pub struct RunOptions {
    /// Run fix steps first.
    pub fix: bool,
    /// Concurrent checks.
    pub jobs: usize,
    /// Per-step time limit, but for a check with its own
    /// ([`CheckDef::time_limit`]).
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

/// The environment the repository's mise configuration declares, read once
/// per run for each checkout and directory a command runs in, and set on
/// every command mise does not run itself. Under everything the command's
/// plan and step set (a fixed locale, `rust.docs`' `RUSTDOCFLAGS`), so the
/// configuration cannot change what a check is; over the inherited
/// variables and `[env] pass`, as `mise exec` has it.
#[derive(Default)]
struct MiseEnvs {
    /// Set on `mise env` itself: a configuration can require or interpolate
    /// a variable `[env]` passes through.
    passed: BTreeMap<String, String>,
    /// The environment vibe-check was given, which says where cargo's home is.
    host: BTreeMap<String, String>,
    #[allow(
        clippy::type_complexity,
        reason = "one cell per checkout and directory"
    )]
    read: Mutex<BTreeMap<Utf8PathBuf, Arc<OnceCell<Result<BTreeMap<String, String>, String>>>>>,
    /// Whether `CARGO_HOME` is unset, for each checkout and directory asked
    /// about.
    #[allow(
        clippy::type_complexity,
        reason = "one cell per checkout and directory"
    )]
    no_cargo_home: Mutex<BTreeMap<Utf8PathBuf, Arc<OnceCell<Result<bool, String>>>>>,
}

impl MiseEnvs {
    /// The environment for commands run in `dir` of the checkout `tree`,
    /// where `root` is the repository's own.
    ///
    /// # Errors
    /// Where it cannot be read, naming mise's own error: a command run
    /// without it would not be the one the repository describes.
    async fn get(
        &self,
        (provisioner, exec): (&Provisioner, &dyn Exec),
        root: &Utf8Path,
        tree: &Utf8Path,
        dir: &Utf8Path,
    ) -> Result<BTreeMap<String, String>, String> {
        let cell = Arc::clone(
            self.read
                .lock()
                .map_err(|e| e.to_string())?
                .entry(tree.join(dir))
                .or_default(),
        );
        cell.get_or_init(|| async {
            match self
                .print((provisioner, exec), (root, tree, dir), None)
                .await?
            {
                Some(stdout) => parse_mise_env(&stdout).map_err(|e| unknown_mise_env(&e)),
                None => Ok(BTreeMap::new()),
            }
        })
        .await
        .clone()
    }

    /// Which of `names` the environment unsets (`NAME = false`) for commands
    /// run in `dir` of `tree`. `mise env --json` leaves those out; the script
    /// it prints for a shell has an `unset NAME` line for each, which
    /// [`unset_in`] tells from such a line inside a value.
    ///
    /// # Errors
    /// As [`Self::get`], and where the script cannot be read.
    async fn unset<'n>(
        &self,
        run: (&Provisioner, &dyn Exec),
        at: (&Utf8Path, &Utf8Path, &Utf8Path),
        names: &[&'n str],
    ) -> Result<Option<&'n str>, String> {
        let Some(script) = self.print(run, at, Some("bash")).await? else {
            return Ok(None);
        };
        let script = String::from_utf8_lossy(&script);
        let unset = unset_in(&script).map_err(|e| unknown_mise_env(&e))?;
        Ok(names.iter().copied().find(|name| unset.contains(name)))
    }

    /// What `mise env` prints for `dir` of `tree`: JSON, or the script for
    /// `shell`; `None` where no configuration declares an environment.
    async fn print(
        &self,
        (provisioner, exec): (&Provisioner, &dyn Exec),
        (root, tree, dir): (&Utf8Path, &Utf8Path, &Utf8Path),
        shell: Option<&str>,
    ) -> Result<Option<Vec<u8>>, String> {
        let Some(mut plan) = provisioner
            .mise_env_plan(tree, dir, tree != root)
            .map_err(|e| unknown_mise_env(&e))?
        else {
            return Ok(None);
        };
        if let Some(shell) = shell {
            plan.args = ["env", "--shell", shell].map(str::to_owned).to_vec();
        }
        for (name, value) in &self.passed {
            plan.env
                .entry(name.clone())
                .or_insert_with(|| value.clone());
        }
        plan.timeout = Duration::from_secs(600);
        match exec.run(&plan).await {
            Ok(out) if out.succeeded() && !out.truncated => Ok(Some(out.stdout)),
            Ok(out) if out.succeeded() => Err(unknown_mise_env(&format!(
                "the output of `{}` was cut off",
                plan.display()
            ))),
            // Its stderr alone: stdout holds the values.
            Ok(out) => Err(unknown_mise_env(&format!(
                "`{}` failed: {}",
                plan.display(),
                error_excerpt(&String::from_utf8_lossy(&out.stderr))
            ))),
            Err(e) => Err(unknown_mise_env(&e.to_string())),
        }
    }

    /// Cargo's home directory for commands run in `dir` of `tree`, where mise
    /// declares `declared`: it sets that over what vibe-check was given, and
    /// can unset the `CARGO_HOME` given. Only where one was given and none is
    /// declared is mise asked about that.
    ///
    /// # Errors
    /// As [`Self::get`].
    async fn cargo_home(
        &self,
        run: (&Provisioner, &dyn Exec),
        (root, tree, dir): (&Utf8Path, &Utf8Path, &Utf8Path),
        declared: &BTreeMap<String, String>,
    ) -> Result<Option<Utf8PathBuf>, String> {
        let name = "CARGO_HOME";
        let mut env = self.host.clone();
        if env.contains_key(name) && !declared.contains_key(name) {
            let cell = Arc::clone(
                self.no_cargo_home
                    .lock()
                    .map_err(|e| e.to_string())?
                    .entry(tree.join(dir))
                    .or_default(),
            );
            let unset = cell
                .get_or_init(|| async {
                    let unset = self.unset(run, (root, tree, dir), &[name]).await?;
                    Ok(unset.is_some())
                })
                .await
                .clone()?;
            if unset {
                env.remove(name);
            }
        }
        env.extend(declared.clone());
        Ok(cargo_home(&env.into_iter().collect::<Vec<_>>()))
    }

    /// Set the environment on `plan`, a command run in `dir` of `tree`,
    /// leaving every variable it already sets. `via_mise` is whether
    /// vibe-check routed it through mise, which then applies it: such a plan
    /// gets its [`ProcessPlan::path_last`] here instead. A repository's
    /// command that is itself `mise` applies it too, and is left alone.
    async fn apply(
        &self,
        run: (&Provisioner, &dyn Exec),
        (root, tree, dir): (&Utf8Path, &Utf8Path, &Utf8Path),
        via_mise: bool,
        plan: &mut ProcessPlan,
    ) -> Result<(), String> {
        if via_mise {
            // Cargo looks for a subcommand in its home's `bin` before all of
            // `PATH`, unless `PATH` holds that directory (#287). Last, it is
            // after the tools mise provides, and no program that `PATH`
            // already finds changes. A relative home is relative to where
            // cargo runs.
            let declared = self.get(run, root, tree, dir).await?;
            let home = self.cargo_home(run, (root, tree, dir), &declared).await?;
            plan.path_last = home.map(|home| {
                let bin = plan.cwd.join(home).join("bin");
                // Without the `.` a root scope leaves in the middle.
                bin.components().collect()
            });
            return Ok(());
        }
        if Utf8Path::new(&plan.program).file_stem() == Some("mise") {
            return Ok(());
        }
        for (name, value) in self.get(run, root, tree, dir).await? {
            plan.env.entry(name).or_insert(value);
        }
        Ok(())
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
    /// Each input read so far, to its [`input_state`].
    hashes: Mutex<BTreeMap<Utf8PathBuf, Option<String>>>,
    base_tree: OnceCell<Result<Utf8PathBuf, String>>,
    base_dir: Mutex<Option<tempfile::TempDir>>,
    /// The inherited environment every check's tools see, as it enters the
    /// cache key: read once, so every check in a run keys on the same values.
    key_env: Vec<(String, String)>,
    /// The host variables `[env]` passes through, set on every check step's
    /// plan: read once with [`Self::key_env`], so a check sees the values it
    /// is keyed on.
    passed: BTreeMap<String, String>,
    /// The environment of the repository's mise configuration.
    mise_envs: MiseEnvs,
    /// Results to store in the cache once the run is over, each under its
    /// key: held back so a run that changed a tracked file stores none.
    pending: Mutex<Vec<(String, CheckResult)>>,
    /// Whether a check that rewrites tracked files left the tree changed, or
    /// may have: from then on no pass is stored (module docs).
    tree_left_changed: AtomicBool,
}

/// The variables `script`, printed by `mise env --shell bash`, unsets.
///
/// mise prints a value that spans lines as it is, in single quotes, so a line
/// in one can read `unset NAME` too: only a line that starts outside quotes
/// counts. Outside them it escapes a quote or a `!` with a backslash.
///
/// # Errors
/// Where the script quotes in a way mise is not known to, or leaves a quote
/// open: which lines are inside a value is then not known. The error holds
/// no text of the script, whose values may be secret.
fn unset_in(script: &str) -> Result<BTreeSet<&str>, String> {
    let unread = |what: &str| Err(format!("the script `mise env` printed {what}"));
    let mut unset = BTreeSet::new();
    let (mut start, mut quoted) = (0, false);
    let mut chars = script.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '\'' => quoted = !quoted,
            _ if quoted => {}
            '\\' => {
                chars.next();
            }
            '"' | '$' | '`' => return unread("quotes a value in an unknown way"),
            '\n' => {
                unset.extend(script[start..at].trim_end().strip_prefix("unset "));
                start = at + 1;
            }
            _ => {}
        }
    }
    if quoted {
        return unread("ends inside a quoted value");
    }
    unset.extend(script[start..].trim_end().strip_prefix("unset "));
    Ok(unset)
}

/// An error saying `why` the repository's mise environment is not known.
fn unknown_mise_env(why: &str) -> String {
    format!("the environment of the repository's mise configuration is unknown: {why}")
}

/// Whether `value`, split at `separator` as cargo splits it, holds the same
/// arguments as `flags`, a `RUSTFLAGS` value.
fn same_flags(value: &str, separator: char, flags: &str) -> bool {
    let arguments = value.split(separator).map(str::trim);
    arguments
        .filter(|a| !a.is_empty())
        .eq(flags.split(' ').filter(|a| !a.is_empty()))
}

/// The notice that `rust.rustflags` replaced the caller's `RUSTFLAGS` for a
/// planned check, where the two differ. It never shows the caller's value.
fn replaced_rustflags(planned: &[PlannedCheck], host: &[(String, String)]) -> Option<String> {
    let flags = planned
        .iter()
        .flat_map(|p| &p.def.steps)
        .find_map(|step| step.env.get(RUSTFLAGS))?;
    let (_, inherited) = host.iter().find(|(name, _)| name == RUSTFLAGS)?;
    (!same_flags(inherited, ' ', flags)).then(|| {
        let flags = if flags.is_empty() {
            "no flags".to_owned()
        } else {
            format!("`{flags}`")
        };
        format!(
            "`rust.rustflags` ({flags}) replaced the `RUSTFLAGS` this run was given, for \
             the Rust checks and the repository's cargo commands"
        )
    })
}

/// The first line a version command printed: on stdout, or on stderr where
/// stdout is empty.
fn version_line(out: &ProcessOutput) -> String {
    let text = if out.stdout.is_empty() {
        &out.stderr
    } else {
        &out.stdout
    };
    String::from_utf8_lossy(text)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_owned()
}

/// The version of the tool `def` in what its version command printed: the
/// first line, or what follows [`ToolDef::version_prefix`] on the first
/// stdout line that starts with it.
///
/// # Errors
/// Where no line gives a version after that prefix. Any other line would
/// key the result cache on text that stays the same when the tool changes.
fn tool_version(def: &ToolDef, out: &ProcessOutput) -> Result<String, String> {
    let Some(prefix) = &def.version_prefix else {
        return Ok(version_line(out));
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|line| line.strip_prefix(prefix.as_str()))
        .map(str::trim)
        .filter(|version| !version.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            format!(
                "`{}` printed no version after `{prefix}`",
                def.version.join(" ")
            )
        })
}

/// Give the merge-base checkout `base` the head's install for `scope`: its
/// `node_modules` becomes a link to the one in the head checkout `head`, so
/// a check routed to the project's own install of its tool runs the same
/// binary over the merge base, where nothing was installed. A
/// `node_modules` already there is kept, and a scope the merge base does
/// not have is left for the run to report.
///
/// # Errors
/// Where the link cannot be made.
fn link_installed(head: &Utf8Path, base: &Utf8Path, scope: &Utf8Path) -> Result<(), String> {
    let dir = base.join(scope);
    if !dir.is_dir() {
        return Ok(());
    }
    let link = dir.join("node_modules");
    if link.symlink_metadata().is_ok() {
        return Ok(());
    }
    let target = head.join(scope).join("node_modules");
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&target, &link);
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_dir(&target, &link);
    match made {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(format!(
            "cannot link the head's {target} into the merge-base checkout: {e}"
        )),
    }
}

/// Copy `files` (paths relative to `root`, as the run lists the tree) from
/// `root` into `dest`, for a check that runs in a throwaway copy
/// ([`CheckDef::isolated`]). A file listed but gone from disk is left out,
/// as it is from the tree; a symlink is copied as a link; a directory (a
/// submodule checkout) is copied whole but for its `.git`. Anything that
/// cannot be copied is an error: a partial copy is not the tree under test.
///
/// # Errors
/// Where a file cannot be read or written.
fn copy_tree(root: &Utf8Path, files: &[Utf8PathBuf], dest: &Utf8Path) -> Result<(), String> {
    fn copy_one(from: &Utf8Path, to: &Utf8Path) -> std::io::Result<()> {
        let meta = match from.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if meta.is_symlink() {
            let target = from.read_link_utf8()?;
            #[cfg(unix)]
            return std::os::unix::fs::symlink(&target, to);
            #[cfg(windows)]
            return if from.is_dir() {
                std::os::windows::fs::symlink_dir(&target, to)
            } else {
                std::os::windows::fs::symlink_file(&target, to)
            };
        }
        if meta.is_dir() {
            std::fs::create_dir_all(to)?;
            let mut entries: Vec<Utf8PathBuf> = from
                .read_dir_utf8()?
                .map(|e| e.map(camino::Utf8DirEntry::into_path))
                .collect::<std::io::Result<_>>()?;
            entries.sort();
            for entry in entries {
                let Some(name) = entry.file_name() else {
                    continue;
                };
                if name != ".git" {
                    copy_one(&entry, &to.join(name))?;
                }
            }
            return Ok(());
        }
        std::fs::copy(from, to).map(|_| ())
    }
    for file in files {
        copy_one(&root.join(file), &dest.join(file))
            .map_err(|e| format!("cannot copy {file} into a copy of the tree: {e}"))?;
    }
    Ok(())
}

/// The last lines of a process's output, stdout read as `format` would
/// show it to a human.
pub(crate) fn tail(output: &ProcessOutput, format: OutputFormat) -> String {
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
    fn pass(summary: String) -> Self {
        Self {
            outcome: Outcome::Pass,
            summary,
            findings: Vec::new(),
            log: String::new(),
            failed_at: None,
            incomplete: false,
        }
    }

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

/// What [`Arg::Diff`] names.
struct BaseDiff {
    /// Holds `file`; removed when this drops.
    _dir: tempfile::TempDir,
    file: Utf8PathBuf,
    /// The directory of the Cargo workspace the diff is of, relative to the
    /// tree: the paths in it, and in what a tool given it prints, start there.
    workspace: Utf8PathBuf,
}

/// `ran`, a pass of `def`'s steps, judged by the names they `left` in their
/// temporary directory: a failure with a finding for each that a pattern of
/// [`CheckDef::test_leaks`] matches, and an error where they are not known.
fn judge_leaks(
    def: &CheckDef,
    ran: StepsOutcome,
    left: Result<Vec<String>, String>,
) -> StepsOutcome {
    let left = match left {
        Ok(left) => left,
        Err(e) => return StepsOutcome::error(e, ran.log),
    };
    // Scratch names usually end in something random, and the directory's own
    // path is new in every run. So the finding calls that `$TMPDIR`, and its
    // identity is the pattern rather than the name: a baseline matches as
    // many leftovers of a pattern as the merge base has.
    let mut findings: Vec<Finding> = left
        .iter()
        .filter_map(|name| {
            let pattern = def.test_leaks.iter().find(|p| leak_matches(p, name))?;
            let message =
                format!("the tests left `$TMPDIR/{name}` behind, which matches `{pattern}`");
            let rule = "rust.test-leaks";
            let identity = fingerprint_of(&def.check, None, Some(rule), pattern);
            let mut finding = Finding::new(&def.check, None, None, Some(rule.to_owned()), message);
            finding.fingerprint = identity;
            Some(finding)
        })
        .collect();
    if findings.is_empty() {
        return ran;
    }
    let count = findings.len();
    findings.truncate(parse::MAX_FINDINGS);
    StepsOutcome {
        outcome: Outcome::Fail,
        summary: format!("the tests passed, but left {count} path(s) `rust.test-leaks` matches"),
        incomplete: count > findings.len(),
        findings,
        log: ran.log,
        failed_at: Some((def.steps.len(), Some(0))),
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

/// Whether `tracked` holds a `Cargo.lock` that cargo would use for a
/// workspace at `scope`: in `scope` or any directory above it.
fn commits_lockfile(tracked: &BTreeSet<Utf8PathBuf>, scope: &Utf8Path) -> bool {
    let mut dir = Some(scope);
    while let Some(at) = dir {
        let lockfile = if at.as_str().is_empty() || at == "." {
            Utf8PathBuf::from("Cargo.lock")
        } else {
            at.join("Cargo.lock")
        };
        if tracked.contains(&lockfile) {
            return true;
        }
        dir = at.parent();
    }
    false
}

/// What to do about a cargo step that `--locked` stopped, if `stderr` is
/// cargo saying so. Cargo's own hint (drop `--locked`, use `--offline`) is
/// not something a user of these checks can do.
fn lockfile_hint(ecosystem: Ecosystem, stderr: &[u8]) -> Option<&'static str> {
    (ecosystem == Ecosystem::Rust
        && String::from_utf8_lossy(stderr).contains("--locked was passed to prevent this"))
    .then_some(
        "Cargo.lock is missing or does not match the manifests: run \
         `cargo update --workspace` (`cargo generate-lockfile` where there is none) \
         and commit Cargo.lock",
    )
}

/// Why `def` runs the project's install of its tool, and why nothing else
/// runs in its place, for an error saying that install could not run it.
fn project_reason(def: &CheckDef, project: &ProjectTool) -> (String, String) {
    if project.required {
        (
            format!(
                "`{}` runs only the project's own {} (from {})",
                def.check, project.tool, project.package
            ),
            format!(
                "No other {} is run in its place: declare {} in the scope's package.json \
                 so that its install provides it",
                project.tool, project.package
            ),
        )
    } else {
        (
            format!(
                "`{}` declares {}",
                package_json(&def.scope),
                project.package
            ),
            "The project's lockfile pins its version, so the tool map's is not run in its place"
                .to_owned(),
        )
    }
}

/// `def` routed to the project's own install of its tool: its steps, fix
/// steps and solution steps (where it has its own) run the entry at `bin`.
fn route(def: &CheckDef, project: &ProjectTool, bin: &str) -> CheckDef {
    let mut routed = def.clone();
    routed.steps = project.steps(bin);
    routed.fix = project.fix_steps(bin);
    if !project.solution.is_empty() {
        routed.solution_steps = project.solution_steps(bin);
    }
    routed
}

/// `result` naming the version each tool reported.
fn with_tools(mut result: CheckResult, versions: &[(String, String)]) -> CheckResult {
    result.tools = versions.iter().cloned().collect();
    result
}

/// Why a merge-base run says nothing about which head findings are new, if
/// it does not: it errored, or it failed without a finding read from it
/// while the head has findings (a base that cannot build, say, because a
/// submodule it needs is not checked out there). Treated as an empty base,
/// either would call every head finding new without saying why.
fn unavailable(head: &StepsOutcome, base: &StepsOutcome) -> Option<String> {
    match base.outcome {
        Outcome::Error => Some(format!("the merge base run errored ({})", base.summary)),
        Outcome::Fail if base.findings.is_empty() && !head.findings.is_empty() => Some(format!(
            "the merge base run failed with no finding read from its output ({})",
            base.summary
        )),
        _ => None,
    }
}

/// How far [`Engine::run_check`] goes, and whether the cache may serve it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pass {
    /// As far as the cache, before its prerequisites have run: whether it
    /// would be served from the cache or decided without running its steps.
    Plan,
    /// The whole check, served from the cache where it holds a pass.
    Run,
    /// The whole check, never served from the cache: a check that requires
    /// it will run ([`Engine::reruns`]).
    Rerun,
}

impl Engine {
    fn head_sha(&self) -> Option<&str> {
        self.prepared.head.as_ref().map(|h| h.sha.as_str())
    }

    /// Files a check reads, repository-relative: what its cache key hashes.
    /// A submodule its tool looks for files in is one of them.
    fn input_files(&self, def: &CheckDef) -> Vec<Utf8PathBuf> {
        let root = &self.prepared.root;
        self.prepared
            .tracked
            .iter()
            .filter(|p| {
                def.inputs.matches(&def.scope, p)
                    || def.inputs.matches_directory(&def.scope, p) && may_be_dir(&root.join(p))
            })
            .cloned()
            .collect()
    }

    /// The inputs [`Arg::Files`] passes to the tool: those it works on, not
    /// the configuration it finds itself (see [`Inputs::operand`]).
    fn operands(def: &CheckDef, inputs: &[Utf8PathBuf]) -> Vec<Utf8PathBuf> {
        inputs
            .iter()
            .filter(|p| def.inputs.operand(&def.scope, p))
            .cloned()
            .collect()
    }

    /// `files`, each with its [`input_state`], or `None` when one cannot be
    /// read. Each is read once in a run, off the async threads: a submodule
    /// asks git.
    async fn hash_files(&self, files: &[Utf8PathBuf]) -> Option<Vec<(Utf8PathBuf, String)>> {
        let unread: Vec<Utf8PathBuf> = {
            let known = self.hashes.lock().ok()?;
            let unread = files.iter().filter(|file| !known.contains_key(*file));
            unread.cloned().collect()
        };
        let root = self.prepared.root.clone();
        let read = tokio::task::spawn_blocking(move || {
            let state = |file: Utf8PathBuf| {
                let state = input_state(&root.join(&file));
                (file, state)
            };
            unread.into_iter().map(state).collect::<Vec<_>>()
        });
        let read = read.await.ok()?;
        let mut known = self.hashes.lock().ok()?;
        for (file, state) in read {
            known.entry(file).or_insert(state);
        }
        files
            .iter()
            .map(|file| Some((file.clone(), known.get(file)?.clone()?)))
            .collect()
    }

    /// `files`, hashed, with each untracked one marked, for the cache key of
    /// a check that rewrites tracked files: it fails on an untracked file it
    /// would accept once tracked, so the content alone does not key it.
    /// Untracked files that are not in `files` (those in a submodule) are
    /// added by path, without reading them.
    async fn mark_untracked(
        &self,
        files: Vec<(Utf8PathBuf, String)>,
    ) -> Result<Vec<(Utf8PathBuf, String)>, String> {
        let root = self.prepared.root.clone();
        let listed =
            tokio::task::spawn_blocking(move || git::untracked_files_and_in_submodules(&root))
                .await
                .map_err(|e| e.to_string())
                .and_then(|listed| listed.map_err(|e| e.to_string()))
                .map_err(|e| {
                    format!("the untracked files cannot be listed, so nothing ran: {e}")
                })?;
        let mut keyed: BTreeMap<Utf8PathBuf, String> = files.into_iter().collect();
        for path in listed {
            keyed
                .entry(path)
                .and_modify(|hash| *hash = format!("untracked {hash}"))
                .or_insert_with(|| "untracked".to_owned());
        }
        Ok(keyed.into_iter().collect())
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

    /// [`MiseEnvs::apply`] for a command run in `scope` of `tree`.
    async fn apply_mise_env(
        &self,
        tree: &Utf8Path,
        scope: &Utf8Path,
        via_mise: bool,
        plan: &mut ProcessPlan,
    ) -> Result<(), String> {
        self.mise_envs
            .apply(
                (&self.provisioner, self.exec.as_ref()),
                (&self.prepared.root, tree, scope),
                via_mise,
                plan,
            )
            .await
    }

    /// That a command run in `scope` of `tree` builds with `flags`, the
    /// configuration's `rust.rustflags`. `mise exec`, a `mise run` and a mise
    /// shim each set the `[env]` of the repository's mise configuration over
    /// what they are given, so one that names other flags would replace them.
    /// Refused for a command mise does not run too, so that which tools mise
    /// provides does not decide which checks have the flags.
    ///
    /// # Errors
    /// Where it names other flags, or cannot be read.
    async fn keeps_rustflags(
        &self,
        tree: &Utf8Path,
        scope: &Utf8Path,
        flags: &str,
    ) -> Result<(), String> {
        let run = (&self.provisioner, self.exec.as_ref());
        let declared = self
            .mise_envs
            .get(run, &self.prepared.root, tree, scope)
            .await?;
        for (name, separator) in [(RUSTFLAGS, ' '), (ENCODED_RUSTFLAGS, '\u{1f}')] {
            if declared
                .get(name)
                .is_some_and(|value| !same_flags(value, separator, flags))
            {
                return Err(format!(
                    "the `[env]` of the repository's mise configuration sets `{name}` to \
                     flags other than `rust.rustflags`, and would replace them: remove one"
                ));
            }
        }
        Ok(())
    }

    /// That a command run in `scope` of `tree` builds in `dir`, the target
    /// directory its step names, which the `[env]` of the repository's mise
    /// configuration would replace as it would the flags of
    /// [`Self::keeps_rustflags`].
    ///
    /// # Errors
    /// Where it names another directory, or cannot be read.
    async fn keeps_target_dir(
        &self,
        tree: &Utf8Path,
        scope: &Utf8Path,
        dir: &str,
    ) -> Result<(), String> {
        let run = (&self.provisioner, self.exec.as_ref());
        let declared = self
            .mise_envs
            .get(run, &self.prepared.root, tree, scope)
            .await?;
        if declared.get(CARGO_TARGET_DIR).is_some_and(|set| set != dir) {
            return Err(format!(
                "the `[env]` of the repository's mise configuration sets `{CARGO_TARGET_DIR}`, \
                 and would replace the `{dir}` this check builds in: remove it, or set \
                 `build.target-dir` in `.cargo/config.toml` instead"
            ));
        }
        Ok(())
    }

    /// That tests run in `scope` of `tree`, where mise declares `declared`,
    /// see the check's own temporary directory, so that what they leave is
    /// found there. The mise `[env]` can set or unset the variables that name
    /// it, and cargo's can set them for the programs it runs.
    ///
    /// # Errors
    /// Where one of those does, or cannot be read.
    async fn keeps_temp(
        &self,
        tree: &Utf8Path,
        scope: &Utf8Path,
        declared: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        let refused = |what: &str| {
            Err(format!(
                "{what}, so `rust.test-leaks` cannot tell what the tests left: remove one"
            ))
        };
        let mise = "the `[env]` of the repository's mise configuration";
        if let Some(name) = TEMP_VARS.iter().find(|name| declared.contains_key(**name)) {
            return refused(&format!("{mise} sets `{name}`"));
        }
        let run = (&self.provisioner, self.exec.as_ref());
        let at = (self.prepared.root.as_path(), tree, scope);
        if let Some(name) = self.mise_envs.unset(run, at, &TEMP_VARS).await? {
            return refused(&format!("{mise} unsets `{name}`"));
        }
        let home = self.mise_envs.cargo_home(run, at, declared).await?;
        if let Some((file, name)) = cargo_forced_temp(&tree.join(scope), home.as_deref())? {
            return refused(&format!("the `[env]` of {file} forces `{name}`"));
        }
        Ok(())
    }

    /// What the environment of the repository's mise configuration adds to
    /// the cache key of a check scoped at `scope`: each variable with a hash
    /// of its value, which may be a secret. A value can come from outside
    /// the check's inputs (an untracked file, a template, a `mise.toml` a
    /// shellcheck run does not hash), so the files alone do not key it.
    /// `PATH` is left out for the reason [`crate::exec::NOT_KEYED`] gives.
    async fn mise_env_key(&self, scope: &Utf8Path) -> Result<Vec<(String, String)>, String> {
        let root = &self.prepared.root;
        let env = self
            .mise_envs
            .get((&self.provisioner, self.exec.as_ref()), root, root, scope)
            .await?;
        Ok(env
            .into_iter()
            .filter(|(name, _)| name != "PATH")
            .map(|(name, value)| {
                let hash = blake3::hash(value.as_bytes()).to_hex();
                (format!("mise env {name}"), format!("blake3:{hash}"))
            })
            .collect())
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
                .plan(&self.prepared.root, scope, Some(tool), command, scope)?;
        let via_mise = self.provisioner.via_mise(scope, Some(tool));
        self.apply_mise_env(&self.prepared.root, scope, via_mise, &mut plan)
            .await?;
        plan.timeout = Duration::from_secs(600);
        match self.exec.run(&plan).await {
            Ok(out) if out.succeeded() => {
                tool_version(def, &out).map_err(|e| format!("{e}; {hint}"))
            }
            Ok(out) => Err(format!(
                "`{}` is unavailable ({}); {hint}",
                plan.display(),
                error_excerpt(&tail(&out, OutputFormat::ExitCode))
            )),
            Err(e) => Err(format!("{e}; {hint}")),
        }
    }

    /// The project tool `def` runs from the project's own install
    /// ([`ProjectTool`]): where the scope's `package.json` declares the
    /// package that provides it, and always for a required one (tsc).
    /// `None` where the check has no project tool or the package is not
    /// declared, and the check runs the tool map's. Read from tracked files
    /// alone, so it is known before the install's entry is looked for.
    ///
    /// # Errors
    /// Where the `package.json` cannot be read ([`declares_package`]).
    fn project_tool<'d>(&self, def: &'d CheckDef) -> Result<Option<&'d ProjectTool>, String> {
        let Some(project) = &def.project_tool else {
            return Ok(None);
        };
        let root = &self.prepared.root;
        if !project.required
            && !declares_package(&RepoFiles { root }, &def.scope, &project.package)?
        {
            return Ok(None);
        }
        Ok(Some(project))
    }

    /// The installed `node_modules/.bin` entry of `project`, by its
    /// resolved path ([`installed_bin`]).
    ///
    /// # Errors
    /// Where none resolves: the install was to provide it, and no other
    /// version runs instead.
    fn project_bin(&self, def: &CheckDef, project: &ProjectTool) -> Result<Utf8PathBuf, String> {
        let (why, instead) = project_reason(def, project);
        installed_bin(&self.prepared.root, &def.scope, &project.bin)
            .map_err(|e| format!("{why}, but its installed entry cannot be run: {e}"))?
            .ok_or_else(|| {
                format!(
                    "{why}, but no `{}` is installed in `{}` or a directory above it: \
                     `{}` did not provide it. {instead}",
                    project.shown_bin(),
                    def.scope,
                    instance_id("js.install", &def.scope),
                )
            })
    }

    /// The version the project's own install of a tool at `bin` reports,
    /// run in the check's scope.
    ///
    /// # Errors
    /// Where it fails or prints nothing: no other version runs instead.
    async fn project_version(
        &self,
        def: &CheckDef,
        project: &ProjectTool,
        bin: &Utf8Path,
    ) -> Result<String, String> {
        let step = project.version_step(bin.as_str());
        let scope = def.scope.as_path();
        let tool = step.tool.as_deref();
        let (reason, instead) = project_reason(def, project);
        let refused = |why: String| {
            format!(
                "{reason}, but `{}` could not run the project's install of it ({why}). \
                 {instead}",
                step.display()
            )
        };
        if let Some(e) = self.provisioner.pin_error(scope, tool) {
            return Err(e.to_owned());
        }
        let args = self.expand(def, &step, &self.prepared.root, (None, None), &[], None)?;
        let command = self.provisioner.command(scope, tool, &step.program, &args);
        let mut plan = self
            .provisioner
            .plan(&self.prepared.root, scope, tool, command, scope)?;
        let via_mise = self.provisioner.via_mise(scope, tool);
        self.apply_mise_env(&self.prepared.root, scope, via_mise, &mut plan)
            .await?;
        plan.timeout = Duration::from_secs(600);
        match self.exec.run(&plan).await {
            Ok(out) if out.succeeded() => {
                let version = version_line(&out);
                if version.is_empty() {
                    Err(refused("it printed no version".to_owned()))
                } else {
                    Ok(version)
                }
            }
            Ok(out) => Err(refused(error_excerpt(&tail(&out, OutputFormat::ExitCode)))),
            Err(e) => Err(refused(e.to_string())),
        }
    }

    /// A step's arguments, with `tree` the checkout it runs in (the
    /// worktree root, or the merge-base checkout), `base` the merge base and
    /// `diff` the file that holds the diff from it.
    fn expand(
        &self,
        def: &CheckDef,
        step: &Step,
        tree: &Utf8Path,
        (base, diff): (Option<&str>, Option<&Utf8Path>),
        files: &[Utf8PathBuf],
        project: Option<&ProjectFile>,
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
                    self.prepared
                        .commits_from
                        .as_deref()
                        .ok_or("no merge base")?,
                    head.ok_or("no head commit")?
                )),
                Arg::Diff => args.push(diff.ok_or("no diff")?.to_string()),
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
                // `resolve_members` replaced it before the step got here.
                Arg::Members(_) => return Err("its packages were not resolved".to_owned()),
                Arg::ProjectFile => {
                    args.push(project.ok_or("no project file")?.relative.to_string());
                }
            }
        }
        Ok(args)
    }

    /// Run the check's fix steps, or its steps, in `tree` (the worktree
    /// root, or the merge-base checkout), with a temporary directory of their
    /// own where the check has one ([`CheckDef::private_temp`]).
    async fn run_steps(
        &self,
        def: &CheckDef,
        fix: bool,
        tree: &Utf8Path,
        files: &[Utf8PathBuf],
    ) -> StepsOutcome {
        if !def.private_temp {
            return self.run_steps_with(def, fix, tree, files, None).await;
        }
        let run = (&self.provisioner, self.exec.as_ref());
        let declared = self
            .mise_envs
            .get(run, &self.prepared.root, tree, &def.scope)
            .await;
        let declared = match declared {
            Ok(env) => env,
            Err(e) => return StepsOutcome::error(e, String::new()),
        };
        if !def.test_leaks.is_empty()
            && let Err(e) = self.keeps_temp(tree, &def.scope, &declared).await
        {
            return StepsOutcome::error(e, String::new());
        }
        // `mise exec` would set the repository's own over ours, and a command
        // run directly would keep ours: with none of ours, both use it.
        if TEMP_VARS.iter().any(|name| declared.contains_key(*name)) {
            return self.run_steps_with(def, fix, tree, files, None).await;
        }
        let temp = match PrivateTemp::create() {
            Ok(temp) => temp,
            Err(e) => return StepsOutcome::error(e, String::new()),
        };
        let mut ran = self
            .run_steps_with(def, fix, tree, files, Some(temp.path()))
            .await;
        if ran.outcome == Outcome::Pass && !def.test_leaks.is_empty() {
            ran = judge_leaks(def, ran, temp.left());
        }
        let removed = tokio::task::spawn_blocking(move || temp.remove())
            .await
            .unwrap_or_else(|e| Err(format!("the removal did not complete: {e}")));
        if let Err(e) = removed {
            if ran.outcome == Outcome::Pass {
                return StepsOutcome::error(e, ran.log);
            }
            ran.summary = format!("{}; {e}", ran.summary);
        }
        ran
    }

    /// The process that runs `step` of `def` with `args` in `tree`, with
    /// `temp` as its temporary directory where there is one, and whether mise
    /// runs it.
    ///
    /// # Errors
    /// Where a tool's pin or the repository's mise environment does not let it
    /// run as configured.
    async fn step_plan(
        &self,
        def: &CheckDef,
        step: &Step,
        args: &[String],
        tree: &Utf8Path,
        temp: Option<&Utf8Path>,
    ) -> Result<(ProcessPlan, bool), String> {
        let tool = step.tool.as_deref();
        let scope = def.scope.as_path();
        if let Some(e) = step
            .tools()
            .find_map(|t| self.provisioner.pin_error(scope, Some(t)))
        {
            return Err(e.to_owned());
        }
        let command = self
            .provisioner
            .command_with(scope, tool, &step.with, &step.program, args);
        let via_mise = self.provisioner.via_mise_with(scope, tool, &step.with);
        let mut plan = self
            .provisioner
            .plan_with(tree, scope, tool, &step.with, command, scope)?;
        plan.env.extend(step.env.clone());
        if let Some(temp) = temp {
            let named = TEMP_VARS.map(|name| (name.to_owned(), temp.to_string()));
            plan.env.extend(named);
        }
        self.apply_mise_env(tree, scope, via_mise, &mut plan)
            .await?;
        if let Some(flags) = step.env.get(RUSTFLAGS) {
            self.keeps_rustflags(tree, scope, flags)
                .await
                .map_err(|e| format!("`{}` did not run: {e}", step.display()))?;
        }
        if let Some(dir) = step.env.get(CARGO_TARGET_DIR) {
            self.keeps_target_dir(tree, scope, dir)
                .await
                .map_err(|e| format!("`{}` did not run: {e}", step.display()))?;
        }
        // Under everything set above. Validation refused any name the plan or
        // step could set, but not one the mise `[env]` declares: there the
        // `[env]` wins, as it does under `mise exec`.
        for (name, value) in &self.passed {
            plan.env
                .entry(name.clone())
                .or_insert_with(|| value.clone());
        }
        plan.timeout = def
            .time_limit
            .map_or(self.options.timeout, Duration::from_secs);
        Ok((plan, via_mise))
    }

    /// The diff [`Arg::Diff`] names, for `step` of `def` run in `tree`: of the
    /// Rust files of the Cargo workspace the scope is in, whose root a tool
    /// takes its paths from and which can be above the scope. `None` where
    /// none differs from the merge base.
    ///
    /// # Errors
    /// Where cargo does not say where the workspace is, or it is not in
    /// `tree`, or the diff cannot be read or written.
    async fn base_diff(
        &self,
        def: &CheckDef,
        step: &Step,
        tree: &Utf8Path,
        temp: Option<&Utf8Path>,
    ) -> Result<Option<BaseDiff>, String> {
        let base = self.prepared.merge_base.clone().ok_or("no merge base")?;
        let args = ["locate-project", "--workspace", "--message-format", "plain"];
        let args = args.map(ToOwned::to_owned);
        let (plan, _) = self.step_plan(def, step, &args, tree, temp).await?;
        let located = self.exec.run(&plan).await.map_err(|e| e.to_string())?;
        if !located.succeeded() {
            return Err(format!(
                "`{}` failed: {}",
                plan.display(),
                error_excerpt(&tail(&located, OutputFormat::ExitCode))
            ));
        }
        let manifest = String::from_utf8_lossy(&located.stdout).trim().to_owned();
        let tree = tree.to_owned();
        let read = move || {
            let root = Utf8Path::new(&manifest)
                .parent()
                .and_then(|dir| dir.canonicalize_utf8().ok())
                .ok_or_else(|| format!("cargo names no workspace manifest: `{manifest}`"))?;
            let tree = tree.canonicalize_utf8().map_err(|e| e.to_string())?;
            let workspace = root
                .strip_prefix(&tree)
                .map_err(|_| format!("its Cargo workspace is {root}, outside the repository"))?;
            let diff = git::rust_diff(&root, &base).map_err(|e| e.to_string())?;
            if diff.is_empty() {
                return Ok(None);
            }
            let unwritten = |e: std::io::Error| format!("no temporary file: {e}");
            let dir = tempfile::tempdir().map_err(unwritten)?;
            let file = Utf8Path::from_path(dir.path())
                .ok_or("temporary directory is not UTF-8")?
                .join("changes.diff");
            std::fs::write(&file, diff).map_err(unwritten)?;
            Ok(Some(BaseDiff {
                _dir: dir,
                file,
                workspace: workspace.to_owned(),
            }))
        };
        tokio::task::spawn_blocking(read)
            .await
            .map_err(|e| e.to_string())?
    }

    /// Whether cargo, run as `step` is, says that no package of `packages`
    /// has a library that can have doctests. `false` wherever it does not
    /// say, so that the step runs and cargo decides.
    async fn has_no_doctests(
        &self,
        def: &CheckDef,
        step: &Step,
        packages: &Packages,
        tree: &Utf8Path,
        temp: Option<&Utf8Path>,
    ) -> bool {
        let args = cargo_workspace::METADATA.map(ToOwned::to_owned);
        let Ok((plan, _)) = self.step_plan(def, step, &args, tree, temp).await else {
            return false;
        };
        match self.exec.run(&plan).await {
            Ok(out) if out.succeeded() && !out.truncated => {
                cargo_workspace::no_doctests(&out.stdout, packages)
            }
            _ => false,
        }
    }

    /// `steps`, each with its place among them, and one with
    /// [`Arg::Members`] repeated for each set of features its packages need.
    ///
    /// # Errors
    /// Where cargo does not list the workspace's members, or the features
    /// cannot be selected in them.
    async fn resolve_members(
        &self,
        def: &CheckDef,
        steps: &[Step],
        tree: &Utf8Path,
        temp: Option<&Utf8Path>,
    ) -> Result<Vec<(usize, Step)>, String> {
        let mut out = Vec::new();
        for (index, step) in steps.iter().enumerate() {
            let Some(select) = step.members() else {
                out.push((index, step.clone()));
                continue;
            };
            let unread = |why: String| {
                format!(
                    "cannot build `{}`: `cargo metadata` {why}, so the workspace's members are \
                     not known",
                    step.display()
                )
            };
            let args = cargo_workspace::METADATA.map(ToOwned::to_owned);
            let (plan, _) = self.step_plan(def, step, &args, tree, temp).await?;
            let listed = match self.exec.run(&plan).await {
                Ok(listed) if listed.succeeded() && !listed.truncated => listed,
                Ok(listed) if listed.truncated => {
                    return Err(unread("printed more than is read".to_owned()));
                }
                Ok(listed) => {
                    let why = error_excerpt(&tail(&listed, OutputFormat::ExitCode));
                    return Err(unread(format!("failed: {why}")));
                }
                Err(e) => return Err(unread(format!("did not run: {e}"))),
            };
            let runs = cargo_workspace::member_runs(&listed.stdout, select)
                .map_err(|e| format!("cannot build `{}`: {e}", step.display()))?;
            out.extend(runs.iter().map(|args| (index, step.with_members(args))));
        }
        Ok(out)
    }

    /// [`Self::run_steps`], with `temp` as every step's temporary directory,
    /// or the caller's where there is none. The steps are the check's
    /// solution steps where the project file found in `tree` is a
    /// solution-style project.
    async fn run_steps_with(
        &self,
        def: &CheckDef,
        fix: bool,
        tree: &Utf8Path,
        files: &[Utf8PathBuf],
        temp: Option<&Utf8Path>,
    ) -> StepsOutcome {
        let project = match project::find(def, tree) {
            Ok(project) => project,
            Err(why) => return StepsOutcome::error(why, String::new()),
        };
        let steps = if fix {
            &def.fix
        } else if project.as_ref().is_some_and(|p| p.solution) {
            &def.solution_steps
        } else {
            &def.steps
        };
        let steps = match self.resolve_members(def, steps, tree, temp).await {
            Ok(steps) => steps,
            Err(e) => return StepsOutcome::error(e, String::new()),
        };
        let given_diff = steps.iter().find(|(_, s)| s.args.contains(&Arg::Diff));
        let diff = match given_diff {
            None => None,
            Some((_, step)) => match self.base_diff(def, step, tree, temp).await {
                Ok(Some(diff)) => Some(diff),
                Ok(None) => {
                    return StepsOutcome::pass(
                        "no Rust file changed since the merge base, so nothing was built"
                            .to_owned(),
                    );
                }
                Err(e) => {
                    return StepsOutcome::error(
                        format!("cannot read what changed since the merge base: {e}"),
                        String::new(),
                    );
                }
            },
        };
        // Where the paths a tool prints start.
        let printed_from = diff
            .as_ref()
            .map_or(def.scope.as_path(), |d| d.workspace.as_path());
        let base = (
            self.prepared.merge_base.as_deref(),
            diff.as_ref().map(|d| d.file.as_path()),
        );
        let mut last: Option<ProcessOutput> = None;
        let mut passed = "passed".to_owned();
        for (index, step) in &steps {
            if let Some(packages) = &step.doctests_of
                && self.has_no_doctests(def, step, packages, tree, temp).await
            {
                // The plan still names the step, so the result says why it
                // did not run.
                passed += &format!(
                    "; `{}` left out, as none of its packages has a library that can have doctests",
                    step.display()
                );
                continue;
            }
            let args = match self.expand(def, step, tree, base, files, project.as_ref()) {
                Ok(args) => args,
                Err(e) => {
                    return StepsOutcome::error(
                        format!("cannot build `{}`: {e}", step.display()),
                        String::new(),
                    );
                }
            };
            let (plan, via_mise) = match self.step_plan(def, step, &args, tree, temp).await {
                Ok(planned) => planned,
                Err(e) => return StepsOutcome::error(e, String::new()),
            };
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
                        plan.timeout.as_secs()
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
            if step.tool.as_deref() == Some(CROSS_TOOL)
                && let Some(why) = parse::cross_did_not_build(&output)
            {
                let excerpt = error_excerpt(&tail(&output, OutputFormat::ExitCode));
                return StepsOutcome::error(
                    format!("`{}` could not run: {why} ({excerpt})", step.display()),
                    tail(&output, def.output),
                );
            }
            if step.tool.as_deref() == Some(MUTANTS_TOOL)
                && let Some(why) = parse::mutants_not_tested(&output)
            {
                let excerpt = error_excerpt(&tail(&output, OutputFormat::ExitCode));
                return StepsOutcome::error(
                    format!(
                        "`{}` could not test the mutants: {why} ({excerpt})",
                        step.display()
                    ),
                    tail(&output, def.output),
                );
            }
            if !output.succeeded() {
                let findings = parse::findings(
                    def.output,
                    &def.check,
                    tree,
                    printed_from,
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
                        let hint = lockfile_hint(def.ecosystem, &output.stderr)
                            .map_or_else(String::new, |h| format!("; {h}"));
                        format!("`{}` failed ({code}){hint}", step.display())
                    } else {
                        format!("{} finding(s) ({code})", findings.len())
                    },
                    incomplete: output.truncated || findings.len() >= parse::MAX_FINDINGS,
                    findings,
                    log: tail(&output, def.output),
                    failed_at: Some((*index, output.exit_code)),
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
                    steps
                        .last()
                        .map_or_else(String::new, |(_, step)| step.display()),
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
        StepsOutcome::pass(passed)
    }

    /// Run a check that rewrites tracked files ([`WORKTREE_WRITER`]) in the
    /// worktree, judge it by the files its command changed, and put back the
    /// tracked ones that had no uncommitted changes, whatever the command's
    /// result. A tree that cannot be read before the command means it does
    /// not run; one that cannot be read or put back after it is an error.
    async fn run_writer(&self, def: &CheckDef, files: &[Utf8PathBuf]) -> StepsOutcome {
        let root = self.prepared.root.clone();
        let before = tokio::task::spawn_blocking(move || BeforeWriter::read(&root))
            .await
            .unwrap_or_else(|e| Err(format!("the read did not complete: {e}")));
        let before = match before {
            Ok(before) => before,
            Err(e) => {
                return StepsOutcome::error(
                    format!("the state of the working tree cannot be read, so nothing ran: {e}"),
                    String::new(),
                );
            }
        };
        // Until the tree is known to be as it was, it may not be: this also
        // covers a panic between here and there.
        let was_changed = self.tree_left_changed.swap(true, Ordering::SeqCst);
        let ran = self.run_steps(def, false, &self.prepared.root, files).await;
        let command = def.steps.first().map_or_else(String::new, Step::display);
        let root = self.prepared.root.clone();
        let written = tokio::task::spawn_blocking(move || before.settle(&root))
            .await
            .unwrap_or_else(|e| Err(format!("the restore did not complete: {e}")));
        match written {
            Ok(written) => {
                if !written.left_changed() {
                    self.tree_left_changed.store(was_changed, Ordering::SeqCst);
                }
                judge_writer(&command, ran, &written)
            }
            Err(e) => {
                let mut summary =
                    format!("the tree could not be read or restored after `{command}`: {e}");
                if ran.outcome != Outcome::Pass {
                    summary = format!("{}; {summary}", ran.summary);
                }
                StepsOutcome::error(summary, ran.log)
            }
        }
    }

    /// A throwaway copy of the tree under test, for an
    /// [`CheckDef::isolated`] check: removed when the returned directory
    /// drops. Canonical, for the reason [`Self::base_tree`] is.
    async fn isolated_tree(&self) -> Result<(tempfile::TempDir, Utf8PathBuf), String> {
        Self::copy_of(self.prepared.root.clone(), self.prepared.tracked.clone()).await
    }

    /// A throwaway copy of `files` under `root`, removed when the returned
    /// directory drops; canonical, as [`Self::isolated_tree`] is.
    async fn copy_of(
        root: Utf8PathBuf,
        files: Vec<Utf8PathBuf>,
    ) -> Result<(tempfile::TempDir, Utf8PathBuf), String> {
        let dir = tempfile::tempdir().map_err(|e| format!("no temporary directory: {e}"))?;
        let at = Utf8Path::from_path(dir.path())
            .ok_or_else(|| "temporary directory is not UTF-8".to_owned())?
            .canonicalize_utf8()
            .map_err(|e| format!("cannot resolve the temporary directory: {e}"))?
            .join("tree");
        let target = at.clone();
        tokio::task::spawn_blocking(move || copy_tree(&root, &files, &target))
            .await
            .map_err(|e| e.to_string())??;
        Ok((dir, at))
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
                // Canonical, as the head root is: a tool reports the real
                // path of the directory it runs in, and with `TMPDIR` reached
                // through a symlink (or macOS's `/var` → `/private/var`) a
                // path under the symlink would not prefix it, so no
                // merge-base finding would ever match a head one.
                let at = Utf8Path::from_path(dir.path())
                    .ok_or_else(|| "temporary directory is not UTF-8".to_owned())?
                    .canonicalize_utf8()
                    .map_err(|e| format!("cannot resolve the temporary directory: {e}"))?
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

    /// Compare a head failure with the same check on the merge base. A
    /// baseline that cannot be established (no merge-base checkout, a base
    /// run that errored, or one that failed with no finding read from it
    /// while the head has some) is an error, never an empty base that
    /// would call every finding new without saying so.
    /// `routed` says whether `def` runs the project's own install of its
    /// tool, which the merge-base checkout then borrows from the head.
    async fn baseline(
        &self,
        def: &CheckDef,
        routed: bool,
        head: &StepsOutcome,
        result: &mut CheckResult,
    ) {
        let tree = match self.base_tree().await {
            Ok(tree) => tree,
            Err(e) => {
                result.baseline_unavailable(&e);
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
                result.baseline_unavailable(&e);
                return;
            }
        };
        // An isolated check rewrites tracked files, so its base run gets its
        // own copy too: in the shared checkout it would change what every
        // later baseline run reads there.
        let (_copy, tree) = if def.isolated {
            match Self::copy_of(tree, at_base.iter().cloned().collect()).await {
                Ok((dir, at)) => (Some(dir), at),
                Err(e) => {
                    result.baseline_unavailable(&e);
                    return;
                }
            }
        } else {
            (None, tree)
        };
        if routed && let Err(e) = link_installed(&self.prepared.root, &tree, &def.scope) {
            result.baseline_unavailable(&e);
            return;
        }
        let files: Vec<Utf8PathBuf> = Self::operands(def, &self.input_files(def))
            .into_iter()
            .filter(|f| at_base.contains(f))
            .collect();
        if files.is_empty() && def.steps.iter().any(|s| s.args.contains(&Arg::Files))
            || project::no_workflow(def, &tree, &at_base).is_some()
        {
            // None of the files it reads exist on the merge base, so no finding
            // can already be there: every one is new.
            result.apply_baseline(&BTreeMap::new(), None);
            return;
        }
        let base = if def.ecosystem == Ecosystem::Rust && !commits_lockfile(&at_base, &def.scope) {
            self.run_steps(&def.unlocked(), false, &tree, &files).await
        } else {
            self.run_steps(def, false, &tree, &files).await
        };
        if let Some(why) = unavailable(head, &base) {
            result.baseline_unavailable(&why);
            return;
        }
        let reason = incomparable(head, &base);
        result.apply_baseline(&fingerprint_counts(&base.findings), reason.as_deref());
    }

    /// The check's result, run as `pass` says; `None` only for
    /// [`Pass::Plan`], where the check would run its steps.
    async fn run_check(
        &self,
        planned: &PlannedCheck,
        prior: &BTreeMap<String, Outcome>,
        pass: Pass,
    ) -> Option<CheckResult> {
        let def = &planned.def;
        let id = def.instance_id();
        let make = |outcome, summary: String| CheckResult::new(&id, &def.check, outcome, summary);

        if let Some(why) = self.prepared.skipped(def) {
            return Some(make(Outcome::Skipped, why));
        }
        if def.needs_base && (self.prepared.merge_base.is_none() || self.head_sha().is_none()) {
            return Some(if self.prepared.ci {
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
            });
        }
        if let Some(why) = self.prepared.check_errors.get(&def.check) {
            return Some(make(Outcome::Error, why.clone()));
        }
        // A plan is made before the prerequisites run.
        for required in def.requires.iter().filter(|_| pass != Pass::Plan) {
            match prior.get(required) {
                Some(Outcome::Pass | Outcome::Cached | Outcome::Skipped) => {}
                Some(other) => {
                    return Some(make(
                        Outcome::Error,
                        format!(
                            "prerequisite `{required}` did not pass ({})",
                            other.as_str()
                        ),
                    ));
                }
                None => {
                    return Some(make(
                        Outcome::Error,
                        format!("prerequisite `{required}` did not run"),
                    ));
                }
            }
        }
        if def.ecosystem == Ecosystem::Rust
            && let Some(e) = self.toolchain_errors.get(&def.instance_id())
        {
            return Some(make(Outcome::Error, e.clone()));
        }
        // Before the cache: a project file need not be tracked, so removing
        // one can leave the cache key unchanged.
        if let Err(why) = project::find(def, &self.prepared.root) {
            return Some(make(Outcome::Error, why));
        }
        let project = match self.project_tool(def) {
            Ok(project) => project,
            Err(why) => return Some(make(Outcome::Error, why)),
        };
        // The cache key hashes the planned definition: the routed one names
        // the entry by its absolute path, which moves with the checkout. The
        // route is in the key through the versions, which name the package.
        let planned_def = def;
        // Until the cache has been asked, a routed check is its steps with
        // the entry at its unresolved path: a checkout whose install was
        // served from the cache has no `node_modules`, and needs none to
        // serve this check's pass from it too.
        let shown = project.map(|project| route(def, project, &project.shown_bin()));
        let def = shown.as_ref().unwrap_or(def);

        let steps_tools: Vec<&str> = if self.options.fix {
            def.tools()
        } else {
            let mut t: Vec<&str> = def.steps.iter().flat_map(Step::tools).collect();
            t.sort_unstable();
            t.dedup();
            t
        };
        let mut versions = Vec::new();
        for tool in steps_tools {
            match self.tool_version(tool, &def.scope).await {
                Ok(version) => versions.push((tool.to_owned(), version)),
                Err(e) => return Some(make(Outcome::Error, e)),
            }
        }
        // From here on every result names the version each tool reported.
        let made = |outcome, summary: String, versions: &[(String, String)]| {
            with_tools(make(outcome, summary), versions)
        };

        let mise_env = match self.mise_env_key(&def.scope).await {
            Ok(env) => env,
            Err(e) => return Some(made(Outcome::Error, e, &versions)),
        };
        let inputs = self.input_files(def);
        let files = Self::operands(def, &inputs);
        if def.steps.iter().any(|s| s.args.contains(&Arg::Files)) && files.is_empty() {
            return Some(made(
                Outcome::Pass,
                "no matching files".to_owned(),
                &versions,
            ));
        }
        // Before the cache: a directory git does not list can appear and
        // leave the cache key unchanged.
        if let Some(why) = project::no_workflow(def, &self.prepared.root, &self.prepared.tracked) {
            return Some(made(Outcome::Pass, why.to_owned(), &versions));
        }

        // `None`: no key, so nothing is served from the cache or stored.
        let hashed = match def.inputs {
            _ if self.options.fix => None,
            Inputs::Files { .. } | Inputs::Repository
                if !scope_in_place(&self.prepared.root, &def.scope) =>
            {
                None
            }
            Inputs::Files { .. } | Inputs::Repository => {
                self.hash_files(&inputs).await.map(|files| (files, None))
            }
            Inputs::CommitRange => Some((
                Vec::new(),
                self.prepared
                    .commits_from
                    .clone()
                    .zip(self.head_sha().map(str::to_owned)),
            )),
            Inputs::Uncacheable => Some((Vec::new(), None)),
        };
        let hashed = match hashed {
            Some((files, range)) if def.exclusive.as_deref() == Some(WORKTREE_WRITER) => {
                match self.mark_untracked(files).await {
                    Ok(files) => Some((files, range)),
                    Err(e) => return Some(made(Outcome::Error, e, &versions)),
                }
            }
            other => other,
        };
        // An inherited variable every step sets itself (`RUSTFLAGS`, under
        // `rust.rustflags`) reaches none of them, and the value they set is
        // in the definition: the caller's would only miss the cache.
        let inherited = self.key_env.iter().filter(|(name, _)| {
            let steps = &planned_def.steps;
            !steps.iter().all(|step| step.env.contains_key(name))
        });
        let env: Vec<(String, String)> = inherited.chain(&mise_env).cloned().collect();
        let base = self.prepared.merge_base.clone();
        let base = base.filter(|_| planned_def.is_given_base());
        let key_for = |tool_versions: Vec<(String, String)>| {
            let (files, range) = hashed.clone()?;
            cache::key(
                planned_def,
                &KeyInputs {
                    tool_versions,
                    files,
                    range,
                    base: base.clone(),
                    env: env.clone(),
                },
            )
        };
        let cached = |key: &Option<String>| {
            pass != Pass::Rerun && key.as_ref().is_some_and(|k| self.cache.get(k).is_some())
        };
        // A routed check's pass is stored under two keys: this one, which a
        // run can compute before the install's entry exists, and the one
        // below, which adds the version the installed entry reported. Both
        // are stored only by a run that ran the entry on these inputs, every
        // tracked file among them, the lockfile that pinned it included.
        // A check that hashes fewer files may miss the lockfile, so it gets
        // no such key.
        let mut keys = Vec::new();
        if let Some(project) = project.filter(|_| planned_def.inputs == Inputs::Repository) {
            let mut unresolved = versions.clone();
            unresolved.push((project.package.clone(), "unresolved".to_owned()));
            let key = key_for(unresolved);
            // The cached pass names the version its run's entry reported.
            if let Some(stored) = key
                .as_ref()
                .filter(|_| pass != Pass::Rerun)
                .and_then(|k| self.cache.get(k))
            {
                let mut shown = versions.clone();
                shown.extend(
                    stored
                        .tools
                        .get(&project.package)
                        .map(|v| (project.package.clone(), v.clone())),
                );
                return Some(made(
                    Outcome::Cached,
                    "inputs unchanged since a cached pass".to_owned(),
                    &shown,
                ));
            }
            keys.extend(key);
        }
        // Its other key names the version of an entry only the install
        // provides: a plan that cannot serve it from the cache by now
        // runs it.
        if pass == Pass::Plan && project.is_some() {
            return None;
        }

        // Past the cache: the project's install is what provides its own
        // tool, and the check runs the entry it installed.
        let routed = match project {
            Some(project) => {
                let bin = match self.project_bin(planned_def, project) {
                    Ok(bin) => bin,
                    Err(why) => return Some(made(Outcome::Error, why, &versions)),
                };
                let routed = route(planned_def, project, bin.as_str());
                match self.project_version(&routed, project, &bin).await {
                    Ok(version) => versions.push((project.package.clone(), version)),
                    Err(e) => return Some(made(Outcome::Error, e, &versions)),
                }
                Some(routed)
            }
            None => None,
        };
        let is_routed = routed.is_some();
        let def = routed.as_ref().unwrap_or(def);
        let make = |outcome, summary: String| made(outcome, summary, &versions);

        let key = key_for(versions.clone());
        if cached(&key) {
            return Some(make(
                Outcome::Cached,
                "inputs unchanged since a cached pass".to_owned(),
            ));
        }
        if pass == Pass::Plan {
            return None;
        }
        keys.extend(key);

        if self.options.fix && !def.fix.is_empty() {
            let fixed = self.run_steps(def, true, &self.prepared.root, &files).await;
            if fixed.outcome == Outcome::Error {
                return Some(make(Outcome::Error, format!("--fix: {}", fixed.summary)));
            }
        }
        let ran = if def.isolated {
            match self.isolated_tree().await {
                Ok((_dir, tree)) => self.run_steps(def, false, &tree, &files).await,
                Err(e) => return Some(make(Outcome::Error, e)),
            }
        } else if def.exclusive.as_deref() == Some(WORKTREE_WRITER) {
            self.run_writer(def, &files).await
        } else {
            self.run_steps(def, false, &self.prepared.root, &files)
                .await
        };
        let mut result = make(ran.outcome, ran.summary.clone());
        result.findings = ran.findings.clone();
        result.log = ran.log.clone();

        if result.outcome == Outcome::Fail && planned.baseline {
            self.baseline(def, is_routed, &ran, &mut result).await;
        }
        if result.outcome.is_blocking()
            && let Some(waiver) = self.prepared.waivers.for_check(def)
        {
            result.summary = format!("{} (waived)", result.summary);
            result.waived_outcome = Some(result.outcome);
            result.outcome = Outcome::Waived;
            result.waiver = Some(waiver.clone());
        }
        if !self.tree_left_changed.load(Ordering::SeqCst)
            && let Ok(mut pending) = self.pending.lock()
        {
            for key in keys {
                pending.push((key, result.clone()));
            }
        }
        Some(result)
    }

    /// The prerequisites in `wave` that must run whatever the cache holds:
    /// each that a planned check requires which will run its steps, and so
    /// needs what the prerequisite leaves on disk (`node_modules`, `.venv`),
    /// which a pass served from the cache does not. A check whose plan
    /// panicked counts as one that runs.
    async fn reruns(&self, wave: &[usize]) -> BTreeSet<usize> {
        let planned = &self.prepared.planned;
        let mut out = BTreeSet::new();
        for &index in wave {
            let id = planned[index].def.instance_id();
            for dependent in planned.iter().filter(|p| p.def.requires.contains(&id)) {
                let plan = caught(self.run_check(dependent, &BTreeMap::new(), Pass::Plan)).await;
                if !matches!(plan, Ok(Some(_))) {
                    out.insert(index);
                    break;
                }
            }
        }
        out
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

/// The order in which the checks of `wave` are offered a job: those marked
/// first, as the configuration lists them, then the rest as planned.
fn queue(planned: &[PlannedCheck], mut wave: Vec<usize>) -> Vec<usize> {
    wave.sort_by_key(|&i| planned[i].def.start_first.unwrap_or(usize::MAX));
    wave
}

/// Take from `waiting` ([`queue`]) the next check to start: the first whose
/// exclusive group is not in `busy`, the groups of the checks now running.
fn next_check(
    planned: &[PlannedCheck],
    waiting: &mut Vec<usize>,
    busy: &[Option<&str>],
) -> Option<usize> {
    let at = waiting.iter().position(|&i| {
        let group = planned[i].def.exclusive.as_deref();
        group.is_none() || !busy.contains(&group)
    })?;
    Some(waiting.remove(at))
}

/// A Rust toolchain a check needs installed before it starts.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum RustToolchain {
    /// The one the toolchain file in this repository-relative directory
    /// names.
    File(Utf8PathBuf),
    /// rustup's nightly, for a step run on [`NIGHTLY_TOOL`].
    Nightly,
    /// The one of this version, for a step that runs `cargo +VERSION`
    /// ([`Step::rust_version`]).
    Version(String),
    /// The standard library for `triple`, in the toolchain of the directory
    /// `dir`, for a step that builds for it ([`Step::rustup_target`]).
    Target { dir: Utf8PathBuf, triple: String },
}

/// Install the Rust toolchain every planned Rust check runs on, once per
/// toolchain and one at a time, before any check starts: the one its
/// scope's toolchain file names, or rustup's nightly for a check whose steps
/// run on [`NIGHTLY_TOOL`] (`[rust] fmt = "nightly"`), which never reads the
/// file, any version a step names (`rust.msrv-test#VERSION`), and then the
/// standard library of any target one builds for (`rust.targets#TRIPLE`).
/// Returns, per Rust check instance id, why its toolchain could not be
/// provisioned, and one notice per failed install.
///
/// A scope no tracked toolchain file covers uses the default toolchain, and
/// a `rustup` that is not installed means the toolchain is not rustup's to
/// manage: neither is provisioned here, and the `cargo` probe reports a
/// toolchain that does not work. Nightly, a named version and a target are
/// different: `cargo +nightly` is rustup's syntax, and only rustup can say that
/// a target's standard library is there, so without rustup the check cannot
/// run, and says so.
async fn provision_rust_toolchains(
    prepared: &Prepared,
    provisioner: &Provisioner,
    exec: &dyn Exec,
    mise_envs: &MiseEnvs,
    timeout: Duration,
) -> (BTreeMap<String, String>, Vec<String>) {
    let tracked: BTreeSet<Utf8PathBuf> = prepared.tracked.iter().cloned().collect();
    let mut installed: BTreeMap<RustToolchain, Result<(), String>> = BTreeMap::new();
    let mut errors = BTreeMap::new();
    let mut notices = Vec::new();
    for planned in &prepared.planned {
        let def = &planned.def;
        if def.ecosystem != Ecosystem::Rust || prepared.skipped(def).is_some() {
            continue;
        }
        let file = rust_toolchain_dir(&tracked, &def.scope);
        let mut toolchains = Vec::new();
        if def.tools().contains(&NIGHTLY_TOOL) {
            toolchains.push(RustToolchain::Nightly);
        } else if let Some(dir) = &file {
            toolchains.push(RustToolchain::File(dir.clone()));
        }
        let versions = def.steps.iter().filter_map(Step::rust_version);
        toolchains.extend(versions.map(|v| RustToolchain::Version(v.to_owned())));
        let targets = def.steps.iter().filter_map(Step::rustup_target);
        toolchains.extend(targets.map(|triple| RustToolchain::Target {
            dir: file.clone().unwrap_or_else(|| match def.scope.as_str() {
                "." => Utf8PathBuf::new(),
                _ => def.scope.clone(),
            }),
            triple: triple.to_owned(),
        }));
        for toolchain in toolchains {
            let result = if let Some(known) = installed.get(&toolchain) {
                known.clone()
            } else {
                let result = install_rust_toolchain(
                    prepared,
                    provisioner,
                    exec,
                    mise_envs,
                    timeout,
                    &toolchain,
                )
                .await;
                if let Err(e) = &result {
                    notices.push(e.clone());
                }
                installed.insert(toolchain, result.clone());
                result
            };
            if let Err(e) = result {
                // What comes after it goes into it, or is of no use to the
                // check without it.
                errors.insert(def.instance_id(), e);
                break;
            }
        }
    }
    (errors, notices)
}

/// `rustup toolchain install`: in the toolchain file's directory, or at the
/// repository root for nightly with rustfmt and for a named version. For a
/// target, `rustup target add` in the directory whose toolchain it is for.
async fn install_rust_toolchain(
    prepared: &Prepared,
    provisioner: &Provisioner,
    exec: &dyn Exec,
    mise_envs: &MiseEnvs,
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
        RustToolchain::Version(version) => (
            "cargo",
            provisioner.rust_version_install(version),
            Utf8Path::new(""),
        ),
        RustToolchain::Target { dir, triple } => {
            ("cargo", provisioner.rust_target_add(triple), dir.as_path())
        }
    };
    let mut plan = provisioner
        .plan(&prepared.root, Utf8Path::new("."), Some(tool), command, dir)
        .map_err(|e| format!("the Rust toolchain could not be provisioned: {e}"))?;
    mise_envs
        .apply(
            (provisioner, exec),
            (&prepared.root, &prepared.root, dir),
            provisioner.via_mise(Utf8Path::new("."), Some(tool)),
            &mut plan,
        )
        .await
        .map_err(|e| format!("the Rust toolchain could not be provisioned: {e}"))?;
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
        Err(ExecError::NotFound { .. }) if matches!(toolchain, RustToolchain::Version(_)) => {
            Err(failed(
                "did not start: rustup is not installed, and `[[rust.msrv-test.toolchain]]` runs \
                 `cargo +VERSION`, which needs it",
            ))
        }
        Err(ExecError::NotFound { .. }) if matches!(toolchain, RustToolchain::Target { .. }) => {
            Err(failed(
                "did not start: rustup is not installed, and `rust.targets` needs it to install \
                 the target's standard library",
            ))
        }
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
    run_observed(prepared, provisioner, exec, cache, options, &|_| ()).await
}

/// [`run`], calling `finished` once with each result the report will hold, as
/// soon as it is known: a check's when the check ends, and [`TREE_CHECK`]'s
/// after the last check. It is called between scheduling decisions, so it
/// should return promptly.
pub async fn run_observed(
    mut prepared: Prepared,
    provisioner: Provisioner,
    exec: Arc<dyn Exec>,
    cache: ResultCache,
    options: RunOptions,
    finished: &(dyn Fn(&CheckResult) + Sync),
) -> Report {
    let stopwatch = Stopwatch::start();
    // Tools report the real path of the directory they run in, and a
    // finding's path is made repository-relative by stripping the root, so
    // the root must be real too (the merge-base checkout is made the same
    // way). A root that cannot be resolved is kept as given: git found it.
    if let Ok(real) = prepared.root.canonicalize_utf8() {
        prepared.root = real;
    }
    let jobs = options.jobs.max(1);
    let mut notices = prepared.notices.clone();
    if provisioner.mode == Provision::Path {
        notices.push(
            "tools are taken from PATH, so their versions are not pinned by vibe-check".to_owned(),
        );
    }
    let mut guard = if options.fix {
        None
    } else {
        Some(TreeGuard::start(&prepared.root).await)
    };
    let pass = prepared
        .config
        .env
        .as_ref()
        .map(EnvConfig::names)
        .unwrap_or_default();
    let host: Vec<(String, String)> = std::env::vars().collect();
    let passed = passed_env(host.iter().cloned(), &pass);
    notices.extend(replaced_rustflags(&prepared.planned, &host));
    let mise_envs = MiseEnvs {
        passed: passed.clone(),
        host: host.iter().cloned().collect(),
        ..MiseEnvs::default()
    };
    let (toolchain_errors, provisioning) = provision_rust_toolchains(
        &prepared,
        &provisioner,
        exec.as_ref(),
        &mise_envs,
        options.timeout,
    )
    .await;
    notices.extend(provisioning);
    if let Some(guard) = &mut guard {
        guard.observe("provisioning the Rust toolchains", "").await;
    }
    let engine = Arc::new(Engine {
        key_env: keyed_env(host, &pass),
        passed,
        mise_envs,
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
        pending: Mutex::new(Vec::new()),
        tree_left_changed: AtomicBool::new(false),
    });

    let mut outcomes: BTreeMap<String, Outcome> = BTreeMap::new();
    let mut results: Vec<CheckResult> = Vec::new();

    for wave in waves(&engine.prepared.planned) {
        let writes = wave
            .iter()
            .any(|&i| engine.prepared.planned[i].def.exclusive.as_deref() == Some(WORKTREE_WRITER));
        // Writers run last, so once one starts the guard has seen every
        // other check.
        let watched = if writes {
            None
        } else {
            // A skipped check changes nothing, so it is not blamed, and a
            // skipped command is no reason to watch the untracked files.
            let ids: Vec<String> = wave
                .iter()
                .map(|&i| &engine.prepared.planned[i].def)
                .filter(|def| engine.prepared.skipped(def).is_none())
                .map(CheckDef::instance_id)
                .collect();
            let (commands, builtins): (Vec<&str>, Vec<&str>) = ids
                .iter()
                .map(String::as_str)
                .partition(|id| id.starts_with("repo.command."));
            // An untracked file is blamed on the commands, but a builtin
            // check in the same wave may have written it.
            let untracked_by = if builtins.is_empty() {
                format!("running {}", commands.join(", "))
            } else {
                format!(
                    "running {} (or a builtin check in the same wave may have written it: {})",
                    commands.join(", "),
                    builtins.join(", ")
                )
            };
            let during = if ids.is_empty() {
                "no check was running".to_owned()
            } else {
                format!("running {}", ids.join(", "))
            };
            Some((during, untracked_by, !commands.is_empty()))
        };
        if let (Some(guard), Some((_, _, true))) = (&mut guard, &watched) {
            guard.watch_untracked().await;
        }
        let mut set = tokio::task::JoinSet::<CheckResult>::new();
        let prior = Arc::new(outcomes.clone());
        let reruns = engine.reruns(&wave).await;
        let planned = &engine.prepared.planned;
        let mut waiting = queue(planned, wave);
        // Each running check's task, with its exclusive group.
        let mut running: Vec<(tokio::task::Id, Option<&str>)> = Vec::new();
        loop {
            let busy: Vec<Option<&str>> = running.iter().map(|(_, group)| *group).collect();
            let next = if running.len() < jobs {
                next_check(planned, &mut waiting, &busy)
            } else {
                None
            };
            let Some(index) = next else {
                // Every job is taken, or every waiting check's group is.
                let Some(joined) = set.join_next_with_id().await else {
                    break;
                };
                let ended = match &joined {
                    Ok((task, _)) => *task,
                    Err(e) => e.id(),
                };
                running.retain(|(task, _)| *task != ended);
                match joined {
                    Ok((_, result)) => {
                        finished(&result);
                        outcomes.insert(result.id.clone(), result.outcome);
                        results.push(result);
                    }
                    Err(e) => notices.push(format!("a check task failed to complete: {e}")),
                }
                continue;
            };
            let group = planned[index].def.exclusive.as_deref();
            let pass = if reruns.contains(&index) {
                Pass::Rerun
            } else {
                Pass::Run
            };
            let engine = Arc::clone(&engine);
            let prior = Arc::clone(&prior);
            let task = set.spawn(async move {
                let planned = &engine.prepared.planned[index];
                let id = planned.def.instance_id();
                let started = Stopwatch::start();
                let mut result = match caught(engine.run_check(planned, &prior, pass)).await {
                    Ok(Some(result)) => result,
                    Ok(None) => CheckResult::new(
                        &id,
                        &planned.def.check,
                        Outcome::Error,
                        "the check did not report a result",
                    ),
                    Err(_) => CheckResult::new(
                        &id,
                        &planned.def.check,
                        Outcome::Error,
                        "vibe-check panicked while running this check",
                    ),
                };
                result.duration_ms = started.elapsed_ms();
                // Set here so that no way a check can end leaves it out, a
                // cached pass included.
                result.description.clone_from(&planned.def.description);
                result
            });
            running.push((task.id(), group));
        }
        if let (Some(guard), Some((during, commands, _))) = (&mut guard, &watched) {
            guard.observe(during, commands).await;
        }
    }
    engine.cleanup().await;
    // A pass from a run that changed a tracked file was keyed on the inputs
    // before the change; stored, it would be served as cached on a re-run
    // that no longer rewrites anything, and the tree error would vanish.
    if guard.as_ref().is_none_or(TreeGuard::clean)
        && let Ok(mut pending) = engine.pending.lock()
    {
        for (key, result) in pending.drain(..) {
            engine.cache.put(&key, &result);
        }
    }
    if let Some(tree) = guard.and_then(TreeGuard::result) {
        finished(&tree);
        results.push(tree);
    }

    // A check whose task was lost entirely still appears, as an error.
    for p in &engine.prepared.planned {
        let id = p.def.instance_id();
        if !outcomes.contains_key(&id) {
            let mut lost = CheckResult::new(
                &id,
                &p.def.check,
                Outcome::Error,
                "the check did not report a result",
            );
            lost.description.clone_from(&p.def.description);
            finished(&lost);
            results.push(lost);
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
    use crate::tools::ToolMap;
    use vibe_check_core::config::Config;
    use vibe_check_testkit::TestRepo;

    fn paths(list: &[&str]) -> Vec<Utf8PathBuf> {
        list.iter().map(Utf8PathBuf::from).collect()
    }

    fn read(repo: &TestRepo, path: &str) -> Option<String> {
        std::fs::read_to_string(repo.root().join(path)).ok()
    }

    /// A repository with each of `files` committed.
    fn committed(files: &[&str]) -> TestRepo {
        let mut repo = TestRepo::init();
        for file in files {
            repo.write(file, "committed\n");
        }
        repo.commit("chore: base");
        repo
    }

    /// A `mise` that prints this script for a shell, or fails without one,
    /// and counts its calls.
    struct Mise(Option<&'static str>, std::sync::atomic::AtomicUsize);

    #[async_trait::async_trait]
    impl Exec for Mise {
        async fn run(&self, plan: &ProcessPlan) -> Result<ProcessOutput, ExecError> {
            assert_eq!(plan.display(), "mise env --shell bash");
            self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(ProcessOutput {
                exit_code: Some(i32::from(self.0.is_none())),
                stdout: self.0.unwrap_or_default().into(),
                ..ProcessOutput::default()
            })
        }
    }

    /// Cargo's home, asked for twice, where vibe-check was given `host` and
    /// mise declares `declared` and prints `script`; and the calls to mise.
    async fn home_of(
        host: &[(&str, &str)],
        declared: &[(&str, &str)],
        script: Option<&'static str>,
    ) -> (Result<Option<Utf8PathBuf>, String>, usize) {
        let map = |vars: &[(&str, &str)]| -> BTreeMap<String, String> {
            let owned = vars.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned()));
            owned.collect()
        };
        let repo = committed(&["mise.toml"]);
        let root = repo.root();
        let tools = ToolMap::builtin().unwrap();
        let provisioner = Provisioner::new(Provision::Mise, tools, BTreeMap::new(), root).unwrap();
        let envs = MiseEnvs {
            host: map(host),
            ..MiseEnvs::default()
        };
        let mise = Mise(script, 0.into());
        let (declared, at) = (map(declared), (root, root, Utf8Path::new("")));
        let home = envs.cargo_home((&provisioner, &mise), at, &declared).await;
        let again = envs.cargo_home((&provisioner, &mise), at, &declared).await;
        assert_eq!(home, again);
        (home, mise.1.into_inner())
    }

    const USER_HOME: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

    #[tokio::test]
    async fn cargos_home_is_the_declared_one_over_the_one_given() {
        let given = [("CARGO_HOME", "/given"), (USER_HOME, "/user")];
        let named = |home: &str| Ok(Some(Utf8PathBuf::from(home)));
        let in_home = |home: &str| Ok(Some(Utf8Path::new(home).join(".cargo")));

        let declared = [("CARGO_HOME", "/declared")];
        assert_eq!(
            home_of(&given, &declared, None).await,
            (named("/declared"), 0)
        );
        // The user's home counts the same way where nothing names cargo's.
        let declared = [(USER_HOME, "/declared")];
        let other = Some("export A=b\nunset OTHER\n");
        assert_eq!(
            home_of(&given, &declared, other).await,
            (named("/given"), 1)
        );
        let user = [(USER_HOME, "/user")];
        assert_eq!(
            home_of(&user, &declared, None).await,
            (in_home("/declared"), 0)
        );
        assert_eq!(home_of(&user, &[], None).await, (in_home("/user"), 0));
    }

    #[tokio::test]
    async fn a_cargo_home_mise_unsets_is_not_cargos() {
        let given = [("CARGO_HOME", "/given"), (USER_HOME, "/user")];
        let (home, calls) = home_of(&given, &[], Some("unset CARGO_HOME\n")).await;
        assert_eq!(home, Ok(Some(Utf8Path::new("/user").join(".cargo"))));
        assert_eq!(calls, 1, "asked once per checkout and directory");
        // Not knowing is an error, not the one given.
        let (home, _) = home_of(&given, &[], None).await;
        assert!(home.unwrap_err().contains("mise configuration is unknown"));
    }

    /// A script in the form mise 2026.12.19 prints for a `[env]` with
    /// `OTHER = false` and values that hold `unset` lines, quotes, a `$`, a
    /// `!` and a backslash.
    const QUOTED_UNSETS: &str = "unset OTHER\nexport BANG='a'\\!'b'\nexport BS='tail\\'\n\
        export CR='a\r\nunset CARGO_HOME\r\nb'\nexport EMPTY=''\n\
        export MULTI='a\nunset CARGO_HOME\nit'\\''s \\ \"q\" $HOME `x`\nunset TMPDIR'\n\
        export PLAIN=a-b\n";

    #[tokio::test]
    async fn an_unset_line_inside_a_value_does_not_drop_cargos_home() {
        let given = [("CARGO_HOME", "/given"), (USER_HOME, "/user")];
        let (home, _) = home_of(&given, &[], Some(QUOTED_UNSETS)).await;
        assert_eq!(home, Ok(Some(Utf8PathBuf::from("/given"))));
        // A script that cannot be read is an error, not a guess.
        let (home, _) = home_of(&given, &[], Some("export A='b\nunset CARGO_HOME\n")).await;
        assert!(home.unwrap_err().contains("mise configuration is unknown"));
    }

    #[test]
    fn only_a_line_outside_quotes_unsets() {
        let names = |script| unset_in(script).map(|names| names.into_iter().collect::<Vec<_>>());
        assert_eq!(names(QUOTED_UNSETS), Ok(vec!["OTHER"]));
        // One after such values still counts, with or without a line end.
        let after = format!("{QUOTED_UNSETS}unset TMPDIR\r\nunset CARGO_HOME");
        assert_eq!(names(&after), Ok(vec!["CARGO_HOME", "OTHER", "TMPDIR"]));
        assert_eq!(names(""), Ok(vec![]));
        for script in [
            "export A='secret\nunset B\n",
            "export A=\"secret\nunset B\n\"\n",
            "export A=$'secret\\'\nunset B\n'\n",
            "export A=`secret`\n",
        ] {
            let error = names(script).unwrap_err();
            assert!(!error.contains("secret"), "{error}");
        }
    }

    /// What each tool-map entry's version command prints, and the version
    /// in it. Copied from the real tools; none is run here.
    const VERSION_OUTPUTS: &[(&str, &str, &str)] = &[
        (
            "actionlint",
            "1.7.12\ninstalled by downloading from release page\n",
            "1.7.12",
        ),
        ("biome", "Version: 2.6.10\n", "2.6.10"),
        ("bun", "1.4.5\n", "1.4.5"),
        ("cargo", "cargo 1.101.0 (6b5fa4792 2026-12-16)\n", "1.101.0"),
        ("cargo-deny", "cargo-deny 0.22.3\n", "0.22.3"),
        ("cargo-hack", "cargo-hack 0.6.48\n", "0.6.48"),
        ("cargo-llvm-cov", "cargo-llvm-cov 0.9.4\n", "0.9.4"),
        ("cargo-mutants", "cargo-mutants 27.1.0\n", "27.1.0"),
        (
            "cargo-nextest",
            "cargo-nextest 0.9.152 (26ebeda79 2026-11-13)\nrelease: 0.9.152\n",
            "0.9.152",
        ),
        (
            "cargo-nightly",
            "rustfmt 1.13.0-nightly (087137af98 2026-12-26)\n",
            "087137af98 2026-12-26",
        ),
        (
            "cargo-semver-checks",
            "cargo-semver-checks 0.52.0\n",
            "0.52.0",
        ),
        ("cargo-shear", "Version: 1.14.1\n\n", "1.14.1"),
        ("convco", "convco 0.7.2\n", "0.7.2"),
        ("cross", "cross 0.2.5\n", "0.2.5"),
        ("dependable", "dependable 0.1.3\n", "0.1.3"),
        ("git", "git version 2.98.0\n", "2.98.0"),
        ("go", "go version go1.27.5 linux/amd64\n", "go1.27.5"),
        (
            "golangci-lint",
            "golangci-lint has version 2.16.0 built with go1.27.4 from 4142a21e on \
             2026-12-09T12:11:09Z\n",
            "2.16.0",
        ),
        ("govulncheck", GOVULNCHECK_VERSION, "govulncheck@v1.11.0"),
        ("npm", "11.21.3\n", "11.21.3"),
        ("pnpm", "12.29.0\n", "12.29.0"),
        ("ruff", "ruff 0.17.7\n", "0.17.7"),
        ("shellcheck", SHELLCHECK_VERSION, "0.12.0"),
        ("shfmt", "v3.15.0\n", "3.15.0"),
        ("taplo", "taplo 0.10.0\n", "0.10.0"),
        ("typos", "typos-cli 1.53.0\n", "1.53.0"),
        ("uv", "uv 0.14.0 (x86_64-unknown-linux-gnu)\n", "0.14.0"),
        ("zizmor", "zizmor 1.33.1\n", "1.33.1"),
    ];

    const GOVULNCHECK_VERSION: &str = "Go: go1.27.5\nScanner: govulncheck@v1.11.0\n\
        DB: https://vuln.go.dev\nDB updated: 2026-12-16 21:59:06 +0000 UTC\n\n";

    const SHELLCHECK_VERSION: &str = "ShellCheck - shell script analysis tool\n\
        version: 0.12.0\nlicense: GNU General Public License, version 3\n\
        website: https://www.shellcheck.net\n";

    fn printed(stdout: &str) -> ProcessOutput {
        ProcessOutput {
            exit_code: Some(0),
            stdout: stdout.into(),
            ..ProcessOutput::default()
        }
    }

    #[test]
    fn every_tool_records_its_own_version() {
        let map = ToolMap::builtin().unwrap();
        let mapped: Vec<&str> = map.iter().map(|(id, _)| id.as_str()).collect();
        let listed: Vec<&str> = VERSION_OUTPUTS.iter().map(|(id, ..)| *id).collect();
        assert_eq!(listed, mapped, "each tool-map entry needs its real output");
        for (id, output, version) in VERSION_OUTPUTS {
            let recorded = tool_version(map.get(id).unwrap(), &printed(output)).unwrap();
            assert!(recorded.contains(version), "{id}: {recorded}");
        }
    }

    #[test]
    fn a_version_missing_after_its_prefix_is_an_error() {
        let map = ToolMap::builtin().unwrap();
        let shellcheck = map.get("shellcheck").unwrap();
        for output in [
            "",
            "ShellCheck - shell script analysis tool\n",
            "version:\n",
        ] {
            let error = tool_version(shellcheck, &printed(output)).unwrap_err();
            assert!(error.contains("`shellcheck --version`"), "{error}");
        }
    }

    #[test]
    fn settling_restores_clean_files_and_touches_nothing_else() {
        let repo = committed(&["changed", "deleted", "staged", "edited", "untouched"]);
        repo.write("edited", "mine\n");
        repo.write("untouched", "mine\n");
        repo.write("notes", "mine\n");
        let before = BeforeWriter::read(repo.root()).unwrap();

        repo.write("changed", "half-writ");
        repo.remove("deleted");
        repo.write("staged", "output\n");
        repo.git(&["add", "staged"]);
        repo.write("edited", "output\n");
        repo.write("notes", "output\n");
        repo.write("out/new", "output\n");
        let written = before.settle(repo.root()).unwrap();
        assert_eq!(
            written,
            Written {
                restored: paths(&["changed", "deleted", "staged"]),
                uncommitted: paths(&["edited"]),
                stuck: Vec::new(),
                untracked: paths(&["notes", "out/new"]),
                gone: Vec::new(),
            }
        );
        for path in ["changed", "deleted", "staged"] {
            assert_eq!(read(&repo, path).as_deref(), Some("committed\n"), "{path}");
        }
        assert_eq!(read(&repo, "untouched").as_deref(), Some("mine\n"));
        // Neither written back nor removed.
        for path in ["edited", "notes", "out/new"] {
            assert_eq!(read(&repo, path).as_deref(), Some("output\n"), "{path}");
        }
        assert_eq!(repo.git(&["diff", "--cached", "--name-only"]), "");
    }

    #[test]
    fn an_edit_put_back_to_the_committed_content_is_still_a_change() {
        // `git status` no longer lists the file, so only the state before
        // the command says the edit is gone.
        let repo = committed(&["edited"]);
        repo.write("edited", "mine\n");
        let before = BeforeWriter::read(repo.root()).unwrap();
        repo.write("edited", "committed\n");
        let written = before.settle(repo.root()).unwrap();
        assert_eq!(written.uncommitted, paths(&["edited"]));
    }

    #[test]
    fn what_a_command_unignores_is_never_lost() {
        let mut repo = committed(&["a"]);
        repo.write(".gitignore", ".env\nsecret/\n");
        repo.commit("chore: ignore secrets");
        repo.write(".env", "mine\n");
        repo.write("secret/key", "mine\n");
        let before = BeforeWriter::read(repo.root()).unwrap();
        repo.write(".gitignore", "");
        let written = before.settle(repo.root()).unwrap();
        assert_eq!(written.restored, paths(&[".gitignore"]));
        assert_eq!(written.untracked, paths(&[]), "they are ignored again");
        assert_eq!(read(&repo, ".env").as_deref(), Some("mine\n"));
        assert_eq!(read(&repo, "secret/key").as_deref(), Some("mine\n"));
    }

    #[test]
    fn an_untracked_file_is_blamed_only_when_the_command_wrote_it() {
        let mut repo = committed(&["a"]);
        repo.write(".gitignore", "cache\n");
        repo.commit("chore: ignore the cache");
        for path in ["scratch", "same", "removed"] {
            repo.write(path, "mine\n");
        }
        let before = BeforeWriter::read(repo.root()).unwrap();
        assert_eq!(before.settle(repo.root()).unwrap(), Written::default());

        // A new file in its place, as a generator that writes then renames
        // leaves, with the content that was there.
        repo.write("same.tmp", "mine\n");
        let at = |path: &str| repo.root().join(path);
        std::fs::rename(at("same.tmp"), at("same")).unwrap();
        repo.write("cache", "output\n");
        repo.write("out/new", "output\n");
        repo.remove("removed");
        let written = before.settle(repo.root()).unwrap();
        assert_eq!(
            written,
            Written {
                untracked: paths(&["out/new", "same"]),
                gone: paths(&["removed"]),
                ..Written::default()
            }
        );
    }

    #[test]
    fn a_file_named_as_changed_is_not_named_again_as_untracked() {
        // Out of the index and still on disk, `a` is in both listings.
        let repo = committed(&["a"]);
        repo.git(&["rm", "--quiet", "--cached", "a"]);
        let before = BeforeWriter::read(repo.root()).unwrap();
        repo.write("a", "output, longer\n");
        let written = before.settle(repo.root()).unwrap();
        assert_eq!(written.uncommitted, paths(&["a"]));
        assert_eq!(written.untracked, paths(&[]));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_swapped_in_for_a_directory_is_never_written_through() {
        let repo = committed(&["d/a", "e/a"]);
        repo.write("keep/u", "mine\n");
        let outside = tempfile::tempdir().unwrap();
        let outside = Utf8Path::from_path(outside.path()).unwrap();
        std::fs::write(outside.join("a"), "theirs\n").unwrap();
        let before = BeforeWriter::read(repo.root()).unwrap();

        let root = repo.root();
        std::fs::rename(root.join("d"), root.join("d.old")).unwrap();
        std::os::unix::fs::symlink("keep", root.join("d")).unwrap();
        std::fs::rename(root.join("e"), root.join("e.old")).unwrap();
        std::os::unix::fs::symlink(outside, root.join("e")).unwrap();
        let written = before.settle(root).unwrap();
        assert_eq!(written.restored, paths(&["d/a", "e/a"]));
        assert!(!root.join("d").is_symlink() && !root.join("e").is_symlink());
        assert_eq!(read(&repo, "keep/u").as_deref(), Some("mine\n"));
        assert_eq!(read(&repo, "keep/a"), None);
        assert_eq!(
            std::fs::read_to_string(outside.join("a")).unwrap(),
            "theirs\n"
        );
        assert_eq!(read(&repo, "d.old/a").as_deref(), Some("committed\n"));
    }

    #[test]
    fn a_change_that_cannot_be_put_back_without_a_loss_is_stuck() {
        let repo = committed(&["file"]);
        let before = BeforeWriter::read(repo.root()).unwrap();
        repo.remove("file");
        repo.write("file/kept", "mine\n");
        repo.write("new", "mine\n");
        repo.git(&["add", "new"]);
        let written = before.settle(repo.root()).unwrap();
        assert_eq!(written.stuck, paths(&["file", "new"]));
        assert_eq!(read(&repo, "file/kept").as_deref(), Some("mine\n"));
        assert_eq!(read(&repo, "new").as_deref(), Some("mine\n"));
    }

    #[test]
    fn a_change_inside_a_submodule_is_seen_even_over_an_earlier_one() {
        let lib = committed(&["lib"]);
        let mut repo = committed(&["a"]);
        repo.add_submodule("sub", &lib);
        repo.commit("chore: a submodule");
        let clean = BeforeWriter::read(repo.root()).unwrap();
        repo.write("sub/lib", "mine\n");
        assert_eq!(
            clean.settle(repo.root()).unwrap().stuck,
            paths(&["sub"]),
            "a submodule is never restored"
        );
        repo.write("sub/new", "output\n");
        assert_eq!(
            clean.settle(repo.root()).unwrap().untracked,
            paths(&["sub/new"])
        );
        assert_eq!(read(&repo, "sub/lib").as_deref(), Some("mine\n"));

        let edited = BeforeWriter::read(repo.root()).unwrap();
        assert_eq!(edited.settle(repo.root()).unwrap(), Written::default());
        repo.write("sub/lib", "output\n");
        assert_eq!(
            edited.settle(repo.root()).unwrap().uncommitted,
            paths(&["sub"])
        );
    }

    #[test]
    fn the_state_of_a_submodule_moves_with_every_change_in_it() {
        let inner = committed(&["deep"]);
        let mut lib = committed(&["lib", "script"]);
        lib.add_submodule("inner", &inner);
        lib.commit("chore: a nested submodule");
        let mut repo = committed(&["a"]);
        repo.add_submodule("sub", &lib);
        let sub = repo.root().join("sub");
        assert_eq!(
            input_state(&sub.join("inner")).as_deref(),
            Some("empty directory")
        );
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

        let mut seen = vec![input_state(&sub).unwrap()];
        assert_eq!(input_state(&sub).as_ref(), Some(&seen[0]));
        let mut moved = |what: &str| {
            let state = input_state(&sub).unwrap();
            assert!(!seen.contains(&state), "{what}");
            seen.push(state);
        };
        // `git status` reports neither of the first two.
        repo.git(&["-C", "sub", "update-index", "--assume-unchanged", "lib"]);
        repo.write("sub/lib", "mine\n");
        moved("an edit");
        repo.git(&["-C", "sub", "config", "submodule.inner.ignore", "all"]);
        repo.write("sub/inner/deep", "mine\n");
        moved("an edit in a nested submodule");
        repo.write("sub/new", "mine\n");
        moved("an untracked file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(sub.join("script"), mode).unwrap();
            moved("a mode");
        }
        repo.git(&["-C", "sub", "update-ref", "HEAD", "HEAD~"]);
        moved("another commit over the same files");
    }

    #[test]
    fn a_submodule_that_cannot_be_read_has_no_state() {
        let lib = committed(&["lib"]);
        let repo = committed(&["a"]);
        repo.add_submodule("sub", &lib);
        let sub = repo.root().join("sub");
        assert!(input_state(&sub).is_some());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("sub", repo.root().join("link")).unwrap();
            assert_eq!(input_state(&repo.root().join("link")), None);
        }
        repo.write("sub/.git", "gitdir: gone\n");
        assert_eq!(input_state(&sub), None, "its repository is gone");
        repo.remove("sub/.git");
        assert_eq!(input_state(&sub), None, "git lists none of its files");
        repo.remove("sub/lib");
        assert_eq!(input_state(&sub).as_deref(), Some("empty directory"));
    }

    #[test]
    fn a_deleted_submodule_is_not_keyed_as_older_versions_keyed_every_one() {
        let lib = committed(&["lib"]);
        let repo = committed(&["a"]);
        repo.add_submodule("sub", &lib);
        let sub = repo.root().join("sub");
        std::fs::remove_dir_all(&sub).unwrap();
        // They recorded `absent`, so that state would be served their pass.
        assert_eq!(input_state(&sub).as_deref(), Some("missing"));
        assert_eq!(input_state(&sub.join("lib")).as_deref(), Some("missing"));
    }

    #[cfg(unix)]
    #[test]
    fn the_state_of_a_file_moves_with_each_execute_bit_and_no_other() {
        use std::os::unix::fs::PermissionsExt;
        let repo = committed(&["script"]);
        let script = repo.root().join("script");
        let link = repo.root().join("link");
        std::os::unix::fs::symlink("script", &link).unwrap();
        let state = |mode| {
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(mode)).unwrap();
            let state = input_state(&script).unwrap();
            assert_eq!(input_state(&link).as_ref(), Some(&state), "through a link");
            state
        };
        // 0o655 is executable, but not by its owner.
        let modes = [0o644, 0o755, 0o655, 0o745, 0o754];
        let states: BTreeSet<String> = modes.into_iter().map(state).collect();
        assert_eq!(states.len(), modes.len(), "{states:?}");
        assert_eq!(state(0o600), state(0o644), "read bits are not an input");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_directory_is_keyed_on_its_target() {
        let repo = committed(&["one/a", "two/a"]);
        let link = repo.root().join("link");
        std::os::unix::fs::symlink("one", &link).unwrap();
        assert_eq!(input_state(&link).as_deref(), Some("link to one"));
    }

    #[cfg(unix)]
    #[test]
    fn what_cannot_be_looked_at_may_be_a_directory() {
        let repo = committed(&["dir/file"]);
        let at = |path: &str| repo.root().join(path);
        std::os::unix::fs::symlink("dir", at("link")).unwrap();
        std::os::unix::fs::symlink("gone", at("dangling")).unwrap();
        // Following it fails, whoever runs the test.
        std::os::unix::fs::symlink("loop", at("loop")).unwrap();
        for (path, expected) in [
            ("dir", true),
            ("link", true),
            ("loop", true),
            ("dir/file", false),
            ("dangling", false),
            ("gone", false),
            ("dir/file/gone", false),
        ] {
            assert_eq!(may_be_dir(&at(path)), expected, "{path}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_scope_behind_a_link_is_not_in_place() {
        let repo = committed(&["dir/inner/a"]);
        std::os::unix::fs::symlink("dir", repo.root().join("link")).unwrap();
        for (scope, expected) in [
            (".", true),
            ("dir", true),
            ("dir/inner", true),
            ("link", false),
            ("link/inner", false),
            ("gone", false),
        ] {
            let scope = Utf8Path::new(scope);
            assert_eq!(scope_in_place(repo.root(), scope), expected, "{scope}");
        }
        // A link above the repository is not on the way.
        let above = repo.root().join("link");
        assert!(scope_in_place(&above, Utf8Path::new("inner")));
    }

    #[cfg(unix)]
    #[test]
    fn a_mode_or_link_target_changed_over_an_earlier_edit_is_seen() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let mut repo = committed(&["script"]);
        let root = repo.root().to_owned();
        symlink("first", root.join("link")).unwrap();
        repo.commit("chore: a link");
        let point_at = |target: &str| {
            std::fs::remove_file(root.join("link")).unwrap();
            symlink(target, root.join("link")).unwrap();
        };
        // Both already differ from `HEAD`, so `git status` says the same
        // before and after; neither target exists.
        repo.write("script", "mine\n");
        point_at("mine");
        let before = BeforeWriter::read(&root).unwrap();
        assert_eq!(before.settle(&root).unwrap(), Written::default());

        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(root.join("script"), mode).unwrap();
        let written = before.settle(&root).unwrap();
        assert_eq!(written.uncommitted, paths(&["script"]));

        point_at("output");
        let written = before.settle(&root).unwrap();
        assert_eq!(written.uncommitted, paths(&["link", "script"]));
    }

    #[cfg(unix)]
    #[test]
    fn a_changed_file_that_cannot_be_read_is_an_error() {
        // A socket cannot be opened as a file, whoever runs the test.
        let repo = committed(&["file"]);
        repo.remove("file");
        let _socket = std::os::unix::net::UnixListener::bind(repo.root().join("file")).unwrap();
        let why = tree_state(repo.root()).unwrap_err();
        assert!(why.contains("cannot read `file`"), "{why}");
    }

    #[test]
    fn a_command_that_commits_cannot_be_judged() {
        let mut repo = committed(&["a"]);
        let before = BeforeWriter::read(repo.root()).unwrap();
        repo.write("a", "output\n");
        repo.commit("chore: hide the change");
        let why = before.settle(repo.root()).unwrap_err();
        assert!(why.contains("moved `HEAD`"), "{why}");
        assert_eq!(read(&repo, "a").as_deref(), Some("output\n"));
    }

    #[test]
    fn a_writer_is_judged_by_what_it_changed() {
        let passed = || StepsOutcome {
            outcome: Outcome::Pass,
            summary: "passed".to_owned(),
            failed_at: None,
            ..failed(0, 0, false)
        };
        let judged = |ran, written: &Written| {
            let judged = judge_writer("gen", ran, written);
            (judged.outcome, judged.summary)
        };
        let (outcome, summary) = judged(passed(), &Written::default());
        assert_eq!((outcome, summary.as_str()), (Outcome::Pass, "passed"));

        let restored = Written {
            restored: paths(&["a"]),
            ..Written::default()
        };
        let uncommitted = Written {
            uncommitted: paths(&["a"]),
            ..Written::default()
        };
        for written in [&restored, &uncommitted] {
            let (outcome, summary) = judged(passed(), written);
            assert_eq!(outcome, Outcome::Fail, "{summary}");
            assert!(summary.contains("`gen` changed `a`"), "{summary}");
        }

        let many: Vec<String> = (10..21).map(|n| format!("new{n}")).collect();
        let created = Written {
            untracked: many.iter().map(Utf8PathBuf::from).collect(),
            ..Written::default()
        };
        let named = judge_writer("gen", passed(), &created);
        assert_eq!(named.outcome, Outcome::Fail);
        assert!(named.summary.contains("`new10`"), "{}", named.summary);
        for path in &many {
            assert!(named.log.contains(path), "{path}: {}", named.log);
        }
        // Nothing to commit, but the tree is not the one it found.
        let gone = Written {
            gone: paths(&["a"]),
            ..Written::default()
        };
        assert_eq!(judged(passed(), &gone).0, Outcome::Pass);
        assert!(gone.left_changed() && created.left_changed());
        assert!(!restored.left_changed());

        let stuck = Written {
            stuck: paths(&["a"]),
            ..Written::default()
        };
        assert_eq!(judged(passed(), &stuck).0, Outcome::Error);

        // The command's own failure, and an error, keep their own summary.
        let mut ran = failed(0, 1, false);
        ran.summary = "`gen` failed (exit 1)".to_owned();
        let (outcome, summary) = judged(ran, &restored);
        assert_eq!(outcome, Outcome::Fail);
        assert!(summary.starts_with("`gen` failed (exit 1); "), "{summary}");
        let ran = StepsOutcome::error("`gen` timed out".to_owned(), String::new());
        assert_eq!(judged(ran, &restored).0, Outcome::Error);
    }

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

    #[cfg(unix)]
    #[test]
    fn a_tree_copy_keeps_links_as_links_and_fails_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let tmp = Utf8Path::from_path(tmp.path()).unwrap();
        let root = tmp.join("root");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
        let host = tmp.join("host-secret");
        std::fs::write(&host, "secret\n").unwrap();
        std::os::unix::fs::symlink(&host, root.join("link")).unwrap();
        let files: Vec<Utf8PathBuf> = ["src/lib.rs", "link", "gone"]
            .iter()
            .map(Utf8PathBuf::from)
            .collect();

        let dest = tmp.join("copy");
        copy_tree(&root, &files, &dest).unwrap();
        assert_eq!(
            std::fs::read_to_string(dest.join("src/lib.rs")).unwrap(),
            "pub fn f() {}\n"
        );
        let link = dest.join("link");
        assert!(link.symlink_metadata().unwrap().is_symlink());
        assert_eq!(link.read_link_utf8().unwrap(), host);
        assert!(!dest.join("gone").exists());

        // A destination under a regular file cannot be written: an error
        // naming the file, never a partial copy taken as the tree.
        let blocked = tmp.join("blocked");
        std::fs::write(&blocked, "").unwrap();
        let err = copy_tree(&root, &files, &blocked.join("copy")).unwrap_err();
        assert!(err.contains("cannot copy src/lib.rs"), "{err}");
    }

    #[test]
    fn a_lockfile_counts_in_the_scope_or_above_it() {
        let tracked = |paths: &[&str]| -> BTreeSet<Utf8PathBuf> {
            paths.iter().map(Utf8PathBuf::from).collect()
        };
        let root = tracked(&["Cargo.toml", "Cargo.lock"]);
        assert!(commits_lockfile(&root, Utf8Path::new(".")));
        assert!(commits_lockfile(&root, Utf8Path::new("crates/a")));
        let nested = tracked(&["crates/Cargo.lock"]);
        assert!(commits_lockfile(&nested, Utf8Path::new("crates/a")));
        assert!(!commits_lockfile(&nested, Utf8Path::new(".")));
        assert!(!commits_lockfile(&nested, Utf8Path::new("other")));
        let below = tracked(&["crates/a/sub/Cargo.lock", "Cargo.toml"]);
        assert!(!commits_lockfile(&below, Utf8Path::new("crates/a")));
    }

    #[test]
    fn only_cargos_lockfile_refusal_gets_the_lockfile_hint() {
        let missing = b"error: cannot create the lock file /r/Cargo.lock because --locked \
                        was passed to prevent this\nhelp: to generate the lock file without \
                        accessing the network, remove the --locked flag and use --offline instead.\n";
        let stale = b"error: the lock file /r/Cargo.lock needs to be updated but --locked \
                      was passed to prevent this\n";
        for stderr in [&missing[..], &stale[..]] {
            let hint = lockfile_hint(Ecosystem::Rust, stderr).unwrap();
            assert!(hint.contains("cargo update --workspace"), "{hint}");
            assert!(hint.contains("commit Cargo.lock"), "{hint}");
        }
        assert_eq!(lockfile_hint(Ecosystem::Python, missing), None);
        assert_eq!(
            lockfile_hint(Ecosystem::Rust, b"error[E0425]: cannot find value"),
            None
        );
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
    fn a_base_run_with_nothing_to_compare_is_unavailable() {
        let finding = Finding::new("c", Some("a".into()), None, None, "x".into());
        let mut head = failed(0, 1, false);
        head.findings = vec![finding.clone()];

        // Failed with no finding read: nothing says which head finding is new.
        assert!(unavailable(&head, &failed(0, 1, false)).is_some());
        assert!(unavailable(&head, &failed(1, 101, false)).is_some());
        let errored = StepsOutcome::error("no tool".to_owned(), String::new());
        assert!(unavailable(&head, &errored).is_some());

        // A base that passed, or failed with findings of its own, compares.
        let mut passed = failed(0, 0, false);
        passed.outcome = Outcome::Pass;
        passed.failed_at = None;
        assert_eq!(unavailable(&head, &passed), None);
        let mut with_findings = failed(0, 1, false);
        with_findings.findings = vec![finding];
        assert_eq!(unavailable(&head, &with_findings), None);

        // A head failure without findings is not compared finding for
        // finding at all, so a base like it is not unavailable either.
        assert_eq!(
            unavailable(&failed(0, 1, false), &failed(0, 1, false)),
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
}
