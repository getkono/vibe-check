//! The pure core of vibe-check.
//!
//! vibe-check detects the ecosystems in a repository, runs the best tool for
//! each configured check, and reports one result. This crate holds everything
//! that is a function of values rather than of the machine:
//!
//! - [`config`]: `vibe-check.toml`, strict and schema-described;
//! - [`ecosystem`]: detection from the tracked file list;
//! - [`catalogue`]: every check as data;
//! - [`plan`]: what runs, and why;
//! - [`trigger`]: which of it a local change is worth running;
//! - [`result`]: outcomes, findings, and the exit-code contract;
//! - [`waiver`]: config and trailer waivers, judged against the head commit's
//!   date;
//! - [`weaken`]: configuration changes that loosen checking;
//! - [`cache`]: the result cache key;
//! - [`report`]: human, JSON and GitHub rendering;
//! - [`init`]: the configuration `vibe-check init` writes.
//!
//! Fail-closed is the invariant: a check that could not run is an error, and
//! an error blocks.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod cache;
pub mod catalogue;
pub mod config;
pub mod ecosystem;
pub mod init;
pub mod plan;
pub mod report;
pub mod result;
pub mod trigger;
pub mod waiver;
pub mod weaken;
