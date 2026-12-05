//! `body_limit(bytes)`: the largest body a route reads, answered 413 past it.

use std::convert::Infallible;

use axum::extract::{DefaultBodyLimit, Request};
use axum::response::IntoResponse;
use http::{HeaderMap, StatusCode, header};
use tower_service::Service;

use super::skeleton::layer_and_service;
use crate::Error;

/// The limit of the request's `body_limit`, in bytes, which the layer leaves in its extensions for what reads a body
/// apart from axum's extractors.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BodyLimit(pub(crate) usize);

/// The 413 of a body larger than `limit`, the one enforced, or than a limit the router cannot name: axum's, which
/// `body_limit` sets or a route may set lower.
pub(crate) fn too_large(limit: Option<usize>) -> Error {
    let detail = match limit {
        Some(limit) => format!("the body is larger than the {limit} bytes this server reads"),
        None => "the body is larger than this server reads".to_owned(),
    };

    Error::new(StatusCode::PAYLOAD_TOO_LARGE, detail)
}

/// The largest body a route reads, in bytes: a larger one answers 413, with a problem.
///
/// A request whose `Content-Length` is larger is answered at once, before its body is read, with the limit in the
/// problem's detail; the connection is closed after the answer, so that a client still sending the body has its write
/// refused, the 413 waiting to be read. One with no length, a chunked body, is read up to the limit, then answered so,
/// whatever the route reads: JSON, a `Form`, `Text` or `Bytes`. That limit is axum's own, `DefaultBodyLimit`,
/// which this layer sets, replacing its default of 2 MiB, and which a route may set lower: the detail of its 413 says
/// no number then.
///
/// Of two `body_limit` layers, as one on the server and one on a route, the smaller holds, for a declared length and
/// a chunked body alike: an inner layer never widens an outer one.
///
/// ```
/// use quoll::server;
///
/// # fn api_router() -> axum::Router { axum::Router::new() }
/// let router = server::builder()
///     .with(server::body_limit(1 << 20))
///     .into_router(api_router());
/// ```
pub fn body_limit(bytes: usize) -> BodyLimitLayer {
    BodyLimitLayer { limit: bytes }
}

/// The layer [`body_limit`] gives.
#[derive(Debug, Clone, Copy)]
pub struct BodyLimitLayer {
    limit: usize,
}

/// The service of [`BodyLimitLayer`].
#[derive(Debug, Clone)]
pub struct BodyLimitService<S> {
    inner: S,
    limit: usize,
}

layer_and_service! {
    BodyLimitLayer => BodyLimitService, ready when inner is;
    where {
        S: Service<Request, Error = Infallible> + Send + 'static,
        S::Response: IntoResponse,
        S::Future: Send + 'static,
    }

    fn layer(&self, inner) {
        BodyLimitService {
            inner,
            limit: self.limit,
        }
    }

    fn call(&mut self, mut request) {
        if content_length(request.headers()).is_some_and(|length| length > self.limit as u64) {
            let response = too_large(Some(self.limit)).into_response();

            return Box::pin(async move { Ok(response) });
        }

        // Of two layers, the smaller holds: an inner one does not widen an outer one.
        let limit = match request.extensions().get::<BodyLimit>() {
            Some(BodyLimit(other)) => self.limit.min(*other),
            None => self.limit,
        };

        // axum's extractors, through which the router reads every body, stop at this limit, and so does what reads a
        // body apart from them, as the MCP endpoint.
        DefaultBodyLimit::max(limit).apply(&mut request);
        request.extensions_mut().insert(BodyLimit(limit));

        let answer = self.inner.call(request);

        Box::pin(async move { Ok(answer.await?.into_response()) })
    }
}

/// The request's `Content-Length`, when it gives one that reads; hyper has refused a request whose length does not.
fn content_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .parse()
        .ok()
}
