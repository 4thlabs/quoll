//! The calls of a client to a server in the process: the last middleware of the client's chain, which answers each
//! request with the server's router, on the server's runtime, and never sends it.

use std::fmt;
use std::io;
use std::pin::pin;
use std::sync::Arc;

use futures_util::future::{Either, select};
use futures_util::{StreamExt, stream};
use http::Extensions;
use http::header::UPGRADE;
use reqwest::{Request, Response, ResponseBuilderExt, Url};
use reqwest_middleware::{Middleware, Next};
use tokio::sync::mpsc;
use tokio::task::{JoinError, JoinSet};
use tower_service::Service;

use super::{ADDRESS, Shared};
use crate::client::time::{Instant, after, timeout_at};
use crate::client::{Handled, HeadTimedOut};

/// The chunks of an answer that wait for the caller: the handler's stream waits once there are as many.
const CHUNKS: usize = 16;

/// The middleware that answers each request with the server's router. It holds the server, which lives as long as
/// a client of it.
pub(crate) struct Calls {
    shared: Arc<Shared>,
    /// The origin of [`ADDRESS`], the one the server answers.
    origin: url::Origin,
}

impl Calls {
    pub(super) fn new(shared: Arc<Shared>) -> Self {
        let origin = Url::parse(ADDRESS)
            .expect("the address of a server in the process is a URL")
            .origin();

        Self { shared, origin }
    }

    /// The answer of the router to `request`: its head once the handler has given it, its body as the server's
    /// threads send it.
    async fn call(&self, request: Request) -> reqwest_middleware::Result<Response> {
        let url = request.url().clone();

        if url.origin() != self.origin {
            return Err(reqwest_middleware::Error::middleware(OtherOrigin(
                url.origin().ascii_serialization(),
            )));
        }

        // An upgrade switches a connection to another protocol, and a call in the process has none.
        if request.headers().contains_key(UPGRADE) {
            return Err(reqwest_middleware::Error::middleware(NoConnection));
        }

        let Some(running) = self.shared.running().clone() else {
            return Err(reqwest_middleware::Error::middleware(Gone::Stopped));
        };

        // The deadline reqwest would apply from the send to the end of the body: a call that is not a stream's.
        let deadline = request.timeout().map(|timeout| after(*timeout));
        let request = http::Request::try_from(request)?.map(axum::body::Body::new);
        let mut router = self.shared.router.clone();
        let mut cut = self.shared.cut.subscribe();
        // A call given up drops the set, which stops its handler, as a connection closed does.
        let mut call = JoinSet::new();

        call.spawn_on(
            async move {
                let answered = pin!(router.call(request));
                let cut = pin!(cut.wait_for(|cut| *cut));

                match select(answered, cut).await {
                    Either::Left((Ok(answer), _)) => Some((answer, running)),
                    Either::Left((Err(never), _)) => match never {},
                    Either::Right(_) => None,
                }
            },
            &self.shared.runtime,
        );

        let joined = match deadline {
            Some(at) => timeout_at(at, call.join_next())
                .await
                .map_err(|_| reqwest_middleware::Error::middleware(HeadTimedOut))?,
            None => call.join_next().await,
        };
        let (answer, running) = match joined.expect("the set holds the call") {
            Ok(Some(answered)) => answered,
            Ok(None) => return Err(reqwest_middleware::Error::middleware(Gone::Stopped)),
            Err(error) => return Err(reqwest_middleware::Error::middleware(Gone::from(error))),
        };

        let (mut head, body) = answer.into_parts();
        let body = self.body(body, running, deadline);

        head.extensions.extend(answered_at(url));

        Ok(http::Response::from_parts(head, reqwest::Body::wrap_stream(body)).into())
    }

    /// The chunks of `body`, which the server's threads send as they come, holding `running`, and the caller reads by
    /// `deadline`. Dropped, it stops the stream, even one with nothing to send.
    fn body(
        &self,
        body: axum::body::Body,
        running: mpsc::Sender<()>,
        deadline: Option<Instant>,
    ) -> impl futures_core::Stream<Item = io::Result<bytes::Bytes>> + Send + 'static {
        let (send, chunks) = mpsc::channel(CHUNKS);
        let mut cut = self.shared.cut.subscribe();
        let mut sending = JoinSet::new();

        sending.spawn_on(
            async move {
                let _running = running;
                let sent = pin!(sent(body, send));
                let cut = pin!(cut.wait_for(|cut| *cut));

                match select(sent, cut).await {
                    Either::Left(_) => Ok(()),
                    Either::Right(_) => Err(io::Error::other(Gone::Stopped)),
                }
            },
            &self.shared.runtime,
        );

        let read = Read {
            chunks,
            sending,
            deadline,
            _server: Arc::clone(&self.shared),
        };

        stream::unfold(Some(read), |read| async move {
            let mut read = read?;
            let chunk = match read.next().await {
                Some(Ok(chunk)) => chunk,
                Some(Err(error)) => return Some((Err(error), None)),
                None => return None,
            };

            Some((Ok(chunk), Some(read)))
        })
    }
}

/// Sends each chunk of `body` to `send`, until the body ends or the caller drops its end.
async fn sent(body: axum::body::Body, send: mpsc::Sender<io::Result<bytes::Bytes>>) {
    let mut body = body.into_data_stream();

    while let Some(chunk) = body.next().await {
        if send.send(chunk.map_err(io::Error::other)).await.is_err() {
            return;
        }
    }
}

/// What the caller reads of an answer's body. It holds the server, so that a stream outlives its client.
struct Read {
    chunks: mpsc::Receiver<io::Result<bytes::Bytes>>,
    /// The task that sends the chunks: dropped, it stops it.
    sending: JoinSet<io::Result<()>>,
    deadline: Option<Instant>,
    _server: Arc<Shared>,
}

impl Read {
    /// The next chunk, or the error that ends the body: a stream that panicked or was cut is an error, not a clean
    /// end, and so is a deadline that passed.
    async fn next(&mut self) -> Option<io::Result<bytes::Bytes>> {
        let received = match self.deadline {
            Some(at) => match timeout_at(at, self.chunks.recv()).await {
                Ok(received) => received,
                Err(_) => return Some(Err(io::Error::new(io::ErrorKind::TimedOut, BodyTimedOut))),
            },
            None => self.chunks.recv().await,
        };

        if received.is_some() {
            return received;
        }

        match self.sending.join_next().await? {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(Err(error)),
            Err(error) => Some(Err(io::Error::other(Gone::from(error)))),
        }
    }
}

/// The extensions that give an answer the URL it was asked at, as an answer of the network has it.
fn answered_at(url: Url) -> Extensions {
    let (parts, ()) = http::Response::builder()
        .url(url)
        .body(())
        .expect("a response with no header but its URL builds")
        .into_parts();

    parts.extensions
}

/// The signature reqwest-middleware's `Middleware` has, as the `async-trait` it is written with spells it out. It is
/// the last of the chain, and calls no `next`.
impl Middleware for Calls {
    fn handle<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        request: Request,
        _extensions: &'life1 mut Extensions,
        _next: Next<'life2>,
    ) -> Handled<'async_trait>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(self.call(request))
    }
}

/// A call to a server in the process that is stopped, or a call or a stream that its stop cut, or that panicked.
#[derive(Debug)]
enum Gone {
    Stopped,
    Panicked(JoinError),
}

/// A task of the server that did not end: one cut as its runtime ended is a stopped server.
impl From<JoinError> for Gone {
    fn from(error: JoinError) -> Self {
        if error.is_cancelled() {
            return Self::Stopped;
        }

        Self::Panicked(error)
    }
}

impl fmt::Display for Gone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stopped => f.write_str("the server of this process is stopped"),
            Self::Panicked(_) => f.write_str("a handler of the server of this process panicked"),
        }
    }
}

impl std::error::Error for Gone {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Stopped => None,
            Self::Panicked(error) => Some(error),
        }
    }
}

/// A request to an origin that is not the server's, as a redirect to another site.
#[derive(Debug)]
struct OtherOrigin(String);

impl fmt::Display for OtherOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the server of this process answers `{ADDRESS}` alone, not `{}`",
            self.0
        )
    }
}

impl std::error::Error for OtherOrigin {}

/// A request for an upgrade, a route `-> TcpTunnel`, which switches a connection to another protocol.
#[derive(Debug)]
struct NoConnection;

impl fmt::Display for NoConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a tunnel needs a connection, which the server of this process does not have")
    }
}

impl std::error::Error for NoConnection {}

/// The body of an answer that did not end by the deadline of the call.
#[derive(Debug)]
struct BodyTimedOut;

impl fmt::Display for BodyTimedOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the answer did not end by the deadline of the call")
    }
}

impl std::error::Error for BodyTimedOut {}
