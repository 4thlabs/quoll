//! The timers and the clocks of the client: tokio's and std's natively, the browser's on wasm32, where tokio's timers
//! and std's clocks panic. Every wait and every reading of a clock in the client goes through this module.

use std::time::{Duration, SystemTime};

#[cfg(not(browser))]
pub(crate) use tokio::time::Instant;
#[cfg(all(not(browser), not(feature = "in-process")))]
pub(crate) use tokio::time::{sleep, sleep_until, timeout_at};

#[cfg(all(not(browser), feature = "in-process"))]
pub(crate) use anywhere::{sleep, sleep_until, timeout_at};

#[cfg(browser)]
pub(crate) use browser::{Instant, sleep, sleep_until, timeout_at};

/// The longest wait a deadline is set for, about 30 years, as tokio's own timers cap theirs: an `Instant` farther on
/// may not exist, and `Duration::MAX` is a wait that never ends.
const FARTHEST: Duration = Duration::from_secs(86_400 * 365 * 30);

/// The instant `wait` from now, or the farthest one a deadline is set for.
pub(crate) fn after(wait: Duration) -> Instant {
    Instant::now() + wait.min(FARTHEST)
}

/// Now, by the system's clock.
pub(crate) fn system_now() -> SystemTime {
    #[cfg(not(browser))]
    return SystemTime::now();

    #[cfg(browser)]
    return browser::system_now();
}

/// The deadline of a request as reqwest takes it, `duration` itself natively. In a browser, reqwest arms its abort
/// with `setTimeout`, whose delay is an `i32` of milliseconds, and panics past it: a longer deadline, of more than 24
/// days, is that one.
pub(crate) fn request_deadline(duration: Duration) -> Duration {
    #[cfg(not(browser))]
    return duration;

    #[cfg(browser)]
    return duration.min(browser::LONGEST);
}

/// Tokio's timers, on a thread with no tokio runtime too.
///
/// A call to a server in the process may be awaited on any executor, as a desktop app's, where a timer of tokio's
/// panics as it is made. There, it is made on a runtime of quoll's own, which only keeps time. The server's runtime
/// would not do: it ends with the stop, and a timer polled past the end of its runtime panics.
#[cfg(all(not(browser), feature = "in-process"))]
mod anywhere {
    use std::sync::OnceLock;
    use std::time::Duration;

    use tokio::runtime::{Builder, EnterGuard, Handle, Runtime};
    use tokio::time::{Instant, Sleep, Timeout};

    /// The runtime that keeps the time of the threads that have none, on one thread, started by the first timer made
    /// there.
    static CLOCK: OnceLock<Runtime> = OnceLock::new();

    /// [`CLOCK`], started unless it is already. It panics when the system gives no thread, as `std::thread::spawn`
    /// does, and the next timer tries again.
    fn clock() -> &'static Runtime {
        if let Some(clock) = CLOCK.get() {
            return clock;
        }

        let started = Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("quoll-clock")
            .enable_time()
            .build()
            .unwrap_or_else(|error| panic!("the thread `quoll-clock` cannot start: {error}"));

        CLOCK.get_or_init(|| started)
    }

    /// The context a timer is made in: the caller's own runtime, whose clock a test may pause, or else [`clock`].
    fn entered() -> Option<EnterGuard<'static>> {
        if Handle::try_current().is_ok() {
            return None;
        }

        Some(clock().enter())
    }

    pub(crate) fn sleep(wait: Duration) -> Sleep {
        let _entered = entered();

        tokio::time::sleep(wait)
    }

    pub(crate) fn sleep_until(at: Instant) -> Sleep {
        let _entered = entered();

        tokio::time::sleep_until(at)
    }

    pub(crate) fn timeout_at<F: IntoFuture>(at: Instant, future: F) -> Timeout<F::IntoFuture> {
        let _entered = entered();

        tokio::time::timeout_at(at, future)
    }
}

/// The browser's timers, wasmtimer's, and its clock.
///
/// wasmtimer adds a wait to now with no check, and arms `setTimeout` with no delay at all past an `i32` of
/// milliseconds, 24 days, so that a longer wait would fire again and again. Its waits are given here as tokio's are:
/// capped at [`FARTHEST`], and slept in steps of [`LONGEST`](browser::LONGEST) at most. Its timers are `Send`: it keeps
/// the browser's handles in a thread local.
#[cfg(browser)]
mod browser {
    use std::future::Future;
    use std::pin::pin;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use futures_util::future::{Either, select};

    pub(crate) use wasmtimer::std::Instant;

    /// The longest delay of `setTimeout`, an `i32` of milliseconds.
    pub(super) const LONGEST: Duration = Duration::from_millis(i32::MAX as u64);

    /// A deadline that passed before the future ended.
    #[derive(Debug)]
    pub(crate) struct Elapsed;

    pub(crate) async fn sleep(wait: Duration) {
        sleep_until(super::after(wait)).await;
    }

    pub(crate) async fn sleep_until(at: Instant) {
        loop {
            let now = Instant::now();

            if now >= at {
                return;
            }

            wasmtimer::tokio::sleep((at - now).min(LONGEST)).await;
        }
    }

    /// The output of `future`, unless `at` passes first, as tokio's `timeout_at`, which polls the future first.
    pub(crate) async fn timeout_at<F: Future>(
        at: Instant,
        future: F,
    ) -> Result<F::Output, Elapsed> {
        let future = pin!(future);
        let passed = pin!(sleep_until(at));

        match select(future, passed).await {
            Either::Left((output, _)) => Ok(output),
            Either::Right(_) => Err(Elapsed),
        }
    }

    /// Now, by the browser's clock, as std's `SystemTime`, which the client compares with the `Date` of an answer.
    pub(super) fn system_now() -> SystemTime {
        let since = wasmtimer::std::SystemTime::now()
            .duration_since(wasmtimer::std::UNIX_EPOCH)
            .unwrap_or_default();

        UNIX_EPOCH + since
    }
}
