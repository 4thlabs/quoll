//! The answers of the routes with a `#[cache(...)]`, kept by quoll-cache.
//!
//! A route's cache is a `Cache` of answers, keyed by a struct that the macro derives: the credential the request
//! carries and the route's arguments. Each request gives `get_with` its own load: the handler with its caller and its
//! arguments, in its span, with its id. A load that a read asks for runs in the key's worker, apart from the request,
//! whose cancellation does not reach it. It is bounded by its own clock, from its own start: the shortest
//! `server::timeout` of the request's layers, or 60 s. Each reader keeps its own timeout while it waits: a reader that
//! times out gets its 503, and the load goes on, its answer kept. The cache's own load never runs, as a route's answers
//! are never refreshed nor warm.
//!
//! The load logs its failure once, at `ERROR`, in its span: a 5xx not logged already, a load past its bound, a panic
//! of the handler. quoll-cache logs nothing of a load that a `get_with` gave, and each reader's `server::trace` logs
//! its answer at `INFO`.
//!
//! A success is kept for the route's policy. A 5xx is a failure of the load: its readers share it, and a stale answer
//! is still served. Any other answer, a 4xx, is the resource's: its readers
//! share it, and it is kept for no time, replacing a stale answer, so that the next reader runs the handler again. An
//! answer that sets a cookie is kept for no time too, and goes to its own request alone: the other readers of that
//! load each run their own handler.
//!
//! A tool call whose caller the app gave carries no credential, which the key holds: it neither reads nor fills the
//! cache.
//!
//! A write of the group forgets the group's answers as it ends, unless it was refused with a 4xx: a write that fails
//! with a 5xx, or is cut after its change by a client that hangs up or by `server::timeout`, forgets them too.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::response::{IntoResponse, Response};
use futures_util::FutureExt;
use http::request::Parts;
use http::{Extensions, HeaderMap, StatusCode, header};
use quoll_cache::{Cache, Expiry, Key, Policy};
use tracing::{Instrument, Span};

use super::{Challenges, IsGiven, Logged, challenged};
use crate::server::RequestId;
use crate::server::timeout::Timeout;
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

/// What a load of a cached route gives.
#[derive(Debug, Clone)]
enum Outcome {
    /// A success, kept for the route's policy.
    Kept(Answer),
    /// Neither a success nor a failure, a 4xx: every reader of its load gets it, and it is kept for no time.
    Shared(Answer),
    /// An answer that sets a cookie, for the request whose ticket it holds alone, and kept for no time.
    Own { answer: Answer, of: Ticket },
}

/// A 5xx, the failure of a load, which every reader of the load gets.
#[derive(Debug, Clone)]
struct Failed(Answer);

impl std::error::Error for Failed {}

impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the route answered {}", self.0.0.status)
    }
}

/// The policy of an outcome: the route's for a success, else none, so that the next reader runs the handler again.
/// With no outcome, after a failed load, the route's: a route's key has no follower and its policy is never warm, so
/// only a read loads it again.
struct Expiring(Policy);

impl<K> Expiry<Outcome, K> for Expiring {
    fn policy(&self, _: &K, outcome: Option<&Outcome>) -> Policy {
        match outcome {
            Some(Outcome::Kept(_)) | None => self.0,
            Some(Outcome::Shared(_) | Outcome::Own { .. }) => Policy::fresh(Duration::ZERO),
        }
    }
}

/// What the load of a cached route keeps of the request that gives it: its span, its id and its bound.
#[derive(Debug, Clone)]
pub struct Detached {
    span: Span,
    id: Option<RequestId>,
    bound: Duration,
}

impl Detached {
    pub(crate) fn of(parts: &Parts) -> Self {
        Self {
            span: Span::current(),
            id: RequestId::current(),
            bound: parts
                .extensions
                .get::<Timeout>()
                .map_or(BOUND, |timeout| timeout.duration),
        }
    }

    /// The handler's answer, read whole, in the span and with the id of the request, bounded from the load's start:
    /// kept when it is a success, a failure when it is a 5xx, else not kept. A panic of the handler is a 500. A 401
    /// carries the challenges of `C`, as on a route that is not cached.
    fn load<C, Fut>(
        &self,
        ticket: Ticket,
        answer: Fut,
    ) -> impl Future<Output = std::result::Result<Outcome, Failed>> + Send + 'static
    where
        C: Challenges,
        Fut: Future<Output = Result<Response>> + Send + 'static,
    {
        let Self { span, id, bound } = self.clone();
        // Bounded from its own start: the timer is made as the worker first polls it.
        let run = async move {
            let response = match tokio::time::timeout(bound, answer).await {
                Ok(answer) => answer.unwrap_or_else(|error| challenged::<C>(error.into_response())),
                Err(_) => {
                    let detail = format!("the server took longer than {bound:?} to answer");

                    Error::new(StatusCode::SERVICE_UNAVAILABLE, detail).into_response()
                }
            };

            read(logged(response)).await
        };

        RequestId::scope(id, async move {
            // A panic of the handler, or of the load around it, is a 500 of the server's own, which `Error` logs here.
            let answer = match std::panic::AssertUnwindSafe(run).catch_unwind().await {
                Ok(answer) => answer,
                Err(_) => {
                    let panicked = Error::internal("a cached route's load panicked");

                    read(panicked.into_response()).await
                }
            };

            // A cookie is the asking request's own, whatever the status: no other reader gets it.
            if answer.0.headers.contains_key(header::SET_COOKIE) {
                return Ok(Outcome::Own { answer, of: ticket });
            }

            let status = answer.0.status;

            if status.is_server_error() {
                return Err(Failed(answer));
            }

            if status.is_success() {
                Ok(Outcome::Kept(answer))
            } else {
                Ok(Outcome::Shared(answer))
            }
        })
        .instrument(span)
    }
}

/// The cache of one route, made with its router: two routers share none.
pub struct RouteCache<K: Key> {
    cache: Cache<Outcome, K>,
}

impl<K: Key> fmt::Debug for RouteCache<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RouteCache").finish_non_exhaustive()
    }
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
        let builder = Cache::builder().expire_after(Expiring(policy));
        let builder = match capacity {
            Some(capacity) => builder.max_capacity(capacity),
            None => builder,
        };

        // Each load is a request's own: nothing refreshes a route's answers, nor keeps them warm.
        let cache = builder.build(|(), _: K| async {
            Err::<Outcome, _>("a route's answer loads from a request alone")
        });

        Self { cache }
    }

    /// The answer of `key`: kept, or loaded by `run`, the handler given this request's service, caller and key, which
    /// a read that asks for a load runs, and which a request runs again when the answer of its load set another
    /// request's cookie.
    ///
    /// A caller the app gave has no credential in the key, which every user would share: its request neither reads
    /// nor fills the cache, and runs its handler as a route that is not cached does.
    ///
    /// # Errors
    ///
    /// The handler's, for a caller the app gave. An error of a load is an answer.
    pub async fn answer<C, S, A, F, Fut>(
        &self,
        key: K,
        detached: Detached,
        service: Arc<S>,
        caller: A,
        run: F,
    ) -> Result<Response>
    where
        C: Challenges,
        A: IsGiven,
        F: Fn(Arc<S>, Arc<A>, K) -> Fut,
        Fut: Future<Output = Result<Response>> + Send + 'static,
    {
        let given = caller.is_given();
        let caller = Arc::new(caller);

        if given {
            return run(service, caller, key).await;
        }

        let start = |ticket| {
            let answer = run(Arc::clone(&service), Arc::clone(&caller), key.clone());

            detached.load::<C, _>(ticket, answer)
        };
        let ticket = Ticket::default();
        let outcome = match self
            .cache
            .get_with(key.clone(), start(Arc::clone(&ticket)))
            .await
        {
            Ok(outcome) => outcome,
            Err(error) => return Ok(failed(&error)),
        };

        let answer = match outcome {
            Outcome::Kept(answer) | Outcome::Shared(answer) => answer,
            Outcome::Own { answer, of } if Arc::ptr_eq(&of, &ticket) => answer,
            // Another request's answer, which sets its cookie: this one runs its own handler, which nothing keeps.
            Outcome::Own { .. } => match start(ticket).await {
                Ok(
                    Outcome::Kept(answer) | Outcome::Shared(answer) | Outcome::Own { answer, .. },
                )
                | Err(Failed(answer)) => answer,
            },
        };

        Ok(answer.into_response())
    }
}

/// The answer of a load that failed: its 5xx, or a 500 of the server's own when the handler panicked.
fn failed(error: &quoll_cache::Error) -> Response {
    match error.downcast_ref::<Failed>() {
        Some(Failed(answer)) => answer.clone().into_response(),
        None => Error::internal(error.clone()).into_response(),
    }
}

/// A cache a write of its group forgets.
pub trait Forget: Send + Sync {
    /// Forgets every answer.
    fn forget_all(&self);
}

impl<K: Key> Forget for RouteCache<K> {
    fn forget_all(&self) {
        self.cache.invalidate_all();
    }
}

/// The call of a write of a group with cached routes, which forgets `caches` as it ends, unless it was refused with a
/// 4xx: a write that succeeds, fails with a 5xx or is dropped before it ends may have made its change, and forgetting
/// too much only costs a reload.
pub async fn write<T>(caches: &[&dyn Forget], call: impl Future<Output = Result<T>>) -> Result<T> {
    let mut forgets = Forgets {
        caches,
        armed: true,
    };
    let result = call.await;

    let refused = result
        .as_ref()
        .err()
        .and_then(Error::status)
        .is_some_and(|status| status.is_client_error());

    forgets.armed = !refused;
    result
}

/// Forgets its caches as it is dropped, unless the write was refused with a 4xx.
struct Forgets<'a> {
    caches: &'a [&'a dyn Forget],
    armed: bool,
}

impl Drop for Forgets<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }

        for cache in self.caches {
            cache.forget_all();
        }
    }
}

/// The load's failure, logged once, in its span, unless `Error` logged it already: each reader's `server::trace` logs
/// its answer at `INFO`.
fn logged(mut response: Response) -> Response {
    let status = response.status();

    if Logged::owed(&response) {
        tracing::error!(status = status.as_u16(), "a cached route's run failed");
        response.extensions_mut().insert(Logged);
    }

    response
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
