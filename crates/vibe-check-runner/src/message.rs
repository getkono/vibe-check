//! `repo.commits` on one commit message, for a `commit-msg` hook.
//!
//! In that hook the commit does not exist yet: git passes the file holding its
//! message. So the message is read as git will record it (comments and what is
//! below the scissors line removed) and given to convco on standard input, in
//! the repository, where convco finds its `.convco`.
//!
//! The answer is the one `repo.commits` will give for the commit, so the two
//! exemptions that check makes are made here too. convco skips merge commits,
//! and a merge in progress is about to make one. Git's own revert template is
//! exempt ([`catalogue::GIT_REVERT_PATTERN`]), which is decided here because
//! convco applies `--ignore-message-pattern` to commits and not to a message on
//! its standard input. Waivers are not applied: they are judged by the date of
//! a commit that does not exist.
//!
//! As everywhere, a check that could not run is an error and never a pass.

use std::time::Duration;

use camino::Utf8Path;
use vibe_check_core::catalogue::{self, Arg};
use vibe_check_core::config::{Config, EnvConfig};

use crate::engine::{MiseEnvs, tail};
use crate::exec::{Exec, ExecError, passed_env};
use crate::git;
use crate::parse;
use crate::tools::{Provisioner, provisioning_failure};

/// The check this module runs.
const CHECK: &str = "repo.commits";

/// What `repo.commits` says of a message.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Verdict {
    /// It follows the convention.
    Pass,
    /// It is not held to the convention, and why.
    Exempt(String),
    /// It does not follow the convention, and how.
    Fail(String),
}

/// Judge `message`, the contents of the file git passes a `commit-msg` hook.
///
/// # Errors
/// Where it could not be judged: git or convco could not run.
pub async fn check(
    root: &Utf8Path,
    config: &Config,
    message: &[u8],
    provisioner: &Provisioner,
    exec: &dyn Exec,
) -> Result<Verdict, String> {
    let defs = catalogue::build(config);
    let Some(def) = defs.iter().find(|d| d.check == CHECK) else {
        return Ok(Verdict::Exempt(format!("`{CHECK}` is off")));
    };
    if git::merging(root).map_err(|e| e.to_string())? {
        return Ok(Verdict::Exempt(
            "a merge is in progress, and merge commits are not checked".to_owned(),
        ));
    }
    let message = git::strip_message(root, message).map_err(|e| e.to_string())?;
    let Ok(text) = std::str::from_utf8(&message) else {
        return Ok(Verdict::Fail("the message is not UTF-8".to_owned()));
    };
    if text.trim().is_empty() {
        return Ok(Verdict::Fail("the message is empty".to_owned()));
    }
    if catalogue::is_git_revert(text) {
        return Ok(Verdict::Exempt(
            "the message is git's revert template".to_owned(),
        ));
    }

    let step = def.steps.first().ok_or("the check has no steps")?;
    let mut args: Vec<String> = step
        .args
        .iter()
        .filter_map(|arg| match arg {
            Arg::Lit(arg) => Some(arg.clone()),
            _ => None,
        })
        .collect();
    args.push("--from-stdin".to_owned());
    let (scope, tool) = (def.scope.as_path(), step.tool.as_deref());
    if let Some(e) = provisioner.pin_error(scope, tool) {
        return Err(e.to_owned());
    }
    let command = provisioner.command(scope, tool, &step.program, &args);
    let mut plan = provisioner.plan(root, scope, tool, command, scope)?;
    let via_mise = provisioner.via_mise(scope, tool);
    let pass = config.env.as_ref().map(EnvConfig::names);
    let passed = passed_env(std::env::vars(), &pass.unwrap_or_default());
    MiseEnvs::new(passed.clone())
        .apply(
            (provisioner, exec),
            (root, root, scope),
            via_mise,
            &mut plan,
        )
        .await?;
    for (name, value) in passed {
        plan.env.entry(name).or_insert(value);
    }
    // Long enough for mise to install convco the first time.
    plan.timeout = Duration::from_secs(600);
    plan.stdin = Some(message);

    let output = exec.run(&plan).await.map_err(|e| match (&e, tool) {
        (ExecError::NotFound { .. }, Some(tool)) => {
            format!("{e}; {}", provisioner.install_hint(tool))
        }
        _ => e.to_string(),
    })?;
    if output.timed_out {
        return Err(format!("`{}` timed out", step.display()));
    }
    if output.succeeded() {
        return Ok(Verdict::Pass);
    }
    let findings = parse::findings(
        def.output,
        CHECK,
        root,
        scope,
        &output.stdout,
        &output.stderr,
    );
    if !findings.is_empty() {
        let messages: Vec<String> = findings.into_iter().map(|f| f.message).collect();
        return Ok(Verdict::Fail(messages.join("\n")));
    }
    // It names no problem with the message, so what failed is convco.
    let why =
        provisioning_failure(&output.stderr, via_mise).unwrap_or_else(|| tail(&output, def.output));
    Err(format!("`{}` could not run: {why}", step.program))
}
