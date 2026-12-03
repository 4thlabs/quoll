//! `compression()`: answers compressed as the caller accepts, streams aside.

use std::convert::Infallible;
use std::fmt;

use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use http::{Extensions, HeaderMap, StatusCode, Version};
use tower_http::compression::predicate::{And, DefaultPredicate, NotForContentType, Predicate};
use tower_http::compression::{Compression, CompressionLayer as Compressed};
use tower_service::Service;

use super::skeleton::layer_and_service;
use crate::__private::content_type::JSON_LINES;
use crate::Route;

/// Whether an answer is not a route's stream, as its [`Route`] says.
type NotAStream = fn(StatusCode, Version, &HeaderMap, &Extensions) -> bool;

/// What is compressed: tower-http's default, which leaves out answers of 32 bytes or less, images, gRPC and
/// server-sent events, and JSON Lines too, whose lines would wait in the encoder rather than leave as they come; and
/// every answer of a route whose result is a stream, a `ByteStream` of any content type among them, which may be a
/// live feed.
type Compressible = And<And<DefaultPredicate, NotForContentType>, NotAStream>;

/// Whether the answer is not that of a route whose result is a stream, whatever its content type.
fn not_a_stream(_: StatusCode, _: Version, _: &HeaderMap, extensions: &Extensions) -> bool {
    !extensions.get::<Route>().is_some_and(|route| route.streams)
}

/// Compresses each answer as the caller's `Accept-Encoding` asks, with gzip, brotli or zstd.
///
/// It is built on tower-http's `Compression`. Answers of 32 bytes or less, images, and streams, `Events`, `JsonLines`
/// and `ByteStream`, whose values must leave as they come, are sent as they are.
///
/// ```
/// use quoll::server;
///
/// # fn api_router() -> axum::Router { axum::Router::new() }
/// let router = server::builder()
///     .with(server::compression())
///     .into_router(api_router());
/// ```
pub fn compression() -> CompressionLayer {
    let compressible = DefaultPredicate::new()
        .and(NotForContentType::const_new(JSON_LINES))
        .and(not_a_stream as NotAStream);

    CompressionLayer(
        Compressed::new()
            .gzip(true)
            .br(true)
            .zstd(true)
            .compress_when(compressible),
    )
}

/// The layer [`compression`] gives.
#[derive(Clone)]
pub struct CompressionLayer(Compressed<Compressible>);

impl fmt::Debug for CompressionLayer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompressionLayer").finish_non_exhaustive()
    }
}

/// The service of [`CompressionLayer`].
#[derive(Clone)]
pub struct CompressionService<S>(Compression<S, Compressible>);

impl<S> fmt::Debug for CompressionService<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompressionService").finish_non_exhaustive()
    }
}

layer_and_service! {
    CompressionLayer => CompressionService, ready when 0 is;
    where {
        S: Service<Request, Response = Response, Error = Infallible> + Send + 'static,
        S::Future: Send + 'static,
    }

    fn layer(&self, inner) {
        CompressionService(self.0.layer(inner))
    }

    fn call(&mut self, request) {
        let answer = self.0.call(request);

        Box::pin(async move { Ok(answer.await?.map(Body::new)) })
    }
}
