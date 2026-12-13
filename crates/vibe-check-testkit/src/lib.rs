//! Test doubles and fixture builders.
//!
//! - [`TestRepo`] materializes a real git repository from plain files, with
//!   **reproducible commit hashes and dates**, and copies in the fixture
//!   repositories under `fixtures/` (`js`, `python`, `go`, `mixed`): real
//!   projects that pass their pinned tools, each with its `vibe-check.toml`.
//! - [`FakeExec`] returns canned tool output and records the plans it was
//!   given, so engine logic is testable without the tools installed.
//! - [`ToolStubs`] puts stub executables on a private `PATH`, so the binary
//!   can be run end to end against a fixture repository without network or
//!   real tools.

// Unlike the other crates, the ban on `unwrap`/`expect`/`panic` is lifted for
// this crate's *library* code. Everything here is test scaffolding used only
// as a dev-dependency: a fixture that cannot build its repository means the
// test environment is broken, and failing loudly is the useful behaviour.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

pub mod exec;
pub mod repo;
pub mod stub;

pub use exec::FakeExec;
pub use repo::TestRepo;
pub use stub::ToolStubs;
