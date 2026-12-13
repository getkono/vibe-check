//! Process exit codes. A public interface: scripts and CI branch on them.
//!
//! ```text
//!   0  ok         every check passed, or was cached, waived, skipped, or
//!                 pre-existing
//!   1  blocking   a check failed or could not run, or vibe-check itself
//!                 failed (including a panic)
//!   2  usage      the command line or the configuration was rejected
//! ```
//!
//! "Could not run" is `1`, never `0`: a missing tool, an unreadable
//! repository and a crash all block, because a check that did not run has
//! not passed. `2` is also what clap exits with on a bad command line.
//!
//! A panic before the guard in [`crate::panic`] is entered (while installing
//! hooks or parsing arguments) still exits `101`, which a caller should read
//! like a signal: vibe-check came apart before it started.

// Under `panic = "abort"` no handler runs and a crash exits 101 with nothing
// said; refuse to build that way.
#[cfg(panic = "abort")]
compile_error!("vibe-check must be built with unwinding panics, or a crash exits 101 instead of 1");

pub use vibe_check_core::result::{EXIT_BLOCKING, EXIT_OK, EXIT_USAGE};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_documented_mapping_holds() {
        assert_eq!((EXIT_OK, EXIT_BLOCKING, EXIT_USAGE), (0, 1, 2));
    }
}
