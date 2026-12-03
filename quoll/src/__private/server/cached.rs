//! The answers of the routes with a `#[cache(...)]`, kept by quoll-cache.
//!
//! A route's cache is a `Cache` of answers, keyed by a struct that the macro derives: the credential the request
//! carries and the route's arguments. Each request gives `get_with` its own load: the handler with its caller and its
//! arguments, in its span, with its id, and bounded by its deadline. A load that a read asks for runs in the key's
//! worker, apart from the request, whose cancellation does not reach it. The cache's own load never runs, as a route's
//! answers are never refreshed nor warm.
//!
//! A success is kept. Any other answer is the load's error, which the readers of that load share and nothing keeps. An
//! answer that sets a cookie is kept by none and goes to its own request alone: the other readers of that load each
//! run their own handler.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::response::{IntoResponse, Response};
use http::request::Parts;
use http::{Extensions, HeaderMap, StatusCode, header};
use quoll_cache::{Cache, Key, Policy};
use tracing::{Instrument, Span};

use super::{Challenges, Logged, challenged};
use crate::server::RequestId;
use crate::server::timeout::Deadline;
use crate::{Error, Result};

/// How long a load runs without a `server::timeout`.
const BOUND: Duration = Duration::from_secs(60);

/// An answer as it is kept, shared by its readers.
#[derive(Debug, Clone)]
struct Answer(Arc<Whole>);

/// An answer whole: its status, its headers, its extensions and its body.
#[derive(Debug)]
struct Whole {
    status: StatusCode,
    headers: HeaderMap,
    extensions: Extensions,
    body: Bytes,
}

impl IntoResponse for Answer {
    fn into_response(self) -> Response {
        let Whole {
            status,
            headers,
            extensions,
            body,
        } = &*self.0;
        let mut response = Response::new(Body::from(body.clone()));

        *response.status_mut() = *status;
        *response.headers_mut() = headers.clone();
        *response.extensions_mut() = extensions.clone();
        response
    }
}

/// What tells a request its own answer among the outcomes of a load: compared by address, while the request holds it.
type Ticket = Arc<()>;

/// An answer that is not kept: an error, for every reader of its load, or one that sets a cookie, for the request
/// whose ticket it holds.
#[derive(Debug, Clone)]
enum NotKept {
    Shared(Answer),
    Own { answer: Answer, of: Ticket },
}

impl std::error::Error for NotKept {}

impl fmt::Display for NotKept {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Shared(answer) => write!(f, "the route answered {}, not kept", answer.0.status),
            Self::Own { .. } => f.write_str("the route answered a `Set-Cookie`, not kept"),
        }
    }
}

/// What the load of a cached route keeps of the request that gives it: its span, its id and its deadline.
#[derive(Debug, Clone)]
pub struct Detached {
    span: Span,
    id: Option<RequestId>,
    deadline: Duration,
}

impl Detached {
    pub(crate) fn of(parts: &Parts) -> Self {
        Self {
            span: Span::current(),
            id: RequestId::current(),
            deadline: parts
                .extensions
                .get::<Deadline>()
                .map_or(BOUND, |deadline| deadline.0),
        }
    }

    /// The handler's answer, read whole, in the span and with the id of the request, bounded by its deadline: kept
    /// when it is a success, else not kept. A 401 carries the challenges of `C`, as on a route that is not cached.
    fn load<C, Fut>(
        &self,
        ticket: Ticket,
        answer: Fut,
    ) -> impl Future<Output = std::result::Result<Answer, NotKept>> + Send + 'static
    where
        C: Challenges,
        Fut: Future<Output = Result<Response>> + Send + 'static,
    {
        let Self { span, id, deadline } = self.clone();
        let bounded = async move {
            let Ok(answer) = tokio::time::timeout(deadline, answer).await else {
                tracing::error!(
                    ?deadline,
                    "the load of a cached route took longer than its deadline, answered 503"
                );

                let detail = format!("the server took longer than {deadline:?} to answer");
                let mut response =
                    Error::new(StatusCode::SERVICE_UNAVAILABLE, detail).into_response();

                response.extensions_mut().insert(Logged);
                return response;
            };

            answer.unwrap_or_else(|error| challenged::<C>(error.into_response()))
        };

        RequestId::scope(id, async move {
            let answer = read(bounded.await).await;

            if answer.0.headers.contains_key(header::SET_COOKIE) {
                return Err(NotKept::Own { answer, of: ticket });
            }

            if answer.0.status.is_success() {
                Ok(answer)
            } else {
                Err(NotKept::Shared(answer))
            }
        })
        .instrument(span)
    }
}

/// The cache of one route, made with its router: two routers share none.
pub struct RouteCache<K: Key> {
    cache: Cache<Answer, K>,
}

impl<K: Key> Clone for RouteCache<K> {
    fn clone(&self) -> Self {
        Self {
            cache: self.cache.clone(),
        }
    }
}

impl<K: Key> RouteCache<K> {
    /// A cache whose answers are fresh for `fresh_ms`, then stale for `stale_ms`, for `capacity` keys at most, 10 000
    /// by default.
    pub fn new(fresh_ms: u64, stale_ms: u64, capacity: Option<usize>) -> Self {
        let policy =
            Policy::fresh(Duration::from_millis(fresh_ms)).stale(Duration::from_millis(stale_ms));
        let builder = Cache::builder().expire_after(policy);
        let builder = match capacity {
            Some(capacity) => builder.max_capacity(capacity),
            None => builder,
        };

        // Each load is a request's own: nothing refreshes a route's answers, nor keeps them warm.
        let cache = builder.build(|(), _: K| async {
            Err::<Answer, _>("a route's answer loads from a request alone")
        });

        Self { cache }
    }

    /// The answer of `key`: kept, or loaded by `run`, the handler with this request's caller and arguments, which a
    /// read that asks for a load runs, and which a request runs again when the answer of its load set another
    /// request's cookie.
    pub async fn answer<C, F, Fut>(&self, key: K, detached: Detached, run: F) -> Response
    where
        C: Challenges,
        F: Fn() -> Fut,
        Fut: Future<Output = Result<Response>> + Send + 'static,
    {
        let ticket = Ticket::default();
        let load = detached.load::<C, _>(Arc::clone(&ticket), run());
        let error = match self.cache.get_with(key, load).await {
            Ok(answer) => return answer.into_response(),
            Err(error) => error,
        };

        match error.downcast_ref::<NotKept>() {
            Some(NotKept::Shared(answer)) => answer.clone().into_response(),
            Some(NotKept::Own { answer, of }) if Arc::ptr_eq(of, &ticket) => {
                answer.clone().into_response()
            }
            // Another request's answer, which sets its cookie: this one runs its own handler, which nothing keeps.
            Some(NotKept::Own { .. }) => match detached.load::<C, _>(ticket, run()).await {
                Ok(answer) | Err(NotKept::Shared(answer) | NotKept::Own { answer, .. }) => {
                    answer.into_response()
                }
            },
            // The handler panicked: a failure of the server's own.
            None => Error::internal(error).into_response(),
        }
    }

    /// Forgets every answer: a write of the route's group succeeded.
    pub fn forget_all(&self) {
        self.cache.invalidate_all();
    }
}

/// The whole answer, its body read: the bodies of a value, a text or bytes are in memory already.
async fn read(response: Response) -> Answer {
    let (parts, body) = response.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX)
        .await
        .expect("the body of a value, a text or bytes is in memory, and never fails");

    Answer(Arc::new(Whole {
        status: parts.status,
        headers: parts.headers,
        extensions: parts.extensions,
        body,
    }))
}
