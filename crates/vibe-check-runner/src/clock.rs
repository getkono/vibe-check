//! The one place a wall clock is read.
//!
//! Durations are display only: they are printed and carried in the report,
//! and no decision reads them. Decisions that depend on time read the head
//! commit's committer date (`vibe_check_core::waiver::DecisionTime`).

/// Measures elapsed wall time, for display.
#[derive(Clone, Copy, Debug)]
#[allow(
    clippy::disallowed_types,
    reason = "the sanctioned clock: durations are display-only and no decision reads them"
)]
pub struct Stopwatch(std::time::Instant);

impl Stopwatch {
    /// Start measuring.
    #[must_use]
    #[allow(
        clippy::disallowed_methods,
        clippy::disallowed_types,
        reason = "the sanctioned clock: durations are display-only"
    )]
    pub fn start() -> Self {
        Self(std::time::Instant::now())
    }

    /// Milliseconds since [`start`](Self::start).
    #[must_use]
    pub fn elapsed_ms(self) -> u64 {
        u64::try_from(self.0.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}
