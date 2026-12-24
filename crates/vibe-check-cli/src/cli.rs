//! The command line.
//!
//! `vibe-check` with no subcommand is `vibe-check run`; see
//! [`with_default_command`].

use std::ffi::OsString;

use camino::Utf8PathBuf;
use clap::{Args, Parser, Subcommand, ValueEnum};

/// How `run` prints its report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, ValueEnum)]
pub enum RunFormat {
    /// Text for a terminal.
    #[default]
    Human,
    /// The report as JSON.
    Json,
    /// GitHub workflow commands (annotations) plus text; also writes the job
    /// summary to `$GITHUB_STEP_SUMMARY` when it is set.
    Github,
}

/// How `plan` prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, ValueEnum)]
pub enum PlanFormat {
    /// Text for a terminal.
    #[default]
    Human,
    /// The plan as JSON.
    Json,
    /// A GitHub Actions matrix, one entry per check.
    GithubMatrix,
}

/// How `tools` prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, ValueEnum)]
pub enum ToolsFormat {
    /// Text for a terminal.
    #[default]
    Human,
    /// A Markdown table, for `docs/integrations.md`.
    Md,
    /// The tool map as JSON.
    Json,
}

/// Where tools come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, ValueEnum)]
pub enum ToolsMode {
    /// mise when it is on PATH, otherwise PATH.
    #[default]
    Auto,
    /// Through `mise exec`, at pinned versions.
    Mise,
    /// Whatever is on PATH.
    Path,
}

/// Options shared by commands that read the repository.
#[derive(Args, Debug, Clone, Default)]
pub struct RepoArgs {
    /// Repository to check; defaults to the one containing the current
    /// directory.
    #[arg(short = 'C', long = "repo", global = true)]
    pub repo: Option<Utf8PathBuf>,
}

/// `run` options.
#[derive(Args, Debug, Clone, Default)]
pub struct RunArgs {
    /// Run only these checks (an id such as `rust.clippy`, an instance such as
    /// `js.test@web`, or an ecosystem such as `rust`). Repeatable.
    #[arg(long = "check", value_name = "ID")]
    pub check: Vec<String>,
    /// Apply fixes first, for checks whose tool can fix.
    #[arg(long)]
    pub fix: bool,
    /// Skip these checks. Local only: rejected when `CI` is set.
    #[arg(long = "skip", value_name = "ID")]
    pub skip: Vec<String>,
    /// Run only the checks touched by the change: by each check's trigger, the
    /// uncommitted changes, staged or not, or those of `--range`. Approximate,
    /// so local only: rejected when `CI` is set.
    #[arg(long, conflicts_with = "base")]
    pub changed: bool,
    /// Compare against this revision (default: `origin/$GITHUB_BASE_REF`,
    /// else the repository's main branch).
    #[arg(long, value_name = "REF")]
    pub base: Option<String>,
    /// Check the commits in this range, such as those a push sends, instead of
    /// those since the base. It must end at `HEAD`.
    #[arg(long, value_name = "FROM..TO", conflicts_with = "base")]
    pub range: Option<String>,
    /// Output format.
    #[arg(long, value_enum, default_value_t)]
    pub format: RunFormat,
    /// Where tools come from.
    #[arg(long, value_enum, default_value_t, env = "VIBE_CHECK_TOOLS")]
    pub tools: ToolsMode,
    /// Result cache directory.
    #[arg(long, value_name = "DIR", env = "VIBE_CHECK_CACHE_DIR")]
    pub cache_dir: Option<Utf8PathBuf>,
    /// Do not read or write the result cache.
    #[arg(long)]
    pub no_cache: bool,
    /// Checks run at once (default: half the CPUs).
    #[arg(long, short = 'j')]
    pub jobs: Option<usize>,
}

/// The `ci` subcommands.
#[derive(Subcommand, Debug, Clone)]
pub enum CiCommand {
    /// Print the directories a CI should cache, with keys, as JSON.
    CacheSpec {
        /// Result cache directory, as for `run`.
        #[arg(long, value_name = "DIR", env = "VIBE_CHECK_CACHE_DIR")]
        cache_dir: Option<Utf8PathBuf>,
    },
}

/// A subcommand.
#[derive(Subcommand, Debug, Clone)]
pub enum Command {
    /// Run the planned checks (the default).
    Run(RunArgs),
    /// Check one commit message as `repo.commits` will check the commit: for a
    /// `commit-msg` hook.
    CommitMsg {
        /// The file holding the message, as git passes it to the hook.
        #[arg(value_name = "FILE")]
        file: Utf8PathBuf,
        /// Where tools come from.
        #[arg(long, value_enum, default_value_t, env = "VIBE_CHECK_TOOLS")]
        tools: ToolsMode,
    },
    /// Detect ecosystems and write an explicit `vibe-check.toml`.
    Init {
        /// Also write `.github/workflows/vibe-check.yml`.
        #[arg(long)]
        workflow: bool,
        /// Overwrite existing files.
        #[arg(long)]
        force: bool,
    },
    /// Show what would run, and why.
    Plan {
        /// Plan only these checks.
        #[arg(long = "check", value_name = "ID")]
        check: Vec<String>,
        /// Compare against this revision.
        #[arg(long, value_name = "REF")]
        base: Option<String>,
        /// Output format.
        #[arg(long, value_enum, default_value_t)]
        format: PlanFormat,
    },
    /// List every tool vibe-check integrates, with its pinned version.
    Tools {
        /// Output format.
        #[arg(long, value_enum, default_value_t)]
        format: ToolsFormat,
    },
    /// CI integration helpers.
    #[command(subcommand)]
    Ci(CiCommand),
    /// Print the JSON Schema of `vibe-check.toml`.
    Schema,
}

/// `vibe-check`: an opinionated polyglot check runner.
#[derive(Parser, Debug)]
#[command(name = "vibe-check", version, about, long_about = None)]
pub struct Cli {
    /// Repository selection.
    #[command(flatten)]
    pub repo: RepoArgs,
    /// The subcommand. [`with_default_command`] inserts `run` when none is
    /// given.
    #[command(subcommand)]
    pub command: Command,
}

/// Subcommand names, and the arguments that are answered without one.
const SUBCOMMANDS: &[&str] = &[
    "run",
    "commit-msg",
    "init",
    "plan",
    "tools",
    "ci",
    "schema",
    "help",
    "-h",
    "--help",
    "-V",
    "--version",
];

/// Insert `run` where the subcommand would be, when there is none, so
/// `vibe-check --check rust` means `vibe-check run --check rust`.
///
/// Arguments stay [`OsString`]s: a non-UTF-8 argument is clap's to reject
/// with a usage error, not ours to panic on.
#[must_use]
pub fn with_default_command(args: Vec<OsString>) -> Vec<OsString> {
    let mut index = 1;
    while let Some(arg) = args.get(index) {
        match arg.to_str() {
            Some("-C" | "--repo") => index += 2,
            Some(a) if a.starts_with("--repo=") || (a.starts_with("-C") && a.len() > 2) => {
                index += 1;
            }
            _ => break,
        }
    }
    let has_subcommand = args
        .get(index)
        .and_then(|a| a.to_str())
        .is_some_and(|a| SUBCOMMANDS.contains(&a));
    let mut out = args;
    if !has_subcommand {
        let at = index.min(out.len());
        out.insert(at, OsString::from("run"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Command {
        let args = args.iter().map(OsString::from).collect();
        Cli::try_parse_from(with_default_command(args))
            .unwrap()
            .command
    }

    #[test]
    fn no_subcommand_is_run() {
        let Command::Run(run) = parse(&["vibe-check", "--check", "rust", "--format", "json"])
        else {
            panic!("not run");
        };
        assert_eq!(run.check, ["rust"]);
        assert_eq!(run.format, RunFormat::Json);
        assert!(matches!(parse(&["vibe-check"]), Command::Run(_)));
        assert!(matches!(
            parse(&["vibe-check", "-C", "/tmp"]),
            Command::Run(_)
        ));
        assert!(matches!(parse(&["vibe-check", "-C", "/tmp", "--fix"]), Command::Run(r) if r.fix));
    }

    #[test]
    fn every_documented_command_parses() {
        for args in [
            vec![
                "vibe-check",
                "run",
                "--fix",
                "--skip",
                "repo.typos",
                "--base",
                "main",
            ],
            vec!["vibe-check", "run", "--changed", "--range", "a..HEAD"],
            vec!["vibe-check", "commit-msg", ".git/COMMIT_EDITMSG"],
            vec!["vibe-check", "init", "--workflow"],
            vec!["vibe-check", "plan", "--format", "github-matrix"],
            vec!["vibe-check", "tools", "--format", "md"],
            vec!["vibe-check", "ci", "cache-spec"],
            vec!["vibe-check", "schema"],
            vec!["vibe-check", "-C", "/tmp", "plan"],
            vec!["vibe-check", "--repo=/tmp", "schema"],
        ] {
            let owned = args.iter().map(OsString::from).collect();
            assert!(
                Cli::try_parse_from(with_default_command(owned)).is_ok(),
                "{args:?}"
            );
        }
    }

    #[test]
    fn a_base_is_refused_beside_an_option_that_would_ignore_it() {
        for option in ["--changed", "--range=a..b"] {
            let args = ["vibe-check", "--base", "main", option];
            let args = with_default_command(args.iter().map(OsString::from).collect());
            assert!(Cli::try_parse_from(args).is_err(), "{option}");
        }
    }

    #[test]
    fn help_and_version_are_not_turned_into_run() {
        for flag in ["--help", "-V", "help"] {
            let args = vec![OsString::from("vibe-check"), OsString::from(flag)];
            assert_eq!(with_default_command(args.clone()), args);
        }
    }
}
