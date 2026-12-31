//! The calls of a client to a server in the process: the last middleware of the client's chain, which answers each
//! request with the server's router, on the server's runtime, and never sends it.

use std::fmt;
use std::future::Future;
use std::io;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use bytes::Bytes;
use futures_util::StreamExt;
use futures_util::future::{Either, select};
use http::header::{CONTENT_LENGTH, HOST, TRANSFER_ENCODING, UPGRADE};
use http::{Extensions, HeaderValue};
use http_body::{Body as _, Frame, SizeHint};
use reqwest::{Request, Response, ResponseBuilderExt, Url};
use reqwest_middleware::{Middleware, Next};
use tokio::sync::mpsc;
use tokio::task::{JoinError, JoinSet};
use tokio::time::Sleep;
use tower_service::Service;

use super::{ADDRESS, Shared};
use crate::client::time::{Instant, after, sleep_until, timeout_at};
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
        let head_only = request.method() == http::Method::HEAD;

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
        let mut request = http::Request::try_from(request)?;

        framed(&mut request, &url);

        let request = request.map(axum::body::Body::new);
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

        // `timeout_at` takes a head that is ready over a deadline that has passed: a caller that was not polled in
        // time would get it late, whatever its body.
        if deadline.is_some_and(|at| Instant::now() >= at) {
            self.dropped_there((answer, running));

            return Err(reqwest_middleware::Error::middleware(HeadTimedOut));
        }

        let (mut head, body) = answer.into_parts();

        head.extensions.extend(answered_at(url));

        if bodiless(head_only, head.status) {
            self.dropped_there((body, running));

            return Ok(http::Response::from_parts(head, reqwest::Body::from(Bytes::new())).into());
        }

        let size = size_of(&head, &body);
        let body = self.body(body, size, running, deadline);

        Ok(http::Response::from_parts(head, reqwest::Body::wrap(body)).into())
    }

    /// Drops `value` on the server's threads, as a dropped answer's stream is, so that what it holds stops there.
    fn dropped_there(&self, value: impl Send + 'static) {
        self.shared.runtime.spawn(async move {
            drop(value);
        });
    }

    /// The body of an answer, whose chunks the server's threads send as they come, holding `running`, and the caller
    /// reads by `deadline`, of `size`. Dropped, it stops the stream, even one with nothing to send.
    fn body(
        &self,
        body: axum::body::Body,
        size: Size,
        running: mpsc::Sender<()>,
        deadline: Option<Instant>,
    ) -> Read {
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

        Read {
            chunks,
            sending,
            size: size.hint,
            said: size.said,
            given: 0,
            deadline: deadline.map(|at| Box::pin(sleep_until(at))),
            ended: false,
            _server: Arc::clone(&self.shared),
        }
    }
}

/// The size of an answer's body, and the length its header says when the size is that length.
struct Size {
    hint: SizeHint,
    /// The `Content-Length` the size was read from, which the body is held to.
    said: Option<u64>,
}

/// The headers that hyper's client adds to `request` on its way out: the `Host` of `url`, and the `Content-Length` of a
/// body whose size is known, unless the request says a `Transfer-Encoding`. A header the request has is kept.
fn framed(request: &mut http::Request<reqwest::Body>, url: &Url) {
    let body = request.body();
    let length = if body.is_end_stream() {
        None
    } else {
        body.size_hint().exact()
    };
    let host = url.host_str().map(|host| match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    });
    let headers = request.headers_mut();

    if let Some(host) = host.and_then(|host| HeaderValue::try_from(host).ok()) {
        headers.entry(HOST).or_insert(host);
    }

    if let Some(length) = length
        && !headers.contains_key(TRANSFER_ENCODING)
    {
        headers
            .entry(CONTENT_LENGTH)
            .or_insert_with(|| HeaderValue::from(length));
    }
}

/// Whether the answer of `status`, to a `HEAD` when `head_only`, has no body, whatever its router gives: hyper sends
/// none over HTTP.
fn bodiless(head_only: bool, status: http::StatusCode) -> bool {
    head_only
        || status.is_informational()
        || status == http::StatusCode::NO_CONTENT
        || status == http::StatusCode::NOT_MODIFIED
}

/// The size of the body of an answer of `head`, as hyper frames it over HTTP: the exact size of `body`, or else its
/// `Content-Length`, as a `ByteStream` of a known length says it beside a stream.
fn size_of(head: &http::response::Parts, body: &axum::body::Body) -> Size {
    let hint = body.size_hint();

    if hint.exact().is_some() || head.headers.contains_key(TRANSFER_ENCODING) {
        return Size { hint, said: None };
    }

    let mut lengths = head.headers.get_all(CONTENT_LENGTH).iter();
    let said = lengths
        .next()
        .filter(|_| lengths.next().is_none())
        .and_then(|length| length.to_str().ok())
        .and_then(|length| length.parse::<u64>().ok());

    Size {
        hint: said.map_or(hint, SizeHint::with_exact),
        said,
    }
}

/// Sends each chunk of `body` to `send`, until the body ends or the caller drops its end.
async fn sent(body: axum::body::Body, send: mpsc::Sender<io::Result<Bytes>>) {
    let mut body = body.into_data_stream();

    while let Some(chunk) = body.next().await {
        if send.send(chunk.map_err(io::Error::other)).await.is_err() {
            return;
        }
    }
}

/// The body of an answer as the caller reads it. It holds the server, so that a stream outlives its client.
struct Read {
    chunks: mpsc::Receiver<io::Result<Bytes>>,
    /// The task that sends the chunks: dropped, it stops it.
    sending: JoinSet<io::Result<()>>,
    /// The size of the router's body, which reqwest gives as the answer's length.
    size: SizeHint,
    /// The `Content-Length` that `size` was read from, which the bytes given are held to, as hyper holds them.
    said: Option<u64>,
    /// How many bytes the body has given.
    given: u64,
    /// The deadline of the call, past which the body is an error.
    deadline: Option<Pin<Box<Sleep>>>,
    /// Whether the body has ended, cleanly or with its error.
    ended: bool,
    _server: Arc<Shared>,
}

impl Read {
    /// The next chunk, or the error that ends the body: a stream that panicked or was cut is an error, not a clean
    /// end, and so is a deadline that passed.
    fn poll_chunk(&mut self, cx: &mut Context<'_>) -> Poll<Option<io::Result<Bytes>>> {
        // The deadline comes first, as reqwest's does over the network: chunks that are always ready do not outrun it.
        if let Some(deadline) = &mut self.deadline
            && deadline.as_mut().poll(cx).is_ready()
        {
            let timed_out = io::Error::new(io::ErrorKind::TimedOut, BodyTimedOut);

            return Poll::Ready(Some(Err(timed_out)));
        }

        if let Some(received) = ready!(self.chunks.poll_recv(cx)) {
            return Poll::Ready(Some(received));
        }

        Poll::Ready(match ready!(self.sending.poll_join_next(cx)) {
            None | Some(Ok(Ok(()))) => None,
            Some(Ok(Err(error))) => Some(Err(error)),
            Some(Err(error)) => Some(Err(io::Error::other(Gone::from(error)))),
        })
    }

    /// `chunk`, or the error of a body that goes past the `Content-Length` it was read by, or ends short of it.
    fn measured(&mut self, chunk: Option<io::Result<Bytes>>) -> Option<io::Result<Bytes>> {
        let Some(length) = self.said else {
            return chunk;
        };

        match chunk {
            Some(Ok(bytes)) => {
                self.given = self.given.saturating_add(bytes.len() as u64);

                if self.given > length {
                    let past = NotItsLength::Past { length };

                    return Some(Err(io::Error::new(io::ErrorKind::InvalidData, past)));
                }

                Some(Ok(bytes))
            }
            None if self.given < length => {
                let short = NotItsLength::Short {
                    given: self.given,
                    length,
                };

                Some(Err(io::Error::new(io::ErrorKind::UnexpectedEof, short)))
            }
            chunk => chunk,
        }
    }
}

impl http_body::Body for Read {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        let read = self.get_mut();

        if read.ended {
            return Poll::Ready(None);
        }

        let chunk = ready!(read.poll_chunk(cx));
        let chunk = read.measured(chunk);

        read.ended = !matches!(chunk, Some(Ok(_)));

        Poll::Ready(chunk.map(|chunk| chunk.map(Frame::data)))
    }

    fn is_end_stream(&self) -> bool {
        self.ended
    }

    fn size_hint(&self) -> SizeHint {
        self.size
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

/// A body that its `Content-Length` does not describe.
#[derive(Debug)]
enum NotItsLength {
    Past { length: u64 },
    Short { given: u64, length: u64 },
}

impl fmt::Display for NotItsLength {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Past { length } => {
                write!(
                    f,
                    "the answer gave more than the {length} bytes of its `Content-Length`"
                )
            }
            Self::Short { given, length } => write!(
                f,
                "the answer ended after {given} of the {length} bytes of its `Content-Length`"
            ),
        }
    }
}

impl std::error::Error for NotItsLength {}

impl fmt::Display for BodyTimedOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the answer did not end by the deadline of the call")
    }
}

impl std::error::Error for BodyTimedOut {}
