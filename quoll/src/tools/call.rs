//! A tool call: the route's HTTP request, made from the call's arguments and the caller's credentials, sent to the
//! router in the same process, and its answer read, whole or for the window of a stream.
//!
//! Two decisions bound a call, each made once: its [`End`], before anything is sent, from its window and its caller's
//! deadline; and its [`Shape`], from the route's head alone. The end only fills the shape, and one reader, [`fill`],
//! reads every body.

use std::convert::Infallible;
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::OnceLock;
use std::task::Poll;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{MatchedPath, NestedPath, OriginalUri};
use axum::response::Response;
use futures_util::{FutureExt, StreamExt};
use http::header::{CONTENT_TYPE, HOST};
use http::{Extensions, HeaderMap, HeaderName, HeaderValue, Request, StatusCode};
use serde_json::{Map, Value, json};
use tokio::time::Instant;
use tower_service::Service;

use super::catalog::{Body as BodyKind, ORIGIN_HEADERS, Place, Places, Stream, Tool};
use super::json::{Fields, Json};
use super::output::Output;
use super::window::{Limits, Window};
use crate::__private::auth::{self, query_pairs};
use crate::__private::content_type::{self, EVENTS_READ, JSON_LINES_READ};
use crate::__private::framing::{
    EventStream, Framing, JsonLineStream, Piece, TooLong, problem_status,
};
use crate::__private::server::{Logged, give};
use crate::__private::text::write::to_text;
use crate::__private::write::{Parts, Writer};
use crate::server::timeout::{Deadline, Timeout, deadline_answer, past_deadline};
use crate::server::{RequestId, trace};
use crate::{Authenticate, ServerScheme};

/// The caller of a tool: what its request holds, of which a call passes on what the route reads, and the callers the
/// app gave.
#[derive(Clone, Default)]
pub(super) struct Caller {
    /// The headers of the caller's request.
    headers: HeaderMap,
    /// The query of the caller's request, as it is written: an MCP request's.
    query: String,
    /// The extensions of the caller's request, its `RequestId` and its `Timeout` among them.
    extensions: Extensions,
    /// The host the caller's request is sent to: its `Host`, or the authority of its URI, as HTTP/2 sends it.
    host: Option<HeaderValue>,
    /// The callers the app gave, which a route takes before any credential.
    given: Extensions,
    /// The id of the request whose handler gave them, for a call that no request of its own gives one.
    id: Option<RequestId>,
}

impl Caller {
    /// The caller whose request's head is `request`: its headers, its query, its host, the authority of its URI when
    /// it has no `Host`, as over HTTP/2, and its extensions, but what axum wrote of the request's own path and the
    /// span of `server::trace`, in which its own route names its operation. The one rule of
    /// [`Tools::for_request`](super::Tools::for_request), of the MCP endpoint and of its gate.
    pub(super) fn of(request: &http::request::Parts) -> Self {
        let mut extensions = request.extensions.clone();
        let host =
            auth::authority(request).and_then(|host| HeaderValue::from_str(host.as_str()).ok());

        // What axum wrote of the request's own path: the route's request has its own, and is not nested. axum adds a
        // route's path parameters to those a request holds, and does not name their type: those of a request routed
        // to no parameter, laid over the caller's, leave the route's own alone.
        extensions.extend(unrouted().clone());
        extensions.remove::<MatchedPath>();
        extensions.remove::<OriginalUri>();
        extensions.remove::<NestedPath>();
        // The caller's span, where its route names its operation: the tool's route is its own operation.
        trace::remove_span(&mut extensions);

        Self {
            headers: request.headers.clone(),
            query: request.uri.query().unwrap_or_default().to_owned(),
            extensions,
            host,
            ..Self::default()
        }
    }

    /// The caller whose request's head is `request`, with the callers the app gave this one.
    pub(super) fn with_request(&self, request: &http::request::Parts) -> Self {
        Self {
            given: self.given.clone(),
            id: self.id.clone(),
            ..Self::of(request)
        }
    }

    /// Gives `caller` to the routes of the service `A` that take the scheme `S`, with the id of the request whose
    /// handler runs.
    pub(super) fn give<A: Authenticate<S>, S: ServerScheme>(&mut self, caller: A::Caller) {
        give::<A, S>(&mut self.given, caller);
        self.id = RequestId::current().or(self.id.take());
    }

    /// The extensions of a route's request: those of the caller's, the callers the app gave, and a request id, the
    /// one of the caller's request first.
    fn extensions(&self) -> Extensions {
        let mut extensions = self.extensions.clone();

        extensions.extend(self.given.clone());

        if let Some(id) = &self.id {
            extensions.get_or_insert_with(|| id.clone());
        }

        extensions
    }
}

/// The extensions axum writes on a request it routes to a path with no parameter, but its matched path and its
/// original URI: its path parameters, none, written once.
fn unrouted() -> &'static Extensions {
    static UNROUTED: OnceLock<Extensions> = OnceLock::new();

    UNROUTED.get_or_init(|| {
        let mut router: Router = Router::new().route(
            "/",
            axum::routing::get(|request: Request<Body>| async move {
                let mut response = Response::new(Body::empty());

                *response.extensions_mut() = request.extensions().clone();
                response
            }),
        );
        // The handler answers at once: its future is ready when first polled.
        let mut extensions = router
            .call(Request::new(Body::empty()))
            .now_or_never()
            .and_then(Result::ok)
            .map(|response| response.extensions().clone())
            .unwrap_or_default();

        extensions.remove::<MatchedPath>();
        extensions.remove::<OriginalUri>();
        extensions
    })
}

/// A caller's credentials for a route, each once, and the places of a request that the route's schemes read.
#[derive(Debug)]
pub(super) struct Credentials<'a> {
    /// The places the route's schemes read, which hold these credentials alone.
    places: Places<'a>,
    /// The headers of the route's schemes, as the caller sent them.
    pub(super) headers: HeaderMap,
    /// The pairs of the caller's query that the route's query schemes read, as they are written.
    pub(super) query: Vec<String>,
}

impl<'a> Credentials<'a> {
    /// The credentials of `caller` that `tool`'s route takes, for each of its schemes: `Authorization`, a header
    /// scheme's header, the whole `Cookie` as written with its `Origin` and `Sec-Fetch-Site`, and every pair of the
    /// query whose key a query scheme reads, as written. A route gets no credential of a scheme it does not take. The
    /// one rule of the request and of the MCP gate.
    pub(super) fn of(tool: &'a Tool, caller: &Caller) -> Self {
        let places = Places::of(tool);
        let mut headers = HeaderMap::new();
        let mut query = Vec::new();

        // Each key once, but each of its pairs: a key given twice, even with one value, is the scheme's to refuse, as
        // it refuses it over HTTP.
        for key in &places.keys {
            query.extend(query_pairs(&caller.query, key).map(str::to_owned));
        }

        for name in &places.headers {
            for value in caller.headers.get_all(name) {
                headers.append(name.clone(), value.clone());
            }
        }

        Self {
            places,
            headers,
            query,
        }
    }
}

/// The object `arguments` holds, read from its JSON text when it is one, as OpenAI writes a call's arguments: itself,
/// or an empty one for `null`, as MCP sends a call with no arguments. A text that is no JSON, `""` among them, holds
/// none.
fn object(arguments: Value) -> Option<Map<String, Value>> {
    let arguments = match arguments {
        Value::String(text) => serde_json::from_str(&text).ok()?,
        arguments => arguments,
    };

    match arguments {
        Value::Object(object) => Some(object),
        Value::Null => Some(Map::new()),
        _ => None,
    }
}

/// The arguments of a call of the tool `name`, as [`object`] reads them; the model's mistake when they are no object.
/// The one rule of [`Tools::call`](super::Tools::call) and of the MCP endpoint.
pub(super) fn arguments(name: &str, arguments: Value) -> Result<Map<String, Value>, Output> {
    object(arguments).ok_or_else(|| Output::not_an_object(name))
}

/// What a stream tool reports of the items it reads, as MCP's progress notifications do.
pub(super) trait Progress: Send {
    /// Says `read` items are read, of `most` at most.
    fn item(&mut self, read: usize, most: usize) -> impl Future<Output = ()> + Send;
}

/// No report: a call of [`Tools::call`](super::Tools::call).
pub(super) struct NoProgress;

impl Progress for NoProgress {
    async fn item(&mut self, _read: usize, _most: usize) {}
}

/// Where a call's result goes, which says whether the deadline of the caller's request ends a stream's window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Delivery {
    /// In the answer of the caller's request, which its `server::timeout` bounds, as that of a handler which gives its
    /// request to [`Tools::for_request`](super::Tools::for_request): a window ends by the deadline too.
    Answer,
    /// In a stream that the deadline does not bound, as the MCP endpoint's events or stdout: the window alone bounds a
    /// stream tool, as `server::timeout` bounds no stream's body.
    #[cfg_attr(
        not(any(feature = "mcp", test)),
        expect(dead_code, reason = "only MCP sends a result in a stream")
    )]
    Stream,
}

/// Calls `tool` on `router` with `arguments`, for `caller`, its result going where `delivery` says.
///
/// Its [`End`] is computed once, before anything is sent, and an end already past sends nothing. Its [`Shape`] is read
/// from the route's head alone, and the end, when it comes first, only fills it.
pub(super) async fn run(
    router: Router,
    tool: &Tool,
    arguments: Map<String, Value>,
    caller: &Caller,
    limits: Limits,
    delivery: Delivery,
    progress: &mut impl Progress,
) -> Output {
    let window = match tool.stream {
        Some(_) => match Window::of(&arguments, limits) {
            Ok(window) => Some(window),
            Err(mistake) => return Output::mistake(mistake),
        },
        None => None,
    };
    let request = match request(tool, &arguments, caller) {
        Ok(request) => request,
        Err(mistake) => return Output::mistake(mistake),
    };
    let deadline = request
        .extensions()
        .get::<Timeout>()
        .and_then(|timeout| timeout.deadline);
    let now = Instant::now();
    let end = End::of(window.map(|window| window.wait), deadline, delivery, now);

    // A write sent past the end would be saved, then answered as failed, and the model's retry would write it twice.
    if let Some(end) = end
        && end.until <= now
    {
        tracing::debug!("the tool call ends before it starts: it is not sent");

        return end.unanswered(false).await;
    }

    let most = window.map_or(usize::MAX, |window| window.most);

    answer_of(send(router, request), tool.stream, end, most, progress).await
}

/// What `answer`, the route's answer to come, gives a tool that streams as `stream`: its [`Shape`], filled by `end`
/// when it comes first, `most` items at most for a stream.
async fn answer_of(
    answer: impl Future<Output = Response>,
    stream: Option<Stream>,
    end: Option<End>,
    most: usize,
    progress: &mut impl Progress,
) -> Output {
    let until = end.map(|end| end.until);
    let mut read = Read::default();
    let call = async {
        let response = answer.await;
        let head = match Shape::of(stream, &response) {
            Shape::Done(output) => return output,
            Shape::Read(head) => head,
        };

        read.head = Some(head);
        fill(response.into_body(), head, until, most, &mut read, progress).await
    };

    let Some(end) = end else {
        return call.await;
    };

    match first(end.until, call).await {
        Some(output) => output,
        None => read.cut(end).await,
    }
}

/// When a call ends: at `until`, by its window or by its caller's deadline.
#[derive(Debug, Clone, Copy)]
struct End {
    until: Instant,
    by: By,
}

/// What ends a call, which says what it gives when it ends with nothing of the route's to give.
#[derive(Debug, Clone, Copy)]
enum By {
    /// A stream tool's window: an empty window.
    Window,
    /// The deadline of the caller's `server::timeout`, of this duration: its 503.
    Deadline(Duration),
}

impl End {
    /// The end of a call whose stream window waits `window`, for a caller whose deadline is `deadline`, its result
    /// going where `delivery` says: the earlier of the two, or none when nothing bounds it.
    ///
    /// A stream tool's result over MCP goes in a stream that `server::timeout` does not bound: its window alone ends
    /// it. A tool that is no stream ends at the deadline wherever its result goes, from the start of the caller's
    /// request; a call made for no request has none.
    fn of(
        window: Option<Duration>,
        deadline: Option<Deadline>,
        delivery: Delivery,
        now: Instant,
    ) -> Option<Self> {
        let window = window.map(|wait| Self {
            until: now + wait,
            by: By::Window,
        });
        let deadline = deadline
            .filter(|_| window.is_none() || delivery == Delivery::Answer)
            .map(|deadline| Self {
                until: deadline.until,
                by: By::Deadline(deadline.duration),
            });

        match (window, deadline) {
            (Some(window), Some(deadline)) if deadline.until < window.until => Some(deadline),
            (window, deadline) => window.or(deadline),
        }
    }

    /// What a call gives that ends with nothing of the route's to give: before its head, or before the whole
    /// answer of a tool that is no stream. `sent` says whether the route ran, which the deadline's 503 logs, as
    /// `server::timeout` logs a route that took longer than its deadline.
    async fn unanswered(self, sent: bool) -> Output {
        match self.by {
            By::Window => window(&[], false, None),
            By::Deadline(duration) if sent => own(past_deadline(duration)).await,
            By::Deadline(duration) => own(deadline_answer(duration)).await,
        }
    }
}

/// The output of a call, decided by the route's head alone.
enum Shape {
    /// Whole at the head, its body unread: a 204 or a 205, or a stream route's answer that is not its stream.
    Done(Output),
    /// A body to read, as the head says.
    Read(Head),
}

/// A body to read, and what a cut keeps of it.
#[derive(Debug, Clone, Copy)]
enum Head {
    /// The route's answer, of this status, read whole: an error keeps what was read, a success gives the end's own
    /// answer.
    Answer(StatusCode),
    /// A stream's items, of this status: a cut keeps them.
    Window(StatusCode, Stream),
}

impl Shape {
    /// The shape of `response`, the answer of a route that streams as `stream` says: an error from 400 on, a window
    /// for a stream's success of a type the client reads it as, and an error, its body unread, for a stream route's
    /// other answer, as the client drops it. A server error the crate has not logged is logged here, as
    /// `server::trace` would log it over HTTP: the MCP request it comes in answers 200.
    fn of(stream: Option<Stream>, response: &Response) -> Self {
        let status = response.status();

        if Logged::owed(response) {
            tracing::error!(
                status = status.as_u16(),
                "a tool's route answered a server error"
            );
        }

        if crate::no_content(status) {
            return Self::Done(match stream {
                Some(_) => window(&[], true, Some(status)),
                None => Output::answered(status, status_text(status)),
            });
        }

        let Some(stream) = stream.filter(|_| !crate::is_error(status)) else {
            return Self::Read(Head::Answer(status));
        };
        let types = match stream {
            Stream::Events => EVENTS_READ,
            Stream::JsonLines => JSON_LINES_READ,
        };

        if status.is_success() && content_type::is_one_of(response.headers(), types) {
            return Self::Read(Head::Window(status, stream));
        }

        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
            .unwrap_or_default();

        Self::Done(Output::failed_after(
            status,
            format!(
                "the route answered {} `{content_type}`, which is not its stream: `{}`",
                status_text(status),
                types.join("`, `")
            ),
        ))
    }
}

/// What a call has read, outside the future the end bounds, so that the end keeps it.
#[derive(Debug, Default)]
struct Read {
    head: Option<Head>,
    bytes: Vec<u8>,
    items: Vec<Value>,
}

impl Read {
    /// What the call gives when `end` cuts it: what its shape holds by then.
    async fn cut(self, end: End) -> Output {
        match self.head {
            Some(Head::Window(status, _)) => window(&self.items, false, Some(status)),
            Some(Head::Answer(status)) if crate::is_error(status) => {
                Output::failed_after(status, body_text(status, &self.bytes, true))
            }
            Some(Head::Answer(_)) | None => end.unanswered(true).await,
        }
    }
}

/// `call`, unless `until` comes first: the clock is read before each poll of `call`, so that a call whose end has
/// passed is not polled again, as tower-http's timeout and reqwest's total timeout do. tokio's polls its future
/// first: a route ready at once would run past an end already passed.
///
/// The clock is read after a pending poll too, and the sleep only wakes the task: a sleep is ready once the time
/// driver fires it, not once the clock passes it. A body always ready is read until the clock passes `until`, within
/// one poll, while another worker may fire the deadline of the `server::timeout` around the handler, which is not
/// earlier. When the clock passes `until` during the call's poll, the call ends in that poll, before the layer looks
/// at its own deadline. A call still pending when the clock passes `until` in the few microseconds between this read
/// and the layer's look can still lose to the layer's 503.
async fn first<F: Future>(until: Instant, call: F) -> Option<F::Output> {
    let mut sleep = pin!(tokio::time::sleep_until(until));
    let mut call = pin!(call);
    let passed = || Instant::now() >= until;

    poll_fn(|cx| {
        if sleep.as_mut().poll(cx).is_ready() || passed() {
            return Poll::Ready(None);
        }

        match call.as_mut().poll(cx) {
            Poll::Ready(output) => Poll::Ready(Some(output)),
            Poll::Pending if passed() => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

/// Reads `body`, of `head`, the chunks that come before `until` when it is given, into `read`, `most` items at most
/// for a stream, with a progress notification for each: the one reader of a route's body.
async fn fill(
    body: Body,
    head: Head,
    until: Option<Instant>,
    most: usize,
    read: &mut Read,
    progress: &mut impl Progress,
) -> Output {
    let mut chunks = chunks_until(body, until);

    match head {
        Head::Answer(status) => {
            while let Some(chunk) = chunks.next().await {
                match chunk {
                    Ok(chunk) => read.bytes.extend_from_slice(&chunk),
                    Err(error) => {
                        return Output::failed_after(
                            status,
                            format!("the answer was cut: {error}"),
                        );
                    }
                }
            }

            Output::answered(status, body_text(status, &read.bytes, false))
        }
        Head::Window(status, Stream::Events) => {
            let framing = EventStream::default();

            read_items(chunks, framing, status, most, &mut read.items, progress).await
        }
        Head::Window(status, Stream::JsonLines) => {
            let framing = JsonLineStream::default();

            read_items(chunks, framing, status, most, &mut read.items, progress).await
        }
    }
}

/// The output of `response`, one the crate made, whose body is whole.
async fn own(response: Response) -> Output {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap_or_default();

    Output::answered(status, String::from_utf8_lossy(&bytes).into_owned())
}

/// The chunks of `body` that come before `until`, when it is given; after it, none, and the stream stays pending, so
/// that the end around the read ends the call: a source that is always ready would hold it.
fn chunks_until(
    body: Body,
    until: Option<Instant>,
) -> impl futures_util::Stream<Item = Result<Bytes, axum::Error>> + Unpin {
    let mut chunks = body.into_data_stream();

    futures_util::stream::poll_fn(move |cx| {
        match until.is_some_and(|until| Instant::now() >= until) {
            true => Poll::Pending,
            false => chunks.poll_next_unpin(cx),
        }
    })
}

/// The request of `tool` that `arguments` make, with `caller`'s credentials for the route, its host and its
/// extensions; a mistake of the model's as an error, which says what to write instead.
fn request(
    tool: &Tool,
    arguments: &Map<String, Value>,
    caller: &Caller,
) -> Result<Request<Body>, String> {
    let Parts {
        method,
        path,
        query,
        mut headers,
        body,
    } = written(tool, arguments).map_err(|error| mistake(&error))?;
    let Credentials {
        places,
        headers: credentials,
        query: keys,
    } = Credentials::of(tool, caller);
    let Caller {
        headers: outer,
        host,
        ..
    } = caller;

    // The route's credentials are the caller's alone, whatever the arguments wrote: a struct written whole, a
    // flattened map or a header argument cannot carry one. So every place a scheme reads is emptied first.
    for name in &places.headers {
        headers.remove(name);
    }

    headers.extend(credentials);

    // A header the app gives from the caller's request is the caller's alone, as a credential is: the model never
    // writes it, nor does a fixed header of the contract.
    for name in &tool.from_caller {
        headers.remove(name);

        for value in outer.get_all(name) {
            headers.append(name.clone(), value.clone());
        }
    }

    let query = query
        .iter()
        .flat_map(|query| query.split('&'))
        .filter(|pair| !pair.is_empty() && !places.read(pair))
        .map(str::to_owned);

    // On a route of no cookie scheme, a header argument of their name wins over the caller's.
    for name in ORIGIN_HEADERS {
        if let Some(value) = outer.get(&name)
            && !headers.contains_key(&name)
        {
            headers.insert(name, value.clone());
        }
    }

    if let Some(host) = host {
        headers.insert(HOST, host.clone());
    }

    let pairs: Vec<String> = query.chain(keys).collect();
    let uri = match pairs.is_empty() {
        true => path,
        false => format!("{path}?{}", pairs.join("&")),
    };
    let body = match body {
        Some(body) => {
            headers.insert(CONTENT_TYPE, body.content_type);
            Body::from(body.bytes)
        }
        None => Body::empty(),
    };
    let mut request = Request::new(body);

    *request.method_mut() = method;
    *request.uri_mut() = uri
        .parse()
        .map_err(|_| "the arguments do not make a URL of the route".to_owned())?;
    *request.headers_mut() = headers;
    *request.extensions_mut() = caller.extensions();

    Ok(request)
}

/// The request of `tool`'s route that `arguments` make, written by the client's own writer, in the order the client
/// writes it: the path, the query, the headers, the body, the fixed headers and `Accept`.
///
/// # Errors
///
/// What the client refuses to write, as a segment of a path that is `..` or a header with a line break.
fn written(tool: &Tool, arguments: &Map<String, Value>) -> crate::Result<Parts> {
    let info = tool.route.info;
    let argument = |place: Place, wire: &str| {
        tool.arguments
            .iter()
            .find(|argument| argument.place == place && argument.wire == wire)
    };
    let all = |matches: fn(Place) -> bool| {
        tool.arguments
            .iter()
            .filter(move |argument| matches(argument.place))
            .map(|argument| (argument.wire.as_str(), Json(arguments.get(&argument.key))))
            .collect::<Vec<_>>()
    };
    let mut writer = Writer::new(info.id, tool.method.clone());

    writer.path(tool.api.prefix);

    // `/notes/{id}/tags` is the text `/notes`, the segment `id`, then the text `/tags`.
    let mut rest = info.path;

    while let Some(open) = rest.find("/{") {
        let Some(close) = rest[open..].find('}').map(|close| open + close) else {
            break;
        };
        let name = &rest[open + 2..close];

        writer.path(&rest[..open]);

        match argument(Place::Path, name) {
            Some(argument) => writer
                .segment(name, &Json(arguments.get(&argument.key)))
                .map_err(|error| of_argument(&argument.key, &error))?,
            None => writer.segment(name, &Json(None))?,
        }

        rest = &rest[close + 1..];
    }

    writer.path(rest);

    let query = all(|place| place == Place::Query);

    if !query.is_empty() {
        writer.query(&Fields(query))?;
    }

    for joined in &tool.arguments {
        let Place::Joined(join) = joined.place else {
            continue;
        };
        let values: Vec<Json<'_>> = match arguments.get(&joined.key) {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => items.iter().map(|item| Json(Some(item))).collect(),
            Some(one) => vec![Json(Some(one))],
        };

        writer
            .join(&joined.wire, join, &values)
            .map_err(|error| of_argument(&joined.key, &error))?;
    }

    let fields = all(|place| place == Place::Field);

    if !fields.is_empty() {
        writer.query(&Fields(fields))?;
    }

    if let Some(whole) = tool
        .arguments
        .iter()
        .find(|argument| argument.place == Place::Struct)
    {
        writer.query(&Json(arguments.get(&whole.key)))?;
    }

    for header in tool
        .arguments
        .iter()
        .filter(|argument| argument.place == Place::Header)
    {
        let wire = &header.wire;
        let name = HeaderName::from_bytes(wire.as_bytes()).map_err(|_| {
            crate::Error::misuse(format!("the header `{wire}` has no name HTTP takes"), None)
        })?;

        writer
            .header(name, &Json(arguments.get(&header.key)))
            .map_err(|error| of_argument(&header.key, &error))?;
    }

    match (tool.body, arguments.get("body")) {
        (Some(BodyKind::Json), body) => writer.json(&Json(body), info.fields)?,
        (Some(BodyKind::Form), body) => writer.form(&Json(body), info.fields)?,
        // A number or a boolean is the text it is written as, as in a path or a header: the route takes it.
        (Some(BodyKind::Text), body) => match to_text(&Json(body)) {
            Some(Some(text)) => writer.text(text),
            Some(None) | None => {
                return Err(crate::Error::misuse(
                    "the argument `body` is the route's text: write it as a string",
                    None,
                ));
            }
        },
        (None, _) => {}
    }

    writer.fixed(tool.api.headers, &info.fixed);

    if let Some(media_type) = info.accept {
        writer.accept(media_type);
    }

    Ok(writer.into_parts())
}

/// The error of a value of the argument `key` that the writer refuses, `error`: it names the argument the model wrote,
/// whose key is not always the parameter's name, as `filter_name_` is `filter[name]`'s.
fn of_argument(key: &str, error: &crate::Error) -> crate::Error {
    crate::Error::misuse(format!("the argument `{key}`: {}", mistake(error)), None)
}

/// The text of `error`, what the writer refused, which tells the model what to write instead.
fn mistake(error: &crate::Error) -> String {
    match std::error::Error::source(error) {
        Some(source) => format!("{error}: {source}"),
        None => error.to_string(),
    }
}

/// Sends `request` to `router`, which always answers.
async fn send(mut router: Router, request: Request<Body>) -> Response {
    let ready: Result<(), Infallible> =
        poll_fn(|cx| Service::<Request<Body>>::poll_ready(&mut router, cx)).await;
    let Ok(()) = ready;
    // The handler reads the id of the caller's request, which it would read outside the MCP endpoint's task.
    let id = request.extensions().get::<RequestId>().cloned();
    let Ok(response) = RequestId::scope(id, router.call(request)).await;

    response
}

/// The text of an answer of `status` whose body is `bytes`: the body, or its status when it is empty, with why when
/// `cut` says the call ended before the body did.
fn body_text(status: StatusCode, bytes: &[u8], cut: bool) -> String {
    match (bytes.is_empty(), cut) {
        (false, _) => String::from_utf8_lossy(bytes).into_owned(),
        (true, false) => status_text(status),
        (true, true) => format!(
            "{}: the answer's body did not end before the call did",
            status_text(status)
        ),
    }
}

/// The text of an answer with no body: its status, `204 No Content`.
fn status_text(status: StatusCode) -> String {
    format!(
        "{} {}",
        status.as_str(),
        status.canonical_reason().unwrap_or_default()
    )
    .trim_end()
    .to_owned()
}

/// The items of `chunks`, split by `framing`, `most` at most, into `items`, with a progress notification for each. It
/// knows no clock: the call's [`End`] bounds it.
async fn read_items(
    mut chunks: impl futures_util::Stream<Item = Result<Bytes, axum::Error>> + Unpin,
    mut framing: impl Framing,
    status: StatusCode,
    most: usize,
    items: &mut Vec<Value>,
    progress: &mut impl Progress,
) -> Output {
    let mut ended = false;

    loop {
        while let Some(piece) = framing.next_item(|piece, json| (piece, item(json))) {
            match piece {
                Ok((Piece::Problem, problem)) if problem.is_object() => {
                    let status = problem["status"]
                        .as_u64()
                        .and_then(|status| u16::try_from(status).ok())
                        .and_then(|status| StatusCode::from_u16(status).ok());

                    return failed(items, problem_status(status), ("problem", problem));
                }
                // An `event: problem` whose data is no JSON object is an item that does not read, as the client
                // reads it, after which the stream goes on.
                Ok((Piece::Item | Piece::Problem, item)) => {
                    items.push(item);
                    progress.item(items.len(), most).await;

                    if items.len() >= most {
                        return window(items, ended, Some(status));
                    }
                }
                Err(TooLong) => {
                    let error = json!("an item of the stream holds more than 1 MiB");

                    return failed(items, status, ("error", error));
                }
            }
        }

        if ended {
            return window(items, true, Some(status));
        }

        match chunks.next().await {
            Some(Ok(chunk)) => framing.push(&chunk),
            Some(Err(_)) => return failed(items, status, ("error", json!("the stream was cut"))),
            None => {
                framing.finish();
                ended = true;
            }
        }
    }
}

/// The JSON of an item, or its text when it is not JSON.
fn item(json: &[u8]) -> Value {
    serde_json::from_slice(json)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(json).into_owned()))
}

/// The text of a window: its `items`, whether its stream `ended`, and what made it fail, when it did, by its key: the
/// one writer of a window.
fn window_text(items: &[Value], ended: bool, failure: Option<(&str, Value)>) -> String {
    let mut text = json!({ "items": items, "ended": ended });

    if let Some((key, why)) = failure {
        text[key] = why;
    }

    text.to_string()
}

/// The output of a window of `items`, which `ended` says whether the stream reached its end, of the route's `status`,
/// none when its head had not come.
fn window(items: &[Value], ended: bool, status: Option<StatusCode>) -> Output {
    Output::window(status, window_text(items, ended, None))
}

/// The output of a stream of `status` that failed after its head, with the items read before and `failure`: its
/// problem, or the error that cut it.
fn failed(items: &[Value], status: StatusCode, failure: (&str, Value)) -> Output {
    Output::failed_after(status, window_text(items, true, Some(failure)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_arguments_are_an_object_its_text_or_none() {
        assert_eq!(
            object(json!({ "id": 3 })),
            json!({ "id": 3 }).as_object().cloned()
        );
        assert_eq!(
            object(json!(r#"{"id": 3}"#)),
            json!({ "id": 3 }).as_object().cloned()
        );
        // No arguments, as an MCP call sends them.
        assert_eq!(object(json!(null)), Some(Map::new()));
        assert_eq!(object(json!("null")), Some(Map::new()));
        // An empty text is no JSON: no object.
        assert_eq!(object(json!("")), None);
        assert_eq!(object(json!("[1]")), None);
        assert_eq!(object(json!([1])), None);
        assert_eq!(object(json!(3)), None);
    }

    #[test]
    fn a_request_routed_to_no_parameter_leaves_only_its_parameters() {
        // What a caller's extensions get laid over them: axum's path parameters, none, and nothing else.
        assert_eq!(unrouted().len(), 1);
    }

    /// A deadline of `wait` from now.
    fn deadline(wait: Duration) -> Deadline {
        Deadline {
            until: Instant::now() + wait,
            duration: wait,
        }
    }

    #[test]
    fn a_calls_end_is_the_earlier_of_its_window_and_its_deadline_where_the_deadline_bounds_it() {
        let now = Instant::now();
        let short = deadline(Duration::from_millis(100));
        let long = deadline(Duration::from_secs(10));
        let window = Some(Duration::from_secs(1));
        let end = |window, deadline, delivery| {
            End::of(window, deadline, delivery, now)
                .map(|end| (end.until, matches!(end.by, By::Window)))
        };

        // A stream tool, its call made for a request: the earlier wins.
        assert_eq!(
            end(window, Some(short), Delivery::Answer),
            Some((short.until, false))
        );
        assert_eq!(
            end(window, Some(long), Delivery::Answer),
            Some((now + Duration::from_secs(1), true))
        );
        // Over MCP, a stream tool's window alone, and a tool that is no stream its deadline.
        assert_eq!(
            end(window, Some(short), Delivery::Stream),
            Some((now + Duration::from_secs(1), true))
        );
        assert_eq!(
            end(None, Some(short), Delivery::Stream),
            Some((short.until, false))
        );
        // For no request, a tool that is no stream has none.
        assert_eq!(end(None, None, Delivery::Answer), None);
    }

    /// The head of an answer of `status` and `content_type`, whose body is `body`.
    fn head(status: StatusCode, content_type: &str, body: Body) -> Response {
        Response::builder()
            .status(status)
            .header(CONTENT_TYPE, content_type)
            .body(body)
            .expect("a response")
    }

    /// The head of a stream of `kind` whose body is `body`, answered at once.
    async fn answered(kind: Stream, body: Body) -> Response {
        let content_type = match kind {
            Stream::Events => "text/event-stream",
            Stream::JsonLines => "application/jsonl",
        };

        head(StatusCode::OK, content_type, body)
    }

    /// A body whose chunks are each `chunk`, always ready, forever.
    fn always(chunk: &'static [u8]) -> Body {
        Body::from_stream(futures_util::stream::repeat(Ok::<_, Infallible>(
            Bytes::from_static(chunk),
        )))
    }

    /// A body that gives `first`, then nothing more, ever.
    fn begun(first: &'static [u8]) -> Body {
        let chunks = futures_util::stream::iter([Ok::<_, Infallible>(Bytes::from_static(first))])
            .chain(futures_util::stream::pending());

        Body::from_stream(chunks)
    }

    /// The JSON of `output`, a window.
    fn json_of(output: &Output) -> Value {
        serde_json::from_str(output.text()).expect("a window's JSON")
    }

    /// The output of `head` for a stream tool of `kind`, `most` items at most, whose window waits `wait` from now,
    /// with `progress`, which must end within 5 s.
    async fn window_of(
        head: impl Future<Output = Response>,
        kind: Stream,
        most: usize,
        wait: Duration,
        progress: &mut impl Progress,
    ) -> Output {
        let end = End::of(Some(wait), None, Delivery::Stream, Instant::now());
        let window = answer_of(head, Some(kind), end, most, progress);

        tokio::time::timeout(Duration::from_secs(5), window)
            .await
            .expect("the window ends on time")
    }

    /// The output of `head` for a tool that streams as `stream`, its call made for a request whose deadline comes
    /// `wait` from now, which must end within 5 s.
    async fn by_deadline(
        head: impl Future<Output = Response>,
        stream: Option<Stream>,
        wait: Duration,
    ) -> Output {
        let window = stream.map(|_| Duration::from_secs(3));
        let end = End::of(
            window,
            Some(deadline(wait)),
            Delivery::Answer,
            Instant::now(),
        );
        let mut progress = NoProgress;
        let call = answer_of(head, stream, end, 5, &mut progress);

        tokio::time::timeout(Duration::from_secs(5), call)
            .await
            .expect("the call ends at its deadline")
    }

    /// Runs `test` on a runtime and a thread of its own, so that a source always ready that holds its thread fails
    /// here rather than hang: what it gives, within 5 s.
    fn on_its_own<T: Send + 'static>(test: impl Future<Output = T> + Send + 'static) -> T {
        let (sent, received) = std::sync::mpsc::channel();

        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("a runtime");

            let _ = sent.send(runtime.block_on(test));
        });

        received
            .recv_timeout(Duration::from_secs(5))
            .expect("the call ends on time")
    }

    /// A client of MCP that never takes the notifications it is sent.
    struct Stuck;

    impl Progress for Stuck {
        async fn item(&mut self, _read: usize, _most: usize) {
            std::future::pending::<()>().await;
        }
    }

    #[tokio::test]
    async fn a_client_that_takes_no_notification_holds_no_window_past_its_end() {
        let body = Body::from("{\"id\":1}\n{\"id\":2}\n");
        let head = answered(Stream::JsonLines, body);
        let output = window_of(
            head,
            Stream::JsonLines,
            5,
            Duration::from_millis(50),
            &mut Stuck,
        )
        .await;

        // The item read in time is kept.
        assert_eq!(
            json_of(&output),
            json!({ "items": [{ "id": 1 }], "ended": false })
        );
    }

    #[test]
    fn an_error_always_ready_is_read_within_the_window() {
        let error = on_its_own(async {
            let error = async {
                head(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "application/problem+json",
                    always(b"x"),
                )
            };

            window_of(
                error,
                Stream::Events,
                5,
                Duration::from_millis(100),
                &mut NoProgress,
            )
            .await
        });

        // The 500 is an error, with the body read by the window's end.
        assert!(error.is_error());
        assert_eq!(error.status(), Some(StatusCode::INTERNAL_SERVER_ERROR));
        assert!(error.text().starts_with("xx"), "{}", error.text());
    }

    #[tokio::test]
    async fn a_stream_routes_answer_of_another_type_is_an_error_at_once() {
        // Whatever its body, which is not read: one always ready would hold the call.
        for content_type in ["text/plain", "application/json", "text/event-streamx"] {
            let other = async { head(StatusCode::OK, content_type, always(b"x")) };
            let output = window_of(
                other,
                Stream::Events,
                5,
                Duration::from_secs(3),
                &mut NoProgress,
            )
            .await;

            assert!(output.is_error(), "{content_type}");
            assert_eq!(output.status(), Some(StatusCode::OK));
            assert_eq!(
                output.text(),
                format!(
                    "the route answered 200 OK `{content_type}`, which is not its stream: `text/event-stream`"
                )
            );
        }
    }

    #[tokio::test]
    async fn a_stream_is_read_as_the_client_reads_its_types() {
        let body = || Body::from("{\"id\":1}\n");

        for content_type in [
            "application/jsonl",
            "Application/X-NDJSON",
            "application/x-jsonlines; charset=utf-8",
            "application/json",
        ] {
            let lines = async { head(StatusCode::OK, content_type, body()) };
            let output = window_of(
                lines,
                Stream::JsonLines,
                5,
                Duration::from_secs(3),
                &mut NoProgress,
            )
            .await;

            assert_eq!(
                json_of(&output),
                json!({ "items": [{ "id": 1 }], "ended": true }),
                "{content_type}"
            );
        }

        let events = async {
            head(
                StatusCode::OK,
                "Text/Event-Stream; charset=utf-8",
                Body::from("data: 1\n\n"),
            )
        };
        let output = window_of(
            events,
            Stream::Events,
            5,
            Duration::from_secs(3),
            &mut NoProgress,
        )
        .await;

        assert_eq!(json_of(&output), json!({ "items": [1], "ended": true }));
    }

    #[tokio::test]
    async fn an_error_whose_body_never_ends_is_an_error_at_the_calls_end() {
        let wait = Duration::from_millis(50);
        // A problem's first chunk, then nothing more.
        let started = async {
            head(
                StatusCode::INTERNAL_SERVER_ERROR,
                "application/problem+json",
                begun(b"{\"status\":500"),
            )
        };
        let started = window_of(started, Stream::Events, 5, wait, &mut NoProgress).await;

        assert!(started.is_error());
        assert_eq!(started.status(), Some(StatusCode::INTERNAL_SERVER_ERROR));
        assert_eq!(started.text(), "{\"status\":500");

        // No chunk at all.
        let silent = async {
            let chunks = futures_util::stream::pending::<Result<Bytes, Infallible>>();

            head(
                StatusCode::BAD_GATEWAY,
                "application/problem+json",
                Body::from_stream(chunks),
            )
        };
        let silent = window_of(silent, Stream::Events, 5, wait, &mut NoProgress).await;

        assert!(silent.is_error());
        assert_eq!(silent.status(), Some(StatusCode::BAD_GATEWAY));
        assert_eq!(
            silent.text(),
            "502 Bad Gateway: the answer's body did not end before the call did"
        );

        // The same by a deadline, for a tool that is no stream: the error, not the deadline's 503.
        let started = async {
            head(
                StatusCode::NOT_FOUND,
                "application/problem+json",
                begun(b"{\"status\":404"),
            )
        };
        let started = by_deadline(started, None, wait).await;

        assert!(started.is_error());
        assert_eq!(started.status(), Some(StatusCode::NOT_FOUND));
        assert_eq!(started.text(), "{\"status\":404");
    }

    #[test]
    fn an_answer_always_ready_is_read_within_the_deadline() {
        let status = on_its_own(async {
            let head = async { Response::new(always(b"x")) };

            by_deadline(head, None, Duration::from_millis(100))
                .await
                .status()
        });

        assert_eq!(status, Some(StatusCode::SERVICE_UNAVAILABLE));
    }

    #[tokio::test]
    async fn a_head_that_comes_after_the_end_gives_the_ends_own_answer() {
        let late = || async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            answered(Stream::Events, Body::from("data: 1\n\n")).await
        };
        let started = Instant::now();
        let wait = Duration::from_millis(50);

        let late_window = window_of(late(), Stream::Events, 5, wait, &mut NoProgress).await;
        let never = window_of(
            std::future::pending(),
            Stream::Events,
            5,
            wait,
            &mut NoProgress,
        )
        .await;

        for output in [late_window, never] {
            // No route answered in the window: no status.
            assert_eq!(output.status(), None);
            assert_eq!(json_of(&output), json!({ "items": [], "ended": false }));
        }

        // A deadline that comes before the window: its 503, for a stream tool and for one that is no stream.
        for stream in [Some(Stream::Events), None] {
            let output = by_deadline(late(), stream, wait).await;

            assert!(output.is_error());
            assert_eq!(
                output.status(),
                Some(StatusCode::SERVICE_UNAVAILABLE),
                "{stream:?}"
            );
        }

        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_chunk_source_always_ready_holds_no_window_past_its_end() {
        let (blank, items, ready) = on_its_own(async {
            let wait = Duration::from_millis(100);
            // Blank lines, which hold no item, and items always ready, 10 000 at most, so that the memory of the test
            // does not depend on the runner: the window or `max_items` ends it, never the stream.
            let blank = answered(Stream::JsonLines, always(b"\n"));
            let blank = window_of(blank, Stream::JsonLines, 5, wait, &mut NoProgress).await;
            let items = answered(Stream::JsonLines, always(b"{\"id\":1}\n"));
            let items = window_of(items, Stream::JsonLines, 10_000, wait, &mut NoProgress).await;

            // A window already over reads none of the items ready at once.
            let ready = answered(Stream::JsonLines, always(b"{\"id\":1}\n"));
            let ready =
                window_of(ready, Stream::JsonLines, 5, Duration::ZERO, &mut NoProgress).await;

            (json_of(&blank), json_of(&items), json_of(&ready))
        });

        assert_eq!(blank, json!({ "items": [], "ended": false }));
        assert_eq!(items["ended"], false);
        assert_eq!(ready, json!({ "items": [], "ended": false }));
    }

    #[tokio::test]
    async fn a_chunk_of_more_items_than_the_window_takes_gives_its_first() {
        let chunk: String = (1..=50).map(|id| format!("{{\"id\":{id}}}\n")).collect();
        let head = answered(Stream::JsonLines, Body::from(chunk));
        let output = window_of(
            head,
            Stream::JsonLines,
            20,
            Duration::from_secs(5),
            &mut NoProgress,
        )
        .await;
        let window = json_of(&output);

        assert_eq!(window["items"].as_array().map(Vec::len), Some(20));
        assert_eq!(window["items"][19], json!({ "id": 20 }));
        assert_eq!(window["ended"], false);
    }

    #[tokio::test]
    async fn an_error_mid_stream_ends_the_window_with_the_items_read() {
        let chunks = futures_util::stream::iter([
            Ok(Bytes::from_static(b"{\"id\":1}\n")),
            Err(std::io::Error::other("the store went away")),
        ]);
        let head = answered(Stream::JsonLines, Body::from_stream(chunks));
        let output = window_of(
            head,
            Stream::JsonLines,
            5,
            Duration::from_secs(5),
            &mut NoProgress,
        )
        .await;

        assert!(output.is_error());
        assert_eq!(
            json_of(&output),
            json!({ "items": [{ "id": 1 }], "ended": true, "error": "the stream was cut" })
        );
    }

    #[tokio::test]
    async fn a_problem_ends_the_window_with_its_status_and_the_items_read() {
        let body = Body::from(
            "data: 1\n\nevent: problem\ndata: {\"status\":404,\"title\":\"Not Found\"}\n\n",
        );
        let head = answered(Stream::Events, body);
        let output = window_of(
            head,
            Stream::Events,
            5,
            Duration::from_secs(5),
            &mut NoProgress,
        )
        .await;

        assert!(output.is_error());
        assert_eq!(output.status(), Some(StatusCode::NOT_FOUND));
        assert_eq!(
            json_of(&output),
            json!({
                "items": [1],
                "ended": true,
                "problem": { "status": 404, "title": "Not Found" },
            })
        );
    }

    #[tokio::test]
    async fn a_window_its_streams_last_line_fills_says_the_stream_ended() {
        // The body's last line has no line break: it is read once the body ends, and fills the window.
        let head = answered(Stream::JsonLines, Body::from("{\"id\":1}\n{\"id\":2}"));
        let output = window_of(
            head,
            Stream::JsonLines,
            2,
            Duration::from_secs(5),
            &mut NoProgress,
        )
        .await;

        assert_eq!(
            json_of(&output),
            json!({ "items": [{ "id": 1 }, { "id": 2 }], "ended": true })
        );
    }

    #[tokio::test]
    async fn a_problem_event_that_is_no_problem_is_an_item_and_the_stream_goes_on() {
        let body = Body::from("data: 1\n\nevent: problem\ndata: \"just text\"\n\ndata: 2\n\n");
        let head = answered(Stream::Events, body);
        let output = window_of(
            head,
            Stream::Events,
            5,
            Duration::from_secs(5),
            &mut NoProgress,
        )
        .await;

        assert!(!output.is_error(), "{}", output.text());
        assert_eq!(
            json_of(&output),
            json!({ "items": [1, "just text", 2], "ended": true })
        );
    }

    #[tokio::test]
    async fn an_answer_with_no_body_is_its_status() {
        assert_eq!(status_text(StatusCode::NO_CONTENT), "204 No Content");
        assert_eq!(status_text(StatusCode::from_u16(299).unwrap()), "299");

        let empty = async {
            Response::builder()
                .status(StatusCode::NO_CONTENT)
                .body(Body::empty())
                .unwrap()
        };
        let output = window_of(
            empty,
            Stream::Events,
            5,
            Duration::from_secs(5),
            &mut NoProgress,
        )
        .await;

        assert_eq!(output.status(), Some(StatusCode::NO_CONTENT));
        assert_eq!(json_of(&output), json!({ "items": [], "ended": true }));
    }
}
