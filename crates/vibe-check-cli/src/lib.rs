//! vibe-check: detect a repository's ecosystems, run the best tool for each
//! configured check with correct caching, and report one result.
//!
//! The binaries are thin wrappers over [`run`], through
//! [`panic::run_guarded`], so every outcome maps to the table in [`exit`].

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod cli;
pub mod exit;
pub mod panic;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use camino::{Utf8Path, Utf8PathBuf};
use vibe_check_core::catalogue::{self, CheckDef};
use vibe_check_core::config::{self, Config};
use vibe_check_core::ecosystem::{detect, fixture_paths};
use vibe_check_core::result::CheckResult;
use vibe_check_core::{init, report};
use vibe_check_runner::cache_spec::{self, SpecRequest};
use vibe_check_runner::engine::{self, RunOptions};
use vibe_check_runner::exec::SystemExec;
use vibe_check_runner::git;
use vibe_check_runner::message::{self, Verdict};
use vibe_check_runner::prepare::{self, PrepareError, Prepared, Request};
use vibe_check_runner::store::{self, ResultCache};
use vibe_check_runner::tools::{self, Provision, Provisioner, ToolKind, ToolMap};

pub use cli::{Cli, Command};

use cli::{CiCommand, PlanFormat, RunArgs, RunFormat, ToolsFormat, ToolsMode};

/// Why a command did not produce an exit code of its own.
#[derive(Debug)]
pub enum Failure {
    /// The command line or configuration was rejected: exit 2.
    Usage(String),
    /// vibe-check itself failed: exit 1.
    Internal(eyre::Report),
}

impl From<PrepareError> for Failure {
    fn from(error: PrepareError) -> Self {
        match error {
            PrepareError::Usage(m) => Self::Usage(m),
            PrepareError::Failure(m) => Self::Internal(eyre::eyre!(m)),
            other => Self::Internal(eyre::eyre!(other.to_string())),
        }
    }
}

fn internal(error: impl std::fmt::Display) -> Failure {
    Failure::Internal(eyre::eyre!(error.to_string()))
}

/// A `::stop-commands::` token the checked tools cannot predict, so none of
/// their output can switch workflow commands back on (#146).
///
/// It is drawn after every tool has exited, from the OS-seeded keys of std's
/// `RandomState`: 128 bits of SipHash output under secret keys, which needs no
/// new dependency. The token reaches only stdout, never a report field or a
/// cache key, so it does not touch determinism.
fn stop_commands_token() -> String {
    use std::hash::{BuildHasher, RandomState};
    let state = RandomState::new();
    format!(
        "vibe-check-{:016x}{:016x}",
        state.hash_one(0_u8),
        state.hash_one(1_u8)
    )
}

fn env_snapshot() -> BTreeMap<String, String> {
    std::env::vars().collect()
}

/// Refuse `pull_request_target`: it hands a write token and secrets to a
/// workflow running fork-authored code, and vibe-check runs that code's
/// tools.
fn refuse_pull_request_target(env: &BTreeMap<String, String>) -> Result<(), Failure> {
    if env.get("GITHUB_EVENT_NAME").map(String::as_str) == Some("pull_request_target") {
        return Err(Failure::Usage(
            "vibe-check refuses to run on `pull_request_target`: that trigger gives a write \
             token and repository secrets to a workflow running fork-authored code, and \
             vibe-check runs that code's tools. Use `on: pull_request`. There is no option \
             that permits this."
                .to_owned(),
        ));
    }
    Ok(())
}

fn repo_root(repo: Option<&Utf8Path>) -> Result<Utf8PathBuf, Failure> {
    let start = match repo {
        Some(path) => path.to_owned(),
        None => std::env::current_dir().map_err(internal).and_then(|dir| {
            Utf8PathBuf::try_from(dir)
                .map_err(|e| Failure::Usage(format!("the current directory is not UTF-8: {e}")))
        })?,
    };
    git::toplevel(&start)
        .map_err(|e| Failure::Usage(format!("{e}; run vibe-check inside a git repository")))
}

fn print(text: &str) {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(text.as_bytes());
    if !text.ends_with('\n') {
        let _ = out.write_all(b"\n");
    }
    let _ = out.flush();
}

/// Say on stderr how a check ended, while others may still be running. A
/// write that fails is ignored: the report and the exit code carry the result.
fn print_progress(result: &CheckResult) {
    use std::io::Write;
    let line = format!("{}\n", report::progress(result));
    let _ = std::io::stderr().lock().write_all(line.as_bytes());
}

fn which_mise(env: &BTreeMap<String, String>) -> bool {
    let path = env.get("PATH").map(std::ffi::OsString::from);
    tools::which("mise", path.as_deref()).is_some()
}

fn provisioner<'d>(
    mode: ToolsMode,
    root: &Utf8Path,
    defs: impl Iterator<Item = &'d CheckDef>,
    env: &BTreeMap<String, String>,
) -> Result<Provisioner, Failure> {
    let map = ToolMap::builtin().map_err(internal)?;
    let mode = match mode {
        ToolsMode::Mise => {
            if !which_mise(env) {
                return Err(Failure::Usage(
                    "--tools mise needs `mise` on PATH (https://mise.jdx.dev)".to_owned(),
                ));
            }
            Provision::Mise
        }
        ToolsMode::Path => Provision::Path,
        ToolsMode::Auto => {
            if which_mise(env) {
                Provision::Mise
            } else {
                Provision::Path
            }
        }
    };
    let envs = tools::mise_environments(&|key| env.get(key).cloned());
    let files = tools::RepoFiles { root };
    // Read under `--tools path` too, so a pin file that cannot be read is
    // refused the same way whatever provides the tools.
    let pins = tools::root_mise_pins(&envs, &files).map_err(Failure::Usage)?;
    let uses = defs.flat_map(|def| {
        def.tools()
            .into_iter()
            .map(|tool| (def.scope.clone(), tool.to_owned()))
    });
    Ok(Provisioner::new(mode, map, pins, root)
        .map_err(Failure::Usage)?
        .resolve_fallbacks(uses, &envs, &files))
}

fn default_jobs() -> usize {
    std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).max(1))
}

async fn run_checks(
    root: Utf8PathBuf,
    args: RunArgs,
    env: BTreeMap<String, String>,
) -> Result<u8, Failure> {
    let request = Request {
        root,
        base: args.base.clone(),
        select: args.check.clone(),
        skip: args.skip.clone(),
        range: args.range.clone(),
        changed: args.changed,
        env: env.clone(),
    };
    let prepared = tokio::task::spawn_blocking(move || prepare::prepare(&request))
        .await
        .map_err(internal)??;
    let defs = prepared.planned.iter().map(|planned| &planned.def);
    let provisioner = provisioner(args.tools, &prepared.root, defs, &env)?;
    let cache_dir = if args.no_cache {
        None
    } else {
        args.cache_dir
            .clone()
            .or_else(|| store::default_dir(&|k| env.get(k).cloned()))
    };
    let options = RunOptions {
        fix: args.fix,
        jobs: args.jobs.unwrap_or_else(default_jobs),
        path_var: env.get("PATH").map(std::ffi::OsString::from),
        ..RunOptions::default()
    };
    let finished: &(dyn Fn(&CheckResult) + Sync) = match args.format {
        RunFormat::Human | RunFormat::Github => &print_progress,
        RunFormat::Json => &|_| (),
    };
    let report = engine::run_observed(
        prepared,
        provisioner,
        Arc::new(SystemExec),
        ResultCache::new(cache_dir),
        options,
        finished,
    )
    .await;
    match args.format {
        RunFormat::Human => print(&report::human(&report)),
        RunFormat::Json => print(&report::json(&report)),
        RunFormat::Github => {
            print(&report::github(&report, &stop_commands_token()));
            if let Some(path) = env.get("GITHUB_STEP_SUMMARY").filter(|p| !p.is_empty()) {
                use std::io::Write;
                let written = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .and_then(|mut f| f.write_all(report::markdown(&report).as_bytes()));
                if let Err(e) = written {
                    eprintln!("warning: could not write the job summary to {path}: {e}");
                }
            }
            if let Some(path) = env.get("GITHUB_OUTPUT").filter(|p| !p.is_empty()) {
                use std::io::Write;
                let written = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .and_then(|mut f| f.write_all(step_outputs(&report).as_bytes()));
                if let Err(e) = written {
                    eprintln!("warning: could not write the step outputs to {path}: {e}");
                }
            }
        }
    }
    Ok(report.exit_code())
}

/// The step outputs the action's cache-save decision reads
/// (`dist/save-decision.sh`), counted from the report rather than inferred
/// from the exit code, which cannot tell a failing check from one that never
/// ran (#171).
///
/// `errored` counts results in ERROR: a check that could not run built
/// nothing worth caching. A waiver changes whether the error blocks, not that
/// nothing ran, so a waived ERROR counts too, and so does a waived result
/// whose underlying outcome is unknown: it fails closed. `executed` counts the checks that ran a tool in this
/// run (pass, fail, pre-existing), so a run served wholly from the result
/// cache, which built nothing either, is not mistaken for a warm one. A
/// missing line, because the write failed or the binary never got this far,
/// reads as "do not save" on the other side: it fails closed.
fn step_outputs(report: &vibe_check_core::result::Report) -> String {
    use vibe_check_core::result::Outcome;
    let errored = report
        .results
        .iter()
        .filter(|r| match r.outcome {
            Outcome::Error => true,
            Outcome::Waived => r.waived_outcome != Some(Outcome::Fail),
            _ => false,
        })
        .count();
    let executed = report
        .results
        .iter()
        .filter(|r| {
            matches!(
                r.outcome,
                Outcome::Pass | Outcome::Fail | Outcome::PreExisting
            )
        })
        .count();
    format!("errored={errored}\nexecuted={executed}\n")
}

/// `commit-msg`: 0 when the message in `file` passes or is exempt, 1 when it
/// does not or could not be judged.
async fn commit_msg(
    root: &Utf8Path,
    file: &Utf8Path,
    tools: ToolsMode,
    env: &BTreeMap<String, String>,
) -> Result<u8, Failure> {
    let config = prepare::read_config(root)?;
    let message =
        std::fs::read(file).map_err(|e| Failure::Usage(format!("cannot read {file}: {e}")))?;
    let defs = catalogue::build(&config);
    let commits = defs.iter().filter(|def| def.check == "repo.commits");
    let provisioner = provisioner(tools, root, commits, env)?;
    match message::check(root, &config, &message, &provisioner, &SystemExec).await {
        // Quiet, as a hook that has nothing to say should be.
        Ok(Verdict::Pass) => Ok(exit::EXIT_OK),
        Ok(Verdict::Exempt(why)) => {
            print(&format!("commit message not checked: {why}"));
            Ok(exit::EXIT_OK)
        }
        Ok(Verdict::Fail(why)) => {
            print(&format!("FAIL repo.commits\n{why}"));
            Ok(exit::EXIT_BLOCKING)
        }
        Err(why) => {
            print(&format!("ERROR repo.commits\n{why}"));
            Ok(exit::EXIT_BLOCKING)
        }
    }
}

fn prepare_for(
    root: Utf8PathBuf,
    base: Option<String>,
    select: Vec<String>,
    env: BTreeMap<String, String>,
) -> Result<Prepared, Failure> {
    Ok(prepare::prepare(&Request {
        root,
        base,
        select,
        env,
        ..Request::default()
    })?)
}

/// The opening of `docs/integrations.md`, which `tools --format md` writes
/// whole.
const INTEGRATIONS_HEADER: &str = "\
<!-- Generated by `vibe-check tools --format md > docs/integrations.md`. Do not edit. -->

# Integrations

Every tool vibe-check runs and every builtin check, generated from the
embedded tool map and the check catalogue.
";

/// The catalogue as a Markdown table: one row per check id, merging the
/// variants an enumerated option produces (`rust.test` with nextest or cargo
/// test, `js.install` with each package manager).
fn render_checks_md(defs: &[catalogue::CheckDef], out: &mut String) {
    use std::collections::BTreeSet;
    #[derive(Default)]
    struct Row {
        ecosystem: String,
        summaries: Vec<String>,
        tools: BTreeSet<String>,
        parsers: BTreeSet<&'static str>,
        baseline: bool,
    }
    let mut rows: BTreeMap<&str, Row> = BTreeMap::new();
    for def in defs.iter().filter(|d| {
        !d.check.starts_with("repo.freshness.") && !d.check.starts_with("repo.command.")
    }) {
        let row = rows.entry(&def.check).or_default();
        def.ecosystem.as_str().clone_into(&mut row.ecosystem);
        if !row.summaries.contains(&def.summary) {
            row.summaries.push(def.summary.clone());
        }
        row.tools.extend(def.tools().into_iter().map(str::to_owned));
        row.parsers.insert(def.output.as_str());
        row.baseline |= def.baseline_default;
    }
    out.push_str(
        "\n## Checks\n\n\
         `Findings` names the parser that turns the tool's output into findings; \
         `exit-code` means the exit status alone decides. `Baseline` marks checks \
         whose findings already on the merge base do not block unless configured \
         otherwise. `repo.freshness.<name>` runs a command the repository \
         configures and fails if it changed a tracked file, or created or wrote an \
         untracked one that is not ignored. `repo.command.<name>` runs a \
         read-only command the repository configures and passes on exit 0.\n\n\
         | Check | Ecosystem | What it does | Tools | Findings | Baseline |\n\
         |---|---|---|---|---|---|\n",
    );
    let code = |items: &mut dyn Iterator<Item = &str>| {
        items
            .map(|s| format!("`{s}`"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    for (id, row) in &rows {
        let _ = writeln!(
            out,
            "| `{id}` | {} | {} | {} | {} | {} |",
            row.ecosystem,
            row.summaries.join("; "),
            code(&mut row.tools.iter().map(String::as_str)),
            code(&mut row.parsers.iter().copied()),
            if row.baseline { "yes" } else { "" },
        );
    }
}

fn render_tools(format: ToolsFormat) -> Result<String, Failure> {
    let map = ToolMap::builtin().map_err(internal)?;
    let defs = catalogue::every_variant();
    let used_by = |tool: &str| -> Vec<String> {
        let mut ids: Vec<String> = defs
            .iter()
            .filter(|d| d.tools().contains(&tool))
            .map(|d| d.check.clone())
            .collect();
        ids.dedup();
        ids
    };
    let mut out = String::new();
    match format {
        ToolsFormat::Json => {
            let value: BTreeMap<&String, serde_json::Value> = map
                .iter()
                .map(|(id, def)| {
                    (
                        id,
                        serde_json::json!({
                            "tool": def,
                            "used-by": used_by(id),
                        }),
                    )
                })
                .collect();
            out = serde_json::to_string_pretty(&value).map_err(internal)?;
        }
        ToolsFormat::Md => {
            out.push_str(INTEGRATIONS_HEADER);
            out.push_str("\n## Tools\n\n");
            out.push_str(
                "Check tools are provisioned through mise at the version below, unless the \
                 repository's own mise configuration at its root (`mise.toml`, \
                 `.tool-versions` or any other file mise reads there; see \
                 [configuration](configuration.md#rules)) pins the same tool. Toolchains \
                 come from their native installer, driven by the repository's pin files. \
                 Fallback toolchains \
                 run through mise at the version the repository pins for the scope (its mise \
                 configuration, `packageManager` field or `.bun-version`; see \
                 [configuration](configuration.md#package-manager-versions)), and otherwise \
                 at the version below.\n\n",
            );
            out.push_str("| Tool | Kind | Source | Version | Used by |\n|---|---|---|---|---|\n");
            for (id, def) in map.iter() {
                let (kind, source, version) = match def.kind {
                    ToolKind::Toolchain => (
                        "toolchain",
                        "native installer".to_owned(),
                        def.floats.as_ref().map_or_else(
                            || "repository pin".to_owned(),
                            |channel| format!("floats with {channel}"),
                        ),
                    ),
                    ToolKind::Fallback => (
                        "fallback toolchain",
                        format!("`{}`", def.mise.clone().unwrap_or_default()),
                        format!(
                            "{}, unless the repository pins it",
                            def.pin.clone().unwrap_or_default()
                        ),
                    ),
                    ToolKind::Check => (
                        "check",
                        format!("`{}`", def.mise.clone().unwrap_or_default()),
                        def.pin.clone().unwrap_or_default(),
                    ),
                };
                let _ = writeln!(
                    out,
                    "| [{id}]({}) | {kind} | {source} | {version} | {} |",
                    def.url,
                    used_by(id)
                        .iter()
                        .map(|c| format!("`{c}`"))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            render_checks_md(&defs, &mut out);
        }
        ToolsFormat::Human => {
            for (id, def) in map.iter() {
                let version = match (&def.pin, &def.floats) {
                    (Some(pin), _) => pin.clone(),
                    (None, Some(channel)) => format!("({channel})"),
                    (None, None) => "(repository pin)".to_owned(),
                };
                let _ = writeln!(
                    out,
                    "{id:<20} {version:<18} {}  [{}]",
                    def.description,
                    used_by(id).join(", ")
                );
            }
        }
    }
    Ok(out)
}

fn write_new(path: &Utf8Path, text: &str, force: bool) -> Result<(), Failure> {
    if path.exists() && !force {
        return Err(Failure::Usage(format!(
            "{path} already exists; pass --force to overwrite it"
        )));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(internal)?;
    }
    std::fs::write(path, text).map_err(|e| internal(format!("cannot write {path}: {e}")))
}

fn init(root: &Utf8Path, workflow: bool, force: bool) -> Result<u8, Failure> {
    let tracked = git::tracked_files(root).map_err(internal)?;
    // A tracked root `Cargo.toml` may exclude trees from its workspace; those
    // are fixtures as far as the proposed file is concerned.
    let excluded = if tracked.iter().any(|p| p == "Cargo.toml") {
        let manifest = root.join("Cargo.toml");
        let text = std::fs::read_to_string(&manifest)
            .map_err(|e| internal(format!("cannot read {manifest}: {e}")))?;
        init::cargo_workspace_excludes(&text)
    } else {
        Vec::new()
    };
    // No configuration exists yet, so there are no `[[go.scope]]` paths, and
    // Go's skip names apply from the root. Fixture trees are found first and
    // then left out, exactly as the `ignore-paths` written for them will
    // leave them out at run time.
    let everything = detect(tracked.iter().map(Utf8PathBuf::as_path), &[], &[]);
    let fixtures = fixture_paths(&everything, &excluded);
    let ignored: Vec<Utf8PathBuf> = fixtures.iter().cloned().collect();
    let detected = detect(tracked.iter().map(Utf8PathBuf::as_path), &ignored, &[]);
    // Each JS unit's `package.json` is tracked (detection found it there), so
    // a read failure is an error, not a missing fallback.
    let mut package_json = BTreeMap::new();
    for unit in init::js_units(&detected) {
        let manifest = root.join(&unit).join("package.json");
        let text = std::fs::read_to_string(&manifest)
            .map_err(|e| internal(format!("cannot read {manifest}: {e}")))?;
        package_json.insert(unit, text);
    }
    let units: Vec<Utf8PathBuf> = package_json.keys().cloned().collect();
    let js = init::JsChoice {
        test: init::choose_js_test(&units, &package_json),
        ..init::choose_js_package_manager(
            tracked.iter().map(Utf8PathBuf::as_path),
            &units,
            &package_json,
        )
    };
    let text = init::config_for(&detected, &fixtures, &js);
    // The file written must be one this build accepts.
    Config::parse(&text).map_err(internal)?;
    let config_path = root.join(config::FILE_NAME);
    let workflow_path = root.join(init::WORKFLOW_PATH);
    if workflow && workflow_path.exists() && !force {
        return Err(Failure::Usage(format!(
            "{workflow_path} already exists; pass --force to overwrite it"
        )));
    }
    // Before anything is written, so a refusal leaves nothing behind.
    let workflow = if workflow {
        let branch = git::default_branch(root)
            .map_err(internal)?
            .ok_or_else(|| {
                Failure::Usage(
                    "cannot tell which branch is the default one, which the workflow names; run \
                 `git remote set-head origin --auto`, or check that branch out"
                        .to_owned(),
                )
            })?;
        let text = init::workflow(&branch.name).map_err(Failure::Usage)?;
        Some((branch, text))
    } else {
        None
    };
    write_new(&config_path, &text, force)?;
    let mut message = format!("wrote {config_path}");
    if let Some((_, text)) = &workflow {
        write_new(&workflow_path, text, force)?;
        let _ = write!(message, "\nwrote {workflow_path}");
    }
    let found: Vec<String> = detected.roots.keys().map(ToString::to_string).collect();
    let _ = write!(
        message,
        "\ndetected: {}\nnext: review the file, then run `vibe-check plan`",
        if found.is_empty() {
            "no language ecosystem (repository-wide checks only)".to_owned()
        } else {
            found.join(", ")
        }
    );
    if !ignored.is_empty() {
        let _ = write!(
            message,
            "\nignored as test fixtures (listed in `ignore-paths`): {}",
            ignored
                .iter()
                .map(|p| p.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    for note in js.notes.iter().chain(&js.test.note) {
        let _ = write!(message, "\nnote: {note}");
    }
    if let Some((branch, _)) = workflow.filter(|(branch, _)| !branch.recorded) {
        let _ = write!(
            message,
            "\nnote: the workflow takes `{}` to be the default branch, because `origin/HEAD` is \
             not set; correct it in both places if it is another",
            branch.name
        );
    }
    print(&message);
    Ok(exit::EXIT_OK)
}

/// Execute a parsed command line.
///
/// # Errors
/// [`Failure::Usage`] for a rejected command line or configuration (exit 2),
/// [`Failure::Internal`] when vibe-check itself failed (exit 1).
pub async fn run(cli: Cli) -> Result<u8, Failure> {
    panic::panic_if_requested();
    let env = env_snapshot();
    refuse_pull_request_target(&env)?;
    let (repo, command) = (cli.repo, cli.command);

    match command {
        Command::Schema => {
            print(&Config::json_schema());
            Ok(exit::EXIT_OK)
        }
        Command::Tools { format } => {
            print(&render_tools(format)?);
            Ok(exit::EXIT_OK)
        }
        Command::CommitMsg { file, tools } => {
            let root = repo_root(repo.repo.as_deref())?;
            commit_msg(&root, &file, tools, &env).await
        }
        Command::Init { workflow, force } => {
            let root = repo_root(repo.repo.as_deref())?;
            init(&root, workflow, force)
        }
        Command::Plan {
            check,
            base,
            format,
        } => {
            let root = repo_root(repo.repo.as_deref())?;
            let prepared = tokio::task::spawn_blocking(move || prepare_for(root, base, check, env))
                .await
                .map_err(internal)??;
            print(&match format {
                PlanFormat::Human => {
                    let mut text = report::plan_human(&prepared.planned);
                    for notice in &prepared.notices {
                        let _ = writeln!(text, "note: {notice}");
                    }
                    for w in &prepared.weakenings {
                        let _ = writeln!(text, "weakened: [{}] {}", w.kind, w.detail);
                    }
                    text
                }
                PlanFormat::Json => report::plan_json(&prepared.planned),
                PlanFormat::GithubMatrix => report::plan_github_matrix(&prepared.planned),
            });
            Ok(exit::EXIT_OK)
        }
        Command::Ci(CiCommand::CacheSpec { cache_dir }) => {
            let root = repo_root(repo.repo.as_deref())?;
            let env2 = env.clone();
            let prepared =
                tokio::task::spawn_blocking(move || prepare_for(root, None, Vec::new(), env2))
                    .await
                    .map_err(internal)??;
            let results_dir = cache_dir.or_else(|| store::default_dir(&|k| env.get(k).cloned()));
            let os = env
                .get("RUNNER_OS")
                .cloned()
                .unwrap_or_else(|| std::env::consts::OS.to_owned());
            let spec = cache_spec::spec(&SpecRequest {
                root: &prepared.root,
                config: &prepared.config,
                tracked: &prepared.tracked,
                head: prepared.head.as_ref().map(|h| h.sha.as_str()),
                results_dir: results_dir.as_deref(),
                os: &os,
                env: &env,
            });
            print(&serde_json::to_string_pretty(&spec).map_err(internal)?);
            Ok(exit::EXIT_OK)
        }
        Command::Run(args) => {
            let root = repo_root(repo.repo.as_deref())?;
            run_checks(root, args, env).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pull_request_target_is_refused_and_everything_else_allowed() {
        let env = |v: &str| BTreeMap::from([("GITHUB_EVENT_NAME".to_owned(), v.to_owned())]);
        assert!(matches!(
            refuse_pull_request_target(&env("pull_request_target")),
            Err(Failure::Usage(m)) if m.contains("no option")
        ));
        for event in ["pull_request", "push", "merge_group", ""] {
            assert!(refuse_pull_request_target(&env(event)).is_ok());
        }
        assert!(refuse_pull_request_target(&BTreeMap::new()).is_ok());
    }

    #[test]
    fn a_waived_error_counts_as_errored_and_a_waived_failure_does_not() {
        use vibe_check_core::result::{CheckResult, Outcome, Report};
        let waived = |under: Option<Outcome>| {
            let mut r = CheckResult::new("c", "c", Outcome::Waived, "waived");
            r.waived_outcome = under;
            r
        };
        let with = |result: CheckResult| {
            let mut report = Report::default();
            report
                .results
                .push(CheckResult::new("p", "p", Outcome::Pass, "ok"));
            report.results.push(result);
            step_outputs(&report)
        };
        assert_eq!(
            with(waived(Some(Outcome::Error))),
            "errored=1\nexecuted=1\n"
        );
        assert_eq!(with(waived(None)), "errored=1\nexecuted=1\n");
        assert_eq!(with(waived(Some(Outcome::Fail))), "errored=0\nexecuted=1\n");
    }

    #[test]
    fn every_run_gets_a_fresh_stop_commands_token() {
        let (a, b) = (stop_commands_token(), stop_commands_token());
        assert_ne!(a, b);
        assert_eq!(a.len(), "vibe-check-".len() + 32, "{a}");
        assert!(
            a.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'),
            "{a}"
        );
    }

    #[test]
    fn docs_integrations_md_is_generated_from_the_tool_map_and_catalogue() {
        let committed = include_str!("../../../docs/integrations.md");
        let mut generated = render_tools(ToolsFormat::Md).unwrap();
        if !generated.ends_with('\n') {
            generated.push('\n');
        }
        assert!(
            committed == generated,
            "docs/integrations.md is stale: run \
             `cargo run -q -p vibe-check-cli --bin vibe-check -- tools --format md > docs/integrations.md`"
        );
    }

    #[test]
    fn the_tool_inventory_lists_every_tool_with_its_users() {
        let md = render_tools(ToolsFormat::Md).unwrap();
        assert!(md.contains("| [cargo-deny](https://github.com/EmbarkStudios/cargo-deny) | check | `aqua:EmbarkStudios/cargo-deny` | 0.22.3 | `rust.advisories`, `rust.deny` |"), "{md}");
        let map = ToolMap::builtin().unwrap();
        let tool_rows = md.lines().filter(|l| l.starts_with("| [")).count();
        assert_eq!(tool_rows, map.iter().count());
        assert!(md.contains(
            "| `rust.test` | rust | tests with cargo-nextest, then doctests; tests with cargo test \
             | `cargo`, `cargo-nextest` | `rust-tests` |  |"
        ));
        assert!(md.contains("| `rust.advisories` |") && md.contains("| `cargo-deny` | yes |"));
        assert!(
            serde_json::from_str::<serde_json::Value>(&render_tools(ToolsFormat::Json).unwrap())
                .is_ok()
        );
    }
}
