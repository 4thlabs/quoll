//! `timeout(duration)`: a deadline on each handler, answered 503.

use std::convert::Infallible;
use std::time::Duration;

use axum::extract::Request;
use axum::response::IntoResponse;
use http::StatusCode;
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

/// The deadline of a request, the instant its earliest `server::timeout` ends, which the layer leaves in its
/// extensions: the load of a cached route, which runs apart from the request, keeps it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Deadline(pub(crate) tokio::time::Instant);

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

        // A layer outside this one may end the request sooner: the earliest deadline is the request's.
        let ends = tokio::time::Instant::now() + duration;
        let deadline = match request.extensions().get::<Deadline>() {
            Some(&Deadline(earlier)) => earlier.min(ends),
            None => ends,
        };

        request.extensions_mut().insert(Deadline(deadline));

        let answer = self.inner.call(request);

        Box::pin(async move {
            let Ok(answer) = tokio::time::timeout(duration, answer).await else {
                tracing::error!(
                    ?duration,
                    "the route took longer than its deadline, answered 503"
                );

                let detail = format!("the server took longer than {duration:?} to answer");
                let mut response =
                    Error::new(StatusCode::SERVICE_UNAVAILABLE, detail).into_response();

                response.extensions_mut().insert(Logged);
                return Ok(response);
            };

            Ok(answer?.into_response())
        })
    }
}
