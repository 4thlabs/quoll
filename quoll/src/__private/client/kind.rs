//! The kind of a failure of reqwest or of a middleware chain, which the client's errors, `retry` and `trace` read.
//!
//! It reads reqwest's own predicates, and nothing of the crates under reqwest: a middleware's error is `Middleware`,
//! unless it passes on a reqwest error or a chain's, whichever client it came from, or is quoll's `HeadTimedOut`; a
//! reqwest error is of the kind its predicates say, `Closed` for any other.

use std::error::Error as StdError;

use crate::ErrorKind;
use crate::client::HeadTimedOut;

/// The kind of `error`, a failure of the chain: a reqwest error, or a chain's.
///
/// A middleware's own error is [`ErrorKind::Middleware`], whatever it holds: a token source that failed, a
/// `quoll::Error` of a call of the middleware's own, an error of the application's that wraps the chain's. Its cause
/// stays among its sources. Two are not the middleware's: a reqwest error, or an error of the chain, that it passes on
/// as it is, of that error's kind, and the `HeadTimedOut` of quoll's deadline on a stream, [`ErrorKind::Timeout`].
pub(crate) fn kind_of(error: &(dyn StdError + 'static)) -> ErrorKind {
    if let Some(error) = error.downcast_ref::<reqwest::Error>() {
        return of_reqwest(error);
    }

    if let Some(error) = error.downcast_ref::<reqwest_middleware::Error>() {
        return match error {
            reqwest_middleware::Error::Reqwest(error) => of_reqwest(error),
            reqwest_middleware::Error::Middleware(error) => kind_of_middleware(&**error),
        };
    }

    ErrorKind::Middleware
}

/// The kind of a middleware's own error, `error` itself and not its sources: a reqwest error or a chain's passed on,
/// of its kind, quoll's `HeadTimedOut`, a `Timeout`, and any other, a `Middleware`.
fn kind_of_middleware(error: &(dyn StdError + 'static)) -> ErrorKind {
    if error.is::<HeadTimedOut>() {
        return ErrorKind::Timeout;
    }

    if error.is::<reqwest::Error>() || error.is::<reqwest_middleware::Error>() {
        return kind_of(error);
    }

    ErrorKind::Middleware
}

/// The status of the reqwest error of a status that `error` passes on, by the rule of [`kind_of`]: a fact of that
/// error alone, which a middleware made with `error_for_status` of an answer of this call or of a client of its own,
/// and says nothing of the call's answer.
pub(crate) fn passed_on_status(error: &(dyn StdError + 'static)) -> Option<http::StatusCode> {
    if let Some(error) = error.downcast_ref::<reqwest::Error>() {
        return error.status();
    }

    match error.downcast_ref::<reqwest_middleware::Error>()? {
        reqwest_middleware::Error::Reqwest(error) => error.status(),
        reqwest_middleware::Error::Middleware(error) => {
            let error: &(dyn StdError + 'static) = &**error;

            let passed_on = error.is::<reqwest::Error>() || error.is::<reqwest_middleware::Error>();

            passed_on.then(|| passed_on_status(error)).flatten()
        }
    }
}

/// The kind of a reqwest error that dispatch or a middleware returns, by reqwest's predicates alone, in this order:
/// `is_builder`, `Invalid`; `is_connect`, `Connect`; `is_timeout`, `Timeout`, checked first, so that a middleware's own
/// read that times out is a `Timeout`; `is_decode`, `is_redirect`, `is_upgrade` and a `status`, `Middleware`: a
/// decision or a read by a middleware or by reqwest itself, a middleware's own read of a body or `json()`, which
/// reqwest reports as `is_decode`, never quoll's read of the call's answer; and any other, `is_request` among them,
/// `Closed`: the request left and no usable head came back.
///
/// A body quoll reads is not sorted here: where it reads, a failure is `Body`, or `Timeout` for a deadline.
fn of_reqwest(error: &reqwest::Error) -> ErrorKind {
    if error.is_builder() {
        return ErrorKind::Invalid;
    }

    // A browser does not tell a server it cannot reach from a request that failed: reqwest has no `is_connect` there,
    // and such a failure is `Closed`.
    #[cfg(not(target_arch = "wasm32"))]
    if error.is_connect() {
        return ErrorKind::Connect;
    }

    if is_timeout(error) {
        return ErrorKind::Timeout;
    }

    // reqwest 0.13 reports a middleware's own read of a body as `is_decode`; `is_body` is kept in case another
    // version reports it so.
    let own = error.is_body()
        || error.is_decode()
        || error.is_redirect()
        || error.is_upgrade()
        || error.status().is_some();

    if own {
        return ErrorKind::Middleware;
    }

    ErrorKind::Closed
}

/// Whether `error`, reqwest's, is a deadline that passed: reqwest's `is_timeout`, which the client reads through this
/// function alone.
///
/// In a browser, reqwest's fetch aborts at its deadline, with the reason `reqwest::errors::TimedOut`: a head that did
/// not come by then is `is_timeout`, but a body that the abort cut is reported as `is_decode`, whose source is that
/// reason.
pub(crate) fn is_timeout(error: &reqwest::Error) -> bool {
    #[cfg(target_arch = "wasm32")]
    if aborted_at_deadline(error) {
        return true;
    }

    error.is_timeout()
}

/// Whether a source of `error` is the reason reqwest's fetch aborts with at its deadline, as reqwest itself reads it:
/// the `Debug` of the browser's value, a string.
#[cfg(target_arch = "wasm32")]
fn aborted_at_deadline(error: &reqwest::Error) -> bool {
    const REASON: &str = "JsValue(\"reqwest::errors::TimedOut\")";

    let mut source = error.source();

    while let Some(cause) = source {
        if cause.to_string() == REASON {
            return true;
        }

        source = cause.source();
    }

    false
}
