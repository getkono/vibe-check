//! Catching a panic inside a future.
//!
//! A panic is a non-result, and a non-result must never read as a pass. The
//! scheduler wraps every check in [`caught`] so one panicking check becomes an
//! error result instead of taking the run down; the binaries wrap the whole
//! command the same way.

use std::future::{Future, poll_fn};
use std::panic::AssertUnwindSafe;
use std::task::Poll;

/// The future panicked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Panicked;

/// Poll `future` to completion, turning a panic in any poll into
/// [`Panicked`].
///
/// # Errors
/// [`Panicked`] when the future panicked.
pub async fn caught<F: Future>(future: F) -> Result<F::Output, Panicked> {
    let mut future = Box::pin(future);
    poll_fn(move |cx| {
        match std::panic::catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(value)) => Poll::Ready(Ok(value)),
            Err(_) => Poll::Ready(Err(Panicked)),
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_value_passes_through() {
        assert_eq!(caught(async { 7 }).await, Ok(7));
    }

    #[tokio::test]
    async fn a_panic_after_an_await_is_caught() {
        let outcome: Result<(), Panicked> = caught(async {
            tokio::task::yield_now().await;
            panic!("boom");
        })
        .await;
        assert_eq!(outcome, Err(Panicked));
    }
}
