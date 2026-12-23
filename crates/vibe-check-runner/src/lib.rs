//! The side-effecting half of vibe-check.
//!
//! [`vibe_check_core`] decides what should run; this crate runs it:
//!
//! - [`exec`]: processes, with an environment allowlist, a timeout and
//!   bounded output capture;
//! - [`git`]: merge base, change set, blobs at a revision, the head commit,
//!   tracked files and throwaway worktrees, over `karet-vcs`;
//! - [`tools`]: the embedded tool map and mise provisioning;
//! - [`parse`]: tool output to findings;
//! - [`cargo_workspace`]: which Cargo workspace members declare a
//!   `rust-version`, from their manifests;
//! - [`store`]: the on-disk result cache;
//! - [`prepare`]: everything decided before a check runs;
//! - [`engine`]: the scheduler and the per-check decision sequence;
//! - [`message`]: `repo.commits` on one commit message, for a hook;
//! - [`cache_spec`]: cache paths and keys for CI.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod cache_spec;
pub mod cargo_workspace;
pub mod clock;
pub mod engine;
pub mod exec;
pub mod git;
pub mod guard;
pub mod message;
pub mod parse;
pub mod prepare;
mod project;
pub mod store;
pub mod tools;
