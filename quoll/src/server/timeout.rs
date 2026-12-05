//! `timeout(duration)`: a deadline on each handler, answered 503.

use std::convert::Infallible;
use std::time::Duration;

use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use http::StatusCode;
use tokio::time::Instant;
use tower_service::Service;

use super::skeleton::layer_and_service;
use crate::__private::server::Logged;
use crate::Error;

/// A deadline on each request: a route that has not answered within `duration` answers 503.
///
/// The detail of its problem says the deadline, and the crate logs it once, at `ERROR`.
///
/// It bounds the route's future, which reads the body, calls the handler and ends with the head of its answer, and not
/// the answer's body: an `Events`, a `JsonLines` or a `ByteStream`, whose handler returns as soon as it has the stream,
/// goes on past it. The handler's future is dropped at the deadline, so that its work stops at its next `.await`.
///
/// ```
/// use std::time::Duration;
///
/// use quoll::server;
///
/// # fn api_router() -> axum::Router { axum::Router::new() }
/// let router = server::builder()
///     .with(server::timeout(Duration::from_secs(10)))
///     .into_router(api_router());
/// ```
pub fn timeout(duration: Duration) -> TimeoutLayer {
    TimeoutLayer { duration }
}

/// The layer [`timeout`] gives.
#[derive(Debug, Clone, Copy)]
pub struct TimeoutLayer {
    duration: Duration,
}

/// The bounds of a request's `server::timeout`s, which the layer leaves in its extensions.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timeout {
    /// The shortest duration: the load of a cached route, which runs apart from the request, is bounded by it from its
    /// own start.
    pub(crate) duration: Duration,
    /// The earliest deadline, counted from the start of each layer: a tool call, which runs inside the request, ends
    /// at it. `None` when no deadline is within the clock's reach, as for `Duration::MAX`.
    pub(crate) deadline: Option<Deadline>,
}

/// The deadline of one `server::timeout`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Deadline {
    pub(crate) until: Instant,
    /// The layer's duration, which the 503 of a call it ends says.
    pub(crate) duration: Duration,
}

/// The service of [`TimeoutLayer`].
#[derive(Debug, Clone)]
pub struct TimeoutService<S> {
    inner: S,
    duration: Duration,
}

layer_and_service! {
    TimeoutLayer => TimeoutService, ready when inner is;
    where {
        S: Service<Request, Error = Infallible> + Send + 'static,
        S::Response: IntoResponse,
        S::Future: Send + 'static,
    }

    fn layer(&self, inner) {
        TimeoutService {
            inner,
            duration: self.duration,
        }
    }

    fn call(&mut self, mut request) {
        let duration = self.duration;

        let deadline = Instant::now()
            .checked_add(duration)
            .map(|until| Deadline { until, duration });

        // Another layer may be shorter, or end earlier: the shortest bounds a run, the earliest a call.
        let shortest = match request.extensions().get::<Timeout>() {
            Some(other) => Timeout {
                duration: other.duration.min(duration),
                deadline: match (other.deadline, deadline) {
                    (Some(other), Some(deadline)) => {
                        Some(if other.until <= deadline.until { other } else { deadline })
                    }
                    (other, deadline) => other.or(deadline),
                },
            },
            None => Timeout { duration, deadline },
        };

        request.extensions_mut().insert(shortest);

        let answer = self.inner.call(request);

        Box::pin(async move {
            let Ok(answer) = tokio::time::timeout(duration, answer).await else {
                return Ok(past_deadline(duration));
            };

            Ok(answer?.into_response())
        })
    }
}

/// The 503 of a route that has not answered within `duration`, logged once at `ERROR`: a request's, and a tool
/// call's, which `Timeout` bounds too.
pub(crate) fn past_deadline(duration: Duration) -> Response {
    tracing::error!(
        ?duration,
        "the route took longer than its deadline, answered 503"
    );

    deadline_answer(duration)
}

/// The 503 of the deadline `duration`, unlogged: a tool call's that was not sent, its deadline past already, as no
/// route ran.
pub(crate) fn deadline_answer(duration: Duration) -> Response {
    let detail = format!("the server took longer than {duration:?} to answer");
    let mut response = Error::new(StatusCode::SERVICE_UNAVAILABLE, detail).into_response();

    response.extensions_mut().insert(Logged);
    response
}
