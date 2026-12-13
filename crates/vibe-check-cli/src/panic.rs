//! Turning a panic into exit 1.
//!
//! A panic that escapes `main` exits `101`, a code the contract in
//! [`crate::exit`] does not describe. Inside [`run_guarded`] a panic is caught
//! and reported, and the process exits [`EXIT_BLOCKING`]: nothing was checked,
//! so nothing passed.

use std::io::Write;
use std::sync::OnceLock;

use vibe_check_runner::guard::caught;

use crate::Cli;
use crate::exit::{EXIT_BLOCKING, EXIT_USAGE};

/// Setting this (in a debug build) makes [`crate::run`] panic, so the guard
/// can be tested end to end.
pub const PANIC_HATCH: &str = "VIBE_CHECK_PANIC";

static FIRST_PANIC: OnceLock<String> = OnceLock::new();

/// Install the only panic hook this process uses: it records where the first
/// panic happened and renders `color_eyre`'s report through a write that may
/// fail without aborting.
pub fn install(hook: color_eyre::config::PanicHook) {
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map_or_else(|| "an unknown location".to_owned(), ToString::to_string);
        let payload = info
            .payload_as_str()
            .unwrap_or("a panic with a non-string payload");
        let _ = FIRST_PANIC.set(format!("{payload} at {location}"));
        let _ = writeln!(std::io::stderr(), "{}", hook.panic_report(info));
    }));
}

/// Run a command, mapping every outcome to the exit-code table.
pub async fn run_guarded(cli: Cli) -> u8 {
    match caught(crate::run(cli)).await {
        Ok(Ok(code)) => code,
        Ok(Err(crate::Failure::Usage(message))) => {
            let _ = writeln!(std::io::stderr(), "error: {message}");
            EXIT_USAGE
        }
        Ok(Err(crate::Failure::Internal(report))) => {
            let _ = writeln!(std::io::stderr(), "error: {report:?}");
            EXIT_BLOCKING
        }
        Err(_) => {
            let detail = FIRST_PANIC
                .get()
                .cloned()
                .unwrap_or_else(|| "a panic whose location was not recorded".to_owned());
            let _ = writeln!(
                std::io::stderr(),
                "vibe-check panicked: {detail}; nothing was checked, so this run blocks"
            );
            EXIT_BLOCKING
        }
    }
}

/// Panic if [`PANIC_HATCH`] is set, in debug builds only.
pub(crate) fn panic_if_requested() {
    #[cfg(debug_assertions)]
    #[allow(clippy::panic, reason = "the test hatch for the panic guard")]
    {
        if std::env::var_os(PANIC_HATCH).is_some() {
            panic!("deliberate panic requested by {PANIC_HATCH}");
        }
    }
}
