//! A fake [`Exec`]: canned output per program, and a record of every plan.

use std::collections::BTreeMap;
use std::sync::Mutex;

use async_trait::async_trait;
use vibe_check_runner::exec::{Exec, ExecError, ProcessOutput, ProcessPlan, SystemExec};

/// Returns canned output keyed by the full command line (program and
/// arguments joined by spaces), falling back to the program name.
#[derive(Debug, Default)]
pub struct FakeExec {
    responses: BTreeMap<String, ProcessOutput>,
    calls: Mutex<Vec<ProcessPlan>>,
}

impl FakeExec {
    /// No responses: every program is "not found".
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Answer `command` (a program, or a full command line) with `output`.
    #[must_use]
    pub fn with_output(mut self, command: &str, output: ProcessOutput) -> Self {
        self.responses.insert(command.to_owned(), output);
        self
    }

    /// Answer `command` with exit 0 and `stdout`.
    #[must_use]
    pub fn with_success(self, command: &str, stdout: impl Into<Vec<u8>>) -> Self {
        self.with_output(
            command,
            ProcessOutput {
                exit_code: Some(0),
                stdout: stdout.into(),
                ..ProcessOutput::default()
            },
        )
    }

    /// Answer `command` with `code` and `stdout`.
    #[must_use]
    pub fn with_exit(self, command: &str, code: i32, stdout: impl Into<Vec<u8>>) -> Self {
        self.with_output(
            command,
            ProcessOutput {
                exit_code: Some(code),
                stdout: stdout.into(),
                ..ProcessOutput::default()
            },
        )
    }

    /// Every plan run so far.
    #[must_use]
    pub fn calls(&self) -> Vec<ProcessPlan> {
        self.calls.lock().expect("call log lock").clone()
    }
}

#[async_trait]
impl Exec for FakeExec {
    async fn run(&self, plan: &ProcessPlan) -> Result<ProcessOutput, ExecError> {
        self.calls.lock().expect("call log lock").push(plan.clone());
        self.responses
            .get(&plan.display())
            .or_else(|| self.responses.get(&plan.program))
            .cloned()
            .ok_or_else(|| ExecError::NotFound {
                program: plan.program.clone(),
                detail: "no canned output registered for this program".into(),
            })
    }
}

/// The real [`SystemExec`], with `PATH` replaced: runs [`crate::ToolStubs`]
/// in-process, where the test's own environment cannot be changed safely.
#[derive(Debug)]
pub struct PathExec {
    path: String,
}

impl PathExec {
    /// Run every plan with `PATH` set to `path`.
    #[must_use]
    pub fn new(path: impl Into<String>) -> Self {
        Self { path: path.into() }
    }
}

#[async_trait]
impl Exec for PathExec {
    async fn run(&self, plan: &ProcessPlan) -> Result<ProcessOutput, ExecError> {
        let mut plan = plan.clone();
        plan.env.insert("PATH".to_owned(), self.path.clone());
        SystemExec.run(&plan).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use camino::Utf8PathBuf;

    fn plan(program: &str, args: &[&str]) -> ProcessPlan {
        ProcessPlan::new(
            program,
            args.iter().map(|a| (*a).to_owned()).collect(),
            Utf8PathBuf::from("."),
        )
    }

    #[tokio::test]
    async fn a_full_command_line_wins_over_the_program() {
        let exec = FakeExec::new()
            .with_success("cargo", b"any".to_vec())
            .with_exit("cargo fmt --check", 1, b"diff".to_vec());
        assert_eq!(
            exec.run(&plan("cargo", &["fmt", "--check"]))
                .await
                .unwrap()
                .exit_code,
            Some(1)
        );
        assert!(
            exec.run(&plan("cargo", &["test"]))
                .await
                .unwrap()
                .succeeded()
        );
        assert_eq!(exec.calls().len(), 2);
    }

    #[tokio::test]
    async fn an_unregistered_program_is_not_found_rather_than_a_success() {
        let err = FakeExec::new().run(&plan("miri", &[])).await.unwrap_err();
        assert!(matches!(err, ExecError::NotFound { .. }));
    }
}
