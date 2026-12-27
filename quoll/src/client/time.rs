//! The timers and the clocks of the client: tokio's and std's natively, the browser's on wasm32, where tokio's timers
//! and std's clocks panic. Every wait and every reading of a clock in the client goes through this module.

use std::time::{Duration, SystemTime};

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use tokio::time::{Instant, sleep, sleep_until, timeout_at};

// wasmtimer keeps the browser's handles in a thread local: its timers are `Send`, as tokio's are.
#[cfg(target_arch = "wasm32")]
pub(crate) use wasmtimer::{
    std::Instant,
    tokio::{sleep, sleep_until, timeout_at},
};

/// Now, by the system's clock.
pub(crate) fn system_now() -> SystemTime {
    #[cfg(not(target_arch = "wasm32"))]
    return SystemTime::now();

    #[cfg(target_arch = "wasm32")]
    return browser::system_now();
}

/// The deadline of a request as reqwest takes it, `duration` itself natively. In a browser, reqwest arms its abort
/// with `setTimeout`, whose delay is an `i32` of milliseconds, and panics past it: a longer deadline, of more than 24
/// days, is that one.
pub(crate) fn request_deadline(duration: Duration) -> Duration {
    #[cfg(not(target_arch = "wasm32"))]
    return duration;

    #[cfg(target_arch = "wasm32")]
    return duration.min(Duration::from_millis(i32::MAX.unsigned_abs().into()));
}

/// The browser's clock.
#[cfg(target_arch = "wasm32")]
mod browser {
    use std::time::{SystemTime, UNIX_EPOCH};

    /// Now, by the browser's clock, as std's `SystemTime`, which the client compares with the `Date` of an answer.
    pub(super) fn system_now() -> SystemTime {
        let since = wasmtimer::std::SystemTime::now()
            .duration_since(wasmtimer::std::UNIX_EPOCH)
            .unwrap_or_default();

        UNIX_EPOCH + since
    }
}
