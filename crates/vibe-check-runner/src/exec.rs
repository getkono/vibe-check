//! Running processes.
//!
//! A [`ProcessPlan`] is data: program, arguments (never a shell string), a
//! working directory, an environment allowlist and a timeout. The engine
//! builds plans from catalogue entries and hands them to an [`Exec`]; nothing
//! else runs anything, which is what lets tests substitute a fake.
//!
//! # Untrusted output
//!
//! A tool runs over pull-request code and its output is read back, so output
//! is captured through a bounded reader: past [`OUTPUT_CAP`] bytes per stream
//! the rest is drained and dropped, and the result says it was truncated.
//!
//! # Environment
//!
//! Children see an allowlist, not the parent's whole environment: a denylist
//! means every new secret in CI is a leak until someone remembers it. A
//! repository widens it by name only, in `[env] pass` ([`passed_env`]); the
//! engine reads those values once per run and sets them on each check's
//! plan, and [`keyed_env`] keys on a hash of each.
//!
//! # Timezone
//!
//! A plan sets no `TZ`, and `TZ` is not inherited, so a child's libc falls
//! back to `/etc/localtime`, which is what the project's own `cargo test`
//! sees on that host. Forcing `TZ=UTC` made a test that compares the clock's
//! zone with `/etc/localtime` fail under vibe-check and pass without it.
//! Passing the host's `TZ` through would make it part of the result-cache key
//! as well; leaving it unset needs neither. vibe-check's own decisions never
//! read a zone: they compare the head commit's committer date in UTC.
//!
//! # Temporary directory
//!
//! A check that runs a test suite ([`CheckDef::private_temp`]) gets a
//! [`PrivateTemp`]: a fresh directory under the caller's own temporary
//! directory, named by each of [`TEMP_VARS`] and removed when the check ends,
//! however it ends. What is in it was left by that check, so a concurrent run
//! or another checkout is never blamed for it. Its path is not in the
//! result-cache key, as the caller's `TMPDIR` is not.
//!
//! [`CheckDef::private_temp`]: vibe_check_core::catalogue::CheckDef::private_temp
//!
//! # Git signing
//!
//! A test suite that runs `git commit` reads the developer's global git
//! config, and with `commit.gpgsign=true` git needs a signing agent. The
//! agent's socket (`SSH_AUTH_SOCK`, `GNUPGHOME`, `GPG_TTY`) is deliberately not
//! inherited, and reaches a check only when the configuration names it in
//! `env.pass-secrets`: a check runs pull-request code, and a forwarded agent
//! lets that code sign or authenticate as the developer.
//!
//! So signing the host's global or system config turns on is turned off for a
//! check, and signing a repository's own config turns on is left alone: a test
//! that sets `commit.gpgsign` in a repository it created means it, and expects
//! what plain `cargo test` gives. Git's `GIT_CONFIG_COUNT` channel cannot tell
//! the two apart, since it outranks the repository. Instead, when the host
//! turns signing on, [`SystemExec`] points `GIT_CONFIG_GLOBAL` at a file of the
//! run's own that includes the user's global files and ends with
//! [`GIT_SIGNING_OFF`]: later than both host scopes, earlier than the
//! repository. An explicit `git commit -S` or `git tag -s` still asks for the
//! agent and still fails.
//!
//! A `GIT_CONFIG_GLOBAL` the plan already sets, as a repository's mise `[env]`
//! can, is the global file git would have read, so it is the one included.
//!
//! The file is written only when it is needed, because `git config --global`
//! names it too: a check's write there lands in the file and goes with it,
//! even from a test that moved `HOME`, and a read there does not follow its
//! includes. A host that does not sign, as in CI, sees neither. A program that
//! sets its own `GIT_CONFIG_GLOBAL` replaces the file for the git it spawns.
//! The result-cache key hashes only what is inherited, so none of this enters
//! it.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::Write as _;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use camino::{Utf8Path, Utf8PathBuf};
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::clock::Stopwatch;

/// Bytes kept from each of stdout and stderr.
pub const OUTPUT_CAP: usize = 8 * 1024 * 1024;

/// Variables passed through from the parent, when set.
pub const INHERITED: &[&str] = &[
    "APPDATA",
    "BUN_INSTALL",
    "CARGO_HOME",
    "CARGO_TARGET_DIR",
    "CI",
    "COMSPEC",
    "GITHUB_ACTIONS",
    "GOCACHE",
    "GOFLAGS",
    "GOMODCACHE",
    "GOPATH",
    "GOPRIVATE",
    "GOPROXY",
    "GOTOOLCHAIN",
    "HOME",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "LOCALAPPDATA",
    "LOGNAME",
    "NO_PROXY",
    "NPM_CONFIG_CACHE",
    "PATH",
    "PATHEXT",
    "PNPM_HOME",
    "RUSTFLAGS",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "SSL_CERT_DIR",
    "SSL_CERT_FILE",
    "SYSTEMROOT",
    "SystemRoot",
    "TEMP",
    "TMP",
    "TMPDIR",
    "USER",
    "USERPROFILE",
    "UV_CACHE_DIR",
    "UV_PYTHON",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
    "XDG_STATE_HOME",
    "http_proxy",
    "https_proxy",
    "no_proxy",
];

/// Prefixes of variables passed through: mise's own configuration.
pub const INHERITED_PREFIXES: &[&str] = &["MISE_"];

/// Inherited variables that cannot change a check's result, and so stay out
/// of the result-cache key: where caches, temporary files and the user's
/// session live, how the network is reached, and `PATH`, whose effect is
/// already in the key as the probed version of every tool the check runs.
/// Every other inherited variable (`RUSTFLAGS`, `GOFLAGS`,
/// `CARGO_TARGET_DIR`, `MISE_*`, ...) is part of the key, so a variable added
/// to [`INHERITED`] is keyed until someone argues it belongs here.
pub const NOT_KEYED: &[&str] = &[
    "COMSPEC",
    "GOCACHE",
    "GOMODCACHE",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "LOGNAME",
    "NO_PROXY",
    "NPM_CONFIG_CACHE",
    "PATH",
    "PATHEXT",
    "SSL_CERT_DIR",
    "SSL_CERT_FILE",
    "SYSTEMROOT",
    "SystemRoot",
    "TEMP",
    "TMP",
    "TMPDIR",
    "USER",
    "UV_CACHE_DIR",
    "XDG_CACHE_HOME",
    "XDG_RUNTIME_DIR",
    "http_proxy",
    "https_proxy",
    "no_proxy",
];

/// The variables a program finds its temporary directory in: `TMPDIR` on
/// Unix, `TMP` and `TEMP` on Windows. All three are set everywhere, since
/// some runtimes read the Windows names on Unix as well.
pub const TEMP_VARS: [&str; 3] = ["TMPDIR", "TMP", "TEMP"];

/// A temporary directory of one check's own. [`Self::remove`] takes it away
/// and says whether that worked; dropping it removes what it can.
#[derive(Debug)]
pub struct PrivateTemp {
    dir: tempfile::TempDir,
    path: Utf8PathBuf,
}

impl PrivateTemp {
    /// A new, empty directory in the caller's temporary directory. Its name
    /// is short, because a Unix socket's path may hold about 100 bytes, and
    /// does not start with a dot, which some tools skip.
    ///
    /// # Errors
    /// Where it cannot be made, or its path is not UTF-8.
    pub fn create() -> Result<Self, String> {
        let dir = tempfile::Builder::new()
            .prefix("vc-")
            .tempdir()
            .map_err(|e| format!("no temporary directory: {e}"))?;
        let path = Utf8Path::from_path(dir.path())
            .ok_or_else(|| "temporary directory is not UTF-8".to_owned())?
            .to_owned();
        Ok(Self { dir, path })
    }

    /// Where it is.
    #[must_use]
    pub fn path(&self) -> &Utf8Path {
        &self.path
    }

    /// The names of what is directly in it, sorted: none where a test removed
    /// the directory itself. A name that is not UTF-8 is shown lossily.
    ///
    /// # Errors
    /// Where it cannot be listed, which is not the same as empty.
    pub fn left(&self) -> Result<Vec<String>, String> {
        let entries = match self.path.as_std_path().read_dir() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            entries => entries.and_then(|entries| {
                entries
                    .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
                    .collect::<std::io::Result<Vec<String>>>()
            }),
        };
        let mut names = entries.map_err(|e| {
            format!(
                "the check's temporary directory {} cannot be listed: {e}",
                self.path
            )
        })?;
        names.sort_unstable();
        Ok(names)
    }

    /// Remove it with everything in it. A directory a test left without
    /// write permission is made writable first; one that is already gone is
    /// removed.
    ///
    /// # Errors
    /// Where something in it cannot be removed.
    pub fn remove(self) -> Result<(), String> {
        let removed = || match std::fs::remove_dir_all(&self.path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
        let result = removed().or_else(|_| {
            make_writable(&self.path);
            removed()
        });
        // Nothing is left for the drop to do, or nothing it could.
        drop(self.dir);
        result.map_err(|e| {
            format!(
                "the check's temporary directory {} cannot be removed: {e}",
                self.path
            )
        })
    }
}

/// Let the owner list and empty `dir` and each directory below it, following
/// no link. What cannot be changed is left for the removal to report.
fn make_writable(dir: &Utf8Path) {
    if !dir.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    for entry in dir.as_std_path().read_dir().into_iter().flatten().flatten() {
        if let Ok(path) = Utf8PathBuf::from_path_buf(entry.path()) {
            make_writable(&path);
        }
    }
}

/// Cargo's home directory as `env` names it: `CARGO_HOME`, or `.cargo` in the
/// user's home.
#[must_use]
pub fn cargo_home(env: &[(String, String)]) -> Option<Utf8PathBuf> {
    let named = |name: &str| {
        let value = env.iter().find(|(k, v)| k == name && !v.is_empty());
        value.map(|(_, v)| Utf8PathBuf::from(v))
    };
    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    named("CARGO_HOME").or_else(|| named(home).map(|home| home.join(".cargo")))
}

/// The cargo configuration file whose `[env]` forces one of [`TEMP_VARS`] on
/// the programs cargo runs in `dir`, and which one: `force = true` replaces
/// what cargo itself was given, and without it cargo keeps that. Read as
/// cargo finds them: in `.cargo` of `dir` and of each directory above it,
/// then in `cargo_home`, each with the files it `include`s.
///
/// # Errors
/// Where one cannot be read or is not TOML.
pub fn cargo_forced_temp(
    dir: &Utf8Path,
    cargo_home: Option<&Utf8Path>,
) -> Result<Option<(Utf8PathBuf, &'static str)>, String> {
    // The real path, whose parents are those cargo sees.
    let real = dir
        .canonicalize_utf8()
        .map_err(|e| format!("cannot resolve {dir}: {e}"))?;
    // The last first, as they are popped from the end; the order only decides
    // which file is named.
    let mut pending: Vec<Utf8PathBuf> = real
        .ancestors()
        .map(|at| at.join(".cargo"))
        .chain(cargo_home.map(|home| real.join(home)))
        .flat_map(|at| [at.join("config.toml"), at.join("config")])
        .collect();
    pending.reverse();
    let mut seen = BTreeSet::new();
    while let Some(file) = pending.pop() {
        if !seen.insert(file.clone()) {
            continue;
        }
        let failed = |why: &str| format!("cannot read cargo's configuration {file}: {why}");
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(failed(&e.to_string())),
        };
        let table: toml::Table = text.parse().map_err(|_| failed("it is not TOML"))?;
        let forced = table.get("env").and_then(toml::Value::as_table);
        for (name, value) in forced.into_iter().flatten() {
            let same =
                |var: &&str| name == *var || (cfg!(windows) && name.eq_ignore_ascii_case(var));
            if value.get("force").and_then(toml::Value::as_bool) == Some(true)
                && let Some(var) = TEMP_VARS.into_iter().find(same)
            {
                return Ok(Some((file, var)));
            }
        }
        let includes = match table.get("include") {
            Some(toml::Value::Array(entries)) => entries.iter().collect(),
            Some(entry) => vec![entry],
            None => Vec::new(),
        };
        let beside = file.parent().unwrap_or(&real);
        pending.extend(includes.into_iter().filter_map(|entry| {
            let path = entry.as_str().or_else(|| entry.get("path")?.as_str())?;
            Some(beside.join(path))
        }));
    }
    Ok(None)
}

/// Git configuration that turns commit and tag signing off, ending the global
/// config a check sees when the host signs, so a check never needs the
/// signing agent it is not given.
pub const GIT_SIGNING_OFF: &str = "[commit]\n\tgpgsign = false\n[tag]\n\tgpgsign = false\n";

/// The inherited variables a cached result depends on, sorted: what
/// [`child_env`] passes through from `parent`, less [`NOT_KEYED`], and each
/// variable the configuration passes through ([`passed_env`]), whose value
/// enters as a hash so the key's inputs never hold it.
#[must_use]
pub fn keyed_env(
    parent: impl IntoIterator<Item = (String, String)>,
    pass: &[String],
) -> Vec<(String, String)> {
    let parent: Vec<(String, String)> = parent.into_iter().collect();
    let mut keyed: BTreeMap<String, String> = child_env(parent.iter().cloned(), &BTreeMap::new())
        .into_iter()
        .filter(|(k, _)| !NOT_KEYED.contains(&k.as_str()))
        .collect();
    keyed.extend(passed_env(parent, pass).into_iter().map(|(k, v)| {
        let hash = format!("blake3:{}", blake3::hash(v.as_bytes()).to_hex());
        (k, hash)
    }));
    keyed.into_iter().collect()
}

/// The variables the configuration's `[env]` passes through, from `parent`:
/// each name listed that is set there. Configuration validation already
/// refused every name [`child_env`] inherits or a plan sets, so these add to
/// a check's environment and replace nothing.
#[must_use]
pub fn passed_env(
    parent: impl IntoIterator<Item = (String, String)>,
    pass: &[String],
) -> BTreeMap<String, String> {
    parent
        .into_iter()
        .filter(|(k, _)| pass.contains(k))
        .collect()
}

/// A described, not-yet-performed subprocess.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProcessPlan {
    /// Program to run.
    pub program: String,
    /// Arguments, already split.
    pub args: Vec<String>,
    /// Absolute working directory.
    pub cwd: Utf8PathBuf,
    /// Variables set explicitly, after the allowlist.
    pub env: BTreeMap<String, String>,
    /// A directory added at the end of the child's `PATH`, where `PATH` does
    /// not hold it already.
    pub path_last: Option<Utf8PathBuf>,
    /// Wall-clock limit.
    pub timeout: Duration,
    /// Standard input; `None` is an empty one.
    pub stdin: Option<Vec<u8>>,
}

impl ProcessPlan {
    /// A plan with a stable locale, the host's own timezone (no `TZ`; see
    /// the module docs) and a one-hour limit.
    #[must_use]
    pub fn new(program: impl Into<String>, args: Vec<String>, cwd: Utf8PathBuf) -> Self {
        let env = BTreeMap::from([
            ("LC_ALL".to_owned(), "C".to_owned()),
            ("NO_COLOR".to_owned(), "1".to_owned()),
            ("CARGO_TERM_COLOR".to_owned(), "never".to_owned()),
        ]);
        Self {
            program: program.into(),
            args,
            cwd,
            env,
            path_last: None,
            timeout: Duration::from_secs(3600),
            stdin: None,
        }
    }

    /// The command line, for display.
    #[must_use]
    pub fn display(&self) -> String {
        std::iter::once(self.program.as_str())
            .chain(self.args.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// What a finished process produced.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct ProcessOutput {
    /// Exit code, or `None` when killed by a signal or the timeout.
    pub exit_code: Option<i32>,
    /// Captured standard output, at most [`OUTPUT_CAP`] bytes.
    pub stdout: Vec<u8>,
    /// Captured standard error, at most [`OUTPUT_CAP`] bytes.
    pub stderr: Vec<u8>,
    /// Whether either stream was cut at the cap.
    pub truncated: bool,
    /// Whether the timeout fired.
    pub timed_out: bool,
    /// Milliseconds taken. Display only.
    pub duration_ms: u64,
}

impl ProcessOutput {
    /// Exit zero, not killed.
    #[must_use]
    pub fn succeeded(&self) -> bool {
        !self.timed_out && self.exit_code == Some(0)
    }
}

/// Why a process could not be run at all.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ExecError {
    /// The program is not installed.
    #[error("`{program}` was not found: {detail}")]
    NotFound {
        /// What we tried to run.
        program: String,
        /// The underlying reason.
        detail: String,
    },
    /// Spawning or waiting failed.
    #[error("could not run `{program}`: {detail}")]
    Spawn {
        /// What we tried to run.
        program: String,
        /// The underlying reason.
        detail: String,
    },
}

/// Runs processes.
#[async_trait]
pub trait Exec: Send + Sync {
    /// Run a plan to completion, or until its timeout.
    async fn run(&self, plan: &ProcessPlan) -> Result<ProcessOutput, ExecError>;
}

/// The real thing: `tokio::process` with a cleared environment.
#[derive(Clone, Debug, Default)]
pub struct SystemExec;

async fn read_capped<R: AsyncRead + Unpin>(mut reader: R) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut buf = vec![0_u8; 64 * 1024];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = OUTPUT_CAP.saturating_sub(kept.len());
                if n > room {
                    truncated = true;
                }
                kept.extend_from_slice(&buf[..n.min(room)]);
            }
        }
    }
    (kept, truncated)
}

/// How long the output readers may run on once the process group is gone: a
/// descendant that left the group (`setsid`) can still hold a pipe open.
const DRAIN_GRACE: Duration = Duration::from_secs(5);

/// SIGKILL every process in the group `group` leads. An already-empty group
/// is not an error.
fn kill_group(group: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = group
        .and_then(|g| i32::try_from(g).ok())
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
    #[cfg(not(unix))]
    let _ = group;
}

/// A reader's capture, waiting at most [`DRAIN_GRACE`]. A reader that is
/// still blocked after that is abandoned, and what it would have read counts
/// as truncated.
async fn drain(task: tokio::task::JoinHandle<(Vec<u8>, bool)>) -> (Vec<u8>, bool) {
    let abort = task.abort_handle();
    match tokio::time::timeout(DRAIN_GRACE, task).await {
        Ok(joined) => joined.unwrap_or_default(),
        Err(_) => {
            abort.abort();
            (Vec::new(), true)
        }
    }
}

/// A child's standard input. The read end is kept open here as well, so that
/// what the child leaves in the pipe can be counted once it has exited: a
/// write alone succeeds for any input the pipe's buffer holds, read or not.
struct Input {
    read: std::io::PipeReader,
    write: std::io::PipeWriter,
    bytes: Vec<u8>,
}

/// An [`Input`] being written.
struct Writing {
    read: std::io::PipeReader,
    writer: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Input {
    /// A pipe for `bytes`, whose read end `command` gives its child.
    fn pipe(bytes: Vec<u8>, command: &mut tokio::process::Command) -> std::io::Result<Self> {
        let (read, write) = std::io::pipe()?;
        command.stdin(read.try_clone()?);
        Ok(Self { read, write, bytes })
    }

    /// Start writing, on its own thread so a long input cannot deadlock
    /// against full output pipes. It closes the only write end when done, which
    /// is what ends the input.
    fn write(self) -> Writing {
        let Self {
            read,
            mut write,
            bytes,
        } = self;
        let writer = tokio::task::spawn_blocking(move || write.write_all(&bytes));
        Writing { read, writer }
    }
}

impl Writing {
    /// How many bytes the child, which has exited, did not read. Reading them
    /// lets a blocked writer finish, so this ends.
    async fn unread(self) -> std::io::Result<u64> {
        let Self { mut read, writer } = self;
        let left =
            tokio::task::spawn_blocking(move || std::io::copy(&mut read, &mut std::io::sink()));
        let left = left.await.map_err(std::io::Error::other)??;
        writer.await.map_err(std::io::Error::other)??;
        Ok(left)
    }
}

/// The environment a child sees: the allowlist from `parent`, then `set`.
#[must_use]
pub fn child_env(
    parent: impl IntoIterator<Item = (String, String)>,
    set: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = parent
        .into_iter()
        .filter(|(k, _)| {
            INHERITED.contains(&k.as_str()) || INHERITED_PREFIXES.iter().any(|p| k.starts_with(p))
        })
        .collect();
    env.extend(set.iter().map(|(k, v)| (k.clone(), v.clone())));
    env
}

/// `path`, a `PATH` value, with `dir` as its last directory where it does not
/// hold it already.
///
/// # Errors
/// Where `dir` holds a character no directory in `PATH` can: on Unix the
/// separator, and on Windows, which quotes a separator, a quote.
fn path_ending_in(path: Option<&str>, dir: &Utf8Path) -> Result<String, String> {
    if let Some(path) = path
        && std::env::split_paths(path).any(|held| held == dir.as_std_path())
    {
        return Ok(path.to_owned());
    }
    // Joined alone, so that an error is about `dir` and `path` stays as it is.
    // What was joined is what goes in: Windows quotes a separator in it.
    let refused = |e: String| format!("`{dir}` cannot be put on `PATH`: {e}");
    let entry = std::env::join_paths([dir])
        .map_err(|e| refused(e.to_string()))?
        .into_string()
        .map_err(|_| refused("it is not valid Unicode".to_owned()))?;
    let separator = if cfg!(windows) { ';' } else { ':' };
    Ok(match path {
        Some(path) => format!("{path}{separator}{entry}"),
        None => entry,
    })
}

/// How long git may take to say whether the host signs.
const SIGNING_PROBE_LIMIT: Duration = Duration::from_secs(10);

/// Whether the host's global or system git config turns signing on, for a
/// child in `cwd` with `env`. Without a git to ask, nothing signs; an answer
/// that cannot be read, or takes longer than `limit`, counts as signing, which
/// leaves it turned off.
async fn host_signs(cwd: &Utf8Path, env: &BTreeMap<String, String>, limit: Duration) -> bool {
    let probe = tokio::process::Command::new("git")
        .args([
            "config",
            "--show-scope",
            "--type=bool",
            "--get-regexp",
            r"^(commit|tag)\.gpgsign$",
        ])
        .current_dir(cwd.as_std_path())
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(limit, probe).await {
        Ok(Ok(out)) => match out.status.code() {
            Some(0) => String::from_utf8_lossy(&out.stdout).lines().any(|line| {
                (line.starts_with("global\t") || line.starts_with("system\t"))
                    && line.ends_with(" true")
            }),
            // No such key in any scope.
            Some(1) => false,
            _ => true,
        },
        Ok(Err(_)) => false,
        Err(_) => true,
    }
}

/// A global git config that reads as the one a child in `cwd` with `env` would
/// have had, with signing off. Git reads `GIT_CONFIG_GLOBAL` in place of the
/// user's files, and an empty one as no file. An include resolves a relative
/// path against the including file and expands `~`, neither of which git does
/// to a variable's value, so those paths are made absolute. The `~` of a file
/// under `HOME` is left for git to expand, so a child that moves `HOME` still
/// reads the config there.
fn unsigned_global_config(cwd: &Utf8Path, env: &BTreeMap<String, String>) -> String {
    let set = |name: &str| env.get(name).filter(|v| !v.is_empty());
    let mut files = Vec::new();
    if env.contains_key("GIT_CONFIG_GLOBAL") {
        files.extend(set("GIT_CONFIG_GLOBAL").map(|file| cwd.join(file).into_string()));
    } else {
        if let Some(xdg) = set("XDG_CONFIG_HOME") {
            files.push(cwd.join(xdg).join("git/config").into_string());
        } else if set("HOME").is_some() {
            files.push("~/.config/git/config".to_owned());
        }
        if set("HOME").is_some() {
            files.push("~/.gitconfig".to_owned());
        }
    }
    let mut config = String::new();
    for file in files {
        let quoted = file
            .replace('\\', r"\\")
            .replace('"', "\\\"")
            .replace('\n', r"\n");
        config.push_str(&format!("[include]\n\tpath = \"{quoted}\"\n"));
    }
    config.push_str(GIT_SIGNING_OFF);
    config
}

/// Write [`unsigned_global_config`] to a file in `temp` that lasts as long as
/// the returned path.
fn write_unsigned_global_config(
    temp: &OsStr,
    cwd: &Utf8Path,
    env: &BTreeMap<String, String>,
) -> std::io::Result<tempfile::TempPath> {
    let mut file = tempfile::Builder::new()
        .prefix("vibe-check-gitconfig-")
        .tempfile_in(temp)?;
    file.write_all(unsigned_global_config(cwd, env).as_bytes())?;
    Ok(file.into_temp_path())
}

#[async_trait]
impl Exec for SystemExec {
    async fn run(&self, plan: &ProcessPlan) -> Result<ProcessOutput, ExecError> {
        self.run_with_temp(plan, tempfile::env::temp_dir().as_os_str())
            .await
    }
}

impl SystemExec {
    /// [`Exec::run`], with the directory its own temporary file goes in.
    async fn run_with_temp(
        &self,
        plan: &ProcessPlan,
        temp: &OsStr,
    ) -> Result<ProcessOutput, ExecError> {
        let mut env = child_env(std::env::vars(), &plan.env);
        if let Some(dir) = &plan.path_last {
            let path = env.get("PATH").map(String::as_str);
            let path = path_ending_in(path, dir).map_err(|detail| ExecError::Spawn {
                program: plan.program.clone(),
                detail,
            })?;
            env.insert("PATH".to_owned(), path);
        }
        // Held until the child is done: dropping it removes the file.
        let git_config = if host_signs(&plan.cwd, &env, SIGNING_PROBE_LIMIT).await {
            let file = write_unsigned_global_config(temp, &plan.cwd, &env).map_err(|e| {
                ExecError::Spawn {
                    program: plan.program.clone(),
                    detail: format!("cannot write a git config with signing off: {e}"),
                }
            })?;
            Some(file)
        } else {
            None
        };
        let stopwatch = Stopwatch::start();
        let mut command = tokio::process::Command::new(&plan.program);
        command
            .args(&plan.args)
            .current_dir(plan.cwd.as_std_path())
            .env_clear()
            .envs(&env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(file) = &git_config {
            command.env("GIT_CONFIG_GLOBAL", file.as_os_str());
        }
        #[cfg(unix)]
        command.process_group(0);
        let input =
            match &plan.stdin {
                Some(bytes) => Some(Input::pipe(bytes.clone(), &mut command).map_err(|e| {
                    ExecError::Spawn {
                        program: plan.program.clone(),
                        detail: format!("cannot make a pipe for its input: {e}"),
                    }
                })?),
                None => None,
            };
        let mut child = command.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ExecError::NotFound {
                    program: plan.program.clone(),
                    detail: "not on PATH".to_owned(),
                }
            } else {
                ExecError::Spawn {
                    program: plan.program.clone(),
                    detail: e.to_string(),
                }
            }
        })?;
        // `process_group(0)` made the child the leader of a new group, so its
        // pid is the group id.
        let group = child.id();
        let input = input.map(Input::write);
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let out_task = tokio::spawn(async move {
            match stdout {
                Some(s) => read_capped(s).await,
                None => (Vec::new(), false),
            }
        });
        let err_task = tokio::spawn(async move {
            match stderr {
                Some(s) => read_capped(s).await,
                None => (Vec::new(), false),
            }
        });
        let (exit_code, timed_out) = match tokio::time::timeout(plan.timeout, child.wait()).await {
            Ok(Ok(status)) => (status.code(), false),
            Ok(Err(e)) => {
                return Err(ExecError::Spawn {
                    program: plan.program.clone(),
                    detail: e.to_string(),
                });
            }
            Err(_) => {
                kill_group(group);
                let _ = child.start_kill();
                let _ = child.wait().await;
                (None, true)
            }
        };
        // The check is over once its direct child is: whatever it left behind
        // in its group (a backgrounded helper, a test binary orphaned by the
        // timeout) is killed, so nothing holds the output pipes open.
        kill_group(group);
        let (stdout, out_cut) = drain(out_task).await;
        let (stderr, err_cut) = drain(err_task).await;
        // A program that succeeded without reading all it was given judged
        // something else; one that failed has already said so.
        if let Some(input) = input {
            let unread = input.unread().await;
            let ignored = match unread {
                Ok(0) => None,
                Ok(n) => Some(format!("{n} bytes were left")),
                Err(e) => Some(e.to_string()),
            };
            if let (Some(why), Some(0)) = (ignored, exit_code) {
                return Err(ExecError::Spawn {
                    program: plan.program.clone(),
                    detail: format!("it exited 0 without reading all of its input: {why}"),
                });
            }
        }
        Ok(ProcessOutput {
            exit_code,
            stdout,
            stderr,
            truncated: out_cut || err_cut,
            timed_out,
            duration_ms: stopwatch.elapsed_ms(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_child_sees_the_allowlist_and_nothing_else() {
        let parent = [
            ("PATH".to_owned(), "/bin".to_owned()),
            ("GITHUB_TOKEN".to_owned(), "secret".to_owned()),
            ("AWS_SECRET_ACCESS_KEY".to_owned(), "secret".to_owned()),
            ("MISE_DATA_DIR".to_owned(), "/m".to_owned()),
        ];
        let env = child_env(parent, &BTreeMap::from([("LC_ALL".into(), "C".into())]));
        assert_eq!(
            env.keys().map(String::as_str).collect::<Vec<_>>(),
            ["LC_ALL", "MISE_DATA_DIR", "PATH"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_private_temporary_directory_is_removed_whatever_is_left_in_it() {
        use std::os::unix::fs::PermissionsExt as _;
        let outside = tempfile::tempdir().unwrap();
        let outside = Utf8Path::from_path(outside.path()).unwrap();
        std::fs::set_permissions(outside, std::fs::Permissions::from_mode(0o500)).unwrap();

        let temp = PrivateTemp::create().unwrap();
        let path = temp.path().to_owned();
        let locked = path.join("a/locked");
        std::fs::create_dir_all(locked.join("inner")).unwrap();
        std::fs::write(locked.join("inner/file"), "x").unwrap();
        std::os::unix::fs::symlink(outside, path.join("a/link")).unwrap();
        for dir in [locked.join("inner"), locked] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        temp.remove().unwrap();
        assert!(path.symlink_metadata().is_err());
        let mode = outside.metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o500, "a link out of it is not followed");

        // A test may remove it itself.
        let temp = PrivateTemp::create().unwrap();
        std::fs::remove_dir_all(temp.path()).unwrap();
        assert_eq!(temp.left(), Ok(Vec::new()));
        temp.remove().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn what_is_left_is_listed_by_name_and_a_failed_listing_is_an_error() {
        use std::os::unix::ffi::OsStrExt as _;
        let temp = PrivateTemp::create().unwrap();
        std::fs::create_dir_all(temp.path().join("b/inner")).unwrap();
        std::fs::write(temp.path().join(".a"), "").unwrap();
        assert_eq!(temp.left().unwrap(), [".a", "b"]);
        // Some filesystems refuse a name that is not UTF-8.
        let odd = temp.path().as_std_path().join(OsStr::from_bytes(b"c\xff"));
        if std::fs::write(odd, "").is_ok() {
            assert_eq!(temp.left().unwrap(), [".a", "b", "c\u{fffd}"]);
        }
        std::fs::remove_dir_all(temp.path()).unwrap();
        std::fs::write(temp.path(), "").unwrap();
        assert!(temp.left().unwrap_err().contains("cannot be listed"));
        std::fs::remove_file(temp.path()).unwrap();
    }

    #[test]
    fn a_cargo_config_that_forces_the_temporary_directory_is_found() {
        let temp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(temp.path()).unwrap();
        let root = root.canonicalize_utf8().unwrap();
        let (scope, home) = (root.join("repo/crates/a"), root.join("home"));
        for dir in [&scope.join(".cargo"), &root.join("repo/.cargo"), &home] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let find = || cargo_forced_temp(&scope, Some(&home));
        assert_eq!(find(), Ok(None));

        let forced = "[env]\nTMP = { value = \"/x\", force = true }\n";
        for at in [
            "repo/crates/a/.cargo/config.toml",
            "repo/.cargo/config.toml",
            "repo/.cargo/config",
            "home/config.toml",
        ] {
            let file = root.join(at);
            std::fs::write(&file, forced).unwrap();
            assert_eq!(find(), Ok(Some((file.clone(), "TMP"))));
            // Cargo keeps what it was given over each of these.
            for kept in [
                "[env]\nTMP = \"/x\"\nTEMP = { value = \"/x\", force = false }\n",
                "[env]\nOTHER = { value = \"/x\", force = true }\n",
                "[build]\njobs = 1\n",
            ] {
                std::fs::write(&file, kept).unwrap();
                assert_eq!(find(), Ok(None), "{kept}");
            }
            std::fs::write(&file, "[env").unwrap();
            assert!(find().unwrap_err().contains(file.as_str()));
            std::fs::remove_file(&file).unwrap();
        }

        let config = root.join("repo/.cargo/config.toml");
        let included = root.join("repo/.cargo/more.toml");
        std::fs::write(&included, format!("include = \"config.toml\"\n{forced}")).unwrap();
        for include in [
            "\"more.toml\"",
            "[\"gone.toml\", \"more.toml\"]",
            "[{ path = \"more.toml\", optional = true }]",
        ] {
            std::fs::write(&config, format!("include = {include}\n")).unwrap();
            assert_eq!(find(), Ok(Some((included.clone(), "TMP"))), "{include}");
        }
        // A cycle ends.
        std::fs::write(&included, "include = \"config.toml\"\n").unwrap();
        assert_eq!(find(), Ok(None));
    }

    #[test]
    fn cargos_home_is_its_variable_or_in_the_users_home() {
        let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let user = (home.to_owned(), "/u".to_owned());
        let set = |value: &str| ("CARGO_HOME".to_owned(), value.to_owned());
        let of_user = Some(Utf8Path::new("/u").join(".cargo"));
        assert_eq!(cargo_home(&[user.clone(), set("/c")]), Some("/c".into()));
        assert_eq!(cargo_home(&[user.clone(), set("")]), of_user);
        assert_eq!(cargo_home(&[user]), of_user);
        assert_eq!(cargo_home(&[]), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_is_added_last_to_a_path_that_lacks_it() {
        for (path, expected) in [
            (Some("/a:/b"), "/a:/b:/c/bin"),
            // Where it is there, its place is the caller's choice.
            (Some("/c/bin:/a"), "/c/bin:/a"),
            (Some("/c/bin/:/a"), "/c/bin/:/a"),
            (Some("/c/bin2"), "/c/bin2:/c/bin"),
            (None, "/c/bin"),
        ] {
            let ending = path_ending_in(path, Utf8Path::new("/c/bin"));
            assert_eq!(ending.as_deref(), Ok(expected), "{path:?}");
        }
        let refused = path_ending_in(Some("/a"), Utf8Path::new("/c:d/bin"));
        assert!(refused.unwrap_err().contains("`/c:d/bin`"));
    }

    #[cfg(windows)]
    #[test]
    fn a_directory_holding_the_separator_is_added_to_a_path_as_one() {
        let dir = Utf8Path::new(r"C:\c;d\bin");
        let path = path_ending_in(Some(r"C:\a"), dir).unwrap();
        assert_eq!(path, r#"C:\a;"C:\c;d\bin""#);
        // Found there, so not added again.
        assert_eq!(path_ending_in(Some(&path), dir).as_ref(), Ok(&path));
        assert!(path_ending_in(None, Utf8Path::new("C:\\c\"d")).is_err());
    }

    #[test]
    fn a_check_sees_the_hosts_own_timezone_not_a_forced_one() {
        let plan = ProcessPlan::new("cargo", Vec::new(), Utf8PathBuf::from("."));
        assert!(!plan.env.contains_key("TZ"), "{:?}", plan.env);
        let parent = [
            ("PATH".to_owned(), "/bin".to_owned()),
            ("TZ".to_owned(), "America/Toronto".to_owned()),
        ];
        let env = child_env(parent.clone(), &plan.env);
        assert!(!env.contains_key("TZ"), "{env:?}");
        assert!(!keyed_env(parent, &[]).iter().any(|(k, _)| k == "TZ"));
    }

    #[test]
    fn neither_the_signing_agent_nor_injected_git_config_is_inherited() {
        let parent = [
            ("PATH".to_owned(), "/bin".to_owned()),
            ("SSH_AUTH_SOCK".to_owned(), "/run/agent.sock".to_owned()),
            ("GNUPGHOME".to_owned(), "/home/u/.gnupg".to_owned()),
            ("GPG_TTY".to_owned(), "/dev/pts/0".to_owned()),
            ("GIT_CONFIG_COUNT".to_owned(), "1".to_owned()),
            ("GIT_CONFIG_KEY_0".to_owned(), "commit.gpgsign".to_owned()),
            ("GIT_CONFIG_VALUE_0".to_owned(), "true".to_owned()),
        ];
        let plan = ProcessPlan::new("git", Vec::new(), Utf8PathBuf::from("."));
        let env = child_env(parent.clone(), &plan.env);
        assert_eq!(
            env.keys().map(String::as_str).collect::<Vec<_>>(),
            ["CARGO_TERM_COLOR", "LC_ALL", "NO_COLOR", "PATH"]
        );
        assert!(
            keyed_env(parent, &[])
                .iter()
                .all(|(k, _)| !k.starts_with("GIT_"))
        );
    }

    /// A host whose git config is only what a test writes: a home directory,
    /// an XDG directory, a system file, and a repository to work in.
    #[cfg(unix)]
    struct GitHost {
        _dir: tempfile::TempDir,
        root: Utf8PathBuf,
    }

    #[cfg(unix)]
    impl GitHost {
        /// Commit signing that fails if it is ever attempted.
        const SIGNS: &str = "[commit]\n\tgpgsign = true\n[gpg]\n\tprogram = false\n";
        /// The same for tags, leaving commits unsigned.
        const SIGNS_TAGS: &str = "[tag]\n\tgpgsign = true\n[gpg]\n\tprogram = false\n";
        const COMMIT: &str = "git commit -q --allow-empty -m x";
        const TAG: &str = "git commit -q --allow-empty -m x && git tag -m x v1";
        /// Each kind of signing, with the command it reaches.
        const KINDS: [(&str, &str); 2] =
            [(Self::SIGNS, Self::COMMIT), (Self::SIGNS_TAGS, Self::TAG)];
        /// Prints the global config file a check was pointed at, if any.
        const PRINT_GLOBAL: &str = "printf %s \"$GIT_CONFIG_GLOBAL\"";

        async fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = Utf8PathBuf::from_path_buf(dir.path().canonicalize().unwrap()).unwrap();
            for sub in ["home", "xdg \"q\"/git", "repo"] {
                std::fs::create_dir_all(root.join(sub)).unwrap();
            }
            let host = Self { _dir: dir, root };
            host.write(
                "home/.gitconfig",
                "[user]\n\tname = u\n\temail = u@example.com\n",
            );
            host.write("system", "");
            assert!(host.sh("git init -q").await.succeeded());
            host
        }

        fn write(&self, file: &str, text: &str) {
            std::fs::write(self.root.join(file), text).unwrap();
        }

        fn append(&self, file: &str, text: &str) {
            let path = self.root.join(file);
            let before = std::fs::read_to_string(&path).unwrap_or_default();
            std::fs::write(path, before + text).unwrap();
        }

        fn plan(&self, script: &str) -> ProcessPlan {
            let mut plan = ProcessPlan::new(
                "/bin/sh",
                vec!["-c".into(), script.into()],
                self.root.join("repo"),
            );
            for (name, path) in [
                ("HOME", "home"),
                ("XDG_CONFIG_HOME", "xdg \"q\""),
                ("GIT_CONFIG_SYSTEM", "system"),
            ] {
                plan.env
                    .insert(name.to_owned(), self.root.join(path).into_string());
            }
            plan
        }

        async fn sh(&self, script: &str) -> ProcessOutput {
            SystemExec.run(&self.plan(script)).await.unwrap()
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_plans_stdin_reaches_the_child_and_a_pass_that_ignored_it_is_an_error() {
        let long = vec![b'a'; 1 << 20];
        let run = |script: &str, stdin: Option<Vec<u8>>| {
            let mut plan = ProcessPlan::new(
                "/bin/sh",
                vec!["-c".into(), script.into()],
                Utf8PathBuf::from("/"),
            );
            plan.stdin = stdin;
            async move { SystemExec.run(&plan).await }
        };
        assert_eq!(run("cat", None).await.unwrap().stdout, b"");
        assert_eq!(run("cat", Some(long.clone())).await.unwrap().stdout, long);
        // A short input fits in the pipe's buffer, so writing it succeeds
        // whether or not it is read, and however long the child lives.
        let short = b"bad message\n".to_vec();
        for input in [&short, &long] {
            for script in ["exit 0", "sleep 0.1; exit 0", "head -c 3 >/dev/null"] {
                let err = run(script, Some(input.clone())).await.unwrap_err();
                assert!(err.to_string().contains("without reading"), "{err}");
            }
            let failed = run("exit 3", Some(input.clone())).await.unwrap();
            assert_eq!(failed.exit_code, Some(3));
        }
        assert_eq!(run("exit 0", Some(Vec::new())).await.unwrap().stdout, b"");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn signing_the_host_turns_on_is_off_in_a_check() {
        for file in ["home/.gitconfig", "xdg \"q\"/git/config", "system"] {
            for (signs, command) in GitHost::KINDS {
                let host = GitHost::new().await;
                host.append(file, signs);
                let out = host.sh(command).await;
                assert!(
                    out.succeeded(),
                    "{file}: {command}: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                // The rest of the user's config still applies.
                let out = host
                    .sh("git config user.name; git config gpg.program")
                    .await;
                assert_eq!(out.stdout, b"u\nfalse\n", "{file}");
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn signing_a_repository_turns_on_stays_on() {
        for (signs, command) in GitHost::KINDS {
            for host_config in ["", signs] {
                let host = GitHost::new().await;
                host.append("home/.gitconfig", host_config);
                host.append("repo/.git/config", signs);
                let out = host.sh(command).await;
                assert!(!out.succeeded(), "{command}: nothing signed, yet it passed");
                let stderr = String::from_utf8_lossy(&out.stderr);
                assert!(stderr.contains("gpg failed to sign"), "{stderr}");
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_host_that_does_not_sign_keeps_its_own_global_config() {
        let host = GitHost::new().await;
        host.append("repo/.git/config", GitHost::SIGNS);
        assert_eq!(host.sh(GitHost::PRINT_GLOBAL).await.stdout, b"");

        host.append("home/.gitconfig", GitHost::SIGNS);
        let file = String::from_utf8(host.sh(GitHost::PRINT_GLOBAL).await.stdout).unwrap();
        assert!(!file.is_empty());
        assert!(!Utf8Path::new(&file).exists(), "{file} was left behind");
    }

    /// A repository's mise `[env]` can set `GIT_CONFIG_GLOBAL`, which git reads
    /// in place of the user's own files.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_global_config_the_plan_names_is_the_one_a_check_reads() {
        let script = format!("{} && git config user.name", GitHost::COMMIT);
        let named = "[user]\n\tname = named\n\temail = n@example.com\n";
        for signing_file in ["named", "system"] {
            let host = GitHost::new().await;
            host.write("named", named);
            host.append(signing_file, GitHost::SIGNS);
            for value in [host.root.join("named").as_str(), "../named"] {
                let mut plan = host.plan(&script);
                plan.env.insert("GIT_CONFIG_GLOBAL".into(), value.into());
                let out = SystemExec.run(&plan).await.unwrap();
                let stderr = String::from_utf8_lossy(&out.stderr);
                assert!(out.succeeded(), "{signing_file}: {value}: {stderr}");
                assert_eq!(out.stdout, b"named\n", "{signing_file}: {value}");
            }
        }

        // Set but empty, it names no file, and the user's own stay unread.
        let host = GitHost::new().await;
        host.append("system", GitHost::SIGNS);
        let mut plan = host.plan("git config user.name");
        plan.env.insert("GIT_CONFIG_GLOBAL".into(), String::new());
        assert_eq!(SystemExec.run(&plan).await.unwrap().stdout, b"");
    }

    /// Git takes a relative `XDG_CONFIG_HOME` from the directory it runs in, an
    /// include from the directory of the file that names it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_relative_xdg_config_home_is_read_from_the_checks_directory() {
        let script = format!("{} && git config test.from", GitHost::COMMIT);
        let xdg_file = "xdg \"q\"/git/config";
        for signing_file in ["home/.gitconfig", xdg_file, "system"] {
            let host = GitHost::new().await;
            host.write(xdg_file, "[test]\n\tfrom = xdg\n");
            host.append(signing_file, GitHost::SIGNS);
            let mut plan = host.plan(&script);
            plan.env
                .insert("XDG_CONFIG_HOME".into(), "../xdg \"q\"".into());
            let out = SystemExec.run(&plan).await.unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.succeeded(), "{signing_file}: {stderr}");
            assert_eq!(out.stdout, b"xdg\n", "{signing_file}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_unreadable_git_config_counts_as_signing() {
        let host = GitHost::new().await;
        host.write("system", "not a git config");
        assert_ne!(host.sh(GitHost::PRINT_GLOBAL).await.stdout, b"");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_git_that_does_not_answer_in_time_counts_as_signing() {
        let host = GitHost::new().await;
        // Opening a pipe nobody writes to blocks git.
        assert!(
            host.sh("rm ../system && mkfifo ../system")
                .await
                .succeeded()
        );
        let plan = host.plan("");
        let env = child_env(std::env::vars(), &plan.env);
        assert!(host_signs(&plan.cwd, &env, Duration::from_millis(200)).await);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn without_a_git_nothing_signs() {
        let host = GitHost::new().await;
        host.append("home/.gitconfig", GitHost::SIGNS);
        let mut plan = host.plan(GitHost::PRINT_GLOBAL);
        let empty = host.root.join("home").into_string();
        plan.env.insert("PATH".into(), empty);
        let out = SystemExec.run(&plan).await.unwrap();
        assert!(out.succeeded());
        assert_eq!(out.stdout, b"");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_check_does_not_run_when_signing_cannot_be_turned_off() {
        let host = GitHost::new().await;
        host.append("home/.gitconfig", GitHost::SIGNS);
        let missing = host.root.join("missing");
        let plan = host.plan("touch ../ran");
        let result = SystemExec.run_with_temp(&plan, missing.as_os_str()).await;
        assert!(
            matches!(&result, Err(ExecError::Spawn { detail, .. }) if detail.contains("signing off")),
            "{result:?}"
        );
        assert!(!host.root.join("ran").exists());
    }

    #[test]
    fn build_flags_are_keyed_and_cache_locations_are_not() {
        let parent = [
            ("PATH".to_owned(), "/bin".to_owned()),
            ("RUSTFLAGS".to_owned(), "-Dwarnings".to_owned()),
            ("GOFLAGS".to_owned(), "-tags=x".to_owned()),
            ("CARGO_TARGET_DIR".to_owned(), "/t".to_owned()),
            ("UV_CACHE_DIR".to_owned(), "/c".to_owned()),
            ("GITHUB_TOKEN".to_owned(), "secret".to_owned()),
        ];
        let keyed = keyed_env(parent, &[]);
        assert_eq!(
            keyed.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
            ["CARGO_TARGET_DIR", "GOFLAGS", "RUSTFLAGS"]
        );
        assert!(NOT_KEYED.iter().all(|k| INHERITED.contains(k)));
    }

    #[test]
    fn only_the_named_variables_pass_through() {
        let parent = [
            ("PATH".to_owned(), "/bin".to_owned()),
            (
                "PKG_CONFIG_PATH".to_owned(),
                "/opt/ffmpeg/lib/pkgconfig".to_owned(),
            ),
            ("FFMPEG_DIR".to_owned(), "/opt/ffmpeg".to_owned()),
            ("LD_LIBRARY_PATH".to_owned(), "/opt/lib".to_owned()),
        ];
        let pass = ["PKG_CONFIG_PATH".to_owned(), "UNSET_HERE".to_owned()];
        assert_eq!(
            passed_env(parent.clone(), &pass),
            BTreeMap::from([(
                "PKG_CONFIG_PATH".to_owned(),
                "/opt/ffmpeg/lib/pkgconfig".to_owned()
            )])
        );
        assert!(passed_env(parent, &[]).is_empty(), "nothing by default");
    }

    #[test]
    fn a_passed_variable_moves_the_key_through_a_hash_of_its_value() {
        let with = |value: &str| {
            keyed_env(
                [
                    ("PATH".to_owned(), "/bin".to_owned()),
                    ("FFMPEG_DIR".to_owned(), value.to_owned()),
                ],
                &["FFMPEG_DIR".to_owned()],
            )
        };
        let a = with("/opt/ffmpeg-6");
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].0, "FFMPEG_DIR");
        assert!(a[0].1.starts_with("blake3:"), "{a:?}");
        assert!(!a[0].1.contains("ffmpeg"), "the value is never keyed raw");
        assert_ne!(a, with("/opt/ffmpeg-7"));
        assert_eq!(a, with("/opt/ffmpeg-6"));
        assert!(
            keyed_env([("FFMPEG_DIR".to_owned(), "/x".to_owned())], &[]).is_empty(),
            "an unlisted variable is not keyed"
        );
    }

    /// `[env]` validation lives in the core, which cannot see this module:
    /// every name a child inherits or a plan sets must be one it refuses, so
    /// a passed variable never replaces one of them.
    #[test]
    fn the_configuration_refuses_every_name_a_check_already_gets() {
        use vibe_check_core::config::env_reserved;
        let plan = ProcessPlan::new("x", Vec::new(), Utf8PathBuf::from("."));
        let set = plan.env.keys().map(String::as_str);
        let isolation = crate::tools::MISE_ISOLATION.iter().map(|(k, _)| *k);
        for name in INHERITED
            .iter()
            .copied()
            .chain(set)
            .chain(isolation)
            .chain(["MISE_CEILING_PATHS"])
        {
            assert!(env_reserved(name), "`{name}` is not reserved");
        }
        for prefix in INHERITED_PREFIXES {
            assert!(env_reserved(&format!("{prefix}ANYTHING")), "{prefix}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn output_is_captured_and_exit_codes_reported() {
        let plan = ProcessPlan::new(
            "sh",
            vec!["-c".into(), "echo out; echo err >&2; exit 3".into()],
            Utf8PathBuf::from("/"),
        );
        let out = SystemExec.run(&plan).await.unwrap();
        assert_eq!(out.exit_code, Some(3));
        assert_eq!(out.stdout, b"out\n");
        assert_eq!(out.stderr, b"err\n");
        assert!(!out.succeeded());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn output_beyond_the_cap_is_dropped_and_flagged() {
        let plan = ProcessPlan::new(
            "sh",
            vec![
                "-c".into(),
                format!("head -c {} /dev/zero", OUTPUT_CAP + 10),
            ],
            Utf8PathBuf::from("/"),
        );
        let out = SystemExec.run(&plan).await.unwrap();
        assert!(out.succeeded());
        assert!(out.truncated);
        assert_eq!(out.stdout.len(), OUTPUT_CAP);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_timeout_kills_and_is_not_a_success() {
        let mut plan = ProcessPlan::new(
            "sh",
            vec!["-c".into(), "exec sleep 30".into()],
            Utf8PathBuf::from("/"),
        );
        plan.timeout = Duration::from_millis(200);
        let out = SystemExec.run(&plan).await.unwrap();
        assert!(out.timed_out);
        assert!(!out.succeeded());
    }

    /// Without `exec`, `sleep` is a grandchild holding the output pipes, as a
    /// test binary under cargo or go is. Killing only the direct child left
    /// the readers blocked until it exited on its own.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_timeout_kills_grandchildren_too() {
        let mut plan = ProcessPlan::new(
            "sh",
            vec!["-c".into(), "sleep 30; echo unreachable".into()],
            Utf8PathBuf::from("/"),
        );
        plan.timeout = Duration::from_millis(200);
        let out = tokio::time::timeout(Duration::from_secs(10), SystemExec.run(&plan))
            .await
            .expect("returned well before the grandchild would have exited")
            .unwrap();
        assert!(out.timed_out);
        assert!(!out.succeeded());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_background_process_left_behind_does_not_hold_the_run_open() {
        let plan = ProcessPlan::new(
            "sh",
            vec!["-c".into(), "sleep 30 & echo done".into()],
            Utf8PathBuf::from("/"),
        );
        let out = tokio::time::timeout(Duration::from_secs(10), SystemExec.run(&plan))
            .await
            .expect("returned once the direct child exited")
            .unwrap();
        assert!(out.succeeded());
        assert_eq!(out.stdout, b"done\n");
    }

    #[tokio::test]
    async fn a_missing_program_is_not_found() {
        let plan = ProcessPlan::new(
            "vibe-check-no-such-program",
            Vec::new(),
            Utf8PathBuf::from("."),
        );
        assert!(matches!(
            SystemExec.run(&plan).await,
            Err(ExecError::NotFound { .. })
        ));
    }
}
